//! The chat transport: what the main screen and a plugin's own chat view both call.
//!
//! The panel is one client of this API; a plugin page renders the same conversation with the
//! same calls, so a chat outside the sidebar behaves exactly like the main one.

use icarus_core::{
    ChatAttachment, ChatDetail, ChatFolder, ChatMessage, ChatTurnState, CommandInfo,
    CommandResponse, PanelItem, PanelItemPage, PanelSnapshot, StopResult,
};
use serde::{Deserialize, Serialize};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Headers, RequestInit};

use crate::http::{error_message, fetch, get, json, post_json, request_json, send, HttpError};

/// One event of a pi turn; the server serialises it with `type` as the tag.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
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
        #[serde(default)]
        details: Option<serde_json::Value>,
    },
    ToolEnd {
        id: String,
        result: String,
        is_error: bool,
        #[serde(default)]
        details: Option<serde_json::Value>,
    },
    Done,
    Stopped,
    Error {
        message: String,
    },
}

#[derive(Serialize)]
struct SendMessageRequest<'a> {
    text: &'a str,
    #[serde(rename = "attachmentIds")]
    attachment_ids: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<&'a str>,
}

/// What sending a message did: started a live stream, or joined the waiting queue.
pub enum SendOutcome {
    Stream(Option<String>),
    Queued(ChatTurnState),
}

#[derive(Serialize)]
struct CreateChatRequest<'a> {
    title: &'a str,
    private: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ItemChanges<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pinned: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    archived: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder_id: Option<Option<&'a str>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateFolderRequest<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    item_id: Option<&'a str>,
}

/// An edit of a panel item: rename, pin, move. `None` leaves the field alone.
#[derive(Default, Clone)]
pub struct ItemChangesOwned {
    pub title: Option<String>,
    pub pinned: Option<bool>,
    pub archived: Option<bool>,
    /// `Some(None)` removes the item from its folder.
    pub folder_id: Option<Option<String>>,
}

fn cursor_param(cursor: Option<&str>) -> String {
    cursor
        .map(|cursor| {
            let encoded = js_sys::encode_uri_component(cursor)
                .as_string()
                .unwrap_or_default();
            format!("cursor={encoded}")
        })
        .unwrap_or_default()
}

fn panel_items_url(
    cursor: Option<&str>,
    folder: Option<&str>,
    pinned: Option<bool>,
    archived: Option<bool>,
) -> String {
    let mut parts = Vec::new();
    if let Some(folder) = folder {
        let encoded = js_sys::encode_uri_component(folder)
            .as_string()
            .unwrap_or_default();
        parts.push(format!("folder={encoded}"));
    }
    if let Some(pinned) = pinned {
        parts.push(format!("pinned={pinned}"));
    }
    if let Some(archived) = archived {
        parts.push(format!("archived={archived}"));
    }
    let cursor = cursor_param(cursor);
    if !cursor.is_empty() {
        parts.push(cursor);
    }
    if parts.is_empty() {
        "/api/panel/items".to_owned()
    } else {
        format!("/api/panel/items?{}", parts.join("&"))
    }
}

/// One page of the left panel: chats and the objects a plugin created, newest first.
pub async fn list_items(cursor: Option<&str>) -> Result<PanelItemPage, String> {
    get(&panel_items_url(cursor, None, None, None)).await
}

/// One page of the items in a folder, for loading a folder whose old item is past the first
/// sidebar page.
pub async fn list_folder_items(
    folder: &str,
    cursor: Option<&str>,
) -> Result<PanelItemPage, String> {
    get(&panel_items_url(cursor, Some(folder), None, None)).await
}

/// One page of the pinned items, outside the main sidebar page.
pub async fn list_pinned_items(cursor: Option<&str>) -> Result<PanelItemPage, String> {
    get(&panel_items_url(cursor, None, Some(true), None)).await
}

/// One page of the archived items, outside the main sidebar page.
pub async fn list_archived_items(cursor: Option<&str>) -> Result<PanelItemPage, String> {
    get(&panel_items_url(cursor, None, None, Some(true))).await
}

/// The whole sidebar as one snapshot, with the cursor that resumes `/api/panel/events`.
pub async fn panel_status() -> Result<PanelSnapshot, String> {
    get("/api/panel/status").await
}

/// The rows whose title or chat messages contain the query.
pub async fn search_items(query: &str, cursor: Option<&str>) -> Result<PanelItemPage, String> {
    let encoded = js_sys::encode_uri_component(query)
        .as_string()
        .unwrap_or_default();
    let mut url = format!("/api/panel/items?q={encoded}");
    let cursor = cursor_param(cursor);
    if !cursor.is_empty() {
        url.push('&');
        url.push_str(&cursor);
    }
    get(&url).await
}

pub async fn list_folders() -> Result<Vec<ChatFolder>, String> {
    get("/api/folders").await
}

pub async fn create_folder(name: &str, item_id: Option<&str>) -> Result<ChatFolder, String> {
    let body = CreateFolderRequest { name, item_id };
    post_json("/api/folders", &body).await
}

#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct FolderChanges {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collapsed: Option<bool>,
}

pub async fn update_folder(id: &str, changes: &FolderChanges) -> Result<ChatFolder, String> {
    request_json("PATCH", &format!("/api/folders/{id}"), changes).await
}

pub async fn delete_folder(id: &str) -> Result<(), String> {
    send("DELETE", &format!("/api/folders/{id}")).await
}

pub async fn create_chat(title: &str, private: bool) -> Result<PanelItem, String> {
    post_json("/api/panel/items", &CreateChatRequest { title, private }).await
}

pub async fn update_item(id: &str, changes: &ItemChangesOwned) -> Result<PanelItem, String> {
    let body = ItemChanges {
        title: changes.title.as_deref(),
        pinned: changes.pinned,
        archived: changes.archived,
        folder_id: changes.folder_id.as_ref().map(|folder| folder.as_deref()),
    };
    request_json("PATCH", &format!("/api/panel/items/{id}"), &body).await
}

pub async fn get_item(id: &str) -> Result<PanelItem, String> {
    get(&format!("/api/panel/items/{id}")).await
}

pub async fn get_chat(id: &str) -> Result<ChatDetail, String> {
    get(&format!("/api/chats/{id}")).await
}

pub async fn mark_chat_read(id: &str) -> Result<(), String> {
    send("POST", &format!("/api/chats/{id}/read")).await
}

#[derive(Deserialize)]
struct TranscriptionResponse {
    text: String,
}

/// Send a browser recording to the service's `transcription` role. Keeps the HTTP status so the
/// composer can tell a missing role from a provider failure.
pub async fn transcribe(audio: &web_sys::Blob, filename: &str) -> Result<String, HttpError> {
    let form = web_sys::FormData::new().map_err(|error| HttpError {
        status: 0,
        message: format!("{error:?}"),
    })?;
    form.append_with_blob_and_filename("audio", audio, filename)
        .map_err(|error| HttpError {
            status: 0,
            message: format!("{error:?}"),
        })?;
    let init = RequestInit::new();
    init.set_method("POST");
    init.set_body(form.as_ref());

    let response = fetch("/api/transcribe", &init)
        .await
        .map_err(|message| HttpError { status: 0, message })?;
    let status = response.status();
    if !response.ok() {
        return Err(HttpError {
            status,
            message: error_message(response).await,
        });
    }
    let body: TranscriptionResponse = json(response)
        .await
        .map_err(|message| HttpError { status, message })?;
    Ok(body.text)
}

pub async fn upload_attachments(
    chat_id: &str,
    files: &[web_sys::File],
) -> Result<Vec<ChatAttachment>, String> {
    let form = web_sys::FormData::new().map_err(|error| format!("{error:?}"))?;
    for file in files {
        form.append_with_blob_and_filename("file", file.as_ref(), &file.name())
            .map_err(|error| format!("{error:?}"))?;
    }
    let init = RequestInit::new();
    init.set_method("POST");
    init.set_body(form.as_ref());

    let response = fetch(&format!("/api/chats/{chat_id}/attachments"), &init).await?;
    if !response.ok() {
        return Err(error_message(response).await);
    }
    json(response).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CommandRequest<'a> {
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    chat_id: Option<&'a str>,
}

/// The slash commands the palette offers: engine commands plus enabled plugin commands.
pub async fn list_commands() -> Result<Vec<CommandInfo>, String> {
    get("/api/commands").await
}

/// Execute a slash line. `handled: false` means it is an ordinary message for pi.
pub async fn run_command(chat_id: Option<&str>, text: &str) -> Result<CommandResponse, String> {
    post_json("/api/commands", &CommandRequest { text, chat_id }).await
}

/// One pi turn: events go into `on_event`, `done` ends it. A refused turn ends it too and returns
/// the reason: the feed has it as a message, unless the turn died before the history was saved.
pub async fn stream_message(
    chat_id: &str,
    text: &str,
    attachment_ids: &[String],
    on_event: impl FnMut(StreamEvent),
) -> Result<Option<String>, String> {
    match send_message(chat_id, text, attachment_ids, None, move || {}, on_event).await? {
        SendOutcome::Stream(reason) => Ok(reason),
        SendOutcome::Queued(_) => Ok(None),
    }
}

/// Send a message. While a reply runs, the default queues it and answers `202` with the chat
/// state; `mode: "interrupt"` stops the reply and puts the message next. `on_open` runs as soon
/// as a live SSE stream is accepted, before its first event.
pub async fn send_message(
    chat_id: &str,
    text: &str,
    attachment_ids: &[String],
    mode: Option<&str>,
    on_open: impl FnOnce(),
    on_event: impl FnMut(StreamEvent),
) -> Result<SendOutcome, String> {
    let body = SendMessageRequest {
        text,
        attachment_ids,
        mode,
    };
    let body = serde_json::to_string(&body).map_err(|error| error.to_string())?;

    let init = RequestInit::new();
    init.set_method("POST");
    let headers = Headers::new().map_err(|error| format!("{error:?}"))?;
    headers
        .set("Content-Type", "application/json")
        .map_err(|error| format!("{error:?}"))?;
    init.set_headers(&headers);
    init.set_body(&JsValue::from_str(&body));

    let response = fetch(&format!("/api/chats/{chat_id}/messages"), &init).await?;
    if response.status() == 202 {
        let state: ChatTurnState = json(response).await?;
        return Ok(SendOutcome::Queued(state));
    }
    if !response.ok() {
        return Err(error_message(response).await);
    }
    on_open();
    let reason = read_events(response, on_event).await?;
    Ok(SendOutcome::Stream(reason))
}

/// Stop the running reply and clear the waiting queue.
pub async fn stop_chat(chat_id: &str) -> Result<StopResult, String> {
    post_json::<StopResult, _>(&format!("/api/chats/{chat_id}/stop"), &()).await
}

/// Remove one queued message.
pub async fn remove_queued(chat_id: &str, item_id: &str) -> Result<ChatTurnState, String> {
    let init = RequestInit::new();
    init.set_method("DELETE");
    let response = fetch(&format!("/api/chats/{chat_id}/queue/{item_id}"), &init).await?;
    if !response.ok() {
        return Err(error_message(response).await);
    }
    json(response).await
}

/// Stop the running reply and run this queued message next.
pub async fn send_queued_now(chat_id: &str, item_id: &str) -> Result<ChatTurnState, String> {
    let init = RequestInit::new();
    init.set_method("POST");
    let response = fetch(&format!("/api/chats/{chat_id}/queue/{item_id}/now"), &init).await?;
    if !response.ok() {
        return Err(error_message(response).await);
    }
    json(response).await
}

/// Join the turn already running in a chat after a reload. `204` means it just ended and the
/// history has the answer; the caller reads it with [`get_chat`].
pub async fn stream_events(chat_id: &str, on_event: impl FnMut(StreamEvent)) -> Result<(), String> {
    let init = RequestInit::new();
    init.set_method("GET");
    let response = fetch(&format!("/api/chats/{chat_id}/events"), &init).await?;
    if response.status() == 204 {
        return Ok(());
    }
    if !response.ok() {
        return Err(error_message(response).await);
    }
    read_events(response, on_event).await.map(|_| ())
}

/// The SSE body both chat streams share: events go into `on_event`, `done` ends the turn.
async fn read_events(
    response: web_sys::Response,
    mut on_event: impl FnMut(StreamEvent),
) -> Result<Option<String>, String> {
    let Some(stream) = response.body() else {
        return Err(crate::i18n::tr(
            "the server did not return a response stream",
        ));
    };
    let reader: web_sys::ReadableStreamDefaultReader = stream
        .get_reader()
        .dyn_into()
        .map_err(|error| format!("{error:?}"))?;
    let decoder = web_sys::TextDecoder::new().map_err(|error| format!("{error:?}"))?;

    let mut buffer = String::new();
    loop {
        let promise = reader.read();
        let chunk = JsFuture::from(promise)
            .await
            .map_err(|error| format!("{error:?}"))?;
        let done = js_sys::Reflect::get(&chunk, &JsValue::from_str("done"))
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if done {
            return Ok(None);
        }
        let value = js_sys::Reflect::get(&chunk, &JsValue::from_str("value"))
            .map_err(|error| format!("{error:?}"))?;
        let bytes: js_sys::Uint8Array = value.dyn_into().map_err(|error| format!("{error:?}"))?;
        let text = decoder
            .decode_with_buffer_source(&bytes)
            .map_err(|error| format!("{error:?}"))?;
        buffer.push_str(&text);

        while let Some(boundary) = buffer.find("\n\n") {
            let block: String = buffer.drain(..boundary + 2).collect();
            for raw_line in block.split('\n') {
                let line = raw_line.trim_end_matches('\r');
                let Some(data) = line.strip_prefix("data: ") else {
                    continue;
                };
                let Ok(event) = serde_json::from_str::<StreamEvent>(data) else {
                    continue;
                };
                match event {
                    StreamEvent::Error { message } => return Ok(Some(message)),
                    StreamEvent::Stopped => {
                        on_event(StreamEvent::Stopped);
                        return Ok(None);
                    }
                    StreamEvent::Done => return Ok(None),
                    event => on_event(event),
                }
            }
        }
    }
}

/// One voice the chat may speak with.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct PersonaChoice {
    pub id: String,
    pub name: String,
}

/// What the persona picker shows: who a chat may speak with, and who it speaks with now.
#[derive(Clone, Debug, Deserialize)]
pub struct PersonaPicker {
    pub choices: Vec<PersonaChoice>,
    pub active: Option<PersonaChoice>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BindPersona<'a> {
    persona_id: &'a str,
}

/// The plugin's own route: a switched-off plugin answers 404 and the chat keeps "Icarus".
pub async fn persona_picker(chat_id: Option<&str>) -> Result<PersonaPicker, String> {
    let url = match chat_id {
        Some(id) => format!("/api/plugins/personas/data/picker?chatId={id}"),
        None => "/api/plugins/personas/data/picker".to_owned(),
    };
    get(&url).await
}

pub async fn bind_persona(chat_id: &str, persona_id: &str) -> Result<(), String> {
    request_json::<serde_json::Value, _>(
        "PUT",
        &format!("/api/plugins/personas/data/chat/{chat_id}"),
        &BindPersona { persona_id },
    )
    .await
    .map(|_| ())
}

/// The chat message shape the panel builds while the answer streams in.
pub fn assistant_message() -> ChatMessage {
    ChatMessage {
        role: "assistant".to_owned(),
        text: String::new(),
        ts: crate::js::now_millis(),
        thinking: None,
        thinking_seconds: None,
        tools: Vec::new(),
        attachments: Vec::new(),
        error: None,
        command: None,
        stopped: false,
    }
}

/// The title of a new chat from the first line of the prompt.
pub fn make_title(text: &str) -> String {
    let title = icarus_core::title_of(text);
    if title.is_empty() {
        crate::i18n::tr("New chat")
    } else {
        title
    }
}

#[cfg(test)]
mod tests {
    use super::make_title;

    #[test]
    fn an_empty_prompt_falls_back_to_the_new_chat_name() {
        assert_eq!(make_title(""), crate::i18n::tr("New chat"));
    }
}
