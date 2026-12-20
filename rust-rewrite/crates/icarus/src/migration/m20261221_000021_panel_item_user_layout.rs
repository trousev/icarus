//! Per-person sidebar layout: pin, archive and folder belong to one viewer, not to the object.
//!
//! `panel_item` stays the shared object row; every viewer gets their own `panel_item_state` row
//! (item, user, pinned, archived, folder). Existing owner layout migrates into the new table.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::{app_user, chat_folder, panel_item, panel_item_state};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(panel_item_state::Entity)
                    .col(uuid(panel_item_state::Column::ItemId))
                    .col(uuid(panel_item_state::Column::UserId))
                    .col(
                        ColumnDef::new(panel_item_state::Column::Pinned)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(panel_item_state::Column::Archived)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(uuid_null(panel_item_state::Column::FolderId))
                    .col(timestamp_with_time_zone_default_now(
                        panel_item_state::Column::UpdatedAt,
                    ))
                    .primary_key(
                        Index::create()
                            .col(panel_item_state::Column::ItemId)
                            .col(panel_item_state::Column::UserId),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("panel_item_state_item_fk")
                            .from(panel_item_state::Entity, panel_item_state::Column::ItemId)
                            .to(panel_item::Entity, panel_item::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("panel_item_state_user_fk")
                            .from(panel_item_state::Entity, panel_item_state::Column::UserId)
                            .to(app_user::Entity, app_user::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("panel_item_state_folder_fk")
                            .from(panel_item_state::Entity, panel_item_state::Column::FolderId)
                            .to(chat_folder::Entity, chat_folder::Column::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("panel_item_state_user_folder_idx")
                    .table(panel_item_state::Entity)
                    .col(panel_item_state::Column::UserId)
                    .col(panel_item_state::Column::FolderId)
                    .to_owned(),
            )
            .await?;

        manager
            .get_connection()
            .execute_unprepared(
                "insert into panel_item_state (item_id, user_id, pinned, archived, folder_id, updated_at)
                 select id, owner_id, pinned, archived, folder_id, updated_at from panel_item",
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(panel_item::Entity)
                    .drop_foreign_key(Alias::new("panel_item_folder_fk"))
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(panel_item::Entity)
                    .drop_column(Alias::new("pinned"))
                    .drop_column(Alias::new("archived"))
                    .drop_column(Alias::new("folder_id"))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(panel_item::Entity)
                    .add_column(
                        ColumnDef::new(Alias::new("pinned"))
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .add_column(
                        ColumnDef::new(Alias::new("archived"))
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .add_column(uuid_null(Alias::new("folder_id")))
                    .to_owned(),
            )
            .await?;

        let foreign_key = TableForeignKey::new()
            .name("panel_item_folder_fk")
            .from_tbl(panel_item::Entity)
            .from_col(Alias::new("folder_id"))
            .to_tbl(chat_folder::Entity)
            .to_col(chat_folder::Column::Id)
            .on_delete(ForeignKeyAction::SetNull)
            .to_owned();
        manager
            .alter_table(
                Table::alter()
                    .table(panel_item::Entity)
                    .add_foreign_key(&foreign_key)
                    .to_owned(),
            )
            .await?;

        manager
            .get_connection()
            .execute_unprepared(
                "update panel_item
                 set pinned = state.pinned, archived = state.archived, folder_id = state.folder_id
                 from panel_item_state state
                 where state.item_id = panel_item.id and state.user_id = panel_item.owner_id",
            )
            .await?;

        manager
            .drop_table(Table::drop().table(panel_item_state::Entity).to_owned())
            .await
    }
}
