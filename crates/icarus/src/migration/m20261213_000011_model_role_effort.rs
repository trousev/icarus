//! Thinking effort on a model role: the panel chooses it together with the provider and model,
//! and pi starts a container from it.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::model_role;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(model_role::Entity)
                    .add_column(
                        text(model_role::Column::Effort)
                            .not_null()
                            .default(Expr::cust("'off'")),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .get_connection()
            .execute_unprepared(
                "alter table model_role add constraint model_role_effort_shape \
                 check (effort in ('off', 'low', 'medium', 'high', 'max'))",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "alter table model_role drop constraint if exists model_role_effort_shape",
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(model_role::Entity)
                    .drop_column(model_role::Column::Effort)
                    .to_owned(),
            )
            .await
    }
}
