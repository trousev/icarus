//! Schema deployment: the host's own two tables, then every compiled plugin's schema.
//!
//! Migrations run for **every** compiled plugin, whether it is enabled or not (D9): switching a
//! plugin off stops its behaviour, never takes its tables away. Their records are namespaced
//! (`memory__0001_create_note`) and live in the host's own `plugin_migrations` table, not in the
//! engine's `seaql_migrations`: sea-orm refuses to start when it finds a version there that its
//! own list does not know, and the engine must not have to know every plugin.
//!
//! A plugin removed from `pluginset` leaves its schema and its history behind: the data outlives
//! the code.

use icarus_plugin_api::Capability;
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement, TransactionTrait};

use crate::registry::Registry;

/// The host's own tables, applied in `public` before any plugin.
const HOST: &[(&str, &str)] = &[
    (
        "host__0001_plugin_state",
        "create table plugin_state (
            plugin_id text primary key,
            enabled boolean not null,
            changed_at timestamptz not null default now(),
            changed_by uuid
        )",
    ),
    (
        "host__0002_plugin_setting",
        "create table plugin_setting (
            plugin_id text not null,
            scope_kind text not null check (scope_kind in ('install', 'group', 'user')),
            scope_id uuid,
            key text not null,
            value jsonb not null,
            unique nulls not distinct (plugin_id, scope_kind, scope_id, key)
        )",
    ),
    (
        "host__0003_job_run",
        "create table job_run (
            id uuid primary key,
            plugin_id text not null,
            job text not null,
            status text not null check (status in ('running', 'succeeded', 'failed')),
            started_at timestamptz not null default now(),
            finished_at timestamptz,
            log text not null default ''
        );
        create index if not exists job_run_recent on job_run (plugin_id, job, started_at desc);
        create unique index if not exists job_run_running on job_run (plugin_id, job) where status = 'running';",
    ),
];

/// Where the host and its plugins keep their applied versions.
const TABLE: &str = "plugin_migrations";

pub async fn apply(conn: &DatabaseConnection, registry: &Registry) -> anyhow::Result<()> {
    conn.execute_unprepared(&format!(
        "create table if not exists {TABLE} (
            version varchar primary key,
            applied_at bigint not null
        )"
    ))
    .await?;
    for (name, sql) in HOST {
        run(conn, None, name, sql).await?;
    }
    for index in &registry.order {
        let manifest = registry.plugins[*index].manifest();
        if !manifest.has(Capability::Schema) {
            continue;
        }
        for migration in registry.plugins[*index].plugin.migrations() {
            let name = format!("{}__{}", manifest.id, migration.name);
            run(conn, Some(&manifest.schema()), &name, migration.sql).await?;
        }
    }
    Ok(())
}

/// One migration, once. The statement and the bookkeeping row commit together: a half-applied
/// migration is not left behind.
async fn run(
    conn: &DatabaseConnection,
    schema: Option<&str>,
    name: &str,
    sql: &str,
) -> anyhow::Result<()> {
    if applied(conn, name).await? {
        return Ok(());
    }
    let txn = conn.begin().await?;
    let result = async {
        if let Some(schema) = schema {
            txn.execute_unprepared(&format!("create schema if not exists {schema}"))
                .await?;
            // Unqualified names in the migration mean the plugin's own tables; `public` stays
            // visible so a foreign key into the engine (`public.chat`) resolves.
            txn.execute_unprepared(&format!("set local search_path to {schema}, public"))
                .await?;
        }
        txn.execute_unprepared(sql).await?;
        txn.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            format!("insert into {TABLE} (version, applied_at) values ($1, $2)"),
            [
                name.to_owned().into(),
                chrono::Utc::now().timestamp_millis().into(),
            ],
        ))
        .await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    match result {
        Ok(()) => {
            txn.commit().await?;
            tracing::info!(migration = name, "applied");
            Ok(())
        }
        Err(error) => {
            let _ = txn.rollback().await;
            Err(error)
        }
    }
}

async fn applied(conn: &DatabaseConnection, name: &str) -> anyhow::Result<bool> {
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            format!("select 1 from {TABLE} where version = $1"),
            [name.to_owned().into()],
        ))
        .await?;
    Ok(row.is_some())
}
