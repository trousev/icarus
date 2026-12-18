//! A row in the left panel. A chat is one kind of item; a plugin may add kinds of its own.
//!
//! The item owns what the panel shows — title, pin, folder, archive, icon — while the conversation
//! (messages, unread, the pi session) lives in `chat`. A chat without an item is hidden: it
//! exists, but the sidebar never lists it.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "panel_item")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: Uuid,
    pub owner_id: Uuid,
    /// `chat` for a conversation, otherwise the plugin's own type (`artifact.html`).
    pub kind: String,
    /// The plugin that created and renders a non-chat item; `None` for a chat.
    pub plugin: Option<String>,
    /// The conversation behind a chat item; `None` for every other kind.
    pub chat_id: Option<Uuid>,
    /// The item's own title; a chat item leaves it to the chat.
    pub title: Option<String>,
    /// A custom icon: the SVG markup a plugin asked for.
    pub icon: Option<String>,
    pub pinned: bool,
    pub archived: bool,
    pub folder_id: Option<Uuid>,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::app_user::Entity",
        from = "Column::OwnerId",
        to = "super::app_user::Column::Id",
        on_delete = "Cascade"
    )]
    Owner,
    #[sea_orm(
        belongs_to = "super::chat::Entity",
        from = "Column::ChatId",
        to = "super::chat::Column::Id",
        on_delete = "Cascade"
    )]
    Chat,
    #[sea_orm(
        belongs_to = "super::chat_folder::Entity",
        from = "Column::FolderId",
        to = "super::chat_folder::Column::Id",
        on_delete = "SetNull"
    )]
    Folder,
}

impl Related<super::app_user::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Owner.def()
    }
}

impl Related<super::chat::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Chat.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
