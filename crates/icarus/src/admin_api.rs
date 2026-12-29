//! Users and groups: the admin panel's list of people and the groups they belong to.
//!
//! People appear here after the SSO proxy signs them in: the service stores everyone it sees.
//! Groups are installation-wide; AI features will attach to them later.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use icarus_core::{GroupSummary, UserSummary};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    access::{self, Access},
    api_error::ApiError,
    entity::{app_group, app_user},
    http::AppState,
    repo,
};

/// The body of "create group" and "rename group".
#[derive(Deserialize)]
pub struct NameRequest {
    name: String,
}

pub async fn users(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<UserSummary>>, ApiError> {
    access::member(&state, &headers).await?;
    let users = repo::list_users(&state.db).await.map_err(ApiError::db)?;
    Ok(Json(users.iter().map(user_view).collect()))
}

pub async fn groups(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<GroupSummary>>, ApiError> {
    access::member(&state, &headers).await?;
    let groups = repo::list_groups(&state.db).await.map_err(ApiError::db)?;
    Ok(Json(
        groups
            .iter()
            .map(|(group, members)| group_view(group, members))
            .collect(),
    ))
}

pub async fn create_group(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<NameRequest>,
) -> Result<(StatusCode, Json<GroupSummary>), ApiError> {
    access::admin(&state, &headers).await?;
    let name = clean_name(&request.name)?;
    let group = repo::create_group(&state.db, name)
        .await
        .map_err(ApiError::db)?;
    Ok((StatusCode::CREATED, Json(group_view(&group, &[]))))
}

pub async fn rename_group(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(request): Json<NameRequest>,
) -> Result<Json<GroupSummary>, ApiError> {
    access::admin(&state, &headers).await?;
    let name = clean_name(&request.name)?;
    group_or_404(&state, id).await?;
    let group = repo::rename_group(&state.db, id, name)
        .await
        .map_err(ApiError::db)?;
    let members = repo::group_members(&state.db, id)
        .await
        .map_err(ApiError::db)?;
    Ok(Json(group_view(&group, &members)))
}

pub async fn delete_group(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    access::admin(&state, &headers).await?;
    group_or_404(&state, id).await?;
    let members = repo::group_members(&state.db, id)
        .await
        .map_err(ApiError::db)?;
    repo::delete_group(&state.db, id)
        .await
        .map_err(ApiError::db)?;
    for member in members {
        crate::panel_events::emit_resync(&state.panel, member.id);
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn add_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((group_id, user_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    access::admin(&state, &headers).await?;
    group_or_404(&state, group_id).await?;
    user_or_404(&state, user_id).await?;
    repo::add_group_member(&state.db, group_id, user_id)
        .await
        .map_err(ApiError::db)?;
    crate::panel_events::emit_resync(&state.panel, user_id);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((group_id, user_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    access::admin(&state, &headers).await?;
    group_or_404(&state, group_id).await?;
    user_or_404(&state, user_id).await?;
    repo::remove_group_member(&state.db, group_id, user_id)
        .await
        .map_err(ApiError::db)?;
    crate::panel_events::emit_resync(&state.panel, user_id);
    Ok(StatusCode::NO_CONTENT)
}

/// The body of "change access level".
#[derive(Deserialize)]
pub struct RoleRequest {
    role: String,
}

pub async fn update_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(request): Json<RoleRequest>,
) -> Result<Json<UserSummary>, ApiError> {
    access::admin(&state, &headers).await?;
    let role = Access::parse(request.role.trim())
        .ok_or_else(|| ApiError::bad_request("unknown access level"))?;
    user_or_404(&state, id).await?;
    let user = repo::set_user_role(&state.db, id, role.role())
        .await
        .map_err(ApiError::db)?;
    Ok(Json(user_view(&user)))
}

fn clean_name(name: &str) -> Result<&str, ApiError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("empty group name"));
    }
    Ok(name)
}

async fn group_or_404(state: &AppState, id: Uuid) -> Result<app_group::Model, ApiError> {
    repo::find_group(&state.db, id)
        .await
        .map_err(ApiError::db)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "group not found"))
}

async fn user_or_404(state: &AppState, id: Uuid) -> Result<app_user::Model, ApiError> {
    repo::find_user(&state.db, id)
        .await
        .map_err(ApiError::db)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "user not found"))
}

fn user_view(user: &app_user::Model) -> UserSummary {
    UserSummary {
        id: user.id.to_string(),
        external_id: user.external_id.clone(),
        display_name: user.display_name.clone(),
        role: user.role.clone(),
    }
}

fn group_view(group: &app_group::Model, members: &[app_user::Model]) -> GroupSummary {
    GroupSummary {
        id: group.id.to_string(),
        name: group.name.clone(),
        member_ids: members.iter().map(|user| user.id.to_string()).collect(),
    }
}
