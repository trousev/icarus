//! Непрочитанные чаты и файлы, приложенные к реплике.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::{chat, chat_attachment};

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
                        ColumnDef::new(chat::Column::Unread)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(chat_attachment::Entity)
                    .col(pk_uuid(chat_attachment::Column::Id))
                    .col(uuid(chat_attachment::Column::ChatId))
                    .col(integer_null(chat_attachment::Column::MessageSeq))
                    .col(text(chat_attachment::Column::Kind))
                    .col(text(chat_attachment::Column::Name))
                    .col(text(chat_attachment::Column::Mime))
                    .col(big_integer(chat_attachment::Column::Size))
                    .col(timestamp_with_time_zone_default_now(
                        chat_attachment::Column::CreatedAt,
                    ))
                    .foreign_key(
                        ForeignKey::create()
                            .name("chat_attachment_chat_fk")
                            .from(chat_attachment::Entity, chat_attachment::Column::ChatId)
                            .to(chat::Entity, chat::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("chat_attachment_chat_seq_idx")
                    .table(chat_attachment::Entity)
                    .col(chat_attachment::Column::ChatId)
                    .col(chat_attachment::Column::MessageSeq)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(chat_attachment::Entity).to_owned())
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(chat::Entity)
                    .drop_column(chat::Column::Unread)
                    .to_owned(),
            )
            .await
    }
}
