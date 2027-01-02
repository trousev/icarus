//! What the host needs from the service, and nothing more.
//!
//! The host is a crate of its own, so it cannot name `icarus::repo` or `icarus::keys`: the
//! service implements this trait once and the host uses it for every door a plugin declared.

use std::{path::PathBuf, sync::Arc};

use async_trait::async_trait;
use axum::http::HeaderMap;
use icarus_core::Access;
use icarus_plugin_api::{
    Browser, ChatRef, DeliveryFile, DeliveryOutcome, Interactions, ModelRequest, Objects,
    Recipient, Role, RouteError, TranscriptionRequest, Turns, UserRef, UserSecrets,
};
use uuid::Uuid;

#[async_trait]
pub trait Engine: Send + Sync {
    /// Chats, folders, people, groups and panel items as this caller may see them. The plugin
    /// id is bound here so `create_item` can only mint kinds it owns.
    fn objects(
        &self,
        plugin: &'static str,
        user: Option<&UserRef>,
        access: Access,
    ) -> Arc<dyn Objects>;

    /// Channel prompts for this chat, when the plugin declares `Interactions`.
    fn interactions(
        &self,
        plugin: &'static str,
        user: Option<&UserRef>,
        access: Access,
        chat: Option<&ChatRef>,
    ) -> Arc<dyn Interactions>;

    /// One name behind a plugin's vault door; every read is audited by the engine.
    async fn secret(
        &self,
        plugin: &'static str,
        name: &str,
        user: Option<Uuid>,
    ) -> anyhow::Result<Option<String>>;

    /// The same secret for read-only inspection: no last-use update and no journal entry.
    async fn secret_readonly(
        &self,
        plugin: &'static str,
        name: &str,
        user: Option<Uuid>,
    ) -> anyhow::Result<Option<String>>;

    async fn put_secret(
        &self,
        plugin: &'static str,
        name: &str,
        user: Option<Uuid>,
        value: &str,
    ) -> anyhow::Result<()>;

    async fn delete_secret(
        &self,
        plugin: &'static str,
        name: &str,
        user: Option<Uuid>,
    ) -> anyhow::Result<()>;

    /// The stored names of a plugin's door and their last four characters. Nothing is decrypted.
    async fn secret_hints(
        &self,
        plugin: &'static str,
    ) -> anyhow::Result<std::collections::HashMap<String, String>>;

    /// A person's own secret behind a plugin's door; audited with the plugin as the module.
    async fn user_secret(
        &self,
        plugin: &'static str,
        name: &str,
        user: Option<Uuid>,
        read_only: bool,
    ) -> anyhow::Result<Option<String>>;

    async fn put_user_secret(
        &self,
        plugin: &'static str,
        name: &str,
        user: Option<Uuid>,
        value: &str,
    ) -> anyhow::Result<()>;

    async fn delete_user_secret(
        &self,
        plugin: &'static str,
        name: &str,
        user: Option<Uuid>,
    ) -> anyhow::Result<()>;

    async fn user_secret_hints(
        &self,
        plugin: &'static str,
        user: Option<Uuid>,
    ) -> anyhow::Result<std::collections::HashMap<String, String>>;

    /// The browser runtime for the caller's chat.
    fn browser(
        &self,
        plugin: &'static str,
        user: Option<&UserRef>,
        chat: Option<&ChatRef>,
    ) -> Arc<dyn Browser>;

    /// One-shot completion by role: the engine owns the provider, the URL and the key.
    async fn complete(
        &self,
        plugin: &'static str,
        role: Role,
        request: ModelRequest,
    ) -> anyhow::Result<String>;

    /// Embeddings by the `embedding` role: the engine owns the provider, the URL and the key.
    async fn embed(&self, plugin: &'static str, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>>;

    /// Which model the `embedding` role resolves to, as `provider/model`.
    async fn embedding_model(&self, plugin: &'static str) -> anyhow::Result<String>;

    /// Speech-to-text by the `transcription` role: the engine owns the provider, the URL and the key.
    async fn transcribe(
        &self,
        plugin: &'static str,
        request: TranscriptionRequest,
    ) -> anyhow::Result<String>;

    /// Where the installation keeps its data (plugin directories live in `plugins/<id>`).
    fn data_dir(&self) -> PathBuf;

    /// The configured external panel address, normalized without a trailing slash.
    fn panel_url(&self) -> Option<String>;

    /// The groups a person belongs to, for resolving group-scoped settings.
    async fn groups_of(&self, user: Uuid) -> anyhow::Result<Vec<Uuid>>;

    async fn chat(&self, id: Uuid) -> anyhow::Result<Option<ChatRef>>;
    async fn user(&self, id: Uuid) -> anyhow::Result<Option<UserRef>>;

    /// The signed-in person of a panel request. A guest is refused, as everywhere else.
    async fn user_for_headers(&self, headers: &HeaderMap) -> Result<UserRef, RouteError>;

    /// The signed-in person, or `None` when the request carries no identity at all: a public
    /// object link may still be readable.
    async fn user_for_headers_optional(
        &self,
        headers: &HeaderMap,
    ) -> Result<Option<UserRef>, RouteError>;

    /// Scheduled-task turns: create a hidden read-only chat as its owner, then run the prompt.
    async fn create_read_only_chat(&self, owner: Uuid, title: &str) -> anyhow::Result<Uuid>;
    async fn run_scheduled_turn(&self, owner: Uuid, chat: Uuid, prompt: &str)
    -> anyhow::Result<()>;
    async fn copy_chat_access(
        &self,
        chat: Uuid,
        source_kind: &str,
        source_id: Uuid,
    ) -> anyhow::Result<()>;

    /// People the caller may message directly on Telegram: themselves and their group members.
    async fn delivery_recipients(&self, user: Option<Uuid>) -> anyhow::Result<Vec<Recipient>>;

    /// Send a direct Telegram message and/or files with all access, shared-group and local-file
    /// checks enforced.
    async fn send_delivery(
        &self,
        user: Option<Uuid>,
        to: Uuid,
        text: &str,
        files: &[DeliveryFile],
    ) -> anyhow::Result<DeliveryOutcome>;
}

/// A `Call`'s secrets door: the plugin id is bound here, so a plugin can only read its own keys.
pub struct SecretsDoor {
    pub engine: Arc<dyn Engine>,
    pub plugin: &'static str,
    pub user: Option<Uuid>,
    pub read_only: bool,
}

#[async_trait]
impl icarus_plugin_api::Secrets for SecretsDoor {
    async fn get(&self, name: &str) -> anyhow::Result<Option<String>> {
        if self.read_only {
            self.engine
                .secret_readonly(self.plugin, name, self.user)
                .await
        } else {
            self.engine.secret(self.plugin, name, self.user).await
        }
    }

    async fn put(&self, name: &str, value: &str) -> anyhow::Result<()> {
        self.engine
            .put_secret(self.plugin, name, self.user, value)
            .await
    }

    async fn remove(&self, name: &str) -> anyhow::Result<()> {
        self.engine
            .delete_secret(self.plugin, name, self.user)
            .await
    }

    async fn hints(&self) -> anyhow::Result<std::collections::HashMap<String, String>> {
        self.engine.secret_hints(self.plugin).await
    }
}

/// A `Call`'s personal vault door: the plugin id and the person are bound here.
pub struct UserSecretsDoor {
    pub engine: Arc<dyn Engine>,
    pub plugin: &'static str,
    pub user: Option<Uuid>,
}

#[async_trait]
impl UserSecrets for UserSecretsDoor {
    async fn get(&self, name: &str) -> anyhow::Result<Option<String>> {
        self.engine
            .user_secret(self.plugin, name, self.user, false)
            .await
    }

    async fn peek(&self, name: &str) -> anyhow::Result<Option<String>> {
        self.engine
            .user_secret(self.plugin, name, self.user, true)
            .await
    }

    async fn put(&self, name: &str, value: &str) -> anyhow::Result<()> {
        self.engine
            .put_user_secret(self.plugin, name, self.user, value)
            .await
    }

    async fn remove(&self, name: &str) -> anyhow::Result<()> {
        self.engine
            .delete_user_secret(self.plugin, name, self.user)
            .await
    }

    async fn hints(&self) -> anyhow::Result<std::collections::HashMap<String, String>> {
        self.engine.user_secret_hints(self.plugin, self.user).await
    }
}

/// A `Call`'s model door, for the same reason.
pub struct ModelDoor {
    pub engine: Arc<dyn Engine>,
    pub plugin: &'static str,
}

#[async_trait]
impl icarus_plugin_api::Model for ModelDoor {
    async fn complete(&self, role: Role, request: ModelRequest) -> anyhow::Result<String> {
        self.engine.complete(self.plugin, role, request).await
    }

    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        self.engine.embed(self.plugin, texts).await
    }

    async fn embedding_model(&self) -> anyhow::Result<String> {
        self.engine.embedding_model(self.plugin).await
    }

    async fn transcribe(&self, request: TranscriptionRequest) -> anyhow::Result<String> {
        self.engine.transcribe(self.plugin, request).await
    }
}

/// A `Call`'s turns door: scheduled-task turns run as the named owner through the engine.
pub struct TurnsDoor {
    pub engine: Arc<dyn Engine>,
}

#[async_trait]
impl Turns for TurnsDoor {
    async fn create_read_only_chat(&self, owner_id: Uuid, title: &str) -> anyhow::Result<Uuid> {
        self.engine.create_read_only_chat(owner_id, title).await
    }

    async fn run(&self, owner_id: Uuid, chat_id: Uuid, prompt: &str) -> anyhow::Result<()> {
        self.engine
            .run_scheduled_turn(owner_id, chat_id, prompt)
            .await
    }

    async fn copy_access(
        &self,
        chat_id: Uuid,
        source_kind: &str,
        source_id: Uuid,
    ) -> anyhow::Result<()> {
        self.engine
            .copy_chat_access(chat_id, source_kind, source_id)
            .await
    }
}

/// A `Call`'s delivery door: the caller is bound here, and the engine enforces the privacy rule.
pub struct DeliveryDoor {
    pub engine: Arc<dyn Engine>,
    pub user: Option<Uuid>,
}

#[async_trait]
impl icarus_plugin_api::Delivery for DeliveryDoor {
    async fn recipients(&self) -> anyhow::Result<Vec<Recipient>> {
        self.engine.delivery_recipients(self.user).await
    }

    async fn send(
        &self,
        to: Uuid,
        text: &str,
        files: &[DeliveryFile],
    ) -> anyhow::Result<DeliveryOutcome> {
        self.engine.send_delivery(self.user, to, text, files).await
    }
}
