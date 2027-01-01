//! The skills page's API: the list, the editor, the delete and the personal switch.
//!
//! Everything is checked here, not in the page: a hidden control is not a permission. Sharing
//! goes through the engine's generic `/api/access/skill/{id}` endpoints.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use icarus_plugin_api::{Access, Call, ObjectRole, RouteError, RouteHost};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    entity::skill_version,
    skills::{self, SkillFileView, SkillView, SkillWrite, Visible},
};

fn bad(error: impl std::fmt::Display) -> RouteError {
    RouteError::new(StatusCode::BAD_REQUEST, error.to_string())
}

fn internal(error: impl std::fmt::Display) -> RouteError {
    RouteError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
}

async fn row_for(call: &Call, id: Uuid) -> Result<Visible, RouteError> {
    let rows = skills::visible(call).await.map_err(internal)?;
    rows.into_iter()
        .find(|entry| entry.row.id == id)
        .ok_or_else(|| RouteError::not_found("there is no such skill"))
}

async fn overview(
    State(host): State<RouteHost>,
    headers: HeaderMap,
) -> Result<Json<Value>, RouteError> {
    let call = host.call("skills", &headers).await?;
    call.require_page(Access::User)?;
    let skills = skills::views(&call).await.map_err(internal)?;
    Ok(Json(json!({
        "skills": skills,
        "admin": call.access >= Access::Admin,
    })))
}

async fn create(
    State(host): State<RouteHost>,
    headers: HeaderMap,
    Json(write): Json<SkillWrite>,
) -> Result<Json<SkillView>, RouteError> {
    let call = host.call("skills", &headers).await?;
    call.require_page(Access::User)?;
    let normalized = skills::normalize(&write).map_err(bad)?;
    let row = skills::insert(&call, normalized).await.map_err(bad)?;
    Ok(Json(skills::view(&Visible {
        row,
        role: ObjectRole::Owner,
        enabled: true,
    })))
}

async fn update(
    State(host): State<RouteHost>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(write): Json<SkillWrite>,
) -> Result<Json<SkillView>, RouteError> {
    let call = host.call("skills", &headers).await?;
    call.require_page(Access::User)?;
    let entry = row_for(&call, id).await?;
    if !entry.role.can_write() {
        return Err(RouteError::forbidden("this skill is not yours to edit"));
    }
    let normalized = skills::normalize(&write).map_err(bad)?;
    let row = skills::update(&call, &entry.row, normalized)
        .await
        .map_err(bad)?;
    Ok(Json(skills::view(&Visible {
        row,
        role: entry.role,
        enabled: entry.enabled,
    })))
}

async fn remove(
    State(host): State<RouteHost>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, RouteError> {
    let call = host.call("skills", &headers).await?;
    call.require_page(Access::User)?;
    let entry = row_for(&call, id).await?;
    if !entry.role.can_write() {
        return Err(RouteError::forbidden("this skill is not yours to delete"));
    }
    skills::remove(&call, id).await.map_err(bad)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ToggleWrite {
    enabled: bool,
}

async fn toggle(
    State(host): State<RouteHost>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(write): Json<ToggleWrite>,
) -> Result<Json<SkillView>, RouteError> {
    let call = host.call("skills", &headers).await?;
    call.require_page(Access::User)?;
    let entry = row_for(&call, id).await?;
    let enabled = skills::set_enabled(&call, entry.row.id, write.enabled)
        .await
        .map_err(bad)?;
    Ok(Json(skills::view(&Visible {
        row: entry.row,
        role: entry.role,
        enabled,
    })))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VersionView {
    id: Uuid,
    version: i32,
    kind: String,
    name: String,
    trigger: String,
    text: String,
    #[serde(default)]
    files: Vec<SkillFileView>,
    author: Option<String>,
    mine: bool,
    created_at: i64,
    current: bool,
}

async fn history(
    State(host): State<RouteHost>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, RouteError> {
    let call = host.call("skills", &headers).await?;
    call.require_page(Access::User)?;
    let entry = row_for(&call, id).await?;
    let user = call.user.as_ref();
    let users = call.objects.users().await.unwrap_or_default();
    let rows = skill_version::Entity::find()
        .filter(skill_version::Column::SkillId.eq(entry.row.id))
        .order_by_desc(skill_version::Column::Version)
        .all(call.db.conn())
        .await
        .map_err(internal)?;
    let current = rows.first().map(|version| version.version);
    let versions = rows
        .into_iter()
        .map(|version| {
            let mine = version.author_id.is_some() && version.author_id == user.map(|user| user.id);
            let author = version.author_id.map(|author_id| {
                if mine {
                    user.map(|user| user.display_name.clone())
                        .unwrap_or_default()
                } else {
                    users
                        .iter()
                        .find(|user| user.id == author_id)
                        .map(|user| user.display_name.clone())
                        .unwrap_or_else(|| author_id.to_string())
                }
            });
            VersionView {
                id: version.id,
                current: current == Some(version.version),
                version: version.version,
                kind: version.kind,
                name: version.name,
                trigger: version.description,
                text: version.body,
                files: skills::files_view(&version.files),
                author,
                mine,
                created_at: version.created_at.timestamp_millis(),
            }
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "versions": versions,
        "canEdit": entry.role.can_write(),
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RestoreWrite {
    version_id: Uuid,
}

async fn restore(
    State(host): State<RouteHost>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(write): Json<RestoreWrite>,
) -> Result<Json<SkillView>, RouteError> {
    let call = host.call("skills", &headers).await?;
    call.require_page(Access::User)?;
    let entry = row_for(&call, id).await?;
    if !entry.role.can_write() {
        return Err(RouteError::forbidden("this skill is not yours to restore"));
    }
    let version = skill_version::Entity::find_by_id(write.version_id)
        .filter(skill_version::Column::SkillId.eq(entry.row.id))
        .one(call.db.conn())
        .await
        .map_err(internal)?
        .ok_or_else(|| RouteError::not_found("there is no such version"))?;
    let before = skills::Snapshot::of_row(&entry.row);
    if before == skills::Snapshot::of_version(&version) {
        return Ok(Json(skills::view(&entry)));
    }
    let row = skills::restore(&call, &entry.row, &version)
        .await
        .map_err(bad)?;
    Ok(Json(skills::view(&Visible {
        row,
        role: entry.role,
        enabled: entry.enabled,
    })))
}

/// `GET /skills/{name}/files/{*path}`: the current attached file as a static API asset for
/// skills and artifacts. Access follows the skill's object ACL; the personal prompt switch does
/// not matter here.
async fn file(
    State(host): State<RouteHost>,
    headers: HeaderMap,
    Path((name, path)): Path<(String, String)>,
) -> Result<Response, RouteError> {
    let call = host.call("skills", &headers).await?;
    call.require_page(Access::User)?;
    let path =
        skills::validate_file_path(&path).map_err(|_| RouteError::not_found("file not found"))?;
    let rows = skills::visible(&call).await.map_err(internal)?;
    let entry = rows
        .into_iter()
        .find(|entry| entry.row.name == name)
        .ok_or_else(|| RouteError::not_found("file not found"))?;
    let content = entry
        .row
        .files
        .get(&path)
        .and_then(|value| value.as_str())
        .ok_or_else(|| RouteError::not_found("file not found"))?;
    let mime = mime_guess::from_path(&path)
        .first_or_octet_stream()
        .to_string();
    let active = matches!(
        mime.as_str(),
        "text/html" | "application/xhtml+xml" | "image/svg+xml" | "application/xml" | "text/xml"
    ) || path
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .is_some_and(|extension| {
            matches!(extension.as_str(), "html" | "htm" | "xhtml" | "svg" | "xml")
        });
    let content_type = if mime.starts_with("text/") || mime == "application/json" {
        format!("{mime}; charset=utf-8")
    } else {
        mime
    };
    let mut response = content.to_owned().into_response();
    let response_headers = response.headers_mut();
    response_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    response_headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if active {
        response_headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; sandbox"),
        );
    }
    Ok(response)
}

pub fn router() -> Router<RouteHost> {
    Router::new()
        .route("/overview", get(overview))
        .route("/skills", post(create))
        .route("/skills/{id}", put(update).delete(remove))
        .route("/skills/{id}/toggle", post(toggle))
        .route("/skills/{id}/history", get(history))
        .route("/skills/{id}/history/restore", post(restore))
        .route("/skills/{name}/files/{*path}", get(file))
}
