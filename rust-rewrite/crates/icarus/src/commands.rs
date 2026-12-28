//! Slash commands: one parser, one registry, one set of answers for the web panel and Telegram.
//!
//! The engine owns the session commands (`stop`, `compact`, `clear`, `archive`, `stats`) and the
//! rules for unknown lines. Enabled plugins may add commands through the `Commands` capability; the host owns
//! their handlers, while the palette, parsing, access and chips stay here.

use std::sync::OnceLock;

use chrono::{DateTime, Utc};

use icarus_core::{CommandInfo, CommandResponse};
use icarus_plugin_api::ChatRef;
use serde_json::json;

use crate::{
    entity::{app_user, chat},
    http::AppState,
    panel_events::{self, ItemChange},
    permissions, plugin_engine, repo,
};

/// The engine commands in palette order: name, English description, English argument hint.
const BUILTINS: [(&str, &str, Option<&str>); 5] = [
    ("stop", "Stop the current answer", None),
    (
        "compact",
        "Summarize the conversation",
        Some("what to keep"),
    ),
    ("clear", "Start with a clean context", None),
    ("archive", "Archive this conversation", None),
    ("stats", "Show chat statistics", None),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCommand {
    pub name: String,
    pub args: String,
}

/// A command is the entire message: `/compact@bot keep the dates`, but not `/etc/hosts`
/// and not "run /compact later".
pub fn parse_command(text: &str) -> Option<ParsedCommand> {
    let rest = text.trim().strip_prefix('/')?;
    let mut parts = rest.splitn(2, char::is_whitespace);
    let head = parts.next()?;
    let args = parts.next().unwrap_or("").trim().to_owned();
    let (name, suffix) = match head.split_once('@') {
        Some((name, suffix)) => (name, Some(suffix)),
        None => (head, None),
    };
    if let Some(suffix) = suffix
        && (suffix.is_empty()
            || !suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_'))
    {
        return None;
    }
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some(ParsedCommand {
        name: name.to_ascii_lowercase(),
        args,
    })
}

fn text(language: &str, key: &str, default: &str) -> String {
    let default = default.to_owned();
    if language != "ru" {
        return default;
    }
    static RU: OnceLock<serde_json::Value> = OnceLock::new();
    let catalog = RU.get_or_init(|| {
        serde_json::from_str(include_str!("../locales/ru.json")).unwrap_or_else(|_| json!({}))
    });
    catalog[key].as_str().map(str::to_owned).unwrap_or(default)
}

fn fill(default: &str, args: &[(&str, &str)]) -> String {
    let mut value = default.to_owned();
    for (key, replacement) in args {
        value = value.replace(&format!("{{{key}}}"), replacement);
    }
    value
}

/// The palette list: engine commands first, then enabled plugin commands this level may call.
pub fn catalog(state: &AppState, user: &app_user::Model) -> Vec<CommandInfo> {
    let ui_lang = user.ui_language.as_str();
    let mut out: Vec<CommandInfo> = BUILTINS
        .iter()
        .map(|(name, description, hint)| CommandInfo {
            name: (*name).to_owned(),
            description: localized_description(ui_lang, name, description),
            argument_hint: hint.map(|hint| localized_hint(ui_lang, name, hint)),
            source: "builtin".to_owned(),
        })
        .collect();
    let access = crate::access::level(user);
    for command in state.plugins.commands(access) {
        out.push(CommandInfo {
            name: command.name.to_owned(),
            description: command.description.to_owned(),
            argument_hint: command.argument_hint.map(str::to_owned),
            source: command.plugin.to_owned(),
        });
    }
    out
}

fn localized_description(language: &str, name: &str, default: &str) -> String {
    let key = match name {
        "stop" => "command_stop_description",
        "compact" => "command_compact_description",
        "clear" => "command_clear_description",
        "archive" => "command_archive_description",
        "stats" => "command_stats_description",
        _ => return default.to_owned(),
    };
    text(language, key, default)
}

fn localized_hint(language: &str, name: &str, default: &str) -> String {
    if name == "compact" {
        text(language, "command_compact_hint", default)
    } else {
        default.to_owned()
    }
}

/// Execute a slash line as a command if the engine or a plugin claims it. `handled: false`
/// means the line is an ordinary message for pi.
pub async fn execute(
    state: &AppState,
    user: &app_user::Model,
    chat: Option<&chat::Model>,
    raw: &str,
    language: &str,
) -> anyhow::Result<CommandResponse> {
    let Some(command) = parse_command(raw) else {
        return Ok(not_handled());
    };
    let lang = if language == "ru" { "ru" } else { "en" };
    if matches!(command.name.as_str(), "topic" | "topics") {
        return Ok(handled(text(
            lang,
            "command_topic_removed",
            "The /topic and /topics commands are gone: topics live in Telegram, not in Icarus.",
        )));
    }
    match command.name.as_str() {
        "stop" => Ok(handled(stop(state, chat, lang).await)),
        "compact" => Ok(compact(state, user, chat, command.args.trim(), lang).await),
        "clear" => clear(state, chat, lang).await,
        "archive" => archive(state, user, chat, lang).await,
        "stats" => stats(state, user, chat, lang).await,
        _ => plugin_command(state, user, chat, command, lang).await,
    }
}

fn handled(text: String) -> CommandResponse {
    CommandResponse {
        handled: true,
        text,
        failed: false,
        cleared: false,
        archived: false,
    }
}

fn failed(text: String) -> CommandResponse {
    CommandResponse {
        handled: true,
        text,
        failed: true,
        cleared: false,
        archived: false,
    }
}

fn not_handled() -> CommandResponse {
    CommandResponse {
        handled: false,
        text: String::new(),
        failed: false,
        cleared: false,
        archived: false,
    }
}

async fn stop(state: &AppState, chat: Option<&chat::Model>, lang: &str) -> String {
    let Some(chat) = chat else {
        return text(
            lang,
            "command_nothing_to_stop",
            "Nothing is running right now.",
        );
    };
    match crate::channel::stop_chat(state, chat.id).await {
        Ok(result) if result.stopped => text(
            lang,
            "command_stopped",
            "Stopped. Tell me if you want it done differently.",
        ),
        Ok(_) => text(
            lang,
            "command_nothing_to_stop",
            "Nothing is running right now.",
        ),
        Err(error) => fill(
            &text(lang, "command_stop_failed", "Could not stop: {reason}"),
            &[("reason", &short_error(&error.to_string()))],
        ),
    }
}

async fn compact(
    state: &AppState,
    _user: &app_user::Model,
    chat: Option<&chat::Model>,
    instructions: &str,
    lang: &str,
) -> CommandResponse {
    let Some(chat) = chat else {
        return handled(text(
            lang,
            "command_compact_no_chat",
            "There is nothing to compact yet: the conversation has not started.",
        ));
    };
    let option = (!instructions.is_empty()).then_some(instructions);
    match state.pi.compact_chat(&state.db, chat, option).await {
        Ok(crate::pi::CompactOutcome::Compacted { before, after }) => {
            let template = text(
                lang,
                "command_compacted",
                "Compacted: {before} → {after} tokens. Continuing from here.",
            );
            handled(fill(
                &template,
                &[
                    ("before", &before.to_string()),
                    ("after", &after.to_string()),
                ],
            ))
        }
        Ok(crate::pi::CompactOutcome::Nothing) => handled(text(
            lang,
            "command_compact_nothing",
            "There is nothing to compact: the conversation is short or already compacted.",
        )),
        Err(error) if error.downcast_ref::<crate::pi::Busy>().is_some() => handled(text(
            lang,
            "command_compact_busy",
            "I am still answering — wait for it to finish and try /compact again.",
        )),
        Err(error) => failed(fill(
            &text(
                lang,
                "command_compact_failed",
                "Could not compact: {reason}",
            ),
            &[("reason", &short_error(&error.to_string()))],
        )),
    }
}

async fn clear(
    state: &AppState,
    chat: Option<&chat::Model>,
    lang: &str,
) -> anyhow::Result<CommandResponse> {
    let Some(chat) = chat else {
        return Ok(handled(text(
            lang,
            "command_clear_empty",
            "The conversation is already clean — there is nothing to start over.",
        )));
    };
    let existing = repo::chat_history(&state.db, chat.id).await?;
    let has_messages = existing
        .iter()
        .any(|row| matches!(row.role.as_str(), "user" | "assistant"));
    if !has_messages && !state.pi.has_live_session(chat.id).await {
        return Ok(handled(text(
            lang,
            "command_clear_empty",
            "The conversation is already clean — there is nothing to start over.",
        )));
    }
    match state.pi.clear_chat(&state.db, chat).await {
        Ok(_) => Ok(CommandResponse {
            handled: true,
            text: text(
                lang,
                "command_cleared",
                "Started with a clean context. Memory was not touched — what I know about you stays.",
            ),
            failed: false,
            cleared: true,
            archived: false,
        }),
        Err(error) if error.downcast_ref::<crate::pi::Busy>().is_some() => Ok(handled(text(
            lang,
            "command_clear_busy",
            "I am still answering: send /stop first, then we start over.",
        ))),
        Err(error) => Ok(failed(fill(
            &text(
                lang,
                "command_clear_failed",
                "Could not start over: {reason}",
            ),
            &[("reason", &short_error(&error.to_string()))],
        ))),
    }
}

async fn archive(
    state: &AppState,
    user: &app_user::Model,
    chat: Option<&chat::Model>,
    lang: &str,
) -> anyhow::Result<CommandResponse> {
    let Some(chat) = chat else {
        return Ok(handled(text(
            lang,
            "command_archive_no_chat",
            "There is nothing to archive yet: the conversation has not started.",
        )));
    };
    if chat.owner_id != user.id {
        return match permissions::leave(&state.db, permissions::CHAT, chat.id, user.id).await {
            Ok(()) => {
                panel_events::emit_resync(&state.panel, user.id);
                Ok(handled(text(
                    lang,
                    "command_left_shared",
                    "Removed from your chats: your access to the shared conversation is gone.",
                )))
            }
            Err(error) => Ok(failed(fill(
                &text(
                    lang,
                    "command_leave_failed",
                    "Could not remove your access: {reason}",
                ),
                &[("reason", &short_error(&error.to_string()))],
            ))),
        };
    }
    let Some(item) = repo::panel_item_for_chat(&state.db, chat.id)
        .await
        .map_err(|error| anyhow::anyhow!(error))?
    else {
        return Ok(handled(text(
            lang,
            "command_archive_not_visible",
            "There is nothing to archive: this conversation is not in your sidebar.",
        )));
    };
    let was_archived = match repo::panel_item_state(&state.db, item.id, user.id).await {
        Ok(state) => state.is_some_and(|state| state.archived),
        Err(error) => {
            return Ok(failed(fill(
                &text(
                    lang,
                    "command_archive_failed",
                    "Could not archive: {reason}",
                ),
                &[("reason", &short_error(&error.to_string()))],
            )));
        }
    };
    if was_archived {
        return Ok(handled(text(
            lang,
            "command_archive_already",
            "This conversation is already archived.",
        )));
    }
    if let Err(error) = repo::set_panel_item_archived(&state.db, user.id, item.id, true).await {
        return Ok(failed(fill(
            &text(
                lang,
                "command_archive_failed",
                "Could not archive: {reason}",
            ),
            &[("reason", &short_error(&error.to_string()))],
        )));
    }
    if let Err(error) =
        panel_events::emit_item_for_user(state, user.id, item.id, ItemChange::Archived).await
    {
        tracing::error!(error = %error, "archive command bulletin");
    }
    Ok(CommandResponse {
        handled: true,
        text: text(
            lang,
            "command_archived",
            "Archived. The conversation is kept in Archived.",
        ),
        failed: false,
        cleared: false,
        archived: true,
    })
}

async fn stats(
    state: &AppState,
    user: &app_user::Model,
    chat: Option<&chat::Model>,
    lang: &str,
) -> anyhow::Result<CommandResponse> {
    let Some(chat) = chat else {
        return Ok(handled(text(
            lang,
            "command_stats_empty",
            "This chat has no messages yet.",
        )));
    };
    let statistics = match repo::chat_statistics(&state.db, chat.id).await {
        Ok(statistics) => statistics,
        Err(error) => {
            return Ok(failed(fill(
                &text(
                    lang,
                    "command_stats_failed",
                    "Could not calculate chat statistics: {reason}",
                ),
                &[("reason", &short_error(&error.to_string()))],
            )));
        }
    };
    if statistics.message_count() == 0 {
        return Ok(handled(text(
            lang,
            "command_stats_empty",
            "This chat has no messages yet.",
        )));
    }
    let timezone =
        plugin_engine::caller_with_timezone(user, state.config.default_timezone.as_deref())
            .timezone;
    let activity = statistics
        .last_activity
        .map(|at| format_activity(at, timezone.as_deref()))
        .unwrap_or_else(|| text(lang, "command_stats_unknown_time", "unknown"));
    let mut lines = vec![
        fill(
            &text(
                lang,
                "command_stats_messages",
                "Messages: {count} (yours {user}, from Icarus {assistant})",
            ),
            &[
                ("count", &format_number(statistics.message_count())),
                ("user", &format_number(statistics.user_messages)),
                ("assistant", &format_number(statistics.assistant_messages)),
            ],
        ),
        fill(
            &text(lang, "command_stats_last_activity", "Last activity: {time}"),
            &[("time", &activity)],
        ),
    ];
    if statistics.usage_messages > 0 {
        lines.push(fill(
            &text(
                lang,
                "command_stats_tokens",
                "Tokens: {total} (input {input}, output {output}, cache read {cache_read}, cache write {cache_write})",
            ),
            &[
                ("total", &format_number(statistics.total_tokens)),
                ("input", &format_number(statistics.input_tokens)),
                ("output", &format_number(statistics.output_tokens)),
                ("cache_read", &format_number(statistics.cache_read_tokens)),
                ("cache_write", &format_number(statistics.cache_write_tokens)),
            ],
        ));
        if statistics.models.is_empty() {
            lines.push(text(
                lang,
                "command_stats_no_models",
                "Models: none recorded",
            ));
        } else {
            lines.push(fill(
                &text(lang, "command_stats_models", "Models: {models}"),
                &[("models", &statistics.models.join(", "))],
            ));
        }
        if statistics.cost_messages == 0 {
            lines.push(text(
                lang,
                "command_stats_cost_unknown",
                "Cost: not recorded",
            ));
        } else if statistics.cost_messages < statistics.usage_messages {
            let cost = statistics.cost_usd.unwrap_or_default();
            lines.push(fill(
                &text(
                    lang,
                    "command_stats_cost_partial",
                    "Cost: {cost} recorded (some turns had no pricing)",
                ),
                &[("cost", &format_cost(cost))],
            ));
        } else {
            let cost = statistics.cost_usd.unwrap_or_default();
            lines.push(fill(
                &text(lang, "command_stats_cost", "Cost: {cost}"),
                &[("cost", &format_cost(cost))],
            ));
        }
    } else {
        lines.push(text(
            lang,
            "command_stats_no_usage",
            "No token usage recorded yet.",
        ));
    }
    Ok(handled(lines.join("\n")))
}

fn format_activity(at: DateTime<Utc>, timezone: Option<&str>) -> String {
    let zone = timezone
        .and_then(|zone| zone.parse::<chrono_tz::Tz>().ok())
        .unwrap_or(chrono_tz::Tz::UTC);
    let local = at.with_timezone(&zone);
    format!("{} ({})", local.format("%Y-%m-%d %H:%M"), zone.name())
}

fn format_number(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if value < 0 {
        out.push('-');
    }
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn format_cost(cost: f64) -> String {
    if !cost.is_finite() || cost <= 0.0 {
        "$0.00".to_owned()
    } else if cost >= 1.0 {
        format!("${cost:.2}")
    } else if cost >= 0.01 {
        format!("${cost:.3}")
    } else {
        format!("${cost:.4}")
    }
}

async fn plugin_command(
    state: &AppState,
    user: &app_user::Model,
    chat: Option<&chat::Model>,
    command: ParsedCommand,
    lang: &str,
) -> anyhow::Result<CommandResponse> {
    let access = crate::access::level(user);
    let Some((plugin, plugin_command)) = state.plugins.command(&command.name) else {
        if command.args.is_empty() {
            return Ok(handled(text(
                lang,
                "command_unknown",
                "I do not know that command.",
            )));
        }
        return Ok(not_handled());
    };
    if !state.plugins.enabled(plugin.id()) || plugin_command.min_access > access {
        return Ok(failed(text(
            lang,
            "command_unavailable",
            "That command is not available right now.",
        )));
    }
    let caller =
        plugin_engine::caller_with_timezone(user, state.config.default_timezone.as_deref());
    let chat_ref = chat.map(|chat| ChatRef {
        id: chat.id,
        owner_id: chat.owner_id,
        title: chat.title.clone(),
        private: chat.private,
    });
    match state
        .plugins
        .call_command(&command.name, command.args, Some(caller), access, chat_ref)
        .await
    {
        Ok(out) => Ok(CommandResponse {
            handled: true,
            text: out.text,
            failed: out.failed,
            cleared: false,
            archived: false,
        }),
        Err(error) => Ok(failed(fill(
            &text(lang, "command_failed", "The command failed: {reason}"),
            &[("reason", &short_error(&error.to_string()))],
        ))),
    }
}

fn short_error(error: &str) -> String {
    let clean = error.split_whitespace().collect::<Vec<_>>().join(" ");
    clean.chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_whole_message_commands_only() {
        assert_eq!(
            parse_command("  /compact keep dates  "),
            Some(ParsedCommand {
                name: "compact".to_owned(),
                args: "keep dates".to_owned(),
            })
        );
        assert_eq!(
            parse_command("/STOP@the_icarus_bot"),
            Some(ParsedCommand {
                name: "stop".to_owned(),
                args: String::new(),
            })
        );
        assert_eq!(parse_command("/etc/hosts"), None);
        assert_eq!(parse_command("run /compact later"), None);
        assert_eq!(parse_command("/"), None);
        assert_eq!(parse_command("/compact@"), None);
    }
}
