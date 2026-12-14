//! One MCP server: its transport, its access and whether it is switched on.
//!
//! The bearer token is not here: it lives in the plugin's vault door, named by the row's id.
//! The row is the shared description, and a token in it would travel with every copy of the
//! database backup.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "server", schema_name = "plugin_mcp")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    /// The author, who always may edit the row.
    pub owner_id: Uuid,
    pub name: String,
    pub description: String,
    /// `http` or `stdin`: how the agent reaches the server.
    pub transport: String,
    /// `none`, `bearer` or `oauth`.
    pub auth: String,
    /// The Streamable HTTP endpoint; empty for a stdin server.
    pub url: String,
    /// The executable of a stdin server; empty for an HTTP one.
    pub command: String,
    pub args: Json,
    /// The header carrying a bearer token, and its prefix (`Bearer`).
    pub header_name: String,
    pub prefix: String,
    /// `user`, `group` or `system`: who may use it.
    pub target_kind: String,
    pub target_id: Option<Uuid>,
    /// Global: switching a shared server on switches it on for everyone it is shared with.
    pub enabled: bool,
    /// The tools a probe or a call saw: name and description, for the page and the prompt.
    pub tools: Json,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
