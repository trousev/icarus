//! The panel API client: "Recent", the history and the stream of one turn.

use icarus_core::{
    ChatAttachment, ChatDetail, ChatFolder, ChatMessage, ChatSummary, GroupSummary, Profile,
    ProviderSummary, UserSummary,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Headers, RequestInit, Response};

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
    ToolEnd {
        id: String,
        result: String,
        is_error: bool,
    },
    Done,
    Error {
        message: String,
    },
}

#[derive(Serialize)]
struct SendMessageRequest<'a> {
    text: &'a str,
    #[serde(rename = "attachmentIds")]
    attachment_ids: &'a [String],
}

#[derive(Serialize)]
struct CreateChatRequest<'a> {
    title: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ChatChanges<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pinned: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder_id: Option<Option<&'a str>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateFolderRequest<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    chat_id: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UiLanguageRequest<'a> {
    ui_language: &'a str,
}

#[derive(Serialize)]
struct RoleRequest<'a> {
    role: &'a str,
}

/// The provider as the panel sends it. The key is only written, never read back.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInput {
    pub kind: String,
    pub name: String,
    pub url: String,
    pub key: String,
    pub models: Vec<String>,
}

/// An edit of a provider; a missing field stays unchanged. Without `key` the stored one stays.
#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChanges {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
}

/// A chat change: rename, pin, move. `None` leaves the field alone.
#[derive(Default, Clone)]
pub struct ChatChangesOwned {
    pub title: Option<String>,
    pub pinned: Option<bool>,
    /// `Some(None)` removes the chat from its folder.
    pub folder_id: Option<Option<String>>,
}

pub async fn list_chats() -> Result<Vec<ChatSummary>, String> {
    get("/api/chats").await
}

pub async fn list_folders() -> Result<Vec<ChatFolder>, String> {
    get("/api/folders").await
}

pub async fn create_folder(name: &str, chat_id: Option<&str>) -> Result<ChatFolder, String> {
    let body = CreateFolderRequest { name, chat_id };
    post_json("/api/folders", &body).await
}

pub async fn create_chat(title: &str) -> Result<ChatSummary, String> {
    post_json("/api/chats", &CreateChatRequest { title }).await
}

pub async fn update_chat(id: &str, changes: &ChatChangesOwned) -> Result<ChatSummary, String> {
    let body = ChatChanges {
        title: changes.title.as_deref(),
        pinned: changes.pinned,
        folder_id: changes.folder_id.as_ref().map(|folder| folder.as_deref()),
    };
    request_json("PATCH", &format!("/api/chats/{id}"), &body).await
}

pub async fn get_chat(id: &str) -> Result<ChatDetail, String> {
    get(&format!("/api/chats/{id}")).await
}

pub async fn mark_chat_read(id: &str) -> Result<(), String> {
    send("POST", &format!("/api/chats/{id}/read")).await
}

pub async fn list_users() -> Result<Vec<UserSummary>, String> {
    get("/api/users").await
}

pub async fn update_user_role(id: &str, role: &str) -> Result<UserSummary, String> {
    request_json("PATCH", &format!("/api/users/{id}"), &RoleRequest { role }).await
}

pub async fn start_impersonation(user_id: &str) -> Result<(), String> {
    send("POST", &format!("/api/impersonation/{user_id}")).await
}

pub async fn stop_impersonation() -> Result<(), String> {
    send("DELETE", "/api/impersonation").await
}

pub async fn list_groups() -> Result<Vec<GroupSummary>, String> {
    get("/api/groups").await
}

pub async fn create_group(name: &str) -> Result<GroupSummary, String> {
    #[derive(Serialize)]
    struct Body<'a> {
        name: &'a str,
    }
    post_json("/api/groups", &Body { name }).await
}

pub async fn rename_group(id: &str, name: &str) -> Result<GroupSummary, String> {
    #[derive(Serialize)]
    struct Body<'a> {
        name: &'a str,
    }
    request_json("PATCH", &format!("/api/groups/{id}"), &Body { name }).await
}

pub async fn delete_group(id: &str) -> Result<(), String> {
    send("DELETE", &format!("/api/groups/{id}")).await
}

pub async fn add_group_member(group_id: &str, user_id: &str) -> Result<(), String> {
    send("PUT", &format!("/api/groups/{group_id}/members/{user_id}")).await
}

pub async fn remove_group_member(group_id: &str, user_id: &str) -> Result<(), String> {
    send(
        "DELETE",
        &format!("/api/groups/{group_id}/members/{user_id}"),
    )
    .await
}

pub async fn get_profile() -> Result<Profile, String> {
    get("/api/profile").await
}

/// Save the interface language. Only `ru` and `en` are supported.
pub async fn update_ui_language(language: &str) -> Result<Profile, String> {
    let body = UiLanguageRequest {
        ui_language: language,
    };
    request_json("PATCH", "/api/profile", &body).await
}

/// Replace the avatar. The body is the image itself; its type goes into `Content-Type`.
pub async fn upload_avatar(file: &web_sys::File) -> Result<Profile, String> {
    let mime = file.type_();
    let init = RequestInit::new();
    init.set_method("PUT");
    let headers = Headers::new().map_err(|error| format!("{error:?}"))?;
    headers
        .set("Content-Type", &mime)
        .map_err(|error| format!("{error:?}"))?;
    init.set_headers(&headers);
    init.set_body(file.as_ref());

    let response = fetch("/api/profile/avatar", &init).await?;
    if !response.ok() {
        return Err(error_message(response).await);
    }
    json(response).await
}

pub async fn clear_avatar() -> Result<Profile, String> {
    let init = RequestInit::new();
    init.set_method("DELETE");
    let response = fetch("/api/profile/avatar", &init).await?;
    if !response.ok() {
        return Err(error_message(response).await);
    }
    json(response).await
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

/// One pi turn: events go into `on_event`, the end is a return, an error is an `Err`.
pub async fn stream_message(
    chat_id: &str,
    text: &str,
    attachment_ids: &[String],
    mut on_event: impl FnMut(StreamEvent),
) -> Result<(), String> {
    let body = SendMessageRequest {
        text,
        attachment_ids,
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
    if !response.ok() {
        return Err(error_message(response).await);
    }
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
            return Ok(());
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
                    StreamEvent::Error { message } => return Err(message),
                    StreamEvent::Done => return Ok(()),
                    event => on_event(event),
                }
            }
        }
    }
}

pub async fn list_providers() -> Result<Vec<ProviderSummary>, String> {
    get("/api/providers").await
}

pub async fn create_provider(input: &ProviderInput) -> Result<ProviderSummary, String> {
    post_json("/api/providers", input).await
}

pub async fn update_provider(
    slug: &str,
    changes: &ProviderChanges,
) -> Result<ProviderSummary, String> {
    request_json("PATCH", &format!("/api/providers/{slug}"), changes).await
}

pub async fn activate_provider(slug: &str) -> Result<ProviderSummary, String> {
    post_json(&format!("/api/providers/{slug}/activate"), &()).await
}

pub async fn delete_provider(slug: &str) -> Result<(), String> {
    send("DELETE", &format!("/api/providers/{slug}")).await
}

async fn get<T: DeserializeOwned>(url: &str) -> Result<T, String> {
    let init = RequestInit::new();
    init.set_method("GET");
    let response = fetch(url, &init).await?;
    if !response.ok() {
        return Err(error_message(response).await);
    }
    json(response).await
}

async fn post_json<T: DeserializeOwned, B: Serialize>(url: &str, body: &B) -> Result<T, String> {
    request_json("POST", url, body).await
}

async fn request_json<T: DeserializeOwned, B: Serialize>(
    method: &str,
    url: &str,
    body: &B,
) -> Result<T, String> {
    let body = serde_json::to_string(body).map_err(|error| error.to_string())?;
    let init = RequestInit::new();
    init.set_method(method);
    let headers = Headers::new().map_err(|error| format!("{error:?}"))?;
    headers
        .set("Content-Type", "application/json")
        .map_err(|error| format!("{error:?}"))?;
    init.set_headers(&headers);
    init.set_body(&JsValue::from_str(&body));

    let response = fetch(url, &init).await?;
    if !response.ok() {
        return Err(error_message(response).await);
    }
    json(response).await
}

async fn send(method: &str, url: &str) -> Result<(), String> {
    let init = RequestInit::new();
    init.set_method(method);
    let response = fetch(url, &init).await?;
    if !response.ok() {
        return Err(error_message(response).await);
    }
    Ok(())
}

async fn fetch(url: &str, init: &RequestInit) -> Result<Response, String> {
    let window = crate::js::window();
    let promise = window.fetch_with_str_and_init(url, init);
    JsFuture::from(promise)
        .await
        .map_err(|error| format!("{error:?}"))?
        .dyn_into()
        .map_err(|error| format!("{error:?}"))
}

async fn json<T: DeserializeOwned>(response: Response) -> Result<T, String> {
    let promise = response.json().map_err(|error| format!("{error:?}"))?;
    let value = JsFuture::from(promise)
        .await
        .map_err(|error| format!("{error:?}"))?;
    let text = js_sys::JSON::stringify(&value)
        .ok()
        .and_then(|text| text.as_string())
        .unwrap_or_default();
    serde_json::from_str(&text).map_err(|error| error.to_string())
}

async fn error_message(response: Response) -> String {
    let status = response.status();
    let status_text = response.status_text();
    let text = match response.text() {
        Ok(promise) => JsFuture::from(promise)
            .await
            .ok()
            .and_then(|value| value.as_string())
            .unwrap_or_default(),
        Err(_) => String::new(),
    };
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
        if let Some(message) = value
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(|message| message.as_str())
        {
            return message.to_owned();
        }
    }
    if status >= 400 && !status_text.is_empty() {
        return status_text;
    }
    text
}

use wasm_bindgen::JsCast;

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
    }
}

/// The title of a new chat from the first line of the prompt.
pub fn make_title(text: &str) -> String {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut title = if clean.chars().count() > 34 {
        let cut: String = clean.chars().take(34).collect();
        let trimmed = cut.trim_end_matches([' ', ',', '.', ':', ';', '!', '?', '—', '-']);
        format!("{trimmed}…")
    } else {
        clean
    };
    if title.is_empty() {
        title = crate::i18n::tr("New chat");
    }
    title
}

#[cfg(test)]
mod tests {
    use super::make_title;

    #[test]
    fn the_title_is_the_first_thirty_four_characters() {
        assert_eq!(make_title("hello"), "hello");
        assert_eq!(make_title("  hello   world  "), "hello world");
        let long = "a".repeat(40);
        assert_eq!(make_title(&long), format!("{}…", "a".repeat(34)));
    }

    #[test]
    fn a_cut_title_does_not_end_with_punctuation() {
        let text = format!("{}! tail", "a".repeat(33));
        assert_eq!(make_title(&text), format!("{}…", "a".repeat(33)));
    }

    #[test]
    fn an_empty_prompt_falls_back_to_the_new_chat_name() {
        assert_eq!(make_title(""), crate::i18n::tr("New chat"));
    }
}
