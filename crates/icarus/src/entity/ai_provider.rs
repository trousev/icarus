//! An AI provider pi talks to: a slug, a display name and the API dialect.
//!
//! The key is a row in `api_key` with feature `ai_provider` and object = `slug`, so the
//! provider row itself holds no secret. The slug is derived from the API URL once, at creation,
//! and never changes — it is the address other parts of the system use.
//!
//! The models of a provider are rows of [`super::ai_provider_model`]: what the provider's
//! catalog said about each one, with the order the administrator chose.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "ai_provider")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub slug: String,
    pub name: String,
    /// pi's built-in provider id (`openai`, `deepseek`...), or `custom`/`deepinfra`,
    /// which the service describes in `models.json`.
    pub kind: String,
    pub base_url: String,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
