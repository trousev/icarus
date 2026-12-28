//! The numeric Telegram chat id of a person, learned from their incoming private messages.
//!
//! Bot API cannot address a private user by username: `sendMessage` needs the numeric chat id.
//! Existing conversations are backfilled from `channel_place`, so people who already use the
//! bot need to do nothing after the update.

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
                    .add_column(big_integer_null(app_user::Column::TelegramChatId))
                    .to_owned(),
            )
            .await?;

        manager
            .get_connection()
            .execute_unprepared(
                "update app_user u
                 set telegram_chat_id = p.external_chat::bigint
                 from (
                     select distinct on (c.owner_id)
                            c.owner_id,
                            cp.external_chat
                     from channel_place cp
                     join chat c on c.id = cp.chat_id
                     where cp.channel = 'telegram'
                       and cp.external_chat = cp.external_user
                       and cp.external_chat ~ '^-?[0-9]+$'
                     order by c.owner_id, cp.updated_at desc
                 ) p
                 where p.owner_id = u.id
                   and u.telegram is not null",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(app_user::Entity)
                    .drop_column(app_user::Column::TelegramChatId)
                    .to_owned(),
            )
            .await
    }
}
