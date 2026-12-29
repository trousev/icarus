//! A pending scheduled-task proposal awaiting the person's explicit confirmation.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(
    table_name = "artifact_schedule_proposal",
    schema_name = "plugin_artifact"
)]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: Uuid,
    pub owner_id: Uuid,
    pub chat_id: Uuid,
    pub title: String,
    pub html: String,
    pub files: Json,
    pub prompt: String,
    pub schedule: Json,
    pub timezone: String,
    /// Number of history entries and the last user message when the proposal was made.
    pub history_len: i32,
    pub last_user_text: Option<String>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
