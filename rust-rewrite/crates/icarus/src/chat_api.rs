//! Панель чата: «Недавние», лента разговора и один ход pi со стримом.
//!
//! Пока живёт один локальный человек: панель не спрашивает, кто он. Это единственное
//! место, где панель касается базы напрямую; историю по-прежнему пишет `pi::run_turn`.

use std::convert::Infallible;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use icarus_core::{ChatDetail, ChatMessage, ChatSummary};
use sea_orm::DbErr;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{OwnedMutexGuard, mpsc};
use tokio_stream::{StreamExt, wrappers::UnboundedReceiverStream};
use uuid::Uuid;

use crate::{
    entity::{app_user, chat, chat_message},
    http::AppState,
    pi::PiSession,
    repo,
};

/// Длина заголовка в «Недавних» — как у прототипа.
const TITLE_LIMIT: usize = 34;

#[derive(Deserialize)]
pub struct CreateChatRequest {
    #[serde(default)]
    title: Option<String>,
}

#[derive(Deserialize)]
pub struct SendMessageRequest {
    text: String,
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ChatSummary>>, ApiError> {
    let user = current_user(&state, &headers).await?;
    let chats = repo::list_recent_chats(&state.db, user.id)
        .await
        .map_err(ApiError::db)?;
    Ok(Json(chats.iter().map(summary).collect()))
}

pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<CreateChatRequest>>,
) -> Result<Response, ApiError> {
    let title = body
        .and_then(|Json(request)| request.title)
        .map(|title| title.trim().to_owned())
        .filter(|title| !title.is_empty());
    let user = current_user(&state, &headers).await?;
    let chat = repo::create_chat(
        &state.db,
        user.id,
        &Uuid::new_v4().to_string(),
        &Uuid::new_v4().to_string(),
        title.as_deref(),
    )
    .await
    .map_err(ApiError::db)?;
    Ok((StatusCode::CREATED, Json(summary(&chat))).into_response())
}

pub async fn detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<ChatDetail>, ApiError> {
    let user = current_user(&state, &headers).await?;
    let chat = chat_or_404(&state, id, user.id).await?;
    let rows = repo::chat_history(&state.db, chat.id)
        .await
        .map_err(ApiError::db)?;
    Ok(Json(ChatDetail {
        id: chat.id.to_string(),
        title: title_of_chat(&chat),
        messages: rows.iter().filter_map(message).collect(),
    }))
}

/// Один ход: дельты текста и финальное `done` уезжают событиями SSE.
pub async fn send(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(request): Json<SendMessageRequest>,
) -> Result<Response, ApiError> {
    let prompt = request.text.trim().to_owned();
    if prompt.is_empty() {
        return Err(ApiError::bad_request("пустое сообщение"));
    }
    let user = current_user(&state, &headers).await?;
    let chat = chat_or_404(&state, id, user.id).await?;
    if chat
        .title
        .as_deref()
        .is_none_or(|title| title.trim().is_empty())
    {
        repo::update_chat_title(&state.db, chat.id, Some(&title_of(&prompt)))
            .await
            .map_err(ApiError::db)?;
    }

    let turn = state
        .pi
        .try_turn(chat.id)
        .await
        .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, "в этом чате уже идёт ответ"))?;
    let session = state.pi.session(&state.db, &chat).await.map_err(|error| {
        tracing::error!(error = %error, "запуск контейнера pi");
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("контейнер pi не запустился: {error:#}"),
        )
    })?;
    Ok(stream(state, session, prompt, turn))
}

fn stream(
    state: AppState,
    session: std::sync::Arc<PiSession>,
    prompt: String,
    turn: OwnedMutexGuard<()>,
) -> Response {
    let (tx, rx) = mpsc::unbounded_channel::<ChatEvent>();
    tokio::spawn(async move {
        let _turn = turn;
        let deltas = tx.clone();
        let result = session
            .run_turn(&state.db, &prompt, |delta| {
                let _ = deltas.send(ChatEvent::Delta {
                    text: delta.to_owned(),
                });
            })
            .await;
        let event = match result {
            Ok(_) => ChatEvent::Done,
            Err(error) => {
                tracing::error!(error = %error, "ход pi");
                ChatEvent::Error {
                    message: format!("{error:#}"),
                }
            }
        };
        let _ = tx.send(event);
    });

    let stream = UnboundedReceiverStream::new(rx).map(|event| {
        let data = serde_json::to_string(&event).unwrap_or_default();
        Ok::<_, Infallible>(Event::default().data(data))
    });
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

fn summary(chat: &chat::Model) -> ChatSummary {
    ChatSummary {
        id: chat.id.to_string(),
        title: title_of_chat(chat),
    }
}

fn title_of_chat(chat: &chat::Model) -> String {
    chat.title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or("Новый чат")
        .to_owned()
}

/// Реплика для панели: только user/assistant с непустым текстом, без system и tool.
fn message(row: &chat_message::Model) -> Option<ChatMessage> {
    let role = row.role.as_str();
    if role != "user" && role != "assistant" {
        return None;
    }
    let text = text_of(&row.payload["content"]);
    if text.is_empty() {
        return None;
    }
    let timestamp = row.payload["timestamp"]
        .as_i64()
        .map(normalize_timestamp)
        .unwrap_or_else(|| row.created_at.timestamp_millis());
    Some(ChatMessage {
        role: role.to_owned(),
        text,
        ts: timestamp,
    })
}

/// pi может отдать секунды вместо миллисекунд — приводим к миллисекундам.
fn normalize_timestamp(timestamp: i64) -> i64 {
    if timestamp < 1_000_000_000_000 {
        timestamp * 1000
    } else {
        timestamp
    }
}

/// Содержимое сообщения pi: строка или массив частей (у частей берём `text`).
fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect(),
        _ => String::new(),
    }
}

fn title_of(prompt: &str) -> String {
    let clean = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut title: String = clean.chars().take(TITLE_LIMIT).collect();
    if clean.chars().count() > TITLE_LIMIT {
        while title.ends_with(|c: char| c.is_whitespace() || ",.:;!?—-".contains(c)) {
            title.pop();
        }
        title.push('…');
    }
    title
}

/// Вошедшего называет SSO-прокси. Без заголовка — `panel.devUser` из config.yaml,
/// и только для локального запуска: в проде прямого доступа к порту быть не должно.
async fn current_user(state: &AppState, headers: &HeaderMap) -> Result<app_user::Model, ApiError> {
    let external_id = headers
        .get(state.config.panel_user_header.as_str())
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .or_else(|| state.config.panel_dev_user.clone())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                format!(
                    "SSO-прокси не передал заголовок {}; для локального запуска задайте panel.devUser",
                    state.config.panel_user_header
                ),
            )
        })?;
    repo::find_or_create_user(&state.db, &external_id, &external_id)
        .await
        .map_err(ApiError::db)
}

async fn chat_or_404(state: &AppState, id: Uuid, owner_id: Uuid) -> Result<chat::Model, ApiError> {
    repo::find_chat(&state.db, id)
        .await
        .map_err(ApiError::db)?
        .filter(|chat| chat.owner_id == owner_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "чат не найден"))
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ChatEvent {
    Delta { text: String },
    Done,
    Error { message: String },
}

pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    fn db(error: DbErr) -> Self {
        tracing::error!(error = %error, "база");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("ошибка базы: {error}"),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({"error": {"message": self.message}})),
        )
            .into_response()
    }
}
