//! Channels: the transport-neutral input and output of a conversation.
//!
//! A channel adapter resolves its own identity and place, then calls [`start_turn`]. The engine
//! owns the chat, access, turn lock, pi session, history and attachments; the origin sink gets
//! the live answer, while the web panel observes every turn through `LiveTurn`.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use sea_orm::{DatabaseConnection, ModelTrait};
use tokio::sync::mpsc;
use uuid::Uuid;

use icarus_core::title_of;
use icarus_plugin_api::ChatRef;

use crate::{
    chat_api::{self, safe_image_mime},
    entity::{app_user, chat, chat_attachment},
    http::AppState,
    permissions,
    pi::{ImageInput, LiveEvent, LiveTurn, TurnEvent},
    plugin_engine, repo,
};

pub const WEB: &str = "web";
pub const TELEGRAM: &str = "telegram";
pub const API: &str = "api";

/// Service note appended to the prompt: pi sees file paths, the panel does not.
pub const ATTACHMENT_NOTE: &str = "[icarus:attachments]";

/// The external coordinates of a conversation in one channel.
#[derive(Clone, Debug, Default)]
pub struct PlaceKey {
    pub chat: String,
    pub thread: String,
    pub user: String,
}

/// Map a channel place to a chat, creating the chat and its panel row on first contact.
pub async fn resolve_place(
    state: &AppState,
    channel: &str,
    place: &PlaceKey,
    user: &app_user::Model,
    title: Option<&str>,
    metadata: serde_json::Value,
) -> Result<chat::Model, anyhow::Error> {
    if let Some(existing) =
        repo::find_channel_place(&state.db, channel, &place.chat, &place.thread, &place.user)
            .await?
        && let Some(chat) = repo::find_chat(&state.db, existing.chat_id).await?
    {
        if chat.owner_id != user.id {
            anyhow::bail!("this Telegram conversation is linked to another person");
        }
        return Ok(chat);
    }
    let chat = repo::create_chat(
        &state.db,
        user.id,
        &Uuid::new_v4().to_string(),
        &Uuid::new_v4().to_string(),
        title,
    )
    .await?;
    repo::create_chat_item(&state.db, &chat).await?;
    match repo::create_channel_place(
        &state.db,
        channel,
        &place.chat,
        &place.thread,
        &place.user,
        chat.id,
        metadata,
    )
    .await
    {
        Ok(_) => {}
        Err(error) => {
            // A concurrent update created the same place first: reuse that chat.
            if let Some(existing) = repo::find_channel_place(
                &state.db,
                channel,
                &place.chat,
                &place.thread,
                &place.user,
            )
            .await?
                && let Some(existing_chat) = repo::find_chat(&state.db, existing.chat_id).await?
            {
                let _ = repo::delete_panel_item(&state.db, chat.id).await;
                let _ = chat.delete(&state.db).await;
                if existing_chat.owner_id != user.id {
                    anyhow::bail!("this Telegram conversation is linked to another person");
                }
                return Ok(existing_chat);
            }
            let _ = repo::delete_panel_item(&state.db, chat.id).await;
            let _ = chat.delete(&state.db).await;
            return Err(error.into());
        }
    }
    emit_chat_created(state, user, &chat);
    Ok(chat)
}

/// Store a file from an incoming channel message as a chat attachment.
pub async fn store_attachment(
    state: &AppState,
    chat_id: Uuid,
    name: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<chat_attachment::Model, anyhow::Error> {
    let dir = chat_api::attachment_dir(state, chat_id);
    tokio::fs::create_dir_all(&dir).await?;
    let id = Uuid::new_v4();
    tokio::fs::write(chat_api::attachment_path(state, chat_id, id), bytes).await?;
    let kind = if safe_image_mime(mime) {
        "image"
    } else {
        "file"
    };
    let name = clean_file_name(name);
    Ok(repo::create_attachment(
        &state.db,
        id,
        chat_id,
        kind,
        &name,
        mime,
        bytes.len() as i64,
    )
    .await?)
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
        base.chars().take(180).collect()
    }
}

/// Where a live answer goes: the origin channel's own reply sink. The web panel observes every
/// turn separately, through the chat's `LiveTurn`; no other channel sees this turn.
#[async_trait]
pub trait ReplySink: Send + Sync {
    async fn event(&self, event: LiveEvent);
}

/// One turn being run: the live log the panel can attach to, and the background task.
pub struct TurnRun {
    pub live: Arc<LiveTurn>,
    pub task: tokio::task::JoinHandle<()>,
    pub usage: tokio::sync::oneshot::Receiver<crate::pi::Usage>,
}

pub enum TurnError {
    Busy,
    BadRequest(String),
    Database(sea_orm::DbErr),
    Pi(anyhow::Error),
}

impl From<sea_orm::DbErr> for TurnError {
    fn from(error: sea_orm::DbErr) -> Self {
        Self::Database(error)
    }
}

/// Input to one turn, already normalized by a channel.
pub struct TurnRequest {
    pub chat: chat::Model,
    pub channel: &'static str,
    pub text: String,
    pub attachment_ids: Vec<Uuid>,
}

/// Run one turn through the shared engine path. The caller gets the live log immediately and
/// may await the task when it needs the sink to finish (Telegram), or drop it (web SSE).
pub async fn start_turn(
    state: &AppState,
    request: TurnRequest,
    sink: Option<Arc<dyn ReplySink>>,
) -> Result<TurnRun, TurnError> {
    let TurnRequest {
        chat,
        channel,
        text,
        attachment_ids,
    } = request;
    let text = text.trim().to_owned();
    if text.is_empty() && attachment_ids.is_empty() {
        return Err(TurnError::BadRequest("empty message".to_owned()));
    }

    let attachments = repo::attachments_by_ids(&state.db, chat.id, &attachment_ids).await?;
    let ids: Vec<Uuid> = attachments.iter().map(|attachment| attachment.id).collect();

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
        let title = title_of(title);
        repo::update_chat_title(&state.db, chat.id, Some(&title)).await?;
        crate::telegram::topics::spawn_title_change(
            &state.config,
            &state.keys,
            &state.db,
            chat.id,
            &title,
        )
        .await;
    }

    let mut images = Vec::new();
    let mut files = Vec::new();
    for attachment in &attachments {
        let path = chat_api::attachment_path(state, chat.id, attachment.id);
        if attachment.kind == "image" {
            let bytes = tokio::fs::read(&path)
                .await
                .map_err(|error| TurnError::BadRequest(format!("attachment file: {error}")))?;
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

    let turn = state.pi.try_turn(chat.id).await.ok_or(TurnError::Busy)?;
    let live = state.pi.open_live_turn(chat.id).await;
    let previous_channel = chat.last_channel.clone();
    if previous_channel != channel
        && let Err(error) = repo::set_chat_last_channel(&state.db, chat.id, channel).await
    {
        state.pi.finish_live_turn(chat.id).await;
        return Err(TurnError::Database(error));
    }
    if let Err(error) = repo::append_user_message(&state.db, chat.id, &prompt).await {
        state.pi.finish_live_turn(chat.id).await;
        return Err(TurnError::Database(error));
    }
    let session = match state.pi.session(&state.db, &chat).await {
        Ok(session) => session,
        Err(error) => {
            state.pi.finish_live_turn(chat.id).await;
            return Err(TurnError::Pi(error));
        }
    };

    let (sink_tx, sink_task) = match sink {
        Some(sink) => {
            let (tx, mut rx) = mpsc::unbounded_channel::<LiveEvent>();
            let task = tokio::spawn(async move {
                while let Some(event) = rx.recv().await {
                    let finished = event.is_finished();
                    sink.event(event).await;
                    if finished {
                        break;
                    }
                }
            });
            (Some(tx), Some(task))
        }
        None => (None, None),
    };

    let (usage_tx, usage_rx) = tokio::sync::oneshot::channel();
    let state = state.clone();
    let chat_id = chat.id;
    let events = live.clone();
    let task = tokio::spawn(async move {
        let _turn = turn;
        let result = session
            .run_turn(&state.db, &prompt, &images, |event| {
                let event = LiveEvent::Turn(event);
                events.publish(event.clone());
                if let Some(tx) = &sink_tx {
                    let _ = tx.send(event);
                }
            })
            .await;
        if result.is_ok() && !ids.is_empty() {
            match repo::last_user_seq(&state.db, chat_id).await {
                Ok(Some(seq)) => {
                    if let Err(error) = repo::bind_attachments(&state.db, chat_id, &ids, seq).await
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
        let usage = match &result {
            Ok(usage) => *usage,
            Err(_) => crate::pi::Usage::default(),
        };
        let _ = usage_tx.send(usage);
        let finished = result.is_ok();
        let event = match result {
            Ok(_) => LiveEvent::Done,
            Err(error) => {
                tracing::error!(error = %error, "pi turn");
                LiveEvent::Error(format!("{error:#}"))
            }
        };
        // Release the chat before slow delivery (Telegram edits and file uploads can take
        // minutes): the panel must stop showing the chat busy as soon as pi has settled.
        state.pi.finish_live_turn(chat_id).await;
        drop(_turn);
        events.publish(event.clone());
        if let Some(tx) = &sink_tx {
            let _ = tx.send(event);
        }
        drop(sink_tx);
        if let Some(task) = sink_task {
            let _ = task.await;
        }
        if finished {
            emit_turn_settled(&state, chat_id);
        }
    });

    Ok(TurnRun {
        live,
        task,
        usage: usage_rx,
    })
}

/// Give a channel some time between edits of a live message.
pub const REPLY_EDIT_INTERVAL: Duration = Duration::from_millis(1200);

/// `turn.settled`, in a task of its own: a slow plugin must never hold the answer back.
pub fn emit_turn_settled(state: &AppState, chat_id: Uuid) {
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
            .unwrap_or(icarus_core::Access::Admin);
        let chat_ref = ChatRef {
            id: chat.id,
            owner_id: chat.owner_id,
            title: chat.title.clone(),
            private: chat.private,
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

/// `chat.created`, in a task of its own, like `turn.settled`.
pub fn emit_chat_created(state: &AppState, user: &app_user::Model, chat: &chat::Model) {
    let state = state.clone();
    let caller = plugin_engine::caller(user);
    let access = caller.access;
    let chat_ref = ChatRef {
        id: chat.id,
        owner_id: chat.owner_id,
        title: chat.title.clone(),
        private: chat.private,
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

/// Turn text and assistant text helper for channels that need to inspect the saved answer.
pub fn content_of_turn(events: &[LiveEvent]) -> String {
    let mut out = String::new();
    for event in events {
        if let LiveEvent::Turn(TurnEvent::Text(text)) = event {
            out.push_str(text);
        }
    }
    out
}

/// The chat's owner, used by a channel after resolving identity.
pub async fn owner_of(
    db: &DatabaseConnection,
    chat: &chat::Model,
) -> Result<Option<app_user::Model>, sea_orm::DbErr> {
    repo::find_user(db, chat.owner_id).await
}

/// The role of a user on a chat, for channels that must check access explicitly.
pub async fn can_read_chat(
    db: &DatabaseConnection,
    chat_id: Uuid,
    user_id: Uuid,
) -> Result<bool, sea_orm::DbErr> {
    Ok(permissions::role_for(
        db,
        permissions::CHAT,
        chat_id,
        permissions::Viewer::User(user_id),
    )
    .await?
    .is_some())
}
