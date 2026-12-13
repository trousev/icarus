//! OpenAI-compatible entry: `/v1/chat/completions` (stream and non-stream) and `/v1/models`.
//!
//! A conversation is identified only by the `x-icarus-conversation-id` header. Of `messages`
//! only the last user message is taken: the history lives in pi, not in the request.

use std::{convert::Infallible, sync::Arc};

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{OwnedMutexGuard, mpsc};
use tokio_stream::{StreamExt, wrappers::UnboundedReceiverStream};
use uuid::Uuid;

use crate::{
    entity::chat,
    http::AppState,
    pi::{self, PiSession},
    repo,
};

const CONVERSATION_HEADER: &str = "x-icarus-conversation-id";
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
    let prompt = last_user_message(&request.messages).ok_or_else(ApiError::missing_user_message)?;
    let chat = resolve_chat(&state, &headers, &prompt).await?;
    let turn = state
        .pi
        .try_turn(chat.id)
        .await
        .ok_or_else(ApiError::busy)?;
    let session = state
        .pi
        .session(&state.db, &chat)
        .await
        .map_err(ApiError::pi_unavailable)?;
    let model = match request.model.clone() {
        Some(model) => model,
        None => repo::model_role(&state.db, repo::MAIN_ROLE)
            .await
            .map_err(ApiError::db)?
            .map(|role| role.model)
            .unwrap_or_default(),
    };

    if request.stream {
        return Ok(stream(state, session, prompt, model, turn));
    }

    let mut content = String::new();
    let usage = session
        .run_turn(&state.db, &prompt, &[], |event| {
            if let pi::TurnEvent::Text(delta) = event {
                content.push_str(&delta);
            }
        })
        .await
        .map_err(ApiError::pi)?;
    drop(turn);
    Ok(Json(completion(model, content, usage)).into_response())
}

pub async fn models(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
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
fn stream(
    state: AppState,
    session: Arc<PiSession>,
    prompt: String,
    model: String,
    turn: OwnedMutexGuard<()>,
) -> Response {
    let (tx, rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        let _turn = turn;
        let id = completion_id();
        let timestamp = created();
        let deltas = tx.clone();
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

        let result = session
            .run_turn(&state.db, &prompt, &[], |event| {
                if let pi::TurnEvent::Text(delta) = event {
                    let _ = deltas.send(
                        chunk(&id, timestamp, &model, json!({"content": delta}), None).to_string(),
                    );
                }
            })
            .await;

        match result {
            Ok(usage) => {
                let mut final_chunk = chunk(&id, timestamp, &model, json!({}), Some("stop"));
                final_chunk["usage"] = usage_json(usage);
                let _ = tx.send(final_chunk.to_string());
                let _ = tx.send("[DONE]".to_owned());
            }
            Err(error) => {
                tracing::error!(error = %error, "pi turn");
                let _ = tx.send(
                    json!({"error": {"message": format!("{error:#}"), "type": "server_error", "param": null, "code": null}})
                        .to_string(),
                );
            }
        }
    });

    let stream = UnboundedReceiverStream::new(rx)
        .map(|data| Ok::<_, Infallible>(Event::default().data(data)));
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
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

/// Find the chat by the conversation header or create it (the first message sets the title).
async fn resolve_chat(
    state: &AppState,
    headers: &HeaderMap,
    prompt: &str,
) -> Result<chat::Model, ApiError> {
    let conversation_id = headers
        .get(CONVERSATION_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(ApiError::missing_conversation_id)?
        .to_owned();
    let title = title_of(prompt);

    if let Some(chat) = repo::find_chat_by_conversation_id(&state.db, &conversation_id)
        .await
        .map_err(ApiError::db)?
    {
        if chat.title.as_deref().is_none_or(str::is_empty) {
            return repo::update_chat_title(&state.db, chat.id, Some(&title))
                .await
                .map_err(ApiError::db);
        }
        return Ok(chat);
    }

    let external_id = headers
        .get("x-icarus-user-id")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("anonymous");
    let user = repo::find_or_create_user(&state.db, external_id, external_id)
        .await
        .map_err(ApiError::db)?;
    repo::create_chat(
        &state.db,
        user.id,
        &conversation_id,
        &Uuid::new_v4().to_string(),
        Some(&title),
    )
    .await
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
