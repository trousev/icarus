//! One scheduled run of an artifact: the read-only chat it started and how it ended.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "artifact_run", schema_name = "plugin_artifact")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: Uuid,
    pub artifact_id: Uuid,
    pub chat_id: Uuid,
    pub scheduled_for: DateTimeUtc,
    pub started_at: DateTimeUtc,
    pub finished_at: Option<DateTimeUtc>,
    /// `running`, `succeeded` or `failed`.
    pub status: String,
    pub error: Option<String>,
    /// The last artifact version this run published, when it changed the document.
    pub version_id: Option<Uuid>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
