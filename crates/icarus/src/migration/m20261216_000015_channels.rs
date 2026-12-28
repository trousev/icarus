//! Channels: the last channel of a chat and the external place of a conversation.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::{channel_place, chat};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(chat::Entity)
                    .add_column(text(chat::Column::LastChannel).not_null().default("web"))
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(channel_place::Entity)
                    .col(pk_uuid(channel_place::Column::Id))
                    .col(text(channel_place::Column::Channel))
                    .col(text(channel_place::Column::ExternalChat))
                    .col(text(channel_place::Column::ExternalThread).default(""))
                    .col(text(channel_place::Column::ExternalUser).default(""))
                    .col(uuid(channel_place::Column::ChatId))
                    .col(json_binary(channel_place::Column::Metadata).default("{}"))
                    .col(timestamp_with_time_zone_default_now(
                        channel_place::Column::CreatedAt,
                    ))
                    .col(timestamp_with_time_zone_default_now(
                        channel_place::Column::UpdatedAt,
                    ))
                    .foreign_key(
                        ForeignKey::create()
                            .name("channel_place_chat_fk")
                            .from(channel_place::Entity, channel_place::Column::ChatId)
                            .to(chat::Entity, chat::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("channel_place_unique")
                    .unique()
                    .table(channel_place::Entity)
                    .col(channel_place::Column::Channel)
                    .col(channel_place::Column::ExternalChat)
                    .col(channel_place::Column::ExternalThread)
                    .col(channel_place::Column::ExternalUser)
                    .to_owned(),
            )
            .await?;

        manager
            .get_connection()
            .execute_unprepared(
                "create unique index app_user_telegram_unique
                 on app_user (lower(btrim(telegram)))
                 where telegram is not null",
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("channel_place_chat_idx")
                    .table(channel_place::Entity)
                    .col(channel_place::Column::ChatId)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("drop index if exists app_user_telegram_unique")
            .await?;
        manager
            .drop_table(Table::drop().table(channel_place::Entity).to_owned())
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(chat::Entity)
                    .drop_column(chat::Column::LastChannel)
                    .to_owned(),
            )
            .await
    }
}
