//! One-shot completions: a plugin asks the engine for an answer and never sees a provider,
//! a URL or a key.

use async_trait::async_trait;

use crate::Result;

/// Which configured model an answer comes from. The engine stores the roles
/// (`model_role(role, provider_slug, model)`), so a plugin names a role, never a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// What pi talks to: the assistant the person is chatting with.
    Main,
    /// The short, inexpensive model for titles and extraction.
    Cheap,
}

impl Role {
    pub fn slug(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Cheap => "cheap",
        }
    }
}

/// One completion. Deliberately small: a prompt, an optional system message and a cap.
#[derive(Clone, Debug, Default)]
pub struct ModelRequest {
    pub system: Option<String>,
    pub prompt: String,
    pub max_tokens: Option<u32>,
}

impl ModelRequest {
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            ..Default::default()
        }
    }

    pub fn system(mut self, system: impl Into<String>) -> Self {
        self.system = Some(system.into());
        self
    }

    pub fn max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }
}

/// The engine's transport and key: audited with the plugin as the module.
#[async_trait]
pub trait Model: Send + Sync {
    async fn complete(&self, role: Role, request: ModelRequest) -> Result<String>;
}
