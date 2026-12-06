//! Миграции SeaORM: версионированные файлы, `Migrator` накатывает их по порядку.

use sea_orm_migration::prelude::*;

mod m20261206_000001_create_app_user_and_chat;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(
            m20261206_000001_create_app_user_and_chat::Migration,
        )]
    }
}
