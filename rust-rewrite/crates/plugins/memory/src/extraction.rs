//! Quiet background memory extraction.
//!
//! After a chat's last turn has been quiet for a while (30 minutes by default), a cheap model
//! reviews only the messages that arrived since the previous review and proposes durable facts
//! about the person. The plugin validates every proposal against the person's own words and
//! writes it through the same collection/record paths as the memory tools: personal scope only,
//! with the usual deduplication and history snapshots.
//!
//! The extractor is deliberately conservative. Icarus's advice and suggestions are context, not
//! facts about the person; a fact without a verbatim quote from a person's message is dropped.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use icarus_plugin_api::{Call, MessageRef, ModelRequest, Role};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, sea_query::Value};
use serde::Deserialize;
use serde_json::json;
use tokio::task::AbortHandle;
use uuid::Uuid;

use crate::{AddArgs, CreateCollectionArgs, Memory, Scope, TEXT_LIMIT, UpdateArgs};

pub(crate) const ENABLED_SETTING: &str = "background_extraction";
pub(crate) const DELAY_SETTING: &str = "extraction_delay_seconds";
pub(crate) const DEFAULT_DELAY_SECONDS: u64 = 30 * 60;

const MAX_TRANSCRIPT_CHARS: usize = 12_000;
const MAX_COLLECTION_INDEX_CHARS: usize = 6_000;
const EXISTING_RECORDS: i64 = 200;

/// One pending quiet timer per chat. A newer turn bumps the generation and aborts the previous
/// timer, so only the last turn of a quiet chat is reviewed.
#[derive(Default)]
pub(crate) struct Timers {
    entries: Arc<Mutex<HashMap<Uuid, Timer>>>,
}

struct Timer {
    generation: u64,
    handle: Option<AbortHandle>,
}

impl Timers {
    pub(crate) fn new() -> Self {
        Self::default()
    }
}

#[derive(Debug, Deserialize)]
struct Extraction {
    #[serde(default)]
    facts: Vec<ExtractedFact>,
}

#[derive(Debug, Deserialize)]
struct ExtractedFact {
    #[serde(default)]
    action: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    collection: String,
    #[serde(default)]
    collection_description: Option<String>,
    #[serde(default)]
    evidence: String,
    #[serde(default)]
    old_text: Option<String>,
}

#[derive(Clone, Debug)]
struct ExistingCollection {
    name: String,
    description: String,
}

pub(crate) async fn turn_settled(timers: &Timers, chat: Uuid, call: &Call) -> anyhow::Result<()> {
    if call.private || call.boolean(ENABLED_SETTING) == Some(false) {
        return Ok(());
    }
    // Hidden chats (for example an artifact's editing conversation) are plugin plumbing, not a
    // person's conversation: only chats with a visible chat item are eligible.
    let Some(item) = call.objects.item(chat).await? else {
        return Ok(());
    };
    if item.kind != "chat" || item.chat_id != Some(chat) {
        return Ok(());
    }
    let delay = call
        .text(DELAY_SETTING)
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_DELAY_SECONDS);

    let generation = {
        let mut entries = timers
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let generation = entries
            .get(&chat)
            .map(|timer| timer.generation + 1)
            .unwrap_or(1);
        if let Some(previous) = entries.get(&chat)
            && let Some(handle) = &previous.handle
        {
            handle.abort();
        }
        entries.insert(
            chat,
            Timer {
                generation,
                handle: None,
            },
        );
        generation
    };

    if delay == 0 {
        let result = run(call, chat).await;
        finish_timer(timers, chat, generation);
        return result;
    }

    let timers_for_task = timers.entries.clone();
    let call = call.clone();
    let handle = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(delay)).await;
        if let Err(error) = run(&call, chat).await {
            tracing::warn!(
                plugin = "memory",
                chat = %chat,
                error = %format!("{error:#}"),
                "background memory extraction failed"
            );
        }
        let mut entries = timers_for_task
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if entries
            .get(&chat)
            .is_some_and(|timer| timer.generation == generation)
        {
            entries.remove(&chat);
        }
    });
    let mut entries = timers
        .entries
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if entries
        .get(&chat)
        .is_some_and(|timer| timer.generation == generation)
    {
        entries.insert(
            chat,
            Timer {
                generation,
                handle: Some(handle.abort_handle()),
            },
        );
    }
    Ok(())
}

fn finish_timer(timers: &Timers, chat: Uuid, generation: u64) {
    let mut entries = timers
        .entries
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if entries
        .get(&chat)
        .is_some_and(|timer| timer.generation == generation)
    {
        entries.remove(&chat);
    }
}

async fn run(call: &Call, chat: Uuid) -> anyhow::Result<()> {
    let Some(user) = call.user.as_ref() else {
        return Ok(());
    };
    let history = call.objects.history(chat).await?;
    let messages: Vec<MessageRef> = history
        .into_iter()
        .filter(|message| {
            (message.role == "user" || message.role == "assistant")
                && !message.text.trim().is_empty()
        })
        .collect();
    let watermark = last_message_count(call, chat).await?;
    if messages.len() <= watermark {
        return Ok(());
    }
    let fresh = &messages[watermark..];
    let new_user_messages: Vec<&str> = fresh
        .iter()
        .filter(|message| message.role == "user")
        .map(|message| message.text.as_str())
        .collect();
    if new_user_messages.is_empty() {
        return save_success(
            call,
            chat,
            messages.len(),
            "No new user messages to review.",
        )
        .await;
    }

    let existing = existing_memories(call, user.id).await?;
    let collections = existing_collections(call, user.id).await?;
    let prompt = build_prompt(
        fresh,
        &existing,
        &collections,
        call.user.as_ref().and_then(|user| user.timezone.as_deref()),
    );
    let request = ModelRequest::new(prompt)
        .system(
            "You extract long-term memory facts from a conversation. Reply with one JSON object \
             and nothing else.",
        )
        .max_tokens(1500)
        .schema(extraction_schema());

    let raw = match call.model()?.complete(Role::Cheap, request).await {
        Ok(raw) => raw,
        Err(error) => {
            let _ = save_failure(call, chat, &format!("{error:#}")).await;
            return Err(error);
        }
    };
    let extraction = match parse_extraction(&raw) {
        Ok(extraction) => extraction,
        Err(error) => {
            let _ = save_failure(call, chat, &error).await;
            anyhow::bail!(error);
        }
    };

    let mut added = 0usize;
    let mut updated = 0usize;
    let mut skipped = 0usize;
    let mut rejected = 0usize;
    let mut created: HashMap<String, String> = HashMap::new();

    for fact in extraction.facts {
        let action = fact.action.trim().to_ascii_lowercase();
        let evidence = squash(&fact.evidence);
        if evidence.is_empty()
            || !new_user_messages
                .iter()
                .any(|message| squash(message).contains(&evidence))
        {
            rejected += 1;
            continue;
        }
        let text = fact.text.trim();
        if text.is_empty() || text.chars().count() > TEXT_LIMIT {
            rejected += 1;
            continue;
        }
        let requested = fact.collection.trim();
        if requested.is_empty() {
            rejected += 1;
            continue;
        }
        match action.as_str() {
            "add" => {
                let existing_name = collections
                    .iter()
                    .find(|collection| collection.name.eq_ignore_ascii_case(requested))
                    .map(|collection| collection.name.clone())
                    .or_else(|| created.get(&requested.to_lowercase()).cloned());
                let collection = match existing_name {
                    Some(name) => name,
                    None => {
                        let description = fact
                            .collection_description
                            .as_deref()
                            .map(str::trim)
                            .filter(|description| !description.is_empty());
                        let Some(description) = description else {
                            rejected += 1;
                            continue;
                        };
                        let out = Memory::create_collection(
                            call,
                            CreateCollectionArgs {
                                name: requested.to_owned(),
                                description: description.to_owned(),
                                scope: Scope::Personal,
                                group: None,
                            },
                        )
                        .await?;
                        if out.is_error {
                            rejected += 1;
                            continue;
                        }
                        // Re-read the canonical name after creation.
                        let canonical = canonical_collection_name(call, user.id, requested).await?;
                        let Some(canonical) = canonical else {
                            rejected += 1;
                            continue;
                        };
                        created.insert(requested.to_lowercase(), canonical.clone());
                        canonical
                    }
                };
                if exact_memory_exists(call, user.id, &collection, text).await? {
                    skipped += 1;
                    continue;
                }
                let out = Memory::add(
                    call,
                    AddArgs {
                        collection,
                        text: text.to_owned(),
                        scope: Scope::Personal,
                        group: None,
                        distinct: false,
                    },
                )
                .await?;
                if out.is_error {
                    if out.text.contains("similar record") {
                        skipped += 1;
                    } else {
                        rejected += 1;
                    }
                } else {
                    added += 1;
                }
            }
            "update" => {
                let Some(old_text) = fact
                    .old_text
                    .as_deref()
                    .map(str::trim)
                    .filter(|old| !old.is_empty())
                else {
                    rejected += 1;
                    continue;
                };
                let Some(collection) = collections
                    .iter()
                    .find(|collection| collection.name.eq_ignore_ascii_case(requested))
                    .map(|collection| collection.name.clone())
                else {
                    rejected += 1;
                    continue;
                };
                let out = Memory::update(
                    call,
                    UpdateArgs {
                        old_text: old_text.to_owned(),
                        new_text: text.to_owned(),
                        collection,
                        new_collection: None,
                        scope: Scope::Personal,
                        group: None,
                    },
                )
                .await?;
                if out.is_error {
                    rejected += 1;
                } else {
                    updated += 1;
                }
            }
            _ => rejected += 1,
        }
    }

    let summary = format!(
        "Reviewed {} new message(s): {added} added, {updated} updated, {skipped} skipped, \
         {rejected} rejected.",
        fresh.len()
    );
    save_success(call, chat, messages.len(), &summary).await
}

fn build_prompt(
    fresh: &[MessageRef],
    existing: &[(String, String)],
    collections: &[ExistingCollection],
    timezone: Option<&str>,
) -> String {
    let zone = timezone
        .map(str::trim)
        .filter(|zone| !zone.is_empty())
        .and_then(|zone| zone.parse::<Tz>().ok())
        .unwrap_or(Tz::UTC);
    let today: DateTime<Utc> = Utc::now();
    let date = today.with_timezone(&zone).format("%Y-%m-%d");

    let mut transcript = String::new();
    for message in fresh {
        let who = if message.role == "user" {
            "PERSON"
        } else {
            "ICARUS (context, not a source)"
        };
        transcript.push_str(who);
        transcript.push_str(": ");
        transcript.push_str(message.text.trim());
        transcript.push_str("\n\n");
    }
    let transcript = tail_chars(&transcript, MAX_TRANSCRIPT_CHARS);

    let mut collection_index = String::new();
    let mut used = 0usize;
    for collection in collections {
        let line = format!("- {} — {}\n", collection.name, collection.description);
        if used + line.len() > MAX_COLLECTION_INDEX_CHARS {
            collection_index.push_str("… (more collections omitted)\n");
            break;
        }
        used += line.len();
        collection_index.push_str(&line);
    }
    let collection_block = if collection_index.is_empty() {
        "Existing personal collections: none. For every fact, invent a new collection and a \
         one-sentence description.\n"
            .to_owned()
    } else {
        format!(
            "Existing personal collections (reuse one of these names when it fits; use \
             `collection_description` only for a genuinely new collection):\n{collection_index}"
        )
    };

    let mut index = String::new();
    let mut used_records = 0usize;
    for (collection, text) in existing {
        let line = format!("- [{collection}] {text}\n");
        if used_records + line.len() > MAX_COLLECTION_INDEX_CHARS {
            index.push_str("… (older records omitted)\n");
            break;
        }
        used_records += line.len();
        index.push_str(&line);
    }
    let index_block = if index.is_empty() {
        "Existing personal records: none.\n".to_owned()
    } else {
        format!(
            "Existing personal records. If a fact is already here, omit it; if the new message \
             corrects one, use action \"update\" and copy its text exactly into old_text:\n{index}"
        )
    };

    format!(
        "Review this conversation and decide what new, durable facts we learned about the person.\n\
         Memory is built ONLY from the person's own words. Icarus's replies are context, not a \
         source of facts about the person.\n\n\
         Rules:\n\
         - Only facts the person stated about themselves, their preferences, people they know, \
           their projects or durable plans, in first person or direct confirmation of a specific \
           fact about them.\n\
         - Icarus's advice, recommendations, explanations, examples and opinions are NOT facts \
           about the person. A polite \"thanks\", \"ok\" or \"I'll try that\" after advice is not a \
           stated habit or preference.\n\
         - Do not infer from common sense. If there is any doubt whether the person said it, omit it.\n\
         - Every fact needs a verbatim quote from a PERSON message in this conversation, in \
           `evidence`. A quote from Icarus never counts. Without a quote, omit the fact.\n\
         - No secrets, passwords, card numbers, one-day moods, or throwaway requests.\n\
         - One self-contained sentence per record, in the person's language, third person or \
           impersonal.\n\
         - Convert relative time (\"recently\", \"last week\") to an absolute date using today's \
           date {date}.\n\
         - All facts are personal; never mention groups or sharing.\n\
         - Put each fact into the best existing collection from the list. If no existing collection \
           fits the topic, choose a short new collection name and provide `collection_description` \
           (one sentence). Never create a second collection for a topic that already has one.\n\
         - For a correction of an existing record, return action \"update\" with the existing \
           text in old_text and the existing collection name; otherwise action \"add\".\n\
         - If there is nothing durable to remember, return {{\"facts\":[]}}.\n\n\
         Today is {date}.\n{collection_block}\n{index_block}\n\
         Conversation to review (new messages):\n{transcript}"
    )
}

fn extraction_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "facts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "action": {"type": "string", "enum": ["add", "update"]},
                        "text": {"type": "string"},
                        "collection": {"type": "string"},
                        "collection_description": {"type": "string"},
                        "evidence": {"type": "string"},
                        "old_text": {"type": "string"}
                    },
                    "required": ["action", "text", "collection", "evidence"]
                }
            }
        },
        "required": ["facts"]
    })
}

fn parse_extraction(raw: &str) -> Result<Extraction, String> {
    let start = raw
        .find('{')
        .ok_or_else(|| "the answer has no JSON object".to_owned())?;
    let end = raw
        .rfind('}')
        .ok_or_else(|| "the answer has no closing brace".to_owned())?;
    if end < start {
        return Err("the answer has no complete JSON object".to_owned());
    }
    serde_json::from_str::<Extraction>(&raw[start..=end])
        .map_err(|error| format!("the answer is not a valid extraction: {error}"))
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn tail_chars(text: &str, max: usize) -> &str {
    if text.chars().count() <= max {
        return text;
    }
    let skip = text.chars().count() - max;
    let index = text
        .char_indices()
        .nth(skip)
        .map(|(index, _)| index)
        .unwrap_or(0);
    &text[index..]
}

async fn existing_collections(call: &Call, user: Uuid) -> anyhow::Result<Vec<ExistingCollection>> {
    let rows = call
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select name, description from plugin_memory.memory_collection
             where scope = 'personal' and owner_id = $1 and archived_at is null
             order by updated_at desc limit 200",
            [Value::Uuid(Some(user))],
        ))
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            Some(ExistingCollection {
                name: row.try_get::<String>("", "name").ok()?,
                description: row.try_get::<String>("", "description").ok()?,
            })
        })
        .collect())
}

async fn canonical_collection_name(
    call: &Call,
    user: Uuid,
    requested: &str,
) -> anyhow::Result<Option<String>> {
    let row = call
        .db
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select name from plugin_memory.memory_collection
             where scope = 'personal' and owner_id = $1 and archived_at is null
               and lower(btrim(name)) = lower(btrim($2)) limit 1",
            [Value::Uuid(Some(user)), requested.to_owned().into()],
        ))
        .await?;
    Ok(row.and_then(|row| row.try_get::<String>("", "name").ok()))
}

async fn existing_memories(call: &Call, user: Uuid) -> anyhow::Result<Vec<(String, String)>> {
    let rows = call
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select c.name as collection, r.text
             from plugin_memory.memory_record r
             join plugin_memory.memory_collection c on c.id = r.collection_id
             where c.scope = 'personal' and c.owner_id = $1
               and r.archived_at is null and c.archived_at is null
             order by r.updated_at desc
             limit $2",
            [
                Value::Uuid(Some(user)),
                Value::BigInt(Some(EXISTING_RECORDS)),
            ],
        ))
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            Some((
                row.try_get::<String>("", "collection").ok()?,
                row.try_get::<String>("", "text").ok()?,
            ))
        })
        .collect())
}

async fn exact_memory_exists(
    call: &Call,
    user: Uuid,
    collection: &str,
    text: &str,
) -> anyhow::Result<bool> {
    let row = call
        .db
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select r.id from plugin_memory.memory_record r
             join plugin_memory.memory_collection c on c.id = r.collection_id
             where c.scope = 'personal' and c.owner_id = $1 and c.archived_at is null
               and r.archived_at is null
               and lower(btrim(c.name)) = lower(btrim($2))
               and lower(btrim(r.text)) = lower(btrim($3))
             limit 1",
            [
                Value::Uuid(Some(user)),
                collection.to_owned().into(),
                text.to_owned().into(),
            ],
        ))
        .await?;
    Ok(row.is_some())
}

async fn last_message_count(call: &Call, chat: Uuid) -> anyhow::Result<usize> {
    let row = call
        .db
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select last_message_count from plugin_memory.memory_extraction_state
             where chat_id = $1",
            [Value::Uuid(Some(chat))],
        ))
        .await?;
    Ok(row
        .map(|row| {
            row.try_get::<i32>("", "last_message_count")
                .unwrap_or(0)
                .max(0) as usize
        })
        .unwrap_or(0))
}

async fn save_success(
    call: &Call,
    chat: Uuid,
    last_message_count: usize,
    summary: &str,
) -> anyhow::Result<()> {
    call.db
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "insert into plugin_memory.memory_extraction_state
             (chat_id, last_message_count, last_run_at, last_summary, last_error)
             values ($1, $2, now(), $3, '')
             on conflict (chat_id) do update set
               last_message_count = excluded.last_message_count,
               last_run_at = now(),
               last_summary = excluded.last_summary,
               last_error = ''",
            [
                Value::Uuid(Some(chat)),
                Value::Int(Some(last_message_count as i32)),
                summary.to_owned().into(),
            ],
        ))
        .await?;
    Ok(())
}

async fn save_failure(call: &Call, chat: Uuid, error: &str) -> anyhow::Result<()> {
    call.db
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "insert into plugin_memory.memory_extraction_state
             (chat_id, last_message_count, last_run_at, last_summary, last_error)
             values ($1, 0, now(), '', $2)
             on conflict (chat_id) do update set
               last_run_at = now(),
               last_error = excluded.last_error",
            [Value::Uuid(Some(chat)), error.to_owned().into()],
        ))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_a_fenced_extraction() {
        let extraction =
            parse_extraction("```json\n{\"facts\":[{\"action\":\"add\",\"text\":\"Likes tea\",\"collection\":\"preferences\",\"evidence\":\"I like tea\"}]}\n```")
                .unwrap();
        assert_eq!(extraction.facts.len(), 1);
        assert_eq!(extraction.facts[0].text, "Likes tea");
    }

    #[test]
    fn parse_rejects_garbage() {
        assert!(parse_extraction("nothing here").is_err());
        assert!(parse_extraction("{\"facts\":").is_err());
    }

    #[test]
    fn evidence_and_whitespace_checks() {
        assert_eq!(squash("  I  like\ntea "), "I like tea");
        assert!(squash("I like tea").contains(&squash("like tea")));
        assert_eq!(tail_chars("abcdef", 3), "def");
        assert_eq!(tail_chars("abc", 3), "abc");
    }
}
