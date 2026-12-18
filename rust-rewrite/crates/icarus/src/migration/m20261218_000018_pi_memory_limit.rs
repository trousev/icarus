//! Memory cap of one pi container. The default keeps a single container from consuming the host.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                r#"INSERT INTO service_setting (key, value) VALUES
                     ('pi.memory_limit_mb', '1024'::jsonb)
                   ON CONFLICT (key) DO NOTHING"#,
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DELETE FROM service_setting WHERE key = 'pi.memory_limit_mb'")
            .await?;
        Ok(())
    }
}
