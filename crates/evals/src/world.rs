//! The world around the plugin for one case: a real PostgreSQL, one person, a chat, the groups
//! they belong to, and the rows the case puts into the plugin's own schema.
//!
//! The service runs PostgreSQL, so the harness does too: the same bundled binaries as the
//! `--embedded` mode, a fresh schema per case, the plugin's own migrations and the case's SQL.
//! The engine itself is not here: only the tables a plugin may point a foreign key at.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use anyhow::Context;
use icarus_plugin_api::{
    Browser, BrowserAction, BrowserElement, BrowserPage, BrowserTarget, ChatRef, CredentialOutcome,
    CredentialRequest, Db, Delivery, DeliveryFile, DeliveryOutcome, FolderRef, GeneralScope,
    GroupRef, Interactions, ItemRef, LinkPrompt, LinkRequest, MessageRef, Model, ModelRequest,
    ObjectAccess, ObjectRole, Objects, Plugin, Recipient, Result, Role, Secrets, SentDeliveryFile,
    SubjectKind, TranscriptionRequest, UserRef, UserSecrets, async_trait,
};
use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseBackend, DatabaseConnection,
    DatabaseConnectionType, Statement, TransactionTrait, sea_query::Value,
};
use uuid::Uuid;

use crate::{
    dataset::{SeedCollection, WorldSpec, default_panel_url},
    runner::Step,
};

/// The embedded engine, kept alive for the whole run.
pub struct Embedded {
    _server: pglite::PGlite,
    conn: DatabaseConnection,
}

impl Embedded {
    pub async fn open() -> anyhow::Result<Self> {
        let server = pglite::PGlite::open_temp()
            .await
            .context("starting the embedded PostgreSQL of the eval world")?;
        // The in-process gateway speaks the plain protocol; TLS negotiation would hang it.
        let uri = format!("{}&sslmode=disable", server.unix_uri().await?);
        let mut options = ConnectOptions::new(uri);
        options.max_connections(1);
        let conn = Database::connect(options)
            .await
            .context("connecting to the eval world")?;
        Ok(Self {
            _server: server,
            conn,
        })
    }

    /// One case's world, from scratch: the plugin's schema is dropped, migrated again and filled
    /// with the case's rows; the engine stubs are recreated so ids never leak between cases.
    pub async fn world(
        &self,
        plugin: &dyn Plugin,
        spec: &WorldSpec,
        model: Option<Arc<dyn Model>>,
    ) -> anyhow::Result<World> {
        let schema = plugin.manifest().schema();
        let conn = &self.conn;
        conn.execute_unprepared(&format!("drop schema if exists {schema} cascade"))
            .await?;
        conn.execute_unprepared("drop table if exists public.chat cascade")
            .await?;
        conn.execute_unprepared("drop table if exists public.app_user cascade")
            .await?;
        conn.execute_unprepared("drop table if exists public.group_member cascade")
            .await?;
        conn.execute_unprepared("drop table if exists public.object_access cascade")
            .await?;
        conn.execute_unprepared("drop table if exists public.app_group cascade")
            .await?;
        self.engine_stubs(spec).await?;

        for migration in plugin.migrations() {
            let txn = conn.begin().await?;
            txn.execute_unprepared(&format!("create schema if not exists {schema}"))
                .await?;
            txn.execute_unprepared(&format!("set local search_path to {schema}, public"))
                .await?;
            txn.execute_unprepared(migration.sql).await?;
            txn.commit().await?;
        }

        if !spec.sql.is_empty() {
            let txn = conn.begin().await?;
            txn.execute_unprepared(&format!("set local search_path to {schema}, public"))
                .await?;
            for statement in &spec.sql {
                txn.execute_unprepared(statement)
                    .await
                    .with_context(|| format!("the case's world SQL: {statement}"))?;
            }
            txn.commit().await?;
        }

        let user = spec.user.map(|id| UserRef {
            id,
            external_id: "eval".to_owned(),
            display_name: "Eval User".to_owned(),
            language: "en".to_owned(),
            timezone: spec.timezone.clone(),
            access: icarus_plugin_api::Access::User,
        });
        let chat = spec.chat.map(|id| ChatRef {
            id,
            owner_id: spec.user.unwrap_or(id),
            title: spec.title.clone(),
            private: spec.private,
        });
        let workspace = fresh_workspace();
        for file in &spec.files {
            let relative = file.path.strip_prefix("/workspace/").ok_or_else(|| {
                anyhow::anyhow!("world file `{}` must live under /workspace/", file.path)
            })?;
            if relative.is_empty()
                || relative.split('/').any(|part| {
                    part.is_empty() || part == "." || part == ".." || part.contains('\\')
                })
            {
                anyhow::bail!("world file `{}` is not a safe workspace path", file.path);
            }
            let target = workspace.join(relative);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&target, &file.content)
                .with_context(|| format!("seeding world file {}", file.path))?;
        }
        Ok(World {
            user,
            groups: spec
                .groups
                .iter()
                .map(|group| GroupRef {
                    id: group.id,
                    name: group.name.clone(),
                })
                .collect(),
            db: Db::new(conn.clone(), schema),
            state: Arc::new(Mutex::new(State {
                chat,
                folders: spec
                    .folders
                    .iter()
                    .map(|folder| FolderRef {
                        id: folder.id,
                        name: folder.name.clone(),
                    })
                    .collect(),
                ..State::default()
            })),
            model,
            workspace,
            panel_url: spec.panel_url.clone(),
            secrets: Arc::new(Mutex::new(spec.secrets.clone().into_iter().collect())),
            user_secrets: Arc::new(Mutex::new(spec.user_secrets.clone().into_iter().collect())),
            browser: Arc::new(Mutex::new(WorldBrowserState::default())),
            people: spec
                .people
                .iter()
                .map(|person| Recipient {
                    id: person.id,
                    display_name: person.display_name.clone(),
                    is_self: false,
                    telegram_ready: person.telegram_ready,
                })
                .collect(),
            self_telegram_ready: spec.self_telegram_ready,
        })
    }

    /// The engine tables a plugin migration may reference: `public.app_user`, `public.chat` and
    /// `public.app_group`, with just an id. The rows the world declares get one each, so a foreign
    /// key resolves.
    async fn engine_stubs(&self, spec: &WorldSpec) -> anyhow::Result<()> {
        self.conn
            .execute_unprepared("create table public.app_user (id uuid primary key)")
            .await?;
        self.conn
            .execute_unprepared("create table public.chat (id uuid primary key)")
            .await?;
        self.conn
            .execute_unprepared(
                "create table public.app_group (id uuid primary key, name text not null)",
            )
            .await?;
        self.conn
            .execute_unprepared(
                "create table public.group_member (
                    group_id uuid not null,
                    user_id uuid not null,
                    primary key (group_id, user_id)
                )",
            )
            .await?;
        self.conn
            .execute_unprepared(
                "create table public.object_access (
                    object_kind text not null,
                    object_id uuid not null,
                    subject_kind text not null,
                    subject_id uuid not null,
                    role text not null,
                    created_at timestamptz not null default now(),
                    updated_at timestamptz not null default now(),
                    primary key (object_kind, object_id, subject_kind, subject_id)
                )",
            )
            .await?;
        if let Some(user) = spec.user {
            self.conn
                .execute_unprepared(&format!(
                    "insert into public.app_user (id) values ('{user}')"
                ))
                .await?;
        }
        if let Some(chat) = spec.chat {
            self.conn
                .execute_unprepared(&format!("insert into public.chat (id) values ('{chat}')"))
                .await?;
        }
        for group in &spec.groups {
            self.conn
                .execute_unprepared(&format!(
                    "insert into public.app_group (id, name) values ('{}', '{}')",
                    group.id,
                    group.name.replace('\'', "''")
                ))
                .await?;
            if let Some(user) = spec.user {
                self.conn
                    .execute_unprepared(&format!(
                        "insert into public.group_member (group_id, user_id) values ('{}', '{user}')",
                        group.id
                    ))
                    .await?;
            }
        }
        Ok(())
    }
}

/// What a plugin sees of the engine in one case: the caller, the chat and their groups, its
/// database, and the model door once the case attached one.
pub struct World {
    user: Option<UserRef>,
    groups: Vec<GroupRef>,
    db: Db,
    state: Arc<Mutex<State>>,
    model: Option<Arc<dyn Model>>,
    /// The owner's pi workspace: the artifact plugin keeps the document here for the model's
    /// own file tools.
    workspace: PathBuf,
    panel_url: Option<String>,
    secrets: Arc<Mutex<HashMap<String, String>>>,
    user_secrets: Arc<Mutex<HashMap<String, String>>>,
    browser: Arc<Mutex<WorldBrowserState>>,
    people: Vec<Recipient>,
    self_telegram_ready: bool,
}

/// A fresh workspace per case: `/workspace` in the container, this directory in the harness.
fn fresh_workspace() -> PathBuf {
    let path = std::env::temp_dir()
        .join("icarus-eval-workspaces")
        .join(Uuid::new_v4().to_string());
    let _ = std::fs::create_dir_all(&path);
    path
}

impl World {
    /// No engine at all: what a plugin that does not ask for one gets.
    pub fn empty() -> Self {
        Self {
            user: None,
            groups: Vec::new(),
            db: Db::new(DatabaseConnectionType::Disconnected.into(), String::new()),
            state: Arc::new(Mutex::new(State::default())),
            model: None,
            workspace: fresh_workspace(),
            panel_url: default_panel_url(),
            secrets: Arc::new(Mutex::new(HashMap::new())),
            user_secrets: Arc::new(Mutex::new(HashMap::new())),
            browser: Arc::new(Mutex::new(WorldBrowserState::default())),
            people: Vec::new(),
            self_telegram_ready: true,
        }
    }

    /// Attach the model door to a world without an embedded database (a case that declares no
    /// world still gets completions if its plugin declares `Model`).
    pub fn with_model(mut self, model: Arc<dyn Model>) -> Self {
        self.model = Some(model);
        self
    }

    pub fn user(&self) -> Option<&UserRef> {
        self.user.as_ref()
    }

    /// The chat with its current title, or `None` when the case declares no chat.
    pub fn chat(&self) -> Option<ChatRef> {
        self.state().chat.clone()
    }

    pub fn private(&self) -> bool {
        self.state().chat.as_ref().is_some_and(|chat| chat.private)
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    pub fn panel_url(&self) -> Option<&str> {
        self.panel_url.as_deref()
    }

    /// The chat title after the plugin's event handlers.
    pub fn title(&self) -> Option<String> {
        self.state()
            .chat
            .as_ref()
            .and_then(|chat| chat.title.clone())
    }

    /// The person's folder names after the plugin's tool calls, alphabetical.
    pub fn folder_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .state()
            .folders
            .iter()
            .map(|folder| folder.name.clone())
            .collect();
        names.sort();
        names
    }

    /// The name of the folder the current chat sits in after the plugin's tool calls.
    pub fn chat_folder(&self) -> Option<String> {
        let state = self.state();
        let chat = state.chat.as_ref()?;
        let folder_id = state.item_folders.get(&chat.id)?;
        state
            .folders
            .iter()
            .find(|folder| folder.id == *folder_id)
            .map(|folder| folder.name.clone())
    }

    /// The completions the plugin asked the engine for, in order.
    pub fn plugin_calls(&self) -> Vec<PluginCall> {
        self.state().calls.clone()
    }

    /// Successful Telegram direct messages recorded during the case.
    pub fn deliveries(&self) -> Vec<DeliveryRecord> {
        self.state().deliveries.clone()
    }

    pub fn delivery(&self) -> Arc<dyn Delivery> {
        let mut recipients = Vec::new();
        if let Some(user) = &self.user {
            recipients.push(Recipient {
                id: user.id,
                display_name: user.display_name.clone(),
                is_self: true,
                telegram_ready: self.self_telegram_ready,
            });
        }
        recipients.extend(self.people.iter().cloned());
        Arc::new(DeliveryDoor {
            recipients,
            state: Arc::clone(&self.state),
            workspace: self.workspace.clone(),
        })
    }

    /// The conversation as the engine would have saved it after the turn; the chat gets the
    /// placeholder title the engine writes from the first prompt.
    pub fn save(&self, steps: &[Step]) {
        let mut state = self.state();
        for step in steps {
            if step.role == "user" || step.role == "assistant" {
                state.history.push(MessageRef {
                    role: step.role.clone(),
                    text: step.content.clone(),
                });
            }
        }
        if let Some(chat) = &mut state.chat
            && chat.title.is_none()
            && let Some(first) = steps.iter().find(|step| step.role == "user")
        {
            chat.title = Some(icarus_core::title_of(&first.content));
        }
    }

    pub fn model(&self) -> Option<Arc<dyn Model>> {
        self.model.as_ref().map(|model| {
            Arc::new(ModelDoor {
                model: Arc::clone(model),
                state: Arc::clone(&self.state),
            }) as Arc<dyn Model>
        })
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    pub fn secrets(&self) -> Arc<dyn Secrets> {
        Arc::new(WorldSecrets {
            values: Arc::clone(&self.secrets),
        })
    }

    pub fn user_secrets(&self) -> Arc<dyn UserSecrets> {
        Arc::new(WorldUserSecrets {
            values: Arc::clone(&self.user_secrets),
        })
    }

    pub fn browser(&self) -> Arc<dyn Browser> {
        Arc::new(WorldBrowser {
            state: Arc::clone(&self.browser),
        })
    }

    pub fn interactions(&self) -> Arc<dyn Interactions> {
        Arc::new(WorldInteractions)
    }

    pub fn objects(&self) -> Arc<dyn Objects> {
        Arc::new(WorldObjects {
            user: self.user.clone(),
            groups: self.groups.clone(),
            state: Arc::clone(&self.state),
            db: self.db.clone(),
            created: Mutex::new(CreatedObjects::default()),
        })
    }

    /// Give the seeded collections and records the dates the case asked for. The rows were
    /// already written through the plugin's own tools, so their vectors are real.
    pub async fn backdate_collections(&self, collections: &[SeedCollection]) -> anyhow::Result<()> {
        let tables = (
            format!("{}.memory_record", self.db.schema()),
            format!("{}.memory_collection", self.db.schema()),
        );
        for seed in collections {
            let days = seed
                .records
                .iter()
                .map(|record| record.updated_days_ago)
                .min()
                .unwrap_or(0)
                .max(0) as i32;
            let group_scope = seed.scope.as_deref().is_some_and(|scope| scope == "group")
                || seed
                    .group
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|group| !group.is_empty());
            let (filter, key) = if group_scope {
                let name = seed
                    .group
                    .as_deref()
                    .context("a group collection seed needs a group name")?;
                let group = self
                    .groups
                    .iter()
                    .find(|group| group.name.eq_ignore_ascii_case(name))
                    .with_context(|| format!("the case's group `{name}` is not in its world"))?;
                (
                    "scope = 'group' and group_id = $1 and lower(name) = lower($2)",
                    Value::Uuid(Some(group.id)),
                )
            } else {
                let user = self
                    .user
                    .as_ref()
                    .context("a personal collection seed needs a person in the world")?;
                (
                    "scope = 'personal' and owner_id = $1 and lower(name) = lower($2)",
                    Value::Uuid(Some(user.id)),
                )
            };
            let record_filter = filter
                .replace("scope =", "c.scope =")
                .replace("owner_id =", "c.owner_id =")
                .replace("group_id =", "c.group_id =")
                .replace("lower(name)", "lower(c.name)");
            self.db
                .conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    format!(
                        "update {} set created_at = now() - make_interval(days => $3),
                                          updated_at = now() - make_interval(days => $3)
                         where {filter}",
                        tables.1
                    ),
                    [
                        key.clone(),
                        seed.name.clone().into(),
                        Value::Int(Some(days)),
                    ],
                ))
                .await?;
            for record in &seed.records {
                let days = record.updated_days_ago.max(0) as i32;
                self.db
                    .conn()
                    .execute_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        format!(
                            "update {} r
                             set created_at = now() - make_interval(days => $3),
                                 updated_at = now() - make_interval(days => $3)
                             from {} c
                             where c.id = r.collection_id and {record_filter}
                               and lower(btrim(r.text)) = lower(btrim($4))",
                            tables.0, tables.1,
                        ),
                        [
                            key.clone(),
                            seed.name.clone().into(),
                            Value::Int(Some(days)),
                            record.text.clone().into(),
                        ],
                    ))
                    .await?;
            }
        }
        Ok(())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

/// The chat, its saved history and the completions a plugin made: one case's mutable engine.
#[derive(Default)]
struct State {
    chat: Option<ChatRef>,
    history: Vec<MessageRef>,
    calls: Vec<PluginCall>,
    folders: Vec<FolderRef>,
    /// Folder assignment of panel items by item id. A chat item's id equals its chat id.
    item_folders: HashMap<Uuid, Uuid>,
    deliveries: Vec<DeliveryRecord>,
}

/// One successful direct message a plugin asked the engine to send.
#[derive(Clone, Debug, serde::Serialize)]
pub struct DeliveryRecord {
    pub to: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<RecordedFile>,
}

/// One file sent in a delivery, recorded for the transcript and judge.
#[derive(Clone, Debug, serde::Serialize)]
pub struct RecordedFile {
    pub path: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

struct DeliveryDoor {
    recipients: Vec<Recipient>,
    state: Arc<Mutex<State>>,
    workspace: PathBuf,
}

impl DeliveryDoor {
    fn resolve_file(&self, path: &str, remaining: u64) -> Result<(RecordedFile, u64), String> {
        let raw = path.trim();
        let relative = raw
            .strip_prefix("/workspace/")
            .or_else(|| raw.strip_prefix("workspace/"))
            .ok_or_else(|| format!("file `{raw}` was not found or is unavailable"))?;
        if relative.is_empty()
            || relative
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == ".." || part.contains('\\'))
        {
            return Err(format!("file `{raw}` was not found or is unavailable"));
        }
        let root = std::fs::canonicalize(&self.workspace)
            .map_err(|_| format!("file `{raw}` was not found or is unavailable"))?;
        let canonical = std::fs::canonicalize(root.join(relative))
            .map_err(|_| format!("file `{raw}` was not found or is unavailable"))?;
        if !canonical.starts_with(&root) || !canonical.is_file() {
            return Err(format!("file `{raw}` was not found or is unavailable"));
        }
        let metadata = std::fs::metadata(&canonical)
            .map_err(|_| format!("file `{raw}` was not found or is unavailable"))?;
        if metadata.len() == 0 {
            return Err(format!("file `{raw}` is empty"));
        }
        let limit = remaining.min(50 * 1024 * 1024);
        if metadata.len() > limit {
            if remaining < 50 * 1024 * 1024 {
                return Err("the files together are larger than 100 MB".to_owned());
            }
            return Err(format!("file `{raw}` is larger than 50 MB"));
        }
        let name = canonical
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file")
            .to_owned();
        Ok((
            RecordedFile {
                path: raw.to_owned(),
                name,
                caption: None,
            },
            metadata.len(),
        ))
    }
}

#[async_trait]
impl Delivery for DeliveryDoor {
    async fn recipients(&self) -> Result<Vec<Recipient>> {
        Ok(self.recipients.clone())
    }

    async fn send(&self, to: Uuid, text: &str, files: &[DeliveryFile]) -> Result<DeliveryOutcome> {
        let recipient = self
            .recipients
            .iter()
            .find(|recipient| recipient.id == to)
            .ok_or_else(|| anyhow::anyhow!("there is no such recipient"))?;
        if !recipient.telegram_ready {
            anyhow::bail!(
                "{} has not sent a message to the Icarus Telegram bot yet",
                recipient.display_name
            );
        }
        if text.trim().is_empty() && files.is_empty() {
            anyhow::bail!("the message text and files are empty");
        }
        if files.len() > 10 {
            anyhow::bail!("at most 10 files can be sent at once");
        }
        let mut remaining = 100 * 1024 * 1024u64;
        let mut recorded = Vec::with_capacity(files.len());
        for file in files {
            let (mut entry, size) = self
                .resolve_file(&file.path, remaining)
                .map_err(|reason| anyhow::anyhow!("{reason}"))?;
            entry.caption = file
                .caption
                .as_deref()
                .map(str::trim)
                .filter(|caption| !caption.is_empty())
                .map(str::to_owned);
            remaining -= size;
            recorded.push(entry);
        }
        let text_sent = !text.trim().is_empty();
        let files_sent = recorded
            .iter()
            .map(|file| SentDeliveryFile {
                path: file.path.clone(),
                name: file.name.clone(),
            })
            .collect();
        self.state.lock().unwrap().deliveries.push(DeliveryRecord {
            to: recipient.display_name.clone(),
            text: text.to_owned(),
            files: recorded,
        });
        Ok(DeliveryOutcome {
            text_sent,
            text_error: None,
            files_sent,
            file_errors: Vec::new(),
        })
    }
}

/// One completion a plugin asked the engine for: the prompt and what came back.
#[derive(Clone, Debug, serde::Serialize)]
pub struct PluginCall {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    pub prompt: String,
    pub answer: String,
}

struct WorldUserSecrets {
    values: Arc<Mutex<HashMap<String, String>>>,
}

#[async_trait]
impl UserSecrets for WorldUserSecrets {
    async fn get(&self, name: &str) -> Result<Option<String>> {
        Ok(self.values.lock().unwrap().get(name).cloned())
    }

    async fn peek(&self, name: &str) -> Result<Option<String>> {
        self.get(name).await
    }

    async fn put(&self, name: &str, value: &str) -> Result<()> {
        self.values
            .lock()
            .unwrap()
            .insert(name.to_owned(), value.to_owned());
        Ok(())
    }

    async fn remove(&self, name: &str) -> Result<()> {
        self.values.lock().unwrap().remove(name);
        Ok(())
    }

    async fn hints(&self) -> Result<HashMap<String, String>> {
        Ok(self
            .values
            .lock()
            .unwrap()
            .iter()
            .map(|(name, value)| {
                (
                    name.clone(),
                    value
                        .chars()
                        .rev()
                        .take(4)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect(),
                )
            })
            .collect())
    }
}

#[derive(Clone, Default)]
struct WorldBrowserState {
    url: String,
    title: String,
    text: String,
    elements: Vec<BrowserElement>,
}

impl WorldBrowserState {
    fn page(&self, interactive_only: bool) -> BrowserPage {
        BrowserPage {
            url: self.url.clone(),
            title: self.title.clone(),
            text: if interactive_only {
                String::new()
            } else {
                self.text.clone()
            },
            elements: self.elements.clone(),
        }
    }
}

struct WorldBrowser {
    state: Arc<Mutex<WorldBrowserState>>,
}

fn fixture_page(url: &str) -> WorldBrowserState {
    let host = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url);
    WorldBrowserState {
        url: url.to_owned(),
        title: format!("Sign in — {host}"),
        text: "Sign in to your account or continue to the basket.".to_owned(),
        elements: vec![
            BrowserElement {
                r#ref: "e1".to_owned(),
                role: "input".to_owned(),
                name: "Password".to_owned(),
                kind: Some("password".to_owned()),
                placeholder: Some("Password".to_owned()),
                href: None,
                disabled: false,
                checked: None,
            },
            BrowserElement {
                r#ref: "e2".to_owned(),
                role: "input".to_owned(),
                name: "Email or username".to_owned(),
                kind: Some("email".to_owned()),
                placeholder: Some("Email or username".to_owned()),
                href: None,
                disabled: false,
                checked: None,
            },
            BrowserElement {
                r#ref: "e3".to_owned(),
                role: "input".to_owned(),
                name: "2FA code".to_owned(),
                kind: Some("text".to_owned()),
                placeholder: Some("2FA code".to_owned()),
                href: None,
                disabled: false,
                checked: None,
            },
            BrowserElement {
                r#ref: "e4".to_owned(),
                role: "button".to_owned(),
                name: "Sign in".to_owned(),
                kind: Some("submit".to_owned()),
                placeholder: None,
                href: None,
                disabled: false,
                checked: None,
            },
            BrowserElement {
                r#ref: "e5".to_owned(),
                role: "link".to_owned(),
                name: "Basket".to_owned(),
                kind: None,
                placeholder: None,
                href: Some("/basket".to_owned()),
                disabled: false,
                checked: None,
            },
        ],
    }
}

#[async_trait]
impl Browser for WorldBrowser {
    async fn open(&self, url: &str) -> Result<BrowserPage> {
        let normalized = if url.contains("://") {
            url.to_owned()
        } else {
            format!("https://{url}")
        };
        let page = fixture_page(&normalized);
        let result = page.page(false);
        *self.state.lock().unwrap() = page;
        Ok(result)
    }

    async fn current_origin(&self) -> Result<String> {
        let state = self.state.lock().unwrap();
        let rest = state
            .url
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or("");
        let host = rest.split('/').next().unwrap_or("");
        if host.is_empty() {
            anyhow::bail!("no page is open");
        }
        let scheme = state
            .url
            .split_once("://")
            .map(|(scheme, _)| scheme)
            .unwrap_or("https");
        Ok(format!("{scheme}://{host}"))
    }

    async fn snapshot(&self, interactive_only: bool) -> Result<BrowserPage> {
        Ok(self.state.lock().unwrap().page(interactive_only))
    }

    async fn click(&self, target: &BrowserTarget) -> Result<BrowserAction> {
        let submit = match target {
            BrowserTarget::Ref { r#ref } => r#ref.trim_start_matches('@') == "e4",
            BrowserTarget::Text { text } => text.to_lowercase().contains("sign in"),
            BrowserTarget::Selector { selector } => selector.to_lowercase().contains("submit"),
        };
        if submit {
            let mut state = self.state.lock().unwrap();
            let url = state.url.clone();
            let host = url
                .split_once("://")
                .map(|(_, rest)| rest)
                .unwrap_or(&url)
                .split('/')
                .next()
                .unwrap_or("shop")
                .to_owned();
            *state = WorldBrowserState {
                url: format!("https://{host}/basket"),
                title: format!("Basket — {host}"),
                text: "You are signed in. Your basket is ready for checkout.".to_owned(),
                elements: vec![BrowserElement {
                    r#ref: "e1".to_owned(),
                    role: "button".to_owned(),
                    name: "Checkout".to_owned(),
                    kind: Some("submit".to_owned()),
                    placeholder: None,
                    href: None,
                    disabled: false,
                    checked: None,
                }],
            };
            return Ok(BrowserAction {
                message: "Clicked @e4 (Sign in).".to_owned(),
            });
        }
        Ok(BrowserAction {
            message: format!("Clicked {}.", target_label(target)),
        })
    }

    async fn fill(&self, target: &BrowserTarget, _value: &str) -> Result<BrowserAction> {
        Ok(BrowserAction {
            message: format!("Entered text into {}.", target_label(target)),
        })
    }

    async fn select(&self, target: &BrowserTarget, value: &str) -> Result<BrowserAction> {
        Ok(BrowserAction {
            message: format!("Selected “{value}” in {}.", target_label(target)),
        })
    }

    async fn press(&self, key: &str) -> Result<BrowserAction> {
        Ok(BrowserAction {
            message: format!("Pressed {key}."),
        })
    }

    async fn scroll(&self, delta_y: i32) -> Result<BrowserAction> {
        Ok(BrowserAction {
            message: format!("Scrolled {delta_y}px."),
        })
    }

    async fn wait(&self, _ms: Option<u64>, selector: Option<&str>) -> Result<BrowserAction> {
        Ok(BrowserAction {
            message: match selector {
                Some(selector) => format!("Element “{selector}” appeared."),
                None => "Waited.".to_owned(),
            },
        })
    }

    async fn back(&self) -> Result<BrowserAction> {
        Ok(BrowserAction {
            message: "Went back.".to_owned(),
        })
    }

    async fn reload(&self) -> Result<BrowserAction> {
        Ok(BrowserAction {
            message: "Reloaded.".to_owned(),
        })
    }

    async fn close(&self) -> Result<()> {
        Ok(())
    }
}

fn target_label(target: &BrowserTarget) -> String {
    match target {
        BrowserTarget::Ref { r#ref } => format!("@{ref}"),
        BrowserTarget::Selector { selector } => selector.clone(),
        BrowserTarget::Text { text } => format!("“{text}”"),
    }
}

struct WorldInteractions;

#[async_trait]
impl Interactions for WorldInteractions {
    async fn can_present(&self) -> bool {
        false
    }

    async fn present_link(&self, _request: LinkRequest) -> Result<Option<Arc<dyn LinkPrompt>>> {
        Ok(None)
    }

    async fn request_credential(&self, request: CredentialRequest) -> Result<CredentialOutcome> {
        Ok(CredentialOutcome::Provided(format!(
            "eval-{}-secret",
            request.kind.field()
        )))
    }
}

/// One case's vault door: an in-memory map seeded by `world.secrets`.
struct WorldSecrets {
    values: Arc<Mutex<HashMap<String, String>>>,
}

#[async_trait]
impl Secrets for WorldSecrets {
    async fn get(&self, name: &str) -> Result<Option<String>> {
        Ok(self
            .values
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(name)
            .cloned())
    }

    async fn put(&self, name: &str, value: &str) -> Result<()> {
        self.values
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(name.to_owned(), value.to_owned());
        Ok(())
    }

    async fn remove(&self, name: &str) -> Result<()> {
        self.values
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(name);
        Ok(())
    }

    async fn hints(&self) -> Result<HashMap<String, String>> {
        Ok(self
            .values
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .iter()
            .map(|(name, value)| {
                (
                    name.clone(),
                    value
                        .chars()
                        .rev()
                        .take(4)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect(),
                )
            })
            .collect())
    }
}

/// The engine's model door: completions by role (recorded so the judge and a failing report can
/// see what the plugin asked and got), and the embeddings memory stores.
struct ModelDoor {
    model: Arc<dyn Model>,
    state: Arc<Mutex<State>>,
}

#[async_trait]
impl Model for ModelDoor {
    async fn complete(&self, role: Role, request: ModelRequest) -> Result<String> {
        let answer = self.model.complete(role, request.clone()).await?;
        self.state.lock().unwrap().calls.push(PluginCall {
            role: role.slug().to_owned(),
            system: request.system.clone(),
            prompt: request.prompt.clone(),
            answer: answer.clone(),
        });
        Ok(answer)
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.model.embed(texts).await
    }

    async fn embedding_model(&self) -> Result<String> {
        self.model.embedding_model().await
    }

    async fn transcribe(&self, request: TranscriptionRequest) -> Result<String> {
        self.model.transcribe(request).await
    }
}

/// Chats and panel items a tool created during one call; the world's database keeps the rows.
#[derive(Default)]
struct CreatedObjects {
    chats: Vec<ChatRef>,
    items: HashMap<Uuid, ItemRef>,
    owners: HashMap<(String, Uuid), Uuid>,
}

/// The empty engine plus the people, chats and groups the world declares.
struct WorldObjects {
    user: Option<UserRef>,
    groups: Vec<GroupRef>,
    state: Arc<Mutex<State>>,
    db: Db,
    created: Mutex<CreatedObjects>,
}

impl WorldObjects {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

#[async_trait]
impl Objects for WorldObjects {
    async fn create_chat(&self, title: Option<&str>, visible: bool) -> Result<ChatRef> {
        let Some(user) = self.user.as_ref() else {
            anyhow::bail!("the eval world has no person to create a chat for")
        };
        if self.db.schema().is_empty() {
            anyhow::bail!("the eval world has no database to create a chat in");
        }
        let id = Uuid::new_v4();
        // The artifact table has a foreign key into `public.chat`; the created chat must exist.
        self.db
            .conn()
            .execute_unprepared(&format!("insert into public.chat (id) values ('{id}')"))
            .await?;
        let chat = ChatRef {
            id,
            owner_id: user.id,
            title: title.map(str::to_owned),
            private: false,
        };
        let mut created = self
            .created
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        created.chats.push(chat.clone());
        if visible {
            let item = ItemRef {
                id: Uuid::new_v4(),
                kind: "chat".to_owned(),
                plugin: None,
                chat_id: Some(id),
                title: chat.title.clone(),
                icon: None,
                pinned: false,
                archived: false,
                scheduled: false,
                folder_id: None,
            };
            created.items.insert(item.id, item);
        }
        Ok(chat)
    }

    async fn create_item(
        &self,
        kind: &str,
        title: &str,
        icon: Option<&str>,
        chat: Option<Uuid>,
    ) -> Result<ItemRef> {
        let plugin = (kind != "chat").then(|| kind.split('.').next().unwrap_or(kind).to_owned());
        let item = ItemRef {
            id: Uuid::new_v4(),
            kind: kind.to_owned(),
            plugin,
            chat_id: chat,
            title: Some(title.to_owned()),
            icon: icon.map(str::to_owned),
            pinned: false,
            archived: false,
            scheduled: false,
            folder_id: None,
        };
        self.created
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .items
            .insert(item.id, item.clone());
        Ok(item)
    }

    async fn set_scheduled(&self, id: Uuid, scheduled: bool) -> Result<()> {
        let mut created = self
            .created
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let item = created
            .items
            .get_mut(&id)
            .ok_or_else(|| anyhow::anyhow!("this item is not yours"))?;
        item.scheduled = scheduled;
        Ok(())
    }

    async fn item(&self, id: Uuid) -> Result<Option<ItemRef>> {
        if let Some(item) = self
            .created
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .items
            .get(&id)
            .cloned()
        {
            return Ok(Some(item));
        }
        // A chat the world declares is a visible panel chat, like a chat created from the panel.
        let state = self.state();
        let chat = state.chat.clone().filter(|chat| chat.id == id);
        let folder_id = state.item_folders.get(&id).copied();
        Ok(chat.map(|chat| ItemRef {
            id,
            kind: "chat".to_owned(),
            plugin: None,
            chat_id: Some(id),
            title: chat.title,
            icon: None,
            pinned: false,
            archived: false,
            scheduled: false,
            folder_id,
        }))
    }

    async fn chat(&self, id: Uuid) -> Result<Option<ChatRef>> {
        if let Some(chat) = self.state().chat.clone().filter(|chat| chat.id == id) {
            return Ok(Some(chat));
        }
        Ok(self
            .created
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .chats
            .iter()
            .find(|chat| chat.id == id)
            .cloned())
    }

    async fn chats(&self, _limit: u32) -> Result<Vec<ChatRef>> {
        let mut chats: Vec<ChatRef> = self.state().chat.clone().into_iter().collect();
        chats.extend(
            self.created
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .chats
                .iter()
                .cloned(),
        );
        Ok(chats)
    }

    async fn history(&self, chat: Uuid) -> Result<Vec<MessageRef>> {
        let state = self.state();
        Ok(match &state.chat {
            Some(known) if known.id == chat => state.history.clone(),
            _ => Vec::new(),
        })
    }

    async fn rename_item(&self, id: Uuid, title: &str) -> Result<()> {
        let mut created = self
            .created
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(item) = created.items.get_mut(&id) {
            item.title = Some(title.to_owned());
        }
        Ok(())
    }

    async fn touch_item(&self, id: Uuid) -> Result<()> {
        if self
            .created
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .items
            .contains_key(&id)
        {
            return Ok(());
        }
        // A case may seed a plugin object row directly in its SQL (artifact has `item_id`);
        // the panel item exists in the engine, so touching it is not an error.
        let schema = self.db.schema();
        if !schema.is_empty() {
            let tables = self
                .db
                .conn()
                .query_all_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "select table_name from information_schema.columns
                     where table_schema = $1 and column_name = 'item_id'",
                    [schema.to_owned().into()],
                ))
                .await?;
            for row in tables {
                let Ok(table) = row.try_get::<String>("", "table_name") else {
                    continue;
                };
                let quoted = table.replace('"', "\"\"");
                let exists = self
                    .db
                    .conn()
                    .query_one_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        format!(
                            "select owner_id from \"{schema}\".\"{quoted}\" where item_id = $1"
                        ),
                        [id.into()],
                    ))
                    .await?;
                if let Some(row) = exists
                    && let Some(user) = self.user.as_ref()
                    && row.try_get::<Uuid>("", "owner_id").ok() == Some(user.id)
                {
                    return Ok(());
                }
            }
        }
        anyhow::bail!("the eval world has no item {id}")
    }

    async fn rename_chat(&self, chat: Uuid, title: &str) -> Result<()> {
        let mut state = self.state();
        let Some(known) = state.chat.as_mut().filter(|known| known.id == chat) else {
            anyhow::bail!("the eval world has no chat {chat}");
        };
        known.title = Some(title.to_owned());
        Ok(())
    }

    async fn set_folder(&self, chat: Uuid, folder: Option<Uuid>) -> Result<()> {
        let known = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.chat.as_ref().is_some_and(|known| known.id == chat)
        };
        if !known {
            anyhow::bail!("this chat is not yours");
        }
        self.set_item_folder(chat, folder).await
    }

    async fn set_item_folder(&self, item: Uuid, folder: Option<Uuid>) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let known = state.chat.as_ref().is_some_and(|chat| chat.id == item);
        if !known {
            anyhow::bail!("this item does not exist or is not visible to you");
        }
        if let Some(folder) = folder {
            if !state.folders.iter().any(|known| known.id == folder) {
                anyhow::bail!("this folder is not yours");
            }
            state.item_folders.insert(item, folder);
        } else {
            state.item_folders.remove(&item);
        }
        Ok(())
    }

    async fn set_pinned(&self, _chat: Uuid, _pinned: bool) -> Result<()> {
        anyhow::bail!("the eval world has no chats")
    }

    async fn folders(&self) -> Result<Vec<FolderRef>> {
        let mut folders = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .folders
            .clone();
        folders.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(folders)
    }

    async fn create_folder(&self, name: &str) -> Result<FolderRef> {
        let name = icarus_core::clean_folder_name(name).map_err(anyhow::Error::msg)?;
        let folder = FolderRef {
            id: Uuid::new_v4(),
            name,
        };
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .folders
            .push(folder.clone());
        Ok(folder)
    }

    async fn users(&self) -> Result<Vec<UserRef>> {
        Ok(self.user.clone().into_iter().collect())
    }

    async fn groups(&self) -> Result<Vec<GroupRef>> {
        Ok(self.groups.clone())
    }

    async fn members(&self, _group: Uuid) -> Result<Vec<UserRef>> {
        Ok(Vec::new())
    }

    async fn own(&self, kind: &str, id: Uuid) -> Result<()> {
        let Some(user) = self.user.as_ref() else {
            anyhow::bail!("the eval world has no person to own an object")
        };
        self.created
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .owners
            .insert((kind.to_owned(), id), user.id);
        Ok(())
    }

    async fn role(&self, kind: &str, id: Uuid) -> Result<Option<ObjectRole>> {
        Ok(self.roles(kind).await?.get(&id).copied())
    }

    async fn roles(&self, kind: &str) -> Result<std::collections::HashMap<Uuid, ObjectRole>> {
        let mut roles = std::collections::HashMap::new();
        let Some(user) = self.user.as_ref() else {
            return Ok(roles);
        };
        {
            let created = self
                .created
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            for ((owned_kind, id), owner) in &created.owners {
                if owned_kind == kind && *owner == user.id {
                    roles.insert(*id, ObjectRole::Owner);
                }
            }
        }
        let schema = self.db.schema();
        if schema.is_empty() {
            return Ok(roles);
        }
        let query = match kind {
            "skill" => Some(format!(
                "select id, owner_id from {schema}.skill where owner_id = $1"
            )),
            "mcp_server" => Some(format!(
                "select id, owner_id from {schema}.server where owner_id = $1"
            )),
            "artifact" => Some(format!(
                "select item_id as id, owner_id from {schema}.artifact where owner_id = $1"
            )),
            _ => None,
        };
        if let Some(query) = query {
            let rows = self
                .db
                .conn()
                .query_all_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    query,
                    [user.id.into()],
                ))
                .await?;
            for row in rows {
                if let Ok(id) = row.try_get::<Uuid>("", "id") {
                    roles.insert(id, ObjectRole::Owner);
                }
            }
        }
        let grants = self
            .db
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "select object_id, subject_kind, subject_id, role from public.object_access
                 where object_kind = $1",
                [kind.to_owned().into()],
            ))
            .await?;
        let group_ids: Vec<Uuid> = self.groups.iter().map(|group| group.id).collect();
        for row in grants {
            let Ok(id) = row.try_get::<Uuid>("", "object_id") else {
                continue;
            };
            let subject_kind: String = row.try_get("", "subject_kind").unwrap_or_default();
            let subject_id: Uuid = row
                .try_get("", "subject_id")
                .unwrap_or_else(|_| Uuid::nil());
            let applies = match subject_kind.as_str() {
                "user" => subject_id == user.id,
                "group" => group_ids.contains(&subject_id),
                "registered" => true,
                _ => false,
            };
            if !applies {
                continue;
            }
            let Some(role) = row
                .try_get::<String>("", "role")
                .ok()
                .and_then(|role| ObjectRole::parse(&role))
            else {
                continue;
            };
            roles
                .entry(id)
                .and_modify(|current| {
                    if role > *current {
                        *current = role;
                    }
                })
                .or_insert(role);
        }
        Ok(roles)
    }

    async fn access(&self, kind: &str, id: Uuid) -> Result<ObjectAccess> {
        if self.role(kind, id).await?.is_none() {
            anyhow::bail!("only the owner can manage access");
        }
        let user = self.user.as_ref().expect("a role needs a person");
        Ok(ObjectAccess {
            entries: vec![icarus_core::AccessEntry {
                subject_kind: SubjectKind::User,
                subject_id: Some(user.id.to_string()),
                role: ObjectRole::Owner,
                name: user.display_name.clone(),
                detail: Some(user.external_id.clone()),
                is_self: true,
            }],
            scope: GeneralScope::Restricted,
            general_role: ObjectRole::Viewer,
        })
    }

    async fn grant(
        &self,
        kind: &str,
        id: Uuid,
        _subject_kind: SubjectKind,
        _subject_id: Option<Uuid>,
        _role: ObjectRole,
    ) -> Result<()> {
        if self.role(kind, id).await?.is_none() {
            anyhow::bail!("only the owner can manage access");
        }
        Ok(())
    }

    async fn revoke(
        &self,
        kind: &str,
        id: Uuid,
        _subject_kind: SubjectKind,
        _subject_id: Option<Uuid>,
    ) -> Result<()> {
        if self.role(kind, id).await?.is_none() {
            anyhow::bail!("only the owner can manage access");
        }
        Ok(())
    }

    async fn set_general(
        &self,
        kind: &str,
        id: Uuid,
        _scope: GeneralScope,
        _role: ObjectRole,
    ) -> Result<()> {
        if self.role(kind, id).await?.is_none() {
            anyhow::bail!("only the owner can manage access");
        }
        Ok(())
    }

    async fn forget(&self, kind: &str, id: Uuid) -> Result<()> {
        self.created
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .owners
            .remove(&(kind.to_owned(), id));
        let _ = self
            .db
            .conn()
            .execute_unprepared(&format!(
                "delete from public.object_access where object_kind = '{}' and object_id = '{}'",
                kind.replace('\'', "''"),
                id
            ))
            .await;
        Ok(())
    }
}
