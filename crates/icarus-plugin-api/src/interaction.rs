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
    /// Optional message shown instead of the engine's default sign-in wording.
    pub message: Option<String>,
    /// Optional label of the link button instead of the engine's default.
    pub button: Option<String>,
}

impl LinkRequest {
    pub fn new(subject: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            url: url.into(),
            message: None,
            button: None,
        }
    }

    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    pub fn button(mut self, button: impl Into<String>) -> Self {
        self.button = Some(button.into());
        self
    }
}

/// What kind of secret a credential prompt asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    Login,
    Password,
    Token,
    TwoFactor,
}

impl CredentialKind {
    pub fn field(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Password => "password",
            Self::Token => "token",
            Self::TwoFactor => "2fa",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Password => "password",
            Self::Token => "token",
            Self::TwoFactor => "2FA code",
        }
    }

    pub fn persist(self) -> bool {
        !matches!(self, Self::TwoFactor)
    }
}

/// A secure prompt for one credential of a named service.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CredentialRequest {
    pub service: String,
    pub kind: CredentialKind,
}

/// How a credential prompt ended. The value never appears in `Debug`.
pub enum CredentialOutcome {
    Provided(String),
    Cancelled,
}

impl std::fmt::Debug for CredentialOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Provided(_) => f.write_str("CredentialOutcome::Provided(***)"),
            Self::Cancelled => f.write_str("CredentialOutcome::Cancelled"),
        }
    }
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
    /// Ask the person for a credential through the secure panel card (and a link prompt in
    /// Telegram when the chat has one). Resolves with the value or a cancellation; the value is
    /// never written to chat history or logged.
    async fn request_credential(
        &self,
        request: CredentialRequest,
    ) -> anyhow::Result<CredentialOutcome>;
}
