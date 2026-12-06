//! Первая схема: человек и его разговор.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::{app_user, chat};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(app_user::Entity)
                    .if_not_exists()
                    .col(pk_uuid(app_user::Column::Id))
                    .col(text_uniq(app_user::Column::ExternalId))
                    .col(text(app_user::Column::DisplayName))
                    .col(
                        text(app_user::Column::Role).default("guest").check(
                            Expr::col(app_user::Column::Role).is_in(["guest", "user", "admin"]),
                        ),
                    )
                    .col(timestamp_with_time_zone_default_now(
                        app_user::Column::CreatedAt,
                    ))
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(chat::Entity)
                    .if_not_exists()
                    .col(pk_uuid(chat::Column::Id))
                    .col(uuid(chat::Column::OwnerId))
                    .col(text_uniq(chat::Column::ConversationId))
                    .col(text_uniq(chat::Column::PiSessionId))
                    .col(text_null(chat::Column::Title))
                    .col(timestamp_with_time_zone_default_now(
                        chat::Column::CreatedAt,
                    ))
                    .col(timestamp_with_time_zone_default_now(
                        chat::Column::UpdatedAt,
                    ))
                    .foreign_key(
                        ForeignKey::create()
                            .name("chat_owner_fk")
                            .from(chat::Entity, chat::Column::OwnerId)
                            .to(app_user::Entity, app_user::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("chat_owner_created_idx")
                    .table(chat::Entity)
                    .col(chat::Column::OwnerId)
                    .col((chat::Column::CreatedAt, IndexOrder::Desc))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(chat::Entity).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(app_user::Entity).to_owned())
            .await
    }
}
