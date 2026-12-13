//! Memory: the plugin that needs the most of the contract — a schema, a directory, a context
//! section, tools, an event, a job and the cheap model.
//!
//! What it does is small on purpose: notes are rows of its own schema, the recent ones become a
//! prompt section, `turn.settled` extracts one fact, and a job writes the whole memory out as
//! markdown. The point is that none of this needed a special case in the service.

pub mod entity;

use chrono::Utc;
use icarus_plugin_api::{
    ABI, Access, Call, Capability, Event, JsonSchema, Manifest, Migration, ModelRequest, Plugin,
    Result, Role, Section, SettingDef, Tool, ToolOut, schema_of,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
};
use uuid::Uuid;

use crate::entity::note;

pub struct Memory;

static MANIFEST: Manifest = Manifest {
    id: "memory",
    name: "Memory",
    version: "0.1.0",
    description: "Keeps durable facts from conversations and puts the most recent into the prompt.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Schema,
        Capability::Files,
        Capability::Settings,
        Capability::Prompt(icarus_plugin_api::PromptPart::Context),
        Capability::Tools,
        Capability::Events,
        Capability::Jobs,
        Capability::Model,
        Capability::PluginApi,
    ],
};

/// Enough for the prompt section; the whole memory is in the table.
const IN_PROMPT: usize = 5;
const SEARCH_RESULTS: usize = 10;

const EXTRACT_SYSTEM: &str = "Read the user's message and extract one durable fact about the \
person worth remembering later (a preference, a decision, a detail of their setup). Answer with \
that fact in one short sentence, or exactly NONE if there is nothing to keep.";

const CREATE: &str = "create table note (
    id uuid primary key,
    user_id uuid not null references app_user(id) on delete cascade,
    chat_id uuid references chat(id) on delete set null,
    text text not null,
    created_at timestamptz not null default now()
)";

const INDEX: &str = "create index note_user_created on note (user_id, created_at desc)";

#[derive(JsonSchema, serde::Deserialize)]
struct WriteArgs {
    /// The fact to remember, in one sentence.
    text: String,
}

#[derive(JsonSchema, serde::Deserialize)]
struct SearchArgs {
    /// Words to look for in the stored notes.
    query: String,
}

impl Memory {
    /// The notes this caller may see: their own, newest first.
    pub async fn recent(&self, call: &Call, limit: u64) -> Result<Vec<String>> {
        let Some(user) = call.user.as_ref() else {
            return Ok(Vec::new());
        };
        Ok(note::Entity::find()
            .filter(note::Column::UserId.eq(user.id))
            .order_by_desc(note::Column::CreatedAt)
            .all(call.db.conn())
            .await?
            .into_iter()
            .take(limit as usize)
            .map(|row| row.text)
            .collect())
    }

    async fn remember(call: &Call, text: &str) -> Result<()> {
        let user = call.user_id()?;
        let text = text.trim();
        if text.is_empty() {
            return Ok(());
        }
        note::ActiveModel {
            id: Set(Uuid::new_v4()),
            user_id: Set(user),
            chat_id: Set(call.chat.as_ref().map(|chat| chat.id)),
            text: Set(text.chars().take(1000).collect()),
            created_at: Set(Utc::now()),
        }
        .insert(call.db.conn())
        .await?;
        Ok(())
    }

    /// The markdown export: the job's work, and the reason the plugin declares `Files`.
    async fn export(db: &DatabaseConnection, path: &std::path::Path) -> Result<u64> {
        let rows = note::Entity::find()
            .order_by_asc(note::Column::CreatedAt)
            .all(db)
            .await?;
        let mut body = String::from("# Memory\n\n");
        for row in &rows {
            body.push_str(&format!(
                "- {} — {}\n",
                row.created_at.format("%Y-%m-%d"),
                row.text
            ));
        }
        tokio::fs::write(path, body).await?;
        Ok(rows.len() as u64)
    }
}

#[icarus_plugin_api::async_trait]
impl Plugin for Memory {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![
            Migration::new("0001_create_note", CREATE),
            Migration::new("0002_note_user_created_index", INDEX),
        ]
    }

    fn api(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::boolean("auto", "Remember facts from conversations", true).per_user(),
            SettingDef::select("extract", "Extract with", &["cheap", "off"], "cheap").per_user(),
        ]
    }

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::new("memory_write", "Remember a fact about the person")
                .min_access(Access::User)
                .schema(schema_of::<WriteArgs>())
                .handle(|args: WriteArgs, call: Call| async move {
                    Memory::remember(&call, &args.text).await?;
                    Ok(ToolOut::text("Remembered."))
                }),
            Tool::new("memory_search", "Find facts in the person's memory")
                .min_access(Access::User)
                .schema(schema_of::<SearchArgs>())
                .handle(|args: SearchArgs, call: Call| async move {
                    let user = call.user_id()?;
                    let found = note::Entity::find()
                        .filter(note::Column::UserId.eq(user))
                        .filter(note::Column::Text.contains(&args.query))
                        .order_by_desc(note::Column::CreatedAt)
                        .all(call.db.conn())
                        .await?;
                    if found.is_empty() {
                        return Ok(ToolOut::text("Nothing found."));
                    }
                    let lines: Vec<String> = found
                        .into_iter()
                        .take(SEARCH_RESULTS)
                        .map(|row| format!("- {}", row.text))
                        .collect();
                    Ok(ToolOut::text(lines.join("\n")))
                }),
        ]
    }

    async fn prompt(&self, call: &Call) -> Vec<Section> {
        if call.user.is_none() {
            return Vec::new();
        }
        let Ok(notes) = self.recent(call, IN_PROMPT as u64).await else {
            return Vec::new();
        };
        if notes.is_empty() {
            return Vec::new();
        }
        let body: Vec<String> = notes.into_iter().map(|note| format!("- {note}")).collect();
        vec![Section::context("What you remember", body.join("\n")).order(10)]
    }

    async fn event(&self, event: &Event, call: &Call) -> Result<()> {
        let Event::TurnSettled { chat } = event else {
            return Ok(());
        };
        if call.boolean("auto") == Some(false) || call.text("extract").as_deref() == Some("off") {
            return Ok(());
        }
        let Some(last) = call
            .objects
            .history(*chat)
            .await?
            .into_iter()
            .rfind(|message| message.role == "user")
        else {
            return Ok(());
        };
        let model = call.model()?;
        let request = ModelRequest::new(&last.text)
            .system(EXTRACT_SYSTEM)
            .max_tokens(64);
        let fact = model.complete(Role::Cheap, request).await?;
        let fact = fact.trim().trim_matches('"');
        if fact.is_empty() || fact.eq_ignore_ascii_case("none") {
            return Ok(());
        }
        Memory::remember(call, fact).await
    }

    fn jobs(&self) -> Vec<icarus_plugin_api::Job> {
        vec![icarus_plugin_api::Job::new(
            "export",
            std::time::Duration::from_secs(6 * 60 * 60),
            |call: Call| async move {
                let path = call.file("memory.md")?;
                Memory::export(call.db.conn(), &path).await?;
                Ok(())
            },
        )]
    }
}
