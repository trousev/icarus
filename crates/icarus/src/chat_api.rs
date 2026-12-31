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
use icarus_core::{
    Access, ChatAttachment, ChatDetail, ChatFolder, ChatMessage, ChatSummary, ChatTool,
    CommandInfo, CommandRequest, CommandResponse, ObjectRole, PanelEvent, PanelItemPage,
    PanelSnapshot,
};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::{broadcast, mpsc};
use tokio_stream::{StreamExt, wrappers::UnboundedReceiverStream};
use uuid::Uuid;

use crate::{
    access,
    api_error::ApiError,
    channel::{self, ATTACHMENT_NOTE},
    commands,
    config::Config,
    entity::{
        app_user, chat, chat_attachment, chat_folder, chat_message, panel_item, panel_item_state,
    },
    http::AppState,
    panel_events::{self, ItemChange, Subscription},
    permissions::{self, Viewer},
    pi::{LiveEvent, MAX_QUEUE, QueueFull, TurnEvent, content_text, shorten, tool_arg},
    repo,
    telegram::topics,
};

#[derive(Deserialize)]
pub struct CreateChatRequest {
    #[serde(default)]
    title: Option<String>,
    /// Start a private conversation: files and memory are read-only.
    #[serde(default)]
    private: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendMessageRequest {
    #[serde(default)]
    text: String,
    /// Files uploaded before sending; they get attached to this message.
    #[serde(default)]
    attachment_ids: Vec<Uuid>,
    /// `queue` (the default while busy) or `interrupt` (stop the reply and run this next).
    #[serde(default)]
    mode: Option<String>,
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
pub struct UpdateFolderRequest {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    collapsed: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteFolderResponse {
    ok: bool,
    id: String,
    moved_chats: u64,
}

fn clean_folder_name(raw: &str) -> Result<String, ApiError> {
    repo::clean_folder_name(raw).map_err(ApiError::bad_request)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateChatRequest {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    pinned: Option<bool>,
    #[serde(default)]
    archived: Option<bool>,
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

const DEFAULT_PAGE_SIZE: usize = 30;
const MAX_PAGE_SIZE: usize = 100;

#[derive(Deserialize, Default)]
pub struct ListQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    archived: Option<bool>,
    #[serde(default)]
    folder: Option<String>,
    #[serde(default)]
    pinned: Option<bool>,
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<PanelItemPage>, ApiError> {
    collect(state, headers, false, &query).await
}

/// `GET /api/chats`: only chat items, for a caller that asks for conversations rather than for
/// the panel's whole list of objects.
pub async fn chats(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<PanelItemPage>, ApiError> {
    collect(state, headers, true, &query).await
}

fn parse_cursor(raw: &str) -> Result<(i64, Uuid), ApiError> {
    let (millis, id) = raw
        .split_once(':')
        .ok_or_else(|| ApiError::bad_request("invalid cursor"))?;
    let millis = millis
        .parse::<i64>()
        .map_err(|_| ApiError::bad_request("invalid cursor"))?;
    let id = Uuid::parse_str(id).map_err(|_| ApiError::bad_request("invalid cursor"))?;
    Ok((millis, id))
}

async fn collect(
    state: AppState,
    headers: HeaderMap,
    only_chats: bool,
    query: &ListQuery,
) -> Result<Json<PanelItemPage>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_PAGE_SIZE)
        .clamp(1, MAX_PAGE_SIZE);
    let cursor = query
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .map(parse_cursor)
        .transpose()?;
    let folder = query
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty());
    let page = collect_page(
        &state,
        &user,
        only_chats,
        PageFilters {
            needle: &query.q,
            archived: query.archived,
            folder,
            pinned: query.pinned,
        },
        cursor,
        limit,
    )
    .await?;
    Ok(Json(page))
}

#[derive(Default)]
struct PageFilters<'a> {
    needle: &'a str,
    archived: Option<bool>,
    folder: Option<&'a str>,
    pinned: Option<bool>,
}

async fn collect_page(
    state: &AppState,
    user: &app_user::Model,
    only_chats: bool,
    filters: PageFilters<'_>,
    cursor: Option<(i64, Uuid)>,
    limit: usize,
) -> Result<PanelItemPage, ApiError> {
    let mut out =
        collect_visible(state, user, only_chats, filters.needle, filters.archived).await?;
    if let Some(folder) = filters.folder {
        out.retain(|(_, _, item)| {
            !item.pinned && !item.archived && item.folder_id.as_deref() == Some(folder)
        });
    }
    if let Some(pinned) = filters.pinned {
        out.retain(|(_, _, item)| item.pinned == pinned && !item.archived);
    }
    let pinned_count = out
        .iter()
        .filter(|(_, _, item)| item.pinned && !item.archived)
        .count();
    let archived_count = out.iter().filter(|(_, _, item)| item.archived).count();
    if let Some((cursor_millis, cursor_id)) = cursor {
        out.retain(|(millis, id, _)| {
            *millis < cursor_millis || (*millis == cursor_millis && *id < cursor_id)
        });
    }
    let has_more = out.len() > limit;
    let page: Vec<_> = out.into_iter().take(limit).collect();
    let next_cursor = if has_more {
        page.last().map(|(millis, id, _)| format!("{millis}:{id}"))
    } else {
        None
    };
    Ok(PanelItemPage {
        items: page.into_iter().map(|(_, _, view)| view).collect(),
        next_cursor,
        pinned_count,
        archived_count,
    })
}

async fn collect_visible(
    state: &AppState,
    user: &app_user::Model,
    only_chats: bool,
    needle: &str,
    archived: Option<bool>,
) -> Result<Vec<(i64, Uuid, ChatSummary)>, ApiError> {
    let needle = repo::normalize_search(needle);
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
    let states = repo::panel_item_states_for_user(&state.db, user.id)
        .await
        .map_err(ApiError::db)?;

    let mut matched_chats = HashSet::new();
    if !needle.is_empty() {
        let chat_ids: Vec<Uuid> = visible
            .iter()
            .filter(|item| item.kind == "chat")
            .filter_map(|item| item.chat_id)
            .collect();
        if !chat_ids.is_empty() {
            matched_chats.extend(
                repo::chat_ids_matching_search(&state.db, &chat_ids, &needle)
                    .await
                    .map_err(ApiError::db)?,
            );
        }
    }

    let chat_ids: Vec<Uuid> = visible
        .iter()
        .filter(|item| !only_chats || item.kind == "chat")
        .filter_map(|item| item.chat_id)
        .collect();
    let chats = repo::find_chats(&state.db, &chat_ids)
        .await
        .map_err(ApiError::db)?;

    let mut out = Vec::with_capacity(visible.len());
    for item in visible {
        if only_chats && item.kind != "chat" {
            continue;
        }
        let chat = item.chat_id.and_then(|id| chats.get(&id));
        let working = match item.chat_id {
            Some(id) => state.pi.is_busy(id).await,
            None => false,
        };
        let layout = states.get(&item.id);
        if archived.is_some_and(|archived| layout.is_some_and(|state| state.archived) != archived) {
            continue;
        }
        let touched = repo::item_touched(item, chat);
        let view = item_view(
            item,
            layout,
            item.owner_id != user.id,
            chat,
            working,
            touched.timestamp_millis(),
        );
        let title_matches = repo::normalize_search(&view.title).contains(&needle);
        let message_matches =
            item.kind == "chat" && item.chat_id.is_some_and(|id| matched_chats.contains(&id));
        if !needle.is_empty() && !title_matches && !message_matches {
            continue;
        }
        out.push((touched.timestamp_millis(), item.id, view));
    }
    out.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
    Ok(out)
}

/// Visible items per folder for one person. A state row for an object whose grant was revoked
/// must not inflate the count of an otherwise empty folder.
async fn visible_folder_counts(
    state: &AppState,
    user: &app_user::Model,
) -> Result<HashMap<Uuid, i64>, ApiError> {
    let mut counts = HashMap::new();
    for (_, _, item) in collect_visible(state, user, false, "", None).await? {
        if item.archived || item.pinned {
            continue;
        }
        let Some(folder_id) = item
            .folder_id
            .as_deref()
            .and_then(|raw| Uuid::parse_str(raw).ok())
        else {
            continue;
        };
        *counts.entry(folder_id).or_insert(0) += 1;
    }
    Ok(counts)
}

async fn snapshot_folders(
    state: &AppState,
    user: &app_user::Model,
) -> Result<Vec<ChatFolder>, ApiError> {
    let folders = repo::list_folders(&state.db, user.id)
        .await
        .map_err(ApiError::db)?;
    let counts = visible_folder_counts(state, user).await?;
    Ok(folders
        .iter()
        .map(|folder| folder_view(folder, *counts.get(&folder.id).unwrap_or(&0)))
        .collect())
}

/// `GET /api/panel/status`: the first page of the sidebar as one consistent snapshot plus the
/// bulletin cursor that resumes `/api/panel/events`. Further pages use the same cursor as
/// `/api/panel/items`.
pub async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<PanelSnapshot>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let mark = state.panel.seq();
    let page = collect_page(
        &state,
        &user,
        false,
        PageFilters::default(),
        None,
        DEFAULT_PAGE_SIZE,
    )
    .await?;
    let folders = snapshot_folders(&state, &user).await?;
    Ok(Json(PanelSnapshot {
        items: page.items,
        folders,
        cursor: state.panel.cursor(mark),
        next_cursor: page.next_cursor,
        pinned_count: page.pinned_count,
        archived_count: page.archived_count,
    }))
}

#[derive(Deserialize, Default)]
pub struct EventsQuery {
    #[serde(default)]
    since: Option<String>,
}

/// `GET /api/panel/events`: the cross-chat bulletin. Only this person's events ever leave;
/// a valid cursor replays the resident tail, otherwise the stream starts with a full snapshot.
pub async fn bulletin_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<EventsQuery>,
) -> Result<Response, ApiError> {
    let user = access::member(&state, &headers).await?;
    let resume = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            query
                .since
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        });
    let bus = state.panel.clone();
    let (initial, live) = match bus.subscribe(user.id, resume.as_deref()) {
        Subscription::Replay { events, live } => (events, Some(live)),
        Subscription::Snapshot { mark, live } => {
            let page = collect_page(
                &state,
                &user,
                false,
                PageFilters::default(),
                None,
                DEFAULT_PAGE_SIZE,
            )
            .await?;
            let folders = snapshot_folders(&state, &user).await?;
            let snapshot = PanelEvent::Snapshot {
                seq: mark,
                cursor: bus.cursor(mark),
                items: page.items,
                folders,
                next_cursor: page.next_cursor,
                pinned_count: page.pinned_count,
                archived_count: page.archived_count,
            };
            (vec![snapshot], Some(live))
        }
    };
    let (tx, rx) = mpsc::unbounded_channel::<PanelEvent>();
    for event in initial {
        let _ = tx.send(event);
    }
    if let Some(mut live) = live {
        let user_id = user.id;
        let tx = tx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tx.closed() => break,
                    received = live.recv() => match received {
                        Ok(envelope) => {
                            if envelope.audience.contains(&user_id) {
                                let _ = tx.send(envelope.event);
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => break,
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                }
            }
        });
    }
    let bus_for_ids = bus.clone();
    let stream = UnboundedReceiverStream::new(rx).map(move |event| {
        let id = match &event {
            PanelEvent::Snapshot { cursor, .. } => cursor.clone(),
            _ => bus_for_ids.cursor(event.seq()),
        };
        let data = serde_json::to_string(&event).unwrap_or_default();
        Ok::<_, Infallible>(Event::default().id(id).data(data))
    });
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response())
}

pub async fn item(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<ChatSummary>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let item = item_for(&state, id, Viewer::User(user.id), ObjectRole::Viewer).await?;
    let layout = repo::panel_item_state(&state.db, item.id, user.id)
        .await
        .map_err(ApiError::db)?;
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
    let touched = repo::item_touched(&item, chat.as_ref());
    Ok(Json(item_view(
        &item,
        layout.as_ref(),
        item.owner_id != user.id,
        chat.as_ref(),
        working,
        touched.timestamp_millis(),
    )))
}

pub async fn folders(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ChatFolder>>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let folders = repo::list_folders(&state.db, user.id)
        .await
        .map_err(ApiError::db)?;
    let counts = visible_folder_counts(&state, &user).await?;
    Ok(Json(
        folders
            .iter()
            .map(|folder| folder_view(folder, *counts.get(&folder.id).unwrap_or(&0)))
            .collect(),
    ))
}

pub async fn create_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateFolderRequest>,
) -> Result<Response, ApiError> {
    let user = access::member(&state, &headers).await?;
    let name = clean_folder_name(&request.name)?;
    let item = match (request.item_id, request.chat_id) {
        (Some(id), _) => {
            Some(item_for(&state, id, Viewer::User(user.id), ObjectRole::Viewer).await?)
        }
        (None, Some(id)) => {
            let chat = chat_for(&state, id, &Caller::User(user.id), ObjectRole::Viewer).await?;
            Some(
                repo::panel_item_for_chat(&state.db, chat.id)
                    .await
                    .map_err(ApiError::db)?
                    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "chat item not found"))?,
            )
        }
        (None, None) => None,
    };
    let has_item = item.is_some();
    let folder = repo::create_folder(&state.db, user.id, &name)
        .await
        .map_err(ApiError::db)?;
    let view = folder_view(&folder, i64::from(has_item));
    panel_events::emit_folder_created(&state.panel, user.id, &view);
    if let Some(item) = item {
        repo::set_panel_item_folder(&state.db, user.id, item.id, Some(folder.id))
            .await
            .map_err(ApiError::db)?;
        announce_item_to_user(&state, user.id, item.id, ItemChange::Folder).await;
    }
    Ok((StatusCode::CREATED, Json(view)).into_response())
}

/// Rename a folder or store whether it is collapsed. The caller must own the folder.
pub async fn update_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(request): Json<UpdateFolderRequest>,
) -> Result<Json<ChatFolder>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let folder = repo::find_folder(&state.db, id)
        .await
        .map_err(ApiError::db)?
        .filter(|folder| folder.owner_id == user.id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "folder not found"))?;
    if request.name.is_none() && request.collapsed.is_none() {
        return Err(ApiError::bad_request("nothing to change"));
    }
    let name = request.name.as_deref().map(clean_folder_name).transpose()?;
    let folder = repo::update_folder(
        &state.db,
        folder.id,
        user.id,
        name.as_deref(),
        request.collapsed,
    )
    .await
    .map_err(|error| match error {
        sea_orm::DbErr::RecordNotFound(_) => {
            ApiError::new(StatusCode::NOT_FOUND, "folder not found")
        }
        error => ApiError::db(error),
    })?;
    let count = visible_folder_counts(&state, &user)
        .await?
        .get(&folder.id)
        .copied()
        .unwrap_or(0);
    let view = folder_view(&folder, count);
    panel_events::emit_folder_updated(&state.panel, user.id, &view);
    Ok(Json(view))
}

/// Delete a folder. Its items return to the inbox; their history is untouched.
pub async fn delete_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<DeleteFolderResponse>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let folder = repo::find_folder(&state.db, id)
        .await
        .map_err(ApiError::db)?
        .filter(|folder| folder.owner_id == user.id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "folder not found"))?;
    let folder_id = folder.id.to_string();
    let moved_chats = collect_visible(&state, &user, false, "", None)
        .await?
        .into_iter()
        .filter(|(_, _, item)| item.folder_id.as_deref() == Some(folder_id.as_str()))
        .count() as u64;
    // Clear every personal state row in the folder, including objects whose grant was revoked.
    repo::delete_folder(&state.db, folder.id, user.id)
        .await
        .map_err(|error| match error {
            sea_orm::DbErr::RecordNotFound(_) => {
                ApiError::new(StatusCode::NOT_FOUND, "folder not found")
            }
            error => ApiError::db(error),
        })?;
    panel_events::emit_folder_removed(&state.panel, user.id, folder.id);
    panel_events::emit_resync(&state.panel, user.id);
    Ok(Json(DeleteFolderResponse {
        ok: true,
        id: folder.id.to_string(),
        moved_chats,
    }))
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
    if request.title.is_some() && !role.can_write() {
        return Err(ApiError::forbidden("this item is read-only for you"));
    }
    let mut item = item;
    let mut changed = Vec::new();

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
            topics::spawn_title_change(&state.config, &state.keys, &state.db, chat_id, title).await;
        } else {
            item = repo::update_panel_item_title(&state.db, item.id, title)
                .await
                .map_err(ApiError::db)?;
        }
        changed.push(if item.kind == "chat" {
            ItemChange::Title
        } else {
            ItemChange::Object
        });
    }
    if let Some(folder_id) = request.folder_id {
        if let Some(folder_id) = folder_id {
            repo::find_folder(&state.db, folder_id)
                .await
                .map_err(ApiError::db)?
                .filter(|folder| folder.owner_id == user.id)
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "folder not found"))?;
        }
        repo::set_panel_item_folder(&state.db, user.id, item.id, folder_id)
            .await
            .map_err(ApiError::db)?;
        changed.push(ItemChange::Folder);
    }
    if let Some(pinned) = request.pinned {
        repo::set_panel_item_pinned(&state.db, user.id, item.id, pinned)
            .await
            .map_err(ApiError::db)?;
        changed.push(ItemChange::Pinned);
    }
    if let Some(archived) = request.archived {
        let was_archived = repo::panel_item_state(&state.db, item.id, user.id)
            .await
            .map_err(ApiError::db)?
            .is_some_and(|state| state.archived);
        repo::set_panel_item_archived(&state.db, user.id, item.id, archived)
            .await
            .map_err(ApiError::db)?;
        changed.push(ItemChange::Archived);
        if archived
            && !was_archived
            && item.kind == "chat"
            && item.owner_id == user.id
            && let Some(chat_id) = item.chat_id
        {
            topics::spawn_archive(&state.config, &state.keys, &state.db, chat_id).await;
        }
    }
    for change in changed {
        if matches!(
            change,
            ItemChange::Archived | ItemChange::Folder | ItemChange::Pinned
        ) {
            announce_item_to_user(&state, user.id, item.id, change).await;
        } else {
            announce_item(&state, item.id, change).await;
        }
    }
    let layout = repo::panel_item_state(&state.db, item.id, user.id)
        .await
        .map_err(ApiError::db)?;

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
    let touched = repo::item_touched(&item, chat.as_ref());
    Ok(Json(item_view(
        &item,
        layout.as_ref(),
        item.owner_id != user.id,
        chat.as_ref(),
        working,
        touched.timestamp_millis(),
    )))
}

pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<CreateChatRequest>>,
) -> Result<Response, ApiError> {
    let (title, private) = body
        .map(|Json(request)| {
            (
                request
                    .title
                    .map(|title| title.trim().to_owned())
                    .filter(|title| !title.is_empty()),
                request.private,
            )
        })
        .unwrap_or((None, false));
    let user = access::member(&state, &headers).await?;
    let conversation = Uuid::new_v4().to_string();
    let session = Uuid::new_v4().to_string();
    let chat = if private {
        repo::create_private_chat(
            &state.db,
            user.id,
            &conversation,
            &session,
            title.as_deref(),
        )
        .await
    } else {
        repo::create_chat(
            &state.db,
            user.id,
            &conversation,
            &session,
            title.as_deref(),
        )
        .await
    }
    .map_err(ApiError::db)?;
    let item = repo::create_chat_item(&state.db, &chat)
        .await
        .map_err(ApiError::db)?;
    announce_item(&state, item.id, ItemChange::Created).await;
    emit_chat_created(&state, &user, &chat);
    Ok((
        StatusCode::CREATED,
        Json(item_view(
            &item,
            None,
            false,
            Some(&chat),
            false,
            chat.updated_at.timestamp_millis(),
        )),
    )
        .into_response())
}

fn emit_chat_created(state: &AppState, user: &app_user::Model, chat: &chat::Model) {
    channel::emit_chat_created(state, user, chat);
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
    let turn_state = state.pi.chat_state(chat.id);
    let rows = repo::chat_history_for_display(&state.db, chat.id)
        .await
        .map_err(ApiError::db)?;
    let attachments = repo::attachments_for_chat(&state.db, chat.id)
        .await
        .map_err(ApiError::db)?;
    Ok(Json(ChatDetail {
        id: chat.id.to_string(),
        title: title_of_chat(&chat),
        messages: history(&rows, &attachments),
        working: turn_state.working,
        stopping: turn_state.stopping,
        queue: turn_state.queue,
        private: chat.private,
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

/// One turn: text deltas and the final `done` leave as SSE events. While a reply is
/// running the message goes into the queue and the answer is `202` with the new chat state;
/// `mode: "interrupt"` puts it first and stops the running reply.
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
    if chat.read_only {
        return Err(ApiError::forbidden("this chat is read-only"));
    }
    let chat_id = chat.id;
    let interrupt = request.mode.as_deref() == Some("interrupt");
    match channel::start_turn(
        &state,
        channel::TurnRequest {
            chat,
            channel: channel::WEB,
            text: text.clone(),
            attachment_ids: request.attachment_ids.clone(),
        },
        None,
    )
    .await
    {
        Ok(run) => {
            let (tx, rx) = mpsc::unbounded_channel::<ChatEvent>();
            let (seen, later) = run.live.attach();
            tokio::spawn(relay(seen, later, tx));
            Ok(sse(rx))
        }
        Err(channel::TurnError::Busy) => {
            let queued = if interrupt {
                state
                    .pi
                    .enqueue_front(chat_id, text, request.attachment_ids.clone())
            } else {
                state
                    .pi
                    .enqueue(chat_id, text, request.attachment_ids.clone())
            };
            let item = match queued {
                Ok(item) => item,
                Err(QueueFull) => {
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        format!("the queue is full ({MAX_QUEUE} messages)"),
                    ));
                }
            };
            if interrupt && let Err(error) = channel::abort_running(&state, chat_id).await {
                state.pi.remove_queued(chat_id, item.id);
                tracing::error!(error = %error, "stopping the turn for an interrupt");
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("could not stop the reply: {error:#}"),
                ));
            }
            channel::drain_queue(&state, chat_id).await;
            Ok((StatusCode::ACCEPTED, Json(state.pi.chat_state(chat_id))).into_response())
        }
        Err(error) => Err(turn_error(error)),
    }
}

/// Stop the running reply and clear the chat's queue.
pub async fn stop(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<icarus_core::StopResult>, ApiError> {
    let caller = optional_caller(&state, &headers).await?;
    let chat = chat_for(&state, id, &caller, ObjectRole::Editor).await?;
    if chat.read_only {
        return Err(ApiError::forbidden("this chat is read-only"));
    }
    channel::stop_chat(&state, chat.id)
        .await
        .map(Json)
        .map_err(|error| {
            tracing::error!(error = %error, "stopping the reply");
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("could not stop the reply: {error:#}"),
            )
        })
}

/// Remove one queued message.
pub async fn remove_queued(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, item_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<icarus_core::ChatTurnState>, ApiError> {
    let caller = optional_caller(&state, &headers).await?;
    let chat = chat_for(&state, id, &caller, ObjectRole::Editor).await?;
    if chat.read_only {
        return Err(ApiError::forbidden("this chat is read-only"));
    }
    if state.pi.remove_queued(chat.id, item_id).is_none() {
        return Err(ApiError::not_found("queued message not found"));
    }
    Ok(Json(state.pi.chat_state(chat.id)))
}

/// Stop the running reply and run this queued message next; the rest of the queue stays.
pub async fn send_queued_now(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, item_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    let caller = optional_caller(&state, &headers).await?;
    let chat = chat_for(&state, id, &caller, ObjectRole::Editor).await?;
    if chat.read_only {
        return Err(ApiError::forbidden("this chat is read-only"));
    }
    let Some((item, position)) = state.pi.promote_queued(chat.id, item_id) else {
        return Err(ApiError::not_found("queued message not found"));
    };
    if let Err(error) = channel::abort_running(&state, chat.id).await {
        state.pi.restore_queued_at(chat.id, item.id, position);
        tracing::error!(error = %error, "stopping the turn for a queued message");
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("could not stop the reply: {error:#}"),
        ));
    }
    channel::drain_queue(&state, chat.id).await;
    Ok((StatusCode::ACCEPTED, Json(state.pi.chat_state(chat.id))).into_response())
}

fn turn_error(error: channel::TurnError) -> ApiError {
    match error {
        channel::TurnError::Busy => ApiError::new(
            StatusCode::CONFLICT,
            "a reply is already running in this chat",
        ),
        channel::TurnError::BadRequest(message) => ApiError::bad_request(message),
        channel::TurnError::Database(error) => ApiError::db(error),
        channel::TurnError::Pi(error) => {
            tracing::error!(error = %error, "starting the pi container");
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("the pi container did not start: {error:#}"),
            )
        }
    }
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
        LiveEvent::Turn(TurnEvent::ToolUpdate {
            id,
            result,
            details,
        }) => ChatEvent::ToolUpdate {
            id,
            result,
            details,
        },
        LiveEvent::Turn(TurnEvent::ToolEnd {
            id,
            result,
            is_error,
            details,
        }) => ChatEvent::ToolEnd {
            id,
            result,
            is_error,
            details,
        },
        LiveEvent::Done => ChatEvent::Done,
        LiveEvent::Stopped => ChatEvent::Stopped,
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

/// Best-effort bulletin announce after a committed panel mutation.
async fn announce_item(state: &AppState, item_id: Uuid, change: ItemChange) {
    if let Err(error) = panel_events::emit_item(state, item_id, change).await {
        tracing::error!(error = %error, "panel bulletin");
    }
}

/// Best-effort bulletin announce of a personal sidebar layout change to its owner only.
async fn announce_item_to_user(state: &AppState, user: Uuid, item_id: Uuid, change: ItemChange) {
    if let Err(error) = panel_events::emit_item_for_user(state, user, item_id, change).await {
        tracing::error!(error = %error, "panel bulletin");
    }
}

async fn announce_chat(state: &AppState, chat_id: Uuid, change: ItemChange) {
    if let Err(error) = panel_events::emit_chat(state, chat_id, change).await {
        tracing::error!(error = %error, "panel bulletin");
    }
}

/// A panel row from its item and, for a chat item, the conversation behind it.
pub(crate) fn item_view(
    item: &panel_item::Model,
    layout: Option<&panel_item_state::Model>,
    shared_with_me: bool,
    chat: Option<&chat::Model>,
    working: bool,
    updated_at: i64,
) -> ChatSummary {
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
        pinned: layout.is_some_and(|state| state.pinned),
        archived: layout.is_some_and(|state| state.archived),
        scheduled: item.scheduled,
        folder_id: layout
            .and_then(|state| state.folder_id)
            .map(|id| id.to_string()),
        shared_with_me,
        channel: chat
            .filter(|_| from_chat)
            .map(|chat| chat.last_channel.clone()),
        private: from_chat && chat.is_some_and(|chat| chat.private),
        updated_at,
    }
}

fn folder_view(folder: &chat_folder::Model, item_count: i64) -> ChatFolder {
    ChatFolder {
        id: folder.id.to_string(),
        name: folder.name.clone(),
        collapsed: folder.collapsed,
        item_count,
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
                        command: None,
                        stopped: false,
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
            "clear" => {
                flush(&mut messages, turn.take());
                messages.push(ChatMessage {
                    role: "divider".to_owned(),
                    text: "clear".to_owned(),
                    ts: timestamp(row),
                    thinking: None,
                    thinking_seconds: None,
                    tools: Vec::new(),
                    attachments: Vec::new(),
                    error: None,
                    command: None,
                    stopped: false,
                });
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
    /// The person stopped the turn; the answer is partial.
    stopped: bool,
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
            stopped: false,
        }
    }

    fn touch(&mut self, ts: i64) {
        self.first_ts = self.first_ts.min(ts);
        self.last_ts = self.last_ts.max(ts);
    }

    fn add_assistant(&mut self, row: &chat_message::Model, ts: i64) {
        self.touch(ts);
        // `errorMessage` on an aborted row is only pi's "Request was aborted", not a refusal.
        if row.payload["stopReason"].as_str() == Some("error")
            && let Some(error) = row.payload["errorMessage"].as_str()
        {
            self.error = Some(error.to_owned());
        }
        if matches!(
            row.payload["stopReason"].as_str(),
            Some("aborted" | "cancelled")
        ) {
            self.stopped = true;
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
                        details: None,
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
        tool.details = row
            .payload
            .get("details")
            .filter(|value| !value.is_null())
            .cloned();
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
        && !turn.stopped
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
        command: None,
        stopped: turn.stopped,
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
    if chat.read_only {
        return Err(ApiError::forbidden("this chat is read-only"));
    }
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

/// The palette: built-in commands plus enabled plugin commands this person may call.
pub async fn list_commands(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<CommandInfo>>, ApiError> {
    let user = access::member(&state, &headers).await?;
    Ok(Json(commands::catalog(&state, &user)))
}

/// Execute a slash line. `handled: false` means the panel sends it as an ordinary message.
pub async fn run_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CommandRequest>,
) -> Result<Json<CommandResponse>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let chat = match request
        .chat_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(raw) => {
            let id = Uuid::parse_str(raw).map_err(|_| ApiError::bad_request("invalid chat id"))?;
            let caller = Caller::User(user.id);
            let parsed = commands::parse_command(&request.text);
            let read_only_command = parsed
                .as_ref()
                .is_some_and(|command| matches!(command.name.as_str(), "stats" | "archive"));
            let role = if read_only_command {
                ObjectRole::Viewer
            } else {
                ObjectRole::Editor
            };
            let chat = chat_for(&state, id, &caller, role).await?;
            if chat.read_only && !read_only_command {
                return Err(ApiError::forbidden("this chat is read-only"));
            }
            Some(chat)
        }
        None => None,
    };
    let response = commands::execute(
        &state,
        &user,
        chat.as_ref(),
        &request.text,
        &user.ui_language,
    )
    .await
    .map_err(|error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("command failed: {error:#}"),
        )
    })?;
    if response.archived
        && let Some(chat) = chat.as_ref()
        && chat.owner_id == user.id
    {
        topics::spawn_archive(&state.config, &state.keys, &state.db, chat.id).await;
    }
    Ok(Json(response))
}

/// The chat was opened — the reply is no longer unread.
pub async fn mark_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let caller = optional_caller(&state, &headers).await?;
    let chat = chat_for(&state, id, &caller, ObjectRole::Viewer).await?;
    let changed = repo::mark_chat_read(&state.db, chat.id)
        .await
        .map_err(ApiError::db)?;
    if changed {
        announce_chat(&state, chat.id, ItemChange::Unread).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) fn attachment_dir(state: &AppState, chat_id: Uuid) -> PathBuf {
    state
        .config
        .data_dir
        .join("chats")
        .join(chat_id.to_string())
        .join("sessions")
        .join("uploads")
}

pub(crate) fn attachment_path(state: &AppState, chat_id: Uuid, id: Uuid) -> PathBuf {
    attachment_path_for(&state.config, chat_id, id)
}

pub(crate) fn attachment_path_for(config: &Config, chat_id: Uuid, id: Uuid) -> PathBuf {
    config
        .data_dir
        .join("chats")
        .join(chat_id.to_string())
        .join("sessions")
        .join("uploads")
        .join(id.to_string())
}

/// SVG and other active content does not go into `image`: it is served as a file.
/// Otherwise a direct link to the attachment would be an XSS in the panel origin.
pub(crate) fn safe_image_mime(mime: &str) -> bool {
    crate::local_files::is_raster_image_mime(mime)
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
/// on an optional-auth route. Guests are still refused before reaching an object.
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
    ToolUpdate {
        id: String,
        result: Option<String>,
        details: Option<serde_json::Value>,
    },
    ToolEnd {
        id: String,
        result: String,
        is_error: bool,
        details: Option<serde_json::Value>,
    },
    Done,
    Stopped,
    Error {
        message: String,
    },
}
