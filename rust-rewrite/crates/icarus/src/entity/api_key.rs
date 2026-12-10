//! A stored key: one door (`feature` + `object`) held by one owner.
//!
//! `secret` is sealed by the installation master key from `data/.secrets`; `hint` is the last
//! four characters and is the only part that ever reaches the panel. The `used_*` fields are
//! the last use, kept here so it is readable without the ephemeral journal.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "api_key")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    /// The system feature the key belongs to: `ai_provider`, `search`, `mcp`.
    pub feature: String,
    /// What the key opens: a provider slug, a search provider, an MCP server name.
    pub object: String,
    /// `system`, `user` or `group`.
    pub owner_kind: String,
    /// The owner's id; `None` only for `system`.
    pub owner_id: Option<Uuid>,
    pub secret: Vec<u8>,
    pub hint: String,
    pub created_at: DateTimeUtc,
    pub rotated_at: Option<DateTimeUtc>,
    pub used_at: Option<DateTimeUtc>,
    pub used_by: Option<String>,
    pub reason: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
