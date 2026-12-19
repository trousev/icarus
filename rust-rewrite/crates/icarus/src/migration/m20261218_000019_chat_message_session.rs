//! History segments across `/clear`: each snapshot belongs to a pi session and a clear divider
//! stays between them.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::chat_message;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(chat_message::Entity)
                    .add_column(text(chat_message::Column::SessionId).null())
                    .to_owned(),
            )
            .await?;
        manager
            .get_connection()
            .execute_unprepared(
                "update chat_message
                 set session_id = chat.pi_session_id
                 from chat
                 where chat.id = chat_message.chat_id
                   and chat_message.role <> 'clear'
                   and chat_message.session_id is null",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(chat_message::Entity)
                    .drop_column(chat_message::Column::SessionId)
                    .to_owned(),
            )
            .await
    }
}
