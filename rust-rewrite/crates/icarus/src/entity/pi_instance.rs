//! Запущенный (или уже остановленный) контейнер pi. Один разговор может иметь
//! несколько строк — по одной на перезапуск.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "pi_instance")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: Uuid,
    pub chat_id: Uuid,
    pub user_id: Uuid,
    /// Имя docker-контейнера. После перезапуска другое, поэтому не уникально.
    pub container_name: String,
    pub session_id: String,
    pub started_at: DateTimeUtc,
    pub last_active_at: DateTimeUtc,
    pub stopped_at: Option<DateTimeUtc>,
    /// `idle`, `limit`, `exited`, `restart`.
    pub stop_reason: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::chat::Entity",
        from = "Column::ChatId",
        to = "super::chat::Column::Id",
        on_delete = "Cascade"
    )]
    Chat,
    #[sea_orm(
        belongs_to = "super::app_user::Entity",
        from = "Column::UserId",
        to = "super::app_user::Column::Id",
        on_delete = "Cascade"
    )]
    User,
}

impl ActiveModelBehavior for ActiveModel {}
