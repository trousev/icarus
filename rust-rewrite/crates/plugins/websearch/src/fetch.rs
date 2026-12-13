//! Page reading adapters: a URL in, clean text out.
//!
//! A page that a provider could not read (404, robots, a paywall) is a property of that URL, not
//! of the key, so it is a [`Kind::Page`] failure and never bans the provider.

use std::time::Duration;

use serde_json::Value;

use crate::{
    http::{self, Failure, Kind},
    providers::ProviderDef,
};

/// How much of a page the model gets: more will not fit anyway.
pub const MAX_CHARS: usize = 20_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchResult {
    pub title: Option<String>,
    pub text: String,
}

fn as_text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn first<'a>(payload: &'a Value, key: &str) -> Option<&'a Value> {
    payload.get(key)?.as_array()?.first()
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() > max_chars {
        let mut short: String = text.chars().take(max_chars).collect();
        short.push_str("\n… (truncated)");
        short
    } else {
        text.to_owned()
    }
}

/// A page failure is not a broken key: 404, robots, a paywall, "PDF too large".
pub fn classify(status: u16, body: &str) -> Kind {
    if matches!(status, 400 | 404 | 410 | 422) {
        return Kind::Page;
    }
    http::classify(status, body)
}

/// Cloudflare reports the daily browser-time limit as 429; that is a quota, not a rate limit.
fn classify_cloudflare(status: u16, body: &str) -> Kind {
    if status == 429 && body.to_lowercase().contains("browser time limit") {
        return Kind::Credits;
    }
    classify(status, body)
}

// --- parsers -----------------------------------------------------------------

/// Tavily: results[].raw_content; failed URLs are in failed_results[].
pub fn parse_tavily(payload: &Value, max_chars: usize) -> Option<FetchResult> {
    let first = first(payload, "results")?;
    let text = as_text(first.get("raw_content"))?;
    Some(FetchResult {
        title: as_text(first.get("title")),
        text: truncate(&text, max_chars),
    })
}

pub fn tavily_failure(payload: &Value) -> String {
    first(payload, "failed_results")
        .and_then(|row| as_text(row.get("error")))
        .unwrap_or_else(|| "the page did not come back".to_owned())
}

/// Exa: results[].text; the status of each page is in statuses[].
pub fn parse_exa(payload: &Value, max_chars: usize) -> Option<FetchResult> {
    let first = first(payload, "results")?;
    let text = as_text(first.get("text"))?;
    Some(FetchResult {
        title: as_text(first.get("title")),
        text: truncate(&text, max_chars),
    })
}

/// Firecrawl: data.markdown (v2) or data.markdown (v1 scrape); both are the same field.
pub fn parse_firecrawl(payload: &Value, max_chars: usize) -> Option<FetchResult> {
    let data = payload.get("data")?;
    let text = as_text(data.get("markdown"))?;
    Some(FetchResult {
        title: as_text(
            data.get("metadata")
                .and_then(|metadata| metadata.get("title")),
        ),
        text: truncate(&text, max_chars),
    })
}

/// Linkup: markdown is a required field of the /v1/fetch response.
pub fn parse_linkup(payload: &Value, max_chars: usize) -> Option<FetchResult> {
    let text = as_text(payload.get("markdown"))?;
    Some(FetchResult {
        title: as_text(payload.get("title")),
        text: truncate(&text, max_chars),
    })
}

/// You.com: an array of objects, one per URL.
pub fn parse_you(payload: &Value, max_chars: usize) -> Option<FetchResult> {
    let first = payload.as_array()?.first()?;
    let text = as_text(first.get("markdown"))?;
    Some(FetchResult {
        title: as_text(first.get("title")),
        text: truncate(&text, max_chars),
    })
}

/// Cloudflare Browser Run: {success, result} — markdown is returned right away.
pub fn parse_cloudflare(payload: &Value, max_chars: usize) -> Option<FetchResult> {
    if payload.get("success").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let text = as_text(payload.get("result"))?;
    Some(FetchResult {
        title: None,
        text: truncate(&text, max_chars),
    })
}

fn provider_error(payload: &Value) -> String {
    for path in [
        payload.get("error"),
        payload.get("detail").and_then(|detail| detail.get("error")),
    ] {
        if let Some(message) = as_text(path) {
            return message;
        }
    }
    first(payload, "failed_results")
        .and_then(|row| as_text(row.get("error")))
        .or_else(|| first(payload, "errors").and_then(|row| as_text(row.get("message"))))
        .unwrap_or_else(|| "the page did not come back".to_owned())
}

// --- providers ---------------------------------------------------------------

/// One page through a provider. `key` is the primary vault value, `account` the second one where
/// the provider needs it (Cloudflare).
pub async fn run(
    provider: &ProviderDef,
    key: &str,
    account: &str,
    url: &str,
    timeout: Duration,
) -> Result<FetchResult, Failure> {
    match provider.id {
        "exa" => {
            let request = http::post("https://api.exa.ai/contents")
                .bearer_auth(key)
                .json(&serde_json::json!({
                    "ids": [url],
                    "text": {"maxCharacters": MAX_CHARS},
                }));
            let payload = http::request_json(request, timeout, classify).await?;
            parse_exa(&payload, MAX_CHARS).ok_or_else(|| Failure::page(provider_error(&payload)))
        }
        "tavily" => {
            let request = http::post("https://api.tavily.com/extract")
                .bearer_auth(key)
                .json(&serde_json::json!({
                    "urls": [url],
                    "format": "markdown",
                    "extract_depth": "basic",
                }));
            let payload = http::request_json(request, timeout, classify).await?;
            parse_tavily(&payload, MAX_CHARS).ok_or_else(|| Failure::page(tavily_failure(&payload)))
        }
        "firecrawl" => {
            let request = http::post("https://api.firecrawl.dev/v2/scrape")
                .bearer_auth(key)
                .json(&serde_json::json!({
                    "url": url,
                    "formats": ["markdown"],
                    "onlyMainContent": true,
                }));
            let payload = http::request_json(request, timeout, classify).await?;
            if payload.get("success").and_then(Value::as_bool) == Some(false) {
                return Err(Failure::page(provider_error(&payload)));
            }
            parse_firecrawl(&payload, MAX_CHARS)
                .ok_or_else(|| Failure::page(provider_error(&payload)))
        }
        "linkup" => {
            let request = http::post("https://api.linkup.so/v1/fetch")
                .bearer_auth(key)
                .json(&serde_json::json!({"url": url, "mode": "standard", "renderJs": false}));
            let payload = http::request_json(request, timeout, classify).await?;
            parse_linkup(&payload, MAX_CHARS).ok_or_else(|| Failure::page(provider_error(&payload)))
        }
        "you" => {
            let request = http::post("https://ydc-index.io/v1/contents")
                .header("x-api-key", key)
                .json(&serde_json::json!({"urls": [url], "formats": ["markdown"]}));
            let payload = http::request_json(request, timeout, classify).await?;
            parse_you(&payload, MAX_CHARS).ok_or_else(|| Failure::page(provider_error(&payload)))
        }
        "cloudflare" => {
            if account.is_empty() {
                return Err(Failure::http("the Cloudflare account id is not set"));
            }
            let endpoint = format!(
                "https://api.cloudflare.com/client/v4/accounts/{}/browser-run/markdown",
                urlencoding(account)
            );
            let request = http::post(&endpoint)
                .bearer_auth(key)
                .json(&serde_json::json!({"url": url}));
            let payload = http::request_json(request, timeout, classify_cloudflare).await?;
            parse_cloudflare(&payload, MAX_CHARS)
                .ok_or_else(|| Failure::page(provider_error(&payload)))
        }
        other => Err(Failure::http(format!(
            "the provider `{other}` cannot read pages"
        ))),
    }
}

/// A path segment: the account id is hex, but a plugin setting is not allowed to shape a URL.
fn urlencoding(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~') {
                ch.to_string()
            } else {
                ch.to_string()
                    .bytes()
                    .map(|byte| format!("%{byte:02X}"))
                    .collect()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tavily_reads_the_first_extracted_page() {
        let payload =
            json!({"results": [{"url": "https://a", "title": "A", "raw_content": "text"}]});
        let result = parse_tavily(&payload, 100).unwrap();
        assert_eq!(result.title.as_deref(), Some("A"));
        assert_eq!(result.text, "text");
    }

    #[test]
    fn tavily_reports_a_failed_url_as_a_page_failure() {
        let payload = json!({"failed_results": [{"url": "https://a", "error": "robots"}]});
        assert_eq!(tavily_failure(&payload), "robots");
        assert!(parse_tavily(&payload, 100).is_none());
    }

    #[test]
    fn exa_and_you_read_their_own_shapes() {
        let exa = json!({"results": [{"url": "https://a", "title": "A", "text": "page"}]});
        assert_eq!(parse_exa(&exa, 100).unwrap().text, "page");
        let you = json!([{"url": "https://a", "title": "A", "markdown": "page"}]);
        assert_eq!(parse_you(&you, 100).unwrap().text, "page");
    }

    #[test]
    fn firecrawl_reads_v2_markdown_and_the_title() {
        let payload =
            json!({"success": true, "data": {"markdown": "page", "metadata": {"title": "A"}}});
        let result = parse_firecrawl(&payload, 100).unwrap();
        assert_eq!(result.title.as_deref(), Some("A"));
        assert_eq!(result.text, "page");
    }

    #[test]
    fn a_long_page_is_truncated_with_a_marker() {
        let payload = json!([{"markdown": "1234567890"}]);
        assert_eq!(parse_you(&payload, 5).unwrap().text, "12345\n… (truncated)");
    }

    #[test]
    fn page_statuses_do_not_ban_the_provider() {
        assert_eq!(classify(404, ""), Kind::Page);
        assert_eq!(classify(429, ""), Kind::Rate);
        assert_eq!(
            classify_cloudflare(429, "browser time limit"),
            Kind::Credits
        );
    }
}
