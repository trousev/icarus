//! The only way a plugin touches the world: one value, owned, with everything already resolved.

use std::{path::PathBuf, sync::Arc};

use icarus_core::Access;
use serde_json::Value;
use uuid::Uuid;

use crate::{
    Browser, ChatRef, Db, Delivery, Interactions, Model, Network, Objects, Result, Secrets,
    Settings, Turns, UserRef, UserSecrets,
};

/// What a plugin gets per call: who is asking, what the chat is, and the doors it declared.
///
/// Owned, not borrowed: events and jobs run after the request that caused them, in a spawned
/// task, so a `Call` has to outlive the handler.
#[derive(Clone)]
pub struct Call {
    /// The plugin the call is for; the schema, the vault door and the settings above are its own.
    pub plugin: &'static str,
    pub user: Option<UserRef>,
    pub access: Access,
    pub chat: Option<ChatRef>,
    pub db: Db,
    pub objects: Arc<dyn Objects>,
    pub settings: Arc<Settings>,
    /// `data_dir/plugins/<id>` when the plugin declares `Files`.
    pub files: Option<PathBuf>,
    /// The chat owner's pi workspace on the host, when the call has a chat. In the container it
    /// is mounted at `/workspace`; a plugin that keeps a document for the model to edit writes it
    /// here and names the `/workspace/...` path in its prompt.
    pub workspace: Option<PathBuf>,
    /// The external address of the panel, normalized without a trailing slash, when the
    /// installation configured one (`ICARUS_URL` or `url` in `config.yaml`). No secret.
    pub panel_url: Option<String>,
    /// The vault door of this plugin when it declares `Secrets`.
    pub secrets: Option<Arc<dyn Secrets>>,
    /// The caller's own vault door when the plugin declares `UserSecrets`.
    pub user_secrets: Option<Arc<dyn UserSecrets>>,
    /// The browser door when the plugin declares `Browser`.
    pub browser: Option<Arc<dyn Browser>>,
    /// The host's network door when the plugin declares `Network`.
    pub network: Option<Arc<dyn Network>>,
    /// One-shot completions when it declares `Model`.
    pub model: Option<Arc<dyn Model>>,
    /// Scheduled-task turns when it declares `Turns`.
    pub turns: Option<Arc<dyn Turns>>,
    /// Direct Telegram messages when it declares `Delivery`.
    pub delivery: Option<Arc<dyn Delivery>>,
    /// Channel prompts when it declares `Interactions`.
    pub interactions: Option<Arc<dyn Interactions>>,
    /// Inspection prompt assembly: no writes to the database, workspace or plugin files.
    pub read_only: bool,
    /// A private conversation: files and memory are read-only. Plugins must not write on its
    /// behalf even when a handler is reached directly.
    pub private: bool,
}

impl std::fmt::Debug for Call {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Call")
            .field("plugin", &self.plugin)
            .field("user", &self.user.as_ref().map(|user| user.id))
            .field("access", &self.access)
            .field("chat", &self.chat.as_ref().map(|chat| chat.id))
            .field("read_only", &self.read_only)
            .field("private", &self.private)
            .finish_non_exhaustive()
    }
}

impl Call {
    /// The chat the call is about; most tools need one.
    pub fn chat_id(&self) -> Result<Uuid> {
        self.chat
            .as_ref()
            .map(|chat| chat.id)
            .ok_or_else(|| anyhow::anyhow!("this call has no chat"))
    }

    pub fn user_id(&self) -> Result<Uuid> {
        self.user
            .as_ref()
            .map(|user| user.id)
            .ok_or_else(|| anyhow::anyhow!("this call has no person"))
    }

    /// The chat's owner, if the call has a chat.
    pub fn owner_id(&self) -> Option<Uuid> {
        self.chat.as_ref().map(|chat| chat.owner_id)
    }

    pub fn require(&self, access: Access) -> Result<()> {
        if self.access >= access {
            Ok(())
        } else {
            anyhow::bail!("this needs the access level `{}`", access.role())
        }
    }

    pub fn setting(&self, key: &str) -> Option<&Value> {
        self.settings.get(key)
    }

    pub fn text(&self, key: &str) -> Option<String> {
        self.settings.text(key)
    }

    pub fn boolean(&self, key: &str) -> Option<bool> {
        self.settings.boolean(key)
    }

    pub fn secrets(&self) -> Result<&Arc<dyn Secrets>> {
        self.secrets
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this plugin declares no Secrets capability"))
    }

    pub fn user_secrets(&self) -> Result<&Arc<dyn UserSecrets>> {
        self.user_secrets
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this plugin declares no UserSecrets capability"))
    }

    pub fn browser(&self) -> Result<&Arc<dyn Browser>> {
        self.browser
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this plugin declares no Browser capability"))
    }

    pub fn network(&self) -> Result<&Arc<dyn Network>> {
        self.network
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this plugin declares no Network capability"))
    }

    pub fn model(&self) -> Result<&Arc<dyn Model>> {
        self.model
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this plugin declares no Model capability"))
    }

    pub fn turns(&self) -> Result<&Arc<dyn Turns>> {
        self.turns
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this plugin declares no Turns capability"))
    }

    pub fn delivery(&self) -> Result<&Arc<dyn Delivery>> {
        self.delivery
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this plugin declares no Delivery capability"))
    }

    /// A link to a panel path on the configured external address, without doubling slashes.
    pub fn panel_link(&self, path: &str) -> Option<String> {
        let base = self.panel_url.as_deref()?;
        let path = path.trim_start_matches('/');
        Some(format!("{}/{path}", base.trim_end_matches('/')))
    }

    /// A file inside the plugin's own directory.
    pub fn file(&self, name: &str) -> Result<PathBuf> {
        let dir = self
            .files
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this plugin declares no Files capability"))?;
        Ok(dir.join(name))
    }
}
