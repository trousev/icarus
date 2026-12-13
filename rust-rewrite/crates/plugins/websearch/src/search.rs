//! Search adapters: how to call a provider and how to read its answer.
//!
//! Every parser is a pure function over the provider's JSON, so the shapes are tested without a
//! network; the request itself is a thin layer over [`crate::http`].

use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::{
    http::{self, Failure},
    providers::ProviderDef,
    you_mcp,
};

/// A snippet is one line in the result list: line breaks only confuse the model.
const SNIPPET_LIMIT: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: Option<String>,
}

fn as_record(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    value.as_object()
}

fn as_list(value: Option<&Value>) -> &[Value] {
    value
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn as_text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn squash(value: &str) -> String {
    let one_line = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() > SNIPPET_LIMIT {
        let mut short: String = one_line.chars().take(SNIPPET_LIMIT - 1).collect();
        short.push('…');
        short
    } else {
        one_line
    }
}

/// Brave highlights matches with tags; the model needs text, not markup.
fn plain_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut in_tag = false;
    for ch in value.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// A result from the fields where providers diverge: title/link/snippet/description.
fn result_of(
    row: &Value,
    url_keys: &[&str],
    title_keys: &[&str],
    text_keys: &[&str],
) -> Option<SearchResult> {
    let item = as_record(row)?;
    let url = url_keys.iter().find_map(|key| as_text(item.get(*key)))?;
    let title = title_keys.iter().find_map(|key| as_text(item.get(*key)))?;
    let snippet = text_keys.iter().find_map(|key| as_text(item.get(*key)));
    Some(SearchResult {
        title,
        url,
        snippet: snippet.map(|text| squash(&text)),
    })
}

// --- parsers -----------------------------------------------------------------

/// SerpApi: organic_results[].link/snippet.
pub fn parse_serpapi(payload: &Value, limit: usize) -> Vec<SearchResult> {
    as_list(payload.get("organic_results"))
        .iter()
        .filter_map(|row| result_of(row, &["link", "url"], &["title"], &["snippet"]))
        .take(limit)
        .collect()
}

/// Serpstack (APILayer): organic_results[].url/description.
pub fn parse_serpstack(payload: &Value, limit: usize) -> Vec<SearchResult> {
    as_list(payload.get("organic_results"))
        .iter()
        .filter_map(|row| {
            result_of(
                row,
                &["url", "link"],
                &["title"],
                &["description", "snippet"],
            )
        })
        .take(limit)
        .collect()
}

/// Brave: web.results[].description is HTML with highlighting.
pub fn parse_brave(payload: &Value, limit: usize) -> Vec<SearchResult> {
    as_list(payload.get("web").and_then(|web| web.get("results")))
        .iter()
        .filter_map(|row| {
            let mut result = result_of(row, &["url"], &["title"], &["description"])?;
            if let Some(snippet) = result.snippet.take() {
                result.snippet = Some(squash(&plain_text(&snippet)));
            }
            Some(result)
        })
        .take(limit)
        .collect()
}

/// Exa: results[].highlights[] are excerpts for the query; otherwise just text.
pub fn parse_exa(payload: &Value, limit: usize) -> Vec<SearchResult> {
    as_list(payload.get("results"))
        .iter()
        .filter_map(|row| {
            let item = as_record(row)?;
            let url = as_text(item.get("url")).or_else(|| as_text(item.get("id")))?;
            let title = as_text(item.get("title"))?;
            let snippet = as_list(item.get("highlights"))
                .iter()
                .find_map(|value| as_text(Some(value)))
                .or_else(|| as_text(item.get("text")));
            Some(SearchResult {
                title,
                url,
                snippet: snippet.map(|text| squash(&text)),
            })
        })
        .take(limit)
        .collect()
}

/// Tavily: results[].content.
pub fn parse_tavily(payload: &Value, limit: usize) -> Vec<SearchResult> {
    as_list(payload.get("results"))
        .iter()
        .filter_map(|row| result_of(row, &["url"], &["title"], &["content"]))
        .take(limit)
        .collect()
}

/// Firecrawl: v1 returns data[], v2 returns data.web[]. Both are understood.
pub fn parse_firecrawl(payload: &Value, limit: usize) -> Vec<SearchResult> {
    let data = payload.get("data");
    let list = as_list(data);
    let rows = if list.is_empty() {
        as_list(data.and_then(|data| data.get("web")))
    } else {
        list
    };
    rows.iter()
        .filter_map(|row| result_of(row, &["url"], &["title"], &["description", "content"]))
        .take(limit)
        .collect()
}

/// You.com: results.web[].description; otherwise the first snippets[], otherwise the first
/// contents.highlights[] (the free MCP has highlights but no snippets).
pub fn parse_you(payload: &Value, limit: usize) -> Vec<SearchResult> {
    as_list(
        payload
            .get("results")
            .and_then(|results| results.get("web")),
    )
    .iter()
    .filter_map(|row| {
        let item = as_record(row)?;
        let mut result = result_of(row, &["url"], &["title"], &["description"])?;
        if result.snippet.is_none() {
            let text = as_list(item.get("snippets"))
                .iter()
                .find_map(|value| as_text(Some(value)))
                .or_else(|| {
                    as_list(
                        item.get("contents")
                            .and_then(|contents| contents.get("highlights")),
                    )
                    .iter()
                    .find_map(|value| as_text(Some(value)))
                });
            result.snippet = text.map(|text| squash(&text));
        }
        Some(result)
    })
    .take(limit)
    .collect()
}

/// Linkup: results[].name/content.
pub fn parse_linkup(payload: &Value, limit: usize) -> Vec<SearchResult> {
    as_list(payload.get("results"))
        .iter()
        .filter_map(|row| result_of(row, &["url"], &["name"], &["content"]))
        .take(limit)
        .collect()
}

// --- providers ---------------------------------------------------------------

/// One search through a provider. `key` is the provider's primary vault value; `you-free` has
/// none.
pub async fn run(
    provider: &ProviderDef,
    key: &str,
    query: &str,
    limit: u8,
    timeout: Duration,
) -> Result<Vec<SearchResult>, Failure> {
    let limit = limit.clamp(1, 10);
    let count = limit.to_string();
    let rows = match provider.id {
        "serpapi" => {
            let request = http::get("https://serpapi.com/search.json").query(&[
                ("engine", "google"),
                ("q", query),
                ("num", &count),
                ("api_key", key),
                ("output", "json"),
            ]);
            let payload = http::request_json(request, timeout, http::classify).await?;
            parse_serpapi(&payload, limit as usize)
        }
        "serpstack" => {
            let request = http::get("https://api.serpstack.com/search").query(&[
                ("access_key", key),
                ("query", query),
                ("num", &count),
            ]);
            let payload = http::request_json(request, timeout, http::classify).await?;
            parse_serpstack(&payload, limit as usize)
        }
        "brave" => {
            let request = http::get("https://api.search.brave.com/res/v1/web/search")
                .query(&[("q", query), ("count", &count)])
                .header("accept", "application/json")
                .header("x-subscription-token", key);
            let payload = http::request_json(request, timeout, http::classify).await?;
            parse_brave(&payload, limit as usize)
        }
        "exa" => {
            let request = http::post("https://api.exa.ai/search")
                .bearer_auth(key)
                .json(&serde_json::json!({
                    "query": query,
                    "numResults": limit,
                    "type": "auto",
                    "contents": {"highlights": true},
                }));
            let payload = http::request_json(request, timeout, http::classify).await?;
            parse_exa(&payload, limit as usize)
        }
        "tavily" => {
            let request = http::post("https://api.tavily.com/search")
                .bearer_auth(key)
                .json(&serde_json::json!({
                    "query": query,
                    "max_results": limit,
                    "search_depth": "basic",
                }));
            let payload = http::request_json(request, timeout, http::classify).await?;
            parse_tavily(&payload, limit as usize)
        }
        "firecrawl" => {
            let request = http::post("https://api.firecrawl.dev/v2/search")
                .bearer_auth(key)
                .json(&serde_json::json!({"query": query, "limit": limit}));
            let payload = http::request_json(request, timeout, http::classify).await?;
            parse_firecrawl(&payload, limit as usize)
        }
        "you" => {
            let request = http::post("https://ydc-index.io/v1/search")
                .header("x-api-key", key)
                .json(&serde_json::json!({"query": query, "count": limit}));
            let payload = http::request_json(request, timeout, http::classify).await?;
            parse_you(&payload, limit as usize)
        }
        "you-free" => {
            let payload = you_mcp::search(query, limit, timeout).await?;
            parse_you(&payload, limit as usize)
        }
        "linkup" => {
            let request = http::post("https://api.linkup.so/v1/search")
                .bearer_auth(key)
                .json(&serde_json::json!({
                    "q": query,
                    "depth": "standard",
                    "outputType": "searchResults",
                    "maxResults": limit,
                }));
            let payload = http::request_json(request, timeout, http::classify).await?;
            parse_linkup(&payload, limit as usize)
        }
        other => {
            return Err(Failure::http(format!(
                "the provider `{other}` cannot search"
            )));
        }
    };
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn serpapi_reads_organic_results() {
        let payload = json!({"organic_results": [
            {"title": "Rust", "link": "https://rust-lang.org", "snippet": "A language"},
        ]});
        let result = parse_serpapi(&payload, 5);
        assert_eq!(result[0].title, "Rust");
        assert_eq!(result[0].url, "https://rust-lang.org");
        assert_eq!(result[0].snippet.as_deref(), Some("A language"));
    }

    #[test]
    fn brave_strips_the_highlighting() {
        let payload = json!({"web": {"results": [
            {"title": "Rust", "url": "https://example.com", "description": "<strong>Rust</strong> is &amp; fast"},
        ]}});
        let result = parse_brave(&payload, 5);
        assert_eq!(result[0].snippet.as_deref(), Some("Rust is & fast"));
    }

    #[test]
    fn exa_prefers_a_highlight_over_the_full_text() {
        let payload = json!({"results": [
            {"url": "https://example.com", "title": "Page", "highlights": ["the excerpt"], "text": "the page"},
        ]});
        assert_eq!(
            parse_exa(&payload, 5)[0].snippet.as_deref(),
            Some("the excerpt")
        );
    }

    #[test]
    fn firecrawl_understands_both_answer_shapes() {
        let v1 = json!({"data": [{"url": "https://a", "title": "A", "description": "one"}]});
        let v2 =
            json!({"data": {"web": [{"url": "https://b", "title": "B", "description": "two"}]}});
        assert_eq!(parse_firecrawl(&v1, 5)[0].url, "https://a");
        assert_eq!(parse_firecrawl(&v2, 5)[0].url, "https://b");
    }

    #[test]
    fn you_falls_back_to_highlights() {
        let payload = json!({"results": {"web": [
            {"url": "https://a", "title": "A", "contents": {"highlights": ["the bit"]}},
        ]}});
        assert_eq!(
            parse_you(&payload, 5)[0].snippet.as_deref(),
            Some("the bit")
        );
    }

    #[test]
    fn linkup_reads_its_own_names() {
        let payload = json!({"results": [{"url": "https://a", "name": "A", "content": "text"}]});
        assert_eq!(parse_linkup(&payload, 5)[0].title, "A");
    }

    #[test]
    fn the_limit_is_respected() {
        let payload = json!({"results": [
            {"url": "https://a", "title": "A"},
            {"url": "https://b", "title": "B"},
        ]});
        assert_eq!(parse_tavily(&payload, 1).len(), 1);
    }

    #[test]
    fn a_result_without_a_title_or_a_url_is_dropped() {
        let payload = json!({"results": [{"title": "A"}, {"url": "https://b"}, {"url": "https://c", "title": "C"}]});
        assert_eq!(parse_tavily(&payload, 5).len(), 1);
    }
}
