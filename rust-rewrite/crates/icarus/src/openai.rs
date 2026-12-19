//! OpenAI-compatible entry: `/v1/chat/completions` (stream and non-stream) and `/v1/models`.
//!
//! A conversation is identified only by the `x-icarus-conversation-id` header. Of `messages`
//! only the last user message is taken: the history lives in pi, not in the request.

use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use icarus_core::ObjectRole;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tokio_stream::{StreamExt, wrappers::UnboundedReceiverStream};
use uuid::Uuid;

use crate::{
    access::{self, Access},
    channel,
    entity::{app_user, chat},
    http::AppState,
    permissions::{self, Viewer},
    pi::{self, LiveEvent, TurnEvent},
    repo,
};

const CONVERSATION_HEADER: &str = "x-icarus-conversation-id";
const PRIVATE_HEADER: &str = "x-icarus-private";
const TITLE_LIMIT: usize = 120;

#[derive(Deserialize)]
pub struct CompletionRequest {
    #[serde(default)]
    messages: Vec<Value>,
    #[serde(default)]
    stream: bool,
    model: Option<String>,
}

pub async fn chat_completions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CompletionRequest>,
) -> Result<Response, ApiError> {
    authorize(&state, &headers)?;
    let caller = caller(&state, &headers).await?;
    let prompt = last_user_message(&request.messages).ok_or_else(ApiError::missing_user_message)?;
    let chat = resolve_chat(&state, &headers, &prompt, caller.as_ref()).await?;
    let model = match request.model.clone() {
        Some(model) => model,
        None => repo::model_role(&state.db, repo::MAIN_ROLE)
            .await
            .map_err(ApiError::db)?
            .map(|role| role.model)
            .unwrap_or_default(),
    };
    let chat_id = chat.id;
    let run = channel::start_turn(
        &state,
        channel::TurnRequest {
            chat,
            channel: channel::API,
            text: prompt,
            attachment_ids: Vec::new(),
        },
        None,
    )
    .await
    .map_err(|error| match error {
        channel::TurnError::Busy => ApiError::busy(),
        channel::TurnError::BadRequest(message) => ApiError::new_bad_request(message),
        channel::TurnError::Database(error) => ApiError::db(error),
        channel::TurnError::Pi(error) => ApiError::pi_unavailable(error),
    })?;

    if request.stream {
        return Ok(stream(state, run, model, chat_id));
    }

    // A client that disconnects mid-completion cancels the turn with it.
    let mut disconnect = DisconnectGuard {
        state: state.clone(),
        chat_id,
        armed: true,
    };
    let (seen, mut later) = run.live.attach();
    let mut content = String::new();
    let mut finished = false;
    for event in seen {
        match collect_event(&event, &mut content) {
            EventOutcome::Done => {
                finished = true;
                break;
            }
            EventOutcome::Error(message) => {
                disconnect.disarm();
                return Err(ApiError::pi(anyhow::anyhow!(message)));
            }
            EventOutcome::Continue => {}
        }
    }
    if !finished {
        loop {
            match later.recv().await {
                Ok(event) => match collect_event(&event, &mut content) {
                    EventOutcome::Done => break,
                    EventOutcome::Error(message) => {
                        disconnect.disarm();
                        return Err(ApiError::pi(anyhow::anyhow!(message)));
                    }
                    EventOutcome::Continue => {}
                },
                Err(broadcast::error::RecvError::Lagged(count)) => {
                    return Err(ApiError::pi(anyhow::anyhow!("{count} events lost")));
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }
    disconnect.disarm();
    let usage = run.usage.await.unwrap_or_default();
    Ok(Json(completion(model, content, usage)).into_response())
}

/// Cancels the chat's turn when the HTTP client goes away before the answer ends.
struct DisconnectGuard {
    state: AppState,
    chat_id: Uuid,
    armed: bool,
}

impl DisconnectGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for DisconnectGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let state = self.state.clone();
        let chat_id = self.chat_id;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(error) = channel::abort_running(&state, chat_id).await {
                    tracing::warn!(error = %error, "cancelling the turn of a disconnected client");
                }
            });
        }
    }
}

enum EventOutcome {
    Continue,
    Done,
    Error(String),
}

fn collect_event(event: &LiveEvent, content: &mut String) -> EventOutcome {
    match event {
        LiveEvent::Turn(TurnEvent::Text(delta)) => {
            content.push_str(delta);
            EventOutcome::Continue
        }
        LiveEvent::Done | LiveEvent::Stopped => EventOutcome::Done,
        LiveEvent::Error(message) => EventOutcome::Error(message.clone()),
        LiveEvent::Turn(_) => EventOutcome::Continue,
    }
}

pub async fn models(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
    caller(&state, &headers).await?;
    let providers = repo::list_providers(&state.db)
        .await
        .map_err(ApiError::db)?;
    let models = repo::all_provider_models(&state.db)
        .await
        .map_err(ApiError::db)?;
    let data: Vec<Value> = providers
        .iter()
        .flat_map(|provider| {
            models
                .iter()
                .filter(|model| model.provider_slug == provider.slug)
                .map(|model| {
                    json!({
                        "id": model.model_id,
                        "object": "model",
                        "created": created(),
                        "owned_by": model.provider_slug,
                    })
                })
        })
        .collect();
    Ok(Json(json!({ "object": "list", "data": data })))
}

/// SSE: the role, `text_delta` deltas from pi, the final chunk with `finish_reason: "stop"` and usage.
fn stream(state: AppState, run: channel::TurnRun, model: String, chat_id: Uuid) -> Response {
    let (tx, rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        let id = completion_id();
        let timestamp = created();
        let deltas = tx.clone();
        let finished = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let watch_state = state.clone();
        let watch_tx = tx.clone();
        let watch_finished = finished.clone();
        // The SSE body is dropped on client disconnect: cancel the turn it was watching.
        tokio::spawn(async move {
            tokio::select! {
                _ = watch_tx.closed() => {
                    if !watch_finished.load(Ordering::SeqCst)
                        && let Err(error) = channel::abort_running(&watch_state, chat_id).await
                    {
                        tracing::warn!(error = %error, "cancelling the turn of a disconnected client");
                    }
                }
                _ = done_rx => {}
            }
        });
        let _ = tx.send(
            chunk(
                &id,
                timestamp,
                &model,
                json!({"role": "assistant", "content": ""}),
                None,
            )
            .to_string(),
        );

        let (seen, mut later) = run.live.attach();
        let mut failure = None;
        let mut done = false;
        for event in seen {
            match process_stream_event(&event, &id, timestamp, &model, &deltas) {
                EventOutcome::Done => {
                    done = true;
                    break;
                }
                EventOutcome::Error(message) => {
                    failure = Some(message);
                    break;
                }
                EventOutcome::Continue => {}
            }
        }
        while !done && failure.is_none() {
            match later.recv().await {
                Ok(event) => match process_stream_event(&event, &id, timestamp, &model, &deltas) {
                    EventOutcome::Done => done = true,
                    EventOutcome::Error(message) => failure = Some(message),
                    EventOutcome::Continue => {}
                },
                Err(broadcast::error::RecvError::Lagged(count)) => {
                    failure = Some(format!("{count} events lost"));
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
        finished.store(true, Ordering::SeqCst);
        match failure {
            Some(message) => {
                let _ = tx.send(
                    json!({"error": {"message": message, "type": "server_error", "param": null, "code": null}})
                        .to_string(),
                );
            }
            None => {
                let usage = tokio::time::timeout(Duration::from_secs(5), run.usage)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
                let mut final_chunk = chunk(&id, timestamp, &model, json!({}), Some("stop"));
                final_chunk["usage"] = usage_json(usage);
                let _ = tx.send(final_chunk.to_string());
                let _ = tx.send("[DONE]".to_owned());
            }
        }
        let _ = done_tx.send(());
    });

    let stream = UnboundedReceiverStream::new(rx)
        .map(|data| Ok::<_, Infallible>(Event::default().data(data)));
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

fn process_stream_event(
    event: &LiveEvent,
    id: &str,
    timestamp: i64,
    model: &str,
    deltas: &mpsc::UnboundedSender<String>,
) -> EventOutcome {
    match event {
        LiveEvent::Turn(TurnEvent::Text(delta)) => {
            let _ = deltas
                .send(chunk(id, timestamp, model, json!({"content": delta}), None).to_string());
            EventOutcome::Continue
        }
        LiveEvent::Done | LiveEvent::Stopped => EventOutcome::Done,
        LiveEvent::Error(message) => EventOutcome::Error(message.clone()),
        LiveEvent::Turn(_) => EventOutcome::Continue,
    }
}

fn completion(model: String, content: String, usage: pi::Usage) -> Value {
    json!({
        "id": completion_id(),
        "object": "chat.completion",
        "created": created(),
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop",
        }],
        "usage": usage_json(usage),
    })
}

fn chunk(id: &str, created: i64, model: &str, delta: Value, finish_reason: Option<&str>) -> Value {
    json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
    })
}

fn usage_json(usage: pi::Usage) -> Value {
    json!({
        "prompt_tokens": usage.prompt_tokens,
        "completion_tokens": usage.completion_tokens,
        "total_tokens": usage.total_tokens,
    })
}

fn created() -> i64 {
    chrono::Utc::now().timestamp()
}

fn completion_id() -> String {
    format!("chatcmpl-{}", Uuid::new_v4().simple())
}

/// The effective `/v1` caller: a person with at least `user` access, or `None` for the legacy
/// anonymous fallback when the request carries no identity at all (and no `panel.devUser`).
async fn caller(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<app_user::Model>, ApiError> {
    match access::api_person_optional(&state.db, &state.config, headers).await? {
        Some(user) if access::level(&user) >= Access::User => Ok(Some(user)),
        Some(_) => Err(ApiError::forbidden(
            "no access yet: an administrator has to grant it",
        )),
        None => Ok(None),
    }
}

/// Find the chat by the conversation header or create it (the first message sets the title).
async fn resolve_chat(
    state: &AppState,
    headers: &HeaderMap,
    prompt: &str,
    caller: Option<&app_user::Model>,
) -> Result<chat::Model, ApiError> {
    let conversation_id = headers
        .get(CONVERSATION_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(ApiError::missing_conversation_id)?
        .to_owned();
    let title = title_of(prompt);
    let user = match caller {
        Some(user) => user.clone(),
        None => repo::find_or_create_user(&state.db, "anonymous", "anonymous")
            .await
            .map_err(ApiError::db)?,
    };

    if let Some(chat) = repo::find_chat_by_conversation_id(&state.db, &conversation_id)
        .await
        .map_err(ApiError::db)?
    {
        if caller.is_none() {
            // The legacy anonymous caller only continues its own conversations. Object grants to
            // "registered people" match every real user, so anonymous must not go through them.
            if chat.owner_id != user.id {
                return Err(ApiError::not_found("chat not found"));
            }
        } else {
            let role =
                permissions::role_for(&state.db, permissions::CHAT, chat.id, Viewer::User(user.id))
                    .await
                    .map_err(ApiError::db)?;
            match role {
                Some(role) if role >= ObjectRole::Editor => {}
                Some(_) => {
                    return Err(ApiError::forbidden("this chat needs the `editor` access"));
                }
                None => return Err(ApiError::not_found("chat not found")),
            }
        }
        if chat.read_only {
            return Err(ApiError::forbidden("this chat is read-only"));
        }
        if chat.title.as_deref().is_none_or(str::is_empty) {
            let updated = repo::update_chat_title(&state.db, chat.id, Some(&title))
                .await
                .map_err(ApiError::db)?;
            let _ = crate::panel_events::emit_chat(
                state,
                updated.id,
                crate::panel_events::ItemChange::Title,
            )
            .await;
            crate::telegram::topics::spawn_title_change(
                &state.config,
                &state.keys,
                &state.db,
                updated.id,
                &title,
            )
            .await;
            return Ok(updated);
        }
        return Ok(chat);
    }

    let private = headers
        .get(PRIVATE_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false);
    let session = Uuid::new_v4().to_string();
    if private {
        repo::create_private_chat(&state.db, user.id, &conversation_id, &session, Some(&title))
            .await
    } else {
        repo::create_chat(&state.db, user.id, &conversation_id, &session, Some(&title)).await
    }
    .map_err(ApiError::db)
}

fn last_user_message(messages: &[Value]) -> Option<String> {
    messages
        .iter()
        .rev()
        .find(|message| message["role"] == "user")
        .and_then(|message| text(&message["content"]))
        .filter(|text| !text.trim().is_empty())
}

/// Message content: a string or an array of parts (for parts we take `text`).
fn text(content: &Value) -> Option<String> {
    match content {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => Some(
            parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect(),
        ),
        _ => None,
    }
}

fn title_of(prompt: &str) -> String {
    prompt.trim().chars().take(TITLE_LIMIT).collect()
}

fn authorize(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    let Some(expected) = &state.config.api_key else {
        return Ok(());
    };
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if given == Some(expected.as_str()) {
        Ok(())
    } else {
        Err(ApiError {
            status: StatusCode::UNAUTHORIZED,
            kind: "authentication_error",
            message: "invalid or missing Authorization: Bearer".to_owned(),
            code: Some("invalid_api_key"),
        })
    }
}

/// An error in the OpenAI format: `{"error":{"message","type","param","code"}}`.
pub struct ApiError {
    status: StatusCode,
    kind: &'static str,
    message: String,
    code: Option<&'static str>,
}

impl ApiError {
    fn missing_conversation_id() -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            kind: "invalid_request_error",
            message: format!("missing the {CONVERSATION_HEADER} header"),
            code: Some("missing_conversation_id"),
        }
    }

    fn new_bad_request(message: String) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            kind: "invalid_request_error",
            message,
            code: None,
        }
    }

    fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            kind: "permission_error",
            message: message.into(),
            code: Some("forbidden"),
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            kind: "invalid_request_error",
            message: message.into(),
            code: Some("chat_not_found"),
        }
    }

    fn missing_user_message() -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            kind: "invalid_request_error",
            message: "messages has no last user message".to_owned(),
            code: Some("missing_user_message"),
        }
    }

    fn busy() -> Self {
        Self {
            status: StatusCode::CONFLICT,
            kind: "invalid_request_error",
            message: "a reply is already running in this conversation".to_owned(),
            code: Some("chat_busy"),
        }
    }

    fn db(error: sea_orm::DbErr) -> Self {
        tracing::error!(error = %error, "database");
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            kind: "server_error",
            message: format!("{error}"),
            code: None,
        }
    }

    fn pi(error: anyhow::Error) -> Self {
        tracing::error!(error = %error, "pi turn");
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            kind: "server_error",
            message: format!("{error:#}"),
            code: None,
        }
    }

    /// The pi container did not start: no Docker or no image. There is no host fallback,
    /// so an honest 503 instead of 500.
    fn pi_unavailable(error: anyhow::Error) -> Self {
        tracing::error!(error = %error, "starting the pi container");
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            kind: "server_error",
            message: format!("{error:#}"),
            code: Some("pi_unavailable"),
        }
    }
}

impl From<crate::api_error::ApiError> for ApiError {
    fn from(error: crate::api_error::ApiError) -> Self {
        let status = error.status();
        Self {
            status,
            kind: if status.is_client_error() {
                "invalid_request_error"
            } else {
                "server_error"
            },
            message: error.message().to_owned(),
            code: None,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = json!({
            "error": {
                "message": self.message,
                "type": self.kind,
                "param": null,
                "code": self.code,
            },
        });
        (self.status, Json(body)).into_response()
    }
}
