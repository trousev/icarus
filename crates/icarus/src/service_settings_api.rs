//! The installation-wide service settings screen: administration only.

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use icarus_core::{
    BindMount, MAX_PI_IDLE_TIMEOUT_SECONDS, MAX_PI_MAX_INSTANCES, MAX_PI_MAX_PER_USER,
    MAX_PI_MEMORY_MB, MAX_PI_WATCHDOG_INTERVAL_SECONDS, MIN_PI_IDLE_TIMEOUT_SECONDS,
    MIN_PI_MAX_INSTANCES, MIN_PI_MAX_PER_USER, MIN_PI_MEMORY_MB, MIN_PI_WATCHDOG_INTERVAL_SECONDS,
    ServiceSettings, ServiceSettingsUpdate, TelegramSettings, normalize_mount_path,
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

    let checks = [
        (
            request.pi_memory_mb,
            "memory per pi",
            MIN_PI_MEMORY_MB,
            MAX_PI_MEMORY_MB,
            "MB",
        ),
        (
            request.max_instances,
            "maximum instances",
            MIN_PI_MAX_INSTANCES,
            MAX_PI_MAX_INSTANCES,
            "",
        ),
        (
            request.max_per_user,
            "maximum instances per user",
            MIN_PI_MAX_PER_USER,
            MAX_PI_MAX_PER_USER,
            "",
        ),
        (
            request.idle_timeout_seconds,
            "idle timeout",
            MIN_PI_IDLE_TIMEOUT_SECONDS,
            MAX_PI_IDLE_TIMEOUT_SECONDS,
            " seconds",
        ),
        (
            request.watchdog_interval_seconds,
            "watchdog interval",
            MIN_PI_WATCHDOG_INTERVAL_SECONDS,
            MAX_PI_WATCHDOG_INTERVAL_SECONDS,
            " seconds",
        ),
    ];
    for (value, name, min, max, unit) in checks {
        if let Some(value) = value
            && !(min..=max).contains(&value)
        {
            return Err(ApiError::bad_request(format!(
                "{name} must be between {min} and {max}{unit}"
            )));
        }
    }

    let mounts = match request.mounts {
        Some(mounts) => Some(validate_mounts(mounts)?),
        None => None,
    };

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

    let stored = [
        (
            repo::PI_MEMORY_MB_KEY,
            request.pi_memory_mb.map(|value| json!(value)),
        ),
        (
            repo::MAX_INSTANCES_KEY,
            request.max_instances.map(|value| json!(value)),
        ),
        (
            repo::MAX_PER_USER_KEY,
            request.max_per_user.map(|value| json!(value)),
        ),
        (
            repo::IDLE_TIMEOUT_KEY,
            request.idle_timeout_seconds.map(|value| json!(value)),
        ),
        (
            repo::WATCHDOG_INTERVAL_KEY,
            request.watchdog_interval_seconds.map(|value| json!(value)),
        ),
        (repo::MOUNTS_KEY, mounts.map(|mounts| json!(mounts))),
    ];
    let stored: Vec<(&'static str, serde_json::Value)> = stored
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key, value)))
        .collect();
    repo::set_settings(&state.db, stored)
        .await
        .map_err(ApiError::db)?;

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
        max_instances: settings.max_instances.max(0) as u64,
        max_per_user: settings.max_per_user.max(0) as u64,
        idle_timeout_seconds: settings.idle_timeout.as_secs(),
        watchdog_interval_seconds: settings.watchdog_interval.as_secs(),
        mounts: settings.mounts,
        telegram: TelegramSettings {
            configured: token_hint.is_some(),
            token_hint,
            bot_id: status.bot_id,
            bot_username: status.bot_username,
            error: status.error,
        },
    })
}

/// Check every mount before storing any of them: the list is replaced as a whole.
fn validate_mounts(mounts: Vec<BindMount>) -> Result<Vec<BindMount>, ApiError> {
    let mut checked = Vec::with_capacity(mounts.len());
    let mut container_paths = std::collections::HashSet::new();
    for (index, mount) in mounts.into_iter().enumerate() {
        let number = index + 1;
        let host_path = check_mount_path("host", number, &mount.host_path)?;
        let container_path = check_mount_path("container", number, &mount.container_path)?;
        if container_path == "/" {
            return Err(ApiError::bad_request(format!(
                "mount {number}: the container path cannot be the root directory"
            )));
        }
        const RESERVED: [&str; 6] = [
            "/workspace",
            "/sessions",
            "/agent",
            "/tmp",
            "/home/node",
            "/opt/icarus",
        ];
        if let Some(reserved) = RESERVED.iter().find(|reserved| {
            container_path == **reserved || container_path.starts_with(&format!("{reserved}/"))
        }) {
            return Err(ApiError::bad_request(format!(
                "mount {number}: {reserved} is reserved by the service"
            )));
        }
        if !container_paths.insert(container_path.clone()) {
            return Err(ApiError::bad_request(format!(
                "mount {number}: container path {container_path} is used twice"
            )));
        }
        checked.push(BindMount {
            host_path,
            container_path,
            read_only: mount.read_only,
        });
    }
    Ok(checked)
}

fn check_mount_path(kind: &str, number: usize, raw: &str) -> Result<String, ApiError> {
    let path = raw.trim();
    if path.is_empty() {
        return Err(ApiError::bad_request(format!(
            "mount {number}: the {kind} path is empty"
        )));
    }
    if !path.starts_with('/') {
        return Err(ApiError::bad_request(format!(
            "mount {number}: the {kind} path must be absolute, not {path}"
        )));
    }
    if path.contains([':', '\0', '\n', '\r']) {
        return Err(ApiError::bad_request(format!(
            "mount {number}: the {kind} path contains unsupported characters"
        )));
    }
    normalize_mount_path(path).ok_or_else(|| {
        ApiError::bad_request(format!(
            "mount {number}: the {kind} path climbs above the root"
        ))
    })
}
