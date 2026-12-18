//! Telegram as an engine channel: long polling, identity by the profile's username, normalized
//! input, and replies only to the turn that came from Telegram. The web panel observes every
//! turn through the chat's live log.

pub mod api;
pub mod format;
pub mod reply;

use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
    time::Duration,
};

use serde_json::json;
use tokio::sync::Mutex;

use crate::{
    access,
    channel::{self, PlaceKey, ReplySink, TurnError, TurnRequest},
    chat_api,
    entity::{app_user, chat},
    http::AppState,
    model_client::ModelClient,
    pi::LiveEvent,
    repo,
};

use api::{Message, TelegramApi, TelegramError, TelegramUser, Update};
use reply::TelegramReply;

const POLL_TIMEOUT_SECONDS: u64 = 50;
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(3);

const COMMANDS: &[(&str, &str)] = &[
    ("start", "what I can do"),
    ("help", "what I can do"),
    ("stop", "stop the current answer"),
];

/// Start the bot when a token is configured. The rest of the service runs without it.
pub fn spawn(state: AppState) {
    let Some(token) = state.config.telegram_token.clone() else {
        return;
    };
    let api = TelegramApi::new(&state.config.telegram_api_base, &token);
    tokio::spawn(async move {
        let bot = Arc::new(TelegramBot {
            state,
            api,
            places: Mutex::new(HashMap::new()),
            queues: Mutex::new(HashMap::new()),
        });
        let commands: Vec<(&str, &str)> = COMMANDS.to_vec();
        let _ = bot.api.set_my_commands(&commands).await;
        match bot.api.get_me().await {
            Ok(me) => {
                tracing::info!(username = ?me.username, id = me.id, "telegram bot is running")
            }
            Err(error) => tracing::warn!(error = %error, "telegram getMe failed"),
        }
        bot.poll().await;
    });
}

pub struct TelegramBot {
    state: AppState,
    api: TelegramApi,
    /// One lock per Telegram place: turns of one conversation never race each other.
    places: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Per-place update queues keep messages of one chat/topic in arrival order while
    /// different chats still run concurrently.
    queues: Mutex<HashMap<String, tokio::sync::mpsc::UnboundedSender<Update>>>,
}

impl TelegramBot {
    pub fn new(state: AppState, api: TelegramApi) -> Arc<Self> {
        Arc::new(Self {
            state,
            api,
            places: Mutex::new(HashMap::new()),
            queues: Mutex::new(HashMap::new()),
        })
    }

    async fn place_lock(&self, key: &str) -> Arc<Mutex<()>> {
        self.places
            .lock()
            .await
            .entry(key.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    async fn poll(self: &Arc<Self>) {
        let mut offset: Option<i64> = None;
        loop {
            match self.api.get_updates(offset, POLL_TIMEOUT_SECONDS).await {
                Ok(updates) => {
                    for update in updates {
                        offset = Some(update.update_id + 1);
                        self.enqueue(update).await;
                    }
                }
                Err(error) => {
                    tracing::warn!(error = %error, "telegram poll failed");
                    tokio::time::sleep(RETRY_AFTER_FAILURE).await;
                }
            }
        }
    }

    async fn enqueue(self: &Arc<Self>, update: Update) {
        let key = match update.message.as_ref() {
            Some(message) => format!(
                "{}:{}:{}",
                message.chat.id,
                message.message_thread_id.unwrap_or(0),
                message.from.as_ref().map(|from| from.id).unwrap_or(0)
            ),
            None => "unknown".to_owned(),
        };
        let sender = {
            let mut queues = self.queues.lock().await;
            if let Some(sender) = queues.get(&key) {
                sender.clone()
            } else {
                let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<Update>();
                queues.insert(key, sender.clone());
                let bot = Arc::clone(self);
                tokio::spawn(async move {
                    while let Some(update) = receiver.recv().await {
                        bot.handle_update(update).await;
                    }
                });
                sender
            }
        };
        let _ = sender.send(update);
    }

    pub async fn handle_update(&self, update: Update) {
        let Some(message) = update.message else {
            return;
        };
        let _ = self.handle_message(message).await;
    }

    async fn handle_message(&self, message: Message) -> Result<(), TelegramError> {
        let Some(from) = message.from.clone() else {
            return Ok(());
        };
        // Groups are a later stage: only private chats for now.
        if message.chat.kind != "private" {
            return Ok(());
        }
        let chat_id = message.chat.id;
        let thread = message.message_thread_id.filter(|id| *id != 1);

        let user = match self.identify(&message, &from, thread).await {
            Some(user) => user,
            None => return Ok(()),
        };
        if let Some(created) = message.forum_topic_created.as_ref() {
            if let Some(thread_id) = thread {
                let place = PlaceKey {
                    chat: chat_id.to_string(),
                    thread: thread_id.to_string(),
                    user: from.id.to_string(),
                };
                let _ = self
                    .resolve_chat_with_title(&place, &user, Some(&created.name))
                    .await;
            }
            return Ok(());
        }
        if message.forum_topic_edited.is_some() {
            self.note_topic_edit(&message, &from, &user, thread).await;
            return Ok(());
        }
        let language = user.bot_language.clone();
        let t = |key: &str, default: &str| bot_text(&language, key, default);

        let raw_text = message
            .text
            .clone()
            .or_else(|| message.caption.clone())
            .unwrap_or_default();
        let entities = if message.text.is_some() {
            &message.entities
        } else {
            &message.caption_entities
        };
        let text = format::entities_to_markdown(&raw_text, entities)
            .trim()
            .to_owned();

        if let Some(command) = parse_command(&text)
            && matches!(command.name.as_str(), "start" | "help" | "stop" | "rename")
        {
            return self.run_command(command, &message, &user, thread).await;
        }

        let key = format!(
            "{}:{}:{}",
            chat_id,
            thread.map(|id| id.to_string()).unwrap_or_default(),
            from.id
        );
        let lock = self.place_lock(&key).await;
        let _guard = lock.lock().await;

        let place = PlaceKey {
            chat: chat_id.to_string(),
            thread: thread.map(|id| id.to_string()).unwrap_or_default(),
            user: from.id.to_string(),
        };
        let existing_place = repo::find_channel_place(
            &self.state.db,
            channel::TELEGRAM,
            &place.chat,
            &place.thread,
            &place.user,
        )
        .await
        .ok()
        .flatten();
        let existing_chat = match &existing_place {
            Some(place) => repo::find_chat(&self.state.db, place.chat_id)
                .await
                .ok()
                .flatten(),
            None => None,
        };

        let mut attachment_ids = Vec::new();
        let mut body = text;
        let mut voice_note = None;

        if let Some(place_text) = place_text(&message) {
            if body.is_empty() {
                body = place_text;
            } else {
                body.push_str("\n\n");
                body.push_str(&place_text);
            }
        }

        if let Some(photo) = message.photo.as_ref().and_then(|sizes| {
            sizes.iter().max_by_key(|size| {
                (
                    size.width.unwrap_or(0) * size.height.unwrap_or(0),
                    size.file_size.unwrap_or(0),
                )
            })
        }) {
            match self.download(&photo.file_id, photo.file_size).await {
                Ok(bytes) => {
                    let name = format!("telegram-{chat_id}-{}.jpg", message.message_id);
                    match self
                        .save_incoming(&place, &user, &body, &name, "image/jpeg", &bytes)
                        .await
                    {
                        Ok(id) => attachment_ids.push(id),
                        Err(reason) => {
                            return self
                                .say(
                                    chat_id,
                                    &t("attachment_failed", ATTACHMENT_FAILED)
                                        .replace("{reason}", &reason),
                                    thread,
                                    Some(message.message_id),
                                )
                                .await;
                        }
                    }
                }
                Err(error) => {
                    return self
                        .say(
                            chat_id,
                            &t("attachment_failed", ATTACHMENT_FAILED).replace("{reason}", &error),
                            thread,
                            Some(message.message_id),
                        )
                        .await;
                }
            }
        } else if let Some(document) = &message.document {
            match self.download(&document.file_id, document.file_size).await {
                Ok(bytes) => {
                    let mime = document.mime_type.clone().unwrap_or_else(|| {
                        if is_image_mime(document.mime_type.as_deref()) {
                            "image/jpeg".to_owned()
                        } else {
                            "application/octet-stream".to_owned()
                        }
                    });
                    let name = safe_name(document.file_name.as_deref())
                        .unwrap_or_else(|| format!("telegram-{chat_id}-{}", message.message_id));
                    match self
                        .save_incoming(&place, &user, &body, &name, &mime, &bytes)
                        .await
                    {
                        Ok(id) => attachment_ids.push(id),
                        Err(reason) => {
                            return self
                                .say(
                                    chat_id,
                                    &t("attachment_failed", ATTACHMENT_FAILED)
                                        .replace("{reason}", &reason),
                                    thread,
                                    Some(message.message_id),
                                )
                                .await;
                        }
                    }
                }
                Err(error) => {
                    return self
                        .say(
                            chat_id,
                            &t("attachment_failed", ATTACHMENT_FAILED).replace("{reason}", &error),
                            thread,
                            Some(message.message_id),
                        )
                        .await;
                }
            }
        } else if let Some(voice) = &message.voice {
            match self.download(&voice.file_id, voice.file_size).await {
                Ok(bytes) => {
                    let mime = voice
                        .mime_type
                        .clone()
                        .unwrap_or_else(|| "audio/ogg".to_owned());
                    let client = ModelClient::new(self.state.db.clone(), self.state.keys.clone());
                    match client
                        .transcribe(&bytes, &mime, "voice.ogg", Some(&language))
                        .await
                    {
                        Ok(spoken) if spoken.trim().is_empty() => {
                            return self
                                .say(
                                    chat_id,
                                    &t("voice_empty", VOICE_EMPTY),
                                    thread,
                                    Some(message.message_id),
                                )
                                .await;
                        }
                        Ok(spoken) => {
                            let mark = match voice.duration {
                                Some(seconds) => format!("[voice message, {seconds}s]"),
                                None => "[voice message]".to_owned(),
                            };
                            voice_note = Some(format!("{mark} {}", spoken.trim()));
                        }
                        Err(error) => {
                            tracing::warn!(error = %error, "telegram transcription failed");
                            let message_text = if error.to_string().contains("model role") {
                                t("voice_no_role", VOICE_NO_ROLE)
                            } else {
                                t("voice_failed", VOICE_FAILED)
                                    .replace("{reason}", &short_error(&error.to_string()))
                            };
                            return self
                                .say(chat_id, &message_text, thread, Some(message.message_id))
                                .await;
                        }
                    }
                }
                Err(error) => {
                    return self
                        .say(
                            chat_id,
                            &t("attachment_failed", ATTACHMENT_FAILED)
                                .replace("{reason}", &error.to_string()),
                            thread,
                            Some(message.message_id),
                        )
                        .await;
                }
            }
        } else if message.video.is_some()
            || message.video_note.is_some()
            || message.audio.is_some()
            || message.sticker.is_some()
        {
            return self
                .say(
                    chat_id,
                    &t("unsupported", UNSUPPORTED),
                    thread,
                    Some(message.message_id),
                )
                .await;
        }
        if let Some(note) = voice_note {
            if body.is_empty() {
                body = note;
            } else {
                body.push('\n');
                body.push_str(&note);
            }
        }

        if body.trim().is_empty() && attachment_ids.is_empty() {
            return self
                .say(
                    chat_id,
                    &t("nothing_to_read", NOTHING_TO_READ),
                    thread,
                    Some(message.message_id),
                )
                .await;
        }

        let chat = match self.resolve_chat(&place, &user, &body).await {
            Ok(chat) => chat,
            Err(error) => {
                tracing::error!(error = %error, "telegram chat resolve");
                return self
                    .say(
                        chat_id,
                        &t("start_failed", START_FAILED)
                            .replace("{reason}", &short_error(&error.to_string())),
                        thread,
                        Some(message.message_id),
                    )
                    .await;
            }
        };

        if let Some(existing) = existing_chat.as_ref()
            && existing.last_channel != channel::TELEGRAM
            && !existing.last_channel.is_empty()
        {
            let note = t("cross_channel", CROSS_CHANNEL);
            let _ = self
                .api
                .send_message(chat_id, &note, thread, None, None)
                .await;
        }

        let mut reply =
            TelegramReply::new(self.api.clone(), chat_id, thread, Some(message.message_id));
        reply.start("typing").await;
        let sink = Arc::new(TelegramSink {
            state: self.state.clone(),
            user: user.clone(),
            api: self.api.clone(),
            chat_id,
            thread,
            reply: Mutex::new(reply),
        });
        match channel::start_turn(
            &self.state,
            TurnRequest {
                chat: chat.clone(),
                channel: channel::TELEGRAM,
                text: body,
                attachment_ids,
            },
            Some(sink.clone()),
        )
        .await
        {
            Ok(run) => {
                let _ = run.task.await;
            }
            Err(TurnError::Busy) => {
                let mut reply = sink.reply.lock().await;
                reply.fail(&t("busy", BUSY)).await;
            }
            Err(TurnError::BadRequest(reason)) => {
                let mut reply = sink.reply.lock().await;
                reply.fail(&reason).await;
            }
            Err(TurnError::Database(error)) => {
                tracing::error!(error = %error, "telegram turn database");
                let mut reply = sink.reply.lock().await;
                reply
                    .fail(&t("error", ERROR).replace("{reason}", &short_error(&error.to_string())))
                    .await;
            }
            Err(TurnError::Pi(error)) => {
                tracing::error!(error = %error, "telegram pi start");
                let mut reply = sink.reply.lock().await;
                reply
                    .fail(
                        &t("start_failed", START_FAILED)
                            .replace("{reason}", &short_error(&error.to_string())),
                    )
                    .await;
            }
        }
        Ok(())
    }

    async fn identify(
        &self,
        message: &Message,
        from: &TelegramUser,
        thread: Option<i64>,
    ) -> Option<app_user::Model> {
        let chat_id = message.chat.id;
        let username = from.username.as_deref().unwrap_or("").trim();
        let Some(user) = repo::find_user_by_telegram(&self.state.db, username)
            .await
            .ok()
            .flatten()
        else {
            let language = "ru";
            let text = if username.is_empty() {
                bot_text(language, "no_username", NO_USERNAME)
            } else {
                bot_text(language, "unknown_user", UNKNOWN_USER).replace("{username}", username)
            };
            let _ = self
                .say(chat_id, &text, thread, Some(message.message_id))
                .await;
            return None;
        };
        if access::level(&user) < access::Access::User {
            let text = bot_text(&user.bot_language, "guest", GUEST);
            let _ = self
                .say(chat_id, &text, thread, Some(message.message_id))
                .await;
            return None;
        }
        Some(user)
    }

    async fn note_topic_edit(
        &self,
        message: &Message,
        from: &TelegramUser,
        user: &app_user::Model,
        thread: Option<i64>,
    ) {
        let Some(name) = message
            .forum_topic_edited
            .as_ref()
            .and_then(|edit| edit.name.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty())
        else {
            return;
        };
        let place = PlaceKey {
            chat: message.chat.id.to_string(),
            thread: thread.map(|id| id.to_string()).unwrap_or_default(),
            user: from.id.to_string(),
        };
        if let Some(chat) = self.owned_place_chat(&place, user.id).await {
            let _ = repo::update_chat_title(&self.state.db, chat.id, Some(name)).await;
        }
    }

    /// The chat at this place, only when the resolved person owns it.
    async fn owned_place_chat(&self, place: &PlaceKey, user_id: uuid::Uuid) -> Option<chat::Model> {
        let existing = repo::find_channel_place(
            &self.state.db,
            channel::TELEGRAM,
            &place.chat,
            &place.thread,
            &place.user,
        )
        .await
        .ok()
        .flatten()?;
        let chat = repo::find_chat(&self.state.db, existing.chat_id)
            .await
            .ok()
            .flatten()?;
        (chat.owner_id == user_id).then_some(chat)
    }

    async fn resolve_chat(
        &self,
        place: &PlaceKey,
        user: &app_user::Model,
        text: &str,
    ) -> Result<chat::Model, anyhow::Error> {
        let title = if text.trim().is_empty() {
            None
        } else {
            Some(icarus_core::title_of(text))
        };
        self.resolve_chat_with_title(place, user, title.as_deref())
            .await
    }

    async fn resolve_chat_with_title(
        &self,
        place: &PlaceKey,
        user: &app_user::Model,
        title: Option<&str>,
    ) -> Result<chat::Model, anyhow::Error> {
        channel::resolve_place(
            &self.state,
            channel::TELEGRAM,
            place,
            user,
            title,
            json!({}),
        )
        .await
    }

    async fn save_incoming(
        &self,
        place: &PlaceKey,
        user: &app_user::Model,
        body: &str,
        name: &str,
        mime: &str,
        bytes: &[u8],
    ) -> Result<uuid::Uuid, String> {
        let chat = self
            .resolve_chat(place, user, body)
            .await
            .map_err(|error| short_error(&error.to_string()))?;
        let attachment = channel::store_attachment(&self.state, chat.id, name, mime, bytes)
            .await
            .map_err(|error| short_error(&error.to_string()))?;
        Ok(attachment.id)
    }

    async fn download(&self, file_id: &str, size: Option<u64>) -> Result<Vec<u8>, String> {
        if size.is_some_and(|size| size > api::DOWNLOAD_LIMIT) {
            return Err("the file is larger than 20 MB — Telegram does not serve those".to_owned());
        }
        let file = self
            .api
            .get_file(file_id)
            .await
            .map_err(|error| reply::describe_error(&error))?;
        let path = file
            .file_path
            .ok_or_else(|| "Telegram returned no file path".to_owned())?;
        let bytes = self
            .api
            .download_file(&path)
            .await
            .map_err(|error| reply::describe_error(&error))?;
        if bytes.len() as u64 > api::DOWNLOAD_LIMIT {
            return Err("the file is larger than 20 MB — Telegram does not serve those".to_owned());
        }
        Ok(bytes)
    }

    async fn run_command(
        &self,
        command: ParsedCommand,
        message: &Message,
        user: &app_user::Model,
        thread: Option<i64>,
    ) -> Result<(), TelegramError> {
        let lang = user.bot_language.as_str();
        let reply = match command.name.as_str() {
            "start" => bot_text(lang, "greeting", GREETING),
            "help" => bot_text(lang, "help", HELP),
            "stop" => {
                let place = PlaceKey {
                    chat: message.chat.id.to_string(),
                    thread: thread.map(|id| id.to_string()).unwrap_or_default(),
                    user: message
                        .from
                        .as_ref()
                        .map(|from| from.id.to_string())
                        .unwrap_or_default(),
                };
                let chat = self.owned_place_chat(&place, user.id).await;
                match chat {
                    Some(chat) if self.state.pi.is_busy(chat.id).await => {
                        self.state.pi.abort_chat(chat.id).await;
                        bot_text(lang, "stopped", STOPPED)
                    }
                    _ => bot_text(lang, "nothing_to_stop", NOTHING_TO_STOP),
                }
            }
            "rename" => {
                let name = command.args.trim();
                if name.is_empty() {
                    bot_text(lang, "rename_needs_name", RENAME_NEEDS_NAME)
                } else {
                    let place = PlaceKey {
                        chat: message.chat.id.to_string(),
                        thread: thread.map(|id| id.to_string()).unwrap_or_default(),
                        user: message
                            .from
                            .as_ref()
                            .map(|from| from.id.to_string())
                            .unwrap_or_default(),
                    };
                    if let Some(chat) = self.owned_place_chat(&place, user.id).await {
                        let _ = repo::update_chat_title(&self.state.db, chat.id, Some(name)).await;
                    }
                    if let Some(thread_id) = thread
                        && let Err(error) = self
                            .api
                            .edit_forum_topic(message.chat.id, thread_id, name)
                            .await
                    {
                        tracing::debug!(error = %error, "telegram editForumTopic");
                    }
                    bot_text(lang, "topic_renamed", TOPIC_RENAMED).replace("{title}", name)
                }
            }
            _ => bot_text(lang, "help", HELP),
        };
        self.say(message.chat.id, &reply, thread, Some(message.message_id))
            .await
    }

    async fn say(
        &self,
        chat_id: i64,
        text: &str,
        thread: Option<i64>,
        reply_to: Option<i64>,
    ) -> Result<(), TelegramError> {
        let escaped = format::escape_html(text);
        self.api
            .send_message(chat_id, &escaped, thread, reply_to, Some("HTML"))
            .await?;
        Ok(())
    }
}

struct TelegramSink {
    state: AppState,
    user: app_user::Model,
    api: TelegramApi,
    chat_id: i64,
    thread: Option<i64>,
    reply: Mutex<TelegramReply>,
}

#[async_trait::async_trait]
impl ReplySink for TelegramSink {
    async fn event(&self, event: LiveEvent) {
        let lang = self.user.bot_language.as_str();
        match event {
            LiveEvent::Turn(crate::pi::TurnEvent::Text(delta)) => {
                let mut reply = self.reply.lock().await;
                reply.push(&delta).await;
            }
            LiveEvent::Turn(crate::pi::TurnEvent::ToolStart { .. }) => {
                let mut reply = self.reply.lock().await;
                reply.set_action("typing").await;
            }
            LiveEvent::Turn(_) => {}
            LiveEvent::Done => {
                let mut reply = self.reply.lock().await;
                let answer = reply.full_text().to_owned();
                let files = format::answer_files(&answer);
                if !files.is_empty() {
                    reply.set_text(format::strip_local_refs(&answer));
                }
                reply
                    .finish(bot_text(lang, "fallback", FALLBACK).as_str())
                    .await;
                drop(reply);
                if !files.is_empty() {
                    let state = self.state.clone();
                    let owner = self.user.id;
                    let errors = reply::deliver_files(
                        &self.api,
                        self.chat_id,
                        self.thread,
                        &files,
                        |target| resolve_local_file(&state, owner, target),
                    )
                    .await;
                    if !errors.is_empty() {
                        let list = errors
                            .iter()
                            .map(|error| format!("— {error}"))
                            .collect::<Vec<_>>()
                            .join("\n");
                        let text =
                            bot_text(lang, "files_failed", FILES_FAILED).replace("{list}", &list);
                        let _ = self
                            .api
                            .send_message(
                                self.chat_id,
                                &format::escape_html(&text),
                                self.thread,
                                None,
                                Some("HTML"),
                            )
                            .await;
                    }
                }
            }
            LiveEvent::Error(message) => {
                let mut reply = self.reply.lock().await;
                let text =
                    bot_text(lang, "error", ERROR).replace("{reason}", &short_error(&message));
                reply.fail(&text).await;
            }
        }
    }
}

fn parse_command(text: &str) -> Option<ParsedCommand> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix('/')?;
    let mut parts = rest.splitn(2, char::is_whitespace);
    let name = parts
        .next()
        .unwrap_or("")
        .split('@')
        .next()
        .unwrap_or("")
        .to_lowercase();
    if name.is_empty() {
        return None;
    }
    let args = parts.next().unwrap_or("").trim().to_owned();
    Some(ParsedCommand { name, args })
}

struct ParsedCommand {
    name: String,
    args: String,
}

fn place_text(message: &Message) -> Option<String> {
    let venue = message.venue.as_ref();
    let location = venue
        .map(|venue| &venue.location)
        .or(message.location.as_ref())?;
    let point = format!(
        "{},{}",
        coordinate(location.latitude),
        coordinate(location.longitude)
    );
    let named = venue
        .map(|venue| {
            [venue.title.trim(), venue.address.trim()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|value| !value.is_empty());
    let head = match named {
        Some(name) => format!("[place] {name} — {point}"),
        None => format!("[location] {point}"),
    };
    Some(format!("{head} (map: https://maps.google.com/?q={point})"))
}

fn coordinate(value: f64) -> String {
    let value = (value * 1_000_000.0).round() / 1_000_000.0;
    value.to_string()
}

fn is_image_mime(mime: Option<&str>) -> bool {
    mime.is_some_and(chat_api::safe_image_mime)
}

fn safe_name(name: Option<&str>) -> Option<String> {
    let name = name?.trim();
    let cleaned: String = name
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || " ._-".contains(ch) {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches(['.', '_', ' ']).to_owned();
    (!cleaned.is_empty()).then(|| cleaned.chars().take(80).collect())
}

fn short_error(error: &str) -> String {
    let clean = error.split_whitespace().collect::<Vec<_>>().join(" ");
    clean.chars().take(300).collect()
}

fn resolve_local_file(
    state: &AppState,
    owner_id: uuid::Uuid,
    target: &str,
) -> Option<(String, String, Vec<u8>)> {
    let target = target.trim();
    let bare = target.strip_prefix("file://").unwrap_or(target);
    let rel = bare
        .strip_prefix("/workspace/")
        .or_else(|| bare.strip_prefix("workspace/"))
        .or_else(|| bare.strip_prefix("/workspaces/"))
        .or_else(|| bare.strip_prefix("workspaces/"))?;
    let workspace = state
        .config
        .data_dir
        .join("users")
        .join(owner_id.to_string())
        .join("workspace");
    let canonical_workspace = workspace.canonicalize().ok()?;
    let path = workspace.join(rel);
    let canonical = path.canonicalize().ok()?;
    if !canonical.starts_with(&canonical_workspace) || !canonical.is_file() {
        return None;
    }
    let bytes = std::fs::read(&canonical).ok()?;
    let mime = mime_guess::from_path(&canonical)
        .first_or_octet_stream()
        .to_string();
    let name = canonical
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file")
        .to_owned();
    Some((name, mime, bytes))
}

fn bot_text(language: &str, key: &str, default: &str) -> String {
    if language != "ru" {
        return default.to_owned();
    }
    static RU: OnceLock<serde_json::Value> = OnceLock::new();
    let catalog = RU.get_or_init(|| {
        serde_json::from_str(include_str!("../../locales/ru.json")).unwrap_or_else(|_| json!({}))
    });
    catalog[key]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| default.to_owned())
}

const GREETING: &str = "Hi! I am Icarus.\n\nWrite as you like: I remember our conversations, search the web, read files and work with images.\n\n/help — what I can do.";
const HELP: &str = "What I can do in chat:\n\n/stop — stop the current answer\n/help — this help\n\nI understand text, pictures, documents, locations and voice. Conversations are visible in the web panel and can continue there.";
const NO_USERNAME: &str = "I cannot recognise you: your Telegram account has no username. Set one in Telegram settings and write again.";
const UNKNOWN_USER: &str = "I do not know you: @{username} is not linked to anyone in Icarus settings. Add your Telegram username in your profile settings.";
const GUEST: &str = "You do not have access to Icarus yet. Ask an administrator for access.";
const NOTHING_TO_READ: &str =
    "There is nothing to read here: send text, a photo, a document, a location or a voice message.";
const UNSUPPORTED: &str =
    "I cannot parse this kind of attachment yet: send the same in words or as a picture.";
const ATTACHMENT_FAILED: &str = "I could not fetch the attachment from Telegram: {reason}";
const VOICE_NO_ROLE: &str = "I cannot transcribe voice yet: no transcription model is selected in settings. Please write in words.";
const VOICE_EMPTY: &str =
    "I did not hear any words in the voice message — try again or write in words.";
const VOICE_FAILED: &str = "I could not transcribe the voice message: {reason}";
const BUSY: &str = "I am still thinking about the previous message — wait a second or send /stop.";
const STOPPED: &str = "Stopping the current answer.";
const NOTHING_TO_STOP: &str = "Nothing is running right now.";
const START_FAILED: &str = "I could not start: {reason}";
const CROSS_CHANNEL: &str =
    "🧵 Continuing the conversation that was in the panel: those turns are already in context.";
const FILES_FAILED: &str = "⚠️ I could not send a file:\n{list}";
const TOPIC_RENAMED: &str = "Renamed the conversation to «{title}».";
const RENAME_NEEDS_NAME: &str = "Write it like this: /rename new name";
const FALLBACK: &str = "Done.";
const ERROR: &str = "⚠️ The turn failed: {reason}";
