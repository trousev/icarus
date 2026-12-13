//! The engine API in plugin terms: chats, folders, people, groups — and the vault.

use async_trait::async_trait;
use uuid::Uuid;

use crate::{Access, Result};

/// A person as a plugin sees them. No key, no settings of other plugins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserRef {
    pub id: Uuid,
    /// The login the SSO proxy passed.
    pub external_id: String,
    pub display_name: String,
    /// `ru` or `en`: the language this person is answered in.
    pub language: String,
    pub access: Access,
}

/// A conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatRef {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub title: Option<String>,
}

/// A row in the left panel. The item owns what the sidebar shows; a chat item points at its
/// conversation, every other kind at the plugin that renders it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemRef {
    pub id: Uuid,
    /// `chat` for a conversation, otherwise the plugin's own type (`artifact.html`).
    pub kind: String,
    pub plugin: Option<String>,
    pub chat_id: Option<Uuid>,
    pub title: Option<String>,
    pub icon: Option<String>,
    pub pinned: bool,
    pub folder_id: Option<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderRef {
    pub id: Uuid,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupRef {
    pub id: Uuid,
    pub name: String,
}

/// One message of the chat's saved history, as the panel shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageRef {
    pub role: String,
    pub text: String,
}

/// Chats, folders, people and groups — access-filtered by the caller's level, exactly like the
/// panel API. A person's plugin renames their own chat and gets `None` for someone else's.
#[async_trait]
pub trait Objects: Send + Sync {
    /// Create a conversation. `visible` puts a chat item into the left panel; `false` leaves it
    /// hidden, and the plugin renders it wherever it likes.
    async fn create_chat(&self, title: Option<&str>, visible: bool) -> Result<ChatRef>;
    async fn chat(&self, id: Uuid) -> Result<Option<ChatRef>>;
    async fn chats(&self, limit: u32) -> Result<Vec<ChatRef>>;
    /// Create an item of the plugin's own kind. `kind` must be namespaced by the plugin id
    /// (`artifact.html`), `chat` links a conversation the caller owns, and `icon` is the SVG
    /// markup the panel shows in the sidebar.
    async fn create_item(
        &self,
        kind: &str,
        title: &str,
        icon: Option<&str>,
        chat: Option<Uuid>,
    ) -> Result<ItemRef>;
    async fn item(&self, id: Uuid) -> Result<Option<ItemRef>>;
    /// Change the title the sidebar shows for an item of this plugin's own kind.
    async fn rename_item(&self, id: Uuid, title: &str) -> Result<()>;
    async fn delete_item(&self, id: Uuid) -> Result<()>;
    async fn history(&self, chat: Uuid) -> Result<Vec<MessageRef>>;
    async fn rename_chat(&self, chat: Uuid, title: &str) -> Result<()>;
    async fn set_folder(&self, chat: Uuid, folder: Option<Uuid>) -> Result<()>;
    async fn set_pinned(&self, chat: Uuid, pinned: bool) -> Result<()>;
    async fn folders(&self) -> Result<Vec<FolderRef>>;
    async fn users(&self) -> Result<Vec<UserRef>>;
    /// The groups the caller is a member of: a persona may be assigned to one of them.
    async fn groups(&self) -> Result<Vec<GroupRef>>;
    async fn members(&self, group: Uuid) -> Result<Vec<UserRef>>;
}

/// The vault: one named door per plugin (`Feature` = the plugin id), read with a reason and
/// audited like every other key.
#[async_trait]
pub trait Secrets: Send + Sync {
    /// The plaintext behind this plugin's door name, or `None` when nobody stored it.
    async fn get(&self, name: &str) -> Result<Option<String>>;

    async fn put(&self, name: &str, value: &str) -> Result<()>;

    /// The last four characters of every stored name, without decrypting anything: enough for a
    /// page to show which keys are set and which are not.
    async fn hints(&self) -> Result<std::collections::HashMap<String, String>> {
        Ok(std::collections::HashMap::new())
    }
}
