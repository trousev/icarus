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
    /// The saved prompt of a scheduled artifact; `None` means an ordinary artifact.
    pub schedule_prompt: Option<String>,
    /// The repeat rule (`once`, `daily`, `weekly`, `cron`), as JSON.
    pub schedule: Option<Json>,
    pub schedule_timezone: String,
    pub schedule_enabled: bool,
    pub next_run_at: Option<DateTimeUtc>,
    pub last_run_at: Option<DateTimeUtc>,
    pub last_run_status: Option<String>,
    pub last_run_error: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
