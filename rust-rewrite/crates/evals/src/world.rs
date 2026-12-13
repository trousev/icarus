//! The world around the plugin for one case: a real PostgreSQL, one person, a chat, the groups
//! they belong to, and the rows the case puts into the plugin's own schema.
//!
//! The service runs PostgreSQL, so the harness does too: the same bundled binaries as the
//! `--embedded` mode, a fresh schema per case, the plugin's own migrations and the case's SQL.
//! The engine itself is not here: only the two tables a plugin may point a foreign key at.

use std::sync::Arc;

use anyhow::Context;
use icarus_plugin_api::{
    ChatRef, Db, FolderRef, GroupRef, MessageRef, Objects, Plugin, Result, UserRef, async_trait,
};
use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DatabaseConnectionType,
    TransactionTrait,
};
use uuid::Uuid;

use crate::dataset::WorldSpec;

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
    pub async fn world(&self, plugin: &dyn Plugin, spec: &WorldSpec) -> anyhow::Result<World> {
        let schema = plugin.manifest().schema();
        let conn = &self.conn;
        conn.execute_unprepared(&format!("drop schema if exists {schema} cascade"))
            .await?;
        conn.execute_unprepared("drop table if exists public.chat cascade")
            .await?;
        conn.execute_unprepared("drop table if exists public.app_user cascade")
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
            access: icarus_plugin_api::Access::User,
        });
        Ok(World {
            user,
            chat: spec.chat.map(|id| ChatRef {
                id,
                owner_id: spec.user.unwrap_or(id),
                title: None,
            }),
            groups: spec
                .groups
                .iter()
                .map(|group| GroupRef {
                    id: group.id,
                    name: group.name.clone(),
                })
                .collect(),
            db: Db::new(conn.clone(), schema),
        })
    }

    /// The engine tables a plugin migration may reference: `public.app_user` and `public.chat`,
    /// with just an id. The rows the world declares get one each, so a foreign key resolves.
    async fn engine_stubs(&self, spec: &WorldSpec) -> anyhow::Result<()> {
        self.conn
            .execute_unprepared("create table public.app_user (id uuid primary key)")
            .await?;
        self.conn
            .execute_unprepared("create table public.chat (id uuid primary key)")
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
        Ok(())
    }
}

/// What a plugin sees of the engine in one case: the caller, the chat and their groups.
pub struct World {
    user: Option<UserRef>,
    chat: Option<ChatRef>,
    groups: Vec<GroupRef>,
    db: Db,
}

impl World {
    /// No engine at all: what a plugin that does not ask for one gets.
    pub fn empty() -> Self {
        Self {
            user: None,
            chat: None,
            groups: Vec::new(),
            db: Db::new(DatabaseConnectionType::Disconnected.into(), String::new()),
        }
    }

    pub fn user(&self) -> Option<&UserRef> {
        self.user.as_ref()
    }

    pub fn chat(&self) -> Option<&ChatRef> {
        self.chat.as_ref()
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    pub fn objects(&self) -> Arc<dyn Objects> {
        Arc::new(WorldObjects {
            user: self.user.clone(),
            chat: self.chat.clone(),
            groups: self.groups.clone(),
        })
    }
}

/// The empty engine plus the people, chats and groups the world declares.
struct WorldObjects {
    user: Option<UserRef>,
    chat: Option<ChatRef>,
    groups: Vec<GroupRef>,
}

#[async_trait]
impl Objects for WorldObjects {
    async fn chat(&self, id: Uuid) -> Result<Option<ChatRef>> {
        Ok(self.chat.clone().filter(|chat| chat.id == id))
    }

    async fn chats(&self, _limit: u32) -> Result<Vec<ChatRef>> {
        Ok(self.chat.clone().into_iter().collect())
    }

    async fn history(&self, _chat: Uuid) -> Result<Vec<MessageRef>> {
        Ok(Vec::new())
    }

    async fn rename_chat(&self, _chat: Uuid, _title: &str) -> Result<()> {
        anyhow::bail!("the eval world has no chats")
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
}
