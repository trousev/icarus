//! One skill: a name, the trigger the model sees, the body it reads, and who may use it.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "skill", schema_name = "plugin_skills")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub owner_id: Uuid,
    /// The Agent Skills name: lowercase Latin letters, digits and single hyphens.
    pub name: String,
    /// The Agent Skills description: when the model should open the skill.
    pub description: String,
    /// The markdown body of `SKILL.md`.
    pub body: String,
    /// `user`, `group` or `system`: who may use it.
    pub target_kind: String,
    pub target_id: Option<Uuid>,
    /// Global, exactly like an MCP server: off hides it from every recipient.
    pub enabled: bool,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
