//! One saved version of a skill: the fields needed to restore the row later.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "skill_version", schema_name = "plugin_skills")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub skill_id: Uuid,
    /// Sequential per skill, starting at 1. The highest version is the current one.
    pub version: i32,
    /// `create`, `update`, `enable`, `disable` or `restore`.
    pub kind: String,
    pub name: String,
    pub description: String,
    pub body: String,
    pub target_kind: String,
    pub target_id: Option<Uuid>,
    pub enabled: bool,
    /// `None` when the author account has been deleted.
    pub author_id: Option<Uuid>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
