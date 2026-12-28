//! Telegram topics follow the conversation title and disappear with an archived chat.
//!
//! The panel, AI titles and the OpenAI entry all change a chat title in the engine, while the
//! topic lives in Telegram. These hooks run in the background, serialized per chat, and store the
//! last name written to the topic in `channel_place.metadata` so an echoed `forum_topic_edited`
//! update is not written back as a new title.

use std::{
    future::Future,
    sync::{Arc, OnceLock},
    time::Duration,
};

use sea_orm::DatabaseConnection;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{PlaceLocks, PlaceQueues, TOKEN_OBJECT, api::TelegramApi};
use crate::{
    channel,
    config::Config,
    keys::{Actor, Feature, Owner, Vault},
    repo,
};

/// Per the Bot API: topic names are limited to 128 characters.
pub const TOPIC_NAME_LIMIT: usize = 128;
const METADATA_TOPIC_TITLE: &str = "topic_title";
const TOPIC_CALL_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) fn normalize_topic_name(title: &str) -> String {
    let collapsed = title.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(TOPIC_NAME_LIMIT).collect()
}

pub(super) fn topic_title(metadata: &Value) -> Option<&str> {
    metadata
        .get(METADATA_TOPIC_TITLE)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
}

pub(super) fn with_topic_title(metadata: &Value, title: &str) -> Value {
    let mut next = if metadata.is_object() {
        metadata.clone()
    } else {
        json!({})
    };
    next[METADATA_TOPIC_TITLE] = json!(title);
    next
}

pub(super) fn metadata_for_topic(title: &str) -> Value {
    let name = normalize_topic_name(title);
    if name.is_empty() {
        json!({})
    } else {
        json!({ METADATA_TOPIC_TITLE: name })
    }
}

enum TopicTask {
    Title {
        api: TelegramApi,
        db: DatabaseConnection,
        chat_id: Uuid,
        title: String,
    },
    Delete {
        api: TelegramApi,
        db: DatabaseConnection,
        chat_id: Uuid,
    },
}

static TOPIC_QUEUES: OnceLock<Arc<PlaceQueues<TopicTask>>> = OnceLock::new();
static CHAT_LOCKS: OnceLock<PlaceLocks> = OnceLock::new();

/// Serialize every topic operation of one chat: panel/AI title tasks, Telegram `/rename`,
/// `forum_topic_edited` and archive deletion all take this lock before touching the place or
/// calling Telegram. The title worker re-reads the current chat title inside the lock, so a
/// queued stale rename cannot overwrite a newer title chosen while it waited.
pub(super) async fn with_chat_lock<F, Fut, T>(chat_id: Uuid, action: F) -> T
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    let locks = CHAT_LOCKS.get_or_init(PlaceLocks::default);
    let _guard = locks.lock(&chat_id.to_string()).await;
    action().await
}

fn queues() -> &'static Arc<PlaceQueues<TopicTask>> {
    TOPIC_QUEUES.get_or_init(|| Arc::new(PlaceQueues::default()))
}

fn enqueue(chat_id: Uuid, task: TopicTask) {
    let key = chat_id.to_string();
    let queues = queues();
    if let Some((id, receiver)) = queues.send(&key, task) {
        queues.spawn_worker(key, id, receiver, |task| async move {
            apply(task).await;
        });
    }
}

async fn api_for(config: &Config, keys: &Vault) -> Option<TelegramApi> {
    let token = keys
        .peek(
            Actor::Service,
            Feature::Telegram,
            TOKEN_OBJECT,
            Owner::System,
        )
        .await
        .ok()?;
    Some(TelegramApi::new(&config.telegram_api_base, token.expose()))
}

/// A chat title changed outside Telegram: rename its topic, if the chat has one.
pub async fn spawn_title_change(
    config: &Config,
    keys: &Vault,
    db: &DatabaseConnection,
    chat_id: Uuid,
    title: &str,
) {
    let Some(api) = api_for(config, keys).await else {
        return;
    };
    let title = normalize_topic_name(title);
    if title.is_empty() {
        return;
    }
    enqueue(
        chat_id,
        TopicTask::Title {
            api,
            db: db.clone(),
            chat_id,
            title,
        },
    );
}

/// A chat moved into the archive: delete its Telegram topic together with the messages.
pub async fn spawn_archive(config: &Config, keys: &Vault, db: &DatabaseConnection, chat_id: Uuid) {
    let Some(api) = api_for(config, keys).await else {
        return;
    };
    enqueue(
        chat_id,
        TopicTask::Delete {
            api,
            db: db.clone(),
            chat_id,
        },
    );
}

async fn apply(task: TopicTask) {
    match task {
        TopicTask::Title {
            api,
            db,
            chat_id,
            title,
        } => apply_title(api, &db, chat_id, &title).await,
        TopicTask::Delete { api, db, chat_id } => apply_delete(api, &db, chat_id).await,
    }
}

async fn apply_title(api: TelegramApi, db: &DatabaseConnection, chat_id: Uuid, title: &str) {
    let title = title.to_owned();
    with_chat_lock(chat_id, || {
        let api = api.clone();
        let db = db.clone();
        let title = title.clone();
        async move {
            let Some(chat) = repo::find_chat(&db, chat_id).await.ok().flatten() else {
                return;
            };
            let current = chat
                .title
                .as_deref()
                .map(normalize_topic_name)
                .unwrap_or_default();
            if current != title {
                // A newer title replaced this queued task while it was waiting.
                return;
            }
            let places = match repo::channel_places_for_chat(&db, chat_id).await {
                Ok(places) => places,
                Err(error) => {
                    tracing::warn!(error = %error, %chat_id, "telegram: could not read topic places");
                    return;
                }
            };
            for place in places {
                if place.channel != channel::TELEGRAM || place.external_thread.is_empty() {
                    continue;
                }
                if topic_title(&place.metadata) == Some(title.as_str()) {
                    continue;
                }
                let Ok(external_chat) = place.external_chat.parse::<i64>() else {
                    continue;
                };
                let Ok(thread_id) = place.external_thread.parse::<i64>() else {
                    continue;
                };
                let result = tokio::time::timeout(
                    TOPIC_CALL_TIMEOUT,
                    api.edit_forum_topic(external_chat, thread_id, &title),
                )
                .await;
                match result {
                    Ok(Ok(())) => {
                        let metadata = with_topic_title(&place.metadata, &title);
                        if let Err(error) =
                            repo::update_channel_place_metadata(&db, place.id, metadata).await
                        {
                            tracing::warn!(error = %error, %chat_id, "telegram: topic title metadata");
                        }
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(
                            error = %error,
                            %chat_id,
                            thread_id,
                            "telegram: topic title was not changed"
                        );
                    }
                    Err(_) => {
                        tracing::warn!(%chat_id, thread_id, "telegram: topic title request timed out");
                    }
                }
            }
        }
    })
    .await;
}

async fn apply_delete(api: TelegramApi, db: &DatabaseConnection, chat_id: Uuid) {
    with_chat_lock(chat_id, || {
        let api = api.clone();
        let db = db.clone();
        async move {
            let places = match repo::channel_places_for_chat(&db, chat_id).await {
                Ok(places) => places,
                Err(error) => {
                    tracing::warn!(error = %error, %chat_id, "telegram: could not read topic places");
                    return;
                }
            };
            for place in places {
                if place.channel != channel::TELEGRAM || place.external_thread.is_empty() {
                    continue;
                }
                let Ok(external_chat) = place.external_chat.parse::<i64>() else {
                    continue;
                };
                let Ok(thread_id) = place.external_thread.parse::<i64>() else {
                    continue;
                };
                let result = tokio::time::timeout(
                    TOPIC_CALL_TIMEOUT,
                    api.delete_forum_topic(external_chat, thread_id),
                )
                .await;
                match result {
                    Ok(Ok(())) => {
                        if let Err(error) = repo::delete_channel_place(&db, place.id).await {
                            tracing::warn!(error = %error, %chat_id, "telegram: topic place cleanup");
                        }
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(
                            error = %error,
                            %chat_id,
                            thread_id,
                            "telegram: topic was not deleted on archive"
                        );
                    }
                    Err(_) => {
                        tracing::warn!(%chat_id, thread_id, "telegram: topic delete request timed out");
                    }
                }
            }
        }
    })
    .await;
}

/// Wait until all background topic tasks have drained or the timeout expires.
pub(super) async fn drain(timeout: Duration) {
    let Some(queues) = TOPIC_QUEUES.get() else {
        return;
    };
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if queues
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .is_empty()
        {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            tracing::warn!("telegram: topic tasks did not finish before shutdown");
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
