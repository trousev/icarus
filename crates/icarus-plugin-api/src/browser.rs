//! The engine-owned browser runtime in plugin terms: the plugin decides what to do with the
//! page, the engine owns the Moli container and the CDP connection.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// One visible element the model can act on. `r#ref` is the stable snapshot reference (`e3`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserElement {
    pub r#ref: String,
    /// `link`, `button`, `input`, `select`, `textarea`, `checkbox`, `radio`, `tab` ...
    pub role: String,
    /// Accessible name/label/text, never an input's secret value.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
}

/// The page as the model reads it: title, URL, visible text and interactive elements with refs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserPage {
    pub url: String,
    pub title: String,
    pub text: String,
    pub elements: Vec<BrowserElement>,
}

/// Which element an action targets: a snapshot ref, a CSS selector or visible text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum BrowserTarget {
    Ref { r#ref: String },
    Selector { selector: String },
    Text { text: String },
}

/// The result of an action that changes the page; short on purpose, a snapshot is a separate call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserAction {
    pub message: String,
}

/// The browser door of a plugin call, bound to the caller's chat.
#[async_trait]
pub trait Browser: Send + Sync {
    async fn open(&self, url: &str) -> anyhow::Result<BrowserPage>;
    /// The origin (`https://host` or `http://host:port`) of the current page. Used to bind a
    /// saved credential to the service it was entered for.
    async fn current_origin(&self) -> anyhow::Result<String>;
    async fn snapshot(&self, interactive_only: bool) -> anyhow::Result<BrowserPage>;
    async fn click(&self, target: &BrowserTarget) -> anyhow::Result<BrowserAction>;
    async fn fill(&self, target: &BrowserTarget, value: &str) -> anyhow::Result<BrowserAction>;
    async fn select(&self, target: &BrowserTarget, value: &str) -> anyhow::Result<BrowserAction>;
    async fn press(&self, key: &str) -> anyhow::Result<BrowserAction>;
    async fn scroll(&self, delta_y: i32) -> anyhow::Result<BrowserAction>;
    async fn wait(&self, ms: Option<u64>, selector: Option<&str>) -> anyhow::Result<BrowserAction>;
    async fn back(&self) -> anyhow::Result<BrowserAction>;
    async fn reload(&self) -> anyhow::Result<BrowserAction>;
    async fn close(&self) -> anyhow::Result<()>;
}
