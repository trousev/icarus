//! Persist whether a chat folder is collapsed in the sidebar.

use sea_orm_migration::prelude::*;

use crate::entity::chat_folder;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(chat_folder::Entity)
                    .add_column(
                        ColumnDef::new(chat_folder::Column::Collapsed)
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
                    .table(chat_folder::Entity)
                    .drop_column(chat_folder::Column::Collapsed)
                    .to_owned(),
            )
            .await
    }
}
