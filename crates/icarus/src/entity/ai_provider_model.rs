//! One model a provider offers, with the capabilities its catalog gave it.
//!
//! The rows are what `models.json` is assembled from: pi needs reasoning, input modalities,
//! limits and prices per model, so they live in columns instead of a JSON blob. The provider
//! owns its models: deleting it cascades.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "ai_provider_model")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub provider_slug: String,
    /// The model id the provider's API knows, sent back to it verbatim.
    #[sea_orm(primary_key, auto_increment = false)]
    pub model_id: String,
    /// The order the administrator chose; the first model is a role's fallback.
    pub position: i32,
    /// What the model is for: `chat`, `embedding`, `image`, `video`, `speech`,
    /// `transcription` or `other`. Only `chat` can serve a role.
    pub model_type: String,
    /// Whether the model can think: pi sends `reasoning_effort` only then.
    pub reasoning: bool,
    /// Whether the model takes images (`input = ["text", "image"]` in `models.json`).
    pub vision: bool,
    pub context_window: i32,
    pub max_tokens: i32,
    /// USD per million tokens, when the provider prices the model.
    pub cost_input: Option<f64>,
    pub cost_output: Option<f64>,
    pub cost_cache_read: Option<f64>,
    pub cost_cache_write: Option<f64>,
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

impl Related<super::ai_provider::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Provider.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
