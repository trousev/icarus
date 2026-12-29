//! A small Telegram Bot API client: long polling, messages, actions and files.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

pub const MESSAGE_LIMIT: usize = 4096;
pub const PHOTO_LIMIT: u64 = 10 * 1024 * 1024;
pub const UPLOAD_LIMIT: u64 = 50 * 1024 * 1024;
pub const DOWNLOAD_LIMIT: u64 = 20 * 1024 * 1024;
pub const CAPTION_LIMIT: usize = 1024;

#[derive(Clone, Debug, Deserialize)]
pub struct TelegramUser {
    pub id: i64,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub first_name: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TelegramChat {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PhotoSize {
    pub file_id: String,
    #[serde(default)]
    pub width: Option<i64>,
    #[serde(default)]
    pub height: Option<i64>,
    #[serde(default)]
    pub file_size: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Document {
    pub file_id: String,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub file_size: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Voice {
    pub file_id: String,
    #[serde(default)]
    pub duration: Option<i64>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub file_size: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Location {
    pub latitude: f64,
    pub longitude: f64,
    #[serde(default)]
    pub horizontal_accuracy: Option<f64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Venue {
    pub location: Location,
    pub title: String,
    pub address: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct MessageEntity {
    #[serde(rename = "type")]
    pub kind: String,
    pub offset: usize,
    pub length: usize,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ForumTopicCreated {
    pub name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ForumTopicEdited {
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Message {
    pub message_id: i64,
    pub chat: TelegramChat,
    #[serde(default)]
    pub from: Option<TelegramUser>,
    #[serde(default)]
    pub message_thread_id: Option<i64>,
    #[serde(default)]
    pub is_topic_message: Option<bool>,
    #[serde(default)]
    pub forum_topic_created: Option<ForumTopicCreated>,
    #[serde(default)]
    pub forum_topic_edited: Option<ForumTopicEdited>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub entities: Vec<MessageEntity>,
    #[serde(default)]
    pub caption_entities: Vec<MessageEntity>,
    #[serde(default)]
    pub location: Option<Location>,
    #[serde(default)]
    pub venue: Option<Venue>,
    #[serde(default)]
    pub photo: Option<Vec<PhotoSize>>,
    #[serde(default)]
    pub document: Option<Document>,
    #[serde(default)]
    pub voice: Option<Voice>,
    #[serde(default)]
    pub video: Option<Value>,
    #[serde(default)]
    pub video_note: Option<Value>,
    #[serde(default)]
    pub audio: Option<Value>,
    #[serde(default)]
    pub sticker: Option<Value>,
    #[serde(default)]
    pub media_group_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CallbackQuery {
    pub id: String,
    #[serde(default)]
    pub from: Option<TelegramUser>,
    #[serde(default)]
    pub message: Option<Message>,
    #[serde(default)]
    pub data: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Update {
    pub update_id: i64,
    #[serde(default)]
    pub message: Option<Message>,
    #[serde(default)]
    pub callback_query: Option<CallbackQuery>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SentMessage {
    pub message_id: i64,
    #[serde(default)]
    pub message_thread_id: Option<i64>,
    #[serde(default)]
    pub is_topic_message: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TelegramFile {
    pub file_id: String,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub file_size: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct TelegramError {
    pub code: u16,
    pub description: String,
    pub retry_after: Option<u64>,
}

impl TelegramError {
    pub fn markup_rejected(&self) -> bool {
        let text = self.description.to_lowercase();
        text.contains("can't parse entities")
            || text.contains("cannot parse entities")
            || text.contains("parse entities")
            || text.contains("unsupported start tag")
            || text.contains("unclosed")
    }
}

fn transport_error(error: reqwest::Error) -> TelegramError {
    // Never expose the URL: it contains the bot token.
    let description = if error.is_timeout() {
        "the request to Telegram timed out"
    } else if error.is_connect() {
        "could not connect to Telegram"
    } else {
        "network error talking to Telegram"
    };
    TelegramError {
        code: 0,
        description: description.to_owned(),
        retry_after: None,
    }
}

fn parse_error(error: serde_json::Error) -> TelegramError {
    TelegramError {
        code: 0,
        description: format!("Telegram returned a malformed response: {error}"),
        retry_after: None,
    }
}

impl std::fmt::Display for TelegramError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Telegram: {} ({})", self.description, self.code)
    }
}

impl std::error::Error for TelegramError {}

#[derive(Clone)]
pub struct TelegramApi {
    client: reqwest::Client,
    base: String,
    token: String,
}

impl TelegramApi {
    pub fn new(base: &str, token: &str) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_default();
        Self {
            client,
            base: base.trim_end_matches('/').to_owned(),
            token: token.to_owned(),
        }
    }

    fn url(&self, method: &str) -> String {
        format!("{}/bot{}/{method}", self.base, self.token)
    }

    async fn call(&self, method: &str, body: Value) -> Result<Value, TelegramError> {
        let response = self
            .client
            .post(self.url(method))
            .json(&body)
            .send()
            .await
            .map_err(transport_error)?;
        let status = response.status().as_u16();
        let raw = response.text().await.unwrap_or_default();
        let parsed: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        if parsed["ok"].as_bool() == Some(true) {
            return Ok(parsed["result"].clone());
        }
        Err(TelegramError {
            code: parsed["error_code"].as_u64().unwrap_or(status as u64) as u16,
            description: parsed["description"]
                .as_str()
                .unwrap_or("the Bot API refused the request")
                .to_owned(),
            retry_after: parsed["parameters"]["retry_after"].as_u64(),
        })
    }

    pub async fn get_me(&self) -> Result<TelegramUser, TelegramError> {
        let value = self.call("getMe", json!({})).await?;
        serde_json::from_value(value).map_err(parse_error)
    }

    pub async fn set_my_commands(&self, commands: &[(&str, &str)]) -> Result<(), TelegramError> {
        let commands: Vec<Value> = commands
            .iter()
            .map(|(command, description)| json!({"command": command, "description": description}))
            .collect();
        self.call("setMyCommands", json!({"commands": commands}))
            .await?;
        Ok(())
    }

    pub async fn get_updates(
        &self,
        offset: Option<i64>,
        timeout: u64,
    ) -> Result<Vec<Update>, TelegramError> {
        let mut body = json!({
            "timeout": timeout,
            "allowed_updates": ["message", "callback_query"],
        });
        if let Some(offset) = offset {
            body["offset"] = json!(offset);
        }
        let value = self.call("getUpdates", body).await?;
        serde_json::from_value(value).map_err(parse_error)
    }

    pub async fn send_message(
        &self,
        chat_id: i64,
        text: &str,
        thread_id: Option<i64>,
        reply_to: Option<i64>,
        parse_mode: Option<&str>,
    ) -> Result<SentMessage, TelegramError> {
        self.send_message_with_markup(chat_id, text, thread_id, reply_to, parse_mode, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_message_with_markup(
        &self,
        chat_id: i64,
        text: &str,
        thread_id: Option<i64>,
        reply_to: Option<i64>,
        parse_mode: Option<&str>,
        reply_markup: Option<&Value>,
    ) -> Result<SentMessage, TelegramError> {
        let mut body = json!({"chat_id": chat_id, "text": text});
        if let Some(thread) = thread_id {
            body["message_thread_id"] = json!(thread);
        }
        if let Some(reply) = reply_to {
            body["reply_to_message_id"] = json!(reply);
        }
        if let Some(mode) = parse_mode {
            body["parse_mode"] = json!(mode);
        }
        if let Some(markup) = reply_markup {
            body["reply_markup"] = markup.clone();
        }
        let value = self.call("sendMessage", body).await?;
        serde_json::from_value(value).map_err(parse_error)
    }

    pub async fn edit_message_text(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
        parse_mode: Option<&str>,
        reply_markup: Option<&Value>,
    ) -> Result<(), TelegramError> {
        let mut body = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "text": text,
        });
        if let Some(mode) = parse_mode {
            body["parse_mode"] = json!(mode);
        }
        if let Some(markup) = reply_markup {
            body["reply_markup"] = markup.clone();
        }
        self.call("editMessageText", body).await?;
        Ok(())
    }

    pub async fn answer_callback_query(
        &self,
        callback_query_id: &str,
        text: Option<&str>,
    ) -> Result<(), TelegramError> {
        let mut body = json!({"callback_query_id": callback_query_id});
        if let Some(text) = text {
            body["text"] = json!(text);
        }
        self.call("answerCallbackQuery", body).await?;
        Ok(())
    }

    pub async fn send_chat_action(
        &self,
        chat_id: i64,
        action: &str,
        thread_id: Option<i64>,
    ) -> Result<(), TelegramError> {
        let mut body = json!({"chat_id": chat_id, "action": action});
        if let Some(thread) = thread_id {
            body["message_thread_id"] = json!(thread);
        }
        self.call("sendChatAction", body).await?;
        Ok(())
    }

    pub async fn edit_forum_topic(
        &self,
        chat_id: i64,
        thread_id: i64,
        name: &str,
    ) -> Result<(), TelegramError> {
        self.call(
            "editForumTopic",
            json!({"chat_id": chat_id, "message_thread_id": thread_id, "name": name}),
        )
        .await?;
        Ok(())
    }

    pub async fn delete_forum_topic(
        &self,
        chat_id: i64,
        thread_id: i64,
    ) -> Result<(), TelegramError> {
        self.call(
            "deleteForumTopic",
            json!({"chat_id": chat_id, "message_thread_id": thread_id}),
        )
        .await?;
        Ok(())
    }

    pub async fn get_file(&self, file_id: &str) -> Result<TelegramFile, TelegramError> {
        let value = self.call("getFile", json!({"file_id": file_id})).await?;
        serde_json::from_value(value).map_err(parse_error)
    }

    pub async fn download_file(&self, file_path: &str) -> Result<Vec<u8>, TelegramError> {
        let url = format!("{}/file/bot{}/{}", self.base, self.token, file_path);
        let response = self
            .client
            .get(url)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(transport_error)?;
        if !response.status().is_success() {
            return Err(TelegramError {
                code: response.status().as_u16(),
                description: "could not download the file".to_owned(),
                retry_after: None,
            });
        }
        response
            .bytes()
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(transport_error)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_upload(
        &self,
        method: &str,
        field: &str,
        chat_id: i64,
        bytes: Vec<u8>,
        name: &str,
        mime: &str,
        caption: Option<&str>,
        thread_id: Option<i64>,
        parse_mode: Option<&str>,
    ) -> Result<SentMessage, TelegramError> {
        let part = reqwest::multipart::Part::bytes(bytes)
            .file_name(name.to_owned())
            .mime_str(mime)
            .map_err(|error| TelegramError {
                code: 0,
                description: format!("invalid media type: {error}"),
                retry_after: None,
            })?;
        let mut form = reqwest::multipart::Form::new()
            .text("chat_id", chat_id.to_string())
            .part(field.to_owned(), part);
        if let Some(caption) = caption {
            form = form.text("caption", caption.to_owned());
        }
        if let Some(thread) = thread_id {
            form = form.text("message_thread_id", thread.to_string());
        }
        if let Some(mode) = parse_mode {
            form = form.text("parse_mode", mode.to_owned());
        }
        let response = self
            .client
            .post(self.url(method))
            .multipart(form)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(transport_error)?;
        let status = response.status().as_u16();
        let raw = response.text().await.unwrap_or_default();
        let parsed: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        if parsed["ok"].as_bool() != Some(true) {
            return Err(TelegramError {
                code: parsed["error_code"].as_u64().unwrap_or(status as u64) as u16,
                description: parsed["description"]
                    .as_str()
                    .unwrap_or("the Bot API refused the upload")
                    .to_owned(),
                retry_after: parsed["parameters"]["retry_after"].as_u64(),
            });
        }
        serde_json::from_value(parsed["result"].clone()).map_err(parse_error)
    }

    pub async fn send_photo(
        &self,
        chat_id: i64,
        bytes: Vec<u8>,
        name: &str,
        mime: &str,
        caption: Option<&str>,
        thread_id: Option<i64>,
    ) -> Result<SentMessage, TelegramError> {
        self.send_upload(
            "sendPhoto",
            "photo",
            chat_id,
            bytes,
            name,
            mime,
            caption,
            thread_id,
            caption.map(|_| "HTML"),
        )
        .await
    }

    pub async fn send_document(
        &self,
        chat_id: i64,
        bytes: Vec<u8>,
        name: &str,
        mime: &str,
        caption: Option<&str>,
        thread_id: Option<i64>,
    ) -> Result<SentMessage, TelegramError> {
        self.send_upload(
            "sendDocument",
            "document",
            chat_id,
            bytes,
            name,
            mime,
            caption,
            thread_id,
            caption.map(|_| "HTML"),
        )
        .await
    }
}
