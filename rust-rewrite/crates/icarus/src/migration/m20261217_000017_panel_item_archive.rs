//! Archiving panel items: chats and plugin objects leave the daily list without being deleted.

use sea_orm_migration::prelude::*;

use crate::entity::panel_item;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(panel_item::Entity)
                    .add_column(
                        ColumnDef::new(panel_item::Column::Archived)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(panel_item::Entity)
                    .drop_column(panel_item::Column::Archived)
                    .to_owned(),
            )
            .await
    }
}
