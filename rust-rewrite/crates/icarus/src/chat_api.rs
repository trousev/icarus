//! Панель чата: «Недавние», лента разговора и один ход pi со стримом.
//!
//! Пока живёт один локальный человек: панель не спрашивает, кто он. Это единственное
//! место, где панель касается базы напрямую; историю по-прежнему пишет `pi::run_turn`.

use std::{collections::HashMap, convert::Infallible};

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use icarus_core::{ChatDetail, ChatMessage, ChatSummary, ChatTool};
use sea_orm::DbErr;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{OwnedMutexGuard, mpsc};
use tokio_stream::{StreamExt, wrappers::UnboundedReceiverStream};
use uuid::Uuid;

use crate::{
    entity::{app_user, chat, chat_message},
    http::AppState,
    pi::{PiSession, TurnEvent, content_text, shorten, tool_arg},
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
        messages: history(&rows),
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
            .run_turn(&state.db, &prompt, |event| {
                let event = match event {
                    TurnEvent::Text(text) => ChatEvent::Delta { text },
                    TurnEvent::Thinking(text) => ChatEvent::ThinkingDelta { text },
                    TurnEvent::ToolStart { id, name, arg } => {
                        ChatEvent::ToolStart { id, name, arg }
                    }
                    TurnEvent::ToolEnd {
                        id,
                        result,
                        is_error,
                    } => ChatEvent::ToolEnd {
                        id,
                        result,
                        is_error,
                    },
                };
                let _ = deltas.send(event);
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

/// Собрать ленту из снапшота pi: каждый ход — одна реплика ассистента с
/// размышлениями и вызовами инструментов, а не пачка отдельных сообщений.
fn history(rows: &[chat_message::Model]) -> Vec<ChatMessage> {
    let mut messages = Vec::new();
    let mut turn: Option<Turn> = None;
    for row in rows {
        match row.role.as_str() {
            "user" => {
                flush(&mut messages, turn.take());
                let text = content_text(&row.payload["content"]);
                if !text.is_empty() {
                    messages.push(ChatMessage {
                        role: "user".to_owned(),
                        text,
                        ts: timestamp(row),
                        thinking: None,
                        thinking_seconds: None,
                        tools: Vec::new(),
                    });
                }
            }
            "assistant" => {
                let ts = timestamp(row);
                turn.get_or_insert_with(|| Turn::new(ts))
                    .add_assistant(row, ts);
            }
            "toolResult" => {
                if let Some(turn) = turn.as_mut() {
                    turn.add_tool_result(row, timestamp(row));
                }
            }
            _ => {}
        }
    }
    flush(&mut messages, turn);
    messages
}

/// Один ход между репликами пользователя.
struct Turn {
    first_ts: i64,
    last_ts: i64,
    /// Тексты отдельных assistant-сообщений; последний — финальный ответ.
    texts: Vec<String>,
    /// Настоящие thinking-части от модели.
    thoughts: Vec<String>,
    tools: Vec<ChatTool>,
    tool_index: HashMap<String, usize>,
}

impl Turn {
    fn new(ts: i64) -> Self {
        Self {
            first_ts: ts,
            last_ts: ts,
            texts: Vec::new(),
            thoughts: Vec::new(),
            tools: Vec::new(),
            tool_index: HashMap::new(),
        }
    }

    fn touch(&mut self, ts: i64) {
        self.first_ts = self.first_ts.min(ts);
        self.last_ts = self.last_ts.max(ts);
    }

    fn add_assistant(&mut self, row: &chat_message::Model, ts: i64) {
        self.touch(ts);
        let Some(parts) = row.payload["content"].as_array() else {
            return;
        };
        let mut text = String::new();
        for part in parts {
            match part["type"].as_str() {
                Some("text") => {
                    if let Some(value) = part["text"].as_str() {
                        text.push_str(value);
                    }
                }
                Some("thinking") => {
                    if let Some(value) = part["thinking"].as_str() {
                        self.thoughts.push(value.to_owned());
                    }
                }
                Some("toolCall") => {
                    let id = part["id"].as_str().unwrap_or_default();
                    if id.is_empty() {
                        continue;
                    }
                    let name = part["name"].as_str().unwrap_or("tool").to_owned();
                    let arg = tool_arg(&name, &part["arguments"]);
                    self.tool_index.insert(id.to_owned(), self.tools.len());
                    self.tools.push(ChatTool {
                        id: id.to_owned(),
                        name,
                        arg,
                        status: "running".to_owned(),
                        result: None,
                        error: None,
                    });
                }
                _ => {}
            }
        }
        if !text.trim().is_empty() {
            self.texts.push(text);
        }
    }

    fn add_tool_result(&mut self, row: &chat_message::Model, ts: i64) {
        self.touch(ts);
        let id = row.payload["toolCallId"].as_str().unwrap_or_default();
        let Some(&index) = self.tool_index.get(id) else {
            return;
        };
        let text = content_text(&row.payload["content"]);
        let is_error = row.payload["isError"].as_bool().unwrap_or(false);
        let tool = &mut self.tools[index];
        tool.status = if is_error { "error" } else { "ok" }.to_owned();
        if is_error {
            tool.error = Some(if text.trim().is_empty() {
                "ошибка".to_owned()
            } else {
                shorten(&text, 4000)
            });
        } else {
            tool.result = (!text.trim().is_empty()).then(|| shorten(&text, 4000));
        }
    }
}

fn flush(messages: &mut Vec<ChatMessage>, turn: Option<Turn>) {
    let Some(mut turn) = turn else {
        return;
    };
    if turn.texts.is_empty() && turn.thoughts.is_empty() && turn.tools.is_empty() {
        return;
    }
    // Финальный ответ — текст последнего assistant-сообщения; всё, что было
    // до него, — комментарии по ходу инструментов, их прячем в thinking.
    let final_text = turn.texts.pop().unwrap_or_default();
    let mut thinking_parts = turn.thoughts;
    if !turn.texts.is_empty() {
        thinking_parts.push(turn.texts.join("\n\n"));
    }
    let thinking = thinking_parts
        .into_iter()
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let thinking = (!thinking.is_empty()).then_some(thinking);
    let thinking_seconds = thinking
        .as_ref()
        .map(|_| ((turn.last_ts - turn.first_ts) / 1000).max(1) as u32);
    for tool in &mut turn.tools {
        if tool.status == "running" {
            tool.status = "error".to_owned();
            tool.error = Some("инструмент не завершился".to_owned());
        }
    }
    messages.push(ChatMessage {
        role: "assistant".to_owned(),
        text: final_text,
        ts: turn.first_ts,
        thinking,
        thinking_seconds,
        tools: turn.tools,
    });
}

fn timestamp(row: &chat_message::Model) -> i64 {
    row.payload["timestamp"]
        .as_i64()
        .map(normalize_timestamp)
        .unwrap_or_else(|| row.created_at.timestamp_millis())
}

/// pi может отдать секунды вместо миллисекунд — приводим к миллисекундам.
fn normalize_timestamp(timestamp: i64) -> i64 {
    if timestamp < 1_000_000_000_000 {
        timestamp * 1000
    } else {
        timestamp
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
    Delta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    ToolStart {
        id: String,
        name: String,
        arg: String,
    },
    ToolEnd {
        id: String,
        result: String,
        is_error: bool,
    },
    Done,
    Error {
        message: String,
    },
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
