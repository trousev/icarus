//! Import checkpoints: which exported items have already been imported (or skipped), keyed by
//! the export source and item checksum. A failed item is never marked, so a rerun resumes there.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "create table import_checkpoint (
                    source text not null,
                    entity text not null,
                    source_id text not null,
                    checksum text not null,
                    status text not null,
                    detail jsonb not null default '{}'::jsonb,
                    updated_at timestamptz not null default now(),
                    primary key (source, entity, source_id)
                )",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("drop table import_checkpoint")
            .await?;
        Ok(())
    }
}
