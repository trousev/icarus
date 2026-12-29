//! A brand-new chat has no channel yet: the `web` default made the first Telegram message in a
//! new topic look like a continuation of a panel conversation.

use sea_orm_migration::{prelude::*, schema::*};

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
                    .modify_column(text(chat::Column::LastChannel).not_null().default(""))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(chat::Entity)
                    .modify_column(text(chat::Column::LastChannel).not_null().default("web"))
                    .to_owned(),
            )
            .await
    }
}
