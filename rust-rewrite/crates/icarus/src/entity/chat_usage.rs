//! One assistant message's token usage, model and cost, kept across history snapshots.
//!
//! `chat_message` is only the current snapshot of a session and compaction replaces its old
//! turns. This table accumulates the usage-bearing assistant messages so chat statistics survive
//! compaction, `/clear`, restarts and idle pi containers.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "chat_usage")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub chat_id: Uuid,
    pub session_id: String,
    pub message_timestamp: i64,
    /// MD5 of the canonical JSON payload: stable identity across history snapshots.
    pub message_key: String,
    pub model: String,
    pub provider: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub total_tokens: i64,
    /// USD for this message when pi recorded a price; `None` when the model had no cost data.
    pub cost_usd: Option<f64>,
    pub created_at: DateTimeUtc,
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
}

impl Related<super::chat::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Chat.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
