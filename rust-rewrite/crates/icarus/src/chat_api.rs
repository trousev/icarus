//! Chat panel: "Recent", the conversation feed and one pi turn with a stream.
//!
//! For now there is one local person: the panel does not ask who they are. This is the only
//! place where the panel touches the database directly; the history is still written by `pi::run_turn`.

use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    path::PathBuf,
};

use axum::{
    Json,
    extract::{Multipart, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use icarus_core::{
    Access, ChatAttachment, ChatDetail, ChatFolder, ChatMessage, ChatSummary, ChatTool, ObjectRole,
    title_of,
};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::{OwnedMutexGuard, broadcast, mpsc};
use tokio_stream::{StreamExt, wrappers::UnboundedReceiverStream};
use uuid::Uuid;

use icarus_plugin_api::ChatRef;

use crate::{
    access,
    api_error::ApiError,
    entity::{app_user, chat, chat_attachment, chat_folder, chat_message, panel_item},
    http::AppState,
    permissions::{self, Viewer},
    pi::{ImageInput, LiveEvent, LiveTurn, PiSession, TurnEvent, content_text, shorten, tool_arg},
    plugin_engine, repo,
};

/// Service note appended to the prompt: pi sees file paths, the panel does not.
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
    /// Files uploaded before sending; they get attached to this message.
    #[serde(default)]
    attachment_ids: Vec<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateFolderRequest {
    name: String,
    /// The panel item that moves into the new folder right away.
    #[serde(default)]
    item_id: Option<Uuid>,
    /// The old spelling: a chat item is named by its chat.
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

#[derive(Deserialize, Default)]
pub struct ListQuery {
    #[serde(default)]
    q: String,
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<ChatSummary>>, ApiError> {
    collect(state, headers, false, &query.q).await
}

/// `GET /api/chats`: only chat items, for a caller that asks for conversations rather than for
/// the panel's whole list of objects.
pub async fn chats(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ChatSummary>>, ApiError> {
    collect(state, headers, true, "").await
}

fn normalize_search(text: &str) -> String {
    text.trim().to_lowercase().replace('\u{0451}', "\u{0435}")
}

async fn collect(
    state: AppState,
    headers: HeaderMap,
    only_chats: bool,
    query: &str,
) -> Result<Json<Vec<ChatSummary>>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let needle = normalize_search(query);
    let items = repo::list_all_panel_items(&state.db)
        .await
        .map_err(ApiError::db)?;
    let roles = permissions::all_roles(&state.db, Viewer::User(user.id))
        .await
        .map_err(ApiError::db)?;
    let visible: Vec<&panel_item::Model> = items
        .iter()
        .filter(|item| {
            let (kind, object_id) = permissions::item_object(item);
            roles.contains_key(&(kind, object_id))
        })
        .collect();

    let mut matched_chats = HashSet::new();
    if !needle.is_empty() {
        let chat_ids: Vec<Uuid> = visible
            .iter()
            .filter(|item| item.kind == "chat")
            .filter_map(|item| item.chat_id)
            .collect();
        if !chat_ids.is_empty() {
            let rows = repo::chat_messages_for_chats(&state.db, &chat_ids)
                .await
                .map_err(ApiError::db)?;
            for row in rows {
                let text = match row.role.as_str() {
                    "user" => strip_attachment_note(&content_text(&row.payload["content"])),
                    "assistant" => content_text(&row.payload["content"]),
                    _ => continue,
                };
                if normalize_search(&text).contains(&needle) {
                    matched_chats.insert(row.chat_id);
                }
            }
        }
    }

    let mut out = Vec::with_capacity(visible.len());
    for item in visible {
        if only_chats && item.kind != "chat" {
            continue;
        }
        let chat = match item.chat_id {
            Some(id) => repo::find_chat(&state.db, id).await.map_err(ApiError::db)?,
            None => None,
        };
        let chat = chat.as_ref();
        let working = match item.chat_id {
            Some(id) => state.pi.is_busy(id).await,
            None => false,
        };
        // Folder and pin belong to the person whose sidebar it is, not to a shared object's owner.
        let mut shown = item.clone();
        if shown.owner_id != user.id {
            shown.folder_id = None;
            shown.pinned = false;
        }
        let view = item_view(&shown, chat, working);
        let title_matches = normalize_search(&view.title).contains(&needle);
        let message_matches =
            item.kind == "chat" && item.chat_id.is_some_and(|id| matched_chats.contains(&id));
        if !needle.is_empty() && !title_matches && !message_matches {
            continue;
        }
        // A chat item follows its conversation: a turn touches the chat, not the panel row.
        let touched = chat.map(|chat| chat.updated_at).unwrap_or(item.updated_at);
        out.push((touched, view));
    }
    out.sort_by_key(|item| std::cmp::Reverse(item.0));
    Ok(Json(out.into_iter().map(|(_, item)| item).collect()))
}

pub async fn item(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<ChatSummary>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let mut item = item_for(&state, id, Viewer::User(user.id), ObjectRole::Viewer).await?;
    if item.owner_id != user.id {
        item.folder_id = None;
        item.pinned = false;
    }
    let chat = match item.chat_id {
        Some(chat_id) => repo::find_chat(&state.db, chat_id)
            .await
            .map_err(ApiError::db)?,
        None => None,
    };
    let working = match chat.as_ref() {
        Some(chat) => state.pi.is_busy(chat.id).await,
        None => false,
    };
    Ok(Json(item_view(&item, chat.as_ref(), working)))
}

pub async fn folders(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ChatFolder>>, ApiError> {
    let user = access::member(&state, &headers).await?;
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
        return Err(ApiError::bad_request("empty folder name"));
    }
    let user = access::member(&state, &headers).await?;
    let item = match (request.item_id, request.chat_id) {
        (Some(id), _) => {
            Some(item_for(&state, id, Viewer::User(user.id), ObjectRole::Owner).await?)
        }
        (None, Some(id)) => {
            let chat = chat_for(&state, id, &Caller::User(user.id), ObjectRole::Owner).await?;
            Some(
                repo::panel_item_for_chat(&state.db, chat.id)
                    .await
                    .map_err(ApiError::db)?
                    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "chat item not found"))?,
            )
        }
        (None, None) => None,
    };
    let folder = repo::create_folder(&state.db, user.id, name)
        .await
        .map_err(ApiError::db)?;
    if let Some(item) = item {
        repo::set_panel_item_folder(&state.db, item.id, Some(folder.id))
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
    let user = access::member(&state, &headers).await?;
    let item = repo::find_panel_item(&state.db, id)
        .await
        .map_err(ApiError::db)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "panel item not found"))?;
    let (kind, object_id) = permissions::item_object(&item);
    let role = permissions::role_for(&state.db, &kind, object_id, Viewer::User(user.id))
        .await
        .map_err(ApiError::db)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "panel item not found"))?;
    if (request.title.is_some() || request.folder_id.is_some() || request.pinned.is_some())
        && !role.can_write()
    {
        return Err(ApiError::forbidden("this item is read-only for you"));
    }
    if (request.folder_id.is_some() || request.pinned.is_some()) && !role.can_share() {
        return Err(ApiError::forbidden(
            "only the owner can change the sidebar item",
        ));
    }
    let mut item = item;

    if let Some(title) = request.title {
        let title = title.trim();
        if title.is_empty() {
            return Err(ApiError::bad_request("an item needs a name"));
        }
        // A chat item is named by its conversation; an object keeps its own title even when a
        // hidden chat sits behind it.
        if item.kind == "chat"
            && let Some(chat_id) = item.chat_id
        {
            repo::update_chat_title(&state.db, chat_id, Some(title))
                .await
                .map_err(ApiError::db)?;
        } else {
            item = repo::update_panel_item_title(&state.db, item.id, title)
                .await
                .map_err(ApiError::db)?;
        }
    }
    if let Some(folder_id) = request.folder_id {
        if let Some(folder_id) = folder_id {
            repo::find_folder(&state.db, folder_id)
                .await
                .map_err(ApiError::db)?
                .filter(|folder| folder.owner_id == user.id)
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "folder not found"))?;
        }
        item = repo::set_panel_item_folder(&state.db, item.id, folder_id)
            .await
            .map_err(ApiError::db)?;
    }
    if let Some(pinned) = request.pinned {
        item = repo::set_panel_item_pinned(&state.db, item.id, pinned)
            .await
            .map_err(ApiError::db)?;
    }

    let chat = match item.chat_id {
        Some(chat_id) => repo::find_chat(&state.db, chat_id)
            .await
            .map_err(ApiError::db)?,
        None => None,
    };
    let working = match chat.as_ref() {
        Some(chat) => state.pi.is_busy(chat.id).await,
        None => false,
    };
    Ok(Json(item_view(&item, chat.as_ref(), working)))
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
    let user = access::member(&state, &headers).await?;
    let chat = repo::create_chat(
        &state.db,
        user.id,
        &Uuid::new_v4().to_string(),
        &Uuid::new_v4().to_string(),
        title.as_deref(),
    )
    .await
    .map_err(ApiError::db)?;
    let item = repo::create_chat_item(&state.db, &chat)
        .await
        .map_err(ApiError::db)?;
    emit_chat_created(&state, &user, &chat);
    Ok((
        StatusCode::CREATED,
        Json(item_view(&item, Some(&chat), false)),
    )
        .into_response())
}

/// `chat.created`, in a task of its own, like `turn.settled`.
fn emit_chat_created(state: &AppState, user: &app_user::Model, chat: &chat::Model) {
    let state = state.clone();
    let caller = plugin_engine::caller(user);
    let access = caller.access;
    let chat_ref = ChatRef {
        id: chat.id,
        owner_id: chat.owner_id,
        title: chat.title.clone(),
    };
    let chat_id = chat.id;
    tokio::spawn(async move {
        if let Err(error) = state
            .plugins
            .emit(
                &icarus_plugin_api::Event::ChatCreated { chat: chat_id },
                Some(caller),
                access,
                Some(chat_ref),
            )
            .await
        {
            tracing::error!(error = %error, "chat.created");
        }
    });
}

pub async fn detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<ChatDetail>, ApiError> {
    let caller = optional_caller(&state, &headers).await?;
    let chat = chat_for(&state, id, &caller, ObjectRole::Viewer).await?;
    // Before the history: a turn that ends between the two calls has already saved its answer,
    // and a turn that runs gets joined through its live event log.
    let working = state.pi.is_busy(chat.id).await;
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
        working,
    }))
}

/// A panel that reloaded while pi is answering: the events it missed, then the live ones.
/// No live turn (the answer just landed) is `204` and the panel reads the history instead.
pub async fn events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let caller = optional_caller(&state, &headers).await?;
    let chat = chat_for(&state, id, &caller, ObjectRole::Viewer).await?;
    let Some(live) = state.pi.live_turn(chat.id).await else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    let (tx, rx) = mpsc::unbounded_channel::<ChatEvent>();
    let (seen, later) = live.attach();
    tokio::spawn(relay(seen, later, tx));
    Ok(sse(rx))
}

/// One turn: text deltas and the final `done` leave as SSE events.
pub async fn send(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(request): Json<SendMessageRequest>,
) -> Result<Response, ApiError> {
    let text = request.text.trim().to_owned();
    if text.is_empty() && request.attachment_ids.is_empty() {
        return Err(ApiError::bad_request("empty message"));
    }
    let caller = optional_caller(&state, &headers).await?;
    let chat = chat_for(&state, id, &caller, ObjectRole::Editor).await?;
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
                .unwrap_or("Attachment")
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
                ApiError::new(StatusCode::BAD_REQUEST, format!("attachment file: {error}"))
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

    let turn = state.pi.try_turn(chat.id).await.ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "a reply is already running in this chat",
        )
    })?;
    // The message is stored before pi answers: a reload during the turn must not lose it.
    let live = state.pi.open_live_turn(chat.id).await;
    if let Err(error) = repo::append_user_message(&state.db, chat.id, &prompt).await {
        state.pi.finish_live_turn(chat.id).await;
        return Err(ApiError::db(error));
    }
    let session = match state.pi.session(&state.db, &chat).await {
        Ok(session) => session,
        Err(error) => {
            state.pi.finish_live_turn(chat.id).await;
            tracing::error!(error = %error, "starting the pi container");
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("the pi container did not start: {error:#}"),
            ));
        }
    };
    Ok(stream(
        state,
        session,
        chat.id,
        prompt,
        images,
        attachment_ids,
        turn,
        live,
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
    live: std::sync::Arc<LiveTurn>,
) -> Response {
    let (tx, rx) = mpsc::unbounded_channel::<ChatEvent>();
    let (seen, later) = live.attach();
    tokio::spawn(relay(seen, later, tx));
    tokio::spawn(async move {
        let turn = turn;
        let events = live.clone();
        let result = session
            .run_turn(&state.db, &prompt, &images, |event| {
                events.publish(LiveEvent::Turn(event));
            })
            .await;
        if result.is_ok() && !attachment_ids.is_empty() {
            match repo::last_user_seq(&state.db, chat_id).await {
                Ok(Some(seq)) => {
                    if let Err(error) =
                        repo::bind_attachments(&state.db, chat_id, &attachment_ids, seq).await
                    {
                        tracing::error!(error = %error, "attaching files to the message");
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::error!(error = %error, "seq of the message with attachments")
                }
            }
        }
        let finished = result.is_ok();
        let event = match result {
            Ok(_) => LiveEvent::Done,
            Err(error) => {
                tracing::error!(error = %error, "pi turn");
                LiveEvent::Error(format!("{error:#}"))
            }
        };
        live.publish(event);
        // Remove the log while the turn still holds the chat: the next turn opens its own.
        state.pi.finish_live_turn(chat_id).await;
        // Release the turn before `done`: after the answer the panel immediately asks for the
        // chat list and must not see itself as "busy".
        drop(turn);
        if finished {
            emit_turn_settled(&state, chat_id);
        }
    });
    sse(rx)
}

/// Follow a live turn to its SSE stream: first what already happened, then what still arrives.
async fn relay(
    seen: Vec<LiveEvent>,
    mut later: broadcast::Receiver<LiveEvent>,
    tx: mpsc::UnboundedSender<ChatEvent>,
) {
    for event in seen {
        let finished = event.is_finished();
        let _ = tx.send(chat_event(event));
        if finished {
            return;
        }
    }
    loop {
        match later.recv().await {
            Ok(event) => {
                let finished = event.is_finished();
                let _ = tx.send(chat_event(event));
                if finished {
                    return;
                }
            }
            Err(broadcast::error::RecvError::Lagged(lost)) => {
                let _ = tx.send(ChatEvent::Error {
                    message: format!("{lost} events lost"),
                });
                return;
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

fn chat_event(event: LiveEvent) -> ChatEvent {
    match event {
        LiveEvent::Turn(TurnEvent::Text(text)) => ChatEvent::Delta { text },
        LiveEvent::Turn(TurnEvent::Thinking(text)) => ChatEvent::ThinkingDelta { text },
        LiveEvent::Turn(TurnEvent::ToolStart { id, name, arg }) => {
            ChatEvent::ToolStart { id, name, arg }
        }
        LiveEvent::Turn(TurnEvent::ToolEnd {
            id,
            result,
            is_error,
        }) => ChatEvent::ToolEnd {
            id,
            result,
            is_error,
        },
        LiveEvent::Done => ChatEvent::Done,
        LiveEvent::Error(message) => ChatEvent::Error { message },
    }
}

fn sse(rx: mpsc::UnboundedReceiver<ChatEvent>) -> Response {
    let stream = UnboundedReceiverStream::new(rx).map(|event| {
        let data = serde_json::to_string(&event).unwrap_or_default();
        Ok::<_, Infallible>(Event::default().data(data))
    });
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// `turn.settled`, in a task of its own: a slow plugin must never hold the answer back.
fn emit_turn_settled(state: &AppState, chat_id: Uuid) {
    let state = state.clone();
    tokio::spawn(async move {
        let Ok(Some(chat)) = repo::find_chat(&state.db, chat_id).await else {
            return;
        };
        let user = repo::find_user(&state.db, chat.owner_id)
            .await
            .ok()
            .flatten()
            .map(|user| plugin_engine::caller(&user));
        let access = user
            .as_ref()
            .map(|user| user.access)
            .unwrap_or(Access::Admin);
        let chat_ref = ChatRef {
            id: chat.id,
            owner_id: chat.owner_id,
            title: chat.title.clone(),
        };
        if let Err(error) = state
            .plugins
            .emit(
                &icarus_plugin_api::Event::TurnSettled { chat: chat_id },
                user,
                access,
                Some(chat_ref),
            )
            .await
        {
            tracing::error!(error = %error, "turn.settled");
        }
    });
}

/// A panel row from its item and, for a chat item, the conversation behind it.
fn item_view(item: &panel_item::Model, chat: Option<&chat::Model>, working: bool) -> ChatSummary {
    let from_chat = item.kind == "chat";
    let title = match chat.filter(|_| from_chat) {
        Some(chat) => title_of_chat(chat),
        None => item
            .title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or("Untitled")
            .to_owned(),
    };
    ChatSummary {
        id: item.id.to_string(),
        kind: item.kind.clone(),
        plugin: item.plugin.clone(),
        chat_id: item.chat_id.map(|id| id.to_string()),
        icon: item.icon.clone(),
        title,
        unread: chat.filter(|_| from_chat).is_some_and(|chat| chat.unread),
        working: working && from_chat,
        pinned: item.pinned,
        folder_id: item.folder_id.map(|id| id.to_string()),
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
        .unwrap_or("New chat")
        .to_owned()
}

/// Build the feed from the pi snapshot: each turn is one assistant message with
/// reasoning and tool calls, not a pile of separate messages.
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
                        error: None,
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

/// One turn between user messages.
struct Turn {
    first_ts: i64,
    last_ts: i64,
    /// Texts of the individual assistant messages; the last one is the final answer.
    texts: Vec<String>,
    /// Real thinking parts from the model.
    thoughts: Vec<String>,
    tools: Vec<ChatTool>,
    tool_index: HashMap<String, usize>,
    /// Why the provider refused the turn, if it did.
    error: Option<String>,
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
            error: None,
        }
    }

    fn touch(&mut self, ts: i64) {
        self.first_ts = self.first_ts.min(ts);
        self.last_ts = self.last_ts.max(ts);
    }

    fn add_assistant(&mut self, row: &chat_message::Model, ts: i64) {
        self.touch(ts);
        // A refused turn has no content, only the reason the provider gave.
        if let Some(error) = row.payload["errorMessage"].as_str() {
            self.error = Some(error.to_owned());
        }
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
                "error".to_owned()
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
    if turn.texts.is_empty()
        && turn.thoughts.is_empty()
        && turn.tools.is_empty()
        && turn.error.is_none()
    {
        return;
    }
    // The final answer is the text of the last assistant message; everything that came
    // before it comments the tool calls, so we hide it in thinking.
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
            tool.error = Some("the tool did not finish".to_owned());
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
        error: turn.error,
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

/// Strip the service note with file paths from the message text.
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

/// pi may report seconds instead of milliseconds — we normalize to milliseconds.
fn normalize_timestamp(timestamp: i64) -> i64 {
    if timestamp < 1_000_000_000_000 {
        timestamp * 1000
    } else {
        timestamp
    }
}

/// Upload files into the chat. They are attached to the message on send.
pub async fn upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    mut multipart: Multipart,
) -> Result<Json<Vec<ChatAttachment>>, ApiError> {
    let caller = optional_caller(&state, &headers).await?;
    let chat = chat_for(&state, id, &caller, ObjectRole::Editor).await?;
    let dir = attachment_dir(&state, chat.id);
    tokio::fs::create_dir_all(&dir).await.map_err(|error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("attachment directory: {error}"),
        )
    })?;

    let mut out = Vec::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|error| ApiError::bad_request(format!("multipart: {error}")))?
    {
        let name = clean_file_name(field.file_name().unwrap_or("file"));
        let mime = field
            .content_type()
            .map(str::to_owned)
            .filter(|mime| !mime.is_empty())
            .unwrap_or_else(|| "application/octet-stream".to_owned());
        let bytes = field
            .bytes()
            .await
            .map_err(|error| ApiError::bad_request(format!("file {name}: {error}")))?;
        if bytes.is_empty() {
            continue;
        }
        let id = Uuid::new_v4();
        tokio::fs::write(attachment_path(&state, chat.id, id), &bytes)
            .await
            .map_err(|error| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("saving the attachment: {error}"),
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
        return Err(ApiError::bad_request("no files came in"));
    }
    Ok(Json(out))
}

/// Serve an attachment file. Images inline, the rest as a download.
pub async fn download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let caller = optional_caller(&state, &headers).await?;
    let attachment = repo::find_attachment(&state.db, id)
        .await
        .map_err(ApiError::db)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "attachment not found"))?;
    chat_for(&state, attachment.chat_id, &caller, ObjectRole::Viewer)
        .await
        .map_err(|_| ApiError::new(StatusCode::NOT_FOUND, "attachment not found"))?;
    let bytes = tokio::fs::read(attachment_path(&state, attachment.chat_id, attachment.id))
        .await
        .map_err(|error| {
            ApiError::new(StatusCode::NOT_FOUND, format!("attachment file: {error}"))
        })?;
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

/// The chat was opened — the reply is no longer unread.
pub async fn mark_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let caller = optional_caller(&state, &headers).await?;
    let chat = chat_for(&state, id, &caller, ObjectRole::Viewer).await?;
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

/// SVG and other active content does not go into `image`: it is served as a file.
/// Otherwise a direct link to the attachment would be an XSS in the panel origin.
pub(crate) fn safe_image_mime(mime: &str) -> bool {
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
        "file".to_owned()
    } else {
        shorten(base, 180)
    }
}

/// The SSO proxy names the signed-in person; see [`access::person`].
pub(crate) async fn current_user(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<app_user::Model, ApiError> {
    access::person(&state.db, &state.config, headers).await
}

/// Who a chat request acts as: a signed-in person with panel access, or an anonymous visitor
/// on a public link. Guests are still refused before reaching an object.
enum Caller {
    Anonymous,
    User(Uuid),
}

impl Caller {
    fn viewer(&self) -> Viewer {
        match self {
            Self::Anonymous => Viewer::Anonymous,
            Self::User(id) => Viewer::User(*id),
        }
    }
}

async fn optional_caller(state: &AppState, headers: &HeaderMap) -> Result<Caller, ApiError> {
    match access::person_optional(&state.db, &state.config, headers).await? {
        Some(user) => {
            if access::level(&user) < Access::User {
                return Err(ApiError::forbidden(
                    "no access yet: an administrator has to grant it",
                ));
            }
            Ok(Caller::User(user.id))
        }
        None => Ok(Caller::Anonymous),
    }
}

async fn item_for(
    state: &AppState,
    id: Uuid,
    viewer: Viewer,
    needed: ObjectRole,
) -> Result<panel_item::Model, ApiError> {
    let item = repo::find_panel_item(&state.db, id)
        .await
        .map_err(ApiError::db)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "panel item not found"))?;
    let (kind, object_id) = permissions::item_object(&item);
    let role = permissions::role_for(&state.db, &kind, object_id, viewer)
        .await
        .map_err(ApiError::db)?;
    match role {
        Some(role) if role >= needed => Ok(item),
        Some(_) => Err(ApiError::forbidden(format!(
            "this item needs the `{}` access",
            needed.slug()
        ))),
        None => Err(ApiError::new(StatusCode::NOT_FOUND, "panel item not found")),
    }
}

async fn chat_for(
    state: &AppState,
    id: Uuid,
    caller: &Caller,
    needed: ObjectRole,
) -> Result<chat::Model, ApiError> {
    let chat = repo::find_chat(&state.db, id)
        .await
        .map_err(ApiError::db)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "chat not found"))?;
    let role = permissions::role_for(&state.db, permissions::CHAT, chat.id, caller.viewer())
        .await
        .map_err(ApiError::db)?;
    match role {
        Some(role) if role >= needed => Ok(chat),
        Some(_) => Err(ApiError::forbidden(format!(
            "this chat needs the `{}` access",
            needed.slug()
        ))),
        None => Err(ApiError::new(StatusCode::NOT_FOUND, "chat not found")),
    }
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
