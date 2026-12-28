//! A role is a provider + model pair with a thinking effort: `main` is what pi talks to,
//! `cheap` is what one-shot calls use, `embedding` turns text into vectors and `transcription`
//! turns voice into text. Roles belong to the installation, not to a provider.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "model_role")]
pub struct Model {
    /// `main`, `cheap`, `embedding` or `transcription`; more roles later.
    #[sea_orm(primary_key, auto_increment = false)]
    pub role: String,
    pub provider_slug: String,
    pub model: String,
    /// `off`, `low`, `medium`, `high` or `max`: what pi is asked to think with.
    pub effort: String,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::ai_provider::Entity",
        from = "Column::ProviderSlug",
        to = "super::ai_provider::Column::Slug"
    )]
    Provider,
}

impl ActiveModelBehavior for ActiveModel {}
