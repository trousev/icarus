//! AI providers: the addresses pi may talk to and the models it may use.
//!
//! A provider owns no secret here: its key is a row in `api_key` (feature `ai_provider`,
//! object = `slug`). The table is the provider itself: the slug everything addresses it by,
//! the display name, the API dialect and the models the installation allows.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::ai_provider;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(ai_provider::Entity)
                    .col(text(ai_provider::Column::Slug).primary_key())
                    .col(text(ai_provider::Column::Name))
                    .col(text(ai_provider::Column::Kind))
                    .col(text(ai_provider::Column::BaseUrl))
                    .col(
                        json_binary(ai_provider::Column::Models).default(Expr::cust("'[]'::jsonb")),
                    )
                    .col(timestamp_with_time_zone_default_now(
                        ai_provider::Column::CreatedAt,
                    ))
                    .check(Check::named(
                        "ai_provider_slug_shape",
                        Expr::cust("slug ~ '^[a-z0-9][a-z0-9_.-]{0,63}$'"),
                    ))
                    .check(Check::named(
                        "ai_provider_kind_shape",
                        Expr::cust("kind ~ '^[a-z][a-z0-9_-]{1,31}$'"),
                    ))
                    .check(Check::named(
                        "ai_provider_models_array",
                        Expr::cust("jsonb_typeof(models) = 'array'"),
                    ))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(ai_provider::Entity).to_owned())
            .await
    }
}
