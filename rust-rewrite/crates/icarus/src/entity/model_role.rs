//! A role is a provider + model pair: `main` is what pi talks to, `cheap` is what one-shot
//! calls use. A role is a property of the pair, not of the provider, so it gets its own table.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "model_role")]
pub struct Model {
    /// `main` or `cheap`; more roles later.
    #[sea_orm(primary_key, auto_increment = false)]
    pub role: String,
    pub provider_slug: String,
    pub model: String,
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
