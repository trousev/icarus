//! Панель чата: «Недавние», лента разговора и один ход pi со стримом.
//!
//! Пока живёт один локальный человек: панель не спрашивает, кто он. Это единственное
//! место, где панель касается базы напрямую; историю по-прежнему пишет `pi::run_turn`.

use std::{collections::HashMap, convert::Infallible, path::PathBuf};

use axum::{
    Json,
    extract::{Multipart, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use icarus_core::{ChatAttachment, ChatDetail, ChatFolder, ChatMessage, ChatSummary, ChatTool};
use sea_orm::DbErr;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use tokio::sync::{OwnedMutexGuard, mpsc};
use tokio_stream::{StreamExt, wrappers::UnboundedReceiverStream};
use uuid::Uuid;

use crate::{
    entity::{app_user, chat, chat_attachment, chat_folder, chat_message},
    http::AppState,
    pi::{ImageInput, PiSession, TurnEvent, content_text, shorten, tool_arg},
    repo,
};

/// Длина заголовка в «Недавних» — как у прототипа.
const TITLE_LIMIT: usize = 34;

/// Служебная приписка к prompt: pi видит пути файлов, панель — нет.
const ATTACHMENT_NOTE: &str = "[icarus:attachments]";

#[derive(Deserialize)]
pub struct CreateChatRequest {
    #[serde(default)]
    title: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendMessageRequest {
    #[serde(default)]
    text: String,
    /// Файлы, загруженные до отправки; привяжутся к этой реплике.
    #[serde(default)]
    attachment_ids: Vec<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateFolderRequest {
    name: String,
    /// The chat that moves into the new folder right away.
    #[serde(default)]
    chat_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateChatRequest {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    pinned: Option<bool>,
    /// `null` removes the chat from its folder; a missing field leaves it alone.
    #[serde(default, deserialize_with = "some_option")]
    folder_id: Option<Option<Uuid>>,
}

/// Tell `"folderId": null` (remove from the folder) from a missing field.
fn some_option<'de, D>(deserializer: D) -> Result<Option<Option<Uuid>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<Uuid>::deserialize(deserializer).map(Some)
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ChatSummary>>, ApiError> {
    let user = current_user(&state, &headers).await?;
    let chats = repo::list_chats(&state.db, user.id)
        .await
        .map_err(ApiError::db)?;
    let mut out = Vec::with_capacity(chats.len());
    for chat in &chats {
        out.push(summary(chat, state.pi.is_busy(chat.id).await));
    }
    Ok(Json(out))
}

pub async fn folders(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ChatFolder>>, ApiError> {
    let user = current_user(&state, &headers).await?;
    let folders = repo::list_folders(&state.db, user.id)
        .await
        .map_err(ApiError::db)?;
    Ok(Json(folders.iter().map(folder_view).collect()))
}

pub async fn create_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateFolderRequest>,
) -> Result<Response, ApiError> {
    let name = request.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("пустое название папки"));
    }
    let user = current_user(&state, &headers).await?;
    let chat = match request.chat_id {
        Some(id) => Some(chat_or_404(&state, id, user.id).await?),
        None => None,
    };
    let folder = repo::create_folder(&state.db, user.id, name)
        .await
        .map_err(ApiError::db)?;
    if let Some(chat) = chat {
        repo::set_chat_folder(&state.db, chat.id, Some(folder.id))
            .await
            .map_err(ApiError::db)?;
    }
    Ok((StatusCode::CREATED, Json(folder_view(&folder))).into_response())
}

/// Rename, pin or move a chat. Fields missing from the body stay unchanged.
pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(request): Json<UpdateChatRequest>,
) -> Result<Json<ChatSummary>, ApiError> {
    let user = current_user(&state, &headers).await?;
    let mut chat = chat_or_404(&state, id, user.id).await?;

    if let Some(title) = request.title {
        let title = title.trim();
        if title.is_empty() {
            return Err(ApiError::bad_request("пустое название чата"));
        }
        chat = repo::update_chat_title(&state.db, chat.id, Some(title))
            .await
            .map_err(ApiError::db)?;
    }
    if let Some(folder_id) = request.folder_id {
        if let Some(folder_id) = folder_id {
            repo::find_folder(&state.db, folder_id)
                .await
                .map_err(ApiError::db)?
                .filter(|folder| folder.owner_id == user.id)
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "папка не найдена"))?;
        }
        chat = repo::set_chat_folder(&state.db, chat.id, folder_id)
            .await
            .map_err(ApiError::db)?;
    }
    if let Some(pinned) = request.pinned {
        chat = repo::set_chat_pinned(&state.db, chat.id, pinned)
            .await
            .map_err(ApiError::db)?;
    }

    let working = state.pi.is_busy(chat.id).await;
    Ok(Json(summary(&chat, working)))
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
    Ok((StatusCode::CREATED, Json(summary(&chat, false))).into_response())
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
    let attachments = repo::attachments_for_chat(&state.db, chat.id)
        .await
        .map_err(ApiError::db)?;
    Ok(Json(ChatDetail {
        id: chat.id.to_string(),
        title: title_of_chat(&chat),
        messages: history(&rows, &attachments),
    }))
}

/// Один ход: дельты текста и финальное `done` уезжают событиями SSE.
pub async fn send(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(request): Json<SendMessageRequest>,
) -> Result<Response, ApiError> {
    let text = request.text.trim().to_owned();
    if text.is_empty() && request.attachment_ids.is_empty() {
        return Err(ApiError::bad_request("пустое сообщение"));
    }
    let user = current_user(&state, &headers).await?;
    let chat = chat_or_404(&state, id, user.id).await?;
    let attachments = repo::attachments_by_ids(&state.db, chat.id, &request.attachment_ids)
        .await
        .map_err(ApiError::db)?;
    let attachment_ids: Vec<Uuid> = attachments.iter().map(|attachment| attachment.id).collect();

    if chat
        .title
        .as_deref()
        .is_none_or(|title| title.trim().is_empty())
    {
        let title = if text.is_empty() {
            attachments
                .first()
                .map(|attachment| attachment.name.as_str())
                .unwrap_or("Вложение")
        } else {
            &text
        };
        repo::update_chat_title(&state.db, chat.id, Some(&title_of(title)))
            .await
            .map_err(ApiError::db)?;
    }

    let mut images = Vec::new();
    let mut files = Vec::new();
    for attachment in &attachments {
        let path = attachment_path(&state, chat.id, attachment.id);
        if attachment.kind == "image" {
            let bytes = tokio::fs::read(&path).await.map_err(|error| {
                ApiError::new(StatusCode::BAD_REQUEST, format!("файл вложения: {error}"))
            })?;
            images.push(ImageInput {
                data: BASE64.encode(bytes),
                mime_type: attachment.mime.clone(),
            });
        } else {
            files.push(format!(
                "- /sessions/uploads/{} — {}",
                attachment.id, attachment.name
            ));
        }
    }
    let mut prompt = text;
    if !files.is_empty() {
        if !prompt.is_empty() {
            prompt.push_str("\n\n");
        }
        prompt.push_str(ATTACHMENT_NOTE);
        prompt.push('\n');
        prompt.push_str(&files.join("\n"));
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
    Ok(stream(
        state,
        session,
        chat.id,
        prompt,
        images,
        attachment_ids,
        turn,
    ))
}

#[allow(clippy::too_many_arguments)]
fn stream(
    state: AppState,
    session: std::sync::Arc<PiSession>,
    chat_id: Uuid,
    prompt: String,
    images: Vec<ImageInput>,
    attachment_ids: Vec<Uuid>,
    turn: OwnedMutexGuard<()>,
) -> Response {
    let (tx, rx) = mpsc::unbounded_channel::<ChatEvent>();
    tokio::spawn(async move {
        let turn = turn;
        let deltas = tx.clone();
        let result = session
            .run_turn(&state.db, &prompt, &images, |event| {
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
        if result.is_ok() && !attachment_ids.is_empty() {
            match repo::last_user_seq(&state.db, chat_id).await {
                Ok(Some(seq)) => {
                    if let Err(error) =
                        repo::bind_attachments(&state.db, chat_id, &attachment_ids, seq).await
                    {
                        tracing::error!(error = %error, "привязка вложений к реплике");
                    }
                }
                Ok(None) => {}
                Err(error) => tracing::error!(error = %error, "seq реплики с вложениями"),
            }
        }
        // Отпускаем ход до `done`: панель после ответа сразу спросит список
        // чатов и не должна увидеть себя «в работе».
        drop(turn);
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

fn summary(chat: &chat::Model, working: bool) -> ChatSummary {
    ChatSummary {
        id: chat.id.to_string(),
        title: title_of_chat(chat),
        unread: chat.unread,
        working,
        pinned: chat.pinned,
        folder_id: chat.folder_id.map(|id| id.to_string()),
    }
}

fn folder_view(folder: &chat_folder::Model) -> ChatFolder {
    ChatFolder {
        id: folder.id.to_string(),
        name: folder.name.clone(),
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
fn history(
    rows: &[chat_message::Model],
    attachments: &[chat_attachment::Model],
) -> Vec<ChatMessage> {
    let mut by_seq: HashMap<i32, Vec<ChatAttachment>> = HashMap::new();
    for attachment in attachments {
        if let Some(seq) = attachment.message_seq {
            by_seq
                .entry(seq)
                .or_default()
                .push(attachment_view(attachment));
        }
    }

    let mut messages = Vec::new();
    let mut turn: Option<Turn> = None;
    for row in rows {
        match row.role.as_str() {
            "user" => {
                flush(&mut messages, turn.take());
                let text = strip_attachment_note(&content_text(&row.payload["content"]));
                let files = by_seq.remove(&row.seq).unwrap_or_default();
                if !text.is_empty() || !files.is_empty() {
                    messages.push(ChatMessage {
                        role: "user".to_owned(),
                        text,
                        ts: timestamp(row),
                        thinking: None,
                        thinking_seconds: None,
                        tools: Vec::new(),
                        attachments: files,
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
        attachments: Vec::new(),
    });
}

fn attachment_view(attachment: &chat_attachment::Model) -> ChatAttachment {
    ChatAttachment {
        id: attachment.id.to_string(),
        kind: attachment.kind.clone(),
        name: attachment.name.clone(),
        size: attachment.size,
        mime: attachment.mime.clone(),
        url: format!("/api/attachments/{}", attachment.id),
    }
}

/// Убрать служебную приписку с путями файлов из текста реплики.
fn strip_attachment_note(text: &str) -> String {
    text.split(ATTACHMENT_NOTE)
        .next()
        .unwrap_or(text)
        .trim_end()
        .to_owned()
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

/// Загрузить файлы в чат. К реплике они привяжутся при отправке.
pub async fn upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    mut multipart: Multipart,
) -> Result<Json<Vec<ChatAttachment>>, ApiError> {
    let user = current_user(&state, &headers).await?;
    let chat = chat_or_404(&state, id, user.id).await?;
    let dir = attachment_dir(&state, chat.id);
    tokio::fs::create_dir_all(&dir).await.map_err(|error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("каталог вложений: {error}"),
        )
    })?;

    let mut out = Vec::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|error| ApiError::bad_request(format!("multipart: {error}")))?
    {
        let name = clean_file_name(field.file_name().unwrap_or("файл"));
        let mime = field
            .content_type()
            .map(str::to_owned)
            .filter(|mime| !mime.is_empty())
            .unwrap_or_else(|| "application/octet-stream".to_owned());
        let bytes = field
            .bytes()
            .await
            .map_err(|error| ApiError::bad_request(format!("файл {name}: {error}")))?;
        if bytes.is_empty() {
            continue;
        }
        let id = Uuid::new_v4();
        tokio::fs::write(attachment_path(&state, chat.id, id), &bytes)
            .await
            .map_err(|error| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("сохранение вложения: {error}"),
                )
            })?;
        let kind = if safe_image_mime(&mime) {
            "image"
        } else {
            "file"
        };
        let attachment = repo::create_attachment(
            &state.db,
            id,
            chat.id,
            kind,
            &name,
            &mime,
            bytes.len() as i64,
        )
        .await
        .map_err(ApiError::db)?;
        out.push(attachment_view(&attachment));
    }
    if out.is_empty() {
        return Err(ApiError::bad_request("не пришло ни одного файла"));
    }
    Ok(Json(out))
}

/// Отдать файл вложения. Картинки — inline, остальное — на скачивание.
pub async fn download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let user = current_user(&state, &headers).await?;
    let attachment = repo::find_attachment(&state.db, id)
        .await
        .map_err(ApiError::db)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "вложение не найдено"))?;
    repo::find_chat(&state.db, attachment.chat_id)
        .await
        .map_err(ApiError::db)?
        .filter(|chat| chat.owner_id == user.id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "вложение не найдено"))?;
    let bytes = tokio::fs::read(attachment_path(&state, attachment.chat_id, attachment.id))
        .await
        .map_err(|error| ApiError::new(StatusCode::NOT_FOUND, format!("файл вложения: {error}")))?;
    let content_type = HeaderValue::from_str(&attachment.mime)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let disposition = if attachment.kind == "image" {
        HeaderValue::from_static("inline")
    } else {
        HeaderValue::from_static("attachment")
    };
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_DISPOSITION, disposition),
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

/// Открыли чат — ответ больше не непрочитанный.
pub async fn mark_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let user = current_user(&state, &headers).await?;
    let chat = chat_or_404(&state, id, user.id).await?;
    repo::mark_chat_read(&state.db, chat.id)
        .await
        .map_err(ApiError::db)?;
    Ok(StatusCode::NO_CONTENT)
}

fn attachment_dir(state: &AppState, chat_id: Uuid) -> PathBuf {
    state
        .config
        .data_dir
        .join("chats")
        .join(chat_id.to_string())
        .join("sessions")
        .join("uploads")
}

fn attachment_path(state: &AppState, chat_id: Uuid, id: Uuid) -> PathBuf {
    attachment_dir(state, chat_id).join(id.to_string())
}

/// SVG и прочий активный контент не пускаем в `image`: он поедет файлом.
/// Иначе прямая ссылка на вложение станет XSS в origin панели.
fn safe_image_mime(mime: &str) -> bool {
    matches!(
        mime.split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/avif"
    )
}

fn clean_file_name(name: &str) -> String {
    let base = std::path::Path::new(name)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(name)
        .trim();
    if base.is_empty() {
        "файл".to_owned()
    } else {
        shorten(base, 180)
    }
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
