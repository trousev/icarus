//! Миграции SeaORM: версионированные файлы, `Migrator` накатывает их по порядку.

use sea_orm_migration::prelude::*;

mod m20261206_000001_create_app_user_and_chat;
mod m20261206_000002_create_chat_message;
mod m20261206_000003_create_pi_instance_and_service_setting;
mod m20261208_000004_chat_unread_and_attachment;
mod m20261208_000005_chat_folder_and_pin;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261206_000001_create_app_user_and_chat::Migration),
            Box::new(m20261206_000002_create_chat_message::Migration),
            Box::new(m20261206_000003_create_pi_instance_and_service_setting::Migration),
            Box::new(m20261208_000004_chat_unread_and_attachment::Migration),
            Box::new(m20261208_000005_chat_folder_and_pin::Migration),
        ]
    }
}
