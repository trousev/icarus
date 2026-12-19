//! Telegram as an engine channel: long polling, identity by the profile's username, normalized
//! input, and replies only to the turn that came from Telegram. The web panel observes every
//! turn through the chat's live log.

pub mod api;
pub mod format;
pub mod reply;
pub mod topics;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::Duration,
};

use serde_json::json;
use tokio::sync::{Mutex, watch};

use crate::{
    access,
    api_error::ApiError,
    channel::{self, PlaceKey, ReplySink, TurnError, TurnRequest},
    chat_api,
    entity::{app_user, chat},
    http::AppState,
    keys::{Actor, Feature, Owner},
    model_client::ModelClient,
    pi::LiveEvent,
    repo,
};

use api::{Message, TelegramApi, TelegramError, TelegramUser, Update};
use reply::TelegramReply;

const POLL_TIMEOUT_SECONDS: u64 = 50;
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(3);
const RETRY_MAX_BACKOFF: Duration = Duration::from_secs(60);
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

const COMMANDS: &[(&str, &str)] = &[
    ("start", "what I can do"),
    ("help", "what I can do"),
    ("stop", "stop the current answer"),
];

/// The vault object that holds the installation's Telegram bot token.
pub const TOKEN_OBJECT: &str = "bot";

/// What the running Telegram channel knows about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BotStatus {
    pub bot_id: Option<i64>,
    pub bot_username: Option<String>,
    pub error: Option<String>,
}

/// The Telegram channel's lifetime: one bot task that can be stopped and restarted when the
/// administrator saves or removes the token in the panel.
#[derive(Default)]
pub struct Controller {
    inner: Mutex<Inner>,
    /// Serializes start/stop so a quick save-clear-save cannot leave two bots polling.
    operations: Mutex<()>,
}

#[derive(Default)]
struct Inner {
    shutdown: Option<watch::Sender<bool>>,
    task: Option<tokio::task::JoinHandle<()>>,
    status: BotStatus,
}

impl Controller {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn status(&self) -> BotStatus {
        self.inner.lock().await.status.clone()
    }

    async fn set_identity(&self, user: &TelegramUser) {
        let mut inner = self.inner.lock().await;
        inner.status.bot_id = Some(user.id);
        inner.status.bot_username = user.username.clone();
        inner.status.error = None;
    }

    async fn set_error(&self, error: &str) {
        let mut inner = self.inner.lock().await;
        inner.status.error = Some(error.to_owned());
    }

    async fn clear_error(&self) {
        let mut inner = self.inner.lock().await;
        if inner.status.error.is_some() {
            inner.status.error = None;
        }
    }

    async fn stop_locked(&self) {
        let (shutdown, task) = {
            let mut inner = self.inner.lock().await;
            (inner.shutdown.take(), inner.task.take())
        };
        if let Some(shutdown) = shutdown {
            let _ = shutdown.send(true);
        }
        if let Some(task) = task {
            let _ = task.await;
        }
        self.inner.lock().await.status = BotStatus::default();
    }

    /// Stop the bot and wait until polling and queued updates have drained.
    pub async fn stop(&self) {
        let _guard = self.operations.lock().await;
        self.stop_locked().await;
    }

    /// Replace any running bot with a new token. `identity` is the result of the validation
    /// already done by the caller; without it the task asks Telegram for `getMe` at startup.
    pub async fn run(
        self: &Arc<Self>,
        state: AppState,
        token: String,
        identity: Option<TelegramUser>,
    ) {
        let _guard = self.operations.lock().await;
        self.run_locked(state, token, identity).await;
    }

    async fn run_locked(
        self: &Arc<Self>,
        state: AppState,
        token: String,
        identity: Option<TelegramUser>,
    ) {
        self.stop_locked().await;
        let api = TelegramApi::new(&state.config.telegram_api_base, &token);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        {
            let mut inner = self.inner.lock().await;
            inner.shutdown = Some(shutdown_tx);
            inner.status = BotStatus {
                bot_id: identity.as_ref().map(|user| user.id),
                bot_username: identity.as_ref().and_then(|user| user.username.clone()),
                error: None,
            };
        }
        let controller = Arc::clone(self);
        let task = tokio::spawn(async move {
            let bot = TelegramBot::new(state, api);
            let mut startup_shutdown = shutdown_rx.clone();
            let mut identity = identity;
            tokio::select! {
                _ = wait_stopped(&mut startup_shutdown) => {}
                _ = async {
                    let commands: Vec<(&str, &str)> = COMMANDS.to_vec();
                    let _ = bot.api.set_my_commands(&commands).await;
                    if identity.is_none() {
                        match bot.api.get_me().await {
                            Ok(me) => {
                                tracing::info!(
                                    username = ?me.username,
                                    id = me.id,
                                    "telegram bot is running"
                                );
                                controller.set_identity(&me).await;
                                identity = Some(me);
                            }
                            Err(error) => {
                                tracing::warn!(error = %error, "telegram getMe failed");
                                controller
                                    .set_error(&format!("Telegram: {}", error.description))
                                    .await;
                            }
                        }
                    }
                } => {}
            }
            if !*shutdown_rx.borrow()
                && let Some(error) = bot.poll(shutdown_rx).await
            {
                controller.set_error(&error).await;
            }
        });
        self.inner.lock().await.task = Some(task);
    }

    /// Change the stored token and the running bot as one serialized operation. The work runs in
    /// its own task so a client disconnect cannot cancel it between the vault write and the bot
    /// restart; concurrent saves and removals are ordered by `operations`.
    pub async fn apply(
        self: &Arc<Self>,
        state: AppState,
        actor: app_user::Model,
        change: TokenChange,
    ) -> Result<(), ApiError> {
        let controller = Arc::clone(self);
        let task = tokio::spawn(async move {
            let _guard = controller.operations.lock().await;
            match change {
                TokenChange::Set { token, identity } => {
                    state
                        .keys
                        .put(
                            Actor::Person(&actor),
                            Feature::Telegram,
                            TOKEN_OBJECT,
                            Owner::System,
                            &token,
                        )
                        .await?;
                    controller.run_locked(state, token, identity).await;
                }
                TokenChange::Clear => {
                    state
                        .keys
                        .revoke(
                            Actor::Person(&actor),
                            Feature::Telegram,
                            TOKEN_OBJECT,
                            Owner::System,
                        )
                        .await?;
                    controller.stop_locked().await;
                }
            }
            Ok::<(), ApiError>(())
        });
        task.await.map_err(|error| {
            ApiError::new(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                format!("the Telegram update task stopped: {error}"),
            )
        })?
    }
}

/// A token change requested by the administrator.
pub enum TokenChange {
    Set {
        token: String,
        identity: Option<TelegramUser>,
    },
    Clear,
}

/// Check a token with Telegram before the service stores it; returns the bot identity.
pub async fn check_token(base: &str, token: &str) -> Result<TelegramUser, TelegramError> {
    let api = TelegramApi::new(base, token);
    match tokio::time::timeout(Duration::from_secs(15), api.get_me()).await {
        Ok(result) => result,
        Err(_) => Err(TelegramError {
            code: 0,
            description: "the request to Telegram timed out".to_owned(),
            retry_after: None,
        }),
    }
}

/// Start the bot saved in the vault at service boot. No token means the channel stays off.
pub async fn start_saved(state: AppState) {
    match state
        .keys
        .peek(
            Actor::Service,
            Feature::Telegram,
            TOKEN_OBJECT,
            Owner::System,
        )
        .await
    {
        Ok(token) => {
            state
                .telegram
                .run(state.clone(), token.expose().to_owned(), None)
                .await;
        }
        Err(crate::keys::Error::NotFound) => {}
        Err(error) => {
            tracing::error!(error = %error, "could not read the saved Telegram token");
            state
                .telegram
                .set_error(&format!("Could not read the saved Telegram token: {error}"))
                .await;
        }
    }
}

/// Per-place mutexes, removed from the map as soon as the last waiter releases them.
#[derive(Default)]
struct PlaceLocks {
    entries: StdMutex<HashMap<String, Arc<Mutex<()>>>>,
}

struct PlaceLockGuard<'a> {
    places: &'a PlaceLocks,
    key: String,
    lock: Option<Arc<Mutex<()>>>,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl PlaceLocks {
    async fn lock(&self, key: &str) -> PlaceLockGuard<'_> {
        let lock = {
            let mut entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            entries
                .entry(key.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        // Build the guard before awaiting so cancellation while waiting still
        // releases this reference and removes an otherwise idle entry.
        let mut guard = PlaceLockGuard {
            places: self,
            key: key.to_owned(),
            lock: Some(lock),
            guard: None,
        };
        let waiting = Arc::clone(guard.lock.as_ref().expect("lock is present")).lock_owned();
        guard.guard = Some(waiting.await);
        guard
    }
}

impl Drop for PlaceLockGuard<'_> {
    fn drop(&mut self) {
        drop(self.guard.take());
        drop(self.lock.take());
        let mut entries = self
            .places
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if entries
            .get(&self.key)
            .is_some_and(|entry| Arc::strong_count(entry) == 1)
        {
            entries.remove(&self.key);
        }
    }
}

/// Per-place update queues whose idle entries and worker tasks end when drained.
struct PlaceQueues<T> {
    inner: StdMutex<QueueInner<T>>,
}

struct QueueInner<T> {
    entries: HashMap<String, QueueEntry<T>>,
    next_id: u64,
}

struct QueueEntry<T> {
    id: u64,
    sender: tokio::sync::mpsc::UnboundedSender<T>,
}

impl<T> Default for PlaceQueues<T> {
    fn default() -> Self {
        Self {
            inner: StdMutex::new(QueueInner {
                entries: HashMap::new(),
                next_id: 0,
            }),
        }
    }
}

fn insert_queue<T>(
    inner: &mut QueueInner<T>,
    key: &str,
    item: T,
) -> (u64, tokio::sync::mpsc::UnboundedReceiver<T>) {
    inner.next_id += 1;
    let id = inner.next_id;
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let _ = sender.send(item);
    inner
        .entries
        .insert(key.to_owned(), QueueEntry { id, sender });
    (id, receiver)
}

impl<T> PlaceQueues<T> {
    /// Sends to the existing queue, or returns a fresh receiver when a worker must start.
    fn send(&self, key: &str, item: T) -> Option<(u64, tokio::sync::mpsc::UnboundedReceiver<T>)> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = inner.entries.get(key) {
            match entry.sender.send(item) {
                Ok(()) => return None,
                Err(tokio::sync::mpsc::error::SendError(item)) => {
                    inner.entries.remove(key);
                    return Some(insert_queue(&mut inner, key, item));
                }
            }
        }
        Some(insert_queue(&mut inner, key, item))
    }

    /// Takes the next queued item, or removes this idle queue under the same lock.
    fn next_or_finish(
        &self,
        key: &str,
        id: u64,
        receiver: &mut tokio::sync::mpsc::UnboundedReceiver<T>,
    ) -> Option<T> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match receiver.try_recv() {
            Ok(item) => Some(item),
            Err(
                tokio::sync::mpsc::error::TryRecvError::Empty
                | tokio::sync::mpsc::error::TryRecvError::Disconnected,
            ) => {
                if inner.entries.get(key).is_some_and(|entry| entry.id == id) {
                    inner.entries.remove(key);
                }
                None
            }
        }
    }

    fn spawn_worker<F, Fut>(
        self: &Arc<Self>,
        key: String,
        id: u64,
        receiver: tokio::sync::mpsc::UnboundedReceiver<T>,
        handle: F,
    ) where
        T: Send + 'static,
        F: Fn(T) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut worker = QueueWorker {
            queues: Arc::clone(self),
            key,
            id,
            receiver: Some(receiver),
        };
        tokio::spawn(async move {
            while let Some(item) = worker.next() {
                handle(item).await;
            }
        });
    }
}

struct QueueWorker<T> {
    queues: Arc<PlaceQueues<T>>,
    key: String,
    id: u64,
    receiver: Option<tokio::sync::mpsc::UnboundedReceiver<T>>,
}

impl<T> QueueWorker<T> {
    fn next(&mut self) -> Option<T> {
        let receiver = self.receiver.as_mut().expect("worker receiver is present");
        self.queues.next_or_finish(&self.key, self.id, receiver)
    }
}

impl<T> Drop for QueueWorker<T> {
    fn drop(&mut self) {
        // Drop the receiver first so a concurrent send observes the closed
        // channel and starts a fresh queue instead of enqueueing to this one.
        drop(self.receiver.take());
        let mut inner = self
            .queues
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner
            .entries
            .get(&self.key)
            .is_some_and(|entry| entry.id == self.id)
        {
            inner.entries.remove(&self.key);
        }
    }
}

fn is_fatal_poll_error(error: &TelegramError) -> bool {
    matches!(error.code, 401 | 404)
}

fn retry_delay(error: &TelegramError, backoff: Duration) -> Duration {
    match error.retry_after {
        Some(seconds) if seconds > 0 => Duration::from_secs(seconds),
        _ => backoff.min(RETRY_MAX_BACKOFF),
    }
}

async fn wait_stopped(shutdown: &mut watch::Receiver<bool>) {
    if *shutdown.borrow() {
        return;
    }
    let _ = shutdown.changed().await;
}

/// Sleep unless shutdown arrives first; returns true when it is time to stop.
async fn wait_or_stop(shutdown: &mut watch::Receiver<bool>, delay: Duration) -> bool {
    if *shutdown.borrow() {
        return true;
    }
    tokio::select! {
        _ = shutdown.changed() => true,
        _ = tokio::time::sleep(delay) => false,
    }
}

pub struct TelegramBot {
    state: AppState,
    api: TelegramApi,
    /// One lock per Telegram place: turns of one conversation never race each other.
    places: PlaceLocks,
    /// Per-place update queues keep messages of one chat/topic in arrival order while
    /// different chats still run concurrently.
    queues: Arc<PlaceQueues<Update>>,
}

impl TelegramBot {
    pub fn new(state: AppState, api: TelegramApi) -> Arc<Self> {
        Arc::new(Self {
            state,
            api,
            places: PlaceLocks::default(),
            queues: Arc::new(PlaceQueues::default()),
        })
    }

    async fn poll(self: &Arc<Self>, mut shutdown: watch::Receiver<bool>) -> Option<String> {
        let mut offset: Option<i64> = None;
        let mut backoff = RETRY_AFTER_FAILURE;
        let mut fatal = None;
        loop {
            if *shutdown.borrow() {
                break;
            }
            let result = tokio::select! {
                _ = wait_stopped(&mut shutdown) => break,
                result = self.api.get_updates(offset, POLL_TIMEOUT_SECONDS) => result,
            };
            match result {
                Ok(updates) => {
                    backoff = RETRY_AFTER_FAILURE;
                    self.state.telegram.clear_error().await;
                    for update in updates {
                        offset = Some(update.update_id + 1);
                        self.enqueue(update).await;
                    }
                }
                Err(error) => {
                    if is_fatal_poll_error(&error) {
                        tracing::error!(error = %error, "telegram poll stopped: the bot token was refused");
                        fatal = Some(format!("Telegram: {}", error.description));
                        break;
                    }
                    let delay = retry_delay(&error, backoff);
                    tracing::warn!(
                        error = %error,
                        delay_secs = delay.as_secs(),
                        "telegram poll failed"
                    );
                    if wait_or_stop(&mut shutdown, delay).await {
                        break;
                    }
                    if error.retry_after.is_none() {
                        backoff = (backoff.saturating_mul(2)).min(RETRY_MAX_BACKOFF);
                    }
                }
            }
        }
        self.drain().await;
        topics::drain(SHUTDOWN_DRAIN_TIMEOUT).await;
        fatal
    }

    async fn drain(&self) {
        let deadline = tokio::time::Instant::now() + SHUTDOWN_DRAIN_TIMEOUT;
        loop {
            if self.queues.inner.lock().unwrap().entries.is_empty() {
                return;
            }
            if tokio::time::Instant::now() >= deadline {
                tracing::warn!("telegram: queued messages did not finish before shutdown");
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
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
        if let Some((id, receiver)) = self.queues.send(&key, update) {
            let bot = Arc::clone(self);
            self.queues.spawn_worker(key, id, receiver, move |update| {
                let bot = Arc::clone(&bot);
                async move { bot.handle_update(update).await }
            });
        }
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
                let name = topics::normalize_topic_name(&created.name);
                let place = PlaceKey {
                    chat: chat_id.to_string(),
                    thread: thread_id.to_string(),
                    user: from.id.to_string(),
                };
                let _ = self
                    .resolve_chat_with_title(
                        &place,
                        &user,
                        Some(&name),
                        topics::metadata_for_topic(&name),
                    )
                    .await;
                self.remember_topic_title(&place, &name).await;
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
        let _guard = self.places.lock(&key).await;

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
                    let request =
                        icarus_plugin_api::TranscriptionRequest::new(bytes, mime, "voice.ogg")
                            .language(&language);
                    match client
                        .transcribe(
                            crate::keys::Module::Chat,
                            "transcribing a Telegram voice message",
                            &request,
                        )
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
            .map(topics::normalize_topic_name)
            .filter(|name| !name.is_empty())
        else {
            return;
        };
        let place = PlaceKey {
            chat: message.chat.id.to_string(),
            thread: thread.map(|id| id.to_string()).unwrap_or_default(),
            user: from.id.to_string(),
        };
        let Some((_, chat)) = self.owned_place(&place, user.id).await else {
            return;
        };
        let chat_id = chat.id;
        topics::with_chat_lock(chat_id, || async {
            // Re-read inside the lock: archive or a newer title may have changed the place while
            // this update waited.
            let Some((existing, chat)) = self.owned_place(&place, user.id).await else {
                return;
            };
            let current = chat
                .title
                .as_deref()
                .map(topics::normalize_topic_name)
                .unwrap_or_default();
            // The title worker records metadata before releasing this lock, so an echoed service
            // message matches both the normalized chat title and the stored topic name.
            if topics::topic_title(&existing.metadata) == Some(name.as_str()) && current == name {
                return;
            }
            let _ = repo::update_chat_title(&self.state.db, chat.id, Some(&name)).await;
            let metadata = topics::with_topic_title(&existing.metadata, &name);
            let _ =
                repo::update_channel_place_metadata(&self.state.db, existing.id, metadata).await;
        })
        .await;
    }

    async fn owned_place(
        &self,
        place: &PlaceKey,
        user_id: uuid::Uuid,
    ) -> Option<(crate::entity::channel_place::Model, chat::Model)> {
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
        (chat.owner_id == user_id).then_some((existing, chat))
    }

    /// The chat at this place, only when the resolved person owns it.
    async fn owned_place_chat(&self, place: &PlaceKey, user_id: uuid::Uuid) -> Option<chat::Model> {
        self.owned_place(place, user_id).await.map(|(_, chat)| chat)
    }

    async fn remember_topic_title(&self, place: &PlaceKey, name: &str) {
        let Ok(Some(existing)) = repo::find_channel_place(
            &self.state.db,
            channel::TELEGRAM,
            &place.chat,
            &place.thread,
            &place.user,
        )
        .await
        else {
            return;
        };
        let chat_id = existing.chat_id;
        topics::with_chat_lock(chat_id, || async {
            let Ok(Some(existing)) = repo::find_channel_place(
                &self.state.db,
                channel::TELEGRAM,
                &place.chat,
                &place.thread,
                &place.user,
            )
            .await
            else {
                return;
            };
            let metadata = topics::with_topic_title(&existing.metadata, name);
            let _ =
                repo::update_channel_place_metadata(&self.state.db, existing.id, metadata).await;
        })
        .await;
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
        self.resolve_chat_with_title(place, user, title.as_deref(), json!({}))
            .await
    }

    async fn resolve_chat_with_title(
        &self,
        place: &PlaceKey,
        user: &app_user::Model,
        title: Option<&str>,
        metadata: serde_json::Value,
    ) -> Result<chat::Model, anyhow::Error> {
        channel::resolve_place(&self.state, channel::TELEGRAM, place, user, title, metadata).await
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
                let name = topics::normalize_topic_name(&command.args);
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
                    let rename = async {
                        let Some((_, chat)) = self.owned_place(&place, user.id).await else {
                            if let Some(thread_id) = thread
                                && let Err(error) = self
                                    .api
                                    .edit_forum_topic(message.chat.id, thread_id, &name)
                                    .await
                            {
                                tracing::debug!(error = %error, "telegram editForumTopic");
                            }
                            return;
                        };
                        let chat_id = chat.id;
                        topics::with_chat_lock(chat_id, || async {
                            let existing = repo::find_channel_place(
                                &self.state.db,
                                channel::TELEGRAM,
                                &place.chat,
                                &place.thread,
                                &place.user,
                            )
                            .await
                            .ok()
                            .flatten();
                            if let Some((_, chat)) = self.owned_place(&place, user.id).await {
                                let _ =
                                    repo::update_chat_title(&self.state.db, chat.id, Some(&name))
                                        .await;
                            }
                            if let Some(thread_id) = thread {
                                match self
                                    .api
                                    .edit_forum_topic(message.chat.id, thread_id, &name)
                                    .await
                                {
                                    Ok(()) => {
                                        if let Some(existing) = existing {
                                            let metadata =
                                                topics::with_topic_title(&existing.metadata, &name);
                                            let _ = repo::update_channel_place_metadata(
                                                &self.state.db,
                                                existing.id,
                                                metadata,
                                            )
                                            .await;
                                        }
                                    }
                                    Err(error) => {
                                        tracing::debug!(error = %error, "telegram editForumTopic")
                                    }
                                }
                            }
                        })
                        .await;
                    };
                    rename.await;
                    bot_text(lang, "topic_renamed", TOPIC_RENAMED).replace("{title}", &name)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn poll_retry_delay_honours_retry_after_and_caps_backoff() {
        let error = |code, retry_after| TelegramError {
            code,
            description: "test".to_owned(),
            retry_after,
        };
        assert_eq!(
            retry_delay(&error(429, Some(30)), Duration::from_secs(6)),
            Duration::from_secs(30)
        );
        assert_eq!(
            retry_delay(&error(500, None), Duration::from_secs(6)),
            Duration::from_secs(6)
        );
        assert_eq!(
            retry_delay(&error(500, None), Duration::from_secs(600)),
            RETRY_MAX_BACKOFF
        );
        assert!(is_fatal_poll_error(&error(401, None)));
        assert!(is_fatal_poll_error(&error(404, None)));
        assert!(!is_fatal_poll_error(&error(429, Some(1))));
    }

    #[tokio::test]
    async fn place_locks_are_removed_after_the_last_user() {
        let places = Arc::new(PlaceLocks::default());
        let first = places.lock("same").await;
        let acquired = Arc::new(AtomicBool::new(false));
        let places_for_task = Arc::clone(&places);
        let acquired_for_task = Arc::clone(&acquired);
        let waiting = tokio::spawn(async move {
            let _guard = places_for_task.lock("same").await;
            acquired_for_task.store(true, Ordering::SeqCst);
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!acquired.load(Ordering::SeqCst));
        assert_eq!(places.entries.lock().unwrap().len(), 1);

        drop(first);
        waiting.await.unwrap();
        assert!(acquired.load(Ordering::SeqCst));
        assert!(places.entries.lock().unwrap().is_empty());

        let again = places.lock("same").await;
        assert_eq!(places.entries.lock().unwrap().len(), 1);
        drop(again);
        assert!(places.entries.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn place_lock_cancellation_while_waiting_removes_entry() {
        use std::{
            future::Future,
            task::{Context, Poll, Waker},
        };

        let places = PlaceLocks::default();
        let first = places.lock("same").await;
        let mut waiting = Box::pin(places.lock("same"));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(waiting.as_mut().poll(&mut cx), Poll::Pending));

        // Drop the holder before the cancelled waiter: neither alone may leave
        // the map entry behind.
        drop(first);
        assert_eq!(places.entries.lock().unwrap().len(), 1);
        drop(waiting);
        assert!(places.entries.lock().unwrap().is_empty());
    }

    async fn wait_idle(queues: &PlaceQueues<u32>, seen: &StdMutex<Vec<u32>>, total: usize) {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let done = seen.lock().unwrap().len() == total;
                let empty = queues.inner.lock().unwrap().entries.is_empty();
                if done && empty {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("queue did not drain and clean up");
    }

    #[tokio::test]
    async fn place_queue_preserves_order_and_removes_idle_entry() {
        let queues = Arc::new(PlaceQueues::<u32>::default());
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let handle = {
            let seen = Arc::clone(&seen);
            move |item: u32| {
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock().unwrap().push(item);
                }
            }
        };
        for item in 0..10 {
            if let Some((id, receiver)) = queues.send("place", item) {
                queues.spawn_worker("place".to_owned(), id, receiver, handle.clone());
            }
        }

        wait_idle(&queues, &seen, 10).await;
        assert_eq!(*seen.lock().unwrap(), (0..10).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn place_queue_does_not_lose_updates_racing_cleanup() {
        let queues = Arc::new(PlaceQueues::<u32>::default());
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let handle = {
            let seen = Arc::clone(&seen);
            move |item: u32| {
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock().unwrap().push(item);
                }
            }
        };
        for item in 0..200 {
            if let Some((id, receiver)) = queues.send("place", item) {
                queues.spawn_worker("place".to_owned(), id, receiver, handle.clone());
            }
            tokio::task::yield_now().await;
        }

        wait_idle(&queues, &seen, 200).await;
        assert_eq!(*seen.lock().unwrap(), (0..200).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn panicking_worker_removes_its_queue_entry() {
        let queues = Arc::new(PlaceQueues::<u32>::default());
        let Some((id, receiver)) = queues.send("place", 1) else {
            panic!("a new place starts with an empty queue");
        };
        queues.spawn_worker("place".to_owned(), id, receiver, |_| async {
            panic!("worker panic");
        });

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if queues.inner.lock().unwrap().entries.is_empty() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("panicking worker left its queue entry behind");

        let seen = Arc::new(StdMutex::new(Vec::new()));
        let seen_for_handle = Arc::clone(&seen);
        let handle = move |item: u32| {
            let seen = Arc::clone(&seen_for_handle);
            async move {
                seen.lock().unwrap().push(item);
            }
        };
        let Some((id, receiver)) = queues.send("place", 7) else {
            panic!("a new place starts with an empty queue");
        };
        queues.spawn_worker("place".to_owned(), id, receiver, handle);
        wait_idle(&queues, &seen, 1).await;
        assert_eq!(*seen.lock().unwrap(), vec![7]);
    }

    #[tokio::test]
    async fn different_places_run_concurrently() {
        let queues = Arc::new(PlaceQueues::<u32>::default());
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let done = Arc::new(AtomicUsize::new(0));
        for key in ["a", "b"] {
            let Some((id, receiver)) = queues.send(key, 1) else {
                panic!("a new place starts with an empty queue");
            };
            let barrier = Arc::clone(&barrier);
            let done = Arc::clone(&done);
            queues.spawn_worker(key.to_owned(), id, receiver, move |_| {
                let barrier = Arc::clone(&barrier);
                let done = Arc::clone(&done);
                async move {
                    barrier.wait().await;
                    done.fetch_add(1, Ordering::SeqCst);
                }
            });
        }

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if done.load(Ordering::SeqCst) == 2
                    && queues.inner.lock().unwrap().entries.is_empty()
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("different places did not run concurrently and clean up");
    }
}
