//! One published version of an artifact: its snapshot and the change note shown in history.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "artifact_version", schema_name = "plugin_artifact")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: Uuid,
    pub artifact_id: Uuid,
    /// Sequential per artifact, starting at 1. The highest version is the current one.
    pub version: i32,
    /// The model-written title of the change.
    pub title: String,
    /// The model-written one-sentence description of the change.
    pub description: String,
    /// The artifact's title in this snapshot.
    pub artifact_title: String,
    pub html: String,
    /// The published bundle's other files in this snapshot.
    pub files: Json,
    /// `None` when Icarus made the change through a tool.
    pub author_id: Option<Uuid>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
