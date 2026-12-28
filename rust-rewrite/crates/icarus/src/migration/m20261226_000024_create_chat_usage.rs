//! Persistent chat usage: one row per assistant message with model, tokens and cost.
//!
//! Backfills existing chats from the assistant messages currently stored in `chat_message`.
//! Turns already dropped by an earlier compaction cannot be recovered, but every turn from now
//! on is recorded before later snapshots can replace it.

use sea_orm_migration::{prelude::*, schema::*};

use crate::entity::{chat, chat_usage};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(chat_usage::Entity)
                    .col(big_pk_auto(chat_usage::Column::Id))
                    .col(uuid(chat_usage::Column::ChatId))
                    .col(text(chat_usage::Column::SessionId))
                    .col(big_integer(chat_usage::Column::MessageTimestamp))
                    .col(text(chat_usage::Column::MessageKey))
                    .col(text(chat_usage::Column::Model))
                    .col(text(chat_usage::Column::Provider))
                    .col(big_integer(chat_usage::Column::InputTokens))
                    .col(big_integer(chat_usage::Column::OutputTokens))
                    .col(big_integer(chat_usage::Column::CacheReadTokens))
                    .col(big_integer(chat_usage::Column::CacheWriteTokens))
                    .col(big_integer(chat_usage::Column::TotalTokens))
                    .col(double_null(chat_usage::Column::CostUsd))
                    .col(timestamp_with_time_zone_default_now(
                        chat_usage::Column::CreatedAt,
                    ))
                    .foreign_key(
                        ForeignKey::create()
                            .name("chat_usage_chat_fk")
                            .from(chat_usage::Entity, chat_usage::Column::ChatId)
                            .to(chat::Entity, chat::Column::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("chat_usage_message_uniq")
                    .table(chat_usage::Entity)
                    .col(chat_usage::Column::ChatId)
                    .col(chat_usage::Column::SessionId)
                    .col(chat_usage::Column::MessageKey)
                    .unique()
                    .to_owned(),
            )
            .await?;

        manager
            .get_connection()
            .execute_unprepared(
                r#"
                WITH extracted AS (
                    SELECT
                        m.chat_id,
                        COALESCE(m.session_id, c.pi_session_id, '') AS session_id,
                        CASE
                            WHEN jsonb_typeof(m.payload->'timestamp') = 'number'
                                 AND (m.payload->>'timestamp') ~ '^-?[0-9]+$'
                            THEN CASE
                                WHEN (m.payload->>'timestamp')::bigint < 1000000000000
                                THEN (m.payload->>'timestamp')::bigint * 1000
                                ELSE (m.payload->>'timestamp')::bigint
                            END
                            ELSE (extract(epoch FROM m.created_at) * 1000)::bigint
                        END AS message_timestamp,
                        md5(m.payload::text) AS message_key,
                        COALESCE(m.payload->>'model', '') AS model,
                        COALESCE(m.payload->>'provider', '') AS provider,
                        CASE WHEN jsonb_typeof(m.payload->'usage'->'input') = 'number'
                             THEN GREATEST(round((m.payload->'usage'->>'input')::numeric), 0)::bigint
                             ELSE 0 END AS input_tokens,
                        CASE WHEN jsonb_typeof(m.payload->'usage'->'output') = 'number'
                             THEN GREATEST(round((m.payload->'usage'->>'output')::numeric), 0)::bigint
                             ELSE 0 END AS output_tokens,
                        CASE WHEN jsonb_typeof(m.payload->'usage'->'cacheRead') = 'number'
                             THEN GREATEST(round((m.payload->'usage'->>'cacheRead')::numeric), 0)::bigint
                             ELSE 0 END AS cache_read_tokens,
                        CASE WHEN jsonb_typeof(m.payload->'usage'->'cacheWrite') = 'number'
                             THEN GREATEST(round((m.payload->'usage'->>'cacheWrite')::numeric), 0)::bigint
                             ELSE 0 END AS cache_write_tokens,
                        CASE WHEN jsonb_typeof(m.payload->'usage'->'totalTokens') = 'number'
                             THEN GREATEST(round((m.payload->'usage'->>'totalTokens')::numeric), 0)::bigint
                             ELSE NULL END AS total_tokens,
                        CASE
                            WHEN jsonb_typeof(m.payload->'usage'->'cost') = 'object' THEN
                                CASE
                                    WHEN jsonb_typeof(m.payload->'usage'->'cost'->'total') = 'number'
                                    THEN (m.payload->'usage'->'cost'->>'total')::double precision
                                    WHEN jsonb_typeof(m.payload->'usage'->'cost'->'input') = 'number'
                                      OR jsonb_typeof(m.payload->'usage'->'cost'->'output') = 'number'
                                      OR jsonb_typeof(m.payload->'usage'->'cost'->'cacheRead') = 'number'
                                      OR jsonb_typeof(m.payload->'usage'->'cost'->'cacheWrite') = 'number'
                                    THEN
                                        CASE WHEN jsonb_typeof(m.payload->'usage'->'cost'->'input') = 'number'
                                             THEN (m.payload->'usage'->'cost'->>'input')::double precision
                                             ELSE 0 END
                                      + CASE WHEN jsonb_typeof(m.payload->'usage'->'cost'->'output') = 'number'
                                             THEN (m.payload->'usage'->'cost'->>'output')::double precision
                                             ELSE 0 END
                                      + CASE WHEN jsonb_typeof(m.payload->'usage'->'cost'->'cacheRead') = 'number'
                                             THEN (m.payload->'usage'->'cost'->>'cacheRead')::double precision
                                             ELSE 0 END
                                      + CASE WHEN jsonb_typeof(m.payload->'usage'->'cost'->'cacheWrite') = 'number'
                                             THEN (m.payload->'usage'->'cost'->>'cacheWrite')::double precision
                                             ELSE 0 END
                                    ELSE NULL
                                END
                            ELSE NULL
                        END AS cost_usd
                    FROM chat_message m
                    JOIN chat c ON c.id = m.chat_id
                    WHERE m.role = 'assistant'
                      AND jsonb_typeof(m.payload->'usage') = 'object'
                )
                INSERT INTO chat_usage (
                    chat_id, session_id, message_timestamp, message_key, model, provider,
                    input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                    total_tokens, cost_usd
                )
                SELECT
                    chat_id,
                    session_id,
                    message_timestamp,
                    message_key,
                    model,
                    provider,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    COALESCE(
                        total_tokens,
                        input_tokens + output_tokens + cache_read_tokens + cache_write_tokens
                    ),
                    cost_usd
                FROM extracted
                ON CONFLICT (chat_id, session_id, message_key) DO NOTHING
                "#,
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(chat_usage::Entity).to_owned())
            .await
    }
}
