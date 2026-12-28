//! A person. `external_id` is the id from the `x-icarus-user-id` header.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "app_user")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: Uuid,
    pub external_id: String,
    pub display_name: String,
    pub role: String,
    pub telegram: Option<String>,
    /// Telegram numeric chat id, saved from an incoming private message.
    pub telegram_chat_id: Option<i64>,
    pub bot_language: String,
    pub ui_language: String,
    /// IANA time zone chosen by the person; `None` means auto/fallback UTC.
    pub timezone: Option<String>,
    /// MIME of the stored avatar; `None` means there is none.
    pub avatar_mime: Option<String>,
    pub avatar_updated_at: Option<DateTimeUtc>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::chat::Entity")]
    Chats,
}

impl Related<super::chat::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Chats.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
