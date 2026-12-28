//! Move legacy skill and MCP audiences into `object_access`.
//!
//! Old rows had a single `target_kind` (`user`, `group` or `system`) next to their owner. The
//! creator stays the owner; a group target becomes an editor grant to that group; a global target
//! becomes general access for every registered person as a viewer. The plugin's own subsequent
//! migration removes the old columns and turns the old global switch into personal preferences.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        conn.execute_unprepared(
            "do $$
             begin
               if to_regclass('plugin_skills.skill') is not null then
                 insert into public.object_access
                   (object_kind, object_id, subject_kind, subject_id, role)
                 select 'skill', id, 'user', owner_id, 'owner'
                 from plugin_skills.skill
                 on conflict do nothing;

                 insert into public.object_access
                   (object_kind, object_id, subject_kind, subject_id, role)
                 select 'skill', id, 'user', target_id, 'viewer'
                 from plugin_skills.skill
                 where target_kind = 'user' and target_id is not null and target_id <> owner_id
                 on conflict do nothing;

                 insert into public.object_access
                   (object_kind, object_id, subject_kind, subject_id, role)
                 select 'skill', id, 'group', target_id, 'editor'
                 from plugin_skills.skill
                 where target_kind = 'group' and target_id is not null
                 on conflict do nothing;

                 insert into public.object_access
                   (object_kind, object_id, subject_kind, subject_id, role)
                 select 'skill', id, 'registered', '00000000-0000-0000-0000-000000000000'::uuid,
                        'viewer'
                 from plugin_skills.skill
                 where target_kind = 'system'
                 on conflict do nothing;
               end if;

               if to_regclass('plugin_mcp.server') is not null then
                 insert into public.object_access
                   (object_kind, object_id, subject_kind, subject_id, role)
                 select 'mcp_server', id, 'user', owner_id, 'owner'
                 from plugin_mcp.server
                 on conflict do nothing;

                 insert into public.object_access
                   (object_kind, object_id, subject_kind, subject_id, role)
                 select 'mcp_server', id, 'user', target_id, 'viewer'
                 from plugin_mcp.server
                 where target_kind = 'user' and target_id is not null and target_id <> owner_id
                 on conflict do nothing;

                 insert into public.object_access
                   (object_kind, object_id, subject_kind, subject_id, role)
                 select 'mcp_server', id, 'group', target_id, 'editor'
                 from plugin_mcp.server
                 where target_kind = 'group' and target_id is not null
                 on conflict do nothing;

                 insert into public.object_access
                   (object_kind, object_id, subject_kind, subject_id, role)
                 select 'mcp_server', id, 'registered',
                        '00000000-0000-0000-0000-000000000000'::uuid, 'viewer'
                 from plugin_mcp.server
                 where target_kind = 'system'
                 on conflict do nothing;
               end if;
             end $$",
        )
        .await
        .map(|_| ())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
