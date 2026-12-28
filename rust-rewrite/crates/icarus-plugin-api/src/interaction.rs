//! Asking the person in the chat for a decision through the channel that carries the chat.
//!
//! The plugin owns what it asks (for example an OAuth sign-in link and its waiting call); the
//! engine owns how the question reaches a person (a Telegram message with buttons, a future
//! channel) and how the answer comes back.

use std::sync::Arc;

use async_trait::async_trait;

/// A link the person should open in a browser, with a cancel action next to it.
#[derive(Clone, Debug)]
pub struct LinkRequest {
    /// What is being connected, shown in the prompt ("GitLab", "the MCP server").
    pub subject: String,
    /// The authorization address the browser opens.
    pub url: String,
}

/// How a presented link ended, so the channel can update or close its message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    SignedIn,
    Cancelled,
    Expired,
    Failed,
}

/// One link prompt that is showing in a channel.
#[async_trait]
pub trait LinkPrompt: Send + Sync {
    /// Resolves when the person presses cancel in the channel.
    async fn cancelled(&self);
    /// Close the prompt and update the channel's message.
    async fn finish(&self, state: LinkState);
}

/// The engine door for channel prompts.
#[async_trait]
pub trait Interactions: Send + Sync {
    /// Whether this chat currently has a channel that can show a link prompt.
    async fn can_present(&self) -> bool;
    /// Present the link in the chat's channel; `None` when no channel can show it.
    async fn present_link(
        &self,
        request: LinkRequest,
    ) -> anyhow::Result<Option<Arc<dyn LinkPrompt>>>;
}
