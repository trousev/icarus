//! Снапшот истории pi: после каждого хода старые строки чата заменяются новыми.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::{chat, chat_message};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(chat_message::Entity)
                    .if_not_exists()
                    .col(big_pk_auto(chat_message::Column::Id))
                    .col(uuid(chat_message::Column::ChatId))
                    .col(integer(chat_message::Column::Seq))
                    .col(text(chat_message::Column::Role))
                    .col(json_binary(chat_message::Column::Payload))
                    .col(timestamp_with_time_zone_default_now(
                        chat_message::Column::CreatedAt,
                    ))
                    .foreign_key(
                        ForeignKey::create()
                            .name("chat_message_chat_fk")
                            .from(chat_message::Entity, chat_message::Column::ChatId)
                            .to(chat::Entity, chat::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("chat_message_chat_seq_uniq")
                    .table(chat_message::Entity)
                    .col(chat_message::Column::ChatId)
                    .col(chat_message::Column::Seq)
                    .unique()
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(chat_message::Entity).to_owned())
            .await
    }
}
