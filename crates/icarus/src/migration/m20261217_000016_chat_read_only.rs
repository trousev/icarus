//! Read-only chats: conversations started by scheduled tasks.

use sea_orm_migration::prelude::*;

use crate::entity::chat;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(chat::Entity)
                    .add_column(
                        ColumnDef::new(chat::Column::ReadOnly)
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
                    .table(chat::Entity)
                    .drop_column(chat::Column::ReadOnly)
                    .to_owned(),
            )
            .await
    }
}
