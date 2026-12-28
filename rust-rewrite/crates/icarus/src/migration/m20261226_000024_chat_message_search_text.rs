//! Store the normalized searchable text of each message once, on write, instead of rebuilding it
//! from JSONB and normalizing every visible message on every search query.

use sea_orm_migration::prelude::*;

use crate::entity::chat_message;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(chat_message::Entity)
                    .add_column(
                        ColumnDef::new(Alias::new("search_text"))
                            .text()
                            .not_null()
                            .default("")
                            .to_owned(),
                    )
                    .to_owned(),
            )
            .await?;

        let conn = manager.get_connection();
        conn.execute_unprepared(
            r#"
            create or replace function chat_message_search_text(p_role text, p_payload jsonb)
            returns text
            language sql
            as $$
                select case
                    when p_role not in ('user', 'assistant') then ''
                    else coalesce((
                        select replace(
                            translate(
                                case p_role
                                    when 'user' then regexp_replace(
                                        split_part(raw, '[icarus:attachments]', 1),
                                        '[[:space:]]+$',
                                        ''
                                    )
                                    else raw
                                end,
                                'ABCDEFGHIJKLMNOPQRSTUVWXYZ'
                                    || U&'\0410\0411\0412\0413\0414\0415\0416\0417\0418\0419\041A\041B\041C\041D\041E\041F'
                                    || U&'\0420\0421\0422\0423\0424\0425\0426\0427\0428\0429\042A\042B\042C\042D\042E\042F\0401',
                                'abcdefghijklmnopqrstuvwxyz'
                                    || U&'\0430\0431\0432\0433\0434\0435\0436\0437\0438\0439\043A\043B\043C\043D\043E\043F'
                                    || U&'\0440\0441\0442\0443\0444\0445\0446\0447\0448\0449\044A\044B\044C\044D\044E\044F\0451'
                            ),
                            chr(1105),
                            chr(1077)
                        )
                        from (
                            select case jsonb_typeof(p_payload->'content')
                                when 'string' then p_payload->>'content'
                                when 'array' then coalesce((
                                    select string_agg(part->>'text', '' order by ord)
                                    from jsonb_array_elements(p_payload->'content')
                                        with ordinality as t(part, ord)
                                    where jsonb_typeof(part) = 'object'
                                      and jsonb_typeof(part->'text') = 'string'
                                ), '')
                                else ''
                            end as raw
                        ) source
                    ), '')
                end
            $$;
            "#,
        )
        .await?;

        conn.execute_unprepared(
            "update chat_message
             set search_text = chat_message_search_text(role, payload)",
        )
        .await?;

        conn.execute_unprepared(
            r#"
            create or replace function chat_message_search_text_trigger()
            returns trigger
            language plpgsql
            as $$
            begin
                new.search_text := chat_message_search_text(new.role, new.payload);
                return new;
            end
            $$;

            create trigger chat_message_search_text_trigger
            before insert or update of role, payload on chat_message
            for each row execute function chat_message_search_text_trigger();
            "#,
        )
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                r#"
                drop trigger if exists chat_message_search_text_trigger on chat_message;
                drop function if exists chat_message_search_text_trigger();
                drop function if exists chat_message_search_text(text, jsonb);
                "#,
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(chat_message::Entity)
                    .drop_column(Alias::new("search_text"))
                    .to_owned(),
            )
            .await
    }
}
