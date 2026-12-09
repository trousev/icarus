//! The person's profile: the settings screen and the stored avatar.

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
                    .add_column(text_null(app_user::Column::Telegram))
                    .add_column(text(app_user::Column::BotLanguage).not_null().default("ru"))
                    .add_column(text(app_user::Column::UiLanguage).not_null().default("ru"))
                    .add_column(text_null(app_user::Column::AvatarMime))
                    .add_column(timestamp_with_time_zone_null(
                        app_user::Column::AvatarUpdatedAt,
                    ))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(app_user::Entity)
                    .drop_column(app_user::Column::Telegram)
                    .drop_column(app_user::Column::BotLanguage)
                    .drop_column(app_user::Column::UiLanguage)
                    .drop_column(app_user::Column::AvatarMime)
                    .drop_column(app_user::Column::AvatarUpdatedAt)
                    .to_owned(),
            )
            .await
    }
}
