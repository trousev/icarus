//! The Memory page's data: scopes, files, entries, history and the two destructive actions.
//!
//! The page is a manager, not a settings form: it shows what is stored, lets a person delete
//! selected entries, and keeps a snapshot of every file after each change so a wrong update can
//! be rolled back. The embedding model is chosen on the Providers screen; the page only explains
//! the choice.

use std::collections::{BTreeMap, HashSet};

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use icarus_plugin_api::{Access, Call, RouteError, RouteHost};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, sea_query::Value};
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};
use uuid::Uuid;

use crate::{Memory, Target, group_array, target_sql, target_value};

const SECTIONS: [(&str, &str); 5] = [
    ("identity", "Identity"),
    ("preferences", "Preferences"),
    ("people", "People"),
    ("projects", "Projects"),
    ("general", "General"),
];

pub fn router() -> Router<RouteHost> {
    Router::new()
        .route("/overview", get(overview))
        .route("/search", get(search))
        .route("/delete", post(delete))
        .route("/history", get(history))
        .route("/history/restore", post(restore))
}

/// Everything the page shows: personal memory and every group the person belongs to.
async fn overview(
    State(env): State<RouteHost>,
    headers: HeaderMap,
) -> std::result::Result<Json<JsonValue>, RouteError> {
    let call = env.call("memory", &headers).await?;
    call.require_page(Access::User)?;
    let user = call.user_id().map_err(RouteError::from)?;
    let groups = call.objects.groups().await.map_err(RouteError::from)?;
    let ids = groups.iter().map(|group| group.id).collect::<Vec<_>>();
    let rows = call
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select id, scope, group_id, section, text, created_at, last_used_at
             from plugin_memory.memory_entry
             where (scope = 'personal' and owner_id = $1)
                or (scope = 'group' and group_id = any($2::uuid[]))
             order by created_at desc",
            [Value::Uuid(Some(user)), group_array(&ids)],
        ))
        .await?;

    let mut personal: BTreeMap<String, Vec<JsonValue>> = BTreeMap::new();
    let mut by_group: BTreeMap<Uuid, BTreeMap<String, Vec<JsonValue>>> = BTreeMap::new();
    for row in rows {
        let scope: String = row.try_get("", "scope")?;
        let group: Option<Uuid> = row.try_get("", "group_id")?;
        let section: String = row.try_get("", "section")?;
        let entry = json!({
            "id": row.try_get::<Uuid>("", "id")?.to_string(),
            "text": row.try_get::<String>("", "text")?,
            "createdAt": date(row.try_get::<DateTime<Utc>>("", "created_at")?),
            "usedAt": row
                .try_get::<Option<DateTime<Utc>>>("", "last_used_at")?
                .map(date),
        });
        if scope == "personal" {
            personal.entry(section).or_default().push(entry);
        } else if let Some(group) = group {
            by_group
                .entry(group)
                .or_default()
                .entry(section)
                .or_default()
                .push(entry);
        }
    }

    let mut scopes = vec![json!({
        "key": "personal",
        "kind": "personal",
        "name": "Personal",
        "groupId": JsonValue::Null,
        "sections": sections(&personal),
    })];
    for group in groups {
        scopes.push(json!({
            "key": group.id.to_string(),
            "kind": "group",
            "name": group.name,
            "groupId": group.id.to_string(),
            "sections": sections(by_group.get(&group.id).unwrap_or(&BTreeMap::new())),
        }));
    }
    Ok(Json(json!({ "scopes": scopes })))
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

/// Find entries containing the query text in every scope the person may read. The manager
/// searches across files rather than inside one, so each result carries its scope and section.
async fn search(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> std::result::Result<Json<JsonValue>, RouteError> {
    let call = env.call("memory", &headers).await?;
    call.require_page(Access::User)?;
    let needle = query.q.trim();
    if needle.is_empty() {
        return Ok(Json(json!({ "results": [] })));
    }
    let user = call.user_id().map_err(RouteError::from)?;
    let groups = call.objects.groups().await.map_err(RouteError::from)?;
    let ids = groups.iter().map(|group| group.id).collect::<Vec<_>>();
    let rows = call
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select id, scope, group_id, section, text, created_at, last_used_at
             from plugin_memory.memory_entry
             where ((scope = 'personal' and owner_id = $1)
                 or (scope = 'group' and group_id = any($2::uuid[])))
               and (strpos(lower(text), lower($3)) > 0
                    or strpos(lower(section), lower($3)) > 0)
             order by created_at desc
             limit 200",
            [
                Value::Uuid(Some(user)),
                group_array(&ids),
                needle.to_owned().into(),
            ],
        ))
        .await?;

    let mut results = Vec::new();
    for row in rows {
        let scope: String = row.try_get("", "scope")?;
        let group: Option<Uuid> = row.try_get("", "group_id")?;
        let name = group.and_then(|id| {
            groups
                .iter()
                .find(|group| group.id == id)
                .map(|group| group.name.clone())
        });
        let key = if scope == "personal" {
            "personal".to_owned()
        } else {
            group.map(|id| id.to_string()).unwrap_or_default()
        };
        results.push(json!({
            "id": row.try_get::<Uuid>("", "id")?.to_string(),
            "text": row.try_get::<String>("", "text")?,
            "createdAt": date(row.try_get::<DateTime<Utc>>("", "created_at")?),
            "usedAt": row
                .try_get::<Option<DateTime<Utc>>>("", "last_used_at")?
                .map(date),
            "scope": {
                "key": key,
                "kind": scope,
                "name": name,
                "groupId": group.map(|id| id.to_string()),
            },
            "section": row.try_get::<String>("", "section")?,
        }));
    }
    Ok(Json(json!({ "results": results })))
}

#[derive(Deserialize)]
struct DeleteBody {
    ids: Vec<Uuid>,
}

/// Delete the selected entries. Any member of a group may clean its shared memory; a person's
/// own entries are theirs. The files that lost a row get a history snapshot.
async fn delete(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Json(body): Json<DeleteBody>,
) -> std::result::Result<Json<JsonValue>, RouteError> {
    let call = env.call("memory", &headers).await?;
    call.require_page(Access::User)?;
    if body.ids.is_empty() {
        return Ok(Json(json!({ "deleted": 0 })));
    }
    let user = call.user_id().map_err(RouteError::from)?;
    let groups = call.objects.groups().await.map_err(RouteError::from)?;
    let ids = groups.iter().map(|group| group.id).collect::<Vec<_>>();
    let rows = call
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select id, scope, group_id, section from plugin_memory.memory_entry
             where id = any($1::uuid[])
               and ((scope = 'personal' and owner_id = $2)
                 or (scope = 'group' and group_id = any($3::uuid[])))",
            [
                Value::Array(
                    sea_orm::sea_query::ArrayType::Uuid,
                    Some(Box::new(
                        body.ids
                            .iter()
                            .map(|id| Value::Uuid(Some(*id)))
                            .collect::<Vec<_>>(),
                    )),
                ),
                Value::Uuid(Some(user)),
                group_array(&ids),
            ],
        ))
        .await?;

    let mut drop = Vec::new();
    let mut files: BTreeMap<(String, Option<Uuid>, String), Target> = BTreeMap::new();
    for row in rows {
        let id: Uuid = row.try_get("", "id")?;
        let scope: String = row.try_get("", "scope")?;
        let group: Option<Uuid> = row.try_get("", "group_id")?;
        let section: String = row.try_get("", "section")?;
        drop.push(id);
        if scope == "personal" {
            files.insert(
                ("personal".to_owned(), None, section),
                Target::Personal(user),
            );
        } else if let Some(group) = group
            && let Some(known) = groups.iter().find(|known| known.id == group)
        {
            files.insert(
                ("group".to_owned(), Some(group), section),
                Target::Group {
                    id: group,
                    name: known.name.clone(),
                },
            );
        }
    }
    if drop.is_empty() {
        return Ok(Json(json!({ "deleted": 0 })));
    }
    for ((_, _, section), target) in &files {
        Memory::record_version(&call, target, section, "remove")
            .await
            .map_err(RouteError::from)?;
    }
    call.db
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "delete from plugin_memory.memory_entry where id = any($1::uuid[])",
            [Value::Array(
                sea_orm::sea_query::ArrayType::Uuid,
                Some(Box::new(
                    drop.iter()
                        .map(|id| Value::Uuid(Some(*id)))
                        .collect::<Vec<_>>(),
                )),
            )],
        ))
        .await?;
    Ok(Json(json!({ "deleted": drop.len() })))
}

#[derive(Deserialize)]
struct FileQuery {
    scope: String,
    section: String,
    #[serde(default)]
    group: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RestoreBody {
    version_id: Uuid,
}

/// The versions of one file, with the live file as the first entry.
async fn history(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Query(query): Query<FileQuery>,
) -> std::result::Result<Json<JsonValue>, RouteError> {
    let call = env.call("memory", &headers).await?;
    call.require_page(Access::User)?;
    let target = target(&call, &query.scope, query.group).await?;
    let current = call
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            format!(
                "select text, updated_at from plugin_memory.memory_entry
                 where {} and section = $2 order by created_at desc",
                target_sql(&target, "memory_entry")
            ),
            [target_value(&target), query.section.clone().into()],
        ))
        .await?;
    let mut items = Vec::new();
    let mut current_date = None;
    for row in current {
        items.push(row.try_get::<String>("", "text")?);
        let updated: DateTime<Utc> = row.try_get("", "updated_at")?;
        current_date = Some(date(updated));
    }

    let rows = call
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            format!(
                "select v.id, v.kind, v.items, v.created_at, u.display_name as author
                 from plugin_memory.memory_version v
                 left join public.app_user u on u.id = v.author_id
                 where {} and v.section = $2
                 order by v.created_at desc",
                target_sql(&target, "v")
            ),
            [target_value(&target), query.section.clone().into()],
        ))
        .await?;
    let mut versions = vec![json!({
        "id": JsonValue::Null,
        "kind": "current",
        "date": current_date,
        "author": JsonValue::Null,
        "items": items,
    })];
    for row in rows {
        let items: Vec<String> = row
            .try_get::<JsonValue>("", "items")
            .ok()
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default();
        versions.push(json!({
            "id": row.try_get::<Uuid>("", "id")?.to_string(),
            "kind": row.try_get::<String>("", "kind")?,
            "date": date(row.try_get::<DateTime<Utc>>("", "created_at")?),
            "author": row.try_get::<Option<String>>("", "author")?,
            "items": items,
        }));
    }
    Ok(Json(json!({ "versions": versions })))
}

/// Replace one file with a stored version. The texts are embedded again, because a vector from
/// the same model is what the search needs; the version's date is kept on the restored rows.
async fn restore(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Json(body): Json<RestoreBody>,
) -> std::result::Result<Json<JsonValue>, RouteError> {
    let call = env.call("memory", &headers).await?;
    call.require_page(Access::User)?;
    let user = call.user_id().map_err(RouteError::from)?;
    let groups = call.objects.groups().await.map_err(RouteError::from)?;
    let row = call
        .db
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select owner_id, group_id, scope, section, items, created_at
             from plugin_memory.memory_version where id = $1",
            [Value::Uuid(Some(body.version_id))],
        ))
        .await?
        .ok_or_else(|| RouteError::not_found("no such version"))?;
    let owner: Uuid = row.try_get("", "owner_id")?;
    let group: Option<Uuid> = row.try_get("", "group_id")?;
    let scope: String = row.try_get("", "scope")?;
    let section: String = row.try_get("", "section")?;
    let target = if scope == "personal" {
        if owner != user {
            return Err(RouteError::forbidden("this version is not yours"));
        }
        Target::Personal(user)
    } else {
        let group = group.ok_or_else(|| RouteError::not_found("the version has no group"))?;
        let known = groups
            .iter()
            .find(|known| known.id == group)
            .ok_or_else(|| RouteError::forbidden("this group is not yours"))?;
        Target::Group {
            id: group,
            name: known.name.clone(),
        }
    };
    let created: DateTime<Utc> = row.try_get("", "created_at")?;
    let items: Vec<String> = row
        .try_get::<JsonValue>("", "items")
        .ok()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default();

    Memory::record_version(&call, &target, &section, "restore")
        .await
        .map_err(RouteError::from)?;
    call.db
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            format!(
                "delete from plugin_memory.memory_entry where {} and section = $2",
                target_sql(&target, "memory_entry")
            ),
            [target_value(&target), section.clone().into()],
        ))
        .await?;
    let embedding_model = call
        .model()
        .map_err(RouteError::from)?
        .embedding_model()
        .await
        .map_err(RouteError::from)?;
    let mut seen = HashSet::new();
    for text in items {
        let text = text.trim().to_owned();
        if text.is_empty() || !seen.insert(text.clone()) {
            continue;
        }
        let vector = Memory::vector(&call, &text).await?;
        let dim = vector.as_slice().len() as i32;
        call.db
            .conn()
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "insert into plugin_memory.memory_entry
                 (id, owner_id, group_id, scope, section, text, embedding, embedding_dim,
                  embedding_model, created_at, updated_at)
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now())",
                [
                    Value::Uuid(Some(Uuid::new_v4())),
                    Value::Uuid(Some(user)),
                    Value::Uuid(target.group_id()),
                    target.scope().to_owned().into(),
                    section.clone().into(),
                    text.clone().into(),
                    Value::Vector(Some(vector)),
                    Value::Int(Some(dim)),
                    embedding_model.clone().into(),
                    Value::ChronoDateTimeUtc(Some(created)),
                ],
            ))
            .await?;
    }
    Ok(Json(json!({ "ok": true })))
}

async fn target(
    call: &Call,
    scope: &str,
    group: Option<Uuid>,
) -> std::result::Result<Target, RouteError> {
    let user = call.user_id().map_err(RouteError::from)?;
    match scope {
        "personal" => Ok(Target::Personal(user)),
        "group" => {
            let group = group.ok_or_else(|| {
                RouteError::new(StatusCode::BAD_REQUEST, "the group scope needs a group")
            })?;
            let groups = call.objects.groups().await.map_err(RouteError::from)?;
            let known = groups
                .iter()
                .find(|known| known.id == group)
                .ok_or_else(|| RouteError::forbidden("this group is not yours"))?;
            Ok(Target::Group {
                id: group,
                name: known.name.clone(),
            })
        }
        other => Err(RouteError::new(
            StatusCode::BAD_REQUEST,
            format!("unknown scope `{other}`"),
        )),
    }
}

fn date(value: DateTime<Utc>) -> String {
    value.format("%Y-%m-%d").to_string()
}

fn sections(entries: &BTreeMap<String, Vec<JsonValue>>) -> Vec<JsonValue> {
    let mut out = Vec::new();
    for (key, name) in SECTIONS {
        if let Some(entries) = entries.get(key) {
            out.push(json!({"key": key, "name": name, "entries": entries}));
        }
    }
    for (key, entries) in entries {
        if !SECTIONS.iter().any(|(known, _)| *known == key.as_str()) {
            out.push(json!({"key": key, "name": key, "entries": entries}));
        }
    }
    out
}
