//! WebSearch: one pair of tools over many providers, with the administrator's order as policy.
//!
//! The provider catalog is code (`providers.rs`); what the installation actually uses, in which
//! order and with which priority, is a row in the plugin's own schema. The keys are named doors in
//! the vault, read through `Call::secrets` and audited like any provider key. A refusal puts the
//! provider into quarantine, so the next search — and a parallel one — skips it.

mod entity;
mod fetch;
mod http;
mod page;
mod providers;
mod router;
mod search;
mod state;
mod store;
mod you_mcp;

use icarus_plugin_api::{
    ABI, Access, Call, Capability, JsonSchema, Manifest, Migration, PageDef, Plugin, PromptPart,
    RouteHost, Section, Tool, ToolOut, schema_of,
};

pub struct WebSearch;

static MANIFEST: Manifest = Manifest {
    id: "websearch",
    name: "WebSearch",
    version: "0.2.0",
    description: "Searches the web and reads pages through the cheapest live provider.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Schema,
        Capability::Secrets,
        Capability::Tools,
        Capability::Prompt(PromptPart::Rules),
        Capability::Ui,
    ],
};

const CREATE_PROVIDER: &str = "create table provider (
    task text not null,
    provider text not null,
    position integer not null default 0,
    priority text not null default 'default',
    fails integer not null default 0,
    banned_until timestamptz,
    ban_reason text,
    last_error text,
    last_error_at timestamptz,
    broken boolean not null default false,
    broken_at timestamptz,
    primary key (task, provider)
)";

const CREATE_ROUTER: &str = "create table router (
    task text primary key,
    provider text not null
)";

const CREATE_USAGE: &str = "create table usage (
    day date not null,
    task text not null,
    provider text not null,
    ok integer not null default 0,
    fail integer not null default 0,
    primary key (day, task, provider)
)";

const INDEX_USAGE_DAY: &str = "create index usage_day on usage (day)";

#[derive(JsonSchema, serde::Deserialize)]
struct SearchArgs {
    /// What to search for.
    query: String,
    /// How many results to return, from 1 to 10. Default 5.
    limit: Option<u8>,
}

#[derive(JsonSchema, serde::Deserialize)]
struct FetchArgs {
    /// The page address, starting with http:// or https://.
    url: String,
}

fn format_results(results: &[search::SearchResult]) -> String {
    if results.is_empty() {
        return "No results found.".to_owned();
    }
    results
        .iter()
        .enumerate()
        .map(|(index, result)| match &result.snippet {
            Some(snippet) => format!(
                "{}. {}\n   {}\n   {snippet}",
                index + 1,
                result.title,
                result.url
            ),
            None => format!("{}. {}\n   {}", index + 1, result.title, result.url),
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn format_page(result: &fetch::FetchResult) -> String {
    match &result.title {
        Some(title) => format!("{title}\n\n{}", result.text),
        None => result.text.clone(),
    }
}

#[icarus_plugin_api::async_trait]
impl Plugin for WebSearch {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![
            Migration::new("0001_create_provider", CREATE_PROVIDER),
            Migration::new("0002_create_router", CREATE_ROUTER),
            Migration::new("0003_create_usage", CREATE_USAGE),
            Migration::new("0004_usage_day_index", INDEX_USAGE_DAY),
        ]
    }

    async fn prompt(&self, _call: &Call) -> Vec<Section> {
        vec![Section::rules(
            "Web tools",
            "When the answer depends on current information — a version, a price, news, the weather — use web_search instead of answering from memory. When web_search or web_fetch fails, say that you could not check the web and offer to retry; never replace a failed search with remembered facts, links, prices or dates.",
        )]
    }

    fn pages(&self) -> Vec<PageDef> {
        vec![PageDef::admin("websearch")]
    }

    fn router(&self) -> Option<axum::Router<RouteHost>> {
        Some(page::router())
    }

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::read(
                "web_search",
                "Find current information on the web — versions, prices, news, weather. Returns several results with links and short excerpts. Use it instead of answering current facts from memory.",
            )
            .min_access(Access::User)
            .schema(schema_of::<SearchArgs>())
            .handle(|args: SearchArgs, call: Call| async move {
                let query = args.query.trim();
                if query.is_empty() {
                    return Ok(ToolOut::error("the search query is empty"));
                }
                let limit = args.limit.unwrap_or(5).clamp(1, 10);
                match router::search(&call, query, limit).await? {
                    Ok(results) => Ok(ToolOut::text(format_results(&results))),
                    Err(failure) => Ok(ToolOut::error(failure.message)),
                }
            }),
            Tool::read(
                "web_fetch",
                "Download a page by its address and return its text without markup. Use it instead of guessing what a page says.",
            )
            .min_access(Access::User)
            .schema(schema_of::<FetchArgs>())
            .handle(|args: FetchArgs, call: Call| async move {
                let url = args.url.trim();
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    return Ok(ToolOut::error(
                        "a page address starts with http:// or https://",
                    ));
                }
                match router::fetch(&call, url).await? {
                    Ok(result) => Ok(ToolOut::text(format_page(&result))),
                    Err(failure) => Ok(ToolOut::error(failure.message)),
                }
            }),
        ]
    }
}
