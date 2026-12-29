//! Groups and their members.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::{app_group, app_user, group_member};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(app_group::Entity)
                    .col(pk_uuid(app_group::Column::Id))
                    .col(text(app_group::Column::Name))
                    .col(timestamp_with_time_zone_default_now(
                        app_group::Column::CreatedAt,
                    ))
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(group_member::Entity)
                    .col(uuid(group_member::Column::GroupId))
                    .col(uuid(group_member::Column::UserId))
                    .primary_key(
                        Index::create()
                            .col(group_member::Column::GroupId)
                            .col(group_member::Column::UserId),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("group_member_group_fk")
                            .from(group_member::Entity, group_member::Column::GroupId)
                            .to(app_group::Entity, app_group::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("group_member_user_fk")
                            .from(group_member::Entity, group_member::Column::UserId)
                            .to(app_user::Entity, app_user::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("group_member_user_idx")
                    .table(group_member::Entity)
                    .col(group_member::Column::UserId)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(group_member::Entity).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(app_group::Entity).to_owned())
            .await
    }
}
