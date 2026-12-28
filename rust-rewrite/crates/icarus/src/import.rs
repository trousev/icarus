//! Importer for the versioned legacy export folder (`icarus-legacy-export` v1).
//!
//! The legacy exporter packs JSON and Markdown under a directory; this module maps it into the
//! new database and files. It is idempotent: deterministic UUIDs and natural-key upserts make a
//! repeated run converge, while `import_checkpoint` skips unchanged source items so an
//! interrupted run resumes where it stopped. Dry-run reads only the export folder.
//!
//! This module is the one place outside the plugin crates that writes plugin tables: it is an
//! installation tool, not runtime code, and it mirrors the schema each plugin migration deploys.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, bail};
use chrono::{DateTime, Utc};
use sea_orm::{
    ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement, TransactionTrait,
    entity::prelude::PgVector,
    sea_query::{ArrayType, Value},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use uuid::Uuid;

use crate::{
    channel::ATTACHMENT_NOTE,
    config::Config,
    keys::{Actor, Feature, Owner, Vault},
    model_client::ModelClient,
    repo,
};

pub const FORMAT: &str = "icarus-legacy-export";
pub const VERSION: u32 = 1;
const TELEGRAM_TOKEN_NOTE: &str = "Telegram bot token is not migrated: the old bot keeps running in parallel; enter the token in the new panel when switching over";
const LEGACY_ATTACHMENT_MARKER: &str = "[\u{041f}\u{043e}\u{043b}\u{044c}\u{0437}\u{043e}\u{0432}\u{0430}\u{0442}\u{0435}\u{043b}\u{044c} \u{043f}\u{0440}\u{0438}\u{043b}\u{043e}\u{0436}\u{0438}\u{043b} \u{0444}\u{0430}\u{0439}\u{043b}\u{044b}, \u{043e}\u{043d}\u{0438} \u{0443}\u{0436}\u{0435} \u{043b}\u{0435}\u{0436}\u{0430}\u{0442} \u{043d}\u{0430} \u{0434}\u{0438}\u{0441}\u{043a}\u{0435}:";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub exported_at: String,
    #[serde(default)]
    pub counts: BTreeMap<String, u64>,
    #[serde(default)]
    pub unsupported: Vec<UnsupportedItem>,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub non_goals: Vec<String>,
    #[serde(default)]
    pub secrets_included: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnsupportedItem {
    pub kind: String,
    pub source: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Installation {
    default_bot_language: String,
    timezone: Option<String>,
    users: Vec<ExportUser>,
    providers: Vec<ExportProvider>,
    model_roles: BTreeMap<String, ExportRole>,
    search: ExportSearch,
    mcp: ExportMcp,
    settings: ExportSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportUser {
    external_id: String,
    display_name: String,
    role: String,
    telegram: Option<String>,
    bot_language: String,
    ui_language: String,
    timezone: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportProvider {
    legacy_id: String,
    kind: String,
    name: String,
    base_url: String,
    models: Vec<ExportModel>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportModel {
    id: String,
    kind: String,
    reasoning: bool,
    vision: bool,
    context_window: u32,
    max_tokens: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportRole {
    legacy_provider: String,
    model: String,
    effort: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportSearch {
    providers: Vec<ExportSearchProvider>,
    sticky: BTreeMap<String, Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportSearchProvider {
    task: String,
    provider: String,
    priority: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportMcp {
    servers: Vec<ExportMcpServer>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportMcpServer {
    legacy_id: String,
    name: String,
    description: String,
    transport: String,
    auth: String,
    url: String,
    command: String,
    args: Vec<String>,
    header_name: String,
    prefix: String,
    target_kind: String,
    target_external_id: Option<String>,
    enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportSettings {
    idle_timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Secrets {
    providers: BTreeMap<String, String>,
    search: BTreeMap<String, String>,
    telegram_bot_token: Option<String>,
    mcp: BTreeMap<String, String>,
    legacy_api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportFolder {
    id: String,
    name: String,
    created_at: String,
    collapsed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportChat {
    legacy_id: String,
    conversation_id: Option<String>,
    title: String,
    created_at: String,
    updated_at: String,
    channel: String,
    telegram: Option<ExportTelegramPlace>,
    folder: Option<String>,
    archived_at: Option<String>,
    workspace: Option<String>,
    artifact: Option<String>,
    task: Option<ExportTaskRef>,
    run_at: Option<String>,
    title_source: Option<String>,
    topic_title: Option<String>,
    sessions: Vec<ExportSession>,
    messages: Vec<Json>,
    attachments: Vec<ExportAttachment>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportTelegramPlace {
    chat_id: i64,
    thread_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct ExportTaskRef {
    id: String,
    name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportSession {
    session_id: String,
    started_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportAttachment {
    message_index: usize,
    name: String,
    file: String,
    mime: String,
    legacy_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportTask {
    id: String,
    name: Option<String>,
    prompt: String,
    repeat: Json,
    workspace: Option<String>,
    enabled: bool,
    created_at: String,
    next_run_at: Option<String>,
    last_run_at: Option<String>,
    last_chat_id: Option<String>,
    last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct MemoryIndex {
    files: Vec<MemoryFileMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct MemoryFileMeta {
    path: String,
    description: String,
    line_dates: BTreeMap<String, String>,
    git_log: Vec<Json>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportSkill {
    legacy_id: String,
    name: String,
    description: String,
    body: String,
    enabled: bool,
    hidden: bool,
    shared: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SkillsFile {
    skills: Vec<ExportSkill>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportArtifact {
    slug: String,
    title: String,
    summary: String,
    owner: String,
    created_at: Option<String>,
    updated_at: Option<String>,
    entry: String,
    #[serde(rename = "type")]
    kind: String,
    files: Vec<ExportArtifactFile>,
    ai: Option<String>,
    acl: ExportAcl,
    public_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportArtifactFile {
    path: String,
    mime: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ExportAcl {
    me: String,
    family: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub mode: String,
    pub source: String,
    pub format: String,
    pub version: u32,
    pub exported_at: String,
    pub source_counts: BTreeMap<String, u64>,
    pub unsupported: Vec<UnsupportedItem>,
    pub notes: Vec<String>,
    pub imported: BTreeMap<String, u64>,
    pub skipped: BTreeMap<String, u64>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    pub verification: Vec<Verification>,
    pub backup: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Verification {
    pub entity: String,
    pub source: u64,
    pub destination: u64,
    pub ok: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    pub backup: bool,
}

fn val(s: impl ToString) -> Value {
    Value::String(Some(s.to_string()))
}

fn opt_val(s: Option<String>) -> Value {
    Value::String(s)
}

fn json_val(v: Json) -> Value {
    Value::Json(Some(Box::new(v)))
}

fn fnv(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// PostgreSQL `jsonb` cannot store a NUL code point; old pi sessions occasionally contain one
/// inside tool output. Strip it recursively before the payload reaches the database.
fn sanitize_json(value: &mut Json) {
    match value {
        Json::String(text) => {
            if text.contains('\0') {
                *text = text.replace('\0', "");
            }
        }
        Json::Array(items) => {
            for item in items {
                sanitize_json(item);
            }
        }
        Json::Object(map) => {
            for item in map.values_mut() {
                sanitize_json(item);
            }
        }
        _ => {}
    }
}

fn stable_id(kind: &str, key: &str) -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("icarus:v1:{kind}:{key}").as_bytes(),
    )
}

fn safe_segment(value: &str) -> String {
    let mut out = String::new();
    let mut in_run = false;
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
            in_run = false;
        } else if !in_run {
            out.push('_');
            in_run = true;
        }
    }
    let trimmed = out
        .trim_start_matches(['.', '_'])
        .chars()
        .take(80)
        .collect::<String>();
    if trimmed.is_empty() {
        "item".to_owned()
    } else {
        trimmed
    }
}

async fn exec<C: ConnectionTrait, I: Into<Vec<Value>>>(
    db: &C,
    sql: &str,
    values: I,
) -> anyhow::Result<()> {
    db.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        sql,
        values.into(),
    ))
    .await?;
    Ok(())
}

async fn exec_rows<C: ConnectionTrait, I: Into<Vec<Value>>>(
    db: &C,
    sql: &str,
    values: I,
) -> anyhow::Result<u64> {
    Ok(db
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            sql,
            values.into(),
        ))
        .await?
        .rows_affected())
}

async fn scalar_i64<C: ConnectionTrait, I: Into<Vec<Value>>>(
    db: &C,
    sql: &str,
    values: I,
) -> anyhow::Result<i64> {
    let query = format!("select ({sql}) as value");
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            query,
            values.into(),
        ))
        .await?
        .ok_or_else(|| anyhow::anyhow!("query returned no row: {sql}"))?;
    Ok(row.try_get::<i64>("", "value").unwrap_or(0))
}

async fn scalar_opt_uuid<C: ConnectionTrait, I: Into<Vec<Value>>>(
    db: &C,
    sql: &str,
    values: I,
) -> anyhow::Result<Option<Uuid>> {
    let query = format!("select ({sql}) as value");
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            query,
            values.into(),
        ))
        .await?;
    Ok(match row {
        Some(row) => row.try_get::<Option<Uuid>>("", "value")?,
        None => None,
    })
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> anyhow::Result<T> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
}

fn read_optional_json<T: for<'de> Deserialize<'de>>(path: &Path) -> anyhow::Result<Option<T>> {
    if !path.exists() {
        return Ok(None);
    }
    read_json(path).map(Some)
}

fn load_bundle(dir: &Path) -> anyhow::Result<(Manifest, Installation, Secrets)> {
    let manifest: Manifest = read_json(&dir.join("manifest.json"))?;
    if manifest.format != FORMAT {
        bail!(
            "{} is not an Icarus legacy export: expected format `{FORMAT}`, got `{}`",
            dir.display(),
            manifest.format
        );
    }
    if manifest.version != VERSION {
        bail!(
            "export format version {} is not supported (this build reads {VERSION})",
            manifest.version
        );
    }
    let installation: Installation = read_json(&dir.join("installation.json"))?;
    let secrets: Secrets = read_optional_json(&dir.join("secrets.json"))?.unwrap_or_default();
    Ok((manifest, installation, secrets))
}

/// Offline dry-run: validates the bundle and reports source counts and unsupported items without
/// opening a database or creating any file.
pub fn dry_run(dir: &Path) -> anyhow::Result<ImportReport> {
    let (manifest, installation, secrets) = load_bundle(dir)?;
    let source = dir
        .canonicalize()
        .unwrap_or_else(|_| dir.to_path_buf())
        .display()
        .to_string();
    let mut notes = manifest.notes.clone();
    notes.push(format!(
        "secrets present in export: providers={}, search={}, mcp={}",
        secrets.providers.len(),
        secrets.search.len(),
        secrets.mcp.len()
    ));
    if secrets
        .telegram_bot_token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty())
    {
        notes.push(TELEGRAM_TOKEN_NOTE.to_owned());
    }
    if installation.users.is_empty() {
        bail!("installation.json has no users; an export without people cannot be imported");
    }
    Ok(ImportReport {
        mode: "dry-run".to_owned(),
        source,
        format: manifest.format,
        version: manifest.version,
        exported_at: manifest.exported_at,
        source_counts: manifest.counts,
        unsupported: manifest.unsupported,
        notes,
        imported: BTreeMap::new(),
        skipped: BTreeMap::new(),
        warnings: Vec::new(),
        errors: Vec::new(),
        verification: Vec::new(),
        backup: None,
    })
}

struct Importer<'a> {
    db: &'a DatabaseConnection,
    config: &'a Config,
    keys: &'a Arc<Vault>,
    dir: &'a Path,
    source: String,
    manifest: Manifest,
    installation: Installation,
    secrets: Secrets,
    report: ImportReport,
    users: HashMap<String, Uuid>,
    admin_id: Uuid,
    folders: HashMap<(String, String), Uuid>,
    task_artifacts: HashMap<(String, String), Uuid>,
    task_artifact_items: HashMap<(String, String), Uuid>,
    artifact_chats: HashMap<(String, String), Uuid>,
    memory_expected: u64,
    hidden_chats: u64,
}

impl<'a> Importer<'a> {
    fn note(&mut self, message: impl Into<String>) {
        self.report.notes.push(message.into());
    }

    fn warn(&mut self, message: impl Into<String>) {
        self.report.warnings.push(message.into());
    }

    fn error(&mut self, message: impl Into<String>) {
        self.report.errors.push(message.into());
    }

    fn bump_imported(&mut self, entity: &str, n: u64) {
        *self.report.imported.entry(entity.to_owned()).or_default() += n;
    }

    fn bump_skipped(&mut self, entity: &str, n: u64) {
        *self.report.skipped.entry(entity.to_owned()).or_default() += n;
    }

    async fn checkpoint_matches(&self, entity: &str, source_id: &str, checksum: &str) -> bool {
        let row = self
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "select 1 from import_checkpoint where source = $1 and entity = $2 and source_id = $3 and checksum = $4",
                [val(&self.source), val(entity), val(source_id), val(checksum)],
            ))
            .await
            .ok()
            .flatten();
        row.is_some()
    }

    async fn mark_checkpoint(&mut self, entity: &str, source_id: &str, checksum: &str) {
        if let Err(error) = exec(
            self.db,
            "insert into import_checkpoint (source, entity, source_id, checksum, status, detail, updated_at)
             values ($1, $2, $3, $4, 'done', '{}'::jsonb, now())
             on conflict (source, entity, source_id) do update
             set checksum = excluded.checksum, status = excluded.status, detail = excluded.detail, updated_at = now()",
            [val(&self.source), val(entity), val(source_id), val(checksum)],
        )
        .await
        {
            self.warn(format!("checkpoint for {entity}/{source_id} was not saved: {error:#}"));
        }
    }

    fn user_dir(&self, external_id: &str) -> PathBuf {
        self.dir.join("users").join(safe_segment(external_id))
    }

    /// A metadata-only legacy chat whose session file was missing in the export: there is no
    /// history to show, so keeping it in the sidebar would only produce an empty ghost chat.
    fn has_missing_history(&self, external_id: &str, chat: &ExportChat) -> bool {
        let has_real_messages = chat.messages.iter().any(|message| {
            let role = message.get("role").and_then(Json::as_str).unwrap_or("");
            role != "divider" && message.get("divider").is_none()
        });
        if has_real_messages {
            return false;
        }
        let prefix = format!("{external_id}/{}/", chat.legacy_id);
        self.manifest
            .unsupported
            .iter()
            .any(|item| item.kind == "session-file" && item.source.starts_with(&prefix))
    }

    /// Does the chat already have messages written in the new panel after an earlier import?
    async fn has_retained_messages(
        &self,
        chat_id: Uuid,
        chat: &ExportChat,
    ) -> anyhow::Result<bool> {
        let legacy_sessions: HashSet<String> = chat
            .sessions
            .iter()
            .map(|session| session.session_id.clone())
            .collect();
        let clear_prefix = format!("import-clear:{chat_id}:");
        let rows = self
            .db
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "select distinct session_id from chat_message where chat_id = $1",
                [Value::Uuid(Some(chat_id))],
            ))
            .await?;
        for row in rows {
            let session_id: Option<String> = row.try_get("", "session_id")?;
            let is_legacy = session_id
                .as_deref()
                .is_some_and(|id| legacy_sessions.contains(id) || id.starts_with(&clear_prefix));
            if !is_legacy {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn panel_item_exists(&self, chat_id: Uuid) -> anyhow::Result<bool> {
        Ok(scalar_opt_uuid(
            self.db,
            "select id from panel_item where id = $1 and kind = 'chat'",
            [Value::Uuid(Some(chat_id))],
        )
        .await?
        .is_some())
    }

    async fn hide_chat_from_panel(&self, chat_id: Uuid) -> anyhow::Result<()> {
        // panel_item_state has ON DELETE CASCADE; a hidden chat also loses its Telegram place so
        // the next message in that topic starts a visible conversation instead of reviving a ghost.
        exec(
            self.db,
            "delete from panel_item where id = $1 and kind = 'chat'",
            [Value::Uuid(Some(chat_id))],
        )
        .await?;
        exec(
            self.db,
            "delete from channel_place where chat_id = $1",
            [Value::Uuid(Some(chat_id))],
        )
        .await?;
        Ok(())
    }

    async fn ensure_users(&mut self) -> anyhow::Result<()> {
        for user in self.installation.users.clone() {
            let key = format!(
                "install:{:?}:{:?}",
                self.installation.users.len(),
                self.manifest.exported_at
            );
            let checksum = fnv(format!("{key}:{user:?}").as_bytes());
            if self
                .checkpoint_matches("user", &user.external_id, &checksum)
                .await
                && let Some(id) = scalar_opt_uuid(
                    self.db,
                    "select id from app_user where external_id = $1",
                    [val(&user.external_id)],
                )
                .await?
            {
                self.users.insert(user.external_id.clone(), id);
                if user.role == "admin" && self.admin_id.is_nil() {
                    self.admin_id = id;
                }
                self.bump_skipped("users", 1);
                continue;
            }
            let id = stable_id("user", &user.external_id);
            let role = if user.role == "admin" {
                "admin"
            } else {
                "user"
            };
            let telegram = user
                .telegram
                .as_ref()
                .map(|value| value.trim().trim_start_matches('@').to_lowercase())
                .filter(|value| !value.is_empty());
            let bot_language = if user.bot_language == "en" {
                "en"
            } else {
                "ru"
            };
            let ui_language = if user.ui_language == "en" { "en" } else { "ru" };
            let timezone = user
                .timezone
                .clone()
                .filter(|zone| crate::config::is_valid_timezone(zone));
            let row = self
                .db
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "insert into app_user (id, external_id, display_name, role, telegram, bot_language, ui_language, timezone)
                     values ($1, $2, $3, $4, $5, $6, $7, $8)
                     on conflict (external_id) do update
                     set display_name = excluded.display_name,
                         role = excluded.role,
                         telegram_chat_id = case
                             when excluded.telegram is not null
                                  and excluded.telegram is distinct from app_user.telegram
                             then null
                             else app_user.telegram_chat_id
                         end,
                         telegram = coalesce(excluded.telegram, app_user.telegram),
                         bot_language = excluded.bot_language,
                         ui_language = excluded.ui_language,
                         timezone = coalesce(excluded.timezone, app_user.timezone)
                     returning id",
                    [
                        Value::Uuid(Some(id)),
                        val(&user.external_id),
                        val(if user.display_name.trim().is_empty() {
                            user.external_id.clone()
                        } else {
                            user.display_name.clone()
                        }),
                        val(role),
                        opt_val(telegram),
                        val(bot_language),
                        val(ui_language),
                        opt_val(timezone),
                    ],
                ))
                .await
                .with_context(|| format!("importing user {}", user.external_id))?;
            let actual = row
                .ok_or_else(|| anyhow::anyhow!("user upsert returned no row"))?
                .try_get::<Uuid>("", "id")?;
            self.users.insert(user.external_id.clone(), actual);
            if role == "admin" && self.admin_id.is_nil() {
                self.admin_id = actual;
            }
            self.mark_checkpoint("user", &user.external_id, &checksum)
                .await;
            self.bump_imported("users", 1);
        }
        if self.admin_id.is_nil() {
            self.admin_id = self
                .installation
                .users
                .iter()
                .find_map(|user| self.users.get(&user.external_id).copied())
                .ok_or_else(|| anyhow::anyhow!("no imported user to act as administrator"))?;
        }
        // Admin actor for vault writes: load the imported admin row.
        let _ = self.db;
        Ok(())
    }

    async fn admin_actor(&self) -> anyhow::Result<crate::entity::app_user::Model> {
        repo::find_user(self.db, self.admin_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("imported administrator is missing"))
    }

    async fn ensure_providers(&mut self) -> anyhow::Result<()> {
        let admin = self.admin_actor().await?;
        let mut slug_by_legacy = HashMap::new();
        for provider in self.installation.providers.clone() {
            if !crate::providers::is_known(&provider.kind)
                || !crate::providers::valid_url(&provider.base_url)
            {
                self.warn(format!(
                    "provider `{}` skipped: unknown kind `{}` or invalid URL `{}`",
                    provider.legacy_id, provider.kind, provider.base_url
                ));
                continue;
            }
            let Some(slug) = crate::providers::slug(&provider.base_url) else {
                self.warn(format!(
                    "provider `{}` skipped: URL has no host",
                    provider.legacy_id
                ));
                continue;
            };
            let checksum = fnv(format!("{provider:?}").as_bytes());
            if self.checkpoint_matches("provider", &slug, &checksum).await
                && let Some(existing) = repo::find_provider(self.db, &slug).await?
            {
                slug_by_legacy.insert(provider.legacy_id.clone(), existing.slug);
                self.bump_skipped("providers", 1);
                continue;
            }
            let models: Vec<crate::providers::CatalogModel> = provider
                .models
                .iter()
                .filter(|model| !model.id.trim().is_empty())
                .map(|model| {
                    let kind = match model.kind.as_str() {
                        "embedding" => crate::providers::ModelKind::Embedding,
                        "image" => crate::providers::ModelKind::Image,
                        "video" => crate::providers::ModelKind::Video,
                        "speech" => crate::providers::ModelKind::Speech,
                        "transcription" => crate::providers::ModelKind::Transcription,
                        "other" => crate::providers::ModelKind::Other,
                        _ => crate::providers::ModelKind::Chat,
                    };
                    crate::providers::CatalogModel {
                        id: model.id.trim().to_owned(),
                        kind,
                        reasoning: model.reasoning,
                        vision: model.vision,
                        context_window: if model.context_window > 0 {
                            model.context_window
                        } else {
                            crate::providers::DEFAULT_CONTEXT_WINDOW
                        },
                        max_tokens: if model.max_tokens > 0 {
                            model.max_tokens
                        } else {
                            crate::providers::DEFAULT_MAX_TOKENS
                        },
                        cost: None,
                    }
                })
                .collect();
            if models.is_empty() {
                self.warn(format!(
                    "provider `{}` skipped: no models",
                    provider.legacy_id
                ));
                continue;
            }
            let name = if provider.name.trim().is_empty() {
                provider.legacy_id.clone()
            } else {
                provider.name.clone()
            };
            if let Some(existing) = repo::find_provider(self.db, &slug).await? {
                repo::save_provider(
                    self.db,
                    existing,
                    &name,
                    &provider.kind,
                    &provider.base_url,
                    &models,
                )
                .await?;
            } else {
                repo::create_provider(
                    self.db,
                    &slug,
                    &name,
                    &provider.kind,
                    &provider.base_url,
                    &models,
                )
                .await?;
            }
            if let Some(key) = self.secrets.providers.get(&provider.legacy_id)
                && !key.trim().is_empty()
            {
                self.keys
                    .put(
                        Actor::Person(&admin),
                        Feature::AiProvider,
                        &slug,
                        Owner::System,
                        key.trim(),
                    )
                    .await
                    .map_err(|error| {
                        anyhow::anyhow!("provider key `{}`: {error}", provider.legacy_id)
                    })?;
            }
            slug_by_legacy.insert(provider.legacy_id.clone(), slug.clone());
            self.mark_checkpoint("provider", &slug, &checksum).await;
            self.bump_imported("providers", 1);
        }
        for (role, choice) in self.installation.model_roles.clone() {
            if !matches!(
                role.as_str(),
                "main" | "cheap" | "embedding" | "transcription"
            ) {
                self.warn(format!("unknown model role `{role}` skipped"));
                continue;
            }
            let Some(slug) = slug_by_legacy.get(&choice.legacy_provider) else {
                self.warn(format!(
                    "role `{role}` skipped: provider `{}` was not imported",
                    choice.legacy_provider
                ));
                continue;
            };
            let effort = match choice.effort.as_str() {
                "low" | "medium" | "high" | "max" => choice.effort.as_str(),
                _ => "off",
            };
            repo::set_model_role(self.db, &role, slug, &choice.model, effort).await?;
            self.bump_imported("modelRoles", 1);
        }
        Ok(())
    }

    async fn ensure_search(&mut self) -> anyhow::Result<()> {
        let admin = self.admin_actor().await?;
        let search = self.installation.search.clone();
        let secrets = self.secrets.search.clone();
        if search.providers.is_empty() && secrets.is_empty() {
            return Ok(());
        }
        for (name, value) in secrets {
            if value.trim().is_empty() {
                continue;
            }
            self.keys
                .put(
                    Actor::Person(&admin),
                    Feature::plugin("websearch"),
                    &name,
                    Owner::System,
                    value.trim(),
                )
                .await
                .map_err(|error| anyhow::anyhow!("websearch secret `{name}`: {error}"))?;
        }
        let mut positions: HashMap<String, i32> = HashMap::new();
        for item in &search.providers {
            let task = if item.task == "fetch" {
                "fetch"
            } else {
                "search"
            };
            if item.provider.trim().is_empty() {
                continue;
            }
            let position = positions.entry(task.to_owned()).or_insert(0);
            let priority = match item.priority.as_str() {
                "high" | "low" => item.priority.as_str(),
                _ => "default",
            };
            exec(
                self.db,
                "insert into plugin_websearch.provider (task, provider, position, priority)
                 values ($1, $2, $3, $4)
                 on conflict (task, provider) do update set priority = excluded.priority, position = excluded.position",
                [
                    val(task),
                    val(item.provider.trim()),
                    Value::Int(Some(*position)),
                    val(priority),
                ],
            )
            .await?;
            *position += 1;
            self.bump_imported("searchProviders", 1);
        }
        for (task, provider) in &search.sticky {
            let task = if task == "fetch" { "fetch" } else { "search" };
            if let Some(provider) = provider
                && search
                    .providers
                    .iter()
                    .any(|item| &item.provider == provider)
            {
                exec(
                    self.db,
                    "insert into plugin_websearch.router (task, provider) values ($1, $2)
                     on conflict (task) do update set provider = excluded.provider",
                    [val(task), val(provider)],
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn ensure_settings(&mut self) -> anyhow::Result<()> {
        if let Some(seconds) = self.installation.settings.idle_timeout_seconds {
            repo::set_setting(self.db, repo::IDLE_TIMEOUT_KEY, json!(seconds)).await?;
            self.bump_imported("settings", 1);
        }
        Ok(())
    }

    async fn ensure_shared_group(&mut self) -> anyhow::Result<Option<Uuid>> {
        let shared_dir = self.dir.join("shared-memory");
        if !shared_dir.join("index.json").exists() {
            return Ok(None);
        }
        let group_id = stable_id("group", "Family");
        exec(
            self.db,
            "insert into app_group (id, name) values ($1, 'Family')
             on conflict (id) do update set name = excluded.name",
            [Value::Uuid(Some(group_id))],
        )
        .await?;
        for user in self.users.values() {
            exec(
                self.db,
                "insert into group_member (group_id, user_id) values ($1, $2)
                 on conflict (group_id, user_id) do nothing",
                [Value::Uuid(Some(group_id)), Value::Uuid(Some(*user))],
            )
            .await?;
        }
        self.bump_imported("groups", 1);
        Ok(Some(group_id))
    }

    async fn ensure_folders(&mut self) -> anyhow::Result<()> {
        for user in self.installation.users.clone() {
            let Some(user_id) = self.users.get(&user.external_id).copied() else {
                continue;
            };
            let user_dir = self.user_dir(&user.external_id);
            let Some(file) = read_optional_json::<Json>(&user_dir.join("folders.json"))? else {
                continue;
            };
            let folders = file
                .get("folders")
                .and_then(Json::as_array)
                .cloned()
                .unwrap_or_default();
            for folder_value in folders {
                let Ok(folder) = serde_json::from_value::<ExportFolder>(folder_value) else {
                    continue;
                };
                if folder.id.trim().is_empty() || folder.name.trim().is_empty() {
                    continue;
                }
                let id = stable_id("folder", &format!("{}:{}", user.external_id, folder.id));
                let created = if folder.created_at.trim().is_empty() {
                    Utc::now().to_rfc3339()
                } else {
                    folder.created_at.clone()
                };
                exec(
                    self.db,
                    "insert into chat_folder (id, owner_id, name, collapsed, created_at)
                     values ($1, $2, $3, $4, $5::timestamptz)
                     on conflict (id) do update
                     set name = excluded.name, collapsed = excluded.collapsed, owner_id = excluded.owner_id",
                    [
                        Value::Uuid(Some(id)),
                        Value::Uuid(Some(user_id)),
                        val(folder.name.trim()),
                        Value::Bool(Some(folder.collapsed)),
                        val(created),
                    ],
                )
                .await?;
                self.folders
                    .insert((user.external_id.clone(), folder.id), id);
                self.bump_imported("folders", 1);
            }
        }
        Ok(())
    }

    async fn read_tasks(&self, external_id: &str) -> Vec<ExportTask> {
        let user_dir = self.user_dir(external_id);
        let Ok(Some(file)) = read_optional_json::<Json>(&user_dir.join("tasks.json")) else {
            return Vec::new();
        };
        file.get("tasks")
            .and_then(Json::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|value| serde_json::from_value::<ExportTask>(value).ok())
            .collect()
    }

    async fn ensure_tasks(&mut self) -> anyhow::Result<()> {
        for user in self.installation.users.clone() {
            let Some(user_id) = self.users.get(&user.external_id).copied() else {
                continue;
            };
            let user_dir = self.user_dir(&user.external_id);
            let checksum = fs_hash(&user_dir.join("tasks.json"));
            if self
                .checkpoint_matches("tasks", &user.external_id, &checksum)
                .await
            {
                for task in self.read_tasks(&user.external_id).await {
                    self.load_task_maps(&user.external_id, &task);
                }
                self.bump_skipped("tasks", 1);
                continue;
            }
            let tasks = self.read_tasks(&user.external_id).await;
            let current_task_ids: HashSet<String> =
                tasks.iter().map(|task| task.id.clone()).collect();
            for task in tasks {
                if task.id.trim().is_empty() || task.prompt.trim().is_empty() {
                    self.warn(format!(
                        "scheduled task without id/prompt skipped for {}",
                        user.external_id
                    ));
                    continue;
                }
                let artifact_id = stable_id(
                    "task-artifact",
                    &format!("{}:{}", user.external_id, task.id),
                );
                let item_id = stable_id("task-item", &format!("{}:{}", user.external_id, task.id));
                let chat_id = stable_id("task-chat", &format!("{}:{}", user.external_id, task.id));
                let title = task
                    .name
                    .clone()
                    .map(|name| name.trim().to_owned())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| {
                        task.prompt
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(60)
                            .collect::<String>()
                    });
                let html = format!(
                    "<article class=\"artifact-doc\"><h1>{}</h1><p>{}</p></article>",
                    html_escape(&title),
                    html_escape(&task.prompt)
                );
                let schedule = normalize_legacy_schedule(&task.repeat);
                let Some(schedule) = schedule else {
                    self.warn(format!(
                        "scheduled task `{}` for {} has an unsupported repeat rule and was skipped",
                        task.id, user.external_id
                    ));
                    continue;
                };
                let timezone = self
                    .installation
                    .timezone
                    .clone()
                    .filter(|zone| crate::config::is_valid_timezone(zone))
                    .unwrap_or_else(|| "UTC".to_owned());
                let next = task
                    .next_run_at
                    .clone()
                    .filter(|value| DateTime::parse_from_rfc3339(value).is_ok());
                let enabled = task.enabled && next.is_some();
                let created = if DateTime::parse_from_rfc3339(&task.created_at).is_ok() {
                    task.created_at.clone()
                } else {
                    Utc::now().to_rfc3339()
                };
                let updated = task
                    .last_run_at
                    .clone()
                    .filter(|value| DateTime::parse_from_rfc3339(value).is_ok())
                    .unwrap_or_else(|| created.clone());
                let conversation = format!("task:{}:{}", user.external_id, task.id);
                exec(
                    self.db,
                    "insert into chat (id, owner_id, conversation_id, pi_session_id, title, last_channel, read_only, private, created_at, updated_at)
                     values ($1, $2, $3, $4, $5, 'web', false, false, $6::timestamptz, $7::timestamptz)
                     on conflict (conversation_id) do update
                     set title = excluded.title, owner_id = excluded.owner_id, updated_at = excluded.updated_at",
                    [
                        Value::Uuid(Some(chat_id)),
                        Value::Uuid(Some(user_id)),
                        val(&conversation),
                        val(Uuid::new_v4().to_string()),
                        val(&title),
                        val(created.clone()),
                        val(updated.clone()),
                    ],
                )
                .await?;
                exec(
                    self.db,
                    "insert into panel_item (id, owner_id, kind, plugin, chat_id, title, icon, scheduled, created_at, updated_at)
                     values ($1, $2, 'artifact.html', 'artifact', $3, $4, null, true, $5::timestamptz, $6::timestamptz)
                     on conflict (id) do update
                     set owner_id = excluded.owner_id, chat_id = excluded.chat_id, title = excluded.title,
                         scheduled = true, created_at = excluded.created_at, updated_at = excluded.updated_at",
                    [
                        Value::Uuid(Some(item_id)),
                        Value::Uuid(Some(user_id)),
                        Value::Uuid(Some(chat_id)),
                        val(&title),
                        val(created.clone()),
                        val(updated.clone()),
                    ],
                )
                .await?;
                let files = json!({});
                exec(
                    self.db,
                    "insert into plugin_artifact.artifact
                     (id, owner_id, item_id, chat_id, title, html, files, created_at, updated_at,
                      schedule_prompt, schedule, schedule_timezone, schedule_enabled, next_run_at)
                     values ($1, $2, $3, $4, $5, $6, $7, $8::timestamptz, $9::timestamptz, $10, $11, $12, $13, $14::timestamptz)
                     on conflict (id) do update
                     set title = excluded.title, html = excluded.html,
                         created_at = excluded.created_at, updated_at = excluded.updated_at,
                         schedule_prompt = excluded.schedule_prompt, schedule = excluded.schedule,
                         schedule_timezone = excluded.schedule_timezone,
                         schedule_enabled = excluded.schedule_enabled, next_run_at = excluded.next_run_at",
                    [
                        Value::Uuid(Some(artifact_id)),
                        Value::Uuid(Some(user_id)),
                        Value::Uuid(Some(item_id)),
                        Value::Uuid(Some(chat_id)),
                        val(&title),
                        val(&html),
                        json_val(files.clone()),
                        val(created.clone()),
                        val(updated),
                        opt_val(Some(task.prompt.clone())),
                        json_val(schedule.clone()),
                        val(&timezone),
                        Value::Bool(Some(enabled)),
                        opt_val(next),
                    ],
                )
                .await?;
                let version_id =
                    stable_id("task-version", &format!("{}:{}", user.external_id, task.id));
                exec(
                    self.db,
                    "insert into plugin_artifact.artifact_version
                     (id, artifact_id, version, title, description, artifact_title, html, files, author_id, created_at)
                     values ($1, $2, 1, 'Imported task', 'Scheduled task migrated from legacy Icarus', $3, $4, $5, $6, $7::timestamptz)
                     on conflict (artifact_id, version) do update
                     set title = excluded.title, description = excluded.description, artifact_title = excluded.artifact_title,
                         html = excluded.html, files = excluded.files, author_id = excluded.author_id",
                    [
                        Value::Uuid(Some(version_id)),
                        Value::Uuid(Some(artifact_id)),
                        val(&title),
                        val(&html),
                        json_val(files),
                        Value::Uuid(Some(user_id)),
                        val(created),
                    ],
                )
                .await?;
                self.own_object("artifact", item_id, user_id).await?;
                self.own_object("chat", chat_id, user_id).await?;
                self.task_artifacts
                    .insert((user.external_id.clone(), task.id.clone()), artifact_id);
                self.task_artifact_items
                    .insert((user.external_id.clone(), task.id.clone()), item_id);
                self.artifact_chats.insert(
                    (user.external_id.clone(), format!("task:{}", task.id)),
                    chat_id,
                );
                self.bump_imported("tasks", 1);
                let task_checksum =
                    fnv(serde_json::to_string(&task).unwrap_or_default().as_bytes());
                self.mark_checkpoint(
                    "task",
                    &format!("{}:{}", user.external_id, task.id),
                    &task_checksum,
                )
                .await;
            }
            // A task removed from the legacy file must stop firing in the new installation.
            let prefix = format!("{}:", user.external_id);
            let previous = self
                .db
                .query_all_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "select source_id from import_checkpoint where source = $1 and entity = 'task'",
                    [val(&self.source)],
                ))
                .await
                .unwrap_or_default();
            for row in previous {
                let Ok(source_id) = row.try_get::<String>("", "source_id") else {
                    continue;
                };
                let Some(task_id) = source_id.strip_prefix(&prefix) else {
                    continue;
                };
                if current_task_ids.contains(task_id) {
                    continue;
                }
                let artifact_id = stable_id(
                    "task-artifact",
                    &format!("{}:{}", user.external_id, task_id),
                );
                let _ = exec(
                    self.db,
                    "update plugin_artifact.artifact
                     set schedule_enabled = false, next_run_at = null
                     where id = $1",
                    [Value::Uuid(Some(artifact_id))],
                )
                .await;
                let _ = exec(
                    self.db,
                    "delete from import_checkpoint where source = $1 and entity = 'task' and source_id = $2",
                    [val(&self.source), val(&source_id)],
                )
                .await;
                self.warn(format!(
                    "scheduled task `{task_id}` of {} was removed from the legacy installation; its migrated schedule is disabled",
                    user.external_id
                ));
            }
            self.mark_checkpoint("tasks", &user.external_id, &checksum)
                .await;
        }
        Ok(())
    }

    fn load_task_maps(&mut self, external_id: &str, task: &ExportTask) {
        let artifact_id = stable_id("task-artifact", &format!("{external_id}:{}", task.id));
        let item_id = stable_id("task-item", &format!("{external_id}:{}", task.id));
        let chat_id = stable_id("task-chat", &format!("{external_id}:{}", task.id));
        self.task_artifacts
            .insert((external_id.to_owned(), task.id.clone()), artifact_id);
        self.task_artifact_items
            .insert((external_id.to_owned(), task.id.clone()), item_id);
        self.artifact_chats.insert(
            (external_id.to_owned(), format!("task:{}", task.id)),
            chat_id,
        );
    }

    async fn own_object(&self, kind: &str, id: Uuid, owner: Uuid) -> anyhow::Result<()> {
        exec(
            self.db,
            "delete from object_access
             where object_kind = $1 and object_id = $2 and role = 'owner'
               and not (subject_kind = 'user' and subject_id = $3)",
            [val(kind), Value::Uuid(Some(id)), Value::Uuid(Some(owner))],
        )
        .await?;
        exec(
            self.db,
            "insert into object_access (object_kind, object_id, subject_kind, subject_id, role, created_at, updated_at)
             values ($1, $2, 'user', $3, 'owner', now(), now())
             on conflict (object_kind, object_id, subject_kind, subject_id)
             do update set role = 'owner', updated_at = now()",
            [val(kind), Value::Uuid(Some(id)), Value::Uuid(Some(owner))],
        )
        .await?;
        Ok(())
    }

    async fn ensure_artifacts(&mut self) -> anyhow::Result<()> {
        let artifacts_root = self.dir.join("artifacts");
        let Ok(entries) = std::fs::read_dir(&artifacts_root) else {
            return Ok(());
        };
        let mut slugs: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        slugs.sort();
        for artifact_dir in slugs {
            let metadata_path = artifact_dir.join("artifact.json");
            let Ok(artifact) = read_json::<ExportArtifact>(&metadata_path) else {
                continue;
            };
            if artifact.kind != "html" {
                self.report.unsupported.push(UnsupportedItem {
                    kind: "artifact".to_owned(),
                    source: artifact.slug.clone(),
                    reason: format!(
                        "only HTML artifacts are supported; this {} artifact was skipped",
                        artifact.kind
                    ),
                });
                continue;
            }
            let Some(owner_id) = self.users.get(&artifact.owner).copied() else {
                self.report.unsupported.push(UnsupportedItem {
                    kind: "artifact".to_owned(),
                    source: artifact.slug.clone(),
                    reason: format!("owner `{}` is not in the imported users", artifact.owner),
                });
                continue;
            };
            let checksum = dir_hash(&artifact_dir);
            if self
                .checkpoint_matches("artifact", &artifact.slug, &checksum)
                .await
            {
                let artifact_id =
                    stable_id("artifact", &format!("{}:{}", artifact.owner, artifact.slug));
                if let Some(chat_id) = scalar_opt_uuid(
                    self.db,
                    "select chat_id from plugin_artifact.artifact where id = $1",
                    [Value::Uuid(Some(artifact_id))],
                )
                .await?
                {
                    self.artifact_chats
                        .insert((artifact.owner.clone(), artifact.slug.clone()), chat_id);
                }
                self.bump_skipped("artifacts", 1);
                continue;
            }
            let html_path = artifact_dir.join(&artifact.entry);
            let Ok(html) = std::fs::read_to_string(&html_path) else {
                self.warn(format!(
                    "artifact `{}` skipped: entry `{}` is missing or unreadable",
                    artifact.slug, artifact.entry
                ));
                continue;
            };
            // Prefer the legacy artifact chat (its conversation continues as the hidden edit chat).
            let legacy_chat_key = self
                .artifact_chats
                .get(&(artifact.owner.clone(), artifact.slug.clone()))
                .copied();
            let chat_id = legacy_chat_key.unwrap_or_else(|| {
                stable_id(
                    "artifact-chat",
                    &format!("{}:{}", artifact.owner, artifact.slug),
                )
            });
            let item_id = stable_id(
                "artifact-item",
                &format!("{}:{}", artifact.owner, artifact.slug),
            );
            let artifact_id =
                stable_id("artifact", &format!("{}:{}", artifact.owner, artifact.slug));
            let created = artifact
                .created_at
                .clone()
                .unwrap_or_else(|| Utc::now().to_rfc3339());
            let updated = artifact
                .updated_at
                .clone()
                .unwrap_or_else(|| created.clone());
            if legacy_chat_key.is_none() {
                let conversation = format!("artifact:{}:{}", artifact.owner, artifact.slug);
                exec(
                    self.db,
                    "insert into chat (id, owner_id, conversation_id, pi_session_id, title, last_channel, read_only, private, created_at, updated_at)
                     values ($1, $2, $3, $4, $5, 'web', false, false, $6::timestamptz, $7::timestamptz)
                     on conflict (conversation_id) do update
                     set title = excluded.title, created_at = excluded.created_at, updated_at = excluded.updated_at",
                    [
                        Value::Uuid(Some(chat_id)),
                        Value::Uuid(Some(owner_id)),
                        val(&conversation),
                        val(Uuid::new_v4().to_string()),
                        val(&artifact.title),
                        val(created.clone()),
                        val(updated.clone()),
                    ],
                )
                .await?;
            }
            exec(
                self.db,
                "insert into panel_item (id, owner_id, kind, plugin, chat_id, title, icon, created_at, updated_at)
                 values ($1, $2, 'artifact.html', 'artifact', $3, $4, null, $5::timestamptz, $6::timestamptz)
                 on conflict (id) do update
                 set owner_id = excluded.owner_id, chat_id = excluded.chat_id, title = excluded.title,
                     created_at = excluded.created_at, updated_at = excluded.updated_at",
                [
                    Value::Uuid(Some(item_id)),
                    Value::Uuid(Some(owner_id)),
                    Value::Uuid(Some(chat_id)),
                    val(&artifact.title),
                    val(created.clone()),
                    val(updated.clone()),
                ],
            )
            .await?;
            let mut files = serde_json::Map::new();
            for listed in &artifact.files {
                let relative = listed.path.trim_start_matches('/');
                if relative.is_empty() || relative.contains("..") {
                    continue;
                }
                let file_path = artifact_dir.join("files").join(relative);
                let Ok(text) = std::fs::read_to_string(&file_path) else {
                    self.warn(format!(
                        "artifact `{}` file `{}` skipped: binary or unreadable file (the artifact store is text-only)",
                        artifact.slug, relative
                    ));
                    continue;
                };
                files.insert(relative.to_owned(), Json::String(text));
            }
            if let Some(ai) = &artifact.ai {
                files
                    .entry("index.ai.md".to_owned())
                    .or_insert_with(|| Json::String(ai.clone()));
            }
            let files_value = Json::Object(files);
            exec(
                self.db,
                "insert into plugin_artifact.artifact
                 (id, owner_id, item_id, chat_id, title, html, files, created_at, updated_at)
                 values ($1, $2, $3, $4, $5, $6, $7, $8::timestamptz, $9::timestamptz)
                 on conflict (id) do update
                 set owner_id = excluded.owner_id, item_id = excluded.item_id, chat_id = excluded.chat_id,
                     title = excluded.title, html = excluded.html, files = excluded.files,
                     created_at = excluded.created_at, updated_at = excluded.updated_at",
                [
                    Value::Uuid(Some(artifact_id)),
                    Value::Uuid(Some(owner_id)),
                    Value::Uuid(Some(item_id)),
                    Value::Uuid(Some(chat_id)),
                    val(&artifact.title),
                    val(&html),
                    json_val(files_value.clone()),
                    val(created.clone()),
                    val(updated.clone()),
                ],
            )
            .await?;
            let version_id = stable_id(
                "artifact-version",
                &format!("{}:{}:1", artifact.owner, artifact.slug),
            );
            exec(
                self.db,
                "insert into plugin_artifact.artifact_version
                 (id, artifact_id, version, title, description, artifact_title, html, files, author_id, created_at)
                 values ($1, $2, 1, 'Imported artifact', $3, $4, $5, $6, $7, $8::timestamptz)
                 on conflict (artifact_id, version) do update
                 set title = excluded.title, description = excluded.description, artifact_title = excluded.artifact_title,
                     html = excluded.html, files = excluded.files, author_id = excluded.author_id",
                [
                    Value::Uuid(Some(version_id)),
                    Value::Uuid(Some(artifact_id)),
                    val(if artifact.summary.trim().is_empty() {
                        "Imported from legacy Icarus".to_owned()
                    } else {
                        artifact.summary.clone()
                    }),
                    val(&artifact.title),
                    val(&html),
                    json_val(files_value),
                    Value::Uuid(Some(owner_id)),
                    val(created),
                ],
            )
            .await?;
            self.own_object("artifact", item_id, owner_id).await?;
            self.own_object("chat", chat_id, owner_id).await?;
            let role = match artifact.acl.family.as_str() {
                "read" => Some("viewer"),
                "write" | "admin" => Some("editor"),
                _ => None,
            };
            if let Some(role) = role {
                exec(
                    self.db,
                    "insert into object_access (object_kind, object_id, subject_kind, subject_id, role, created_at, updated_at)
                     values ($1, $2, 'registered', $3, $4, now(), now())
                     on conflict (object_kind, object_id, subject_kind, subject_id)
                     do update set role = excluded.role, updated_at = now()",
                    [
                        val("artifact"),
                        Value::Uuid(Some(item_id)),
                        Value::Uuid(Some(Uuid::nil())),
                        val(role),
                    ],
                )
                .await?;
                exec(
                    self.db,
                    "insert into object_access (object_kind, object_id, subject_kind, subject_id, role, created_at, updated_at)
                     values ($1, $2, 'registered', $3, $4, now(), now())
                     on conflict (object_kind, object_id, subject_kind, subject_id)
                     do update set role = excluded.role, updated_at = now()",
                    [
                        val("chat"),
                        Value::Uuid(Some(chat_id)),
                        Value::Uuid(Some(Uuid::nil())),
                        val(role),
                    ],
                )
                .await?;
            }
            if artifact.public_id.is_some() {
                self.note(format!(
                    "artifact `{}` had a public link; public links are not migrated",
                    artifact.slug
                ));
            }
            self.artifact_chats
                .insert((artifact.owner.clone(), artifact.slug.clone()), chat_id);
            self.mark_checkpoint("artifact", &artifact.slug, &checksum)
                .await;
            self.bump_imported("artifacts", 1);
        }
        Ok(())
    }

    async fn ensure_chats(&mut self) -> anyhow::Result<()> {
        for user in self.installation.users.clone() {
            let Some(user_id) = self.users.get(&user.external_id).copied() else {
                continue;
            };
            let user_dir = self.user_dir(&user.external_id);
            let chats_dir = user_dir.join("chats");
            let Ok(entries) = std::fs::read_dir(&chats_dir) else {
                continue;
            };
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect();
            dirs.sort();
            for chat_dir in dirs {
                let chat_path = chat_dir.join("chat.json");
                let Ok(chat) = read_json::<ExportChat>(&chat_path) else {
                    self.warn(format!(
                        "chat file {} is unreadable and was skipped",
                        chat_path.display()
                    ));
                    continue;
                };
                let checksum = dir_hash(&chat_dir);
                let is_task_chat = chat.task.as_ref().is_some_and(|task| {
                    self.task_artifacts
                        .contains_key(&(user.external_id.clone(), task.id.clone()))
                });
                let is_artifact_chat = chat.artifact.as_ref().is_some_and(|slug| {
                    self.artifact_chats
                        .contains_key(&(user.external_id.clone(), slug.clone()))
                });
                let source_id = format!("{}:{}", user.external_id, chat.legacy_id);
                let missing_history = !is_task_chat
                    && !is_artifact_chat
                    && self.has_missing_history(&user.external_id, &chat);
                let conversation = chat
                    .conversation_id
                    .clone()
                    .unwrap_or_else(|| chat.legacy_id.clone());
                let chat_id = if is_artifact_chat {
                    *self
                        .artifact_chats
                        .get(&(
                            user.external_id.clone(),
                            chat.artifact.clone().unwrap_or_default(),
                        ))
                        .unwrap_or(&stable_id(
                            "chat",
                            &format!("{}:{}", user.external_id, conversation),
                        ))
                } else if is_task_chat {
                    let task = chat.task.as_ref().unwrap();
                    *self
                        .artifact_chats
                        .get(&(user.external_id.clone(), format!("task:{}", task.id)))
                        .unwrap_or(&stable_id(
                            "chat",
                            &format!("{}:{}", user.external_id, conversation),
                        ))
                } else {
                    stable_id("chat", &format!("{}:{}", user.external_id, conversation))
                };
                let existing_by_conversation = scalar_opt_uuid(
                    self.db,
                    "select id from chat where conversation_id = $1",
                    [val(&conversation)],
                )
                .await?;
                let chat_id = existing_by_conversation.unwrap_or(chat_id);
                let hide_from_list =
                    missing_history && !self.has_retained_messages(chat_id, &chat).await?;
                if self.checkpoint_matches("chat", &source_id, &checksum).await {
                    // A hidden chat stays hidden on re-import, removing any stale sidebar item.
                    // An unchanged visible chat with its panel item is skipped; a missing panel
                    // item (for example a chat that is visible again after a fixed export) falls
                    // through to rebuild it.
                    if hide_from_list {
                        self.hide_chat_from_panel(chat_id).await?;
                        self.hidden_chats += 1;
                        self.bump_skipped("chats", 1);
                        continue;
                    }
                    if self.panel_item_exists(chat_id).await? || is_task_chat || is_artifact_chat {
                        if let Some(slug) = &chat.artifact {
                            self.artifact_chats
                                .entry((user.external_id.clone(), slug.clone()))
                                .or_insert(chat_id);
                        }
                        self.bump_skipped("chats", 1);
                        continue;
                    }
                }
                let last_session = chat
                    .sessions
                    .last()
                    .map(|session| session.session_id.clone())
                    .filter(|session| !session.trim().is_empty())
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let created = if DateTime::parse_from_rfc3339(&chat.created_at).is_ok() {
                    chat.created_at.clone()
                } else {
                    Utc::now().to_rfc3339()
                };
                let updated = if DateTime::parse_from_rfc3339(&chat.updated_at).is_ok() {
                    chat.updated_at.clone()
                } else {
                    created.clone()
                };
                let title = if chat.title.trim().is_empty() {
                    "New chat".to_owned()
                } else {
                    chat.title.clone()
                };
                let channel = match chat.channel.as_str() {
                    "telegram" | "api" | "web" => chat.channel.as_str(),
                    _ => "web",
                };
                let read_only = is_task_chat;
                let private = chat.workspace.as_deref() == Some("private");
                let exists = scalar_opt_uuid(
                    self.db,
                    "select id from chat where id = $1",
                    [Value::Uuid(Some(chat_id))],
                )
                .await?
                .is_some();
                if exists {
                    exec(
                        self.db,
                        "update chat set owner_id = $2, conversation_id = $3, pi_session_id = $4,
                            title = $5, last_channel = $6, read_only = $7, private = $8,
                            created_at = $9::timestamptz, updated_at = $10::timestamptz where id = $1",
                        [
                            Value::Uuid(Some(chat_id)),
                            Value::Uuid(Some(user_id)),
                            val(&conversation),
                            val(&last_session),
                            val(&title),
                            val(channel),
                            Value::Bool(Some(read_only)),
                            Value::Bool(Some(private)),
                            val(created.clone()),
                            val(updated.clone()),
                        ],
                    )
                    .await?;
                } else {
                    exec(
                        self.db,
                        "insert into chat (id, owner_id, conversation_id, pi_session_id, title, last_channel, read_only, private, created_at, updated_at)
                         values ($1, $2, $3, $4, $5, $6, $7, $8, $9::timestamptz, $10::timestamptz)",
                        [
                            Value::Uuid(Some(chat_id)),
                            Value::Uuid(Some(user_id)),
                            val(&conversation),
                            val(&last_session),
                            val(&title),
                            val(channel),
                            Value::Bool(Some(read_only)),
                            Value::Bool(Some(private)),
                            val(created.clone()),
                            val(updated.clone()),
                        ],
                    )
                    .await?;
                }
                if !is_artifact_chat {
                    self.own_object("chat", chat_id, user_id).await?;
                }
                if is_task_chat {
                    let task = chat.task.as_ref().unwrap();
                    if let Some(artifact_id) = self
                        .task_artifacts
                        .get(&(user.external_id.clone(), task.id.clone()))
                        .copied()
                    {
                        let run_id = stable_id(
                            "artifact-run",
                            &format!("{}:{}:{}", user.external_id, task.id, chat.legacy_id),
                        );
                        let scheduled_for = chat
                            .run_at
                            .clone()
                            .filter(|value| DateTime::parse_from_rfc3339(value).is_ok())
                            .unwrap_or_else(|| created.clone());
                        exec(
                            self.db,
                            "insert into plugin_artifact.artifact_run
                             (id, artifact_id, chat_id, scheduled_for, started_at, finished_at, status, error)
                             values ($1, $2, $3, $4::timestamptz, $5::timestamptz, $6::timestamptz, 'succeeded', null)
                             on conflict (chat_id) do update set artifact_id = excluded.artifact_id, status = 'succeeded'",
                            [
                                Value::Uuid(Some(run_id)),
                                Value::Uuid(Some(artifact_id)),
                                Value::Uuid(Some(chat_id)),
                                val(scheduled_for),
                                val(created.clone()),
                                val(updated.clone()),
                            ],
                        )
                        .await?;
                        if is_artifact_chat {
                            self.own_object("chat", chat_id, user_id).await?;
                        }
                    }
                } else if !is_artifact_chat && !hide_from_list {
                    let folder_id = chat.folder.as_ref().and_then(|folder| {
                        self.folders
                            .get(&(user.external_id.clone(), folder.clone()))
                            .copied()
                    });
                    let archived = chat
                        .archived_at
                        .as_ref()
                        .is_some_and(|value| !value.trim().is_empty());
                    exec(
                        self.db,
                        "insert into panel_item (id, owner_id, kind, plugin, chat_id, title, icon, created_at, updated_at)
                         values ($1, $2, 'chat', null, $1, null, null, $3::timestamptz, $4::timestamptz)
                         on conflict (id) do update
                         set owner_id = excluded.owner_id, updated_at = excluded.updated_at",
                        [
                            Value::Uuid(Some(chat_id)),
                            Value::Uuid(Some(user_id)),
                            val(created.clone()),
                            val(updated.clone()),
                        ],
                    )
                    .await?;
                    exec(
                        self.db,
                        "insert into panel_item_state (item_id, user_id, pinned, archived, folder_id, updated_at)
                         values ($1, $2, false, $3, $4, $5::timestamptz)
                         on conflict (item_id, user_id) do update
                         set archived = excluded.archived, folder_id = excluded.folder_id,
                             updated_at = excluded.updated_at",
                        [
                            Value::Uuid(Some(chat_id)),
                            Value::Uuid(Some(user_id)),
                            Value::Bool(Some(archived)),
                            folder_id.map(|id| Value::Uuid(Some(id))).unwrap_or(Value::Uuid(None)),
                            val(updated.clone()),
                        ],
                    )
                    .await?;
                } else if hide_from_list {
                    self.hide_chat_from_panel(chat_id).await?;
                    self.hidden_chats += 1;
                }
                if !hide_from_list && let Some(place) = &chat.telegram {
                    if place.chat_id > 0 {
                        let place_id = stable_id(
                            "telegram-place",
                            &format!("{}:{}", user.external_id, chat.legacy_id),
                        );
                        let thread = place.thread_id.map(|id| id.to_string()).unwrap_or_default();
                        let metadata = json!({
                            "topic_title": chat.topic_title.clone().unwrap_or_else(|| title.clone())
                        });
                        exec(
                            self.db,
                            "insert into channel_place (id, channel, external_chat, external_thread, external_user, chat_id, metadata, created_at, updated_at)
                             values ($1, 'telegram', $2, $3, $4, $5, $6, now(), now())
                             on conflict (channel, external_chat, external_thread, external_user)
                             do update set chat_id = excluded.chat_id, metadata = excluded.metadata, updated_at = now()",
                            [
                                Value::Uuid(Some(place_id)),
                                val(place.chat_id.to_string()),
                                val(thread),
                                val(place.chat_id.to_string()),
                                Value::Uuid(Some(chat_id)),
                                json_val(metadata),
                            ],
                        )
                        .await?;
                        exec(
                            self.db,
                            "update app_user set telegram_chat_id = $1
                             where id = $2 and telegram is not null and telegram_chat_id is null",
                            [
                                Value::BigInt(Some(place.chat_id)),
                                Value::Uuid(Some(user_id)),
                            ],
                        )
                        .await?;
                    } else {
                        self.warn(format!(
                            "Telegram group chat `{}` (chat id {}) kept as a chat without a bot binding: the new bot supports private chats and topics only",
                            chat.legacy_id, place.chat_id
                        ));
                    }
                }
                let message_count = self
                    .import_messages(&user.external_id, &user_dir, chat_id, &chat)
                    .await?;
                self.bump_imported("chats", 1);
                self.bump_imported("messages", message_count);
                self.mark_checkpoint("chat", &source_id, &checksum).await;
            }
        }
        if self.hidden_chats > 0 {
            let hidden = self.hidden_chats;
            self.note(format!(
                "{hidden} legacy chat(s) with no history were imported hidden from the panel because their session files were missing in the export"
            ));
        }
        Ok(())
    }

    async fn import_messages(
        &mut self,
        external_id: &str,
        user_dir: &Path,
        chat_id: Uuid,
        chat: &ExportChat,
    ) -> anyhow::Result<u64> {
        // Copy attachments and remember their new coordinates.
        let mut attachment_rows: Vec<(usize, Uuid, String, String, String, usize)> = Vec::new();
        let mut by_message: HashMap<usize, Vec<(Uuid, String)>> = HashMap::new();
        for attachment in &chat.attachments {
            let relative = attachment.file.trim_start_matches('/');
            if relative.is_empty() || relative.split('/').any(|part| part == "..") {
                self.warn(format!(
                    "attachment `{}` has an unsafe path and was skipped",
                    attachment.file
                ));
                continue;
            }
            let source = user_dir.join(relative);
            let Ok(bytes) = std::fs::read(&source) else {
                self.warn(format!(
                    "attachment file {} is missing; the reference is kept without bytes",
                    source.display()
                ));
                continue;
            };
            let attachment_id = stable_id(
                "attachment",
                &format!(
                    "{}:{}:{}:{}",
                    external_id, chat.legacy_id, attachment.message_index, attachment.name
                ),
            );
            let uploads = self
                .config
                .data_dir
                .join("chats")
                .join(chat_id.to_string())
                .join("sessions")
                .join("uploads");
            tokio::fs::create_dir_all(&uploads).await?;
            tokio::fs::write(uploads.join(attachment_id.to_string()), &bytes).await?;
            let kind = if attachment.mime.starts_with("image/") {
                "image"
            } else {
                "file"
            };
            let name = if attachment.name.trim().is_empty() {
                "file".to_owned()
            } else {
                attachment.name.clone()
            };
            attachment_rows.push((
                attachment.message_index,
                attachment_id,
                kind.to_owned(),
                name.clone(),
                if attachment.mime.trim().is_empty() {
                    "application/octet-stream".to_owned()
                } else {
                    attachment.mime.clone()
                },
                bytes.len(),
            ));
            by_message
                .entry(attachment.message_index)
                .or_default()
                .push((attachment_id, name));
        }

        let mut rows: Vec<(i32, String, Json, Option<String>, String)> = Vec::new();
        let mut session_index = 0usize;
        let session_ids: Vec<String> = chat
            .sessions
            .iter()
            .map(|session| session.session_id.clone())
            .collect();
        let clear_prefix_marker = format!("import-clear:{chat_id}:");
        let mut seq = 0i32;
        for (index, message) in chat.messages.iter().enumerate() {
            let role_value = message.get("role").and_then(Json::as_str).unwrap_or("");
            let timestamp = message
                .get("timestamp")
                .and_then(Json::as_i64)
                .and_then(DateTime::<Utc>::from_timestamp_millis)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_else(|| Utc::now().to_rfc3339());
            if role_value == "divider" || message.get("divider").is_some() {
                let payload = json!({
                    "role": "divider",
                    "divider": "clear",
                    "timestamp": message.get("timestamp").cloned().unwrap_or_else(|| json!(Utc::now().timestamp_millis())),
                });
                rows.push((
                    seq,
                    "clear".to_owned(),
                    payload,
                    Some(format!("{clear_prefix_marker}{session_index}")),
                    timestamp,
                ));
                seq += 1;
                session_index += 1;
                continue;
            }
            if role_value.is_empty() {
                continue;
            }
            let mut payload = message.clone();
            if role_value == "user"
                && let Some(files) = by_message.get(&index)
            {
                let note = format_attachments_note(files);
                rewrite_attachment_note(&mut payload, &note);
            }
            sanitize_json(&mut payload);
            let session_id = session_ids
                .get(session_index)
                .cloned()
                .or_else(|| session_ids.last().cloned());
            rows.push((seq, role_value.to_owned(), payload, session_id, timestamp));
            seq += 1;
        }

        // Merge with any rows created in the new panel after an earlier import: only rows that
        // belong to the exported legacy sessions (and our own legacy clear dividers) are replaced.
        let legacy_sessions: HashSet<String> = session_ids.iter().cloned().collect();
        let clear_prefix = format!("import-clear:{chat_id}:");
        let existing = self
            .db
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "select seq, role, payload::text as payload, session_id, created_at::text as created_at
                 from chat_message where chat_id = $1 order by seq",
                [Value::Uuid(Some(chat_id))],
            ))
            .await?;
        let mut retained: Vec<(i32, String, Json, Option<String>, String)> = Vec::new();
        for row in existing {
            let old_seq: i32 = row.try_get("", "seq")?;
            let role: String = row.try_get("", "role")?;
            let session_id: Option<String> = row.try_get("", "session_id")?;
            let is_legacy_row = session_id
                .as_deref()
                .is_some_and(|id| legacy_sessions.contains(id) || id.starts_with(&clear_prefix));
            if is_legacy_row {
                continue;
            }
            let payload_text: String = row.try_get("", "payload")?;
            let mut payload: Json =
                serde_json::from_str(&payload_text).unwrap_or_else(|_| json!({}));
            sanitize_json(&mut payload);
            let created_at: String = row.try_get("", "created_at")?;
            retained.push((old_seq, role, payload, session_id, created_at));
        }
        let offset = rows.len() as i32;
        let old_to_new: HashMap<i32, i32> = retained
            .iter()
            .enumerate()
            .map(|(index, (old_seq, ..))| (*old_seq, offset + index as i32))
            .collect();

        let txn = self.db.begin().await?;
        for (old_seq, new_seq) in &old_to_new {
            exec(
                &txn,
                "update chat_attachment set message_seq = $3
                 where chat_id = $1 and message_seq = $2",
                [
                    Value::Uuid(Some(chat_id)),
                    Value::Int(Some(*old_seq)),
                    Value::Int(Some(*new_seq)),
                ],
            )
            .await?;
        }
        exec(
            &txn,
            "delete from chat_message where chat_id = $1",
            [Value::Uuid(Some(chat_id))],
        )
        .await?;
        for (seq, role, payload, session_id, timestamp) in &rows {
            exec(
                &txn,
                "insert into chat_message (chat_id, seq, role, payload, session_id, created_at)
                 values ($1, $2, $3, $4, $5, $6::timestamptz)",
                [
                    Value::Uuid(Some(chat_id)),
                    Value::Int(Some(*seq)),
                    val(role.clone()),
                    json_val(payload.clone()),
                    opt_val(session_id.clone()),
                    val(timestamp.clone()),
                ],
            )
            .await?;
        }
        for (index, (_, role, payload, session_id, timestamp)) in retained.iter().enumerate() {
            exec(
                &txn,
                "insert into chat_message (chat_id, seq, role, payload, session_id, created_at)
                 values ($1, $2, $3, $4, $5, $6::timestamptz)",
                [
                    Value::Uuid(Some(chat_id)),
                    Value::Int(Some(offset + index as i32)),
                    val(role.clone()),
                    json_val(payload.clone()),
                    opt_val(session_id.clone()),
                    val(timestamp.clone()),
                ],
            )
            .await?;
        }
        for (message_index, attachment_id, kind, name, mime, size) in &attachment_rows {
            exec(
                &txn,
                "insert into chat_attachment (id, chat_id, message_seq, kind, name, mime, size)
                 values ($1, $2, $3, $4, $5, $6, $7)
                 on conflict (id) do update
                 set chat_id = excluded.chat_id, message_seq = excluded.message_seq, kind = excluded.kind,
                     name = excluded.name, mime = excluded.mime, size = excluded.size",
                [
                    Value::Uuid(Some(*attachment_id)),
                    Value::Uuid(Some(chat_id)),
                    Value::Int(Some(*message_index as i32)),
                    val(kind.clone()),
                    val(name.clone()),
                    val(mime.clone()),
                    Value::BigInt(Some(*size as i64)),
                ],
            )
            .await?;
            self.bump_imported("chatAttachments", 1);
        }
        txn.commit().await?;
        Ok((rows.len() + retained.len()) as u64)
    }

    async fn ensure_incoming(&mut self) -> anyhow::Result<()> {
        for user in self.installation.users.clone() {
            let Some(user_id) = self.users.get(&user.external_id).copied() else {
                continue;
            };
            let incoming = self.user_dir(&user.external_id).join("incoming");
            let checksum = dir_hash(&incoming);
            let source_id = format!("incoming:{}", user.external_id);
            if self
                .checkpoint_matches("incoming", &source_id, &checksum)
                .await
            {
                self.bump_skipped("incomingFiles", 1);
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&incoming) else {
                self.mark_checkpoint("incoming", &source_id, &checksum)
                    .await;
                continue;
            };
            let workspace = self
                .config
                .data_dir
                .join("users")
                .join(user_id.to_string())
                .join("workspace")
                .join("incoming");
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                let target = workspace.join(name);
                if target.exists() {
                    if let Ok(existing) = tokio::fs::read(&target).await
                        && existing == tokio::fs::read(&path).await?
                    {
                        continue;
                    }
                    self.warn(format!(
                        "incoming file `{}` of {} already exists in the workspace and was kept",
                        name, user.external_id
                    ));
                    continue;
                }
                let bytes = tokio::fs::read(&path).await?;
                tokio::fs::create_dir_all(&workspace).await?;
                tokio::fs::write(&target, bytes).await?;
                self.bump_imported("incomingFiles", 1);
            }
            self.mark_checkpoint("incoming", &source_id, &checksum)
                .await;
        }
        Ok(())
    }

    async fn ensure_memory(&mut self) -> anyhow::Result<()> {
        let family_group = self.ensure_shared_group().await?;
        let first_owner = self.admin_id;
        for user in self.installation.users.clone() {
            let Some(user_id) = self.users.get(&user.external_id).copied() else {
                continue;
            };
            let dir = self.user_dir(&user.external_id).join("memory");
            let checksum = memory_checksum(&dir);
            let source_id = format!("personal:{}", user.external_id);
            if self
                .checkpoint_matches("memory", &source_id, &checksum)
                .await
            {
                self.bump_skipped("memory", 1);
                continue;
            }
            let count = self
                .import_memory_dir(&dir, Some(user_id), None, "personal", user_id)
                .await?;
            self.memory_expected += count;
            self.bump_imported("memory", count);
            self.mark_checkpoint("memory", &source_id, &checksum).await;
        }
        if let Some(group_id) = family_group {
            let dir = self.dir.join("shared-memory");
            let checksum = memory_checksum(&dir);
            let source_id = "shared:family".to_owned();
            if self
                .checkpoint_matches("memory", &source_id, &checksum)
                .await
            {
                self.bump_skipped("memory", 1);
            } else {
                let count = self
                    .import_memory_dir(
                        &dir,
                        Some(first_owner),
                        Some(group_id),
                        "group",
                        first_owner,
                    )
                    .await?;
                self.memory_expected += count;
                self.bump_imported("memory", count);
                self.mark_checkpoint("memory", &source_id, &checksum).await;
            }
        }
        // Embed imported entries when an embedding role is configured; otherwise leave them for
        // the Reindex Knowledge job and say so honestly.
        if self.memory_expected > 0 {
            match self.embed_missing_memory().await {
                Ok(count) => {
                    if count > 0 {
                        self.bump_imported("memoryEmbedded", count);
                    }
                }
                Err(error) => {
                    self.warn(format!(
                        "memory entries were imported without embeddings ({error:#}); choose an embedding model and run Reindex Knowledge on Maintenance"
                    ));
                }
            }
        }
        Ok(())
    }

    async fn import_memory_dir(
        &mut self,
        dir: &Path,
        owner_id: Option<Uuid>,
        group_id: Option<Uuid>,
        scope: &str,
        target_owner: Uuid,
    ) -> anyhow::Result<u64> {
        if !dir.exists() {
            return Ok(0);
        }
        let index = read_optional_json::<MemoryIndex>(&dir.join("index.json"))?.unwrap_or_default();
        let target_condition = match group_id {
            Some(group_id) => format!("scope = 'group' and group_id = '{group_id}'"),
            None => format!("scope = 'personal' and owner_id = '{target_owner}'"),
        };
        let version_target = match group_id {
            Some(group_id) => format!("v.scope = 'group' and v.group_id = '{group_id}'"),
            None => format!("v.scope = 'personal' and v.owner_id = '{target_owner}'"),
        };
        // The previous importer stored facts in the five shelves. Drop its baseline snapshots
        // and the records they mention so the collection-per-file layout replaces them.
        let old_versions = self
            .db
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                format!(
                    "select v.section, v.items, v.collection_id
                     from plugin_memory.memory_version v
                     where {version_target} and v.kind = 'import'
                       and v.section in ('identity', 'preferences', 'people', 'projects', 'general')"
                ),
            ))
            .await?;
        for row in old_versions {
            let section: String = row.try_get("", "section")?;
            let items: Vec<String> = row
                .try_get::<Json>("", "items")
                .ok()
                .and_then(|value| serde_json::from_value(value).ok())
                .unwrap_or_default();
            if items.is_empty() {
                continue;
            }
            let collection = match row.try_get::<Option<Uuid>>("", "collection_id")? {
                Some(id) => Some(id),
                None => self
                    .db
                    .query_one_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        format!(
                            "select id from plugin_memory.memory_collection
                             where {target_condition} and lower(btrim(name)) = lower(btrim($1)) limit 1"
                        ),
                        [val(&section)],
                    ))
                    .await?
                    .and_then(|row| row.try_get::<Uuid>("", "id").ok()),
            };
            if let Some(collection) = collection {
                exec(
                    self.db,
                    "delete from plugin_memory.memory_record
                     where collection_id = $1 and text = any($2::text[])",
                    [
                        Value::Uuid(Some(collection)),
                        Value::Array(
                            ArrayType::String,
                            Some(Box::new(items.iter().map(val).collect())),
                        ),
                    ],
                )
                .await?;
            }
        }
        exec(
            self.db,
            &format!(
                "delete from plugin_memory.memory_version v
                 where {version_target} and v.kind = 'import'
                   and v.section in ('identity', 'preferences', 'people', 'projects', 'general')"
            ),
            [],
        )
        .await?;

        // Collections previously written by the importer are the ones with an import snapshot.
        let managed_rows = self
            .db
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                format!(
                    "select distinct c.id, c.name
                     from plugin_memory.memory_version v
                     join plugin_memory.memory_collection c on c.id = v.collection_id
                     where {version_target} and v.kind = 'import'"
                ),
            ))
            .await?;
        let managed: HashMap<Uuid, String> = managed_rows
            .into_iter()
            .map(|row| {
                Ok((
                    row.try_get::<Uuid>("", "id")?,
                    row.try_get::<String>("", "name")?,
                ))
            })
            .collect::<anyhow::Result<_>>()?;

        let mut inserted = 0u64;
        let mut section_texts: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        // Each legacy file becomes one collection with a mandatory description; its lines become
        // records inside that collection, with dates taken from git provenance.
        for file in index.files {
            let relative = file.path.trim_start_matches('/');
            if relative.is_empty() || relative.split('/').any(|part| part == "..") {
                continue;
            }
            let path = dir.join("files").join(relative);
            let Ok(text) = std::fs::read_to_string(&path) else {
                self.warn(format!(
                    "memory file {} is missing or unreadable; skipped",
                    path.display()
                ));
                continue;
            };
            let file_name = memory_file_name(relative);
            let raw_description =
                memory_file_description(&file.description, &memory_heading(&text));
            let description = if raw_description.trim().is_empty() {
                format!("Imported memory file: {file_name}")
            } else {
                raw_description
            };
            let mut collection_id: Option<Uuid> = None;
            let mut in_frontmatter = text.starts_with("---");
            for (line_index, raw_line) in text.lines().enumerate() {
                let raw_trim = raw_line.trim();
                if in_frontmatter {
                    if line_index == 0 && raw_trim == "---" {
                        continue;
                    }
                    if raw_trim == "---" {
                        in_frontmatter = false;
                    }
                    continue;
                }
                if line_index == 0 && raw_trim == "---" {
                    continue;
                }
                let line = raw_trim;
                if line.is_empty()
                    || line.starts_with('#')
                    || line == "---"
                    || line.starts_with("<!--")
                    || line.starts_with("```")
                {
                    continue;
                }
                let cleaned = strip_age_tag(line.trim_start_matches(['-', '*']).trim());
                if cleaned.is_empty() {
                    continue;
                }
                let mut entry_text = cleaned;
                if entry_text.chars().count() > 2000 {
                    entry_text = entry_text.chars().take(2000).collect();
                    self.warn(format!(
                        "memory line in `{relative}` was truncated to 2000 characters"
                    ));
                }
                let old_text = legacy_prefixed_memory_entry(relative, &entry_text);
                let old_id = stable_id(
                    "memory",
                    &format!(
                        "{scope}:{}:{}:{}:{}",
                        group_id
                            .map(|id| id.to_string())
                            .unwrap_or_else(|| target_owner.to_string()),
                        relative,
                        line_index,
                        old_text
                    ),
                );
                let dedup = (file_name.to_lowercase(), entry_text.trim().to_lowercase());
                if !seen.insert(dedup) {
                    exec(
                        self.db,
                        "delete from plugin_memory.memory_record where id = $1",
                        [Value::Uuid(Some(old_id))],
                    )
                    .await?;
                    continue;
                }
                if collection_id.is_none() {
                    let existing = self
                        .db
                        .query_one_raw(Statement::from_sql_and_values(
                            DatabaseBackend::Postgres,
                            format!(
                                "select id from plugin_memory.memory_collection
                                 where {target_condition} and lower(btrim(name)) = lower(btrim($1))
                                 limit 1"
                            ),
                            [val(&file_name)],
                        ))
                        .await?;
                    let id = match existing {
                        Some(row) => {
                            let id: Uuid = row.try_get("", "id")?;
                            exec(
                                self.db,
                                "update plugin_memory.memory_collection
                                 set name = $2, description = $3, archived_at = null,
                                     updated_at = now()
                                 where id = $1",
                                [Value::Uuid(Some(id)), val(&file_name), val(&description)],
                            )
                            .await?;
                            id
                        }
                        None => {
                            let id = stable_id(
                                "memory-collection",
                                &format!(
                                    "{scope}:{}:{}",
                                    group_id
                                        .map(|id| id.to_string())
                                        .unwrap_or_else(|| target_owner.to_string()),
                                    relative
                                ),
                            );
                            exec(
                                self.db,
                                "insert into plugin_memory.memory_collection
                                 (id, owner_id, group_id, scope, name, description, updated_at)
                                 values ($1, $2, $3, $4, $5, $6, now())",
                                [
                                    Value::Uuid(Some(id)),
                                    Value::Uuid(owner_id),
                                    Value::Uuid(group_id),
                                    val(scope),
                                    val(&file_name),
                                    val(&description),
                                ],
                            )
                            .await?;
                            id
                        }
                    };
                    collection_id = Some(id);
                }
                let collection_id = collection_id.unwrap();
                let date = file
                    .line_dates
                    .get(&line_index.to_string())
                    .filter(|value| DateTime::parse_from_rfc3339(value).is_ok())
                    .cloned()
                    .unwrap_or_else(|| Utc::now().to_rfc3339());
                let id = stable_id(
                    "memory",
                    &format!(
                        "{scope}:{}:{}:{}:{}",
                        group_id
                            .map(|id| id.to_string())
                            .unwrap_or_else(|| target_owner.to_string()),
                        relative,
                        line_index,
                        entry_text
                    ),
                );
                if old_id != id {
                    exec(
                        self.db,
                        "delete from plugin_memory.memory_record where id = $1",
                        [Value::Uuid(Some(old_id))],
                    )
                    .await?;
                }
                // A migrated legacy row may already carry this text under another random id.
                let existing_record = self
                    .db
                    .query_one_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "select id from plugin_memory.memory_record
                         where collection_id = $1 and lower(btrim(text)) = lower(btrim($2))
                         limit 1",
                        [Value::Uuid(Some(collection_id)), val(&entry_text)],
                    ))
                    .await?;
                let result = match existing_record {
                    Some(row) => {
                        let existing_id: Uuid = row.try_get("", "id")?;
                        exec_rows(
                            self.db,
                            "update plugin_memory.memory_record
                             set text = $2, created_at = $3::timestamptz,
                                 updated_at = $3::timestamptz, archived_at = null
                             where id = $1",
                            [Value::Uuid(Some(existing_id)), val(&entry_text), val(&date)],
                        )
                        .await
                    }
                    None => {
                        exec_rows(
                            self.db,
                            "insert into plugin_memory.memory_record
                             (id, collection_id, text, created_at, updated_at)
                             values ($1, $2, $3, $4::timestamptz, $4::timestamptz)
                             on conflict (id) do update
                             set collection_id = excluded.collection_id, text = excluded.text,
                                 created_at = excluded.created_at, updated_at = excluded.updated_at,
                                 archived_at = null",
                            [
                                Value::Uuid(Some(id)),
                                Value::Uuid(Some(collection_id)),
                                val(&entry_text),
                                val(&date),
                            ],
                        )
                        .await
                    }
                };
                match result {
                    Ok(rows) => inserted += rows.min(1),
                    Err(error)
                        if error.to_string().contains("unique")
                            || error.to_string().contains("duplicate") =>
                    {
                        // The same normalized fact already exists in this collection.
                    }
                    Err(error) => return Err(error),
                }
                section_texts
                    .entry(file_name.clone())
                    .or_default()
                    .push(entry_text);
            }
        }
        // Remove collections that disappeared from the legacy index, then drop stale records
        // from the collections that remain. Only import-managed collections are touched.
        let keep_lower: HashSet<String> = section_texts
            .keys()
            .map(|name| name.trim().to_lowercase())
            .collect();
        for (id, name) in &managed {
            if keep_lower.contains(&name.trim().to_lowercase()) {
                continue;
            }
            exec(
                self.db,
                "delete from plugin_memory.memory_record where collection_id = $1",
                [Value::Uuid(Some(*id))],
            )
            .await?;
            exec(
                self.db,
                "delete from plugin_memory.memory_collection where id = $1",
                [Value::Uuid(Some(*id))],
            )
            .await?;
            exec(
                self.db,
                "delete from plugin_memory.memory_version where collection_id = $1 and kind = 'import'",
                [Value::Uuid(Some(*id))],
            )
            .await?;
        }
        for (section, texts) in section_texts {
            if texts.is_empty() {
                continue;
            }
            let collection = self
                .db
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    format!(
                        "select id from plugin_memory.memory_collection
                         where {target_condition} and lower(btrim(name)) = lower(btrim($1))
                         limit 1"
                    ),
                    [val(&section)],
                ))
                .await?;
            let Some(collection) = collection else {
                continue;
            };
            let collection_id: Uuid = collection.try_get("", "id")?;
            let current_texts = Value::Array(
                ArrayType::String,
                Some(Box::new(texts.iter().map(val).collect())),
            );
            exec(
                self.db,
                "delete from plugin_memory.memory_record
                 where collection_id = $1
                   and not (text = any($2::text[]))",
                [Value::Uuid(Some(collection_id)), current_texts],
            )
            .await?;
            let version_id = stable_id(
                "memory-version",
                &format!(
                    "{scope}:{}:{}",
                    group_id
                        .map(|id| id.to_string())
                        .unwrap_or_else(|| target_owner.to_string()),
                    section
                ),
            );
            let items = json!(texts);
            exec(
                self.db,
                "insert into plugin_memory.memory_version
                 (id, owner_id, group_id, scope, section, kind, items, author_id, collection_id)
                 values ($1, $2, $3, $4, $5, 'import', $6, $7, $8)
                 on conflict (id) do update
                 set items = excluded.items, kind = 'import', collection_id = excluded.collection_id,
                     section = excluded.section",
                [
                    Value::Uuid(Some(version_id)),
                    Value::Uuid(owner_id),
                    Value::Uuid(group_id),
                    val(scope),
                    val(&section),
                    json_val(items),
                    Value::Uuid(owner_id),
                    Value::Uuid(Some(collection_id)),
                ],
            )
            .await?;
        }
        Ok(inserted)
    }

    async fn embed_missing_memory(&mut self) -> anyhow::Result<u64> {
        if repo::model_role(self.db, repo::EMBEDDING_ROLE)
            .await?
            .is_none()
        {
            bail!("the embedding role is not configured");
        }
        let client = ModelClient::new(self.db.clone(), self.keys.clone());
        let model = client.embedding_model("memory").await?;
        let mut total = 0u64;
        loop {
            let rows = self
                .db
                .query_all_raw(Statement::from_string(
                    DatabaseBackend::Postgres,
                    "select id, text from plugin_memory.memory_record where embedding is null order by created_at limit 16"
                        .to_owned(),
                ))
                .await?;
            if rows.is_empty() {
                break;
            }
            let ids: Vec<Uuid> = rows
                .iter()
                .map(|row| row.try_get::<Uuid>("", "id"))
                .collect::<Result<_, _>>()?;
            let texts: Vec<String> = rows
                .iter()
                .map(|row| row.try_get::<String>("", "text"))
                .collect::<Result<_, _>>()?;
            let vectors = client.embed("memory", &texts).await?;
            for (id, vector) in ids.into_iter().zip(vectors) {
                let dim = vector.len() as i32;
                exec(
                    self.db,
                    "update plugin_memory.memory_record
                     set embedding = $2, embedding_dim = $3, embedding_model = $4 where id = $1",
                    [
                        Value::Uuid(Some(id)),
                        Value::Vector(Some(PgVector::from(vector))),
                        Value::Int(Some(dim)),
                        val(&model),
                    ],
                )
                .await?;
                total += 1;
            }
        }
        loop {
            let rows = self
                .db
                .query_all_raw(Statement::from_string(
                    DatabaseBackend::Postgres,
                    "select id, name, description from plugin_memory.memory_collection
                     where embedding is null and archived_at is null order by created_at limit 16"
                        .to_owned(),
                ))
                .await?;
            if rows.is_empty() {
                break;
            }
            let ids: Vec<Uuid> = rows
                .iter()
                .map(|row| row.try_get::<Uuid>("", "id"))
                .collect::<Result<_, _>>()?;
            let texts: Vec<String> = rows
                .iter()
                .map(|row| {
                    Ok(format!(
                        "{} — {}",
                        row.try_get::<String>("", "name")?,
                        row.try_get::<String>("", "description")?
                    ))
                })
                .collect::<Result<_, anyhow::Error>>()?;
            let vectors = client.embed("memory", &texts).await?;
            for (id, vector) in ids.into_iter().zip(vectors) {
                let dim = vector.len() as i32;
                exec(
                    self.db,
                    "update plugin_memory.memory_collection
                     set embedding = $2, embedding_dim = $3, embedding_model = $4 where id = $1",
                    [
                        Value::Uuid(Some(id)),
                        Value::Vector(Some(PgVector::from(vector))),
                        Value::Int(Some(dim)),
                        val(&model),
                    ],
                )
                .await?;
            }
        }
        Ok(total)
    }

    async fn ensure_skills(&mut self) -> anyhow::Result<()> {
        for user in self.installation.users.clone() {
            let Some(user_id) = self.users.get(&user.external_id).copied() else {
                continue;
            };
            let file_path = self.user_dir(&user.external_id).join("skills.json");
            let checksum = fs_hash(&file_path);
            if self
                .checkpoint_matches("skills", &user.external_id, &checksum)
                .await
            {
                self.bump_skipped("skills", 1);
                continue;
            }
            let Some(file) = read_optional_json::<SkillsFile>(&file_path)? else {
                self.mark_checkpoint("skills", &user.external_id, &checksum)
                    .await;
                continue;
            };
            for skill in file.skills {
                let name = match normalize_skill_name(&skill.name) {
                    Some(name) => name,
                    None => {
                        self.warn(format!(
                            "skill `{}` of {} has no valid name and was skipped",
                            skill.legacy_id, user.external_id
                        ));
                        continue;
                    }
                };
                if skill.description.trim().is_empty() {
                    self.warn(format!(
                        "skill `{name}` of {} has no description and was skipped",
                        user.external_id
                    ));
                    continue;
                }
                if skill.body.trim().is_empty() {
                    self.warn(format!(
                        "skill `{name}` of {} has no body and was skipped",
                        user.external_id
                    ));
                    continue;
                }
                let id = stable_id(
                    "skill",
                    &format!("{}:{}", user.external_id, skill.legacy_id),
                );
                let body: String = skill.body.trim().chars().take(200_000).collect();
                let description: String = skill.description.trim().chars().take(1024).collect();
                let inserted = exec(
                    self.db,
                    "insert into plugin_skills.skill
                     (id, owner_id, name, description, body, created_at, updated_at)
                     values ($1, $2, $3, $4, $5, now(), now())
                     on conflict (id) do update
                     set owner_id = excluded.owner_id, name = excluded.name, description = excluded.description,
                         body = excluded.body, updated_at = now()",
                    [
                        Value::Uuid(Some(id)),
                        Value::Uuid(Some(user_id)),
                        val(&name),
                        val(&description),
                        val(&body),
                    ],
                )
                .await;
                if let Err(error) = inserted {
                    if error.to_string().contains("skill_name") {
                        self.warn(format!(
                            "skill `{name}` of {} conflicts with another skill name and was skipped",
                            user.external_id
                        ));
                        continue;
                    }
                    return Err(error);
                }
                self.own_object("skill", id, user_id).await?;
                if skill.shared {
                    exec(
                        self.db,
                        "insert into object_access
                           (object_kind, object_id, subject_kind, subject_id, role)
                         values ('skill', $1, 'registered',
                                 '00000000-0000-0000-0000-000000000000'::uuid, 'viewer')
                         on conflict (object_kind, object_id, subject_kind, subject_id)
                         do update set role = 'viewer', updated_at = now()",
                        [Value::Uuid(Some(id))],
                    )
                    .await?;
                } else {
                    exec(
                        self.db,
                        "delete from object_access
                         where object_kind = 'skill' and object_id = $1
                           and subject_kind in ('registered', 'anonymous')",
                        [Value::Uuid(Some(id))],
                    )
                    .await?;
                }
                if !skill.enabled {
                    if skill.shared {
                        exec(
                            self.db,
                            "insert into plugin_skills.skill_preference (skill_id, user_id, enabled)
                             select $1, id, false from app_user
                             on conflict (skill_id, user_id) do update set enabled = false",
                            [Value::Uuid(Some(id))],
                        )
                        .await?;
                    } else {
                        exec(
                            self.db,
                            "insert into plugin_skills.skill_preference (skill_id, user_id, enabled)
                             values ($1, $2, false)
                             on conflict (skill_id, user_id) do update set enabled = false",
                            [Value::Uuid(Some(id)), Value::Uuid(Some(user_id))],
                        )
                        .await?;
                    }
                } else {
                    exec(
                        self.db,
                        "delete from plugin_skills.skill_preference where skill_id = $1",
                        [Value::Uuid(Some(id))],
                    )
                    .await?;
                }
                let version_id = stable_id(
                    "skill-version",
                    &format!("{}:{}:1", user.external_id, skill.legacy_id),
                );
                exec(
                    self.db,
                    "insert into plugin_skills.skill_version
                     (id, skill_id, version, kind, name, description, body, author_id)
                     values ($1, $2, 1, 'create', $3, $4, $5, $6)
                     on conflict (skill_id, version) do update
                     set name = excluded.name, description = excluded.description, body = excluded.body",
                    [
                        Value::Uuid(Some(version_id)),
                        Value::Uuid(Some(id)),
                        val(&name),
                        val(&description),
                        val(&body),
                        Value::Uuid(Some(user_id)),
                    ],
                )
                .await?;
                if skill.hidden {
                    self.note(format!(
                        "skill `{name}` had disable-model-invocation; the new skills plugin has no hidden flag, it stays enabled"
                    ));
                }
                self.bump_imported("skills", 1);
            }
            self.mark_checkpoint("skills", &user.external_id, &checksum)
                .await;
        }
        Ok(())
    }

    async fn ensure_mcp(&mut self) -> anyhow::Result<()> {
        let admin = self.admin_actor().await?;
        for server in self.installation.mcp.servers.clone() {
            let name = server.name.trim();
            if name.is_empty() {
                continue;
            }
            let id = stable_id(
                "mcp",
                &format!("{}:{}", server.legacy_id.trim(), name.to_lowercase()),
            );
            let owner_id = match server.target_kind.as_str() {
                "user" => server
                    .target_external_id
                    .as_ref()
                    .and_then(|external| self.users.get(external).copied())
                    .unwrap_or(self.admin_id),
                _ => self.admin_id,
            };
            let shared = server.target_kind != "user";
            let transport = if server.transport == "stdin" {
                "stdin"
            } else {
                "http"
            };
            let auth = match server.auth.as_str() {
                "bearer" if transport == "http" => "bearer",
                "oauth" if transport == "http" => "oauth",
                _ => "none",
            };
            let header_name = if server.header_name.trim().is_empty() {
                "Authorization".to_owned()
            } else {
                server.header_name.trim().to_owned()
            };
            let prefix = if server.prefix.trim().is_empty() {
                if auth == "bearer" {
                    "Bearer".to_owned()
                } else {
                    String::new()
                }
            } else {
                server.prefix.trim().to_owned()
            };
            let args = json!(server.args);
            let inserted = exec(
                self.db,
                "insert into plugin_mcp.server
                 (id, owner_id, name, description, transport, auth, url, command, args, header_name, prefix,
                  tools, created_at, updated_at)
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, '[]'::jsonb, now(), now())
                 on conflict (id) do update
                 set owner_id = excluded.owner_id, name = excluded.name, description = excluded.description,
                     transport = excluded.transport, auth = excluded.auth, url = excluded.url,
                     command = excluded.command, args = excluded.args, header_name = excluded.header_name,
                     prefix = excluded.prefix, updated_at = now()",
                [
                    Value::Uuid(Some(id)),
                    Value::Uuid(Some(owner_id)),
                    val(name),
                    val(server.description.trim()),
                    val(transport),
                    val(auth),
                    val(server.url.trim()),
                    val(server.command.trim()),
                    json_val(args),
                    val(&header_name),
                    val(&prefix),
                ],
            )
            .await;
            if let Err(error) = inserted {
                if error.to_string().contains("server_name") {
                    self.warn(format!(
                        "MCP server `{name}` conflicts with an existing name and was skipped"
                    ));
                    continue;
                }
                return Err(error);
            }
            self.own_object("mcp_server", id, owner_id).await?;
            if shared {
                exec(
                    self.db,
                    "insert into object_access
                       (object_kind, object_id, subject_kind, subject_id, role)
                     values ('mcp_server', $1, 'registered',
                             '00000000-0000-0000-0000-000000000000'::uuid, 'viewer')
                     on conflict (object_kind, object_id, subject_kind, subject_id)
                     do update set role = 'viewer', updated_at = now()",
                    [Value::Uuid(Some(id))],
                )
                .await?;
            } else {
                exec(
                    self.db,
                    "delete from object_access
                     where object_kind = 'mcp_server' and object_id = $1
                       and subject_kind in ('registered', 'anonymous')",
                    [Value::Uuid(Some(id))],
                )
                .await?;
            }
            if !server.enabled {
                if shared {
                    exec(
                        self.db,
                        "insert into plugin_mcp.server_preference (server_id, user_id, enabled)
                         select $1, id, false from app_user
                         on conflict (server_id, user_id) do update set enabled = false",
                        [Value::Uuid(Some(id))],
                    )
                    .await?;
                } else {
                    exec(
                        self.db,
                        "insert into plugin_mcp.server_preference (server_id, user_id, enabled)
                         values ($1, $2, false)
                         on conflict (server_id, user_id) do update set enabled = false",
                        [Value::Uuid(Some(id)), Value::Uuid(Some(owner_id))],
                    )
                    .await?;
                }
            } else {
                exec(
                    self.db,
                    "delete from plugin_mcp.server_preference where server_id = $1",
                    [Value::Uuid(Some(id))],
                )
                .await?;
            }
            if auth == "bearer" {
                if let Some(token) = self
                    .secrets
                    .mcp
                    .get(&server.legacy_id)
                    .map(|value| value.trim())
                    .filter(|value| !value.is_empty())
                {
                    let short = id.simple().to_string().chars().take(16).collect::<String>();
                    let object = format!("bearer.{short}");
                    self.keys
                        .put(
                            Actor::Person(&admin),
                            Feature::plugin("mcp"),
                            &object,
                            Owner::System,
                            token,
                        )
                        .await
                        .map_err(|error| anyhow::anyhow!("MCP token `{name}`: {error}"))?;
                } else {
                    self.warn(format!(
                        "MCP server `{name}` has no bearer token in the export; it will ask for one on the MCP page"
                    ));
                }
            }
            if auth == "oauth" {
                self.note(format!(
                    "MCP server `{name}` uses OAuth: the person signs in again on the MCP page"
                ));
            }
            self.bump_imported("mcpServers", 1);
        }
        Ok(())
    }

    async fn enable_plugins(&mut self, host: &Arc<icarus_plugin_host::Host>) {
        // The legacy installation had all of these behaviours active; enable the plugins that
        // replace them. `personas` is already on by default, and new-only plugins stay off.
        for plugin in [
            "personas",
            "titles",
            "clock",
            "subagents",
            "artifact",
            "skills",
            "memory",
            "mcp",
            "websearch",
        ] {
            if host.enabled(plugin) {
                continue;
            }
            match host.set_enabled(plugin, true, Some(self.admin_id)).await {
                Ok(()) => self.bump_imported("pluginsEnabled", 1),
                Err(error) => self.warn(format!(
                    "plugin `{plugin}` was not enabled automatically: {error:#}"
                )),
            }
        }
        if self.memory_expected > 0 {
            self.note("imported memory entries are embedded when an embedding role exists; otherwise run Reindex Knowledge on Maintenance");
        }
    }

    async fn verify(&mut self) -> anyhow::Result<()> {
        let checks: Vec<(&str, &str, u64)> = vec![
            (
                "users",
                "select count(*) from app_user",
                self.report.source_counts.get("users").copied().unwrap_or(0),
            ),
            (
                "folders",
                "select count(*) from chat_folder",
                self.report
                    .source_counts
                    .get("folders")
                    .copied()
                    .unwrap_or(0),
            ),
            (
                "chats",
                "select count(*) from chat",
                self.report.source_counts.get("chats").copied().unwrap_or(0),
            ),
            (
                "messages",
                "select count(*) from chat_message",
                self.report
                    .source_counts
                    .get("messages")
                    .copied()
                    .unwrap_or(0),
            ),
            (
                "memory",
                "select count(*) from plugin_memory.memory_record",
                self.memory_expected,
            ),
            (
                "skills",
                "select count(*) from plugin_skills.skill",
                self.report
                    .source_counts
                    .get("skills")
                    .copied()
                    .unwrap_or(0),
            ),
            (
                "artifacts",
                "select count(*) from plugin_artifact.artifact",
                self.report
                    .source_counts
                    .get("artifacts")
                    .copied()
                    .unwrap_or(0),
            ),
            (
                "providers",
                "select count(*) from ai_provider",
                self.report
                    .source_counts
                    .get("providers")
                    .copied()
                    .unwrap_or(0),
            ),
            (
                "mcpServers",
                "select count(*) from plugin_mcp.server",
                self.report
                    .source_counts
                    .get("mcpServers")
                    .copied()
                    .unwrap_or(0),
            ),
        ];
        for (entity, sql, source) in checks {
            let destination = scalar_i64(self.db, sql, Vec::new()).await.unwrap_or(0) as u64;
            let ok = destination >= source;
            self.report.verification.push(Verification {
                entity: entity.to_owned(),
                source,
                destination,
                ok,
            });
        }
        Ok(())
    }
}

fn fs_hash(path: &Path) -> String {
    let mut data = Vec::new();
    if path.is_file() {
        if let Ok(bytes) = std::fs::read(path) {
            data.extend(bytes);
        }
    } else if let Ok(entries) = std::fs::read_dir(path) {
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for child in paths {
            data.extend(fs_hash(&child).bytes());
        }
    }
    fnv(&data)
}

fn dir_hash(path: &Path) -> String {
    let mut data = Vec::new();
    if !path.exists() {
        return fnv(&[]);
    }
    let mut stack = vec![path.to_path_buf()];
    let mut files = Vec::new();
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                files.push(path);
            }
        }
    }
    files.sort();
    for file in files {
        data.extend(file.to_string_lossy().bytes());
        if let Ok(bytes) = std::fs::read(&file) {
            data.extend(bytes);
        }
    }
    fnv(&data)
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn normalize_legacy_schedule(repeat: &Json) -> Option<Json> {
    let kind = repeat.get("kind").and_then(Json::as_str)?;
    let time = repeat
        .get("time")
        .and_then(Json::as_str)
        .unwrap_or("")
        .trim();
    match kind {
        "once" => {
            let date = repeat.get("date").and_then(Json::as_str)?.trim();
            Some(json!({"kind": "once", "date": date, "time": time}))
        }
        "daily" => Some(json!({"kind": "daily", "time": time})),
        "weekly" => {
            let weekdays: Vec<u8> = repeat
                .get("weekdays")
                .and_then(Json::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Json::as_u64)
                        .filter(|day| *day <= 6)
                        .map(|day| day as u8)
                        .collect()
                })
                .unwrap_or_default();
            if weekdays.is_empty() {
                return None;
            }
            Some(json!({"kind": "weekly", "time": time, "weekdays": weekdays}))
        }
        "cron" => {
            let expr = repeat.get("expr").and_then(Json::as_str)?.trim();
            if expr.is_empty() {
                return None;
            }
            Some(json!({"kind": "cron", "expr": expr}))
        }
        _ => None,
    }
}

/// Legacy memory entries sometimes carry the `[YYYY-MM]` provenance tag rendered by the old
/// panel; the new store keeps provenance in timestamps, not in the fact text.
fn strip_age_tag(line: &str) -> String {
    if let Some(rest) = line.strip_prefix('[')
        && let Some(end) = rest.find("] ")
    {
        let tag = &rest[..end];
        if tag.len() == 7
            && tag.as_bytes()[4] == b'-'
            && tag[..4].chars().all(|ch| ch.is_ascii_digit())
            && tag[5..].chars().all(|ch| ch.is_ascii_digit())
        {
            return rest[end + 2..].trim().to_owned();
        }
    }
    line.to_owned()
}

/// The import mapping changed from shelves to one file per legacy file; this version tag makes
/// an existing import re-run once and upgrade its rows.
fn memory_checksum(dir: &Path) -> String {
    format!("files-v2:{}", dir_hash(dir))
}

/// A legacy path becomes the new memory file name: `people/vita.md` -> `people:vita.md`.
fn memory_file_name(relative: &str) -> String {
    relative.replace('/', ":")
}

fn memory_heading(text: &str) -> String {
    let mut in_frontmatter = text.starts_with("---");
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if in_frontmatter {
            if index == 0 && line == "---" {
                continue;
            }
            if line == "---" {
                in_frontmatter = false;
            }
            continue;
        }
        if let Some(heading) = line.strip_prefix('#') {
            let heading = heading.trim_start_matches('#').trim();
            if !heading.is_empty() {
                return heading.chars().take(200).collect();
            }
        }
    }
    String::new()
}

fn memory_file_description(metadata: &str, heading: &str) -> String {
    let metadata = metadata.trim();
    let heading = heading.trim();
    if metadata.is_empty() {
        return heading.to_owned();
    }
    if heading.is_empty() || metadata.to_lowercase().contains(&heading.to_lowercase()) {
        metadata.to_owned()
    } else {
        format!("{metadata} — {heading}")
    }
}

/// What the previous importer stored for a people/projects line (a stem prefix), so a re-import
/// can delete the old row with a different deterministic id.
fn legacy_prefixed_memory_entry(relative: &str, cleaned: &str) -> String {
    if !relative.starts_with("people/") && !relative.starts_with("projects/") {
        return cleaned.to_owned();
    }
    let stem = Path::new(relative)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let mut entry = if !cleaned.to_lowercase().starts_with(&stem.to_lowercase()) {
        format!("{stem}: {cleaned}")
    } else {
        cleaned.to_owned()
    };
    if entry.chars().count() > 2000 {
        entry = entry.chars().take(2000).collect();
    }
    entry
}

fn normalize_skill_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_lowercase();
    let mut name = String::new();
    let mut last_hyphen = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            name.push(ch);
            last_hyphen = false;
        } else if !last_hyphen && !name.is_empty() {
            name.push('-');
            last_hyphen = true;
        }
    }
    let name = name.trim_matches('-').chars().take(64).collect::<String>();
    if name.is_empty() || name.len() > 64 || name.contains("--") {
        return None;
    }
    Some(name)
}

fn format_attachments_note(files: &[(Uuid, String)]) -> String {
    let lines: Vec<String> = files
        .iter()
        .map(|(id, name)| format!("- /sessions/uploads/{id} — {name}"))
        .collect();
    format!("{ATTACHMENT_NOTE}\n{}", lines.join("\n"))
}

fn rewrite_attachment_note(payload: &mut Json, note: &str) {
    let Some(content) = payload.get_mut("content") else {
        return;
    };
    match content {
        Json::String(text) => {
            if let Some(at) = text.find(LEGACY_ATTACHMENT_MARKER) {
                let prefix = text[..at].trim_end().to_owned();
                *text = if prefix.is_empty() {
                    note.to_owned()
                } else {
                    format!("{prefix}\n\n{note}")
                };
            }
        }
        Json::Array(parts) => {
            for part in parts.iter_mut() {
                if let Some(text) = part
                    .get_mut("text")
                    .and_then(|value| value.as_str().map(str::to_owned))
                {
                    let mut value = text;
                    if let Some(at) = value.find(LEGACY_ATTACHMENT_MARKER) {
                        let prefix = value[..at].trim_end().to_owned();
                        value = if prefix.is_empty() {
                            note.to_owned()
                        } else {
                            format!("{prefix}\n\n{note}")
                        };
                        if let Some(object) = part.as_object_mut() {
                            object.insert("text".to_owned(), Json::String(value));
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

async fn backup_installation(config: &Config, db: &DatabaseConnection) -> anyhow::Result<PathBuf> {
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let backups = config.data_dir.join("import-backups");
    tokio::fs::create_dir_all(&backups).await?;
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::set_permissions(&backups, std::fs::Permissions::from_mode(0o700)).await?;
    let dir = backups.join(stamp);
    tokio::fs::create_dir_all(&dir).await?;
    tokio::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).await?;
    // Logical database snapshot: every public and plugin table as JSON arrays.
    let tables = db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select table_schema, table_name from information_schema.tables
             where table_type = 'BASE TABLE'
               and (table_schema = 'public' or table_schema like 'plugin_%')
               and table_name not like 'import_checkpoint'
             order by table_schema, table_name"
                .to_owned(),
        ))
        .await?;
    let mut dump = serde_json::Map::new();
    for row in tables {
        let schema: String = row.try_get("", "table_schema")?;
        let table: String = row.try_get("", "table_name")?;
        if !schema
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            || !table
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            continue;
        }
        let sql = format!(
            "select coalesce(json_agg(t), '[]'::json)::text as value from \"{schema}\".\"{table}\" t"
        );
        if let Ok(Some(value_row)) = db
            .query_one_raw(Statement::from_string(DatabaseBackend::Postgres, sql))
            .await
            && let Ok(text) = value_row.try_get::<String>("", "value")
        {
            dump.insert(format!("{schema}.{table}"), Json::String(text));
        }
    }
    let db_file = dir.join("db.json");
    tokio::fs::write(&db_file, serde_json::to_vec_pretty(&Json::Object(dump))?).await?;
    tokio::fs::set_permissions(&db_file, std::fs::Permissions::from_mode(0o600)).await?;
    // File snapshot for the writable areas the importer may touch.
    for name in ["avatars", "chats", "users", "plugins"] {
        let source = config.data_dir.join(name);
        if source.exists() {
            copy_tree(&source, &dir.join(name)).await?;
        }
    }
    let secrets = config.data_dir.join(".secrets");
    if secrets.exists() {
        tokio::fs::copy(&secrets, dir.join(".secrets")).await?;
    }
    Ok(dir)
}

fn copy_tree<'a>(
    from: &'a Path,
    to: &'a Path,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let mut stack = vec![(from.to_path_buf(), to.to_path_buf())];
        use std::os::unix::fs::PermissionsExt;
        while let Some((source, target)) = stack.pop() {
            tokio::fs::create_dir_all(&target).await?;
            let _ =
                tokio::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).await;
            let mut entries = tokio::fs::read_dir(&source).await?;
            while let Some(entry) = entries.next_entry().await? {
                let file_type = entry.file_type().await?;
                let dest = target.join(entry.file_name());
                if file_type.is_dir() {
                    stack.push((entry.path(), dest));
                } else if file_type.is_file() {
                    tokio::fs::copy(entry.path(), &dest).await?;
                    let _ =
                        tokio::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o600))
                            .await;
                }
            }
        }
        Ok(())
    })
}

pub async fn run(
    db: &DatabaseConnection,
    config: &Config,
    keys: &Arc<Vault>,
    host: &Arc<icarus_plugin_host::Host>,
    dir: &Path,
    options: RunOptions,
) -> anyhow::Result<ImportReport> {
    let (manifest, installation, secrets) = load_bundle(dir)?;
    if installation.users.is_empty() {
        bail!("installation.json has no users; an export without people cannot be imported");
    }
    let source = dir
        .canonicalize()
        .unwrap_or_else(|_| dir.to_path_buf())
        .display()
        .to_string();
    let backup = if options.backup {
        match backup_installation(config, db).await {
            Ok(path) => Some(path.display().to_string()),
            Err(error) => {
                bail!("could not create the pre-import backup: {error:#}");
            }
        }
    } else {
        None
    };
    let mut report = ImportReport {
        mode: "import".to_owned(),
        source: source.clone(),
        format: manifest.format.clone(),
        version: manifest.version,
        exported_at: manifest.exported_at.clone(),
        source_counts: manifest.counts.clone(),
        unsupported: manifest.unsupported.clone(),
        notes: manifest.notes.clone(),
        imported: BTreeMap::new(),
        skipped: BTreeMap::new(),
        warnings: Vec::new(),
        errors: Vec::new(),
        verification: Vec::new(),
        backup,
    };
    if secrets
        .telegram_bot_token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty())
    {
        report.notes.push(TELEGRAM_TOKEN_NOTE.to_owned());
    }
    let mut importer = Importer {
        db,
        config,
        keys,
        dir,
        source,
        manifest,
        installation,
        secrets,
        report,
        users: HashMap::new(),
        admin_id: Uuid::nil(),
        folders: HashMap::new(),
        task_artifacts: HashMap::new(),
        task_artifact_items: HashMap::new(),
        artifact_chats: HashMap::new(),
        memory_expected: 0,
        hidden_chats: 0,
    };

    macro_rules! step {
        ($name:expr, $call:expr) => {
            if let Err(error) = $call.await {
                importer.error(format!("{}: {error:#}", $name));
            }
        };
    }
    step!("users", importer.ensure_users());
    if importer.admin_id.is_nil() {
        // No users could be imported: do not continue into entities that need an owner.
        return finish(false, importer, host).await;
    }
    step!("providers", importer.ensure_providers());
    step!("search", importer.ensure_search());
    step!("settings", importer.ensure_settings());
    step!("folders", importer.ensure_folders());
    step!("tasks", importer.ensure_tasks());
    step!("artifacts", importer.ensure_artifacts());
    step!("chats", importer.ensure_chats());
    step!("incoming", importer.ensure_incoming());
    step!("memory", importer.ensure_memory());
    step!("skills", importer.ensure_skills());
    step!("mcp", importer.ensure_mcp());
    finish(true, importer, host).await
}

async fn finish(
    _ok: bool,
    mut importer: Importer<'_>,
    host: &Arc<icarus_plugin_host::Host>,
) -> anyhow::Result<ImportReport> {
    if !importer.admin_id.is_nil() {
        importer.enable_plugins(host).await;
    }
    if let Err(error) = importer.verify().await {
        importer.error(format!("verification: {error:#}"));
    }
    Ok(importer.report)
}
