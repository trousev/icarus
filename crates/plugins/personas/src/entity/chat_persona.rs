//! The persona an open chat speaks with: chosen when the chat is created, kept for its life.
//!
//! A missing row is not an error: the chat then uses the default persona for its owner. Deleting
//! either side removes the row and the chat falls back to that default.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "chat_persona", schema_name = "plugin_personas")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub chat_id: Uuid,
    pub persona_id: Uuid,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
