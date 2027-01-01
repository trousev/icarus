//! One skill: a name, the trigger the model sees and the body it reads.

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
    /// Supporting text files: relative path to UTF-8 content.
    pub files: Json,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
