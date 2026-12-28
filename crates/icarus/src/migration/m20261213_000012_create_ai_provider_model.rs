//! The models of a provider: one row per model, with the capabilities its catalog gave it.
//!
//! Before this table the models were a JSON array on `ai_provider`. A bare id moves here with
//! the cautious defaults; an object keeps the capabilities it described. The boot refresh then
//! asks the provider itself, so a migrated row does not stay a guess.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::{ai_provider, ai_provider_model};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(ai_provider_model::Entity)
                    .col(text(ai_provider_model::Column::ProviderSlug))
                    .col(text(ai_provider_model::Column::ModelId))
                    .primary_key(
                        Index::create()
                            .col(ai_provider_model::Column::ProviderSlug)
                            .col(ai_provider_model::Column::ModelId),
                    )
                    .col(integer(ai_provider_model::Column::Position))
                    .col(
                        text(ai_provider_model::Column::ModelType)
                            .not_null()
                            .default("chat"),
                    )
                    .col(
                        boolean(ai_provider_model::Column::Reasoning)
                            .not_null()
                            .default(false),
                    )
                    .col(
                        boolean(ai_provider_model::Column::Vision)
                            .not_null()
                            .default(false),
                    )
                    .col(integer(ai_provider_model::Column::ContextWindow))
                    .col(integer(ai_provider_model::Column::MaxTokens))
                    .col(double_null(ai_provider_model::Column::CostInput))
                    .col(double_null(ai_provider_model::Column::CostOutput))
                    .col(double_null(ai_provider_model::Column::CostCacheRead))
                    .col(double_null(ai_provider_model::Column::CostCacheWrite))
                    .foreign_key(
                        ForeignKey::create()
                            .name("ai_provider_model_provider_fk")
                            .from(
                                ai_provider_model::Entity,
                                ai_provider_model::Column::ProviderSlug,
                            )
                            .to(ai_provider::Entity, ai_provider::Column::Slug)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .check(Check::named(
                        "ai_provider_model_id_shape",
                        Expr::cust("model_id <> ''"),
                    ))
                    .check(Check::named(
                        "ai_provider_model_position",
                        Expr::cust("position >= 0"),
                    ))
                    .check(Check::named(
                        "ai_provider_model_limits",
                        Expr::cust("context_window > 0 AND max_tokens > 0"),
                    ))
                    .check(Check::named(
                        "ai_provider_model_type",
                        Expr::cust(
                            "model_type IN ('chat', 'embedding', 'image', 'video', \
                             'speech', 'transcription', 'other')",
                        ),
                    ))
                    .to_owned(),
            )
            .await?;

        // The old array held bare ids, or — in the development build that stored capabilities
        // inline — objects. Both keep their id and order; an object keeps what it described.
        manager
            .get_connection()
            .execute_unprepared(
                r#"
INSERT INTO ai_provider_model (
    provider_slug, model_id, position, model_type, reasoning, vision,
    context_window, max_tokens, cost_input, cost_output, cost_cache_read, cost_cache_write
)
SELECT
    provider.slug,
    COALESCE(entry ->> 'id', entry #>> '{}'),
    (numbered.ord - 1)::integer,
    'chat',
    COALESCE((entry ->> 'reasoning')::boolean, false),
    COALESCE(
        jsonb_typeof(entry -> 'input') = 'array'
        AND entry -> 'input' @> '"image"'::jsonb,
        false
    ),
    COALESCE((entry ->> 'contextWindow')::integer, 131072),
    COALESCE((entry ->> 'maxTokens')::integer, 16384),
    (entry -> 'cost' ->> 'input')::double precision,
    (entry -> 'cost' ->> 'output')::double precision,
    (entry -> 'cost' ->> 'cacheRead')::double precision,
    (entry -> 'cost' ->> 'cacheWrite')::double precision
FROM ai_provider AS provider
CROSS JOIN LATERAL jsonb_array_elements(provider.models)
    WITH ORDINALITY AS numbered(entry, ord)
WHERE COALESCE(entry ->> 'id', entry #>> '{}') <> ''
ORDER BY provider.slug, numbered.ord
"#,
            )
            .await?;

        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE ai_provider DROP COLUMN models")
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE ai_provider ADD COLUMN models jsonb NOT NULL DEFAULT '[]'::jsonb",
            )
            .await?;
        manager
            .get_connection()
            .execute_unprepared(
                r#"
UPDATE ai_provider AS provider
SET models = COALESCE((
    SELECT jsonb_agg(jsonb_build_object(
        'id', model.model_id,
        'reasoning', model.reasoning,
        'input', CASE
            WHEN model.vision THEN '["text","image"]'::jsonb
            ELSE '["text"]'::jsonb
        END,
        'contextWindow', model.context_window,
        'maxTokens', model.max_tokens,
        'cost', CASE
            WHEN model.cost_input IS NULL THEN NULL
            ELSE jsonb_build_object(
                'input', model.cost_input,
                'output', model.cost_output,
                'cacheRead', model.cost_cache_read,
                'cacheWrite', model.cost_cache_write
            )
        END
    ) ORDER BY model.position)
    FROM ai_provider_model AS model
    WHERE model.provider_slug = provider.slug
), '[]'::jsonb)
"#,
            )
            .await?;
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE ai_provider ADD CONSTRAINT ai_provider_models_array \
                 CHECK (jsonb_typeof(models) = 'array')",
            )
            .await?;
        manager
            .drop_table(Table::drop().table(ai_provider_model::Entity).to_owned())
            .await
    }
}
