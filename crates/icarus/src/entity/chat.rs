//! A conversation. Messages live in the pi session; here is only the fact of the chat.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "chat")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: Uuid,
    pub owner_id: Uuid,
    pub conversation_id: String,
    pub pi_session_id: String,
    pub title: Option<String>,
    pub unread: bool,
    /// The channel of the last turn (`web`, `telegram`, `api`).
    pub last_channel: String,
    /// A scheduled-run chat is read-only: the panel and API may read it but not write.
    pub read_only: bool,
    /// A private conversation: files and memory are read-only; it stays a normal chat.
    pub private: bool,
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
}

impl Related<super::app_user::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Owner.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
