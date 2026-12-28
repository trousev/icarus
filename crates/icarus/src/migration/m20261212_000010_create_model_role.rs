//! Model roles: `main` (what pi talks to) and `cheap` (one-shot titles and extractions).
//!
//! A role points at a provider row and one of its models. The foreign key cascades: deleting a
//! provider drops the roles that were served by it, and the installation asks for a new one.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::model_role;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(model_role::Entity)
                    .col(text(model_role::Column::Role).primary_key())
                    .col(text(model_role::Column::ProviderSlug))
                    .col(text(model_role::Column::Model))
                    .col(timestamp_with_time_zone_default_now(
                        model_role::Column::CreatedAt,
                    ))
                    .foreign_key(
                        ForeignKey::create()
                            .name("model_role_provider_fk")
                            .from(model_role::Entity, model_role::Column::ProviderSlug)
                            .to(
                                crate::entity::ai_provider::Entity,
                                crate::entity::ai_provider::Column::Slug,
                            )
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .check(Check::named(
                        "model_role_role_shape",
                        Expr::cust("role ~ '^[a-z][a-z0-9_]{0,31}$'"),
                    ))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(model_role::Entity).to_owned())
            .await
    }
}
