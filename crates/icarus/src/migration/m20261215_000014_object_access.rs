//! Access grants on objects: who may read, write and share a chat, an artifact or a future object.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::object_access;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(object_access::Entity)
                    .col(text(object_access::Column::ObjectKind))
                    .col(uuid(object_access::Column::ObjectId))
                    .col(text(object_access::Column::SubjectKind))
                    .col(uuid(object_access::Column::SubjectId))
                    .col(text(object_access::Column::Role))
                    .col(timestamp_with_time_zone_default_now(
                        object_access::Column::CreatedAt,
                    ))
                    .col(timestamp_with_time_zone_default_now(
                        object_access::Column::UpdatedAt,
                    ))
                    .primary_key(
                        Index::create()
                            .col(object_access::Column::ObjectKind)
                            .col(object_access::Column::ObjectId)
                            .col(object_access::Column::SubjectKind)
                            .col(object_access::Column::SubjectId),
                    )
                    .check(Check::named(
                        "object_access_subject_shape",
                        Expr::cust(
                            "(subject_kind in ('user', 'group') and subject_id <> '00000000-0000-0000-0000-000000000000'::uuid) or \
                             (subject_kind in ('registered', 'anonymous') and subject_id = '00000000-0000-0000-0000-000000000000'::uuid)",
                        ),
                    ))
                    .check(Check::named(
                        "object_access_role_shape",
                        Expr::col(object_access::Column::Role)
                            .is_in(["owner", "editor", "viewer"]),
                    ))
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("object_access_object_idx")
                    .table(object_access::Entity)
                    .col(object_access::Column::ObjectKind)
                    .col(object_access::Column::ObjectId)
                    .to_owned(),
            )
            .await?;

        // Existing chats and artifacts become owned by their creator.
        manager
            .get_connection()
            .execute_unprepared(
                "insert into object_access (object_kind, object_id, subject_kind, subject_id, role)
                 select 'chat', id, 'user', owner_id, 'owner' from chat
                 on conflict do nothing",
            )
            .await?;

        manager
            .get_connection()
            .execute_unprepared(
                "do $$
                 begin
                   if to_regclass('plugin_artifact.artifact') is not null then
                     insert into object_access (object_kind, object_id, subject_kind, subject_id, role)
                     select 'artifact', item_id, 'user', owner_id, 'owner' from plugin_artifact.artifact
                     on conflict do nothing;
                   end if;
                 end $$",
            )
            .await
            .map(|_| ())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(object_access::Entity).to_owned())
            .await
    }
}
