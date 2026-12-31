//! Types shared by the server and the panel: the API contract in one place, plus the few
//! rules both sides have to agree on — the languages and how a chat title is made.

use serde::{Deserialize, Serialize};

/// Every language the panel shows; the settings screen offers the same list, and the service
/// accepts exactly these as `ui_language`.
pub const LANGUAGES: [&str; 2] = ["ru", "en"];

/// Slash commands the engine owns. Plugin commands may not take these names.
pub const CORE_COMMAND_NAMES: [&str; 7] = [
    "stop", "compact", "clear", "archive", "stats", "topic", "topics",
];

/// Access levels, least privileged first: comparing two levels is the check. The service
/// enforces them and the panel shows what the level allows; a plugin gets the caller's level
/// in its `Call`, so both sides compare the same values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Guest,
    User,
    Admin,
}

impl Access {
    pub fn parse(role: &str) -> Option<Self> {
        match role {
            "guest" => Some(Self::Guest),
            "user" => Some(Self::User),
            "admin" => Some(Self::Admin),
            _ => None,
        }
    }

    pub fn role(self) -> &'static str {
        match self {
            Self::Guest => "guest",
            Self::User => "user",
            Self::Admin => "admin",
        }
    }
}

/// Access inside one object: the owner reads, writes and shares it; an editor reads and writes;
/// a viewer only reads. Ordering is the permission rank, so comparing two roles is the check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ObjectRole {
    Viewer,
    Editor,
    Owner,
}

impl ObjectRole {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "viewer" => Some(Self::Viewer),
            "editor" => Some(Self::Editor),
            "owner" => Some(Self::Owner),
            _ => None,
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Editor => "editor",
            Self::Owner => "owner",
        }
    }

    pub fn can_write(self) -> bool {
        self >= Self::Editor
    }

    pub fn can_share(self) -> bool {
        self == Self::Owner
    }
}

/// Who a grant applies to: one person, one group, every signed-in person, or anyone with the link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubjectKind {
    User,
    Group,
    Registered,
    Anonymous,
}

impl SubjectKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "user" => Some(Self::User),
            "group" => Some(Self::Group),
            "registered" => Some(Self::Registered),
            "anonymous" => Some(Self::Anonymous),
            _ => None,
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Group => "group",
            Self::Registered => "registered",
            Self::Anonymous => "anonymous",
        }
    }
}

/// Who an object is shared with in general: only invited people, every signed-in person, or
/// anyone who has the link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GeneralScope {
    Restricted,
    Members,
    Public,
}

impl GeneralScope {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "restricted" => Some(Self::Restricted),
            "members" => Some(Self::Members),
            "public" => Some(Self::Public),
            _ => None,
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Restricted => "restricted",
            Self::Members => "members",
            Self::Public => "public",
        }
    }
}

/// One resolved access row, as the sharing dialog shows it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessEntry {
    pub subject_kind: SubjectKind,
    pub subject_id: Option<String>,
    pub role: ObjectRole,
    pub name: String,
    /// The person's login, when the subject is a user.
    pub detail: Option<String>,
    pub is_self: bool,
}

/// Everything the sharing dialog needs: explicit people and groups, plus the general scope.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectAccess {
    pub entries: Vec<AccessEntry>,
    pub scope: GeneralScope,
    pub general_role: ObjectRole,
}

/// Body of an explicit grant request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessGrantInput {
    pub subject_kind: SubjectKind,
    #[serde(default)]
    pub subject_id: Option<String>,
    pub role: ObjectRole,
}

/// Body of the general-access request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneralAccessInput {
    pub scope: GeneralScope,
    pub role: ObjectRole,
}

/// Whether a saved or requested value names a language the panel has.
pub fn is_locale(value: &str) -> bool {
    LANGUAGES.contains(&value)
}

/// A wall-clock repeat rule for a scheduled task. The service stores it as written and computes
/// the next instant in the task's time zone, so "every day at 09:00" survives DST changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum TaskSchedule {
    /// Once: local date (`YYYY-MM-DD`) and time (`HH:MM`).
    Once { date: String, time: String },
    /// Every day at the given local time.
    Daily { time: String },
    /// On the selected weekdays (0 — Sunday) at the given local time.
    Weekly { time: String, weekdays: Vec<u8> },
    /// Five-field cron expression, plus the usual `@daily`/`@weekly` macros.
    Cron { expr: String },
}

/// Title length in "Recent" — as in the prototype. An AI title is cut to the same width.
pub const TITLE_LIMIT: usize = 34;

/// The longest folder name the panel and the plugin API accept.
pub const FOLDER_NAME_LIMIT: usize = 64;

/// A trimmed folder name, or the error the panel and the plugin API both report.
pub fn clean_folder_name(raw: &str) -> Result<String, &'static str> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("empty folder name");
    }
    if name.chars().count() > FOLDER_NAME_LIMIT {
        return Err("folder name is too long");
    }
    Ok(name.to_owned())
}

/// The title of a chat from the first line of the prompt: whitespace collapsed, cut at
/// [`TITLE_LIMIT`] characters, the cut marked with an ellipsis instead of trailing punctuation.
/// An empty prompt gives an empty title; the caller decides what to call the chat then.
pub fn title_of(prompt: &str) -> String {
    let clean = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut title: String = clean.chars().take(TITLE_LIMIT).collect();
    if clean.chars().count() > TITLE_LIMIT {
        while title.ends_with(|c: char| c.is_whitespace() || ",.:;!?—-".contains(c)) {
            title.pop();
        }
        title.push('…');
    }
    title
}

/// Response of `GET /api/health`: the fast, public liveness payload. Detailed infrastructure
/// state is admin-only (`GET /api/diagnostics`), so an unauthenticated probe never runs Docker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Health {
    pub ok: bool,
    pub version: String,
    /// The source revision of the build, when it is known.
    pub revision: Option<String>,
    pub db: bool,
}

/// Default memory cap of one pi container, in megabytes.
pub const DEFAULT_PI_MEMORY_MB: u64 = 1024;
/// The smallest memory cap the service settings accept for one pi container, in megabytes.
pub const MIN_PI_MEMORY_MB: u64 = 128;
/// The largest memory cap the service settings accept for one pi container, in megabytes.
pub const MAX_PI_MEMORY_MB: u64 = 65536;
/// The smallest total live-pi instance limit the service settings accept.
pub const MIN_PI_MAX_INSTANCES: u64 = 1;
/// The largest total live-pi instance limit the service settings accept.
pub const MAX_PI_MAX_INSTANCES: u64 = 1000;
/// The smallest per-person live-pi instance limit the service settings accept.
pub const MIN_PI_MAX_PER_USER: u64 = 1;
/// The largest per-person live-pi instance limit the service settings accept.
pub const MAX_PI_MAX_PER_USER: u64 = 1000;
/// The smallest idle timeout the service settings accept, in seconds.
pub const MIN_PI_IDLE_TIMEOUT_SECONDS: u64 = 1;
/// The largest idle timeout the service settings accept, in seconds (one year).
pub const MAX_PI_IDLE_TIMEOUT_SECONDS: u64 = 31_536_000;
/// The smallest watchdog interval the service settings accept, in seconds.
pub const MIN_PI_WATCHDOG_INTERVAL_SECONDS: u64 = 1;
/// The largest watchdog interval the service settings accept, in seconds (one day).
pub const MAX_PI_WATCHDOG_INTERVAL_SECONDS: u64 = 86_400;

/// A host path bind-mounted into every pi container. Read-only is the safe default; a
/// read-write mount lets pi change the host files under it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BindMount {
    /// Absolute path on the Docker host.
    pub host_path: String,
    /// Absolute path inside the pi container.
    pub container_path: String,
    /// `true` mounts the path read-only (`ro`), `false` read-write (`rw`).
    #[serde(default = "default_read_only")]
    pub read_only: bool,
}

fn default_read_only() -> bool {
    true
}

/// Normalize an absolute POSIX mount path: trim whitespace, collapse repeated slashes,
/// drop a trailing slash and resolve `.`/`..` segments. `None` means not absolute, contains
/// characters that would break Docker's `-v` syntax, or `..` climbs above `/`.
pub fn normalize_mount_path(raw: &str) -> Option<String> {
    let path = raw.trim();
    if !path.starts_with('/') || path.contains([':', '\0', '\n', '\r']) {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        Some("/".to_owned())
    } else {
        Some(format!("/{}", parts.join("/")))
    }
}

/// The installation-wide settings an administrator edits on the service settings screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSettings {
    /// Memory cap of one pi container, in megabytes.
    pub pi_memory_mb: u64,
    /// Maximum number of live pi containers in total.
    pub max_instances: u64,
    /// Maximum number of live pi containers per person.
    pub max_per_user: u64,
    /// Seconds a pi container lives without activity before the watchdog stops it.
    pub idle_timeout_seconds: u64,
    /// Seconds between background watchdog checks.
    pub watchdog_interval_seconds: u64,
    /// Host directories bind-mounted into every pi container.
    pub mounts: Vec<BindMount>,
    /// The Telegram channel as the service sees it now.
    pub telegram: TelegramSettings,
}

/// The Telegram channel state shown on the service settings screen. The token itself is never
/// returned: the panel sees whether one is stored and its last four characters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelegramSettings {
    pub configured: bool,
    pub token_hint: Option<String>,
    pub bot_id: Option<i64>,
    pub bot_username: Option<String>,
    pub error: Option<String>,
}

/// A service settings edit; missing fields stay unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSettingsUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_memory_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_instances: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_user: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchdog_interval_seconds: Option<u64>,
    /// Replace the list of host directories mounted into every pi container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mounts: Option<Vec<BindMount>>,
    /// A new Telegram bot token, validated with Telegram before it is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram_token: Option<String>,
    /// Remove the stored Telegram bot token and stop the bot.
    #[serde(default)]
    pub clear_telegram_token: bool,
}

/// A component check in the admin diagnostics payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckStatus {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Availability of the pi image.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageStatus {
    pub name: String,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The last finished run of a service task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunStatus {
    pub last_run_at: Option<String>,
    pub last_ok: Option<bool>,
    pub last_duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// What the startup cleanup and image check found.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupStatus {
    pub at: Option<String>,
    pub ok: Option<bool>,
    pub orphans_removed: usize,
    pub instances_stopped: usize,
    pub image_available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The configured pi limits, read from the service settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiLimits {
    pub max_instances: i64,
    pub max_per_user: i64,
    pub idle_timeout_seconds: u64,
    pub watchdog_interval_seconds: u64,
}

/// Counts of the current pi processes, containers and database rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiStatus {
    pub active_sessions: usize,
    pub open_instances: usize,
    pub running_containers: usize,
    pub limits: PiLimits,
}

/// One discrepancy between the database, the live sessions and Docker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Discrepancy {
    /// `stale`, `orphaned` or `missing`.
    pub kind: String,
    pub container: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
}

/// Per-person active instance count.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserStatus {
    pub id: String,
    pub login: String,
    pub display_name: String,
    pub role: String,
    pub active_instances: usize,
}

/// Response of `GET /api/diagnostics`: machine-readable service state for an administrator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceStatus {
    pub ok: bool,
    pub version: String,
    pub revision: Option<String>,
    pub started_at: String,
    pub uptime_seconds: u64,
    pub db: CheckStatus,
    pub docker: CheckStatus,
    pub image: ImageStatus,
    pub pi: PiStatus,
    pub watchdog: RunStatus,
    pub startup: StartupStatus,
    pub users: Vec<UserStatus>,
    pub discrepancies: Vec<Discrepancy>,
}

/// A row in the left panel. A chat is one kind of item; a plugin may add kinds of its own.
///
/// The item owns what the panel shows — title, pin, folder, icon — while the conversation
/// behind a chat item keeps its messages and its pi session. A chat without an item is hidden:
/// it exists, but the sidebar never lists it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelItem {
    pub id: String,
    /// `chat` for a conversation, otherwise the plugin's own type (`artifact.html`).
    pub kind: String,
    /// The plugin that renders a non-chat item; `None` for a chat.
    pub plugin: Option<String>,
    /// The conversation behind a chat item; `None` for every other kind.
    pub chat_id: Option<String>,
    /// A custom icon: the SVG markup a plugin asked for.
    pub icon: Option<String>,
    pub title: String,
    /// The answer has not been opened yet; chat items only.
    pub unread: bool,
    /// pi is working on this chat; chat items only.
    pub working: bool,
    /// The item is in the "Pinned" section.
    pub pinned: bool,
    /// The item is in the "Archive" section: out of the daily list, not deleted.
    pub archived: bool,
    /// The item is a recurring task: without a pin or a folder it lives in the virtual
    /// "Tasks" section instead of "Recent".
    pub scheduled: bool,
    /// The item's folder; `None` means "Recent" for the owner and "Shared With Me" for a
    /// shared object.
    pub folder_id: Option<String>,
    /// The object belongs to someone else and is visible to the viewer through a grant.
    /// Shared items without a pin, folder or archive live in the virtual "Shared With Me".
    pub shared_with_me: bool,
    /// The channel of the last turn of a chat (`web`, `telegram`, `api`).
    pub channel: Option<String>,
    /// A private conversation: files and memory are read-only.
    pub private: bool,
    /// When the row was last touched, as Unix milliseconds; the sidebar sorts by it.
    pub updated_at: i64,
}

/// The old name of [`PanelItem`], kept for the chat-only callers.
pub type ChatSummary = PanelItem;

/// A folder that groups panel items.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatFolder {
    pub id: String,
    pub name: String,
    /// Whether the folder is collapsed in the sidebar; persisted on the server.
    pub collapsed: bool,
    /// How many panel items live in the folder, shown in the delete confirmation.
    pub item_count: i64,
}

/// One page of the sidebar list: the items and the cursor for the next page, if any.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelItemPage {
    pub items: Vec<PanelItem>,
    pub next_cursor: Option<String>,
    /// How many visible pinned items exist (not just the loaded page).
    pub pinned_count: usize,
    /// How many visible archived items exist (not just the loaded page).
    pub archived_count: usize,
}

/// The sidebar state at one point in the event stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelSnapshot {
    pub items: Vec<PanelItem>,
    pub folders: Vec<ChatFolder>,
    /// Opaque cursor: pass it back as `since` or `Last-Event-ID` to resume.
    pub cursor: String,
    /// Cursor for the next page of sidebar items, if the snapshot did not include every item.
    pub next_cursor: Option<String>,
    /// How many visible pinned items exist (not just the snapshot page).
    pub pinned_count: usize,
    /// How many visible archived items exist (not just the snapshot page).
    pub archived_count: usize,
}

/// One event of the sidebar bulletin across all of a person's conversations.
/// Item events carry the whole row as the receiver is allowed to see it, so applying one
/// is an idempotent upsert. `seq` is the resident stream position; the SSE `id` is the cursor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum PanelEvent {
    /// Sidebar state: the first page on an open, or the answer when a cursor cannot be replayed.
    Snapshot {
        seq: u64,
        cursor: String,
        items: Vec<PanelItem>,
        folders: Vec<ChatFolder>,
        next_cursor: Option<String>,
        pinned_count: usize,
        archived_count: usize,
    },
    Created {
        seq: u64,
        item: PanelItem,
    },
    Title {
        seq: u64,
        item: PanelItem,
    },
    Working {
        seq: u64,
        item: PanelItem,
    },
    Unread {
        seq: u64,
        item: PanelItem,
    },
    Archived {
        seq: u64,
        item: PanelItem,
    },
    Folder {
        seq: u64,
        item: PanelItem,
    },
    Pinned {
        seq: u64,
        item: PanelItem,
    },
    Object {
        seq: u64,
        item: PanelItem,
    },
    Removed {
        seq: u64,
        id: String,
    },
    FolderCreated {
        seq: u64,
        folder: ChatFolder,
    },
    FolderUpdated {
        seq: u64,
        folder: ChatFolder,
    },
    FolderRemoved {
        seq: u64,
        id: String,
    },
    /// The person's visible set changed (access or group membership): re-read `/api/panel/status`.
    Resync {
        seq: u64,
    },
}

impl PanelEvent {
    pub fn seq(&self) -> u64 {
        match self {
            Self::Snapshot { seq, .. }
            | Self::Created { seq, .. }
            | Self::Title { seq, .. }
            | Self::Working { seq, .. }
            | Self::Unread { seq, .. }
            | Self::Archived { seq, .. }
            | Self::Folder { seq, .. }
            | Self::Pinned { seq, .. }
            | Self::Object { seq, .. }
            | Self::Removed { seq, .. }
            | Self::FolderCreated { seq, .. }
            | Self::FolderUpdated { seq, .. }
            | Self::FolderRemoved { seq, .. }
            | Self::Resync { seq } => *seq,
        }
    }

    pub fn with_seq(&mut self, next: u64) {
        match self {
            Self::Snapshot { seq, .. }
            | Self::Created { seq, .. }
            | Self::Title { seq, .. }
            | Self::Working { seq, .. }
            | Self::Unread { seq, .. }
            | Self::Archived { seq, .. }
            | Self::Folder { seq, .. }
            | Self::Pinned { seq, .. }
            | Self::Object { seq, .. }
            | Self::Removed { seq, .. }
            | Self::FolderCreated { seq, .. }
            | Self::FolderUpdated { seq, .. }
            | Self::FolderRemoved { seq, .. }
            | Self::Resync { seq } => *seq = next,
        }
    }
}
/// A conversation with its feed, as the panel shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatDetail {
    pub id: String,
    pub title: String,
    pub messages: Vec<ChatMessage>,
    /// pi is still answering: the panel joins the live turn instead of waiting for a reload.
    pub working: bool,
    /// The reply is being stopped; controls must not start a second stop.
    pub stopping: bool,
    /// Messages waiting for the running turn to end, in order.
    pub queue: Vec<QueuedMessage>,
    /// A private conversation: files and memory are read-only.
    pub private: bool,
}

/// A message waiting in a chat's turn queue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedMessage {
    pub id: String,
    pub text: String,
    pub attachment_ids: Vec<String>,
    /// Unix milliseconds when the message was queued.
    pub created_at: i64,
}

/// The live turn and queue state of a chat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChatTurnState {
    pub working: bool,
    pub stopping: bool,
    pub queue: Vec<QueuedMessage>,
}

/// What stopping a reply changed: the turn was asked to stop and the queue was cleared.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopResult {
    pub stopped: bool,
    pub dropped: usize,
    pub state: ChatTurnState,
}

/// One message in the feed. `ts` is Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub role: String,
    pub text: String,
    pub ts: i64,
    /// The model's reasoning for the turn; shown as a collapsed group.
    pub thinking: Option<String>,
    /// How long the turn took until the last token; only for the thinking caption.
    pub thinking_seconds: Option<u32>,
    /// Tool calls of the turn: name, argument, result.
    pub tools: Vec<ChatTool>,
    /// Images and files attached to the message.
    pub attachments: Vec<ChatAttachment>,
    /// Why the provider refused the turn; the panel shows it instead of an answer.
    pub error: Option<String>,
    /// The slash command a service chip answers, e.g. `/compact`; `None` for ordinary messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The person stopped the turn; the answer is partial and stays visibly marked.
    #[serde(default)]
    pub stopped: bool,
}

/// One command the chat palette offers: a built-in command or one declared by an enabled plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    /// `builtin` or the plugin id that declared the command.
    pub source: String,
}

/// Body of `POST /api/commands`. A command without a chat still works for stateless answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandRequest {
    pub text: String,
    #[serde(default)]
    pub chat_id: Option<String>,
}

/// What executing a slash line did. `handled: false` means "not a chat command: send it as a
/// normal message to pi".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandResponse {
    pub handled: bool,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub failed: bool,
    #[serde(default)]
    pub cleared: bool,
    /// The command archived the current conversation; the caller may clean up channel places.
    #[serde(default)]
    pub archived: bool,
}

/// A file attached to a message. `url` is the address the service serves it at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatAttachment {
    pub id: String,
    /// `image` or `file`.
    pub kind: String,
    pub name: String,
    pub size: i64,
    pub mime: String,
    pub url: String,
}

/// A tool call inside a turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatTool {
    pub id: String,
    pub name: String,
    pub arg: String,
    /// `running`, `ok` or `error`.
    pub status: String,
    pub result: Option<String>,
    pub error: Option<String>,
    /// Tool-specific details from pi's result (for example a subagent trace snapshot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

/// One entry in the workspace file tree, as the files panel shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEntry {
    pub name: String,
    /// Path inside the workspace, always with `/`.
    pub path: String,
    pub dir: bool,
    pub size: u64,
    /// `dir`, `image` or `file`.
    pub kind: String,
    /// Active content (HTML/SVG/XML): the panel previews it only as text.
    pub active: bool,
}

/// One folder of the workspace, loaded lazily by the files panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceListing {
    pub path: String,
    pub entries: Vec<WorkspaceEntry>,
    /// The folder has more entries than the panel shows.
    pub truncated: bool,
}

/// The preview of one workspace file: text for documents and code, an image marker for raster
/// images, and an honest `binary` marker for everything else.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePreview {
    pub name: String,
    pub path: String,
    pub mime: String,
    pub size: u64,
    /// `markdown`, `text`, `image`, `large` or `binary`.
    pub kind: String,
    /// Active content is shown as source text, never rendered.
    pub active: bool,
    pub text: Option<String>,
    /// The text is the beginning of a larger file.
    pub truncated: bool,
}

/// A person in the admin panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserSummary {
    pub id: String,
    /// The id from the `x-icarus-user-id` header; the panel shows it as the login.
    pub external_id: String,
    pub display_name: String,
    /// `guest`, `user` or `admin`.
    pub role: String,
}

/// A group and the people in it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupSummary {
    pub id: String,
    pub name: String,
    pub member_ids: Vec<String>,
}

/// A person an administrator is currently viewing the panel as.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Impersonation {
    pub id: String,
    /// The system login: the name in the banner.
    pub login: String,
    pub display_name: String,
}

/// The signed-in person: the settings screen and the account button.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: String,
    /// The system login: `external_id`, given by the SSO proxy.
    pub login: String,
    pub display_name: String,
    /// `guest`, `user` or `admin`.
    pub role: String,
    pub telegram: Option<String>,
    /// `ru` or `en`: the language pi answers this person in.
    pub bot_language: String,
    /// `ru` or `en`: the panel language.
    pub ui_language: String,
    /// The IANA time zone used for the clock in chats and tasks. Falls back to UTC when nobody
    /// chose one (or the stored value is not a known zone).
    pub timezone: String,
    /// Whether a time zone was explicitly saved. A freshly created profile is `false`, and the
    /// panel fills it from the browser on the first visit.
    pub timezone_set: bool,
    /// `None` until an avatar is uploaded.
    pub avatar_url: Option<String>,
    /// Set while an administrator views the panel as this person; the panel shows the banner.
    pub impersonating: Option<Impersonation>,
}

/// An AI provider the panel manages: the address pi may talk to and the models it may use.
/// The key never leaves the service — only its last four characters do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSummary {
    /// The provider's address inside the service: derived from the URL once, never changed.
    pub slug: String,
    pub name: String,
    /// pi's provider id or `custom`.
    pub kind: String,
    pub url: String,
    pub models: Vec<ProviderModel>,
    /// The last four characters of the stored key; `None` when the provider has no key.
    pub key_hint: Option<String>,
}

/// One model a provider lists: what the catalog said it is for and, when it prices the model,
/// what a million input and output tokens cost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModel {
    pub id: String,
    /// `chat`, `embedding`, `image`, `video`, `speech`, `transcription` or `other`. A role takes
    /// only what it can do: chat, embeddings or transcription.
    pub kind: String,
    pub input: Option<f64>,
    pub output: Option<f64>,
}

/// One model role of the installation: the provider, the model and the thinking effort.
/// `main` is what pi talks to; `cheap` is what one-shot calls use; `embedding` turns text into
/// vectors; `transcription` turns voice into text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRoleSummary {
    /// `main`, `cheap`, `embedding` or `transcription`.
    pub role: String,
    /// `None` while the role is not configured.
    pub provider_slug: Option<String>,
    /// `None` while the role is not configured.
    pub model: Option<String>,
    /// `off`, `low`, `medium`, `high` or `max`.
    pub effort: String,
}

#[cfg(test)]
mod tests {
    use super::{is_locale, title_of};

    #[test]
    fn the_title_is_the_first_thirty_four_characters() {
        assert_eq!(title_of("hello"), "hello");
        assert_eq!(title_of("  hello   world  "), "hello world");
        let long = "a".repeat(40);
        assert_eq!(title_of(&long), format!("{}…", "a".repeat(34)));
    }

    #[test]
    fn a_cut_title_does_not_end_with_punctuation() {
        let text = format!("{}! tail", "a".repeat(33));
        assert_eq!(title_of(&text), format!("{}…", "a".repeat(33)));
    }

    #[test]
    fn an_empty_prompt_has_no_title() {
        assert_eq!(title_of(""), "");
    }

    #[test]
    fn only_the_panel_languages_are_locales() {
        assert!(is_locale("ru"));
        assert!(is_locale("en"));
        assert!(!is_locale("de"));
        assert!(!is_locale(""));
    }
}
