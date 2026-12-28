//! Mark scheduled tasks on their panel row so the sidebar can keep them out of "Recent".

use sea_orm_migration::prelude::*;

use crate::entity::panel_item;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(panel_item::Entity)
                    .add_column(
                        ColumnDef::new(panel_item::Column::Scheduled)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .to_owned(),
            )
            .await?;
        // Backfill even when the artifact plugin is disabled: its startup hook would not run.
        manager
            .get_connection()
            .execute_unprepared(
                "do $$ begin
                   if to_regclass('plugin_artifact.artifact') is not null then
                     update public.panel_item pi
                     set scheduled = true
                     where pi.kind = 'artifact.html'
                       and exists (
                           select 1 from plugin_artifact.artifact a
                           where a.item_id = pi.id and a.schedule_prompt is not null
                       );
                   end if;
                 end $$",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(panel_item::Entity)
                    .drop_column(panel_item::Column::Scheduled)
                    .to_owned(),
            )
            .await
    }
}
