//! A person may leave a shared object: an explicit `left` row excludes them from every grant,
//! including group and general grants, until the owner shares the object with them again.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "alter table object_access drop constraint object_access_role_shape;
                 alter table object_access add constraint object_access_role_shape
                     check (role in ('owner', 'editor', 'viewer', 'left'));",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "delete from object_access where role = 'left';
                 alter table object_access drop constraint object_access_role_shape;
                 alter table object_access add constraint object_access_role_shape
                     check (role in ('owner', 'editor', 'viewer'));",
            )
            .await?;
        Ok(())
    }
}
