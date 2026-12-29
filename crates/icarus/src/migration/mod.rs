//! SeaORM migrations: versioned files, `Migrator` applies them in order.

use sea_orm_migration::prelude::*;

mod m20261206_000001_create_app_user_and_chat;
mod m20261206_000002_create_chat_message;
mod m20261206_000003_create_pi_instance_and_service_setting;
mod m20261208_000004_chat_unread_and_attachment;
mod m20261208_000005_chat_folder_and_pin;
mod m20261209_000006_create_app_group_and_member;
mod m20261209_000007_app_user_profile;
mod m20261210_000008_create_api_key;
mod m20261211_000009_create_ai_provider;
mod m20261212_000010_create_model_role;
mod m20261213_000011_model_role_effort;
mod m20261213_000012_create_ai_provider_model;
mod m20261214_000013_create_panel_item;
mod m20261215_000014_object_access;
mod m20261216_000015_channels;
mod m20261216_000016_app_user_timezone;
mod m20261217_000016_chat_read_only;
mod m20261217_000017_panel_item_archive;
mod m20261218_000018_pi_memory_limit;
mod m20261218_000019_chat_message_session;
mod m20261219_000019_chat_folder_collapsed;
mod m20261219_000019_chat_private;
mod m20261219_000020_chat_last_channel_empty;
mod m20261220_000020_import_checkpoint;
mod m20261221_000021_panel_item_user_layout;
mod m20261221_000022_panel_item_scheduled;
mod m20261222_000023_unify_skill_mcp_access;
mod m20261223_000024_app_user_telegram_chat_id;
mod m20261224_000024_access_leave;
mod m20261226_000024_chat_message_search_text;
mod m20261226_000024_create_chat_usage;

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
            Box::new(m20261209_000006_create_app_group_and_member::Migration),
            Box::new(m20261209_000007_app_user_profile::Migration),
            Box::new(m20261210_000008_create_api_key::Migration),
            Box::new(m20261211_000009_create_ai_provider::Migration),
            Box::new(m20261212_000010_create_model_role::Migration),
            Box::new(m20261213_000011_model_role_effort::Migration),
            Box::new(m20261213_000012_create_ai_provider_model::Migration),
            Box::new(m20261214_000013_create_panel_item::Migration),
            Box::new(m20261215_000014_object_access::Migration),
            Box::new(m20261216_000015_channels::Migration),
            Box::new(m20261216_000016_app_user_timezone::Migration),
            Box::new(m20261217_000016_chat_read_only::Migration),
            Box::new(m20261217_000017_panel_item_archive::Migration),
            Box::new(m20261218_000018_pi_memory_limit::Migration),
            Box::new(m20261218_000019_chat_message_session::Migration),
            Box::new(m20261219_000019_chat_folder_collapsed::Migration),
            Box::new(m20261219_000019_chat_private::Migration),
            Box::new(m20261219_000020_chat_last_channel_empty::Migration),
            Box::new(m20261220_000020_import_checkpoint::Migration),
            Box::new(m20261221_000021_panel_item_user_layout::Migration),
            Box::new(m20261221_000022_panel_item_scheduled::Migration),
            Box::new(m20261222_000023_unify_skill_mcp_access::Migration),
            Box::new(m20261224_000024_access_leave::Migration),
            Box::new(m20261226_000024_chat_message_search_text::Migration),
            Box::new(m20261223_000024_app_user_telegram_chat_id::Migration),
            Box::new(m20261226_000024_create_chat_usage::Migration),
        ]
    }
}
