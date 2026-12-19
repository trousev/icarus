//! A live reply in Telegram: one message edited as the answer streams, split at the limit,
//! with a plain-text fallback when Telegram rejects our markup.

use std::time::{Duration, Instant};

use super::api::{CAPTION_LIMIT, SentMessage, TelegramApi, TelegramError};
use super::format::{html_to_plain, render_html, split_point, strip_local_refs};

pub const SAFE_LIMIT: usize = 3800;
const EDIT_INTERVAL: Duration = Duration::from_millis(1200);
const TYPING_REFRESH: Duration = Duration::from_secs(4);

pub struct TelegramReply {
    api: TelegramApi,
    chat_id: i64,
    thread_id: Option<i64>,
    anchor: Option<i64>,
    tail: String,
    /// The complete raw answer before splitting or stripping local links.
    full: String,
    message_id: Option<i64>,
    last_edit: Instant,
    last_action: Instant,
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
            tail: String::new(),
            full: String::new(),
            message_id: None,
            last_edit: Instant::now() - EDIT_INTERVAL,
            last_action: Instant::now() - TYPING_REFRESH,
            failed: None,
        }
    }

    pub async fn start(&mut self, action: &str) {
        let _ = self
            .api
            .send_chat_action(self.chat_id, action, self.thread_id)
            .await;
        self.last_action = Instant::now();
    }

    pub async fn push(&mut self, delta: &str) {
        self.tail.push_str(delta);
        self.full.push_str(delta);
        let over_limit = self.tail.chars().count() > SAFE_LIMIT;
        if over_limit || self.last_edit.elapsed() >= EDIT_INTERVAL {
            self.refresh().await;
        }
    }

    pub async fn set_action(&mut self, action: &str) {
        if self.last_action.elapsed() < TYPING_REFRESH {
            return;
        }
        let _ = self
            .api
            .send_chat_action(self.chat_id, action, self.thread_id)
            .await;
        self.last_action = Instant::now();
    }

    pub async fn finish(&mut self, fallback: &str) {
        if self.tail.trim().is_empty() {
            self.tail = fallback.to_owned();
        }
        self.refresh().await;
        if let Some(reason) = self.failed.take() {
            let text = format!("I could not answer: {reason}");
            let _ = self
                .api
                .send_message(self.chat_id, &text, self.thread_id, self.anchor, None)
                .await;
        }
    }

    pub async fn fail(&mut self, message: &str) {
        if !self.tail.trim().is_empty() {
            self.finish("").await;
        }
        let text = warning_text(message);
        let _ = self
            .api
            .send_message(self.chat_id, &text, self.thread_id, self.anchor, None)
            .await;
    }

    pub fn failed(&self) -> Option<&str> {
        self.failed.as_deref()
    }

    pub fn text(&self) -> &str {
        &self.tail
    }

    pub fn full_text(&self) -> &str {
        &self.full
    }

    pub fn set_text(&mut self, text: String) {
        self.tail = text.clone();
        self.full = text;
    }

    async fn refresh(&mut self) {
        loop {
            if self.tail.chars().count() <= SAFE_LIMIT {
                break;
            }
            let cut = split_point(&self.tail, SAFE_LIMIT);
            if cut == 0 || cut >= self.tail.len() {
                break;
            }
            let head: String = self.tail[..cut].to_owned();
            self.tail = self.tail[cut..].trim_start_matches('\n').to_owned();
            self.write(head).await;
            self.message_id = None;
        }
        let body = self.tail.clone();
        if body.trim().is_empty() {
            return;
        }
        self.write(body).await;
        self.last_edit = Instant::now();
    }

    async fn write(&mut self, text: String) {
        // Local file links travel as attachments, never as paths in the message.
        let text = strip_local_refs(&text);
        if text.trim().is_empty() {
            return;
        }
        let html = render_html(&text);
        match self.deliver(self.message_id, &html, Some("HTML")).await {
            Ok(id) => {
                if self.message_id.is_none() {
                    self.message_id = Some(id);
                }
                self.failed = None;
            }
            Err(error) if is_markup_rejection(&error) => {
                let plain = html_to_plain(&html);
                match self.deliver(self.message_id, &plain, None).await {
                    Ok(id) => {
                        if self.message_id.is_none() {
                            self.message_id = Some(id);
                        }
                        self.failed = None;
                    }
                    Err(error) => self.remember_failure(error),
                }
            }
            Err(error) => self.remember_failure(error),
        }
    }

    fn remember_failure(&mut self, error: TelegramError) {
        if !is_not_modified(&error) {
            self.failed = Some(error.to_string());
        }
    }

    async fn deliver(
        &mut self,
        message_id: Option<i64>,
        text: &str,
        parse_mode: Option<&str>,
    ) -> Result<i64, TelegramError> {
        if let Some(message_id) = message_id {
            match self
                .api
                .edit_message_text(self.chat_id, message_id, text, parse_mode)
                .await
            {
                Ok(()) => return Ok(message_id),
                Err(error) if is_not_modified(&error) => return Ok(message_id),
                Err(error) => return Err(error),
            }
        }
        let sent = self.send_new(text, parse_mode).await?;
        Ok(sent.message_id)
    }

    async fn send_new(
        &self,
        text: &str,
        parse_mode: Option<&str>,
    ) -> Result<SentMessage, TelegramError> {
        match self
            .api
            .send_message(self.chat_id, text, self.thread_id, None, parse_mode)
            .await
        {
            Ok(sent) => Ok(sent),
            Err(error) if self.thread_id.is_some() && self.anchor.is_some() => {
                // Older Telegram surfaces put a reply to a message from the topic into the topic
                // even when `message_thread_id` is rejected.
                self.api
                    .send_message(self.chat_id, text, None, self.anchor, parse_mode)
                    .await
                    .map_err(|_| error)
            }
            Err(error) => Err(error),
        }
    }
}

fn is_not_modified(error: &TelegramError) -> bool {
    error
        .description
        .to_lowercase()
        .contains("message is not modified")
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
