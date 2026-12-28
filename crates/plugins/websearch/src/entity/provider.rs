//! A provider the administrator put into one task's rotation: its order, its priority and its
//! quarantine.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "provider", schema_name = "plugin_websearch")]
pub struct Model {
    /// `search` or `fetch`: the two rotations are independent.
    #[sea_orm(primary_key, auto_increment = false)]
    pub task: String,
    #[sea_orm(primary_key, auto_increment = false)]
    pub provider: String,
    /// The order inside the priority group; the page's drag-and-drop writes it.
    pub position: i32,
    /// `high`, `default` or `low`.
    pub priority: String,
    /// Consecutive failures; a success zeroes it.
    pub fails: i32,
    /// Until when we do not touch it; null — not in quarantine.
    pub banned_until: Option<DateTimeUtc>,
    /// `error`, `credits` or `broken`.
    pub ban_reason: Option<String>,
    pub last_error: Option<String>,
    pub last_error_at: Option<DateTimeUtc>,
    /// "The key is broken": fifty consecutive failures, until the first success.
    pub broken: bool,
    pub broken_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
