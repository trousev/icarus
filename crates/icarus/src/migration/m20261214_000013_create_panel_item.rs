//! Split the concept of a conversation from the concept of a row in the left panel.
//!
//! `panel_item` owns what the sidebar shows: title, pin, folder, icon and kind. A chat item
//! points at its conversation; a plugin item names its kind and the plugin that renders it.
//! Existing chats are backfilled as chat items, and the pin and folder move off `chat`.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::{app_user, chat, chat_folder, panel_item};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(panel_item::Entity)
                    .col(pk_uuid(panel_item::Column::Id))
                    .col(uuid(panel_item::Column::OwnerId))
                    .col(text(panel_item::Column::Kind))
                    .col(text_null(panel_item::Column::Plugin))
                    .col(uuid_null(panel_item::Column::ChatId))
                    .col(text_null(panel_item::Column::Title))
                    .col(text_null(panel_item::Column::Icon))
                    .col(
                        ColumnDef::new(Alias::new("pinned"))
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(uuid_null(Alias::new("folder_id")))
                    .col(timestamp_with_time_zone_default_now(
                        panel_item::Column::CreatedAt,
                    ))
                    .col(timestamp_with_time_zone_default_now(
                        panel_item::Column::UpdatedAt,
                    ))
                    .foreign_key(
                        ForeignKey::create()
                            .name("panel_item_owner_fk")
                            .from(panel_item::Entity, panel_item::Column::OwnerId)
                            .to(app_user::Entity, app_user::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("panel_item_chat_fk")
                            .from(panel_item::Entity, panel_item::Column::ChatId)
                            .to(chat::Entity, chat::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("panel_item_folder_fk")
                            .from_tbl(panel_item::Entity)
                            .from_col(Alias::new("folder_id"))
                            .to_tbl(chat_folder::Entity)
                            .to_col(chat_folder::Column::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .check(Check::named(
                        "panel_item_kind_shape",
                        Expr::cust("kind <> 'chat' or chat_id is not null"),
                    ))
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("panel_item_owner_updated_idx")
                    .table(panel_item::Entity)
                    .col(panel_item::Column::OwnerId)
                    .col(panel_item::Column::UpdatedAt)
                    .to_owned(),
            )
            .await?;

        // Every existing chat becomes a visible chat item. Its id doubles as the item id, so a
        // route or a tool that names a chat still names the row the panel shows.
        manager
            .get_connection()
            .execute_unprepared(
                "insert into panel_item (id, owner_id, kind, chat_id, pinned, folder_id, created_at, updated_at)
                 select id, owner_id, 'chat', id, pinned, folder_id, created_at, updated_at from chat",
            )
            .await?;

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
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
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

        manager
            .get_connection()
            .execute_unprepared(
                "update chat set pinned = panel_item.pinned, folder_id = panel_item.folder_id
                 from panel_item where panel_item.chat_id = chat.id",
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
            .await?;

        manager
            .drop_table(Table::drop().table(panel_item::Entity).to_owned())
            .await
    }
}
