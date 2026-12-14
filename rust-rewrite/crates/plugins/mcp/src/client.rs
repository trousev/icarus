//! A minimal MCP client: Streamable HTTP, JSON-RPC, SSE answers.
//!
//! It is deliberately one-shot: every probe or tool call opens a session, initializes and asks.
//! MCP sessions expire on their own, and a cached one would be a second thing to keep alive for
//! no gain at this scale. `mcp_call` runs in the service, so the call can wait for the person to
//! sign in and then continue — that is why MCP is not left to pi's own client here.

use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};

use crate::entity::server;
use crate::servers::ToolView;

const PROTOCOL_VERSION: &str = "2025-06-18";
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub enum ClientError {
    /// The server answered 401 or 403: a token is needed or has gone stale.
    Auth,
    Message(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auth => write!(formatter, "the MCP server requires authorization"),
            Self::Message(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for ClientError {}

pub type ClientResult<T> = std::result::Result<T, ClientError>;

fn message(text: impl Into<String>) -> ClientError {
    ClientError::Message(text.into())
}

/// The headers a server row and its token produce.
pub fn headers(row: &server::Model, token: Option<&str>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(token) = token else {
        return out;
    };
    match row.auth.as_str() {
        "bearer" => {
            let name = if row.header_name.trim().is_empty() {
                "Authorization".to_owned()
            } else {
                row.header_name.trim().to_owned()
            };
            let value = if row.prefix.trim().is_empty() {
                token.to_owned()
            } else {
                format!("{} {}", row.prefix.trim(), token)
            };
            out.push((name, value));
        }
        "oauth" => out.push(("Authorization".to_owned(), format!("Bearer {token}"))),
        _ => {}
    }
    out
}

struct Session {
    http: reqwest::Client,
    url: String,
    headers: HeaderMap,
    session: Option<String>,
}

impl Session {
    fn new(row: &server::Model, token: Option<&str>) -> ClientResult<Self> {
        let mut map = HeaderMap::new();
        for (name, value) in headers(row, token) {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|error| message(format!("the header name is not a header: {error}")))?;
            let value = HeaderValue::from_str(&value)
                .map_err(|error| message(format!("the header value is not a header: {error}")))?;
            map.insert(name, value);
        }
        map.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        map.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            // A redirect would send the server's token to whatever host the answer names, and
            // the address the person typed would stop being the address the request goes to.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| message(format!("the HTTP client did not build: {error}")))?;
        Ok(Self {
            http,
            url: row.url.clone(),
            headers: map,
            session: None,
        })
    }

    async fn post(&self, body: &Value) -> ClientResult<reqwest::Response> {
        self.http
            .post(&self.url)
            .headers(self.headers.clone())
            .body(serde_json::to_string(body).map_err(|error| message(error.to_string()))?)
            .send()
            .await
            .map_err(|error| message(format!("could not reach {}: {error}", self.url)))
    }

    fn take_session(&mut self, headers: &HeaderMap) {
        if let Some(value) = headers.get("mcp-session-id")
            && let Ok(text) = value.to_str()
        {
            self.session = Some(text.to_owned());
            if let Ok(name) = HeaderName::from_bytes(b"mcp-session-id") {
                self.headers.insert(name, value.clone());
            }
        }
    }

    /// The answer to one request. A Streamable HTTP server may answer as JSON or as an SSE
    /// stream; in the stream the matching event ends the read, so a server that keeps the
    /// connection open for its own messages cannot hold the call for the whole timeout.
    async fn answer(&self, response: reqwest::Response, id: u64) -> ClientResult<Value> {
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(ClientError::Auth);
        }
        if status.is_redirection() {
            return Err(message(
                "the server redirects: Icarus does not follow redirects to an MCP server, so the address must be the real one",
            ));
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(message(format!(
                "the server answered HTTP {status}: {}",
                snippet(&text)
            )));
        }
        if content_type.contains("text/event-stream") {
            let mut stream = response.bytes_stream();
            let mut buffer = String::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|error| message(format!("the stream broke: {error}")))?;
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                buffer = buffer.replace("\r\n", "\n");
                while let Some(index) = buffer.find("\n\n") {
                    let block: String = buffer[..index].to_owned();
                    buffer.drain(..index + 2);
                    if let Some(answer) = sse_block_answer(&block, id) {
                        return answer;
                    }
                }
            }
            return Err(message("the SSE stream ended without an answer"));
        }
        let text = response
            .text()
            .await
            .map_err(|error| message(format!("the server's answer could not be read: {error}")))?;
        let parsed: Value = serde_json::from_str(&text).map_err(|error| {
            message(format!(
                "the server answered something that is not JSON: {error}"
            ))
        })?;
        rpc_result(parsed)
    }

    async fn initialize(&mut self) -> ClientResult<Value> {
        let response = self
            .post(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "icarus", "version": "0.1.0" }
                }
            }))
            .await?;
        self.take_session(response.headers());
        let answer = self.answer(response, 1).await?;
        if let Ok(value) = HeaderValue::from_str(PROTOCOL_VERSION)
            && let Ok(name) = HeaderName::from_bytes(b"mcp-protocol-version")
        {
            self.headers.insert(name, value);
        }
        // The notification is not answered; a server that rejects it still lets tools/list run.
        let _ = self
            .post(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .await;
        Ok(answer)
    }

    async fn request(&self, id: u64, method: &str, params: Value) -> ClientResult<Value> {
        let response = self
            .post(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await?;
        self.answer(response, id).await
    }
}

fn rpc_result(parsed: Value) -> ClientResult<Value> {
    if let Some(error) = parsed.get("error") {
        let text = error["message"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| error.to_string());
        return Err(message(text));
    }
    Ok(parsed.get("result").cloned().unwrap_or(Value::Null))
}

/// The answer with the matching id inside one SSE block; other events are skipped.
fn sse_block_answer(block: &str, id: u64) -> Option<ClientResult<Value>> {
    let mut data = Vec::new();
    let mut event = "message";
    for line in block.lines() {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(value) = line.strip_prefix("event:") {
            event = value.trim();
        } else if let Some(value) = line.strip_prefix("data:") {
            data.push(value.trim_start());
        }
    }
    if event != "message" || data.is_empty() {
        return None;
    }
    let parsed: Value = serde_json::from_str(&data.join("\n")).ok()?;
    (parsed["id"].as_u64() == Some(id)).then(|| rpc_result(parsed))
}

fn snippet(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect()
}

/// What a server announced about itself.
#[derive(Clone, Debug, Default)]
pub struct Probe {
    pub tools: Vec<ToolView>,
    pub server: Option<String>,
    pub protocol: Option<String>,
}

pub async fn probe(row: &server::Model, token: Option<&str>) -> ClientResult<Probe> {
    let mut session = Session::new(row, token)?;
    let init = session.initialize().await?;
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    for id in 2..12 {
        let params = match &cursor {
            Some(cursor) => json!({ "cursor": cursor }),
            None => json!({}),
        };
        let listed = session.request(id, "tools/list", params).await?;
        if let Some(items) = listed["tools"].as_array() {
            for item in items {
                let Some(name) = item["name"].as_str() else {
                    continue;
                };
                tools.push(ToolView {
                    name: name.to_owned(),
                    description: item["description"].as_str().unwrap_or_default().to_owned(),
                });
            }
        }
        cursor = listed["nextCursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok(Probe {
        tools,
        server: init["serverInfo"]["name"].as_str().map(str::to_owned),
        protocol: init["protocolVersion"].as_str().map(str::to_owned),
    })
}

/// Calls one tool and returns its text for the model.
pub async fn call(
    row: &server::Model,
    token: Option<&str>,
    tool: &str,
    arguments: Value,
) -> ClientResult<String> {
    let mut session = Session::new(row, token)?;
    session.initialize().await?;
    let answer = session
        .request(
            2,
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )
        .await?;
    let text = content_text(&answer);
    if answer["isError"].as_bool() == Some(true) {
        return Err(message(if text.is_empty() {
            "the MCP tool failed".to_owned()
        } else {
            text
        }));
    }
    if text.is_empty() {
        return Ok(if answer.is_null() {
            "{}".to_owned()
        } else {
            answer.to_string()
        });
    }
    Ok(text)
}

fn content_text(result: &Value) -> String {
    let Some(items) = result["content"].as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for item in items {
        match item["type"].as_str() {
            Some("text") => {
                if let Some(text) = item["text"].as_str() {
                    parts.push(text.to_owned());
                }
            }
            Some("resource") => {
                if let Some(text) = item["resource"]["text"].as_str() {
                    parts.push(text.to_owned());
                } else if let Some(uri) = item["resource"]["uri"].as_str() {
                    parts.push(format!("[resource {uri}]"));
                }
            }
            Some("image") => parts.push("[image data]".to_owned()),
            _ => {}
        }
    }
    parts.join("\n\n")
}
