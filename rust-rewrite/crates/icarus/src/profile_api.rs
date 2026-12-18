//! The signed-in person's profile: the settings header and the settings that already
//! work — the avatar and the interface language.

use std::path::PathBuf;

use axum::{
    Json,
    body::Bytes,
    extract::{Extension, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use icarus_core::{Profile, is_locale};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    access,
    api_error::ApiError,
    chat_api::{current_user, safe_image_mime},
    config::is_valid_timezone,
    entity::app_user,
    http::AppState,
    impersonation::{Impersonating, Session},
    repo,
};

/// An avatar is not a conversation asset: it stays small.
const AVATAR_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProfile {
    pub ui_language: Option<String>,
    /// `Some("")` clears the linked Telegram username.
    pub telegram: Option<String>,
    pub bot_language: Option<String>,
    /// An IANA zone; an empty string clears it back to auto/UTC.
    #[serde(default)]
    pub timezone: Option<String>,
}

pub async fn get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(session): Extension<Session>,
) -> Result<Json<Profile>, ApiError> {
    let user = current_user(&state, &headers).await?;
    Ok(Json(profile(
        &user,
        session.impersonating.as_ref(),
        state.config.default_timezone.as_deref(),
    )))
}

/// Save the interface language chosen in the settings.
pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(session): Extension<Session>,
    Json(update): Json<UpdateProfile>,
) -> Result<Json<Profile>, ApiError> {
    let user = access::member(&state, &headers).await?;
    if let Some(language) = update.ui_language.as_deref()
        && !is_locale(language)
    {
        return Err(ApiError::bad_request(
            "the interface language must be ru or en",
        ));
    }
    if let Some(language) = update.bot_language.as_deref()
        && !is_locale(language)
    {
        return Err(ApiError::bad_request("the bot language must be ru or en"));
    }
    if let Some(telegram) = update.telegram.as_deref() {
        let cleaned = telegram.trim().trim_start_matches('@');
        if !cleaned.is_empty()
            && !cleaned
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_')
        {
            return Err(ApiError::bad_request(
                "a Telegram username may contain only letters, digits and underscores",
            ));
        }
    }
    let timezone = match update.timezone.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Some(None)
            } else if !is_valid_timezone(trimmed) {
                return Err(ApiError::bad_request(format!(
                    "`{trimmed}` is not a known time zone"
                )));
            } else {
                Some(Some(trimmed))
            }
        }
        None => None,
    };
    let user = repo::update_profile_fields(
        &state.db,
        user.id,
        update.telegram.as_deref().map(Some),
        update.bot_language.as_deref(),
        update.ui_language.as_deref(),
        timezone,
    )
    .await
    .map_err(|error| match error {
        sea_orm::DbErr::Custom(message) => ApiError::bad_request(message),
        other => ApiError::db(other),
    })?;
    Ok(Json(profile(
        &user,
        session.impersonating.as_ref(),
        state.config.default_timezone.as_deref(),
    )))
}

/// Replace the avatar. The body is the image itself; `Content-Type` names its format.
pub async fn upload_avatar(
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(session): Extension<Session>,
    bytes: Bytes,
) -> Result<Json<Profile>, ApiError> {
    let mime = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    if !safe_image_mime(&mime) {
        return Err(ApiError::bad_request(
            "the avatar must be a png, jpeg, gif, webp or avif image",
        ));
    }
    if bytes.is_empty() {
        return Err(ApiError::bad_request("the avatar is empty"));
    }
    if bytes.len() > AVATAR_LIMIT {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "the avatar is larger than {} MB",
                AVATAR_LIMIT / 1024 / 1024
            ),
        ));
    }

    let user = access::member(&state, &headers).await?;
    let path = avatar_path(&state, user.id);
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(|error| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("avatar directory: {error}"),
            )
        })?;
    }
    tokio::fs::write(&path, &bytes).await.map_err(|error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("saving the avatar: {error}"),
        )
    })?;
    let user = repo::set_user_avatar(&state.db, user.id, Some(&mime))
        .await
        .map_err(ApiError::db)?;
    Ok(Json(profile(
        &user,
        session.impersonating.as_ref(),
        state.config.default_timezone.as_deref(),
    )))
}

/// Serve the avatar. The URL carries a version, so it can be cached for good.
pub async fn avatar(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let user = current_user(&state, &headers).await?;
    let mime = user
        .avatar_mime
        .clone()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "the avatar is not set"))?;
    let bytes = tokio::fs::read(avatar_path(&state, user.id))
        .await
        .map_err(|error| ApiError::new(StatusCode::NOT_FOUND, format!("avatar file: {error}")))?;
    let content_type = HeaderValue::from_str(&mime)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=31536000, immutable"),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        bytes,
    )
        .into_response())
}

pub async fn delete_avatar(
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(session): Extension<Session>,
) -> Result<Json<Profile>, ApiError> {
    let user = access::member(&state, &headers).await?;
    if let Err(error) = tokio::fs::remove_file(avatar_path(&state, user.id)).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("removing the avatar: {error}"),
        ));
    }
    let user = repo::set_user_avatar(&state.db, user.id, None)
        .await
        .map_err(ApiError::db)?;
    Ok(Json(profile(
        &user,
        session.impersonating.as_ref(),
        state.config.default_timezone.as_deref(),
    )))
}

fn profile(
    user: &app_user::Model,
    impersonating: Option<&Impersonating>,
    default_timezone: Option<&str>,
) -> Profile {
    let avatar_url = user.avatar_mime.as_ref().map(|_| {
        let version = user
            .avatar_updated_at
            .map(|ts| ts.timestamp_millis())
            .unwrap_or_default();
        format!("/api/profile/avatar?v={version}")
    });
    let stored_timezone = user
        .timezone
        .as_deref()
        .map(str::trim)
        .filter(|zone| is_valid_timezone(zone));
    let timezone_set = stored_timezone.is_some();
    let timezone = stored_timezone
        .or_else(|| default_timezone.filter(|zone| is_valid_timezone(zone)))
        .unwrap_or("UTC")
        .to_owned();
    Profile {
        id: user.id.to_string(),
        login: user.external_id.clone(),
        display_name: user.display_name.clone(),
        role: user.role.clone(),
        telegram: user.telegram.clone(),
        bot_language: user.bot_language.clone(),
        ui_language: user.ui_language.clone(),
        timezone,
        timezone_set,
        avatar_url,
        impersonating: impersonating.map(|target| icarus_core::Impersonation {
            id: target.id.to_string(),
            login: target.login.clone(),
            display_name: target.display_name.clone(),
        }),
    }
}

fn avatar_path(state: &AppState, user_id: Uuid) -> PathBuf {
    state
        .config
        .data_dir
        .join("avatars")
        .join(user_id.to_string())
}
