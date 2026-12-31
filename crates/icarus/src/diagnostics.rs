//! Admin diagnostics: the detailed, machine-readable state behind the "Service status" screen.
//!
//! The public `/api/health` stays fast and data-free; this endpoint is admin-only and probes
//! Docker, the pi image, the database rows and the live sessions.

use axum::{Json, extract::State, http::HeaderMap};
use chrono::Utc;
use icarus_core::{
    CheckStatus, Discrepancy, ImageStatus, PiLimits, PiStatus, ServiceStatus, UserStatus,
};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

use crate::{
    access,
    api_error::ApiError,
    entity::pi_instance,
    http::AppState,
    repo::{self, Settings},
};

/// The source revision compiled into this build; empty when the checkout had no git metadata.
pub fn revision() -> Option<String> {
    let revision = env!("ICARUS_REVISION");
    (!revision.is_empty()).then(|| revision.to_owned())
}

pub async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ServiceStatus>, ApiError> {
    access::admin(&state, &headers).await?;
    Ok(Json(build(&state).await?))
}

async fn build(state: &AppState) -> Result<ServiceStatus, ApiError> {
    let db_check = match state.db.ping().await {
        Ok(()) => CheckStatus {
            ok: true,
            error: None,
        },
        Err(error) => {
            tracing::warn!(error = %error, "diagnostics: database ping");
            CheckStatus {
                ok: false,
                error: Some("database is unavailable".to_owned()),
            }
        }
    };
    let db_ok = db_check.ok;

    let settings = if db_ok {
        repo::settings(&state.db).await.map_err(ApiError::db)?
    } else {
        Settings {
            max_instances: 0,
            max_per_user: 0,
            idle_timeout: std::time::Duration::ZERO,
            watchdog_interval: std::time::Duration::ZERO,
            memory_limit_mb: 0,
            mounts: Vec::new(),
        }
    };
    let (open, users) = if db_ok {
        (
            repo::running_instances(&state.db)
                .await
                .map_err(ApiError::db)?,
            repo::list_users(&state.db).await.map_err(ApiError::db)?,
        )
    } else {
        (Vec::new(), Vec::new())
    };
    let live = state.pi.live_sessions().await;

    let (docker, containers, discrepancies) = match state.pi.list_containers().await {
        Ok(containers) => {
            let discrepancies = compare(&open, &live, &containers);
            (
                CheckStatus {
                    ok: true,
                    error: None,
                },
                containers,
                discrepancies,
            )
        }
        Err(error) => {
            tracing::warn!(error = %error, "diagnostics: docker containers");
            (
                CheckStatus {
                    ok: false,
                    error: Some(format!("{error:#}")),
                },
                Vec::new(),
                Vec::new(),
            )
        }
    };
    let image = match state.pi.image_available().await {
        Ok(()) => ImageStatus {
            name: state.pi.image_name().to_owned(),
            available: true,
            error: None,
        },
        Err(error) => ImageStatus {
            name: state.pi.image_name().to_owned(),
            available: false,
            error: Some(format!("{error:#}")),
        },
    };

    let mut active_by_user: HashMap<Uuid, usize> = HashMap::new();
    for instance in &open {
        *active_by_user.entry(instance.user_id).or_default() += 1;
    }
    let mut users: Vec<UserStatus> = users
        .into_iter()
        .map(|user| {
            let role = access::level(&user).role().to_owned();
            UserStatus {
                active_instances: active_by_user.get(&user.id).copied().unwrap_or(0),
                id: user.id.to_string(),
                login: user.external_id,
                display_name: user.display_name,
                role,
            }
        })
        .collect();
    users.sort_by(|left, right| {
        right
            .active_instances
            .cmp(&left.active_instances)
            .then_with(|| left.login.cmp(&right.login))
    });

    let watchdog = state.pi.watchdog_status();
    let startup = state.pi.startup_status();
    let ok = db_check.ok
        && docker.ok
        && image.available
        && startup.ok.unwrap_or(true)
        && watchdog.last_ok.unwrap_or(true)
        && discrepancies.is_empty();

    let started_at = state.pi.started_at();
    Ok(ServiceStatus {
        ok,
        version: env!("ICARUS_VERSION").to_owned(),
        revision: revision(),
        started_at: started_at.to_rfc3339(),
        uptime_seconds: (Utc::now() - started_at).num_seconds().max(0) as u64,
        db: db_check,
        docker,
        image,
        pi: PiStatus {
            active_sessions: live.len(),
            open_instances: open.len(),
            running_containers: containers
                .iter()
                .filter(|container| container.running)
                .count(),
            limits: PiLimits {
                max_instances: settings.max_instances,
                max_per_user: settings.max_per_user,
                idle_timeout_seconds: settings.idle_timeout.as_secs(),
                watchdog_interval_seconds: settings.watchdog_interval.as_secs(),
            },
        },
        watchdog,
        startup,
        users,
        discrepancies,
    })
}

/// Compare the database's open rows, the live sessions and Docker's container list.
///
/// In the per-chat model a missing container is normal for a chat without an open row; only an
/// open row without a running container (`missing`), an open row whose running container has no
/// live session (`stale`), and a container without any open row (`orphaned`) are discrepancies.
fn compare(
    open: &[pi_instance::Model],
    live: &[(Uuid, String)],
    containers: &[crate::container::ContainerInfo],
) -> Vec<Discrepancy> {
    let live_by_chat: HashMap<Uuid, &str> = live
        .iter()
        .map(|(chat_id, name)| (*chat_id, name.as_str()))
        .collect();
    let container_by_name: HashMap<&str, &crate::container::ContainerInfo> = containers
        .iter()
        .map(|container| (container.name.as_str(), container))
        .collect();
    let open_names: HashSet<&str> = open
        .iter()
        .map(|instance| instance.container_name.as_str())
        .collect();

    let mut discrepancies = Vec::new();
    for instance in open {
        match container_by_name.get(instance.container_name.as_str()) {
            Some(container) if container.running => {
                if live_by_chat.get(&instance.chat_id).copied()
                    != Some(instance.container_name.as_str())
                {
                    discrepancies.push(Discrepancy {
                        kind: "stale".to_owned(),
                        container: instance.container_name.clone(),
                        chat_id: Some(instance.chat_id.to_string()),
                    });
                }
            }
            _ => discrepancies.push(Discrepancy {
                kind: "missing".to_owned(),
                container: instance.container_name.clone(),
                chat_id: Some(instance.chat_id.to_string()),
            }),
        }
    }
    for container in containers {
        if !open_names.contains(container.name.as_str()) {
            discrepancies.push(Discrepancy {
                kind: "orphaned".to_owned(),
                container: container.name.clone(),
                chat_id: None,
            });
        }
    }
    discrepancies
}
