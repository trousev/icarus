//! Materialize pi's on-disk session file from the canonical PostgreSQL history.
//!
//! PostgreSQL owns the conversation. pi's session file is derived harness state: it may be
//! missing after an import, a lost data directory, a restore from a database backup or an
//! upgraded pi version. Before pi starts, the file for the active session id must exist and
//! contain the database history; otherwise pi would start a fresh session with the same id and
//! the next snapshot would overwrite the conversation.
//!
//! The JSONL format is pi's internal storage format. It is pinned by `pi.version` and the
//! product image; `pi_bridge` checks the materialized file against the real current pi.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

/// pi's current session schema version (1.8.0 at the time of writing).
pub const FORMAT_VERSION: u32 = 3;
/// The working directory of the pi container; the session header must carry it, because pi
/// filters session lookup by the header's cwd when `--session-dir` is used.
pub const CONTAINER_CWD: &str = "/workspace";

pub enum EnsureOutcome {
    /// A non-empty session file for this session id already exists.
    Existing,
    /// A session file was written from the database history.
    Restored,
    /// There is no history to restore (a new chat).
    Empty,
}

/// File names pi and the test fake use for one session id.
fn belongs_to_session(name: &str, session_id: &str) -> bool {
    let Some(stem) = name
        .strip_suffix(".jsonl")
        .or_else(|| name.strip_suffix(".json"))
    else {
        return false;
    };
    stem == session_id || stem.ends_with(&format!("_{session_id}"))
}

#[derive(Debug)]
enum FileState {
    Messages(Vec<Value>),
    Empty,
    Invalid,
}

/// Inspect one session file: parseable session header with the expected id, and the message
/// payloads it actually contains (system messages excluded).
fn inspect(path: &Path, session_id: &str) -> FileState {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return FileState::Invalid;
    };
    let messages: Vec<Value>;
    if path.extension().and_then(|ext| ext.to_str()) == Some("json") {
        // The test fake and old files: a JSON array of messages.
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            return FileState::Invalid;
        };
        let Some(list) = value.as_array() else {
            return FileState::Invalid;
        };
        messages = list
            .iter()
            .filter(|message| message.is_object())
            .filter(|message| {
                message["role"]
                    .as_str()
                    .is_some_and(|role| role != "system")
            })
            .cloned()
            .collect();
    } else {
        let mut header_ok = false;
        let mut collected = Vec::new();
        for line in raw.lines().map(str::trim).filter(|line| !line.is_empty()) {
            let Ok(entry) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if !header_ok {
                header_ok = entry["type"] == "session"
                    && entry["id"].as_str() == Some(session_id)
                    && entry["version"].as_u64().is_some();
                continue;
            }
            if entry["type"] == "message"
                && entry["message"].is_object()
                && entry["message"]["role"]
                    .as_str()
                    .is_some_and(|role| role != "system")
            {
                collected.push(entry["message"].clone());
            }
        }
        if !header_ok {
            return FileState::Invalid;
        }
        messages = collected;
    }
    if messages.is_empty() {
        FileState::Empty
    } else {
        FileState::Messages(messages)
    }
}

fn same_message(left: &Value, right: &Value) -> bool {
    if left["role"] != right["role"] || left["content"] != right["content"] {
        return false;
    }
    let normalized = |value: &Value| {
        value.as_i64().map(|timestamp| {
            if timestamp < 1_000_000_000_000 {
                timestamp * 1000
            } else {
                timestamp
            }
        })
    };
    match (
        normalized(&left["timestamp"]),
        normalized(&right["timestamp"]),
    ) {
        (Some(left), Some(right)) => left == right,
        _ => true,
    }
}

/// A usable session file must start with the stored history (it may be ahead of the last
/// database snapshot, for example after a crash mid-turn, but must never lag behind it).
fn contains_stored_history(file_messages: &[Value], stored: &[Value]) -> bool {
    let expected: Vec<&Value> = stored
        .iter()
        .filter(|message| {
            message.is_object()
                && !message["role"]
                    .as_str()
                    .is_some_and(|role| role == "system" || role == "divider" || role.is_empty())
        })
        .collect();
    if file_messages.len() < expected.len() {
        return false;
    }
    expected
        .iter()
        .enumerate()
        .all(|(index, message)| same_message(&file_messages[index], message))
}

async fn quarantine(path: &Path) -> anyhow::Result<()> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("session");
    let stamp = Utc::now().timestamp_millis();
    let target = path.with_file_name(format!(
        "{name}.quarantine-{stamp}-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    tokio::fs::rename(path, &target)
        .await
        .with_context(|| format!("quarantining {} to {}", path.display(), target.display()))?;
    tracing::warn!(
        from = %path.display(),
        to = %target.display(),
        "moved an unusable pi session file aside"
    );
    Ok(())
}

/// Move the given session files out of pi's sight so the next start restores from the DB.
pub async fn quarantine_files(paths: &[PathBuf]) -> anyhow::Result<()> {
    for path in paths {
        quarantine(path).await?;
    }
    Ok(())
}

fn message_timestamp_ms(message: &Value) -> Option<i64> {
    let timestamp = message["timestamp"].as_i64()?;
    Some(if timestamp < 1_000_000_000_000 {
        timestamp * 1000
    } else {
        timestamp
    })
}

fn iso_millis(timestamp_ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(timestamp_ms)
        .unwrap_or_else(Utc::now)
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Build a linear current-version pi session JSONL from database message payloads.
/// Returns the file content and the number of message entries.
pub fn build_session_jsonl(session_id: &str, messages: &[Value]) -> (String, usize) {
    let usable: Vec<&Value> = messages
        .iter()
        .filter(|message| {
            let role = message["role"].as_str().unwrap_or_default();
            message.is_object() && !role.is_empty() && role != "system" && role != "divider"
        })
        .collect();
    let now = Utc::now().timestamp_millis();
    let timestamps: Vec<i64> = usable
        .iter()
        .map(|message| message_timestamp_ms(message).unwrap_or(now))
        .collect();
    let header_time = timestamps.iter().min().copied().unwrap_or(now);
    let header = json!({
        "type": "session",
        "version": FORMAT_VERSION,
        "id": session_id,
        "timestamp": iso_millis(header_time),
        "cwd": CONTAINER_CWD,
    });
    let mut content = serde_json::to_string(&header).expect("session header serializes");
    content.push('\n');

    let mut previous: Option<String> = None;
    for (index, message) in usable.iter().enumerate() {
        let entry_id = format!("{:08x}", index + 1);
        let entry = json!({
            "type": "message",
            "id": entry_id,
            "parentId": previous,
            "timestamp": iso_millis(timestamps[index]),
            "message": message,
        });
        content.push_str(&serde_json::to_string(&entry).expect("session entry serializes"));
        content.push('\n');
        previous = Some(entry_id);
    }
    (content, usable.len())
}

/// Ensure `<sessions_dir>` holds a usable session file for `session_id` when the database has
/// history for it. Corrupt or empty-but-expected-to-have-history files are quarantined.
pub async fn ensure_session_file(
    sessions_dir: &Path,
    session_id: &str,
    messages: &[Value],
) -> anyhow::Result<EnsureOutcome> {
    tokio::fs::create_dir_all(sessions_dir)
        .await
        .with_context(|| format!("session directory {}", sessions_dir.display()))?;

    let mut matching: Vec<PathBuf> = Vec::new();
    let mut entries = tokio::fs::read_dir(sessions_dir)
        .await
        .with_context(|| format!("reading {}", sessions_dir.display()))?;
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if belongs_to_session(name, session_id) {
            matching.push(path);
        }
    }
    matching.sort();

    let states: Vec<(PathBuf, FileState)> = matching
        .iter()
        .map(|path| (path.clone(), inspect(path, session_id)))
        .collect();
    let has_history = messages.iter().any(|message| {
        let role = message["role"].as_str().unwrap_or_default();
        message.is_object() && !role.is_empty() && role != "system" && role != "divider"
    });
    if has_history {
        let mut matched: Option<usize> = None;
        for (index, (_, state)) in states.iter().enumerate() {
            if let FileState::Messages(file_messages) = state
                && contains_stored_history(file_messages, messages)
            {
                matched = Some(index);
                break;
            }
        }
        if let Some(keep) = matched {
            // A matching session is already there. Remove empty, invalid or stale duplicates
            // that could win pi's directory scan instead of the real one.
            for (index, (path, _)) in states.iter().enumerate() {
                if index != keep {
                    quarantine(path).await?;
                }
            }
            return Ok(EnsureOutcome::Existing);
        }
    }

    // No database history or no file matching it: a leftover must not let pi resume stale
    // state, and a lagging/corrupt file is moved aside before writing the stored history.
    for (path, state) in &states {
        tracing::warn!(
            file = %path.display(),
            state = ?state,
            "pi session file is not usable for the stored history; moving it aside"
        );
        quarantine(path).await?;
    }
    if !has_history {
        return Ok(EnsureOutcome::Empty);
    }

    let (content, entries) = build_session_jsonl(session_id, messages);
    if entries == 0 {
        return Ok(EnsureOutcome::Empty);
    }
    let header_time = messages
        .iter()
        .filter_map(message_timestamp_ms)
        .min()
        .unwrap_or_else(|| Utc::now().timestamp_millis());
    let file_timestamp = iso_millis(header_time).replace([':', '.'], "-");
    let path = sessions_dir.join(format!("{file_timestamp}_{session_id}.jsonl"));
    let tmp = sessions_dir.join(format!(
        ".{session_id}.restore-{}.tmp",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    tokio::fs::write(&tmp, content)
        .await
        .with_context(|| format!("writing restored pi session {}", tmp.display()))?;
    if let Err(error) = tokio::fs::rename(&tmp, &path).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        bail!(
            "restored pi session could not be placed at {}: {error}",
            path.display()
        );
    }
    tracing::info!(
        session = session_id,
        file = %path.display(),
        messages = entries,
        "restored the pi session file from PostgreSQL"
    );
    Ok(EnsureOutcome::Restored)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_a_v3_linear_session_from_messages() {
        let messages = vec![
            json!({"role": "system", "content": "stale prompt"}),
            json!({"role": "user", "content": "hello", "timestamp": 1762768800000i64}),
            json!({
                "role": "assistant",
                "content": [{"type": "text", "text": "hi"}],
                "timestamp": 1762768860000i64
            }),
        ];
        let (raw, count) = build_session_jsonl("sess-1", &messages);
        assert_eq!(count, 2);
        let lines: Vec<Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["type"], "session");
        assert_eq!(lines[0]["version"], FORMAT_VERSION);
        assert_eq!(lines[0]["id"], "sess-1");
        assert_eq!(lines[0]["cwd"], CONTAINER_CWD);
        assert_eq!(lines[1]["type"], "message");
        assert_eq!(lines[1]["parentId"], Value::Null);
        assert_eq!(lines[1]["message"]["content"], "hello");
        assert_eq!(lines[2]["parentId"], lines[1]["id"]);
        assert_eq!(lines[2]["message"]["content"][0]["text"], "hi");
    }

    #[tokio::test]
    async fn restores_missing_empty_and_corrupt_files() {
        let dir = std::env::temp_dir().join(format!("icarus-pi-session-{}", Uuid::new_v4()));
        let messages = vec![
            json!({"role": "user", "content": "old", "timestamp": 1762768800000i64}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "answer"}], "timestamp": 1762768860000i64}),
        ];
        assert!(matches!(
            ensure_session_file(&dir, "sess-1", &messages)
                .await
                .unwrap(),
            EnsureOutcome::Restored
        ));
        let files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1);
        assert!(files[0].to_string_lossy().ends_with("_sess-1.jsonl"));
        assert!(matches!(
            ensure_session_file(&dir, "sess-1", &messages)
                .await
                .unwrap(),
            EnsureOutcome::Existing
        ));

        // A valid header with no messages must not hide the database history.
        let empty = dir.join("2026-01-01T00-00-00-000Z_sess-2.jsonl");
        std::fs::write(
            &empty,
            format!("{}\n", json!({"type":"session","version":3,"id":"sess-2","timestamp":"2026-01-01T00:00:00.000Z","cwd":"/workspace"})),
        )
        .unwrap();
        assert!(matches!(
            ensure_session_file(&dir, "sess-2", &messages)
                .await
                .unwrap(),
            EnsureOutcome::Restored
        ));

        // Corrupt data is quarantined and replaced.
        let broken = dir.join("broken_sess-3.jsonl");
        std::fs::write(&broken, "{not json").unwrap();
        assert!(matches!(
            ensure_session_file(&dir, "sess-3", &messages)
                .await
                .unwrap(),
            EnsureOutcome::Restored
        ));
        let quarantined = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("broken_sess-3.jsonl.quarantine-"))
            .count();
        assert_eq!(quarantined, 1);

        // A non-empty file that lags behind the database is truncated history: rebuild it.
        let truncated = dir.join("truncated_sess-4.jsonl");
        let only_first = json!({
            "type": "message",
            "id": "00000001",
            "parentId": null,
            "timestamp": "2025-11-10T10:00:00.000Z",
            "message": messages[0],
        });
        std::fs::write(
            &truncated,
            format!(
                "{}\n{}\n",
                json!({"type":"session","version":3,"id":"sess-4","timestamp":"2025-11-10T10:00:00.000Z","cwd":"/workspace"}),
                only_first
            ),
        )
        .unwrap();
        assert!(matches!(
            ensure_session_file(&dir, "sess-4", &messages)
                .await
                .unwrap(),
            EnsureOutcome::Restored
        ));

        // A leftover file is not trusted when PostgreSQL has no history for the session.
        let stale = dir.join("stale_sess-5.jsonl");
        std::fs::write(
            &stale,
            format!(
                "{}\n{}\n",
                json!({"type":"session","version":3,"id":"sess-5","timestamp":"2025-11-10T10:00:00.000Z","cwd":"/workspace"}),
                json!({"type":"message","id":"00000001","parentId":null,"timestamp":"2025-11-10T10:00:00.000Z","message":messages[0]})
            ),
        )
        .unwrap();
        assert!(matches!(
            ensure_session_file(&dir, "sess-5", &[]).await.unwrap(),
            EnsureOutcome::Empty
        ));
        assert!(
            !std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .any(|name| name.ends_with("_sess-5.jsonl"))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
