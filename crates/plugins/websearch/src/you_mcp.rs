//! You.com's free profile: keyless search over MCP.
//!
//! The free profile exists only as an MCP server, which is JSON-RPC over HTTP (streamable HTTP):
//! one POST, an SSE stream with the same JSON inside. The server is stateless, so no `initialize`
//! and no session id are needed. A quota that ran out does not come as 429: it is a successful
//! JSON-RPC response with `result.isError = true` and a text about the free tier, so the tool's
//! error is classified separately from the status.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

use crate::http::{self, Failure, Kind};

const MCP_URL: &str = "https://api.you.com/mcp/free";
const PROTOCOL: &str = "2025-06-18";

fn as_record(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    value.as_object()
}

fn as_text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// `data: {...}` frames separated by a blank line; a frame that is not ours is skipped.
pub fn parse_sse_events(body: &str) -> Vec<Value> {
    let normalized = body.replace("\r\n", "\n");
    normalized
        .split("\n\n")
        .filter_map(|block| {
            let data: Vec<&str> = block
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(|line| line.strip_prefix(' ').unwrap_or(line))
                .collect();
            if data.is_empty() {
                return None;
            }
            serde_json::from_str(&data.join("\n")).ok()
        })
        .collect()
}

/// The server may answer with plain JSON instead of SSE; the body starts with a curly brace then.
pub fn parse_body(body: &str) -> Vec<Value> {
    let trimmed = body.trim();
    if trimmed.starts_with('{')
        && let Ok(value) = serde_json::from_str(trimmed)
    {
        return vec![value];
    }
    parse_sse_events(trimmed)
}

/// The answer to our request among the notifications. If the ids do not match and there is only
/// one meaningful answer, that one is ours.
pub fn pick_response(events: &[Value], id: u64) -> Option<Value> {
    let answers: Vec<&Value> = events
        .iter()
        .filter(|event| {
            as_record(event)
                .is_some_and(|root| root.contains_key("result") || root.contains_key("error"))
        })
        .collect();
    answers
        .iter()
        .find(|event| {
            as_record(event)
                .and_then(|root| root.get("id"))
                .is_some_and(|value| {
                    value.as_u64() == Some(id) || value.as_str() == Some(&id.to_string())
                })
        })
        .map(|event| (*event).clone())
        .or_else(|| (answers.len() == 1).then(|| answers[0].clone()))
}

fn content_text(envelope: &Value) -> Option<String> {
    let content = as_record(envelope)?
        .get("result")
        .and_then(|result| result.get("content"))?
        .as_array()?;
    content
        .iter()
        .filter_map(|block| as_text(as_record(block)?.get("text")))
        .next()
}

/// A failure inside a JSON-RPC response: a protocol error or `result.isError`.
pub fn mcp_error(envelope: &Value) -> Option<Failure> {
    let root = as_record(envelope)?;
    if let Some(error) = root.get("error").and_then(as_record) {
        let message = as_text(error.get("message"))
            .unwrap_or_else(|| "the MCP server returned an error".to_owned());
        let kind = if http::looks_like_credits(&message) {
            Kind::Credits
        } else {
            Kind::Http
        };
        return Some(Failure::new(
            kind,
            message,
            None,
            Value::Object(error.clone()).to_string(),
        ));
    }
    let result = root.get("result")?;
    if result.get("isError").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let message = content_text(envelope).unwrap_or_else(|| "the tool returned an error".to_owned());
    let kind = if http::looks_like_credits(&message) {
        Kind::Credits
    } else {
        Kind::Http
    };
    Some(Failure::new(kind, message.clone(), None, message))
}

/// The JSON inside `content[0].text`: the same shape as the REST `/v1/search` answer.
pub fn payload(envelope: &Value) -> Option<Value> {
    let text = content_text(envelope)?;
    serde_json::from_str(&text).ok()
}

pub async fn search(query: &str, limit: u8, timeout: Duration) -> Result<Value, Failure> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "you-search", "arguments": {"query": query, "count": limit}},
    });
    let request = http::post(MCP_URL)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", PROTOCOL)
        .header("content-type", "application/json")
        .body(body.to_string());
    let raw = http::request_text(request, timeout, http::classify).await?;
    let Some(envelope) = pick_response(&parse_body(&raw), 1) else {
        return Err(Failure::new(
            Kind::Http,
            "the MCP server returned no answer to the request",
            None,
            raw,
        ));
    };
    if let Some(failure) = mcp_error(&envelope) {
        return Err(failure);
    }
    payload(&envelope).ok_or_else(|| {
        Failure::new(
            Kind::Http,
            "the MCP server returned no JSON inside the answer",
            None,
            raw,
        )
    })
}

/// The free quota is daily, so a flat 24 hours would keep the provider idle longer than needed.
pub fn next_utc_midnight(now: DateTime<Utc>) -> DateTime<Utc> {
    let next = now.date_naive() + TimeDelta::days(1);
    next.and_hms_opt(0, 0, 0)
        .expect("midnight exists")
        .and_utc()
        + TimeDelta::minutes(1)
}

#[cfg(test)]
mod tests {
    use super::{mcp_error, parse_body, parse_sse_events, payload, pick_response};
    use serde_json::json;

    #[test]
    fn sse_frames_and_plain_json_both_parse() {
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n";
        assert_eq!(parse_sse_events(sse).len(), 1);
        assert_eq!(parse_body("{\"jsonrpc\":\"2.0\",\"id\":1}").len(), 1);
        assert!(parse_sse_events("event: message\ndata: not json\n\n").is_empty());
    }

    #[test]
    fn the_answer_is_found_by_id_among_notifications() {
        let events = parse_sse_events(
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}\n\n\
             data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"content\":[]}}\n\n",
        );
        let answer = pick_response(&events, 7).unwrap();
        assert_eq!(answer["id"], 7);
    }

    #[test]
    fn a_quota_error_inside_a_successful_response_is_money() {
        let envelope = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "isError": true,
                "content": [{"type": "text", "text": "Free tier limit exceeded. Please upgrade."}],
            },
        });
        let failure = mcp_error(&envelope).unwrap();
        assert_eq!(failure.kind, crate::http::Kind::Credits);
    }

    #[test]
    fn a_rate_limit_is_not_money() {
        let envelope = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "isError": true,
                "content": [{"type": "text", "text": "Rate limited by You.com API."}],
            },
        });
        assert_eq!(mcp_error(&envelope).unwrap().kind, crate::http::Kind::Http);
    }

    #[test]
    fn the_tool_payload_is_json_inside_text() {
        let envelope = json!({
            "result": {
                "content": [{"type": "text", "text": "{\"results\":{\"web\":[]}}"}],
            },
        });
        assert_eq!(payload(&envelope).unwrap()["results"]["web"], json!([]));
    }
}
