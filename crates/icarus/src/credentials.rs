//! Secure credential requests waiting for the signed-in person to type one value in the panel.
//!
//! A plugin tool holds its turn while a prompt is pending. The panel polls for the chat's
//! pending prompt, submits the value straight into the broker, and the value never enters the
//! chat history or a model-facing log line.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use icarus_plugin_api::{CredentialKind, CredentialOutcome, CredentialRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::{access, api_error::ApiError, http::AppState};

const PENDING_TTL: Duration = Duration::from_secs(10 * 60);

struct Pending {
    id: Uuid,
    chat_id: Uuid,
    user_id: Uuid,
    service: String,
    kind: CredentialKind,
    sender: oneshot::Sender<CredentialOutcome>,
    created: Instant,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingView {
    pub id: Uuid,
    pub service: String,
    pub kind: CredentialKind,
}

#[derive(Default)]
pub struct CredentialBroker {
    pending: Mutex<HashMap<Uuid, Pending>>,
}

impl CredentialBroker {
    pub fn new() -> Self {
        Self::default()
    }

    fn prune(&self, map: &mut HashMap<Uuid, Pending>, now: Instant) {
        map.retain(|_, pending| now.duration_since(pending.created) < PENDING_TTL);
    }

    /// Create a waiting request. A previous pending prompt of the same chat is cancelled: one
    /// turn has one active credential request.
    pub fn begin(
        &self,
        chat_id: Uuid,
        user_id: Uuid,
        request: CredentialRequest,
    ) -> (Uuid, oneshot::Receiver<CredentialOutcome>) {
        let now = Instant::now();
        let mut map = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.prune(&mut map, now);
        let old: Vec<Uuid> = map
            .iter()
            .filter(|(_, pending)| pending.chat_id == chat_id && pending.user_id == user_id)
            .map(|(id, _)| *id)
            .collect();
        for id in old {
            if let Some(pending) = map.remove(&id) {
                let _ = pending.sender.send(CredentialOutcome::Cancelled);
            }
        }
        let id = Uuid::new_v4();
        let (sender, receiver) = oneshot::channel();
        map.insert(
            id,
            Pending {
                id,
                chat_id,
                user_id,
                service: request.service,
                kind: request.kind,
                sender,
                created: now,
            },
        );
        (id, receiver)
    }

    pub fn pending(&self, chat_id: Uuid, user_id: Uuid) -> Option<PendingView> {
        let now = Instant::now();
        let mut map = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.prune(&mut map, now);
        map.values()
            .filter(|pending| pending.chat_id == chat_id && pending.user_id == user_id)
            .max_by_key(|pending| pending.created)
            .map(|pending| PendingView {
                id: pending.id,
                service: pending.service.clone(),
                kind: pending.kind,
            })
    }

    pub fn submit(&self, id: Uuid, user_id: Uuid, value: String) -> Result<(), String> {
        let pending = self.take(id, user_id)?;
        pending
            .sender
            .send(CredentialOutcome::Provided(value))
            .map_err(|_| "this request is no longer waiting".to_owned())
    }

    pub fn cancel(&self, id: Uuid, user_id: Uuid) -> Result<(), String> {
        let pending = self.take(id, user_id)?;
        let _ = pending.sender.send(CredentialOutcome::Cancelled);
        Ok(())
    }

    fn take(&self, id: Uuid, user_id: Uuid) -> Result<Pending, String> {
        let now = Instant::now();
        let mut map = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.prune(&mut map, now);
        match map.get(&id) {
            Some(pending) if pending.user_id == user_id => map
                .remove(&id)
                .ok_or_else(|| "this request is no longer waiting".to_owned()),
            _ => Err("this request is no longer waiting".to_owned()),
        }
    }
}

#[derive(Deserialize)]
pub struct PendingQuery {
    chat: Uuid,
}

pub async fn pending(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PendingQuery>,
) -> Result<Json<Option<PendingView>>, ApiError> {
    let user = access::member(&state, &headers).await?;
    Ok(Json(state.credentials.pending(query.chat, user.id)))
}

#[derive(Deserialize)]
pub struct SubmitRequest {
    id: Uuid,
    value: String,
}

pub async fn submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SubmitRequest>,
) -> Result<Json<Value>, ApiError> {
    let user = access::member(&state, &headers).await?;
    state
        .credentials
        .submit(request.id, user.id, request.value)
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct CancelRequest {
    id: Uuid,
}

pub async fn cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CancelRequest>,
) -> Result<Json<Value>, ApiError> {
    let user = access::member(&state, &headers).await?;
    state
        .credentials
        .cancel(request.id, user.id)
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({"ok": true})))
}
