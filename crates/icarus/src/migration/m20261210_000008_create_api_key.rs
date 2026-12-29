//! Stored keys and the journal of their use.
//!
//! The door is `(feature, object, owner_kind, owner_id)` and it is unique: one key per door.
//! `NULLS NOT DISTINCT` is what makes that hold for `system`, whose `owner_id` is NULL —
//! without it PostgreSQL would treat every system key as a different door.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::{api_key, key_use};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(api_key::Entity)
                    .col(pk_uuid(api_key::Column::Id))
                    .col(text(api_key::Column::Feature))
                    .col(text(api_key::Column::Object))
                    .col(text(api_key::Column::OwnerKind))
                    .col(uuid_null(api_key::Column::OwnerId))
                    .col(binary(api_key::Column::Secret))
                    .col(text(api_key::Column::Hint))
                    .col(timestamp_with_time_zone_default_now(
                        api_key::Column::CreatedAt,
                    ))
                    .col(timestamp_with_time_zone_null(api_key::Column::RotatedAt))
                    .col(timestamp_with_time_zone_null(api_key::Column::UsedAt))
                    .col(text_null(api_key::Column::UsedBy))
                    .col(text_null(api_key::Column::Reason))
                    .check(Check::named(
                        "api_key_owner_shape",
                        Expr::cust(
                            "(owner_kind = 'system' AND owner_id IS NULL) \
                             OR (owner_kind IN ('user', 'group') AND owner_id IS NOT NULL)",
                        ),
                    ))
                    .check(Check::named(
                        "api_key_feature_slug",
                        Expr::cust("feature ~ '^[a-z][a-z0-9_]{1,31}$'"),
                    ))
                    .check(Check::named(
                        "api_key_object_slug",
                        Expr::cust("object ~ '^[a-z0-9][a-z0-9_.-]{0,63}$'"),
                    ))
                    .check(Check::named(
                        "api_key_reason_length",
                        Expr::cust("reason IS NULL OR length(reason) <= 300"),
                    ))
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("api_key_door_uq")
                    .table(api_key::Entity)
                    .col(api_key::Column::Feature)
                    .col(api_key::Column::Object)
                    .col(api_key::Column::OwnerKind)
                    .col(api_key::Column::OwnerId)
                    .unique()
                    .nulls_not_distinct()
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(key_use::Entity)
                    .col(big_pk_auto(key_use::Column::Id))
                    .col(uuid(key_use::Column::KeyId))
                    .col(uuid_null(key_use::Column::UserId))
                    .col(text(key_use::Column::UsedBy))
                    .col(text(key_use::Column::Reason))
                    .col(timestamp_with_time_zone_default_now(
                        key_use::Column::CreatedAt,
                    ))
                    .check(Check::named(
                        "key_use_reason_shape",
                        Expr::cust("length(btrim(reason)) > 0 AND length(reason) <= 300"),
                    ))
                    .foreign_key(
                        ForeignKey::create()
                            .name("key_use_key_fk")
                            .from(key_use::Entity, key_use::Column::KeyId)
                            .to(api_key::Entity, api_key::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // "the last use of this key" — one index scan; the TTL cleanup walks by date alone.
        manager
            .create_index(
                Index::create()
                    .name("key_use_key_idx")
                    .table(key_use::Entity)
                    .col(key_use::Column::KeyId)
                    .col(key_use::Column::CreatedAt)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("key_use_created_idx")
                    .table(key_use::Entity)
                    .col(key_use::Column::CreatedAt)
                    .to_owned(),
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(key_use::Entity).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(api_key::Entity).to_owned())
            .await
    }
}
