//! The person's time zone: a profile field, empty until chosen or browser-detected.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::app_user;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(app_user::Entity)
                    .add_column(text_null(app_user::Column::Timezone))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(app_user::Entity)
                    .drop_column(app_user::Column::Timezone)
                    .to_owned(),
            )
            .await
    }
}
