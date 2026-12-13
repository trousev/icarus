//! The service behind the host: chats, people, groups, the vault and the model, in plugin terms.
//!
//! The host is a crate of its own and never names `repo` or `Vault`; this is the one place where
//! the two meet. `Objects` reuses the same queries the panel uses, with the caller's level, so a
//! plugin can do exactly what the person it acts for can do.

use std::{path::PathBuf, sync::Arc};

use axum::http::HeaderMap;
use icarus_core::Access;
use icarus_plugin_api::{
    ChatRef, FolderRef, GroupRef, ItemRef, MessageRef, ModelRequest, Objects, Role, RouteError,
    UserRef,
};
use icarus_plugin_host::engine::Engine;
use sea_orm::DatabaseConnection;
use uuid::Uuid;

use crate::{
    access,
    config::Config,
    entity::{app_user, chat, panel_item},
    keys::{Actor, Feature, Module, Owner, Vault},
    model_client::ModelClient,
    pi::content_text,
    repo,
};

/// The service's implementation of what the host may ask for.
pub struct Service {
    pub db: DatabaseConnection,
    pub config: Config,
    pub keys: Arc<Vault>,
    pub model: ModelClient,
}

impl Service {
    pub fn new(db: DatabaseConnection, config: Config, keys: Arc<Vault>) -> Self {
        let model = ModelClient::new(db.clone(), keys.clone());
        Self {
            db,
            config,
            keys,
            model,
        }
    }

    fn user_ref(user: &app_user::Model) -> UserRef {
        caller(user)
    }
}

/// A signed-in person in plugin terms: the host and the plugin pages both need it.
pub fn caller(user: &app_user::Model) -> UserRef {
    UserRef {
        id: user.id,
        external_id: user.external_id.clone(),
        display_name: user.display_name.clone(),
        language: user.bot_language.clone(),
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
            plugin,
            user: user.cloned(),
            access,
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
        }))
    }

    async fn user(&self, id: Uuid) -> anyhow::Result<Option<UserRef>> {
        Ok(repo::find_user(&self.db, id)
            .await?
            .map(|user| Service::user_ref(&user)))
    }

    async fn user_for_headers(&self, headers: &HeaderMap) -> Result<UserRef, RouteError> {
        let user = access::person(&self.db, &self.config, headers)
            .await
            .map_err(|error| RouteError::new(error.status(), error.message().to_owned()))?;
        let user = Service::user_ref(&user);
        if user.access < Access::User {
            return Err(RouteError::forbidden(
                "no access yet: an administrator has to grant it",
            ));
        }
        Ok(user)
    }
}

/// Chats, folders, people and groups with the caller's level applied, exactly like the panel.
pub struct ObjectsImpl {
    db: DatabaseConnection,
    plugin: &'static str,
    user: Option<UserRef>,
    access: Access,
}

impl ObjectsImpl {
    fn myself(&self) -> anyhow::Result<&UserRef> {
        self.user
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this plugin acts as the installation, not as a person"))
    }

    fn may_edit(&self, chat: &chat::Model) -> bool {
        self.access >= Access::Admin
            || self
                .user
                .as_ref()
                .is_some_and(|user| user.id == chat.owner_id)
    }

    fn item_ref(item: &panel_item::Model) -> ItemRef {
        ItemRef {
            id: item.id,
            kind: item.kind.clone(),
            plugin: item.plugin.clone(),
            chat_id: item.chat_id,
            title: item.title.clone(),
            icon: item.icon.clone(),
            pinned: item.pinned,
            folder_id: item.folder_id,
        }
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
            repo::create_chat_item(&self.db, &chat).await?;
        }
        Ok(ChatRef {
            id: chat.id,
            owner_id: chat.owner_id,
            title: chat.title,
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
        Ok(Self::item_ref(&item))
    }

    async fn item(&self, id: Uuid) -> anyhow::Result<Option<ItemRef>> {
        let Some(item) = repo::find_panel_item(&self.db, id).await? else {
            return Ok(None);
        };
        let mine = self.access >= Access::Admin
            || self
                .user
                .as_ref()
                .is_some_and(|user| user.id == item.owner_id);
        Ok(mine.then(|| Self::item_ref(&item)))
    }

    async fn rename_item(&self, id: Uuid, title: &str) -> anyhow::Result<()> {
        let item = self
            .item(id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this item is not yours"))?;
        if item.plugin.as_deref() != Some(self.plugin) {
            anyhow::bail!("this item belongs to another plugin");
        }
        let title = title.trim();
        if title.is_empty() {
            anyhow::bail!("an empty title");
        }
        repo::update_panel_item_title(&self.db, id, title).await?;
        Ok(())
    }

    async fn delete_item(&self, id: Uuid) -> anyhow::Result<()> {
        let item = self
            .item(id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this item is not yours"))?;
        if item.plugin.as_deref() != Some(self.plugin) {
            anyhow::bail!("this item belongs to another plugin");
        }
        repo::delete_panel_item(&self.db, item.id).await?;
        Ok(())
    }

    async fn chat(&self, id: Uuid) -> anyhow::Result<Option<ChatRef>> {
        let Some(chat) = repo::find_chat(&self.db, id).await? else {
            return Ok(None);
        };
        if !self.may_edit(&chat) {
            return Ok(None);
        }
        Ok(Some(ChatRef {
            id: chat.id,
            owner_id: chat.owner_id,
            title: chat.title,
        }))
    }

    async fn chats(&self, limit: u32) -> anyhow::Result<Vec<ChatRef>> {
        let user = self.myself()?;
        let chats = repo::list_chats(&self.db, user.id).await?;
        Ok(chats
            .into_iter()
            .take(limit as usize)
            .map(|chat| ChatRef {
                id: chat.id,
                owner_id: chat.owner_id,
                title: chat.title,
            })
            .collect())
    }

    async fn history(&self, chat_id: Uuid) -> anyhow::Result<Vec<MessageRef>> {
        let Some(chat) = repo::find_chat(&self.db, chat_id).await? else {
            anyhow::bail!("there is no chat {chat_id}");
        };
        if !self.may_edit(&chat) {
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
        Ok(())
    }

    async fn set_folder(&self, chat_id: Uuid, folder: Option<Uuid>) -> anyhow::Result<()> {
        let chat = self
            .chat(chat_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this chat is not yours"))?;
        let item = repo::panel_item_for_chat(&self.db, chat.id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this chat has no panel item"))?;
        repo::set_panel_item_folder(&self.db, item.id, folder).await?;
        Ok(())
    }

    async fn set_pinned(&self, chat_id: Uuid, pinned: bool) -> anyhow::Result<()> {
        let chat = self
            .chat(chat_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this chat is not yours"))?;
        let item = repo::panel_item_for_chat(&self.db, chat.id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("this chat has no panel item"))?;
        repo::set_panel_item_pinned(&self.db, item.id, pinned).await?;
        Ok(())
    }

    async fn folders(&self) -> anyhow::Result<Vec<FolderRef>> {
        let user = self.myself()?;
        Ok(repo::list_folders(&self.db, user.id)
            .await?
            .into_iter()
            .map(|folder| FolderRef {
                id: folder.id,
                name: folder.name,
            })
            .collect())
    }

    async fn users(&self) -> anyhow::Result<Vec<UserRef>> {
        if self.access < Access::User {
            anyhow::bail!("this needs the access level `user`");
        }
        Ok(repo::list_users(&self.db)
            .await?
            .iter()
            .map(Service::user_ref)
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
        Ok(members.iter().map(Service::user_ref).collect())
    }
}
