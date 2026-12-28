//! The engine API in plugin terms: chats, folders, people, groups — and the vault.

use async_trait::async_trait;
use uuid::Uuid;

use crate::{Access, GeneralScope, ObjectAccess, ObjectRole, Result, SubjectKind};

/// A person as a plugin sees them. No key, no settings of other plugins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserRef {
    pub id: Uuid,
    /// The login the SSO proxy passed.
    pub external_id: String,
    pub display_name: String,
    /// `ru` or `en`: the language this person is answered in.
    pub language: String,
    /// The person's IANA time zone, when one is saved (the clock falls back to UTC).
    pub timezone: Option<String>,
    pub access: Access,
}

/// A conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatRef {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub title: Option<String>,
    /// The conversation is private: files and memory are read-only.
    pub private: bool,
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
    pub archived: bool,
    pub scheduled: bool,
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
    /// Mark an item of this plugin's own kind as changed, moving it to the top of the sidebar.
    async fn touch_item(&self, id: Uuid) -> Result<()>;
    /// Mark an item of this plugin's own kind as a recurring task. Unpinned tasks without a
    /// folder are grouped into the virtual "Tasks" sidebar section instead of "Recent".
    async fn set_scheduled(&self, id: Uuid, scheduled: bool) -> Result<()>;
    async fn history(&self, chat: Uuid) -> Result<Vec<MessageRef>>;
    async fn rename_chat(&self, chat: Uuid, title: &str) -> Result<()>;
    /// Move a chat's panel item into a folder of the current person, or out of any folder.
    async fn set_folder(&self, chat: Uuid, folder: Option<Uuid>) -> Result<()>;
    /// Move any panel item the caller can see into a folder of the current person, or out of
    /// any folder.
    async fn set_item_folder(&self, item: Uuid, folder: Option<Uuid>) -> Result<()>;
    async fn set_pinned(&self, chat: Uuid, pinned: bool) -> Result<()>;
    async fn folders(&self) -> Result<Vec<FolderRef>>;
    /// Create a folder owned by the current person, with the panel's name rules.
    async fn create_folder(&self, name: &str) -> Result<FolderRef>;
    async fn users(&self) -> Result<Vec<UserRef>>;
    /// The groups the caller is a member of: a persona may be assigned to one of them.
    async fn groups(&self) -> Result<Vec<GroupRef>>;
    async fn members(&self, group: Uuid) -> Result<Vec<UserRef>>;

    /// The caller becomes the owner of a newly created object (`chat`, `artifact`, ...). The
    /// object id is the chat id for chats and the panel item id for a plugin object.
    async fn own(&self, kind: &str, id: Uuid) -> Result<()>;
    /// The caller's role on an object, `None` when they may not read it at all.
    async fn role(&self, kind: &str, id: Uuid) -> Result<Option<ObjectRole>>;
    /// Every object of one kind the caller may read, with their role.
    async fn roles(&self, kind: &str) -> Result<std::collections::HashMap<Uuid, ObjectRole>>;
    /// The object's sharing view; only the owner may read it.
    async fn access(&self, kind: &str, id: Uuid) -> Result<ObjectAccess>;
    /// Grant a role to a user or group (or to a general subject); only the owner may.
    async fn grant(
        &self,
        kind: &str,
        id: Uuid,
        subject_kind: SubjectKind,
        subject_id: Option<Uuid>,
        role: ObjectRole,
    ) -> Result<()>;
    /// Remove a grant; only the owner may.
    async fn revoke(
        &self,
        kind: &str,
        id: Uuid,
        subject_kind: SubjectKind,
        subject_id: Option<Uuid>,
    ) -> Result<()>;
    /// Set who may open the object in general; only the owner may.
    async fn set_general(
        &self,
        kind: &str,
        id: Uuid,
        scope: GeneralScope,
        role: ObjectRole,
    ) -> Result<()>;
    /// Remove every access grant of a deleted object.
    async fn forget(&self, kind: &str, id: Uuid) -> Result<()>;
}

/// The vault: one named door per plugin (`Feature` = the plugin id), read with a reason and
/// audited like every other key.
#[async_trait]
pub trait Secrets: Send + Sync {
    /// The plaintext behind this plugin's door name, or `None` when nobody stored it.
    async fn get(&self, name: &str) -> Result<Option<String>>;

    async fn put(&self, name: &str, value: &str) -> Result<()>;

    /// Remove a stored value. Removing a name that is not stored is not an error.
    async fn remove(&self, name: &str) -> Result<()>;

    /// The last four characters of every stored name, without decrypting anything: enough for a
    /// page to show which keys are set and which are not.
    async fn hints(&self) -> Result<std::collections::HashMap<String, String>> {
        Ok(std::collections::HashMap::new())
    }
}
/// Starting a conversation on behalf of a person who is not the caller: a scheduled task run.
/// The engine validates that the chat belongs to the named owner; the chat is hidden and read-only.
#[async_trait]
pub trait Turns: Send + Sync {
    /// Create a hidden, read-only conversation owned by `owner_id` and return its id.
    async fn create_read_only_chat(&self, owner_id: Uuid, title: &str) -> Result<Uuid>;

    /// Run one turn in that conversation as its owner, waiting until pi settles. A provider or pi
    /// failure comes back as an error; the chat history is saved either way.
    async fn run(&self, owner_id: Uuid, chat_id: Uuid, prompt: &str) -> Result<()>;

    /// Copy the object grants of `source_kind`/`source_id` onto a newly created run chat, so
    /// people the artifact is shared with can read its scheduled runs too.
    async fn copy_access(&self, chat_id: Uuid, source_kind: &str, source_id: Uuid) -> Result<()>;
}
