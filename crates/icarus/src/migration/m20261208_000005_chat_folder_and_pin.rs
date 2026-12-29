//! Chat folders and pinning.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::{app_user, chat, chat_folder};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(chat_folder::Entity)
                    .col(pk_uuid(chat_folder::Column::Id))
                    .col(uuid(chat_folder::Column::OwnerId))
                    .col(text(chat_folder::Column::Name))
                    .col(timestamp_with_time_zone_default_now(
                        chat_folder::Column::CreatedAt,
                    ))
                    .foreign_key(
                        ForeignKey::create()
                            .name("chat_folder_owner_fk")
                            .from(chat_folder::Entity, chat_folder::Column::OwnerId)
                            .to(app_user::Entity, app_user::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("chat_folder_owner_name_idx")
                    .table(chat_folder::Entity)
                    .col(chat_folder::Column::OwnerId)
                    .col(chat_folder::Column::Name)
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(chat::Entity)
                    .add_column(uuid_null(Alias::new("folder_id")))
                    .add_column(
                        ColumnDef::new(Alias::new("pinned"))
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .to_owned(),
            )
            .await?;

        let foreign_key = TableForeignKey::new()
            .name("chat_folder_fk")
            .from_tbl(chat::Entity)
            .from_col(Alias::new("folder_id"))
            .to_tbl(chat_folder::Entity)
            .to_col(chat_folder::Column::Id)
            .on_delete(ForeignKeyAction::SetNull)
            .to_owned();

        manager
            .alter_table(
                Table::alter()
                    .table(chat::Entity)
                    .add_foreign_key(&foreign_key)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(chat::Entity)
                    .drop_foreign_key(Alias::new("chat_folder_fk"))
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(chat::Entity)
                    .drop_column(Alias::new("folder_id"))
                    .drop_column(Alias::new("pinned"))
                    .to_owned(),
            )
            .await?;

        manager
            .drop_table(Table::drop().table(chat_folder::Entity).to_owned())
            .await
    }
}
