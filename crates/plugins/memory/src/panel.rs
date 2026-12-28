//! The Memory page's data: scopes, collections, records, history and the destructive actions.
//!
//! The page is a manager, not a settings form: it shows the stored collections with their
//! descriptions and records, lets a person delete selected records, and keeps a snapshot of every
//! collection after each change so a wrong update can be rolled back. Archived collections stay
//! visible as archived so nothing disappears silently.

use std::collections::{BTreeMap, HashSet};

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use icarus_plugin_api::{Access, Call, RouteError, RouteHost};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait, sea_query::Value};
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};
use uuid::Uuid;

use crate::{Memory, Target, group_array, target_sql, target_value};

pub fn router() -> Router<RouteHost> {
    Router::new()
        .route("/overview", get(overview))
        .route("/search", get(search))
        .route("/delete", post(delete))
        .route("/history", get(history))
        .route("/history/restore", post(restore))
}

fn collection_id_of(row: &sea_orm::QueryResult) -> Result<Uuid, sea_orm::error::DbErr> {
    row.try_get("", "collection_id")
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
    let collection_rows = call
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select id, owner_id, group_id, scope, name, description, archived_at, updated_at
             from plugin_memory.memory_collection
             where (scope = 'personal' and owner_id = $1)
                or (scope = 'group' and group_id = any($2::uuid[]))
             order by archived_at nulls first, updated_at desc, name",
            [Value::Uuid(Some(user)), group_array(&ids)],
        ))
        .await?;
    let record_rows = call
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select r.id, r.collection_id, r.text, r.created_at, r.last_used_at
             from plugin_memory.memory_record r
             join plugin_memory.memory_collection c on c.id = r.collection_id
             where r.archived_at is null
               and ((c.scope = 'personal' and c.owner_id = $1)
                 or (c.scope = 'group' and c.group_id = any($2::uuid[])))
             order by r.created_at desc",
            [Value::Uuid(Some(user)), group_array(&ids)],
        ))
        .await?;
    let mut records: BTreeMap<Uuid, Vec<JsonValue>> = BTreeMap::new();
    for row in record_rows {
        let entry = json!({
            "id": row.try_get::<Uuid>("", "id")?.to_string(),
            "text": row.try_get::<String>("", "text")?,
            "createdAt": date(row.try_get::<DateTime<Utc>>("", "created_at")?),
            "usedAt": row
                .try_get::<Option<DateTime<Utc>>>("", "last_used_at")?
                .map(date),
        });
        records
            .entry(collection_id_of(&row)?)
            .or_default()
            .push(entry);
    }

    let mut personal: Vec<JsonValue> = Vec::new();
    let mut by_group: BTreeMap<Uuid, Vec<JsonValue>> = BTreeMap::new();
    for row in collection_rows {
        let scope: String = row.try_get("", "scope")?;
        let group: Option<Uuid> = row.try_get("", "group_id")?;
        let id: Uuid = row.try_get("", "id")?;
        let section = json!({
            "key": id.to_string(),
            "name": row.try_get::<String>("", "name")?,
            "description": row.try_get::<String>("", "description")?,
            "archived": row.try_get::<Option<DateTime<Utc>>>("", "archived_at")?.is_some(),
            "updatedAt": date(row.try_get::<DateTime<Utc>>("", "updated_at")?),
            "entries": records.remove(&id).unwrap_or_default(),
        });
        if scope == "personal" {
            personal.push(section);
        } else if let Some(group) = group {
            by_group.entry(group).or_default().push(section);
        }
    }

    let mut scopes = vec![json!({
        "key": "personal",
        "kind": "personal",
        "name": "Personal",
        "groupId": JsonValue::Null,
        "sections": personal,
    })];
    for group in groups {
        scopes.push(json!({
            "key": group.id.to_string(),
            "kind": "group",
            "name": group.name,
            "groupId": group.id.to_string(),
            "sections": by_group.remove(&group.id).unwrap_or_default(),
        }));
    }
    Ok(Json(json!({ "scopes": scopes })))
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

/// Find active records containing the query text, or records whose collection name/description
/// matches, across every scope the person may read.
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
            "select r.id, r.text, r.created_at, r.last_used_at,
                    c.scope, c.group_id, c.name as collection, c.description
             from plugin_memory.memory_record r
             join plugin_memory.memory_collection c on c.id = r.collection_id
             where r.archived_at is null and c.archived_at is null
               and ((c.scope = 'personal' and c.owner_id = $1)
                 or (c.scope = 'group' and c.group_id = any($2::uuid[])))
               and (strpos(lower(r.text), lower($3)) > 0
                    or strpos(lower(c.name), lower($3)) > 0
                    or strpos(lower(c.description), lower($3)) > 0)
             order by r.created_at desc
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
            "collection": row.try_get::<String>("", "collection")?,
            "description": row.try_get::<String>("", "description")?,
        }));
    }
    Ok(Json(json!({ "results": results })))
}

#[derive(Deserialize)]
struct DeleteBody {
    ids: Vec<Uuid>,
}

/// Delete the selected records. Any member of a group may clean its shared memory; a person's
/// own records are theirs. The collections that lost a row get a history snapshot.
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
            "select r.id, c.id as collection_id, c.owner_id, c.group_id, c.scope, c.name,
                    c.description, c.created_at, c.updated_at, c.archived_at
             from plugin_memory.memory_record r
             join plugin_memory.memory_collection c on c.id = r.collection_id
             where r.id = any($1::uuid[])
               and ((c.scope = 'personal' and c.owner_id = $2)
                 or (c.scope = 'group' and c.group_id = any($3::uuid[])))",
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
    let mut collections: BTreeMap<Uuid, Target> = BTreeMap::new();
    for row in rows {
        let id: Uuid = row.try_get("", "id")?;
        let scope: String = row.try_get("", "scope")?;
        let group: Option<Uuid> = row.try_get("", "group_id")?;
        drop.push(id);
        let collection_id = collection_id_of(&row)?;
        if scope == "personal" {
            collections.insert(collection_id, Target::Personal(user));
        } else if let Some(group) = group
            && let Some(known) = groups.iter().find(|known| known.id == group)
        {
            collections.insert(
                collection_id,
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
    for (collection_id, target) in &collections {
        snapshot_collection(&call, target, *collection_id, "remove").await?;
    }
    call.db
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "delete from plugin_memory.memory_record where id = any($1::uuid[])",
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
struct HistoryQuery {
    scope: String,
    collection: Uuid,
    #[serde(default)]
    group: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RestoreBody {
    version_id: Uuid,
}

/// The versions of one collection, with the live active records as the first entry.
async fn history(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Query(query): Query<HistoryQuery>,
) -> std::result::Result<Json<JsonValue>, RouteError> {
    let call = env.call("memory", &headers).await?;
    call.require_page(Access::User)?;
    let target = target(&call, &query.scope, query.group).await?;
    let collection = collection_in(&call, &target, query.collection).await?;
    let current = call
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select text, updated_at from plugin_memory.memory_record
             where collection_id = $1 and archived_at is null
             order by created_at desc, id",
            [Value::Uuid(Some(collection.id))],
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
            "select v.id, v.kind, v.items, v.created_at, u.display_name as author
             from plugin_memory.memory_version v
             left join public.app_user u on u.id = v.author_id
             where v.collection_id = $1
             order by v.created_at desc",
            [Value::Uuid(Some(collection.id))],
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
    Ok(Json(json!({
        "collection": collection.name,
        "description": collection.description,
        "archived": collection.archived_at.is_some(),
        "versions": versions,
    })))
}

/// Replace one collection with a stored version. The texts are embedded again, because a vector
/// from the same model is what the search needs; the version's date is kept on the restored rows.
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
            "select owner_id, group_id, scope, collection_id, items, created_at, section
             from plugin_memory.memory_version where id = $1",
            [Value::Uuid(Some(body.version_id))],
        ))
        .await?
        .ok_or_else(|| RouteError::not_found("no such version"))?;
    let owner: Uuid = row.try_get("", "owner_id")?;
    let group: Option<Uuid> = row.try_get("", "group_id")?;
    let scope: String = row.try_get("", "scope")?;
    let collection_id: Option<Uuid> = row.try_get("", "collection_id")?;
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
    let collection_id = collection_id.ok_or_else(|| {
        RouteError::new(
            StatusCode::BAD_REQUEST,
            "this old version is not attached to a collection",
        )
    })?;
    let collection = collection_row_in(&call, &target, collection_id).await?;
    let created: DateTime<Utc> = row.try_get("", "created_at")?;
    let items: Vec<String> = row
        .try_get::<JsonValue>("", "items")
        .ok()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default();

    let embedding_model = call
        .model()
        .map_err(RouteError::from)?
        .embedding_model()
        .await
        .map_err(RouteError::from)?;
    // Embed everything before touching the database so a provider failure leaves the
    // collection exactly as it was.
    let mut seen = HashSet::new();
    let mut restored = Vec::new();
    for text in items {
        let text = text.trim().to_owned();
        if text.is_empty() || !seen.insert(text.to_lowercase()) {
            continue;
        }
        let vector = Memory::vector(&call, &text).await?;
        restored.push((text, vector));
    }
    let txn = call.db.conn().begin().await.map_err(RouteError::from)?;
    let result: std::result::Result<(), RouteError> = async {
        Memory::snapshot_collection_on(&txn, &target, &collection, "restore", Some(user))
            .await
            .map_err(RouteError::from)?;
        txn.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "delete from plugin_memory.memory_record where collection_id = $1",
            [Value::Uuid(Some(collection.id))],
        ))
        .await
        .map_err(RouteError::from)?;
        for (text, vector) in &restored {
            let dim = vector.as_slice().len() as i32;
            txn.execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "insert into plugin_memory.memory_record
                 (id, collection_id, text, embedding, embedding_dim, embedding_model, created_at, updated_at)
                 values ($1, $2, $3, $4, $5, $6, $7, now())",
                [
                    Value::Uuid(Some(Uuid::new_v4())),
                    Value::Uuid(Some(collection.id)),
                    text.clone().into(),
                    Value::Vector(Some(vector.clone())),
                    Value::Int(Some(dim)),
                    embedding_model.clone().into(),
                    Value::ChronoDateTimeUtc(Some(created)),
                ],
            ))
            .await
            .map_err(RouteError::from)?;
        }
        txn.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "update plugin_memory.memory_collection
             set archived_at = null, updated_at = now() where id = $1",
            [Value::Uuid(Some(collection.id))],
        ))
        .await
        .map_err(RouteError::from)?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => txn.commit().await.map_err(RouteError::from)?,
        Err(error) => {
            let _ = txn.rollback().await;
            return Err(error);
        }
    }
    let _ = section;
    Ok(Json(json!({ "ok": true, "collection": collection.name })))
}

async fn snapshot_collection(
    call: &Call,
    target: &Target,
    collection_id: Uuid,
    kind: &str,
) -> std::result::Result<(), RouteError> {
    let collection = collection_row_in(call, target, collection_id).await?;
    let rows = call
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select text from plugin_memory.memory_record
             where collection_id = $1 and archived_at is null
             order by created_at asc, id",
            [Value::Uuid(Some(collection_id))],
        ))
        .await?;
    let texts: Vec<String> = rows
        .into_iter()
        .filter_map(|row| row.try_get::<String>("", "text").ok())
        .collect();
    if texts.is_empty() && matches!(kind, "add" | "update" | "consolidate" | "sweep") {
        return Ok(());
    }
    let author = call.user_id()?;
    let owner = match target {
        Target::Personal(user) => *user,
        Target::Group { .. } => author,
    };
    Memory::write_version(
        call.db.conn(),
        target,
        Some(collection_id),
        &collection.name,
        kind,
        texts,
        owner,
        Some(author),
    )
    .await
    .map_err(RouteError::from)?;
    Ok(())
}

async fn collection_row_in(
    call: &Call,
    target: &Target,
    collection_id: Uuid,
) -> std::result::Result<crate::Collection, RouteError> {
    let row = call
        .db
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            format!(
                "select c.id, c.owner_id, c.group_id, c.scope, c.name, c.description,
                        c.archived_at, c.created_at, c.updated_at, g.name as group_name
                 from plugin_memory.memory_collection c
                 left join public.app_group g on g.id = c.group_id
                 where c.id = $2 and {}",
                target_sql(target, "c")
            ),
            [target_value(target), Value::Uuid(Some(collection_id))],
        ))
        .await
        .map_err(RouteError::from)?;
    let row = row.ok_or_else(|| RouteError::not_found("no such collection"))?;
    Ok(crate::Collection {
        id: row.try_get("", "id").map_err(RouteError::from)?,
        owner_id: row.try_get("", "owner_id").map_err(RouteError::from)?,
        group_id: row.try_get("", "group_id").map_err(RouteError::from)?,
        scope: row.try_get("", "scope").map_err(RouteError::from)?,
        name: row.try_get("", "name").map_err(RouteError::from)?,
        description: row.try_get("", "description").map_err(RouteError::from)?,
        group_name: row.try_get("", "group_name").map_err(RouteError::from)?,
        archived_at: row.try_get("", "archived_at").map_err(RouteError::from)?,
        updated_at: row.try_get("", "updated_at").map_err(RouteError::from)?,
    })
}

async fn collection_in(
    call: &Call,
    target: &Target,
    collection_id: Uuid,
) -> std::result::Result<crate::Collection, RouteError> {
    collection_row_in(call, target, collection_id).await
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
