//! The memory table: `plugin_memory.note`.
//!
//! The schema is the plugin's own; the foreign key into `public.chat` is deliberate — a note
//! belongs to a conversation and disappears with it, and the engine never reads this table.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "note", schema_name = "plugin_memory")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    /// Whose memory this is: memory is never cross-person by accident.
    pub user_id: Uuid,
    pub chat_id: Option<Uuid>,
    pub text: String,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
