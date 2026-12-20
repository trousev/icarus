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
    ChatRef, Db, FolderRef, GeneralScope, GroupRef, ItemRef, MessageRef, Model, ModelRequest,
    ObjectAccess, ObjectRole, Objects, Plugin, Result, Role, SubjectKind, TranscriptionRequest,
    UserRef, async_trait,
};
use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseBackend, DatabaseConnection,
    DatabaseConnectionType, Statement, TransactionTrait, sea_query::Value,
};
use uuid::Uuid;

use crate::{
    dataset::{SeedMemory, WorldSpec},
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
                ..State::default()
            })),
            model,
            workspace: fresh_workspace(),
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

    /// The chat title after the plugin's event handlers.
    pub fn title(&self) -> Option<String> {
        self.state()
            .chat
            .as_ref()
            .and_then(|chat| chat.title.clone())
    }

    /// The completions the plugin asked the engine for, in order.
    pub fn plugin_calls(&self) -> Vec<PluginCall> {
        self.state().calls.clone()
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

    pub fn objects(&self) -> Arc<dyn Objects> {
        Arc::new(WorldObjects {
            user: self.user.clone(),
            groups: self.groups.clone(),
            state: Arc::clone(&self.state),
            db: self.db.clone(),
            created: Mutex::new(CreatedObjects::default()),
        })
    }

    /// Give the seeded memories the dates the case asked for. The rows were already written by
    /// the plugin's own `add_memory`, so their vectors are real.
    pub async fn backdate_memories(&self, memories: &[SeedMemory]) -> anyhow::Result<()> {
        if memories.is_empty() {
            return Ok(());
        }
        let table = format!("{}.memory_entry", self.db.schema());
        for seed in memories {
            let days = seed.updated_days_ago.max(0) as i32;
            let group_scope = seed.scope.as_deref().is_some_and(|scope| scope == "group");
            let (filter, key) = if group_scope {
                let name = seed
                    .group
                    .as_deref()
                    .context("a group memory seed needs a group name")?;
                let group = self
                    .groups
                    .iter()
                    .find(|group| group.name.eq_ignore_ascii_case(name))
                    .with_context(|| format!("the case's group `{name}` is not in its world"))?;
                (
                    "scope = 'group' and group_id = $1 and text = $2",
                    Value::Uuid(Some(group.id)),
                )
            } else {
                let user = self
                    .user
                    .as_ref()
                    .context("a personal memory seed needs a person in the world")?;
                (
                    "scope = 'personal' and owner_id = $1 and text = $2",
                    Value::Uuid(Some(user.id)),
                )
            };
            self.db
                .conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    format!(
                        "update {table}
                         set created_at = now() - make_interval(days => $3),
                             updated_at = now() - make_interval(days => $3)
                         where {filter}"
                    ),
                    [key, seed.text.clone().into(), Value::Int(Some(days))],
                ))
                .await?;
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
        let chat = self.state().chat.clone().filter(|chat| chat.id == id);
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
            folder_id: None,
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

    async fn set_folder(&self, _chat: Uuid, _folder: Option<Uuid>) -> Result<()> {
        anyhow::bail!("the eval world has no chats")
    }

    async fn set_pinned(&self, _chat: Uuid, _pinned: bool) -> Result<()> {
        anyhow::bail!("the eval world has no chats")
    }

    async fn folders(&self) -> Result<Vec<FolderRef>> {
        Ok(Vec::new())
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
        let Some(user) = self.user.as_ref() else {
            return Ok(None);
        };
        let owner = self
            .created
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .owners
            .get(&(kind.to_owned(), id))
            .copied();
        if owner == Some(user.id) {
            return Ok(Some(ObjectRole::Owner));
        }
        // A case may seed a plugin object row directly in its SQL (`artifact` has `item_id`
        // and `owner_id`); the engine would have an owner grant for it, so the world answers
        // the same way instead of pretending the seeded object has no owner.
        let schema = self.db.schema();
        if !schema.is_empty() && kind.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            let table = format!("{schema}.{kind}");
            if let Ok(Some(row)) = self
                .db
                .conn()
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    format!("select owner_id from {table} where item_id = $1"),
                    [id.into()],
                ))
                .await
            {
                let seeded = row.try_get::<Uuid>("", "owner_id").ok();
                return Ok((seeded == Some(user.id)).then_some(ObjectRole::Owner));
            }
        }
        Ok(None)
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
}
