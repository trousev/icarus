//! A Telegram reply: the whole answer is sent once it is ready, split at the limit, with a
//! plain-text fallback when Telegram rejects our markup. While the turn runs a heartbeat keeps
//! the chat action alive even through silent thinking and tool execution; messages are never
//! edited as the answer grows.

use std::time::Duration;

use super::api::{CAPTION_LIMIT, TelegramApi, TelegramError};
use super::format::{html_to_plain, render_html, split_point, strip_local_refs};

pub const SAFE_LIMIT: usize = 3800;
const TYPING_REFRESH: Duration = Duration::from_secs(4);
const TYPING_STOP_GRACE: Duration = Duration::from_secs(1);

pub struct TelegramReply {
    api: TelegramApi,
    chat_id: i64,
    thread_id: Option<i64>,
    anchor: Option<i64>,
    text: String,
    typing: Option<TypingPulse>,
    failed: Option<String>,
}

impl TelegramReply {
    pub fn new(
        api: TelegramApi,
        chat_id: i64,
        thread_id: Option<i64>,
        anchor: Option<i64>,
    ) -> Self {
        Self {
            api,
            chat_id,
            thread_id,
            anchor,
            text: String::new(),
            typing: None,
            failed: None,
        }
    }

    pub async fn start(&mut self, action: &str) {
        if let Some(mut typing) = self.typing.take() {
            typing.stop().await;
        }
        let _ = self
            .api
            .send_chat_action(self.chat_id, action, self.thread_id)
            .await;
        self.typing = Some(TypingPulse::start(
            self.api.clone(),
            self.chat_id,
            self.thread_id,
            action,
            TYPING_REFRESH,
        ));
    }

    pub fn push(&mut self, delta: &str) {
        self.text.push_str(delta);
    }

    pub async fn finish(&mut self, fallback: &str) {
        self.stop_typing().await;
        if self.text.trim().is_empty() {
            self.text = fallback.to_owned();
        }
        self.send_all().await;
        if let Some(reason) = self.failed.take() {
            let text = format!("I could not answer: {reason}");
            let _ = self
                .api
                .send_message(self.chat_id, &text, self.thread_id, self.anchor, None)
                .await;
        }
    }

    pub async fn fail(&mut self, message: &str) {
        self.stop_typing().await;
        if !self.text.trim().is_empty() {
            self.finish("").await;
        }
        let text = warning_text(message);
        let _ = self
            .api
            .send_message(self.chat_id, &text, self.thread_id, self.anchor, None)
            .await;
    }

    async fn stop_typing(&mut self) {
        if let Some(mut typing) = self.typing.take() {
            typing.stop().await;
        }
    }

    pub fn full_text(&self) -> &str {
        &self.text
    }

    async fn send_all(&mut self) {
        // Local file links travel as attachments, never as paths in the message.
        self.text = strip_local_refs(&self.text);
        loop {
            if self.text.chars().count() <= SAFE_LIMIT {
                break;
            }
            let cut = split_point(&self.text, SAFE_LIMIT);
            if cut == 0 || cut >= self.text.len() {
                break;
            }
            let head: String = self.text[..cut].to_owned();
            self.text = self.text[cut..].trim_start_matches('\n').to_owned();
            self.write_new(head).await;
        }
        let body = self.text.clone();
        if body.trim().is_empty() {
            return;
        }
        self.write_new(body).await;
    }

    async fn write_new(&mut self, text: String) {
        if text.trim().is_empty() {
            return;
        }
        let html = render_html(&text);
        match self.send_new(&html, Some("HTML")).await {
            Ok(()) => {}
            Err(error) if is_markup_rejection(&error) => {
                let plain = html_to_plain(&html);
                if let Err(error) = self.send_new(&plain, None).await {
                    self.remember_failure(error);
                }
            }
            Err(error) => self.remember_failure(error),
        }
    }

    fn remember_failure(&mut self, error: TelegramError) {
        if self.failed.is_none() {
            self.failed = Some(error.to_string());
        }
    }

    async fn send_new(&self, text: &str, parse_mode: Option<&str>) -> Result<(), TelegramError> {
        match self
            .api
            .send_message(self.chat_id, text, self.thread_id, None, parse_mode)
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if self.thread_id.is_some() && self.anchor.is_some() => {
                // Older Telegram surfaces put a reply to a message from the topic into the topic
                // even when `message_thread_id` is rejected.
                self.api
                    .send_message(self.chat_id, text, None, self.anchor, parse_mode)
                    .await
                    .map(|_| ())
                    .map_err(|_| error)
            }
            Err(error) => Err(error),
        }
    }
}

/// Refreshes the chat action on a timer, independent of turn events, and stops cleanly before
/// the final message is sent.
struct TypingPulse {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl TypingPulse {
    fn start(
        api: TelegramApi,
        chat_id: i64,
        thread_id: Option<i64>,
        action: &str,
        interval: Duration,
    ) -> Self {
        let action = action.to_owned();
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = &mut stopped => break,
                    _ = tokio::time::sleep(interval) => {}
                }
                let _ = api.send_chat_action(chat_id, &action, thread_id).await;
            }
        });
        Self {
            stop: Some(stop),
            task,
        }
    }

    async fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
            if tokio::time::timeout(TYPING_STOP_GRACE, &mut self.task)
                .await
                .is_err()
            {
                self.task.abort();
                let _ = (&mut self.task).await;
            }
        }
    }
}

impl Drop for TypingPulse {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.task.abort();
    }
}

fn is_markup_rejection(error: &TelegramError) -> bool {
    if error.markup_rejected() {
        return true;
    }
    if error.code != 400 {
        return false;
    }
    let text = error.description.to_lowercase();
    ["url", "tag", "entity", "character", "formatting"]
        .iter()
        .any(|needle| text.contains(needle))
}

/// Sends files referenced by local Markdown links in the answer.
pub async fn deliver_files(
    api: &TelegramApi,
    chat_id: i64,
    thread_id: Option<i64>,
    files: &[(String, String)],
    read: impl Fn(&str) -> Option<(String, String, Vec<u8>)>,
) -> Vec<String> {
    let mut errors = Vec::new();
    for (label, target) in files {
        let Some((name, mime, bytes)) = read(target) else {
            errors.push(format!(
                "«{label}»: the file was not found or is unavailable"
            ));
            continue;
        };
        if bytes.is_empty() {
            errors.push(format!("«{label}»: the file is empty"));
            continue;
        }
        if bytes.len() as u64 > super::api::UPLOAD_LIMIT {
            errors.push(format!("«{label}»: the file is larger than 50 MB"));
            continue;
        }
        let caption = (!label.is_empty()).then(|| {
            let short: String = label.chars().take(CAPTION_LIMIT).collect();
            render_html(&short)
        });
        let photo = mime == "image/png" || mime == "image/jpeg" || mime == "image/webp";
        let result = if photo && bytes.len() as u64 <= super::api::PHOTO_LIMIT {
            api.send_photo(chat_id, bytes, &name, &mime, caption.as_deref(), thread_id)
                .await
        } else {
            api.send_document(chat_id, bytes, &name, &mime, caption.as_deref(), thread_id)
                .await
        };
        if let Err(error) = result {
            errors.push(format!("«{label}»: {error}"));
        }
    }
    errors
}

/// A failure message with one leading warning sign; localized strings may already carry one.
fn warning_text(message: &str) -> String {
    let message = message.trim_start();
    if message.starts_with("⚠️") {
        message.to_owned()
    } else {
        format!("⚠️ {message}")
    }
}

pub fn describe_error(error: &TelegramError) -> String {
    match error.code {
        401 => "Telegram rejected the bot token".to_owned(),
        413 => "Telegram refused the upload: the file is too large".to_owned(),
        _ => format!("Telegram: {}", error.description),
    }
}

#[cfg(test)]
mod tests {
    use super::warning_text;

    #[test]
    fn failure_message_gets_one_warning_sign() {
        assert_eq!(warning_text("the turn failed"), "⚠️ the turn failed");
        assert_eq!(warning_text("⚠️ already warned"), "⚠️ already warned");
    }
}
