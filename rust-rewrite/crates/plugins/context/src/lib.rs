//! Context manager: a read-only debugger of the starting system prompt.
//!
//! The plugin is a thin HTTP shell around the host's prompt inspection: it contributes nothing
//! to the prompt it measures, has no schema, no settings and no tools, and only serves the
//! report for the caller's own (or shared) chat.

use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use icarus_plugin_api::{
    ABI, Access, Capability, Manifest, PageDef, Plugin, RouteError, RouteHost,
};
use serde_json::{Value, json};
use uuid::Uuid;

pub struct Context;

static MANIFEST: Manifest = Manifest {
    id: "context",
    name: "Context manager",
    version: "0.1.0",
    description: "Inspects the assembled system prompt: its parts, sources and approximate token cost.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Ui,
        Capability::PromptInspect,
        Capability::Objects,
    ],
};

fn decode_query_component(raw: &str) -> Result<String, RouteError> {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let high = bytes
                    .get(index + 1)
                    .copied()
                    .and_then(hex)
                    .ok_or_else(|| bad_query("malformed percent-encoding in query"))?;
                let low = bytes
                    .get(index + 2)
                    .copied()
                    .and_then(hex)
                    .ok_or_else(|| bad_query("malformed percent-encoding in query"))?;
                out.push(high * 16 + low);
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| bad_query("malformed query encoding"))
}

fn bad_query(message: &str) -> RouteError {
    RouteError::new(StatusCode::BAD_REQUEST, message)
}

fn parse_chat_id(raw: Option<&str>) -> Result<Option<Uuid>, RouteError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mut chat_id = None;
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = decode_query_component(key)?;
        let value = decode_query_component(value)?;
        if key == "chatId" {
            chat_id = Some(value);
        }
    }
    match chat_id {
        None => Ok(None),
        Some(raw) => Some(Uuid::parse_str(raw.trim()).map_err(|_| {
            RouteError::new(StatusCode::BAD_REQUEST, format!("invalid chat id `{raw}`"))
        }))
        .transpose(),
    }
}

/// `GET /report`: the complete prompt report for the caller, optionally for one readable chat.
async fn report(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
) -> Result<Json<Value>, RouteError> {
    let call = env.call("context", &headers).await?;
    call.require_page(Access::User)?;

    let chat_id = parse_chat_id(raw_query.as_deref())?;

    // Hidden chats (artifacts' own conversations) are not panel choices: keep only chats that
    // have a visible chat item the caller can read.
    let all_chats = call.objects.chats(200).await.map_err(RouteError::from)?;
    let mut chats = Vec::new();
    for chat in all_chats {
        if let Some(item) = call.objects.item(chat.id).await.map_err(RouteError::from)?
            && item.kind == "chat"
            && item.chat_id == Some(chat.id)
        {
            chats.push(chat);
        }
    }
    let report = env.prompt_report(&call, chat_id).await?;
    let selected = env.prompt_chat(&call, chat_id).await?;

    let chats: Vec<Value> = chats
        .iter()
        .map(|chat| json!({ "id": chat.id, "title": chat.title }))
        .collect();
    let selected = selected
        .map(|chat| json!({ "id": chat.id, "title": chat.title, "ownerId": chat.owner_id }))
        .unwrap_or(Value::Null);

    let mut value = serde_json::to_value(&report)
        .map_err(|error| RouteError::from(anyhow::Error::from(error)))?;
    let object = value.as_object_mut().ok_or_else(|| {
        RouteError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the prompt report is not JSON object",
        )
    })?;
    object.insert("chat".to_owned(), selected);
    object.insert("chats".to_owned(), json!(chats));
    Ok(Json(value))
}

#[icarus_plugin_api::async_trait]
impl Plugin for Context {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn pages(&self) -> Vec<PageDef> {
        vec![PageDef::user("context")]
    }

    fn router(&self) -> Option<Router<RouteHost>> {
        Some(Router::new().route("/report", get(report)))
    }
}
