//! The installation-wide service settings screen: administration only.

use axum::{Json, extract::State, http::HeaderMap};
use icarus_core::{MAX_PI_MEMORY_MB, MIN_PI_MEMORY_MB, ServiceSettings};
use serde_json::json;

use crate::{access, api_error::ApiError, http::AppState, repo};

pub async fn get(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ServiceSettings>, ApiError> {
    access::admin(&state, &headers).await?;
    Ok(Json(view(&state).await?))
}

pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ServiceSettings>,
) -> Result<Json<ServiceSettings>, ApiError> {
    access::admin(&state, &headers).await?;
    if !(MIN_PI_MEMORY_MB..=MAX_PI_MEMORY_MB).contains(&request.pi_memory_mb) {
        return Err(ApiError::bad_request(format!(
            "memory per pi must be between {MIN_PI_MEMORY_MB} and {MAX_PI_MEMORY_MB} MB"
        )));
    }
    repo::set_setting(
        &state.db,
        repo::PI_MEMORY_MB_KEY,
        json!(request.pi_memory_mb),
    )
    .await
    .map_err(ApiError::db)?;
    Ok(Json(view(&state).await?))
}

async fn view(state: &AppState) -> Result<ServiceSettings, ApiError> {
    let settings = repo::settings(&state.db).await.map_err(ApiError::db)?;
    Ok(ServiceSettings {
        pi_memory_mb: settings.memory_limit_mb.max(0) as u64,
    })
}
