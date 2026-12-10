//! One read of a key: who asked, which module, and why. Purged by `keys::spawn_purge`.
//!
//! `user_id` has no foreign key on purpose: deleting a person must not erase the record of
//! what they read. A key that no longer exists takes its journal with it (cascade).

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "key_use")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub key_id: Uuid,
    /// The person on whose behalf the key was read; `None` for the service itself.
    pub user_id: Option<Uuid>,
    pub used_by: String,
    pub reason: String,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
