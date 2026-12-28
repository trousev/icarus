//! Generic object access management: `/api/access/{kind}/{id}` and its grant endpoints.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use icarus_core::{AccessGrantInput, GeneralAccessInput, ObjectAccess, SubjectKind};
use uuid::Uuid;

use crate::{
    access,
    api_error::ApiError,
    http::AppState,
    panel_events,
    permissions::{self, PermissionError},
};

fn map_error(error: PermissionError) -> ApiError {
    match error {
        PermissionError::NotFound(what) => ApiError::not_found(format!("{what} not found")),
        PermissionError::Forbidden(message) => ApiError::forbidden(message),
        PermissionError::BadRequest(message) => ApiError::bad_request(message),
        PermissionError::Db(error) => {
            tracing::error!(error = %error, "object access");
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("database error: {error}"),
            )
        }
    }
}

fn clean_kind(kind: &str) -> Result<String, ApiError> {
    let kind = kind.trim();
    if kind.is_empty()
        || !kind
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err(ApiError::bad_request("unknown object kind"));
    }
    Ok(kind.to_owned())
}

fn parse_id(value: Option<&str>) -> Result<Uuid, ApiError> {
    value
        .ok_or_else(|| ApiError::bad_request("a subject id is required"))?
        .parse()
        .map_err(|_| ApiError::bad_request("invalid subject id"))
}

fn grant_subject(input: &AccessGrantInput) -> Result<Option<Uuid>, ApiError> {
    match input.subject_kind {
        SubjectKind::User | SubjectKind::Group => parse_id(input.subject_id.as_deref()).map(Some),
        SubjectKind::Registered | SubjectKind::Anonymous => Ok(None),
    }
}

pub async fn get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((kind, id)): Path<(String, Uuid)>,
) -> Result<Json<ObjectAccess>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let kind = clean_kind(&kind)?;
    let view = permissions::access_view(&state.db, &kind, id, user.id)
        .await
        .map_err(map_error)?;
    Ok(Json(view))
}

pub async fn grant(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((kind, id)): Path<(String, Uuid)>,
    Json(input): Json<AccessGrantInput>,
) -> Result<Json<ObjectAccess>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let kind = clean_kind(&kind)?;
    let subject_id = grant_subject(&input)?;
    let before = panel_events::current_audience(&state.db, &kind, id)
        .await
        .map_err(ApiError::db)?;
    permissions::grant(
        &state.db,
        &kind,
        id,
        input.subject_kind,
        subject_id,
        input.role,
        user.id,
    )
    .await
    .map_err(map_error)?;
    panel_events::announce_audience_change(&state.db, &state.panel, &kind, id, before).await;
    let view = permissions::access_view(&state.db, &kind, id, user.id)
        .await
        .map_err(map_error)?;
    Ok(Json(view))
}

pub async fn revoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((kind, id, subject_kind, subject_id)): Path<(String, Uuid, String, String)>,
) -> Result<Json<ObjectAccess>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let kind = clean_kind(&kind)?;
    let subject_kind = SubjectKind::parse(&subject_kind)
        .ok_or_else(|| ApiError::bad_request("unknown subject kind"))?;
    let subject_id = match subject_kind {
        SubjectKind::User | SubjectKind::Group => Some(parse_id(Some(&subject_id))?),
        SubjectKind::Registered | SubjectKind::Anonymous => None,
    };
    let before = panel_events::current_audience(&state.db, &kind, id)
        .await
        .map_err(ApiError::db)?;
    permissions::revoke(&state.db, &kind, id, subject_kind, subject_id, user.id)
        .await
        .map_err(map_error)?;
    panel_events::announce_audience_change(&state.db, &state.panel, &kind, id, before).await;
    let view = permissions::access_view(&state.db, &kind, id, user.id)
        .await
        .map_err(map_error)?;
    Ok(Json(view))
}

pub async fn set_general(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((kind, id)): Path<(String, Uuid)>,
    Json(input): Json<GeneralAccessInput>,
) -> Result<Json<ObjectAccess>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let kind = clean_kind(&kind)?;
    let before = panel_events::current_audience(&state.db, &kind, id)
        .await
        .map_err(ApiError::db)?;
    permissions::set_general(&state.db, &kind, id, input.scope, input.role, user.id)
        .await
        .map_err(map_error)?;
    panel_events::announce_audience_change(&state.db, &state.panel, &kind, id, before).await;
    let view = permissions::access_view(&state.db, &kind, id, user.id)
        .await
        .map_err(map_error)?;
    Ok(Json(view))
}
