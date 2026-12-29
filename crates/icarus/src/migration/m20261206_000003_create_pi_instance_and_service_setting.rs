//! pi instances and service settings. The limit and watchdog defaults are seeded here
//! so the service starts with sensible values on an empty database.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::{app_user, chat, pi_instance, service_setting};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(pi_instance::Entity)
                    .col(pk_uuid(pi_instance::Column::Id))
                    .col(uuid(pi_instance::Column::ChatId))
                    .col(uuid(pi_instance::Column::UserId))
                    .col(text(pi_instance::Column::ContainerName))
                    .col(text(pi_instance::Column::SessionId))
                    .col(timestamp_with_time_zone_default_now(
                        pi_instance::Column::StartedAt,
                    ))
                    .col(timestamp_with_time_zone_default_now(
                        pi_instance::Column::LastActiveAt,
                    ))
                    .col(timestamp_with_time_zone_null(
                        pi_instance::Column::StoppedAt,
                    ))
                    .col(text_null(pi_instance::Column::StopReason))
                    .foreign_key(
                        ForeignKey::create()
                            .name("pi_instance_chat_fk")
                            .from(pi_instance::Entity, pi_instance::Column::ChatId)
                            .to(chat::Entity, chat::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("pi_instance_user_fk")
                            .from(pi_instance::Entity, pi_instance::Column::UserId)
                            .to(app_user::Entity, app_user::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        for (name, column) in [
            ("pi_instance_stopped_idx", pi_instance::Column::StoppedAt),
            (
                "pi_instance_last_active_idx",
                pi_instance::Column::LastActiveAt,
            ),
            ("pi_instance_user_idx", pi_instance::Column::UserId),
        ] {
            manager
                .create_index(
                    Index::create()
                        .name(name)
                        .table(pi_instance::Entity)
                        .col(column)
                        .to_owned(),
                )
                .await?;
        }

        manager
            .create_table(
                Table::create()
                    .table(service_setting::Entity)
                    .col(text(service_setting::Column::Key).primary_key())
                    .col(json_binary(service_setting::Column::Value))
                    .col(timestamp_with_time_zone_default_now(
                        service_setting::Column::UpdatedAt,
                    ))
                    .to_owned(),
            )
            .await?;

        manager
            .get_connection()
            .execute_unprepared(
                r#"INSERT INTO service_setting (key, value) VALUES
                     ('pi.max_instances', '20'::jsonb),
                     ('pi.max_per_user', '10'::jsonb),
                     ('pi.idle_timeout_seconds', '3600'::jsonb),
                     ('pi.watchdog_interval_seconds', '60'::jsonb)
                   ON CONFLICT (key) DO NOTHING"#,
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(service_setting::Entity).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(pi_instance::Entity).to_owned())
            .await
    }
}
