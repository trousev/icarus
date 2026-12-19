//! The installation-wide service settings screen: administration only.

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use icarus_core::{
    MAX_PI_MEMORY_MB, MIN_PI_MEMORY_MB, ServiceSettings, ServiceSettingsUpdate, TelegramSettings,
};
use serde_json::json;

use crate::{
    access,
    api_error::ApiError,
    http::AppState,
    keys::{Feature, Owner},
    repo,
    telegram::{self, TOKEN_OBJECT, TokenChange},
};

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
    Json(request): Json<ServiceSettingsUpdate>,
) -> Result<Json<ServiceSettings>, ApiError> {
    let user = access::admin(&state, &headers).await?;

    if let Some(pi_memory_mb) = request.pi_memory_mb
        && !(MIN_PI_MEMORY_MB..=MAX_PI_MEMORY_MB).contains(&pi_memory_mb)
    {
        return Err(ApiError::bad_request(format!(
            "memory per pi must be between {MIN_PI_MEMORY_MB} and {MAX_PI_MEMORY_MB} MB"
        )));
    }

    if request.clear_telegram_token && request.telegram_token.is_some() {
        return Err(ApiError::bad_request(
            "choose either a new Telegram token or removing the saved one",
        ));
    }
    let token = match request.telegram_token {
        Some(raw) => {
            let token = raw.trim().to_owned();
            if token.is_empty() || token.chars().any(char::is_whitespace) {
                return Err(ApiError::bad_request(
                    "enter a single Telegram bot token without spaces",
                ));
            }
            Some(token)
        }
        None => None,
    };

    // Validate before touching the stored token: a refused token leaves the working bot alone.
    let identity = match token.as_deref() {
        Some(token) => match telegram::check_token(&state.config.telegram_api_base, token).await {
            Ok(identity) => Some(identity),
            Err(error) if matches!(error.code, 401 | 404) => {
                return Err(ApiError::bad_request(format!(
                    "Telegram refused the token: {}",
                    error.description
                )));
            }
            Err(error) => {
                return Err(ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    format!(
                        "Could not check the token with Telegram: {}",
                        error.description
                    ),
                ));
            }
        },
        None => None,
    };

    if let Some(pi_memory_mb) = request.pi_memory_mb {
        repo::set_setting(&state.db, repo::PI_MEMORY_MB_KEY, json!(pi_memory_mb))
            .await
            .map_err(ApiError::db)?;
    }

    if let Some(token) = token {
        state
            .telegram
            .apply(state.clone(), user, TokenChange::Set { token, identity })
            .await?;
    } else if request.clear_telegram_token {
        state
            .telegram
            .apply(state.clone(), user, TokenChange::Clear)
            .await?;
    }

    Ok(Json(view(&state).await?))
}

async fn view(state: &AppState) -> Result<ServiceSettings, ApiError> {
    let settings = repo::settings(&state.db).await.map_err(ApiError::db)?;
    let hints = state
        .keys
        .hints(Feature::Telegram, Owner::System)
        .await
        .map_err(ApiError::from)?;
    let token_hint = hints.get(TOKEN_OBJECT).cloned();
    let status = state.telegram.status().await;
    Ok(ServiceSettings {
        pi_memory_mb: settings.memory_limit_mb.max(0) as u64,
        telegram: TelegramSettings {
            configured: token_hint.is_some(),
            token_hint,
            bot_id: status.bot_id,
            bot_username: status.bot_username,
            error: status.error,
        },
    })
}
