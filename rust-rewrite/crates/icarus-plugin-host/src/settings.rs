//! `plugin_setting`: declared keys, three scopes, one resolution order (user → group → install).
//!
//! A `secret` setting never lands in `jsonb`: it goes to the vault under the plugin's own door,
//! already audited. Everything else is one row and no table of its own.

use std::collections::BTreeMap;

use icarus_core::Access;
use icarus_plugin_api::{ScopeKind, SettingDef, SettingKind, Settings};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};
use serde_json::Value;
use uuid::Uuid;

/// The winning value of every declared key, for one person (or for the installation).
pub async fn resolve(
    conn: &DatabaseConnection,
    plugin: &'static str,
    defs: &[SettingDef],
    user: Option<Uuid>,
    groups: &[Uuid],
    engine: &dyn crate::engine::Engine,
    read_only: bool,
) -> anyhow::Result<Settings> {
    let mut values: BTreeMap<String, Value> = BTreeMap::new();

    // The rows in precedence order: install first, then the groups, then the person; a later
    // write of the same key wins.
    let mut ordered: Vec<(ScopeKind, Option<Uuid>)> = vec![(ScopeKind::Install, None)];
    for group in groups {
        ordered.push((ScopeKind::Group, Some(*group)));
    }
    if let Some(user) = user {
        ordered.push((ScopeKind::User, Some(user)));
    }
    let rows = read(conn, plugin).await?;
    for (scope, scope_id) in ordered {
        for (row_scope, row_scope_id, key, value) in &rows {
            if *row_scope != scope.slug() || *row_scope_id != scope_id {
                continue;
            }
            values.insert(key.clone(), value.clone());
        }
    }

    // Secrets come from the vault, install-scoped, and only for keys that declared them.
    for def in defs {
        if def.kind != SettingKind::Secret {
            continue;
        }
        let secret = if read_only {
            engine.secret_readonly(plugin, def.key, None).await?
        } else {
            engine.secret(plugin, def.key, None).await?
        };
        if let Some(secret) = secret
            && !secret.is_empty()
        {
            values.insert(def.key.to_owned(), Value::String(secret));
        }
    }
    // A key nobody wrote still has its declared default.
    let mut admitted: BTreeMap<String, Value> = BTreeMap::new();
    for (key, value) in values {
        if defs.iter().any(|def| def.key == key) {
            admitted.insert(key, value);
        }
    }
    Ok(Settings::new(admitted).with_defaults(defs))
}

/// Every row of the plugin's settings, as `(scope_kind, scope_id, key, value)`.
pub async fn read(
    conn: &DatabaseConnection,
    plugin: &str,
) -> anyhow::Result<Vec<(String, Option<Uuid>, String, Value)>> {
    let rows = conn
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select scope_kind, scope_id, key, value from plugin_setting where plugin_id = $1",
            [plugin.to_owned().into()],
        ))
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let scope: String = row.try_get("", "scope_kind")?;
        let scope_id: Option<Uuid> = row.try_get("", "scope_id")?;
        let key: String = row.try_get("", "key")?;
        let value: Value = row.try_get("", "value")?;
        out.push((scope, scope_id, key, value));
    }
    Ok(out)
}

/// Write one value. The caller decides who may write which scope; the host only refuses a scope
/// the plugin did not declare.
pub async fn write(
    conn: &DatabaseConnection,
    plugin: &str,
    def: &SettingDef,
    scope: ScopeKind,
    scope_id: Option<Uuid>,
    value: &Value,
) -> anyhow::Result<()> {
    if !def.allows(scope) {
        anyhow::bail!(
            "the setting `{}` cannot be written at the `{}` scope",
            def.key,
            scope.slug()
        );
    }
    conn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "insert into plugin_setting (plugin_id, scope_kind, scope_id, key, value)
         values ($1, $2, $3, $4, $5)
         on conflict (plugin_id, scope_kind, scope_id, key)
         do update set value = excluded.value",
        [
            plugin.to_owned().into(),
            scope.slug().to_owned().into(),
            scope_id.into(),
            def.key.to_owned().into(),
            value.clone().into(),
        ],
    ))
    .await?;
    Ok(())
}

/// Who may write a scope: a person writes their own settings, an administrator everything,
/// and the installation-level switch is the administrator's alone.
pub fn may_write(
    access: Access,
    scope: ScopeKind,
    scope_id: Option<Uuid>,
    user: Option<Uuid>,
) -> bool {
    match scope {
        ScopeKind::Install => access >= Access::Admin,
        ScopeKind::Group => access >= Access::Admin,
        ScopeKind::User => access >= Access::Admin || (user.is_some() && scope_id == user),
    }
}
