//! One saved version of a skill: the content needed to restore the row later.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "skill_version", schema_name = "plugin_skills")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub skill_id: Uuid,
    /// Sequential per skill, starting at 1. The highest version is the current one.
    pub version: i32,
    /// `create`, `update`, `restore` (or `enable`/`disable` from older rows).
    pub kind: String,
    pub name: String,
    pub description: String,
    pub body: String,
    /// Supporting text files in this snapshot: relative path to UTF-8 content.
    pub files: Json,
    /// `None` when the author account has been deleted.
    pub author_id: Option<Uuid>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
