//! The skills page's API: the list, the editor, the delete and the switch.
//!
//! Everything is checked here, not in the page: a hidden control is not a permission. The page
//! only shows what `canEdit` says, and the server refuses the same calls independently.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post, put},
};
use icarus_plugin_api::{Access, Call, GroupRef, RouteError, RouteHost};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    entity::{skill, skill_version},
    skills::{self, AccessView, AccessWrite, SkillView, SkillWrite},
};

fn bad(error: impl std::fmt::Display) -> RouteError {
    RouteError::new(StatusCode::BAD_REQUEST, error.to_string())
}

fn internal(error: impl std::fmt::Display) -> RouteError {
    RouteError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
}

async fn groups_of(call: &Call) -> Result<Vec<GroupRef>, RouteError> {
    Ok(call.objects.groups().await?)
}

async fn row_for(call: &Call, id: Uuid) -> Result<(skill::Model, Vec<GroupRef>), RouteError> {
    let (rows, groups) = skills::visible_skills(call).await.map_err(internal)?;
    let row = rows
        .into_iter()
        .find(|row| row.id == id)
        .ok_or_else(|| RouteError::not_found("there is no such skill"))?;
    Ok((row, groups))
}

fn requests_system(access: &AccessWrite) -> bool {
    if access.kind.trim() == skills::OFF {
        return access
            .resume
            .as_ref()
            .is_some_and(|resume| resume.kind.trim() == skills::SYSTEM);
    }
    access.kind.trim() == skills::SYSTEM
}

async fn overview(
    State(host): State<RouteHost>,
    headers: HeaderMap,
) -> Result<Json<Value>, RouteError> {
    let call = host.call("skills", &headers).await?;
    call.require_page(Access::User)?;
    let groups = groups_of(&call)
        .await?
        .into_iter()
        .map(|group| json!({ "id": group.id, "name": group.name }))
        .collect::<Vec<_>>();
    let skills = skills::views(&call).await.map_err(bad)?;
    Ok(Json(json!({
        "skills": skills,
        "groups": groups,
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
    if requests_system(&write.access) && call.access < Access::Admin {
        return Err(RouteError::forbidden(
            "only an administrator shares a skill with the whole service",
        ));
    }
    let groups = groups_of(&call).await?;
    let normalized = skills::normalize(&call, &write, &groups, None).map_err(bad)?;
    let row = skills::insert(&call, normalized).await.map_err(bad)?;
    let user = call.user_id().map_err(bad)?;
    let ids: Vec<Uuid> = groups.iter().map(|group| group.id).collect();
    Ok(Json(skills::view(&row, user, &ids, call.access)))
}

async fn update(
    State(host): State<RouteHost>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(write): Json<SkillWrite>,
) -> Result<Json<SkillView>, RouteError> {
    let call = host.call("skills", &headers).await?;
    call.require_page(Access::User)?;
    let (row, groups) = row_for(&call, id).await?;
    let user = call.user_id().map_err(bad)?;
    let ids: Vec<Uuid> = groups.iter().map(|group| group.id).collect();
    if !skills::may_edit(&row, user, &ids, call.access) {
        return Err(RouteError::forbidden("this skill is not yours to edit"));
    }
    if requests_system(&write.access) && call.access < Access::Admin {
        return Err(RouteError::forbidden(
            "only an administrator shares a skill with the whole service",
        ));
    }
    let normalized = skills::normalize(&call, &write, &groups, Some(&row)).map_err(bad)?;
    let row = skills::update(&call, &row, normalized).await.map_err(bad)?;
    Ok(Json(skills::view(&row, user, &ids, call.access)))
}

async fn remove(
    State(host): State<RouteHost>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, RouteError> {
    let call = host.call("skills", &headers).await?;
    call.require_page(Access::User)?;
    let (row, groups) = row_for(&call, id).await?;
    let user = call.user_id().map_err(bad)?;
    let ids: Vec<Uuid> = groups.iter().map(|group| group.id).collect();
    if !skills::may_edit(&row, user, &ids, call.access) {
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
    let (row, groups) = row_for(&call, id).await?;
    let user = call.user_id().map_err(bad)?;
    let ids: Vec<Uuid> = groups.iter().map(|group| group.id).collect();
    if !skills::may_edit(&row, user, &ids, call.access) {
        return Err(RouteError::forbidden("this skill is not yours to switch"));
    }
    let row = skills::set_enabled(&call, &row, write.enabled)
        .await
        .map_err(bad)?;
    Ok(Json(skills::view(&row, user, &ids, call.access)))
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
    access: AccessView,
    enabled: bool,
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
    let (row, groups) = row_for(&call, id).await?;
    let user = call.user.as_ref();
    let users = call.objects.users().await.unwrap_or_default();
    let rows = skill_version::Entity::find()
        .filter(skill_version::Column::SkillId.eq(row.id))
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
                access: skills::access_view(
                    &version.target_kind,
                    version.target_id,
                    row.owner_id,
                    version.enabled,
                ),
                enabled: version.enabled,
                author,
                mine,
                created_at: version.created_at.timestamp_millis(),
            }
        })
        .collect::<Vec<_>>();
    let user_id = call.user_id().map_err(bad)?;
    let ids: Vec<Uuid> = groups.iter().map(|group| group.id).collect();
    Ok(Json(json!({
        "versions": versions,
        "canEdit": skills::may_edit(&row, user_id, &ids, call.access),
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
    let (row, groups) = row_for(&call, id).await?;
    let user = call.user_id().map_err(bad)?;
    let ids: Vec<Uuid> = groups.iter().map(|group| group.id).collect();
    if !skills::may_edit(&row, user, &ids, call.access) {
        return Err(RouteError::forbidden("this skill is not yours to restore"));
    }
    let version = skill_version::Entity::find_by_id(write.version_id)
        .filter(skill_version::Column::SkillId.eq(row.id))
        .one(call.db.conn())
        .await
        .map_err(internal)?
        .ok_or_else(|| RouteError::not_found("there is no such version"))?;
    let before = skills::Snapshot::of_row(&row);
    if before == skills::Snapshot::of_version(&version) {
        return Ok(Json(skills::view(&row, user, &ids, call.access)));
    }
    let row = skills::restore(&call, &row, &version, &groups)
        .await
        .map_err(bad)?;
    Ok(Json(skills::view(&row, user, &ids, call.access)))
}

pub fn router() -> Router<RouteHost> {
    Router::new()
        .route("/overview", get(overview))
        .route("/skills", post(create))
        .route("/skills/{id}", put(update).delete(remove))
        .route("/skills/{id}/toggle", post(toggle))
        .route("/skills/{id}/history", get(history))
        .route("/skills/{id}/history/restore", post(restore))
}
