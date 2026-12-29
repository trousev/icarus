//! The provider catalog: what exists, which task it serves and which vault names it needs.
//!
//! The routing order and the priorities are configuration (the plugin's own table); this file is
//! only what the code can actually call. A provider added here is offered on the page and becomes
//! available as soon as an administrator stores its key.

use std::collections::HashMap;

use chrono::{DateTime, Utc};

/// The two capabilities the plugin routes separately: search and page reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    Search,
    Fetch,
}

impl Task {
    pub const ALL: [Self; 2] = [Self::Search, Self::Fetch];

    pub fn slug(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Fetch => "fetch",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "search" => Some(Self::Search),
            "fetch" => Some(Self::Fetch),
            _ => None,
        }
    }
}

/// How hard the router should try this provider.
///
/// `High` is the old "top priority": while it is not quarantined it answers, whatever the current
/// provider is. `Default` is sticky: the router keeps it until it is banned. `Low` is a fallback
/// only: it is used when no high or default provider is available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    Low,
    Default,
    High,
}

impl Priority {
    pub fn slug(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Default => "default",
            Self::High => "high",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "low" => Some(Self::Low),
            "default" => Some(Self::Default),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    pub fn rank(self) -> i32 {
        match self {
            Self::Low => 0,
            Self::Default => 1,
            Self::High => 2,
        }
    }
}

/// A vault name a provider reads. Most providers need one (their key); Cloudflare needs a token
/// and an account id, and the second one is not a secret.
#[derive(Clone, Copy, Debug)]
pub struct SecretSpec {
    pub name: &'static str,
    pub label: &'static str,
    pub required: bool,
    pub masked: bool,
    pub min_len: usize,
}

const fn key(name: &'static str) -> SecretSpec {
    SecretSpec {
        name,
        label: "API key",
        required: true,
        masked: true,
        min_len: 8,
    }
}

/// One provider the code can call.
pub struct ProviderDef {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub search: bool,
    pub fetch: bool,
    /// No key and no setup: always participates (`you-free`).
    pub keyless: bool,
    pub secrets: &'static [SecretSpec],
    /// When a "credits ran out" quarantine ends, when the provider resets by the calendar.
    pub credits_reset: Option<fn(DateTime<Utc>) -> DateTime<Utc>>,
}

impl ProviderDef {
    pub fn supports(&self, task: Task) -> bool {
        match task {
            Task::Search => self.search,
            Task::Fetch => self.fetch,
        }
    }

    /// Ready means "the router may call it": every required name is stored. Hints are the last
    /// four characters from the vault, so this decrypts nothing.
    pub fn ready(&self, hints: &HashMap<String, String>) -> bool {
        if self.keyless {
            return true;
        }
        self.secrets
            .iter()
            .filter(|secret| secret.required)
            .all(|secret| hints.get(secret.name).is_some_and(|hint| !hint.is_empty()))
    }
}

const CLOUDFLARE_SECRETS: &[SecretSpec] = &[
    SecretSpec {
        name: "cloudflare_token",
        label: "API token",
        required: true,
        masked: true,
        min_len: 8,
    },
    SecretSpec {
        name: "cloudflare_account",
        label: "Account ID",
        required: true,
        masked: false,
        min_len: 4,
    },
];

/// The catalog, in the order the page offers it. The routing order is separate and lives in the
/// database: these are only the providers this build knows how to call.
pub const PROVIDERS: &[ProviderDef] = &[
    ProviderDef {
        id: "serpapi",
        name: "SerpApi",
        description: "Google search results through an API.",
        search: true,
        fetch: false,
        keyless: false,
        secrets: &[key("serpapi")],
        credits_reset: None,
    },
    ProviderDef {
        id: "serpstack",
        name: "Serpstack",
        description: "A budget Google SERP API.",
        search: true,
        fetch: false,
        keyless: false,
        secrets: &[key("serpstack")],
        credits_reset: None,
    },
    ProviderDef {
        id: "brave",
        name: "Brave Search",
        description: "An independent search index, plus news.",
        search: true,
        fetch: false,
        keyless: false,
        secrets: &[key("brave")],
        credits_reset: None,
    },
    ProviderDef {
        id: "exa",
        name: "Exa",
        description: "Semantic search and page reading.",
        search: true,
        fetch: true,
        keyless: false,
        secrets: &[key("exa")],
        credits_reset: None,
    },
    ProviderDef {
        id: "tavily",
        name: "Tavily",
        description: "A search API tuned for AI agents.",
        search: true,
        fetch: true,
        keyless: false,
        secrets: &[key("tavily")],
        credits_reset: None,
    },
    ProviderDef {
        id: "firecrawl",
        name: "Firecrawl",
        description: "Searching, crawling and extracting site content.",
        search: true,
        fetch: true,
        keyless: false,
        secrets: &[key("firecrawl")],
        credits_reset: None,
    },
    ProviderDef {
        id: "you",
        name: "You.com",
        description: "Search and page reading with a You.com key.",
        search: true,
        fetch: true,
        keyless: false,
        secrets: &[key("you")],
        credits_reset: None,
    },
    ProviderDef {
        id: "you-free",
        name: "You.com free",
        description: "The free MCP profile: 100 searches a day without a key.",
        search: true,
        fetch: false,
        keyless: true,
        secrets: &[],
        credits_reset: Some(crate::you_mcp::next_utc_midnight),
    },
    ProviderDef {
        id: "linkup",
        name: "Linkup",
        description: "A cheap Tavily alternative with monthly credits.",
        search: true,
        fetch: true,
        keyless: false,
        secrets: &[key("linkup")],
        credits_reset: None,
    },
    ProviderDef {
        id: "cloudflare",
        name: "Cloudflare Browser Run",
        description: "Reads pages in a cloud browser and returns markdown.",
        search: false,
        fetch: true,
        keyless: false,
        secrets: CLOUDFLARE_SECRETS,
        credits_reset: None,
    },
];

pub fn provider(id: &str) -> Option<&'static ProviderDef> {
    PROVIDERS.iter().find(|provider| provider.id == id)
}

pub fn for_task(task: Task) -> impl Iterator<Item = &'static ProviderDef> {
    PROVIDERS
        .iter()
        .filter(move |provider| provider.supports(task))
}
