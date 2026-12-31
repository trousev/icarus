//! The service behind the host: chats, people, groups, the vault and the model, in plugin terms.
//!
//! The host is a crate of its own and never names `repo` or `Vault`; this is the one place where
//! the two meet. `Objects` reuses the same queries the panel uses, with the caller's level, so a
//! plugin can do exactly what the person it acts for can do.

use std::{
    path::PathBuf,
    sync::{Arc, OnceLock, Weak},
};

use axum::http::HeaderMap;
use icarus_core::{Access, ChatFolder};
use icarus_plugin_api::{
    ChatRef, DeliveryFailure, DeliveryFile, DeliveryOutcome, FolderRef, GeneralScope, GroupRef,
    Interactions, ItemRef, LinkPrompt, LinkRequest, MessageRef, ModelRequest, ObjectAccess,
    ObjectRole, Objects, Recipient, Role, RouteError, SentDeliveryFile, SubjectKind,
    TranscriptionRequest, UserRef,
};
use icarus_plugin_host::engine::Engine;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use uuid::Uuid;

use crate::{
    access,
    channel::{self, TurnRequest},
    config::Config,
    entity::{app_user, chat, panel_item},
    http::AppState,
    keys::{Actor, Feature, Module, Owner, Vault},
    local_files::{self, FileResolveError},
    model_client::ModelClient,
    panel_events::{self, ItemChange, PanelBus},
    permissions::{self, PermissionError},
    pi::{Pi, content_text},
    repo,
};

/// What a scheduled run needs from the running service, attached once the host exists.
struct Runtime {
    // Weak references on purpose: the host holds the engine, the engine holds the runtime,
    // and pi holds the host. Strong links here would keep the whole service (and its database
    // pool) alive after the state is dropped.
    pi: Weak<Pi>,
    host: Weak<icarus_plugin_host::Host>,
}

/// The service's implementation of what the host may ask for.
pub struct Service {
    pub db: DatabaseConnection,
    pub config: Config,
    pub keys: Arc<Vault>,
    pub model: ModelClient,
    pub panel: Arc<PanelBus>,
    pub interactions: Arc<crate::telegram::Interactions>,
    runtime: OnceLock<Runtime>,
}

impl Service {
    pub fn new(db: DatabaseConnection, config: Config, keys: Arc<Vault>) -> Self {
        let model = ModelClient::new(db.clone(), keys.clone());
        Self {
            db,
            config,
            keys,
            model,
            panel: Arc::new(PanelBus::new()),
            interactions: Arc::new(crate::telegram::Interactions::new()),
            runtime: OnceLock::new(),
        }
    }

    /// The pi registry and the host are created after the engine; scheduled runs use them.
    pub fn attach_runtime(&self, pi: &Arc<Pi>, host: Weak<icarus_plugin_host::Host>) {
        let _ = self.runtime.set(Runtime {
            pi: Arc::downgrade(pi),
            host,
        });
    }

    fn user_ref(&self, user: &app_user::Model) -> UserRef {
        caller_with_timezone(user, self.config.default_timezone.as_deref())
    }
}

/// A signed-in person in plugin terms: the host and the plugin pages both need it.
pub fn caller(user: &app_user::Model) -> UserRef {
    caller_with_timezone(user, None)
}

/// The same, with the old installation-wide timezone as the fallback when the profile has none.
pub fn caller_with_timezone(user: &app_user::Model, default_timezone: Option<&str>) -> UserRef {
    let timezone = user
        .timezone
        .as_deref()
        .map(str::trim)
        .filter(|zone| crate::config::is_valid_timezone(zone))
        .map(str::to_owned)
        .or_else(|| {
            default_timezone
                .map(str::trim)
                .filter(|zone| crate::config::is_valid_timezone(zone))
                .map(str::to_owned)
        });
    UserRef {
        id: user.id,
        external_id: user.external_id.clone(),
        display_name: user.display_name.clone(),
        language: user.bot_language.clone(),
        timezone,
        access: access::level(user),
    }
}

#[async_trait::async_trait]
impl Engine for Service {
    fn objects(
        &self,
        plugin: &'static str,
        user: Option<&UserRef>,
        access: Access,
    ) -> Arc<dyn Objects> {
        Arc::new(ObjectsImpl {
            db: self.db.clone(),
            config: self.config.clone(),
            keys: self.keys.clone(),
            plugin,
            user: user.cloned(),
            access,
            default_timezone: self.config.default_timezone.clone(),
            panel: self.panel.clone(),
            pi: self.runtime.get().and_then(|runtime| runtime.pi.upgrade()),
        })
    }

    fn interactions(
        &self,
        _plugin: &'static str,
        user: Option<&UserRef>,
        _access: Access,
        chat: Option<&ChatRef>,
    ) -> Arc<dyn Interactions> {
        Arc::new(InteractionsDoor {
            db: self.db.clone(),
            config: self.config.clone(),
            keys: self.keys.clone(),
            interactions: self.interactions.clone(),
            user: user.cloned(),
            chat: chat.cloned(),
        })
    }

    async fn secret(
        &self,
        plugin: &'static str,
        name: &str,
        _user: Option<Uuid>,
    ) -> anyhow::Result<Option<String>> {
        match self
            .keys
            .read(
                Actor::Service,
                Feature::plugin(plugin),
                name,
                Owner::System,
                Module::plugin(plugin),
                &format!("plugin {plugin} reads its `{name}`"),
            )
            .await
        {
            Ok(secret) => Ok(Some(secret.expose().to_owned())),
            Err(crate::keys::Error::NotFound) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn panel_url(&self) -> Option<String> {
        self.config.panel_url.clone()
    }

    async fn secret_readonly(
        &self,
        plugin: &'static str,
        name: &str,
        _user: Option<Uuid>,
    ) -> anyhow::Result<Option<String>> {
        match self
            .keys
            .peek(Actor::Service, Feature::plugin(plugin), name, Owner::System)
            .await
        {
            Ok(secret) => Ok(Some(secret.expose().to_owned())),
            Err(crate::keys::Error::NotFound) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn put_secret(
        &self,
        plugin: &'static str,
        name: &str,
        user: Option<Uuid>,
        value: &str,
    ) -> anyhow::Result<()> {
        let Some(user) = user else {
            anyhow::bail!("only a person can store a plugin secret");
        };
        let user = repo::find_user(&self.db, user)
            .await?
            .ok_or_else(|| anyhow::anyhow!("there is no person {user}"))?;
        self.keys
            .put(
                Actor::Person(&user),
                Feature::plugin(plugin),
                name,
                Owner::System,
                value,
            )
            .await?;
        Ok(())
    }

    async fn delete_secret(
        &self,
        plugin: &'static str,
        name: &str,
        user: Option<Uuid>,
    ) -> anyhow::Result<()> {
        let Some(user) = user else {
            anyhow::bail!("only a person can remove a plugin secret");
        };
        let user = repo::find_user(&self.db, user)
            .await?
            .ok_or_else(|| anyhow::anyhow!("there is no person {user}"))?;
        self.keys
            .revoke(
                Actor::Person(&user),
                Feature::plugin(plugin),
                name,
                Owner::System,
            )
            .await?;
        Ok(())
    }

    async fn secret_hints(
        &self,
        plugin: &'static str,
    ) -> anyhow::Result<std::collections::HashMap<String, String>> {
        Ok(self
            .keys
            .hints(Feature::plugin(plugin), Owner::System)
            .await?)
    }

    async fn complete(
        &self,
        plugin: &'static str,
        role: Role,
        request: ModelRequest,
    ) -> anyhow::Result<String> {
        self.model.complete(plugin, role, request).await
    }

    async fn embed(&self, plugin: &'static str, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        self.model.embed(plugin, texts).await
    }

    async fn embedding_model(&self, plugin: &'static str) -> anyhow::Result<String> {
        self.model.embedding_model(plugin).await
    }

    async fn transcribe(
        &self,
        plugin: &'static str,
        request: TranscriptionRequest,
    ) -> anyhow::Result<String> {
        let reason = format!("transcribing audio for plugin {plugin}");
        self.model
            .transcribe(Module::plugin(plugin), &reason, &request)
            .await
    }

    fn data_dir(&self) -> PathBuf {
        self.config.data_dir.clone()
    }

    async fn groups_of(&self, user: Uuid) -> anyhow::Result<Vec<Uuid>> {
        Ok(repo::user_groups(&self.db, user).await?)
    }

    async fn chat(&self, id: Uuid) -> anyhow::Result<Option<ChatRef>> {
        Ok(repo::find_chat(&self.db, id).await?.map(|chat| ChatRef {
            id: chat.id,
            owner_id: chat.owner_id,
            title: chat.title,
            private: chat.private,
        }))
    }

    async fn user(&self, id: Uuid) -> anyhow::Result<Option<UserRef>> {
        Ok(repo::find_user(&self.db, id)
            .await?
            .map(|user| self.user_ref(&user)))
    }

    async fn user_for_headers(&self, headers: &HeaderMap) -> Result<UserRef, RouteError> {
        let user = access::person(&self.db, &self.config, headers)
            .await
            .map_err(|error| RouteError::new(error.status(), error.message().to_owned()))?;
        let user = self.user_ref(&user);
        if user.access < Access::User {
            return Err(RouteError::forbidden(
                "no access yet: an administrator has to grant it",
            ));
        }
        Ok(user)
    }

    async fn user_for_headers_optional(
        &self,
        headers: &HeaderMap,
    ) -> Result<Option<UserRef>, RouteError> {
        let Some(user) = access::person_optional(&self.db, &self.config, headers)
            .await
            .map_err(|error| RouteError::new(error.status(), error.message().to_owned()))?
        else {
            return Ok(None);
        };
        let user = self.user_ref(&user);
        if user.access < Access::User {
            return Err(RouteError::forbidden(
                "no access yet: an administrator has to grant it",
            ));
        }
        Ok(Some(user))
    }

    async fn create_read_only_chat(&self, owner: Uuid, title: &str) -> anyhow::Result<Uuid> {
        if repo::find_user(&self.db, owner).await?.is_none() {
            anyhow::bail!("there is no person {owner}");
        }
        let chat = repo::create_read_only_chat(
            &self.db,
            owner,
            &Uuid::new_v4().to_string(),
            &Uuid::new_v4().to_string(),
            Some(title),
        )
        .await?;
        Ok(chat.id)
    }

    async fn run_scheduled_turn(
        &self,
        owner: Uuid,
        chat_id: Uuid,
        prompt: &str,
    ) -> anyhow::Result<()> {
        let runtime = self
            .runtime
            .get()
            .ok_or_else(|| anyhow::anyhow!("the service runtime is not attached"))?;
        let pi = runtime
            .pi
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("the pi registry is gone"))?;
        let host = runtime
            .host
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("the plugin host is gone"))?;
        let chat = repo::find_chat(&self.db, chat_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("there is no chat {chat_id}"))?;
        if chat.owner_id != owner {
            anyhow::bail!("chat `{chat_id}` does not belong to the scheduled task owner");
        }
        if !chat.read_only {
            anyhow::bail!("a scheduled run must use a read-only chat");
        }
        let state = AppState {
            db: self.db.clone(),
            config: self.config.clone(),
            pi,
            keys: self.keys.clone(),
            plugins: host,
            telegram: Arc::new(crate::telegram::Controller::new()),
            panel: self.panel.clone(),
            interactions: self.interactions.clone(),
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink = Arc::new(RunSink { tx });
        let run = channel::start_turn(
            &state,
            TurnRequest {
                chat,
                channel: "schedule",
                text: prompt.to_owned(),
                attachment_ids: Vec::new(),
            },
            Some(sink),
        )
        .await
        .map_err(|error| match error {
            channel::TurnError::Busy => anyhow::anyhow!("the chat is already busy"),
            channel::TurnError::BadRequest(message) => anyhow::anyhow!(message),
            channel::TurnError::Database(error) => anyhow::anyhow!(error),
            channel::TurnError::Pi(error) => error,
        })?;
        let outcome = rx.recv().await;
        let _ = run.task.await;
        match outcome {
            Some(Ok(())) => Ok(()),
            Some(Err(message)) => anyhow::bail!(message),
            None => anyhow::bail!("the turn ended without an answer"),
        }
    }

    async fn copy_chat_access(
        &self,
        chat: Uuid,
        source_kind: &str,
        source_id: Uuid,
    ) -> anyhow::Result<()> {
        repo::copy_object_access(&self.db, source_kind, source_id, permissions::CHAT, chat).await?;
        Ok(())
    }

    async fn delivery_recipients(&self, user: Option<Uuid>) -> anyhow::Result<Vec<Recipient>> {
        let user_id = user.ok_or_else(|| anyhow::anyhow!("only a person can send a message"))?;
        let caller = repo::find_user(&self.db, user_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("there is no person {user_id}"))?;
        if access::level(&caller) < Access::User {
            anyhow::bail!("this needs the access level `user`");
        }
        let mut allowed: std::collections::HashSet<Uuid> = [user_id].into_iter().collect();
        for group in repo::user_groups(&self.db, user_id).await? {
            for member in repo::group_members(&self.db, group).await? {
                allowed.insert(member.id);
            }
        }
        let mut recipients: Vec<Recipient> = repo::list_users(&self.db)
            .await?
            .into_iter()
            .filter(|person| allowed.contains(&person.id) && access::level(person) >= Access::User)
            .map(|person| Recipient {
                id: person.id,
                display_name: person.display_name.clone(),
                is_self: person.id == user_id,
                telegram_ready: person.telegram_chat_id.is_some(),
            })
            .collect();
        recipients.sort_by(|left, right| {
            left.display_name
                .to_lowercase()
                .cmp(&right.display_name.to_lowercase())
                .then(left.id.cmp(&right.id))
        });
        Ok(recipients)
    }

    async fn send_delivery(
        &self,
        user: Option<Uuid>,
        to: Uuid,
        text: &str,
        files: &[DeliveryFile],
    ) -> anyhow::Result<DeliveryOutcome> {
        const MAX_FILES: usize = 10;
        const MAX_TOTAL_BYTES: u64 = 100 * 1024 * 1024;
        let user_id = user.ok_or_else(|| anyhow::anyhow!("only a person can send a message"))?;
        let caller = repo::find_user(&self.db, user_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("there is no person {user_id}"))?;
        if access::level(&caller) < Access::User {
            anyhow::bail!("this needs the access level `user`");
        }
        let target = repo::find_user(&self.db, to)
            .await?
            .ok_or_else(|| anyhow::anyhow!("there is no such person"))?;
        if access::level(&target) < Access::User {
            anyhow::bail!("{} has no access yet", target.display_name);
        }
        if target.id != caller.id {
            let mine: std::collections::HashSet<Uuid> = repo::user_groups(&self.db, caller.id)
                .await?
                .into_iter()
                .collect();
            let shared = repo::user_groups(&self.db, target.id)
                .await?
                .iter()
                .any(|group| mine.contains(group));
            if !shared {
                anyhow::bail!("you can only message people who share a group with you");
            }
        }
        if text.trim().is_empty() && files.is_empty() {
            anyhow::bail!("the message text and files are empty");
        }
        if files.len() > MAX_FILES {
            anyhow::bail!("at most {MAX_FILES} files can be sent at once");
        }
        let chat_id = target.telegram_chat_id.ok_or_else(|| {
            if target.telegram.is_none() {
                anyhow::anyhow!(
                    "{} has not linked Telegram in their profile",
                    target.display_name
                )
            } else {
                anyhow::anyhow!(
                    "{} has not sent a message to the Icarus Telegram bot yet",
                    target.display_name
                )
            }
        })?;
        let token = match self
            .keys
            .peek(
                Actor::Service,
                Feature::Telegram,
                crate::telegram::TOKEN_OBJECT,
                Owner::System,
            )
            .await
        {
            Ok(token) => token,
            Err(crate::keys::Error::NotFound) => {
                anyhow::bail!("the Telegram bot is not configured");
            }
            Err(error) => return Err(error.into()),
        };
        let api =
            crate::telegram::api::TelegramApi::new(&self.config.telegram_api_base, token.expose());
        let host = self
            .runtime
            .get()
            .and_then(|runtime| runtime.host.upgrade());
        let mut remaining = MAX_TOTAL_BYTES;
        let mut resolved = Vec::with_capacity(files.len());
        for file in files {
            let limit = remaining.min(crate::telegram::api::UPLOAD_LIMIT);
            match local_files::resolve_for_user_limited(
                self.db.clone(),
                &self.config,
                host.as_deref(),
                &caller,
                &file.path,
                limit,
            )
            .await
            {
                Ok(local) => {
                    if local.bytes.is_empty() {
                        anyhow::bail!("file `{}` is empty", file.path);
                    }
                    remaining = remaining.saturating_sub(local.bytes.len() as u64);
                    resolved.push((file.clone(), local));
                }
                Err(FileResolveError::NotFound) => {
                    anyhow::bail!("file `{}` was not found or is unavailable", file.path);
                }
                Err(FileResolveError::TooLarge) => {
                    if remaining < crate::telegram::api::UPLOAD_LIMIT {
                        anyhow::bail!(
                            "the files together are larger than {} MB",
                            MAX_TOTAL_BYTES / (1024 * 1024)
                        );
                    }
                    anyhow::bail!("file `{}` is larger than 50 MB", file.path);
                }
            }
        }
        let mut outcome = DeliveryOutcome::default();
        if !text.trim().is_empty() {
            let (sent, result) = crate::telegram::reply::send_direct(&api, chat_id, text).await;
            if sent > 0 {
                outcome.text_sent = true;
            }
            match result {
                Ok(()) => {}
                Err(error) if outcome.text_sent => outcome.text_error = Some(error.to_string()),
                Err(error) => return Err(anyhow::anyhow!("{error}")),
            }
        }
        for (file, local) in resolved {
            let caption = file.caption.as_deref().unwrap_or("");
            let name = local.name;
            match crate::telegram::reply::upload_file(
                &api,
                chat_id,
                None,
                caption,
                &name,
                &local.mime,
                local.bytes,
            )
            .await
            {
                Ok(()) => outcome.files_sent.push(SentDeliveryFile {
                    path: file.path,
                    name,
                }),
                Err(reason) => outcome.file_errors.push(DeliveryFailure {
                    path: file.path,
                    reason,
                }),
            }
        }
        Ok(outcome)
    }
}

struct InteractionsDoor {
    db: DatabaseConnection,
    config: Config,
    keys: Arc<Vault>,
    interactions: Arc<crate::telegram::Interactions>,
    user: Option<UserRef>,
    chat: Option<ChatRef>,
}

impl InteractionsDoor {
    async fn target(&self) -> Option<crate::telegram::interactions::Target> {
        let user = self.user.as_ref()?;
        if user.access < Access::User {
            return None;
        }
        let chat = self.chat.as_ref()?;
        let places = repo::channel_places_for_chat(&self.db, chat.id)
            .await
            .ok()?;
        let place = places
            .into_iter()
            .find(|place| place.channel == channel::TELEGRAM)?;
        let (chat_id, thread_id, telegram_user_id) = crate::telegram::interactions::parse_place(
            &place.external_chat,
            &place.external_thread,
            &place.external_user,
        )?;
        Some(crate::telegram::interactions::Target {
            user_id: user.id,
            telegram_user_id,
            chat_id,
            thread_id,
            language: user.language.clone(),
        })
    }

    async fn api(&self) -> Option<crate::telegram::api::TelegramApi> {
        let token = self
            .keys
            .peek(
                Actor::Service,
                Feature::Telegram,
                crate::telegram::TOKEN_OBJECT,
                Owner::System,
            )
            .await
            .ok()?;
        Some(crate::telegram::api::TelegramApi::new(
            &self.config.telegram_api_base,
            token.expose(),
        ))
    }
}

#[async_trait::async_trait]
impl Interactions for InteractionsDoor {
    async fn can_present(&self) -> bool {
        self.target().await.is_some() && self.api().await.is_some()
    }

    async fn present_link(
        &self,
        request: LinkRequest,
    ) -> anyhow::Result<Option<Arc<dyn LinkPrompt>>> {
        let Some(target) = self.target().await else {
            return Ok(None);
        };
        let Some(api) = self.api().await else {
            return Ok(None);
        };
        let prompt = self
            .interactions
            .present(api, target, request)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        Ok(Some(prompt))
    }
}

struct RunSink {
    tx: tokio::sync::mpsc::UnboundedSender<std::result::Result<(), String>>,
}

#[async_trait::async_trait]
impl channel::ReplySink for RunSink {
    async fn event(&self, event: crate::pi::LiveEvent) {
        match event {
            crate::pi::LiveEvent::Done => {
                let _ = self.tx.send(Ok(()));
            }
            crate::pi::LiveEvent::Error(message) => {
                let _ = self.tx.send(Err(message));
            }
            _ => {}
        }
    }
}

/// Chats, folders, people and groups with the caller's level applied, exactly like the panel.
pub struct ObjectsImpl {
    db: DatabaseConnection,
    config: Config,
    keys: Arc<Vault>,
    plugin: &'static str,
    user: Option<UserRef>,
    access: Access,
    default_timezone: Option<String>,
    panel: Arc<PanelBus>,
    pi: Option<Arc<Pi>>,
}

impl ObjectsImpl {
    fn user_ref(&self, user: &app_user::Model) -> UserRef {
        caller_with_timezone(user, self.default_timezone.as_deref())
    }

    fn myself(&self) -> anyhow::Result<&UserRef> {
        self.user
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this plugin acts as the installation, not as a person"))
    }

    fn require_member(&self) -> anyhow::Result<&UserRef> {
        if self.access < Access::User {
            anyhow::bail!("this needs the access level `user`");
        }
        self.myself()
    }

    fn viewer(&self) -> permissions::Viewer {
        match &self.user {
            Some(user) => permissions::Viewer::User(user.id),
            None => permissions::Viewer::Anonymous,
        }
    }

    async fn chat_role(&self, chat_id: Uuid) -> anyhow::Result<Option<ObjectRole>> {
        Ok(permissions::role_for(&self.db, permissions::CHAT, chat_id, self.viewer()).await?)
    }

    async fn item_role(&self, item: &panel_item::Model) -> anyhow::Result<Option<ObjectRole>> {
        let (kind, id) = permissions::item_object(item);
        Ok(permissions::role_for(&self.db, &kind, id, self.viewer()).await?)
    }

    async fn item_ref(&self, item: &panel_item::Model) -> anyhow::Result<ItemRef> {
        let layout = match &self.user {
            Some(user) => repo::panel_item_state(&self.db, item.id, user.id).await?,
            None => None,
        };
        Ok(ItemRef {
            id: item.id,
            kind: item.kind.clone(),
            plugin: item.plugin.clone(),
            chat_id: item.chat_id,
            title: item.title.clone(),
            icon: item.icon.clone(),
            pinned: layout.as_ref().is_some_and(|state| state.pinned),
            archived: layout.as_ref().is_some_and(|state| state.archived),
            scheduled: item.scheduled,
            folder_id: layout.and_then(|state| state.folder_id),
        })
    }
}

#[async_trait::async_trait]
impl Objects for ObjectsImpl {
    async fn create_chat(&self, title: Option<&str>, visible: bool) -> anyhow::Result<ChatRef> {
        let user = self.myself()?;
        let chat = repo::create_chat(
            &self.db,
            user.id,
            &Uuid::new_v4().to_string(),
            &Uuid::new_v4().to_string(),
            title,
        )
        .await?;
        if visible {
            let item = repo::create_chat_item(&self.db, &chat).await?;
            announce_item(
                &self.db,
                self.pi.as_deref(),
                &self.panel,
                item.id,
                ItemChange::Created,
            )
            .await;
        }
        Ok(ChatRef {
            id: chat.id,
            owner_id: chat.owner_id,
            title: chat.title,
            private: chat.private,
        })
    }

    async fn create_item(
        &self,
        kind: &str,
        title: &str,
        icon: Option<&str>,
        chat: Option<Uuid>,
    ) -> anyhow::Result<ItemRef> {
        let user = self.myself()?;
        let prefix = format!("{}.", self.plugin);
        if !kind.starts_with(&prefix) || kind.len() == prefix.len() {
            anyhow::bail!("the item kind `{kind}` must be namespaced by this plugin (`{prefix}…`)");
        }
        let title = title.trim();
        if title.is_empty() {
            anyhow::bail!("an item needs a title");
        }
        if let Some(chat_id) = chat {
            let chat = self
                .chat(chat_id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("this chat is not yours"))?;
            if chat.id != chat_id {
                anyhow::bail!("this chat is not yours");
            }
        }
        let item = repo::create_panel_item(
            &self.db,
            user.id,
            Uuid::new_v4(),
            kind,
            Some(self.plugin),
            chat,
            Some(title),
            icon,
        )
        .await?;
        permissions::own(&self.db, self.plugin, item.id, user.id).await?;
        announce_item(
            &self.db,
            self.pi.as_deref(),
            &self.panel,
            item.id,
            ItemChange::Created,
        )
        .await;
        self.item_ref(&item).await
    }

    async fn item(&self, id: Uuid) -> anyhow::Result<Option<ItemRef>> {
        let Some(item) = repo::find_panel_item(&self.db, id).await? else {
            return Ok(None);
        };
        let role = self.item_role(&item).await?;
        if role.is_none() {
            return Ok(None);
        }
        Ok(Some(self.item_ref(&item).await?))
    }

    async fn rename_item(&self, id: Uuid, title: &str) -> anyhow::Result<()> {
        let item = repo::find_panel_item(&self.db, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this item is not yours"))?;
        if item.plugin.as_deref() != Some(self.plugin) {
            anyhow::bail!("this item belongs to another plugin");
        }
        if !self
            .item_role(&item)
            .await?
            .is_some_and(ObjectRole::can_write)
        {
            anyhow::bail!("this item is read-only for you");
        }
        let title = title.trim();
        if title.is_empty() {
            anyhow::bail!("an empty title");
        }
        repo::update_panel_item_title(&self.db, id, title).await?;
        announce_item(
            &self.db,
            self.pi.as_deref(),
            &self.panel,
            id,
            ItemChange::Object,
        )
        .await;
        Ok(())
    }

    async fn touch_item(&self, id: Uuid) -> anyhow::Result<()> {
        let item = repo::find_panel_item(&self.db, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this item is not yours"))?;
        if item.plugin.as_deref() != Some(self.plugin) {
            anyhow::bail!("this item belongs to another plugin");
        }
        if !self
            .item_role(&item)
            .await?
            .is_some_and(ObjectRole::can_write)
        {
            anyhow::bail!("this item is read-only for you");
        }
        repo::touch_panel_item(&self.db, id).await?;
        announce_item(
            &self.db,
            self.pi.as_deref(),
            &self.panel,
            id,
            ItemChange::Object,
        )
        .await;
        Ok(())
    }

    async fn set_scheduled(&self, id: Uuid, scheduled: bool) -> anyhow::Result<()> {
        let item = repo::find_panel_item(&self.db, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this item is not yours"))?;
        if item.plugin.as_deref() != Some(self.plugin) {
            anyhow::bail!("this item belongs to another plugin");
        }
        if !self
            .item_role(&item)
            .await?
            .is_some_and(ObjectRole::can_write)
        {
            anyhow::bail!("this item is read-only for you");
        }
        repo::set_panel_item_scheduled(&self.db, id, scheduled).await?;
        announce_item(
            &self.db,
            self.pi.as_deref(),
            &self.panel,
            id,
            ItemChange::Object,
        )
        .await;
        Ok(())
    }

    async fn chat(&self, id: Uuid) -> anyhow::Result<Option<ChatRef>> {
        let Some(chat) = repo::find_chat(&self.db, id).await? else {
            return Ok(None);
        };
        if !self
            .chat_role(chat.id)
            .await?
            .is_some_and(ObjectRole::can_write)
        {
            return Ok(None);
        }
        Ok(Some(ChatRef {
            id: chat.id,
            owner_id: chat.owner_id,
            title: chat.title,
            private: chat.private,
        }))
    }

    async fn chats(&self, limit: u32) -> anyhow::Result<Vec<ChatRef>> {
        let roles = permissions::roles_for(&self.db, permissions::CHAT, self.viewer()).await?;
        if roles.is_empty() {
            return Ok(Vec::new());
        }
        let chats = chat::Entity::find()
            .filter(chat::Column::Id.is_in(roles.keys().copied().collect::<Vec<_>>()))
            .order_by_desc(chat::Column::UpdatedAt)
            .all(&self.db)
            .await?;
        Ok(chats
            .into_iter()
            .take(limit as usize)
            .map(|chat| ChatRef {
                id: chat.id,
                owner_id: chat.owner_id,
                title: chat.title,
                private: chat.private,
            })
            .collect())
    }

    async fn history(&self, chat_id: Uuid) -> anyhow::Result<Vec<MessageRef>> {
        if repo::find_chat(&self.db, chat_id).await?.is_none() {
            anyhow::bail!("there is no chat {chat_id}");
        }
        if self.chat_role(chat_id).await?.is_none() {
            anyhow::bail!("this chat is not yours");
        }
        Ok(repo::chat_history(&self.db, chat_id)
            .await?
            .into_iter()
            .map(|row| MessageRef {
                role: row.role.clone(),
                text: content_text(&row.payload["content"]),
            })
            .collect())
    }

    async fn rename_chat(&self, chat_id: Uuid, title: &str) -> anyhow::Result<()> {
        let chat = self
            .chat(chat_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this chat is not yours"))?;
        let title = title.trim();
        if title.is_empty() {
            anyhow::bail!("an empty title");
        }
        repo::update_chat_title(&self.db, chat.id, Some(title)).await?;
        if let Some(item) = repo::panel_item_for_chat(&self.db, chat.id).await? {
            announce_item(
                &self.db,
                self.pi.as_deref(),
                &self.panel,
                item.id,
                ItemChange::Title,
            )
            .await;
        }
        crate::telegram::topics::spawn_title_change(
            &self.config,
            &self.keys,
            &self.db,
            chat.id,
            title,
        )
        .await;
        Ok(())
    }

    async fn set_folder(&self, chat_id: Uuid, folder: Option<Uuid>) -> anyhow::Result<()> {
        self.require_member()?;
        if self.chat_role(chat_id).await?.is_none() {
            anyhow::bail!("this chat is not yours");
        }
        let item = repo::panel_item_for_chat(&self.db, chat_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this chat has no panel item"))?;
        self.set_item_folder(item.id, folder).await
    }

    async fn set_item_folder(&self, item_id: Uuid, folder: Option<Uuid>) -> anyhow::Result<()> {
        let user = self.require_member()?;
        let item = repo::find_panel_item(&self.db, item_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this item does not exist or is not visible to you"))?;
        if self.item_role(&item).await?.is_none() {
            anyhow::bail!("this item does not exist or is not visible to you");
        }
        if let Some(folder) = folder {
            repo::find_folder(&self.db, folder)
                .await?
                .filter(|folder| folder.owner_id == user.id)
                .ok_or_else(|| anyhow::anyhow!("this folder is not yours"))?;
        }
        repo::set_panel_item_folder(&self.db, user.id, item.id, folder).await?;
        announce_item_to_user(
            &self.db,
            self.pi.as_deref(),
            &self.panel,
            user.id,
            item.id,
            ItemChange::Folder,
        )
        .await;
        Ok(())
    }

    async fn set_pinned(&self, chat_id: Uuid, pinned: bool) -> anyhow::Result<()> {
        let user = self.myself()?;
        if self.chat_role(chat_id).await?.is_none() {
            anyhow::bail!("this chat is not yours");
        }
        let item = repo::panel_item_for_chat(&self.db, chat_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this chat has no panel item"))?;
        repo::set_panel_item_pinned(&self.db, user.id, item.id, pinned).await?;
        announce_item_to_user(
            &self.db,
            self.pi.as_deref(),
            &self.panel,
            user.id,
            item.id,
            ItemChange::Pinned,
        )
        .await;
        Ok(())
    }

    async fn folders(&self) -> anyhow::Result<Vec<FolderRef>> {
        let user = self.require_member()?;
        Ok(repo::list_folders(&self.db, user.id)
            .await?
            .into_iter()
            .map(|folder| FolderRef {
                id: folder.id,
                name: folder.name,
            })
            .collect())
    }

    async fn create_folder(&self, name: &str) -> anyhow::Result<FolderRef> {
        let user = self.require_member()?;
        let name = repo::clean_folder_name(name).map_err(anyhow::Error::msg)?;
        let folder = repo::create_folder(&self.db, user.id, &name).await?;
        let view = ChatFolder {
            id: folder.id.to_string(),
            name: folder.name.clone(),
            collapsed: folder.collapsed,
            item_count: 0,
        };
        panel_events::emit_folder_created(&self.panel, user.id, &view);
        Ok(FolderRef {
            id: folder.id,
            name: folder.name,
        })
    }

    async fn users(&self) -> anyhow::Result<Vec<UserRef>> {
        if self.access < Access::User {
            anyhow::bail!("this needs the access level `user`");
        }
        Ok(repo::list_users(&self.db)
            .await?
            .iter()
            .map(|user| self.user_ref(user))
            .collect())
    }

    async fn groups(&self) -> anyhow::Result<Vec<GroupRef>> {
        if self.access < Access::User {
            anyhow::bail!("this needs the access level `user`");
        }
        let user = self.myself()?;
        let mine = repo::user_groups(&self.db, user.id).await?;
        Ok(repo::list_groups(&self.db)
            .await?
            .into_iter()
            .filter(|(group, _)| mine.contains(&group.id))
            .map(|(group, _)| GroupRef {
                id: group.id,
                name: group.name,
            })
            .collect())
    }

    async fn members(&self, group: Uuid) -> anyhow::Result<Vec<UserRef>> {
        if self.access < Access::User {
            anyhow::bail!("this needs the access level `user`");
        }
        let members: Vec<app_user::Model> = repo::group_members(&self.db, group).await?;
        Ok(members.iter().map(|user| self.user_ref(user)).collect())
    }

    async fn own(&self, kind: &str, id: Uuid) -> anyhow::Result<()> {
        let user = self.myself()?;
        permissions::own(&self.db, kind, id, user.id).await?;
        Ok(())
    }

    async fn role(&self, kind: &str, id: Uuid) -> anyhow::Result<Option<ObjectRole>> {
        Ok(permissions::role_for(&self.db, kind, id, self.viewer()).await?)
    }

    async fn roles(
        &self,
        kind: &str,
    ) -> anyhow::Result<std::collections::HashMap<Uuid, ObjectRole>> {
        Ok(permissions::roles_for(&self.db, kind, self.viewer()).await?)
    }

    async fn access(&self, kind: &str, id: Uuid) -> anyhow::Result<ObjectAccess> {
        let user = self.myself()?;
        permissions::access_view(&self.db, kind, id, user.id)
            .await
            .map_err(permission_error)
    }

    async fn grant(
        &self,
        kind: &str,
        id: Uuid,
        subject_kind: SubjectKind,
        subject_id: Option<Uuid>,
        role: ObjectRole,
    ) -> anyhow::Result<()> {
        let user = self.myself()?;
        let before = panel_events::current_audience(&self.db, kind, id).await?;
        permissions::grant(&self.db, kind, id, subject_kind, subject_id, role, user.id)
            .await
            .map_err(permission_error)?;
        panel_events::announce_audience_change(&self.db, &self.panel, kind, id, before).await;
        Ok(())
    }

    async fn revoke(
        &self,
        kind: &str,
        id: Uuid,
        subject_kind: SubjectKind,
        subject_id: Option<Uuid>,
    ) -> anyhow::Result<()> {
        let user = self.myself()?;
        let before = panel_events::current_audience(&self.db, kind, id).await?;
        permissions::revoke(&self.db, kind, id, subject_kind, subject_id, user.id)
            .await
            .map_err(permission_error)?;
        panel_events::announce_audience_change(&self.db, &self.panel, kind, id, before).await;
        Ok(())
    }

    async fn set_general(
        &self,
        kind: &str,
        id: Uuid,
        scope: GeneralScope,
        role: ObjectRole,
    ) -> anyhow::Result<()> {
        let user = self.myself()?;
        let before = panel_events::current_audience(&self.db, kind, id).await?;
        permissions::set_general(&self.db, kind, id, scope, role, user.id)
            .await
            .map_err(permission_error)?;
        panel_events::announce_audience_change(&self.db, &self.panel, kind, id, before).await;
        Ok(())
    }

    async fn forget(&self, kind: &str, id: Uuid) -> anyhow::Result<()> {
        permissions::forget_object(&self.db, kind, id).await?;
        Ok(())
    }
}

/// Announce a sidebar change; a bulletin failure is logged, never returned after the write.
async fn announce_item(
    db: &DatabaseConnection,
    pi: Option<&Pi>,
    bus: &PanelBus,
    item_id: Uuid,
    change: ItemChange,
) {
    if let Err(error) = panel_events::emit_item_with(db, pi, bus, item_id, change).await {
        tracing::error!(error = %error, "panel bulletin");
    }
}

/// Announce a personal sidebar layout change to its owner only.
async fn announce_item_to_user(
    db: &DatabaseConnection,
    pi: Option<&Pi>,
    bus: &PanelBus,
    user_id: Uuid,
    item_id: Uuid,
    change: ItemChange,
) {
    if let Err(error) =
        panel_events::emit_item_for_user_with(db, pi, bus, user_id, item_id, change).await
    {
        tracing::error!(error = %error, "panel bulletin");
    }
}

fn permission_error(error: PermissionError) -> anyhow::Error {
    anyhow::anyhow!(error.message())
}
