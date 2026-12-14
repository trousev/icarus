//! One HTML artifact: the panel item, the hidden chat beside it and the published document.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "artifact", schema_name = "plugin_artifact")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: Uuid,
    pub owner_id: Uuid,
    /// The row in the left panel; its kind is `artifact.html`.
    pub item_id: Uuid,
    /// The conversation that edits this artifact. It is hidden from the sidebar.
    pub chat_id: Uuid,
    pub title: String,
    pub html: String,
    /// The published bundle's other files: a path relative to the document, with its text.
    pub files: Json,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
