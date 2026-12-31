//! pi as the harness: one container per conversation, JSONL RPC over stdio.
//!
//! `Pi` is a registry (`chat_id -> PiSession`). The first turn starts a pi container with
//! `--session-id` and `--session-dir`; later turns reuse the live container, and if it has
//! died they start a new one with the same id (the session history is on disk and survives a restart).
//! One turn per conversation: `try_turn` does not let a second request start (409).
//!
//! The reader task reads stdout all the time: `response` routes to pending requests, the other
//! events go to the broadcast. The extension writes a history snapshot to `/sessions/history.json`
//! and the service reads it after `agent_settled` and saves it to PostgreSQL. Limits, idle-kill and
//! cleanup of orphaned containers live in the watchdog, not on every HTTP turn.
//!
//! The container is started only through `ContainerRuntime`: Docker in production,
//! a fake in tests. There is no fallback to running pi on the host.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
    sync::{Mutex, broadcast, oneshot},
};
use uuid::Uuid;

use icarus_core::{ChatTurnState, QueuedMessage};
use icarus_plugin_api::ChatRef;
use icarus_plugin_host::Host;

use crate::{
    config::Config,
    container::{
        BRIDGE_PATH, BRIDGE_SOCKET_PATH, CONTAINER_PREFIX, ContainerInfo, ContainerRuntime,
        ContainerSpec, EXTENSION_PATH, volume_mountpoint,
    },
    entity::{ai_provider, ai_provider_model, chat, chat_message, pi_instance},
    keys::{Actor, Feature, Module, Owner, Vault},
    plugin_engine, providers, repo,
};

pub struct Pi {
    runtime: Arc<dyn ContainerRuntime>,
    image: String,
    started_at: DateTime<Utc>,
    diagnostics: std::sync::Mutex<DiagnosticsState>,
    /// `icarus-pi-<tag>-`: the names of this installation's containers. The tag keeps the cleanup
    /// of a crashed run away from another installation on the same docker daemon — another data
    /// directory, and a chat id alone does not tell them apart (a copy of the database keeps them).
    container_prefix: String,
    /// Clean up only this installation's containers (`ICARUS_PI_ORPHANS=all` opts into the
    /// host-wide cleanup for installations that own the whole Docker daemon).
    orphans_own: bool,
    data_dir: PathBuf,
    /// The same data as the host docker sees it: named volume mountpoints, not our paths.
    host_data_dir: PathBuf,
    uid: u32,
    gid: u32,
    /// The plugin host, once the service has built it: sessions, extensions and the bridge.
    host: Mutex<Option<Arc<Host>>>,
    /// The unix socket the bridge calls. `None` when the service does not serve one.
    bridge_socket: Option<PathBuf>,
    /// The old global timezone from `config.yaml`, until a profile saves its own.
    default_timezone: Option<String>,
    /// Provider keys: a container gets one at start, sealed until that moment.
    keys: Arc<Vault>,
    /// Chats with a turn running: a second request does not start pi.
    turns: Arc<StdMutex<TurnTable>>,
    /// Messages waiting for the running turn of a chat, in order.
    queues: StdMutex<HashMap<Uuid, VecDeque<QueuedTurn>>>,
    /// The cancel flag of the turn each chat is currently stopping.
    stopping: StdMutex<HashMap<Uuid, Arc<AtomicBool>>>,
    /// The event log of the turn in each conversation, for a panel that reloaded mid-answer.
    live: Mutex<HashMap<Uuid, Arc<LiveTurn>>>,
    sessions: Mutex<HashMap<Uuid, Arc<PiSession>>>,
    /// Lifecycle lock: limits and start/stop must not overtake each other.
    lifecycle: Mutex<()>,
}

/// One turn per conversation at a time; each turn carries a cancellation flag.
#[derive(Default)]
struct TurnTable {
    running: HashSet<Uuid>,
    cancel: HashMap<Uuid, Arc<AtomicBool>>,
}

/// A message waiting for the chat's running turn to finish.
#[derive(Clone, Debug)]
pub struct QueuedTurn {
    pub id: Uuid,
    pub text: String,
    pub attachment_ids: Vec<Uuid>,
    pub created_at: i64,
}

impl QueuedTurn {
    fn view(&self) -> QueuedMessage {
        QueuedMessage {
            id: self.id.to_string(),
            text: self.text.clone(),
            attachment_ids: self.attachment_ids.iter().map(Uuid::to_string).collect(),
            created_at: self.created_at,
        }
    }
}

/// The queue already holds as many messages as a chat allows.
pub struct QueueFull;

/// How many messages may wait behind a running reply.
pub const MAX_QUEUE: usize = 10;

/// The last results of the service's own periodic work, for the admin page.
struct DiagnosticsState {
    startup: icarus_core::StartupStatus,
    watchdog: icarus_core::RunStatus,
}

/// Token usage of a turn — from `get_session_stats`; zeros when pi does not report it.
#[derive(Debug, Default, Clone, Copy)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

/// What a turn shows the panel as it arrives. Text is the visible answer, thinking is
/// reasoning, Tool* are tool calls and their results.
#[derive(Debug, Clone)]
pub enum TurnEvent {
    Text(String),
    Thinking(String),
    ToolStart {
        id: String,
        name: String,
        arg: String,
    },
    ToolUpdate {
        id: String,
        result: Option<String>,
        details: Option<Value>,
    },
    ToolEnd {
        id: String,
        result: String,
        is_error: bool,
        details: Option<Value>,
    },
}

/// One event of a live turn as a reconnecting client sees it: the turn events and its ending.
#[derive(Clone, Debug)]
pub enum LiveEvent {
    Turn(TurnEvent),
    Done,
    Stopped,
    Error(String),
}

impl LiveEvent {
    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Done | Self::Stopped | Self::Error(_))
    }
}

/// What one pi turn returned: usage, whether the person stopped it, and whether pi accepted the
/// prompt before it was cancelled.
#[derive(Debug, Clone, Copy, Default)]
pub struct TurnResult {
    pub usage: Usage,
    pub aborted: bool,
    pub started: bool,
}

/// The event log of the turn running in one conversation. A panel that reloaded replays `seen`
/// and then follows `events`, so the answer keeps streaming into the new page.
pub struct LiveTurn {
    events: broadcast::Sender<LiveEvent>,
    seen: std::sync::Mutex<Vec<LiveEvent>>,
}

impl LiveTurn {
    fn new() -> Self {
        let (events, _) = broadcast::channel(4096);
        Self {
            events,
            seen: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Keep the event for the clients that come later and hand it to the ones already here.
    pub fn publish(&self, event: LiveEvent) {
        let mut seen = self.seen.lock().expect("live turn log");
        let _ = self.events.send(event.clone());
        seen.push(event);
    }

    /// Everything so far, and the subscription that continues it. The lock makes the handover
    /// exact: an event is either in `seen` or arrives on the receiver, never both and never neither.
    pub fn attach(&self) -> (Vec<LiveEvent>, broadcast::Receiver<LiveEvent>) {
        let seen = self.seen.lock().expect("live turn log");
        let events = self.events.subscribe();
        (seen.clone(), events)
    }
}

/// An image for pi's vision input: base64 without the data prefix.
#[derive(Debug, Clone)]
pub struct ImageInput {
    pub data: String,
    pub mime_type: String,
}

/// The file the extension writes: `{"sessionId": "...", "messages": [...]}`.
#[derive(Deserialize)]
struct History {
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    messages: Vec<Value>,
}

/// Merge messages from a newer session file into the accumulated list. A new file may hold
/// only the messages from the resumed turn or a full copy of the history; match the longest
/// suffix/prefix overlap so neither duplicates nor loses anything.
fn merge_messages(target: &mut Vec<Value>, incoming: Vec<Value>) {
    if incoming.is_empty() {
        return;
    }
    if target.is_empty() {
        *target = incoming;
        return;
    }
    let max = target.len().min(incoming.len());
    let overlap = (0..=max)
        .rev()
        .find(|&count| count == 0 || target[target.len() - count..] == incoming[..count])
        .unwrap_or(0);
    target.extend(incoming.into_iter().skip(overlap));
}

/// Read pi messages from a session file: JSONL records (`type: "message"`) or the test fake's
/// JSON array. A truncated line from a process killed mid-write is skipped.
fn parse_session_messages(path: &Path, raw: &str) -> Vec<Value> {
    if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
        raw.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|entry| entry["type"] == "message")
            .filter_map(|entry| entry.get("message").cloned())
            .filter(Value::is_object)
            .collect()
    } else {
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            return Vec::new();
        };
        if let Some(messages) = value.as_array() {
            messages.clone()
        } else {
            value["messages"].as_array().cloned().unwrap_or_default()
        }
    }
}

fn message_timestamp(message: &Value) -> Option<i64> {
    let timestamp = message["timestamp"].as_i64()?;
    Some(if timestamp < 1_000_000_000_000 {
        timestamp * 1000
    } else {
        timestamp
    })
}

fn message_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// Text as it is stored in PostgreSQL after NUL sanitization, for comparisons with snapshots
/// that still carry the raw pi strings.
fn stored_text(text: &str) -> String {
    text.replace('\0', "\u{FFFD}")
}

/// Whether two messages have the same role and content, regardless of their timestamps.
/// pi stores user text as an array of content parts while the optimistic database row has a
/// plain string; those are the same message and must not look like lost history. Both sides are
/// normalized the same way as the database payload so a NUL in a tool result cannot look lost.
fn same_history_content(left: &Value, right: &Value) -> bool {
    if left["role"] != right["role"] {
        return false;
    }
    let left_content = crate::repo::sanitize_pg_json(left["content"].clone());
    let right_content = crate::repo::sanitize_pg_json(right["content"].clone());
    if left_content == right_content {
        return true;
    }
    if left["role"] != "user" {
        return false;
    }
    let one_is_string =
        matches!(left_content, Value::String(_)) != matches!(right_content, Value::String(_));
    let all_text = |content: &Value| match content {
        Value::String(_) => true,
        Value::Array(parts) => parts
            .iter()
            .all(|part| part["type"].as_str() == Some("text") && part["text"].is_string()),
        _ => false,
    };
    if all_text(&left_content) && all_text(&right_content) || one_is_string {
        content_text(&left_content) == content_text(&right_content)
    } else {
        false
    }
}

/// Whether two message snapshots describe the same conversation turn. Timestamps are compared
/// when both carry one; content and role are the stable identity across pi versions.
fn same_history_message(left: &Value, right: &Value) -> bool {
    if !same_history_content(left, right) {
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

/// Fill the fields a stored payload may lack (legacy/imported rows) the same way everywhere.
fn normalized_stored_message(row: chat_message::Model) -> Value {
    let mut payload = row.payload;
    if payload["role"].is_null() {
        payload["role"] = json!(row.role);
    }
    if payload["timestamp"].is_null() {
        payload["timestamp"] = json!(row.created_at.timestamp_millis());
    }
    payload
}

/// Merge the session file's messages into the stored history, keeping the stored order and
/// multiplicity. The file may be a stale prefix of the database or extend the database with
/// the current turn (or only hold the current turn after a resume).
fn merge_salvaged_history(stored: &[Value], partial: Vec<Value>) -> Vec<Value> {
    if partial.is_empty() {
        return stored.to_vec();
    }
    if partial.len() <= stored.len()
        && partial
            .iter()
            .enumerate()
            .all(|(index, message)| same_history_content(&stored[index], message))
    {
        return stored.to_vec();
    }
    let max = stored.len().min(partial.len());
    let overlap = (0..=max)
        .rev()
        .find(|&count| {
            count == 0
                || (0..count).all(|index| {
                    same_history_content(&stored[stored.len() - count + index], &partial[index])
                })
        })
        .unwrap_or(0);
    let mut merged = stored.to_vec();
    merged.extend(partial.into_iter().skip(overlap));
    merged
}

/// The chat already has a running turn or compaction; commands report it honestly.
#[derive(Debug)]
pub struct Busy;

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the chat is busy")
    }
}

impl std::error::Error for Busy {}

/// What `/compact` did: the token counts before and after, or "nothing to compact".
pub enum CompactOutcome {
    Compacted { before: u64, after: u64 },
    Nothing,
}

/// What `/clear` did: the new pi session id.
pub struct ClearOutcome {
    pub session_id: String,
}

#[derive(Clone)]
enum Event {
    Pi(Value),
    Exited,
}

/// What the reader task and the commands share.
struct Shared {
    pending: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    events: broadcast::Sender<Event>,
    dead: AtomicBool,
}

/// Clears a session's active-turn marker on every exit path.
struct ActiveTurnGuard<'a> {
    slot: &'a StdMutex<Option<Arc<AtomicBool>>>,
    flag: Arc<AtomicBool>,
}

impl<'a> ActiveTurnGuard<'a> {
    fn arm(slot: &'a StdMutex<Option<Arc<AtomicBool>>>, flag: Arc<AtomicBool>) -> Self {
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(flag.clone());
        Self { slot, flag }
    }
}

impl Drop for ActiveTurnGuard<'_> {
    fn drop(&mut self) {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &self.flag))
        {
            *slot = None;
        }
    }
}

/// A live pi container for one conversation.
pub struct PiSession {
    chat_id: Uuid,
    instance_id: Uuid,
    container_name: String,
    /// The pi session id; `/clear` replaces it without restarting the container.
    session_id: StdMutex<String>,
    history_path: PathBuf,
    shared: Arc<Shared>,
    stdin: Mutex<ChildStdin>,
    /// Serializes sending the prompt with an abort that arrives before it is written.
    start_gate: Mutex<()>,
    /// The cancel flag of the prompt currently running in pi, if any.
    active_turn: StdMutex<Option<Arc<AtomicBool>>>,
    /// The bridge token of this conversation: it dies with the session, so a stopped
    /// container leaves no valid token behind.
    _token: Option<BridgeToken>,
    /// Keeps the `docker run` process: `kill_on_drop` kills it with the session.
    _child: Child,
}

/// A bridge token that revokes itself on drop unless it has been handed to a live session.
struct BridgeToken {
    host: Arc<Host>,
    token: String,
}

impl BridgeToken {
    fn issue(host: Arc<Host>, chat_id: Uuid) -> Self {
        let token = host.issue_token(chat_id);
        Self { host, token }
    }

    fn as_str(&self) -> &str {
        &self.token
    }
}

impl Drop for BridgeToken {
    fn drop(&mut self) {
        self.host.revoke_token(&self.token);
    }
}

/// Checks whether a chat has a running turn without holding the whole `Pi` registry.
#[derive(Clone)]
pub struct BusyChecker {
    turns: Arc<StdMutex<TurnTable>>,
}

impl BusyChecker {
    pub fn is_busy(&self, chat_id: Uuid) -> bool {
        turn_busy(&self.turns, chat_id)
    }
}

/// Removes the chat from the running set when the turn ends.
pub struct TurnGuard {
    chat_id: Uuid,
    turns: Arc<StdMutex<TurnTable>>,
    cancel: Arc<AtomicBool>,
}

impl TurnGuard {
    /// The cancellation flag shared with the turn task.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        let mut turns = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        turns.running.remove(&self.chat_id);
        turns.cancel.remove(&self.chat_id);
    }
}

fn try_turn_lock(turns: &Arc<StdMutex<TurnTable>>, chat_id: Uuid) -> Option<TurnGuard> {
    let mut table = turns.lock().unwrap_or_else(|e| e.into_inner());
    if !table.running.insert(chat_id) {
        return None;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    table.cancel.insert(chat_id, cancel.clone());
    Some(TurnGuard {
        chat_id,
        turns: turns.clone(),
        cancel,
    })
}

fn turn_busy(turns: &StdMutex<TurnTable>, chat_id: Uuid) -> bool {
    turns
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .running
        .contains(&chat_id)
}

impl Pi {
    /// Resolves the host path behind `ICARUS_DATA_VOLUME`, if any: pi is started on the host
    /// docker, and a named volume is not a directory this process can point `docker run` at.
    pub async fn new(
        config: &Config,
        runtime: Arc<dyn ContainerRuntime>,
        keys: Arc<Vault>,
    ) -> anyhow::Result<Self> {
        let host_data_dir = match &config.data_volume {
            Some(volume) => volume_mountpoint(volume).await?,
            None => config.data_dir.clone(),
        };
        if let Some(volume) = &config.data_volume {
            tracing::info!(
                volume = %volume,
                path = %host_data_dir.display(),
                "pi mounts use the volume's host path"
            );
        }
        Ok(Self {
            runtime,
            image: config.pi_image.clone(),
            started_at: Utc::now(),
            diagnostics: std::sync::Mutex::new(DiagnosticsState {
                startup: icarus_core::StartupStatus {
                    at: None,
                    ok: None,
                    orphans_removed: 0,
                    instances_stopped: 0,
                    image_available: None,
                    error: None,
                },
                watchdog: icarus_core::RunStatus {
                    last_run_at: None,
                    last_ok: None,
                    last_duration_ms: None,
                    last_error: None,
                },
            }),
            container_prefix: format!(
                "{CONTAINER_PREFIX}{}-",
                container_tag(&config.data_dir, config.data_volume.as_deref())
            ),
            orphans_own: config.pi_orphans_own,
            data_dir: config.data_dir.clone(),
            host_data_dir,
            uid: config.uid,
            gid: config.gid,
            host: Mutex::new(None),
            bridge_socket: config.bridge_socket.clone(),
            default_timezone: config.default_timezone.clone(),
            keys,
            turns: Arc::new(StdMutex::new(TurnTable::default())),
            queues: StdMutex::new(HashMap::new()),
            stopping: StdMutex::new(HashMap::new()),
            live: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            lifecycle: Mutex::new(()),
        })
    }

    /// Hand the host to pi: called once, after the plugins are started.
    pub async fn attach(&self, host: Arc<Host>) {
        *self.host.lock().await = Some(host);
    }

    /// Take the conversation for a turn. `None` means a turn is already running and the caller answers 409.
    pub async fn try_turn(&self, chat_id: Uuid) -> Option<TurnGuard> {
        try_turn_lock(&self.turns, chat_id)
    }

    /// Take the next queued message and the turn lock atomically; `None` when the queue is empty or the chat is busy.
    pub fn start_queued(&self, chat_id: Uuid) -> Option<(TurnGuard, QueuedTurn)> {
        let mut queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
        if queues.get(&chat_id).is_none_or(VecDeque::is_empty) {
            return None;
        }
        let guard = try_turn_lock(&self.turns, chat_id)?;
        let item = queues.get_mut(&chat_id)?.pop_front()?;
        Some((guard, item))
    }

    /// Whether a turn is running in this chat. The panel needs it for the blinking dot.
    pub async fn is_busy(&self, chat_id: Uuid) -> bool {
        turn_busy(&self.turns, chat_id)
    }

    /// The current turn and queue state of a chat.
    pub fn chat_state(&self, chat_id: Uuid) -> ChatTurnState {
        let queue = self
            .queues
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&chat_id)
            .map(|items| items.iter().map(QueuedTurn::view).collect())
            .unwrap_or_default();
        let working = turn_busy(&self.turns, chat_id);
        let current = self
            .turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel
            .get(&chat_id)
            .cloned();
        let stopping = current.is_some_and(|flag| {
            self.stopping
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&chat_id)
                .is_some_and(|stopped| Arc::ptr_eq(stopped, &flag))
        });
        ChatTurnState {
            working,
            stopping,
            queue,
        }
    }

    /// Add a message to the tail of the chat's queue.
    pub fn enqueue(
        &self,
        chat_id: Uuid,
        text: String,
        attachment_ids: Vec<Uuid>,
    ) -> Result<QueuedTurn, QueueFull> {
        self.enqueue_at(chat_id, text, attachment_ids, false)
    }

    /// Add a message at the head of the queue: it runs next when the running reply is interrupted.
    pub fn enqueue_front(
        &self,
        chat_id: Uuid,
        text: String,
        attachment_ids: Vec<Uuid>,
    ) -> Result<QueuedTurn, QueueFull> {
        self.enqueue_at(chat_id, text, attachment_ids, true)
    }

    fn enqueue_at(
        &self,
        chat_id: Uuid,
        text: String,
        attachment_ids: Vec<Uuid>,
        front: bool,
    ) -> Result<QueuedTurn, QueueFull> {
        let mut queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
        let queue = queues.entry(chat_id).or_default();
        if queue.len() >= MAX_QUEUE {
            return Err(QueueFull);
        }
        let item = QueuedTurn {
            id: Uuid::new_v4(),
            text,
            attachment_ids,
            created_at: Utc::now().timestamp_millis(),
        };
        if front {
            queue.push_front(item.clone());
        } else {
            queue.push_back(item.clone());
        }
        Ok(item)
    }

    /// Remove one queued message; `None` when it is already gone.
    pub fn remove_queued(&self, chat_id: Uuid, item_id: Uuid) -> Option<QueuedTurn> {
        let mut queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
        let queue = queues.get_mut(&chat_id)?;
        let position = queue.iter().position(|item| item.id == item_id)?;
        queue.remove(position)
    }

    /// Move a queued message to the front so it runs immediately after the interrupted reply;
    /// returns it and its former position for a rollback if the interrupt fails.
    pub fn promote_queued(&self, chat_id: Uuid, item_id: Uuid) -> Option<(QueuedTurn, usize)> {
        let mut queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
        let queue = queues.get_mut(&chat_id)?;
        let position = queue.iter().position(|item| item.id == item_id)?;
        let item = queue.remove(position)?;
        queue.push_front(item.clone());
        Some((item, position))
    }

    /// Put a promoted message back at its former position when the interrupt failed.
    pub fn restore_queued_at(&self, chat_id: Uuid, item_id: Uuid, position: usize) {
        let mut queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
        let Some(queue) = queues.get_mut(&chat_id) else {
            return;
        };
        let Some(current) = queue.iter().position(|item| item.id == item_id) else {
            return;
        };
        let Some(item) = queue.remove(current) else {
            return;
        };
        let index = position.min(queue.len());
        queue.insert(index, item);
    }

    /// Take every queued message out of the chat; stopping restores them if the abort fails.
    pub fn take_queue(&self, chat_id: Uuid) -> Vec<QueuedTurn> {
        self.queues
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&chat_id)
            .map(Vec::from)
            .unwrap_or_default()
    }

    /// Put previously taken messages back in front of anything queued while stopping was in flight.
    pub fn restore_queue_front(&self, chat_id: Uuid, items: Vec<QueuedTurn>) {
        if items.is_empty() {
            return;
        }
        let mut queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
        let queue = queues.entry(chat_id).or_default();
        for item in items.into_iter().rev() {
            queue.push_front(item);
        }
    }

    /// Whether the chat's current turn is being stopped.
    pub fn is_stopping(&self, chat_id: Uuid) -> bool {
        let current = self
            .turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel
            .get(&chat_id)
            .cloned();
        current.is_some_and(|flag| {
            self.stopping
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&chat_id)
                .is_some_and(|stopped| Arc::ptr_eq(stopped, &flag))
        })
    }

    /// Mark the current turn as stopping. `None` when idle or already stopping; the returned
    /// flag identifies exactly this turn, never a later one.
    pub fn try_mark_stopping(&self, chat_id: Uuid) -> Option<Arc<AtomicBool>> {
        let current = self
            .turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel
            .get(&chat_id)
            .cloned()?;
        let mut stopping = self.stopping.lock().unwrap_or_else(|e| e.into_inner());
        if stopping
            .get(&chat_id)
            .is_some_and(|flag| Arc::ptr_eq(flag, &current))
        {
            return None;
        }
        stopping.insert(chat_id, current.clone());
        Some(current)
    }

    /// Clear the stopping mark only when it belongs to the turn that just ended.
    pub fn clear_stopping(&self, chat_id: Uuid, flag: &Arc<AtomicBool>) {
        let mut stopping = self.stopping.lock().unwrap_or_else(|e| e.into_inner());
        if stopping
            .get(&chat_id)
            .is_some_and(|current| Arc::ptr_eq(current, flag))
        {
            stopping.remove(&chat_id);
        }
    }

    /// A lightweight handle to the running-turn set that does not keep the pi registry alive.
    pub fn busy_checker(&self) -> BusyChecker {
        BusyChecker {
            turns: self.turns.clone(),
        }
    }

    /// Start the event log of a turn before it publishes anything.
    pub async fn open_live_turn(&self, chat_id: Uuid) -> Arc<LiveTurn> {
        let turn = Arc::new(LiveTurn::new());
        self.live.lock().await.insert(chat_id, turn.clone());
        turn
    }

    /// Ask pi to clear its internal queue and abort the turn identified by `expected`.
    pub async fn abort_chat(
        &self,
        chat_id: Uuid,
        expected: &Arc<AtomicBool>,
    ) -> anyhow::Result<()> {
        let current = self
            .turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel
            .get(&chat_id)
            .cloned();
        if !current.is_some_and(|flag| Arc::ptr_eq(&flag, expected)) {
            return Ok(());
        }
        let Some(session) = self.live(chat_id).await else {
            return Ok(());
        };
        session.abort(expected).await
    }

    /// `/compact` for a chat: take the turn lock, start pi when it is asleep, compact, save.
    pub async fn compact_chat(
        &self,
        db: &DatabaseConnection,
        chat: &chat::Model,
        instructions: Option<&str>,
    ) -> anyhow::Result<CompactOutcome> {
        let Some(_turn) = self.try_turn(chat.id).await else {
            return Err(Busy.into());
        };
        let session = self.session(db, chat).await?;
        session.compact(db, instructions).await
    }

    /// `/clear` for a chat: start a fresh pi session, point the chat at it, keep old history.
    pub async fn clear_chat(
        &self,
        db: &DatabaseConnection,
        chat: &chat::Model,
    ) -> anyhow::Result<ClearOutcome> {
        let Some(_turn) = self.try_turn(chat.id).await else {
            return Err(Busy.into());
        };
        let existing = repo::chat_history(db, chat.id).await?;
        let had_history = existing
            .iter()
            .any(|row| matches!(row.role.as_str(), "user" | "assistant"));
        let live = self.live(chat.id).await;
        let session_id = match &live {
            Some(session) => session.new_session().await?,
            None => uuid::Uuid::new_v4().to_string(),
        };
        repo::clear_chat_session(db, chat.id, &session_id, had_history).await?;
        Ok(ClearOutcome { session_id })
    }

    /// Whether anything is running in this chat (for `/stop`'s wording).
    pub async fn has_live_session(&self, chat_id: Uuid) -> bool {
        self.live(chat_id).await.is_some()
    }

    /// The turn running in this chat, if a reloaded panel can still join it.
    pub async fn live_turn(&self, chat_id: Uuid) -> Option<Arc<LiveTurn>> {
        self.live.lock().await.get(&chat_id).cloned()
    }

    /// The turn is over: its history is saved and new clients read it from the database.
    pub async fn finish_live_turn(&self, chat_id: Uuid) {
        self.live.lock().await.remove(&chat_id);
    }

    /// The live session of a conversation; a dead container is replaced by a new one with the same session id.
    /// Before starting it checks the limits and drops the longest idle instances.
    pub async fn session(
        &self,
        db: &DatabaseConnection,
        chat: &chat::Model,
    ) -> anyhow::Result<Arc<PiSession>> {
        if let Some(session) = self.live(chat.id).await {
            return Ok(session);
        }
        let _lifecycle = self.lifecycle.lock().await;
        // While we waited for the lock another turn of this conversation could start the session.
        if let Some(session) = self.live(chat.id).await {
            return Ok(session);
        }
        self.drop_dead(db, chat.id).await;

        let settings = repo::settings(db).await?;
        // A new instance: free a slot if we are exactly at the limit.
        self.enforce_caps(db, &settings, Some(chat.owner_id), true)
            .await?;

        let session = self.start(db, chat).await?;
        self.sessions.lock().await.insert(chat.id, session.clone());
        Ok(session)
    }

    fn cleanup_prefix(&self) -> &str {
        if self.orphans_own {
            &self.container_prefix
        } else {
            CONTAINER_PREFIX
        }
    }

    /// The name prefix of this installation's containers (`icarus-pi-<tag>-`).
    pub fn instance_prefix(&self) -> &str {
        &self.container_prefix
    }

    /// Remove the containers of the previous run, close their rows and check the image. By
    /// default only this installation's `icarus-pi-<tag>-*` containers are removed; `all` removes
    /// every `icarus-pi-*` (for an installation that owns the daemon). The database rows are
    /// closed even when Docker is down: a previous process cannot own them anyway.
    pub async fn cleanup_stale(&self, db: &DatabaseConnection) -> anyhow::Result<()> {
        let at = Utc::now().to_rfc3339();
        let mut errors = Vec::new();
        let removed = match self.runtime.remove_orphans(self.cleanup_prefix()).await {
            Ok(count) => count,
            Err(error) => {
                errors.push(format!("container cleanup: {error:#}"));
                0
            }
        };
        let stopped = match repo::stop_running(db, "restart").await {
            Ok(count) => count,
            Err(error) => {
                errors.push(format!("database cleanup: {error:#}"));
                0
            }
        };
        if stopped > 0 {
            tracing::info!(
                count = stopped,
                "pi instances of the previous run marked stopped"
            );
        }
        let image = match self.runtime.image(&self.image).await {
            Ok(()) => Ok(()),
            Err(error) => Err(format!("{error:#}")),
        };
        if let Err(error) = &image {
            errors.push(format!("image: {error}"));
        }
        let ok = errors.is_empty();
        let error = (!errors.is_empty()).then(|| errors.join("; "));
        {
            let mut diagnostics = self
                .diagnostics
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            diagnostics.startup = icarus_core::StartupStatus {
                at: Some(at),
                ok: Some(ok),
                orphans_removed: removed,
                instances_stopped: stopped as usize,
                image_available: Some(image.is_ok()),
                error: error.clone(),
            };
        }
        match error {
            Some(error) => bail!(error),
            None => Ok(()),
        }
    }

    /// One watchdog tick: idle-kill, reconcile dead containers, remove orphaned containers, limits.
    pub async fn watchdog_once(&self, db: &DatabaseConnection) -> anyhow::Result<()> {
        let started = Instant::now();
        let result = self.watchdog_tick(db).await;
        let mut diagnostics = self
            .diagnostics
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        diagnostics.watchdog = icarus_core::RunStatus {
            last_run_at: Some(Utc::now().to_rfc3339()),
            last_ok: Some(result.is_ok()),
            last_duration_ms: Some(started.elapsed().as_millis() as u64),
            last_error: result.as_ref().err().map(|error| format!("{error:#}")),
        };
        result
    }

    async fn watchdog_tick(&self, db: &DatabaseConnection) -> anyhow::Result<()> {
        let settings = repo::settings(db).await?;
        let idle_timeout = chrono::Duration::from_std(settings.idle_timeout)?;
        let _lifecycle = self.lifecycle.lock().await;

        let open = repo::running_instances(db).await?;
        for instance in &open {
            if Utc::now() - instance.last_active_at >= idle_timeout {
                self.stop(db, instance, "idle").await?;
                continue;
            }
            if self.live(instance.chat_id).await.is_some() {
                continue;
            }
            // No row in the registry: the container could have died on its own or been left by a crash.
            match self.runtime.running(&instance.container_name).await {
                Ok(true) => self.stop(db, instance, "exited").await?,
                Ok(false) => {
                    repo::stop_instance(db, instance.id, "exited").await?;
                    self.sessions.lock().await.remove(&instance.chat_id);
                }
                Err(error) => {
                    tracing::warn!(container = %instance.container_name, error = %error, "watchdog: docker ps");
                }
            }
        }

        // A container of ours without an open row is garbage: a failed remove, a lost registry or
        // a crashed start. Live containers always have their row inserted before `docker run`.
        let open_names: HashSet<String> = open
            .iter()
            .map(|instance| instance.container_name.clone())
            .collect();
        match self.runtime.list(self.cleanup_prefix()).await {
            Ok(containers) => {
                for container in containers {
                    if !open_names.contains(&container.name) {
                        if let Err(error) = self.runtime.remove(&container.name).await {
                            tracing::warn!(
                                container = %container.name,
                                error = %error,
                                "watchdog: could not remove orphan container"
                            );
                        } else {
                            tracing::info!(container = %container.name, "watchdog removed orphan container");
                        }
                    }
                }
            }
            Err(error) => {
                tracing::warn!(error = %error, "watchdog: docker ps -a");
            }
        }

        // Watchdog: exactly at the limit is fine, we kill only past it.
        self.enforce_caps(db, &settings, None, false).await
    }

    /// Stop the live containers on a graceful service stop, so nothing is left behind between
    /// restarts. Rows are closed as `restart`, the same reason the next startup cleanup uses.
    pub async fn shutdown(&self, db: &DatabaseConnection) -> anyhow::Result<()> {
        let _lifecycle = self.lifecycle.lock().await;
        let open = repo::running_instances(db).await?;
        for instance in open {
            if let Err(error) = self.runtime.remove(&instance.container_name).await {
                tracing::warn!(
                    container = %instance.container_name,
                    error = %error,
                    "could not remove the pi container on shutdown"
                );
            }
            self.sessions.lock().await.remove(&instance.chat_id);
            repo::stop_instance(db, instance.id, "restart").await?;
        }
        Ok(())
    }

    /// The image the installation expects pi to run from.
    pub fn image_name(&self) -> &str {
        &self.image
    }

    pub fn started_at(&self) -> DateTime<Utc> {
        self.started_at
    }

    pub fn startup_status(&self) -> icarus_core::StartupStatus {
        self.diagnostics
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .startup
            .clone()
    }

    pub fn watchdog_status(&self) -> icarus_core::RunStatus {
        self.diagnostics
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .watchdog
            .clone()
    }

    /// Live, non-dead sessions with their container names.
    pub async fn live_sessions(&self) -> Vec<(Uuid, String)> {
        let sessions = self.sessions.lock().await;
        sessions
            .iter()
            .filter(|(_, session)| !session.is_dead())
            .map(|(chat_id, session)| (*chat_id, session.container_name.clone()))
            .collect()
    }

    /// Every container under this installation's prefix, with its running state.
    pub async fn list_containers(&self) -> anyhow::Result<Vec<ContainerInfo>> {
        self.runtime.list(self.cleanup_prefix()).await
    }

    /// Whether the daemon answers and the image is present.
    pub async fn image_available(&self) -> anyhow::Result<()> {
        self.runtime.image(&self.image).await
    }

    async fn live(&self, chat_id: Uuid) -> Option<Arc<PiSession>> {
        let sessions = self.sessions.lock().await;
        sessions
            .get(&chat_id)
            .filter(|session| !session.is_dead())
            .cloned()
    }

    /// Drop a dead session from the registry and close its row.
    async fn drop_dead(&self, db: &DatabaseConnection, chat_id: Uuid) {
        let dead = {
            let mut sessions = self.sessions.lock().await;
            match sessions.get(&chat_id) {
                Some(session) if session.is_dead() => sessions.remove(&chat_id),
                _ => None,
            }
        };
        if let Some(session) = dead {
            if let Err(error) = self.runtime.remove(&session.container_name).await {
                tracing::warn!(
                    container = %session.container_name,
                    error = %error,
                    "could not remove a dead pi container"
                );
            }
            if let Err(error) = repo::stop_instance(db, session.instance_id, "exited").await {
                tracing::warn!(error = %error, "could not mark the pi instance as stopped");
            }
        }
    }

    /// Fit into `max_instances` and `max_per_user` by killing the oldest by `last_active_at`.
    /// `owner` is the person starting a new instance; `None` checks all the rules.
    async fn enforce_caps(
        &self,
        db: &DatabaseConnection,
        settings: &repo::Settings,
        owner: Option<Uuid>,
        reserve_new: bool,
    ) -> anyhow::Result<()> {
        loop {
            let rows = repo::running_instances(db).await?;
            let over_user = |user: Uuid| {
                let count = rows.iter().filter(|row| row.user_id == user).count() as i64;
                if reserve_new {
                    count >= settings.max_per_user
                } else {
                    count > settings.max_per_user
                }
            };
            let total = rows.len() as i64;
            let over_total = if reserve_new {
                total >= settings.max_instances
            } else {
                total > settings.max_instances
            };
            let victim = if over_total {
                rows.first()
            } else if let Some(user) = owner {
                // A new turn must not squeeze out other people's instances: the watchdog tracks their limit.
                if over_user(user) {
                    rows.iter().find(|row| row.user_id == user)
                } else {
                    None
                }
            } else {
                let users: HashSet<Uuid> = rows.iter().map(|row| row.user_id).collect();
                users
                    .into_iter()
                    .find(|user| over_user(*user))
                    .and_then(|user| rows.iter().find(|row| row.user_id == user))
            };
            let Some(victim) = victim else { break };
            self.stop(db, victim, "limit").await?;
        }
        Ok(())
    }

    /// Remove the container, drop the session from the registry and close the row.
    async fn stop(
        &self,
        db: &DatabaseConnection,
        instance: &pi_instance::Model,
        reason: &str,
    ) -> anyhow::Result<()> {
        if let Err(error) = self.runtime.remove(&instance.container_name).await {
            tracing::warn!(container = %instance.container_name, error = %error, "could not remove the pi container");
        }
        self.sessions.lock().await.remove(&instance.chat_id);
        repo::stop_instance(db, instance.id, reason).await?;
        tracing::info!(container = %instance.container_name, reason, "pi instance stopped");
        Ok(())
    }

    /// Start the conversation container: directories, the `pi_instance` row, `docker run`.
    async fn start(
        &self,
        db: &DatabaseConnection,
        chat: &chat::Model,
    ) -> anyhow::Result<Arc<PiSession>> {
        let default = repo::model_role(db, repo::MAIN_ROLE)
            .await?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "no default model is configured: choose one on the Providers screen"
                )
            })?;
        let connected = repo::list_providers(db).await?;
        let limits = repo::settings(db).await?;
        let reason = format!("start pi for chat {}", chat.id);
        // Every connected provider reaches pi with its key: a role may name any of them.
        let mut provider_env = Vec::with_capacity(connected.len());
        for provider in &connected {
            let key = self
                .keys
                .read(
                    Actor::Service,
                    Feature::AiProvider,
                    &provider.slug,
                    Owner::System,
                    Module::Pi,
                    &reason,
                )
                .await
                .with_context(|| format!("provider {}", provider.slug))?;
            provider_env.push((
                providers::key_env(&provider.kind, &provider.slug),
                key.expose().to_owned(),
            ));
        }

        let dir = self.data_dir.join("chats").join(chat.id.to_string());
        let sessions = dir.join("sessions");
        // One workspace per person: the files a chat writes stay for the owner's other chats.
        let workspace = self
            .data_dir
            .join("users")
            .join(chat.owner_id.to_string())
            .join("workspace");
        tokio::fs::create_dir_all(&sessions)
            .await
            .with_context(|| format!("session directory {}", sessions.display()))?;
        tokio::fs::create_dir_all(&workspace)
            .await
            .with_context(|| format!("workspace {}", workspace.display()))?;
        // The old snapshot must not survive a failed turn.
        let history = sessions.join("history.json");
        let _ = tokio::fs::remove_file(&history).await;

        // PostgreSQL is the source of truth. If pi has no usable session file for the active
        // session (import, lost data directory, database restore, pi upgrade), write one from
        // the stored history before pi starts — otherwise pi creates a fresh session with the
        // same id and the next snapshot overwrites the conversation.
        let mut stored = Vec::new();
        for row in repo::chat_history(db, chat.id).await? {
            if row.session_id.as_deref() != Some(chat.pi_session_id.as_str()) || row.role == "clear"
            {
                continue;
            }
            stored.push(normalized_stored_message(row));
        }
        crate::pi_session::ensure_session_file(&sessions, &chat.pi_session_id, &stored).await?;

        // pi's agent directory: models.json for a provider pi does not know, and the
        // rest of the container config.
        let agent = dir.join("agent");
        tokio::fs::create_dir_all(&agent)
            .await
            .with_context(|| format!("pi configuration directory {}", agent.display()))?;
        let described = repo::all_provider_models(db).await?;
        write_models_json(&agent, &connected, &described).await?;

        // The plugin host assembles the prompt into the agent directory before `docker run`:
        // the first turn needs no call, and a dead service still gets a working prompt.
        let host = self.host.lock().await.clone();
        let session = match &host {
            Some(host) => {
                let caller = repo::find_user(db, chat.owner_id).await?.map(|user| {
                    plugin_engine::caller_with_timezone(&user, self.default_timezone.as_deref())
                });
                let access = caller
                    .as_ref()
                    .map(|caller| caller.access)
                    .unwrap_or(crate::access::Access::Admin);
                let chat_ref = ChatRef {
                    id: chat.id,
                    owner_id: chat.owner_id,
                    title: chat.title.clone(),
                    private: chat.private,
                };
                Some(
                    host.prepare_session(caller, access, Some(chat_ref), &agent)
                        .await?,
                )
            }
            None => None,
        };

        let restart = Uuid::new_v4().simple().to_string();
        let name = format!("{}{}-{}", self.container_prefix, chat.id, &restart[..8]);
        let instance =
            repo::start_instance(db, chat.id, chat.owner_id, &name, &chat.pi_session_id).await?;
        let token = host
            .as_ref()
            .map(|host| BridgeToken::issue(host.clone(), chat.id));
        let host_chat_dir = self.host_data_dir.join("chats").join(chat.id.to_string());
        let dirs = ChatDirs {
            // The workspace belongs to the person, the sessions and the agent to the chat.
            workspace: self
                .host_data_dir
                .join("users")
                .join(chat.owner_id.to_string())
                .join("workspace"),
            sessions: host_chat_dir.join("sessions"),
            agent: host_chat_dir.join("agent"),
        };
        let spec = self.spec(
            chat,
            name.clone(),
            &dirs,
            &default,
            provider_env,
            session.as_ref(),
            token.as_ref().map(BridgeToken::as_str),
            limits.memory_limit_mb,
            limits.mounts,
        );
        let child = match self.runtime.run(&spec).await {
            Ok(child) => child,
            Err(error) => {
                let _ = repo::stop_instance(db, instance.id, "exited").await;
                return Err(error);
            }
        };
        match PiSession::start(
            chat.id,
            instance.id,
            name.clone(),
            chat.pi_session_id.clone(),
            history,
            child,
            token,
        ) {
            Ok(session) => Ok(session),
            Err(error) => {
                if let Err(remove_error) = self.runtime.remove(&name).await {
                    tracing::warn!(container = %name, error = %remove_error, "could not remove the pi container");
                }
                let _ = repo::stop_instance(db, instance.id, "exited").await;
                Err(error)
            }
        }
    }

    /// Everything that separates pi from the project: the owner's writable workspace, sessions,
    /// an agent directory with models.json, the session manifest, no MCP/skills/context files
    /// and no `~/.pi` from the host.
    #[allow(clippy::too_many_arguments)]
    fn spec(
        &self,
        chat: &chat::Model,
        name: String,
        dirs: &ChatDirs,
        default: &repo::ModelRole,
        provider_env: Vec<(String, String)>,
        session: Option<&icarus_plugin_host::Session>,
        token: Option<&str>,
        memory_limit_mb: i64,
        mounts: Vec<icarus_core::BindMount>,
    ) -> ContainerSpec {
        let mut env = vec![
            (
                "ICARUS_HISTORY_PATH".to_owned(),
                "/sessions/history.json".to_owned(),
            ),
            ("PI_CODING_AGENT_DIR".to_owned(), "/agent".to_owned()),
        ];
        env.extend(provider_env);
        let bridge = self.bridge_socket.is_some();
        if let (true, Some(token)) = (bridge, token) {
            env.push((
                "ICARUS_BRIDGE_SOCKET".to_owned(),
                BRIDGE_SOCKET_PATH.to_owned(),
            ));
            env.push(("ICARUS_BRIDGE_TOKEN".to_owned(), token.to_owned()));
            env.push((
                "ICARUS_SESSION_PATH".to_owned(),
                "/agent/session.json".to_owned(),
            ));
            env.push(("ICARUS_CHAT_ID".to_owned(), chat.id.to_string()));
        }
        if let Some(session) = session {
            env.extend(session.env.iter().cloned());
        }

        let mut args = ["--mode", "rpc"].map(str::to_owned).to_vec();
        for (flag, value) in [
            (
                "--provider",
                providers::pi_id(&default.provider.kind, &default.provider.slug),
            ),
            ("--model", default.model.as_str()),
            ("--thinking", default.effort.as_str()),
        ] {
            args.push(flag.to_owned());
            args.push(value.to_owned());
        }
        args.extend(["--session-dir", "/sessions", "--session-id"].map(str::to_owned));
        args.push(chat.pi_session_id.clone());
        args.extend(
            [
                "--no-extensions",
                "--no-prompt-templates",
                "--no-context-files",
            ]
            .map(str::to_owned),
        );
        // A private conversation gets no write-capable built-in tools; the read-only workspace
        // mount is the second lock underneath this one.
        if chat.private {
            args.push("--exclude-tools".to_owned());
            args.push("write,edit,bash".to_owned());
        }
        // pi's own MCP is off unless a plugin wrote the servers it should read: the plugin is the
        // only source of a session's MCP configuration.
        let session_mcp = session
            .map(|session| session.files.iter().any(|file| file.path == "mcp.json"))
            .unwrap_or(false);
        if !session_mcp {
            args.push("--no-mcp".to_owned());
        }
        // Skills are off unless the skills plugin wrote SKILL.md files into the agent directory.
        let session_skills = session
            .map(|session| {
                session
                    .files
                    .iter()
                    .any(|file| file.path.starts_with("skills/"))
            })
            .unwrap_or(false);
        if !session_skills {
            args.push("--no-skills".to_owned());
        }
        // The stock extensions first, then the plugins' own: dependency order is the host's,
        // not the filesystem's.
        args.push("-e".to_owned());
        args.push(EXTENSION_PATH.to_owned());
        if bridge && token.is_some() {
            args.push("-e".to_owned());
            args.push(BRIDGE_PATH.to_owned());
        }
        for extension in session
            .map(|session| &session.extensions)
            .into_iter()
            .flatten()
        {
            args.push("-e".to_owned());
            args.push(format!("/agent/extensions/{}", extension.file));
        }

        ContainerSpec {
            name,
            image: self.image.clone(),
            workspace: dirs.workspace.clone(),
            workspace_read_only: chat.private,
            sessions: dirs.sessions.clone(),
            agent: dirs.agent.clone(),
            env,
            args,
            bridge_socket: bridge.then(|| self.bridge_socket.clone().unwrap_or_default()),
            uid: self.uid,
            gid: self.gid,
            memory_limit_mb,
            mounts,
        }
    }
}

/// Where a chat's container keeps its files on the host. The workspace belongs to the person.
struct ChatDirs {
    workspace: PathBuf,
    sessions: PathBuf,
    agent: PathBuf,
}

/// Background task: every `pi.watchdog_interval_seconds` (re-read on each tick)
/// it does idle-kill, enforces the caps and reconciles. Not on every HTTP turn.
pub fn spawn_watchdog(pi: Arc<Pi>, db: DatabaseConnection) {
    tokio::spawn(async move {
        loop {
            let interval = match repo::settings(&db).await {
                Ok(settings) => settings.watchdog_interval,
                Err(error) => {
                    tracing::error!(error = %error, "watchdog: service settings");
                    Duration::from_secs(60)
                }
            };
            tokio::time::sleep(interval).await;
            if let Err(error) = pi.watchdog_once(&db).await {
                tracing::error!(error = %error, "watchdog pi");
            }
        }
    });
}

impl PiSession {
    fn start(
        chat_id: Uuid,
        instance_id: Uuid,
        container_name: String,
        session_id: String,
        history_path: PathBuf,
        mut child: Child,
        token: Option<BridgeToken>,
    ) -> anyhow::Result<Arc<Self>> {
        let stdin = child.stdin.take().context("pi: no stdin")?;
        let stdout = child.stdout.take().context("pi: no stdout")?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "pi", "{line}");
                }
            });
        }
        let (events, _) = broadcast::channel(1024);
        let shared = Arc::new(Shared {
            pending: Mutex::new(HashMap::new()),
            events,
            dead: AtomicBool::new(false),
        });
        tokio::spawn(read_stdout(stdout, shared.clone()));

        Ok(Arc::new(Self {
            chat_id,
            instance_id,
            container_name,
            session_id: StdMutex::new(session_id),
            history_path,
            shared,
            stdin: Mutex::new(stdin),
            start_gate: Mutex::new(()),
            active_turn: StdMutex::new(None),
            _token: token,
            _child: child,
        }))
    }

    fn session_id(&self) -> String {
        self.session_id
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// `/compact`: ask pi to retell the conversation, then persist the compacted snapshot.
    async fn compact(
        &self,
        db: &DatabaseConnection,
        instructions: Option<&str>,
    ) -> anyhow::Result<CompactOutcome> {
        let mut command = json!({"type": "compact"});
        if let Some(instructions) = instructions.map(str::trim).filter(|text| !text.is_empty()) {
            command["customInstructions"] = json!(instructions);
        }
        let response = self.request(command).await?;
        if response["success"] != true {
            let reason = response["error"].as_str().unwrap_or_default();
            if reason.to_lowercase().contains("nothing to compact")
                || reason.to_lowercase().contains("already compacted")
            {
                return Ok(CompactOutcome::Nothing);
            }
            bail!("pi refused to compact: {reason}");
        }
        let before = response["data"]["tokensBefore"]
            .as_u64()
            .unwrap_or_default();
        let after = response["data"]["estimatedTokensAfter"]
            .as_u64()
            .unwrap_or_default();
        let messages = self.request(json!({"type": "get_messages"})).await?;
        if messages["success"] != true {
            bail!(
                "pi did not return the compacted history: {}",
                messages["error"].as_str().unwrap_or("no reason")
            );
        }
        let list = messages["data"]["messages"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("pi returned no messages after compacting"))?;
        repo::save_history_session(db, self.chat_id, &self.session_id(), list, false, false)
            .await?;
        Ok(CompactOutcome::Compacted { before, after })
    }

    /// `/clear`: pi starts a new session id inside the same container.
    async fn new_session(&self) -> anyhow::Result<String> {
        let response = self.request(json!({"type": "new_session"})).await?;
        if response["success"] != true {
            let reason = response["error"].as_str().unwrap_or_default();
            bail!("pi refused to start a new session: {reason}");
        }
        if response["data"]["cancelled"].as_bool() == Some(true) {
            bail!("pi cancelled the new session");
        }
        let state = self.request(json!({"type": "get_state"})).await?;
        if state["success"] != true {
            bail!("pi did not report the new session");
        }
        let next = state["data"]["sessionId"].as_str().unwrap_or_default();
        if next.is_empty() {
            bail!("pi did not name the new session");
        }
        *self
            .session_id
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = next.to_owned();
        Ok(next.to_owned())
    }

    fn is_dead(&self) -> bool {
        self.shared.dead.load(Ordering::SeqCst)
    }

    /// Send a command and wait for the `response` with the same id.
    async fn request(&self, mut command: Value) -> anyhow::Result<Value> {
        if self.is_dead() {
            bail!("the pi container exited");
        }
        let id = Uuid::new_v4().to_string();
        let (sender, receiver) = oneshot::channel();
        command["id"] = json!(id);
        self.shared.pending.lock().await.insert(id.clone(), sender);

        let written = {
            let mut stdin = self.stdin.lock().await;
            write_json(&mut stdin, command).await
        };
        if let Err(error) = written {
            self.shared.pending.lock().await.remove(&id);
            return Err(error);
        }
        receiver.await.context("pi exited without answering")
    }

    /// Clear pi's own queue and abort the turn here. Waits for the prompt write under
    /// `start_gate`, so an abort that races a turn that has not started yet cannot be missed.
    async fn abort(&self, expected: &Arc<AtomicBool>) -> anyhow::Result<()> {
        let _gate = self.start_gate.lock().await;
        let active = self
            .active_turn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !active.is_some_and(|flag| Arc::ptr_eq(&flag, expected)) {
            // The prompt has not been sent yet (its cancel flag will stop it) or this turn is
            // already gone; aborting now could hit the next queued turn.
            return Ok(());
        }
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            self.request(json!({"type": "clear_queue"})),
        )
        .await;
        let response = tokio::time::timeout(
            Duration::from_secs(20),
            self.request(json!({"type": "abort"})),
        )
        .await
        .context("pi abort timed out")??;
        if response["success"] == false {
            bail!("pi refused the abort: {}", response["error"]);
        }
        Ok(())
    }

    /// The session files of the current pi session, oldest name first. pi writes
    /// `<timestamp>_<id>.jsonl`; the test fake writes `<id>.json`.
    async fn session_files(&self) -> Vec<PathBuf> {
        let Some(dir) = self.history_path.parent() else {
            return Vec::new();
        };
        let session_id = self.session_id();
        let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
            return Vec::new();
        };
        let mut files = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let stem = name
                .strip_suffix(".jsonl")
                .or_else(|| name.strip_suffix(".json"))
                .unwrap_or(name);
            if stem == session_id || stem.ends_with(&format!("_{session_id}")) {
                files.push(path);
            }
        }
        files.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
        files
    }

    /// Messages from the current session files, merged oldest to newest.
    async fn partial_history(&self) -> Vec<Value> {
        let mut messages = Vec::new();
        for path in self.session_files().await {
            let Ok(raw) = tokio::fs::read_to_string(&path).await else {
                continue;
            };
            merge_messages(&mut messages, parse_session_messages(&path, &raw));
        }
        messages
    }

    /// Refuse to replace the database history when pi returned a snapshot that lost messages
    /// that were already stored for this session (for example pi started a fresh session).
    async fn guard_history_loss(
        &self,
        db: &DatabaseConnection,
        session_id: &str,
        incoming: &[Value],
        prompt: &str,
    ) -> anyhow::Result<()> {
        // pi's automatic compaction intentionally replaces older messages with a summary
        // during the turn. That is not history loss: let the compacted snapshot replace it.
        let compacted = incoming.iter().any(|message| {
            matches!(
                message["role"].as_str(),
                Some("compactionSummary" | "branchSummary")
            )
        });
        if compacted {
            return Ok(());
        }
        let rows = repo::chat_history(db, self.chat_id).await?;
        let mut existing: Vec<Value> = rows
            .into_iter()
            .filter(|row| row.session_id.as_deref() == Some(session_id) && row.role != "clear")
            .map(normalized_stored_message)
            .collect();
        // The optimistic user row for the current turn is appended before pi receives it and
        // is not expected to match pi's snapshot byte-for-byte.
        if existing.last().is_some_and(|message| {
            message["role"] == "user" && stored_text(&message_text(message)) == stored_text(prompt)
        }) {
            existing.pop();
        }
        let lost: Vec<&Value> = existing
            .iter()
            .filter(|old| {
                if old["role"] == "system"
                    || old["icarusError"] == true
                    || old["icarusSalvaged"] == true
                {
                    return false;
                }
                !incoming.iter().any(|new| same_history_message(old, new))
            })
            .collect();
        if lost.is_empty() {
            return Ok(());
        }
        let files = self.session_files().await;
        if let Err(error) = crate::pi_session::quarantine_files(&files).await {
            tracing::warn!(error = %error, "quarantining a pi session that lost history");
        }
        // Mark the live handle dead so the next turn starts a fresh container after restoring
        // the session file from the database instead of talking to the broken session again.
        self.shared.dead.store(true, Ordering::SeqCst);
        bail!(
            "pi returned a history that lost {} stored message(s); kept the database history and moved the session file aside so the next start restores it",
            lost.len()
        );
    }

    /// Save what the turn produced before the container died and remember why it stopped.
    async fn salvage_partial_history(
        &self,
        db: &DatabaseConnection,
        prompt: &str,
        turn_started: i64,
        failure: &str,
    ) {
        let sid = self.session_id();
        // Seed from the database so a missing or partial session file can never shrink the
        // stored conversation; the file, when it exists, is ahead of the last snapshot.
        let stored = match repo::chat_history(db, self.chat_id).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(error = %error, "reading the stored history before salvage");
                Vec::new()
            }
        };
        let messages: Vec<Value> = stored
            .into_iter()
            .filter(|row| {
                row.session_id.as_deref() == Some(sid.as_str())
                    && row.role != "clear"
                    && row.role != "system"
            })
            .map(normalized_stored_message)
            .filter(|message| !matches!(message["role"].as_str(), Some("system" | "divider" | "")))
            .collect();
        let db_prompt_present = messages.last().is_some_and(|message| {
            message["role"] == "user" && stored_text(&message_text(message)) == stored_text(prompt)
        });
        let partial = self.partial_history().await;
        let mut messages = merge_salvaged_history(&messages, partial);
        // A repeated prompt from an earlier completed turn is not this turn: require the
        // matching user message to be written at or after this prompt was sent (the optimistic
        // database row was appended before the turn started and counts for this turn).
        let prompt_present = db_prompt_present
            || messages.iter().rev().any(|message| {
                message["role"] == "user"
                    && stored_text(&message_text(message)) == stored_text(prompt)
                    && message_timestamp(message).is_some_and(|timestamp| timestamp >= turn_started)
            });
        if !prompt_present {
            messages.push(json!({
                "role": "user",
                "content": prompt,
                "timestamp": Utc::now().timestamp_millis(),
                "icarusSalvaged": true,
            }));
        }
        let last_user = messages
            .iter()
            .rposition(|message| message["role"] == "user");
        let last_assistant = messages
            .iter()
            .rposition(|message| message["role"] == "assistant")
            .filter(|index| last_user.is_none_or(|user| *index > user));
        if let Some(index) = last_assistant
            && let Some(object) = messages[index].as_object_mut()
        {
            object.insert("stopReason".to_owned(), json!("error"));
            object.insert("errorMessage".to_owned(), json!(failure));
            object.insert("icarusError".to_owned(), json!(true));
        } else {
            messages.push(json!({
                "role": "assistant",
                "content": [],
                "stopReason": "error",
                "errorMessage": failure,
                "icarusError": true,
                "timestamp": Utc::now().timestamp_millis(),
            }));
        }
        if let Err(error) =
            repo::save_history_session(db, self.chat_id, &sid, &messages, true, true).await
        {
            tracing::warn!(error = %error, "saving the partial pi history failed");
        }
    }

    /// Run a turn: send the last message, stream deltas into `on_event`,
    /// wait for `agent_settled`, save the history snapshot. The container stays alive.
    pub async fn run_turn(
        &self,
        db: &DatabaseConnection,
        prompt: &str,
        images: &[ImageInput],
        cancel: Arc<AtomicBool>,
        mut on_event: impl FnMut(TurnEvent),
    ) -> anyhow::Result<TurnResult> {
        // The message was accepted — that is what "who wrote last" means.
        repo::touch_instance(db, self.instance_id).await?;

        let turn_started = Utc::now().timestamp_millis();
        // Subscribe before the prompt: a fast answer must not be lost.
        let mut events = self.shared.events.subscribe();
        let mut command = json!({"type": "prompt", "message": prompt});
        if !images.is_empty() {
            command["images"] = Value::Array(
                images
                    .iter()
                    .map(|image| {
                        json!({
                            "type": "image",
                            "data": &image.data,
                            "mimeType": &image.mime_type,
                        })
                    })
                    .collect(),
            );
        }
        let _active;
        {
            let _gate = self.start_gate.lock().await;
            if cancel.load(Ordering::SeqCst) {
                return Ok(TurnResult {
                    aborted: true,
                    started: false,
                    ..Default::default()
                });
            }
            _active = ActiveTurnGuard::arm(&self.active_turn, cancel.clone());
            let response = match self.request(command).await {
                Ok(response) => response,
                Err(error) => {
                    self.salvage_partial_history(db, prompt, turn_started, &format!("{error:#}"))
                        .await;
                    return Err(error);
                }
            };
            if response["success"] != true {
                bail!("pi rejected the request: {}", response["error"]);
            }
        }

        let settled: std::result::Result<bool, (bool, anyhow::Error)> = loop {
            match events.recv().await {
                Ok(Event::Pi(record)) => match record["type"].as_str() {
                    Some("message_update") => {
                        let event = &record["assistantMessageEvent"];
                        if let Some(delta) = event["delta"].as_str() {
                            match event["type"].as_str() {
                                Some("text_delta") => on_event(TurnEvent::Text(delta.to_owned())),
                                Some("thinking_delta") => {
                                    on_event(TurnEvent::Thinking(delta.to_owned()));
                                }
                                _ => {}
                            }
                        }
                    }
                    Some("tool_execution_start") => {
                        let id = record["toolCallId"].as_str().unwrap_or_default();
                        if !id.is_empty() {
                            let name = record["toolName"].as_str().unwrap_or("tool");
                            on_event(TurnEvent::ToolStart {
                                id: id.to_owned(),
                                name: name.to_owned(),
                                arg: tool_arg(name, &record["args"]),
                            });
                        }
                    }
                    Some("tool_execution_update") => {
                        let id = record["toolCallId"].as_str().unwrap_or_default();
                        if !id.is_empty() {
                            let partial = &record["partialResult"];
                            let details = partial
                                .get("details")
                                .filter(|value| !value.is_null())
                                .cloned();
                            let result = (!partial.is_null())
                                .then(|| tool_result_text(partial))
                                .filter(|text| !text.trim().is_empty());
                            on_event(TurnEvent::ToolUpdate {
                                id: id.to_owned(),
                                result,
                                details,
                            });
                        }
                    }
                    Some("tool_execution_end") => {
                        let id = record["toolCallId"].as_str().unwrap_or_default();
                        if !id.is_empty() {
                            let details = record["result"]
                                .get("details")
                                .filter(|value| !value.is_null())
                                .cloned();
                            on_event(TurnEvent::ToolEnd {
                                id: id.to_owned(),
                                result: tool_result_text(&record["result"]),
                                is_error: record["isError"].as_bool().unwrap_or(false),
                                details,
                            });
                        }
                    }
                    Some("extension_error") => {
                        tracing::warn!(error = %record["error"], "pi extension error");
                    }
                    Some("agent_settled") => {
                        break Ok(record["aborted"].as_bool().unwrap_or(false));
                    }
                    _ => {}
                },
                Ok(Event::Exited) => {
                    break Err((
                        true,
                        anyhow::anyhow!("the pi container exited before agent_settled"),
                    ));
                }
                Err(broadcast::error::RecvError::Lagged(count)) => {
                    break Err((false, anyhow::anyhow!("{count} pi events lost")));
                }
                Err(broadcast::error::RecvError::Closed) => {
                    break Err((false, anyhow::anyhow!("the pi event channel is closed")));
                }
            }
        };
        let mut aborted = match settled {
            Ok(aborted) => aborted,
            Err((salvage, error)) => {
                if salvage {
                    // The container can die after pi accepted the prompt and pi's history
                    // extension never runs then. The session file already holds every message
                    // and tool call so far; keep them so the wreckage stays readable in the chat.
                    self.salvage_partial_history(db, prompt, turn_started, &format!("{error:#}"))
                        .await;
                }
                return Err(error);
            }
        };

        let usage = match self.request(json!({"type": "get_session_stats"})).await {
            Ok(response) if response["success"] == true => {
                let tokens = &response["data"]["tokens"];
                Usage {
                    prompt_tokens: tokens["input"].as_u64().unwrap_or_default(),
                    completion_tokens: tokens["output"].as_u64().unwrap_or_default(),
                    total_tokens: tokens["total"].as_u64().unwrap_or_default(),
                }
            }
            Ok(_) | Err(_) => Usage::default(),
        };

        // pi's history extension does not run for an aborted turn; ask the live session for its
        // messages so the partial stopped answer is saved too.
        let history = if aborted {
            let fetched = self
                .request(json!({"type": "get_messages"}))
                .await
                .ok()
                .filter(|response| response["success"] == true)
                .and_then(|response| response["data"]["messages"].as_array().cloned())
                .filter(|messages| !messages.is_empty());
            match fetched {
                Some(messages) => History {
                    session_id: None,
                    messages,
                },
                None => {
                    let raw = tokio::fs::read_to_string(&self.history_path)
                        .await
                        .with_context(|| {
                            format!(
                                "the extension did not write the history {}",
                                self.history_path.display()
                            )
                        })?;
                    serde_json::from_str(&raw).context("parsing the pi history")?
                }
            }
        } else {
            let raw = tokio::fs::read_to_string(&self.history_path)
                .await
                .with_context(|| {
                    format!(
                        "the extension did not write the history {}",
                        self.history_path.display()
                    )
                })?;
            serde_json::from_str(&raw).context("parsing the pi history")?
        };
        let session_id = history
            .session_id
            .clone()
            .unwrap_or_else(|| self.session_id());
        self.guard_history_loss(db, &session_id, &history.messages, prompt)
            .await?;
        repo::save_history_session(db, self.chat_id, &session_id, &history.messages, true, true)
            .await?;
        repo::touch_instance(db, self.instance_id).await?;

        let last_assistant = history
            .messages
            .iter()
            .rev()
            .find(|message| message["role"] == "assistant");
        if last_assistant.is_some_and(|message| {
            matches!(
                message["stopReason"].as_str(),
                Some("aborted" | "cancelled")
            )
        }) {
            aborted = true;
        }
        // pi settles the turn even when the provider refused it: the reason is on the last
        // assistant message. Without it a refused turn would reach the panel as an empty answer.
        let failure = last_assistant
            .filter(|message| message["stopReason"] == "error")
            .and_then(|message| message["errorMessage"].as_str());
        if let Some(failure) = failure {
            bail!("{failure}");
        }
        Ok(TurnResult {
            usage,
            aborted,
            started: true,
        })
    }
}

/// Reads stdout continuously: `response` goes to pending, the rest to the broadcast.
async fn read_stdout(stdout: ChildStdout, shared: Arc<Shared>) {
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let record: Value = match serde_json::from_str(&line) {
            Ok(record) => record,
            Err(error) => {
                tracing::warn!(%error, "{line}");
                continue;
            }
        };
        if record["type"] == "response" {
            let Some(id) = record["id"].as_str() else {
                continue;
            };
            let sender = shared.pending.lock().await.remove(id);
            if let Some(sender) = sender {
                let _ = sender.send(record);
            }
            continue;
        }
        let _ = shared.events.send(Event::Pi(record));
    }
    shared.dead.store(true, Ordering::SeqCst);
    shared.pending.lock().await.clear();
    let _ = shared.events.send(Event::Exited);
}

async fn write_json(stdin: &mut ChildStdin, value: Value) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(&value)?;
    line.push(b'\n');
    stdin.write_all(&line).await?;
    stdin.flush().await?;
    Ok(())
}

/// Where the installation lives, as a short tag for container names: the data directory, or the
/// volume name when pi mounts one (two compose projects then have the same `/data`).
/// FNV-1a stays the same across runs and builds, unlike `DefaultHasher`.
fn container_tag(data_dir: &Path, data_volume: Option<&str>) -> String {
    let identity = data_volume
        .map(str::to_owned)
        .unwrap_or_else(|| data_dir.to_string_lossy().into_owned());
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in identity.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Providers pi's catalog does not have: the service describes them itself. A built-in
/// provider gets no such file, otherwise it outlives a change of the provider.
async fn write_models_json(
    agent: &Path,
    connected: &[ai_provider::Model],
    described: &[ai_provider_model::Model],
) -> anyhow::Result<()> {
    let path = agent.join("models.json");
    if connected
        .iter()
        .all(|provider| providers::is_builtin(&provider.kind))
    {
        let _ = tokio::fs::remove_file(&path).await;
        return Ok(());
    }
    tokio::fs::write(&path, provider_models_json(connected, described))
        .await
        .with_context(|| format!("models.json for {}", path.display()))
}

/// The `models.json` description of the OpenAI-compatible hosts pi does not know.
fn provider_models_json(
    connected: &[ai_provider::Model],
    described: &[ai_provider_model::Model],
) -> String {
    let mut providers_map = serde_json::Map::new();
    for provider in connected
        .iter()
        .filter(|provider| !providers::is_builtin(&provider.kind))
    {
        let models: Vec<Value> = described
            .iter()
            .filter(|model| model.provider_slug == provider.slug)
            .filter(|model| {
                providers::ModelKind::from(model.model_type.as_str()) == providers::ModelKind::Chat
            })
            .map(model_json)
            .collect();
        let mut entry = json!({
            "name": provider.name,
            "baseUrl": provider.base_url,
            "api": "openai-completions",
            "apiKey": format!("${}", providers::key_env(&provider.kind, &provider.slug)),
            "models": models,
        });
        if provider.kind == "deepinfra" {
            entry["compat"] = json!({
                // DeepSeek on DeepInfra does not accept the developer role.
                "supportsDeveloperRole": false,
                // DeepInfra knows reasoning_effort, but not thinking:{type} from the DeepSeek API.
                "thinkingFormat": "openai",
                "supportsReasoningEffort": true
            });
        }
        providers_map.insert(
            providers::pi_id(&provider.kind, &provider.slug).to_owned(),
            entry,
        );
    }
    let file = json!({ "providers": providers_map });
    serde_json::to_string_pretty(&file).unwrap_or_default() + "\n"
}

/// One `models.json` entry: what the provider's catalog said about the model when the
/// administrator saved it.
fn model_json(model: &ai_provider_model::Model) -> Value {
    let input = if model.vision {
        json!(["text", "image"])
    } else {
        json!(["text"])
    };
    let mut entry = json!({
        "id": &model.model_id,
        "name": &model.model_id,
        "reasoning": model.reasoning,
        "input": input,
        "contextWindow": model.context_window,
        "maxTokens": model.max_tokens,
    });
    if model.reasoning {
        entry["thinkingLevelMap"] = json!({
            "off": "none",
            "minimal": "minimal",
            "low": "low",
            "medium": "medium",
            "high": "high",
            "xhigh": "xhigh",
            "max": "max"
        });
    }
    if let Some(input) = model.cost_input {
        entry["cost"] = json!({
            "input": input,
            "output": model.cost_output.unwrap_or(input),
            "cacheRead": model.cost_cache_read.unwrap_or(input),
            "cacheWrite": model.cost_cache_write.unwrap_or(input),
        });
    }
    entry
}

/// Text of a pi message part: a string or an array of parts. Shared by the feed and by
/// tool arguments: the format is the same.
pub(crate) fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect(),
        _ => String::new(),
    }
}

/// A short argument for the tool line: a path, a command or the first meaningful
/// string argument. Everything else is compact JSON.
pub(crate) fn tool_arg(name: &str, args: &Value) -> String {
    let raw = match name {
        "bash" => args["command"].as_str(),
        "read" | "write" | "edit" => args["path"].as_str().or_else(|| args["file_path"].as_str()),
        _ => preferred_arg(args),
    };
    let raw = match raw {
        Some(value) => value.to_owned(),
        None => serde_json::to_string(args).unwrap_or_default(),
    };
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    shorten(&collapsed, 120)
}

fn preferred_arg(args: &Value) -> Option<&str> {
    const KEYS: [&str; 7] = [
        "path",
        "command",
        "query",
        "url",
        "pattern",
        "name",
        "description",
    ];
    let object = args.as_object()?;
    for key in KEYS {
        if let Some(value) = object.get(key).and_then(Value::as_str) {
            return Some(value);
        }
    }
    object.values().find_map(Value::as_str)
}

/// A tool result as one line for the panel. pi returns `content` or
/// arbitrary JSON; anything above the limit is truncated.
pub(crate) fn tool_result_text(result: &Value) -> String {
    let text = match result {
        Value::String(text) => text.clone(),
        Value::Object(object) => object
            .get("content")
            .map(content_text)
            .filter(|text| !text.is_empty())
            .or_else(|| {
                object
                    .get("output")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .or_else(|| {
                object
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| serde_json::to_string(result).unwrap_or_default()),
        Value::Null => String::new(),
        other => serde_json::to_string(other).unwrap_or_default(),
    };
    shorten(&text, 4000)
}

pub(crate) fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(limit).collect();
    short.push('…');
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str) -> ai_provider_model::Model {
        ai_provider_model::Model {
            provider_slug: "test".to_owned(),
            model_id: id.to_owned(),
            position: 0,
            model_type: "chat".to_owned(),
            reasoning: false,
            vision: false,
            context_window: 131_072,
            max_tokens: 16_384,
            cost_input: None,
            cost_output: None,
            cost_cache_read: None,
            cost_cache_write: None,
        }
    }

    #[test]
    fn a_reasoning_model_carries_its_thinking_levels() {
        let entry = model_json(&ai_provider_model::Model {
            reasoning: true,
            ..model("thinker")
        });
        assert_eq!(entry["reasoning"], true);
        assert_eq!(entry["thinkingLevelMap"]["off"], "none");
        assert_eq!(entry["name"], "thinker");
    }

    #[test]
    fn a_text_model_has_no_thinking_levels() {
        let entry = model_json(&model("plain"));
        assert_eq!(entry["reasoning"], false);
        assert_eq!(entry["input"], json!(["text"]));
        assert!(entry.get("thinkingLevelMap").is_none());
        assert!(entry.get("cost").is_none());
    }

    #[test]
    fn turn_lock_marks_busy_and_cleans_up_on_drop() {
        let turns = Arc::new(StdMutex::new(TurnTable::default()));
        let chat_id = Uuid::new_v4();

        assert!(!turn_busy(&turns, chat_id));
        let guard = try_turn_lock(&turns, chat_id).expect("first turn starts");
        assert!(turn_busy(&turns, chat_id));
        assert!(try_turn_lock(&turns, chat_id).is_none());
        assert_eq!(turns.lock().unwrap().running.len(), 1);

        drop(guard);
        assert!(!turn_busy(&turns, chat_id));
        assert!(turns.lock().unwrap().running.is_empty());
        assert!(turns.lock().unwrap().cancel.is_empty());

        let next = try_turn_lock(&turns, chat_id).expect("turn starts after cleanup");
        assert!(turn_busy(&turns, chat_id));
        drop(next);
        assert!(turns.lock().unwrap().running.is_empty());
    }

    #[test]
    fn jsonl_parser_skips_a_truncated_last_line() {
        let raw = concat!(
            "{\"type\":\"session\",\"id\":\"s\"}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"assistant\",\"content\":[]}}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"assis"
        );
        let messages = parse_session_messages(Path::new("s.jsonl"), raw);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1]["role"], "assistant");
    }

    #[test]
    fn stored_sanitized_output_matches_raw_pi_snapshot() {
        let stored = json!({
            "role": "toolResult",
            "content": [{"type": "text", "text": "PK\u{FFFD}\u{0004}data"}],
            "timestamp": 1000
        });
        let incoming = json!({
            "role": "toolResult",
            "content": [{"type": "text", "text": "PK\u{0000}\u{0004}data"}],
            "timestamp": 1000
        });
        assert!(same_history_content(&stored, &incoming));
        assert!(same_history_message(&stored, &incoming));
        assert_eq!(stored_text("a\0b"), "a\u{FFFD}b");
    }

    #[test]
    fn optimistic_user_text_matches_pi_text_parts() {
        let stored = json!({
            "role": "user",
            "content": "Find me Clean Architecture",
            "timestamp": 1000
        });
        let incoming = json!({
            "role": "user",
            "content": [{"type": "text", "text": "Find me Clean Architecture"}],
            "timestamp": 1000
        });
        assert!(same_history_content(&stored, &incoming));
        assert!(same_history_message(&stored, &incoming));
        let with_image = json!({
            "role": "user",
            "content": [
                {"type": "text", "text": "Find me Clean Architecture"},
                {"type": "image", "data": "abc", "mimeType": "image/png"}
            ],
            "timestamp": 1000
        });
        assert!(same_history_content(&stored, &with_image));
        let different = json!({
            "role": "user",
            "content": [{"type": "text", "text": "another question"}],
            "timestamp": 1000
        });
        assert!(!same_history_content(&stored, &different));
    }

    #[test]
    fn session_files_merge_without_duplicating_a_full_copy() {
        let first = vec![
            json!({"role": "user", "content": "one", "timestamp": 1}),
            json!({"role": "assistant", "content": [], "timestamp": 2}),
        ];
        let mut merged = Vec::new();
        merge_messages(&mut merged, first.clone());
        merge_messages(&mut merged, first);
        assert_eq!(merged.len(), 2);
        merge_messages(
            &mut merged,
            vec![json!({"role": "user", "content": "two", "timestamp": 3})],
        );
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[2]["content"], "two");
    }

    #[test]
    fn salvage_merge_keeps_order_duplicates_and_current_turn_only_files() {
        let stored = vec![
            json!({"role": "user", "content": "same", "timestamp": 1}),
            json!({"role": "assistant", "content": [], "timestamp": 2}),
            json!({"role": "user", "content": "same", "timestamp": 3}),
            json!({"role": "assistant", "content": [], "timestamp": 4}),
            json!({"role": "user", "content": "next", "timestamp": 5}),
        ];
        // A stale file with one copy of an identical earlier turn does not shrink the DB.
        let stale = stored[..2].to_vec();
        assert_eq!(merge_salvaged_history(&stored, stale).len(), 5);
        // A file holding only the resumed current turn is appended in the right order.
        let partial = vec![
            json!({"role": "user", "content": "next", "timestamp": 6}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "answer"}], "timestamp": 7}),
        ];
        let merged = merge_salvaged_history(&stored, partial);
        assert_eq!(merged.len(), 6);
        assert_eq!(merged[0]["timestamp"], 1);
        assert_eq!(merged[3]["timestamp"], 4);
        assert_eq!(merged[5]["timestamp"], 7);
    }
}
