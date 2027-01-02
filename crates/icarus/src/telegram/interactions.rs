//! Link prompts shown in Telegram with inline buttons, and their cancel callbacks.
//!
//! The plugin owns the flow behind the link and waits for it; the engine owns the message, the
//! "Sign in" URL button, the "Cancel" callback button and the status edits.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use icarus_plugin_api::{LinkPrompt, LinkRequest, LinkState};
use serde_json::json;
use tokio::sync::watch;
use uuid::Uuid;

use super::{
    api::{CallbackQuery, TelegramApi, TelegramError},
    bot_text,
    format::escape_html,
};

const INTERACTION_TTL: Duration = Duration::from_secs(15 * 60);

const SIGNIN_REQUIRED: &str = "🔐 To continue, sign in to “{subject}” through the browser.\n\nPress “Sign in”, authorize, and come back to the chat.";
const SIGNIN_BUTTON: &str = "Sign in";
const SIGNIN_CANCEL: &str = "Cancel";
const SIGNIN_SIGNED_IN: &str = "✅ Signed in. You can return to the chat.";
const SIGNIN_CANCELLED: &str = "❌ Sign-in cancelled.";
const SIGNIN_EXPIRED: &str = "⌛ The sign-in link has expired. Ask again.";
const SIGNIN_FAILED: &str = "⚠️ Sign-in did not complete.";

/// Where a prompt goes in Telegram.
#[derive(Clone, Debug)]
pub struct Target {
    pub user_id: Uuid,
    pub telegram_user_id: i64,
    pub chat_id: i64,
    pub thread_id: Option<i64>,
    pub language: String,
}

struct Pending {
    telegram_user_id: i64,
    chat_id: i64,
    message_id: i64,
    language: String,
    api: TelegramApi,
    cancel: watch::Sender<Option<bool>>,
    created: Instant,
}

#[derive(Default)]
pub struct Interactions {
    pending: Mutex<HashMap<String, Pending>>,
}

impl Interactions {
    pub fn new() -> Self {
        Self::default()
    }

    fn prune(&self, map: &mut HashMap<String, Pending>, now: Instant) {
        map.retain(|_, pending| now.duration_since(pending.created) < INTERACTION_TTL);
    }

    pub async fn present(
        self: &Arc<Self>,
        api: TelegramApi,
        target: Target,
        request: LinkRequest,
    ) -> Result<Arc<dyn LinkPrompt>, TelegramError> {
        let key = format!("signin:{}", Uuid::new_v4().simple());
        let text = match request.message {
            Some(message) => escape_html(&message),
            None => signin_text(&target.language, "signin_required", SIGNIN_REQUIRED)
                .replace("{subject}", &escape_html(&request.subject)),
        };
        let button = request.button.unwrap_or_else(|| {
            bot_text(&target.language, "signin_button", SIGNIN_BUTTON).to_owned()
        });
        let markup = json!({
            "inline_keyboard": [[
                {
                    "text": button,
                    "url": request.url,
                },
                {
                    "text": bot_text(&target.language, "signin_cancel", SIGNIN_CANCEL),
                    "callback_data": key,
                },
            ]],
        });
        let sent = api
            .send_message_with_markup(
                target.chat_id,
                &text,
                target.thread_id,
                None,
                Some("HTML"),
                Some(&markup),
            )
            .await?;
        let (cancel, receiver) = watch::channel(None);
        let now = Instant::now();
        {
            let mut map = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.prune(&mut map, now);
            map.insert(
                key.clone(),
                Pending {
                    telegram_user_id: target.telegram_user_id,
                    chat_id: target.chat_id,
                    message_id: sent.message_id,
                    language: target.language,
                    api,
                    cancel,
                    created: now,
                },
            );
        }
        Ok(Arc::new(TelegramLinkPrompt {
            key,
            registry: Arc::clone(self),
            receiver,
        }))
    }

    /// A callback query from a Telegram inline button. Unknown buttons are just acknowledged.
    pub async fn handle_query(&self, api: &TelegramApi, query: CallbackQuery) {
        let Some(data) = query.data.as_deref() else {
            let _ = api.answer_callback_query(&query.id, None).await;
            return;
        };
        if !data.starts_with("signin:") {
            let _ = api.answer_callback_query(&query.id, None).await;
            return;
        }
        let (Some(from), Some(message)) = (query.from.as_ref(), query.message.as_ref()) else {
            let _ = api.answer_callback_query(&query.id, None).await;
            return;
        };
        let now = Instant::now();
        let pending = {
            let mut map = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.prune(&mut map, now);
            match map.get(data) {
                Some(pending)
                    if pending.telegram_user_id == from.id
                        && pending.chat_id == message.chat.id =>
                {
                    map.remove(data)
                }
                _ => None,
            }
        };
        let Some(pending) = pending else {
            let _ = api.answer_callback_query(&query.id, None).await;
            return;
        };
        let _ = api.answer_callback_query(&query.id, None).await;
        let _ = pending.cancel.send(Some(true));
        let text = signin_text(&pending.language, "signin_cancelled", SIGNIN_CANCELLED);
        if let Err(error) = pending
            .api
            .edit_message_text(
                pending.chat_id,
                pending.message_id,
                &text,
                None,
                Some(&remove_keyboard()),
            )
            .await
        {
            tracing::warn!(error = %error, "telegram: could not update the cancelled sign-in message");
        }
    }

    fn remove(&self, key: &str) -> Option<Pending> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key)
    }
}

struct TelegramLinkPrompt {
    key: String,
    registry: Arc<Interactions>,
    receiver: watch::Receiver<Option<bool>>,
}

#[async_trait]
impl LinkPrompt for TelegramLinkPrompt {
    async fn cancelled(&self) {
        let mut receiver = self.receiver.clone();
        loop {
            if receiver.borrow().is_some() {
                return;
            }
            if receiver.changed().await.is_err() {
                return;
            }
        }
    }

    async fn finish(&self, state: LinkState) {
        let Some(pending) = self.registry.remove(&self.key) else {
            return;
        };
        let _ = pending.cancel.send(Some(false));
        let (key, default) = match state {
            LinkState::SignedIn => ("signin_signed_in", SIGNIN_SIGNED_IN),
            LinkState::Cancelled => ("signin_cancelled", SIGNIN_CANCELLED),
            LinkState::Expired => ("signin_expired", SIGNIN_EXPIRED),
            LinkState::Failed => ("signin_failed", SIGNIN_FAILED),
        };
        let text = signin_text(&pending.language, key, default);
        if let Err(error) = pending
            .api
            .edit_message_text(
                pending.chat_id,
                pending.message_id,
                &text,
                None,
                Some(&remove_keyboard()),
            )
            .await
        {
            tracing::warn!(error = %error, "telegram: could not finish the sign-in message");
        }
    }
}

fn signin_text(language: &str, key: &str, default: &str) -> String {
    bot_text(language, key, default)
}

fn remove_keyboard() -> serde_json::Value {
    json!({"inline_keyboard": []})
}

/// Parse the Telegram place into the coordinates a prompt needs.
pub fn parse_place(
    external_chat: &str,
    external_thread: &str,
    external_user: &str,
) -> Option<(i64, Option<i64>, i64)> {
    let chat_id = external_chat.parse::<i64>().ok()?;
    let telegram_user_id = external_user.parse::<i64>().ok()?;
    let thread_id = if external_thread.trim().is_empty() {
        None
    } else {
        Some(external_thread.parse::<i64>().ok()?)
    };
    Some((chat_id, thread_id, telegram_user_id))
}
