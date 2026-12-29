//! Maintenance: the background jobs of every plugin, and the button that starts one.
//!
//! The page is universal: it lists the job types the compiled plugins declare, their read-only
//! schedules and their recent runs. Only an administrator may see or trigger them.

use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use icarus_plugin_host::JobView;
use serde_json::{Value, json};

use crate::{access, api_error::ApiError, http::AppState};

pub async fn jobs(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<JobView>>, ApiError> {
    access::admin(&state, &headers).await?;
    let jobs = state
        .plugins
        .job_views()
        .await
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(Json(jobs))
}

pub async fn trigger(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((plugin, job)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    access::admin(&state, &headers).await?;
    let run = state
        .plugins
        .trigger_job(&plugin, &job)
        .await
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(Json(json!({ "runId": run, "status": "running" })))
}
