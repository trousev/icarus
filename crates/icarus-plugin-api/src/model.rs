//! One-shot completions: a plugin asks the engine for an answer and never sees a provider,
//! a URL or a key.

use async_trait::async_trait;
use serde_json::Value;

use crate::Result;

/// Which configured model an answer comes from. The engine stores the roles
/// (`model_role(role, provider_slug, model)`), so a plugin names a role, never a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// What pi talks to: the assistant the person is chatting with.
    Main,
    /// The short, inexpensive model for titles and extraction.
    Cheap,
    /// The model that turns text into vectors for search.
    Embedding,
    /// The model that turns speech into text (Whisper and the like).
    Transcription,
}

impl Role {
    pub fn slug(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Cheap => "cheap",
            Self::Embedding => "embedding",
            Self::Transcription => "transcription",
        }
    }
}

/// One completion. Deliberately small: a prompt, an optional system message, a cap and an
/// optional JSON Schema the answer has to follow.
#[derive(Clone, Debug, Default)]
pub struct ModelRequest {
    pub system: Option<String>,
    pub prompt: String,
    pub max_tokens: Option<u32>,
    /// When present, the provider receives it as a structured-output `response_format`.
    pub schema: Option<Value>,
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

    /// Ask the provider for a JSON answer that matches this schema.
    pub fn schema(mut self, schema: Value) -> Self {
        self.schema = Some(schema);
        self
    }
}

/// One speech-to-text request. The engine sends the bytes to the configured `transcription`
/// role's `/audio/transcriptions` endpoint and returns the transcript.
#[derive(Clone, Debug)]
pub struct TranscriptionRequest {
    /// The audio bytes in the format `mime` names.
    pub audio: Vec<u8>,
    /// MIME type such as `audio/ogg`; the provider needs it to pick a decoder.
    pub mime: String,
    /// The filename sent with the upload; its extension can also help the provider.
    pub filename: String,
    /// Optional ISO-639-1 language hint.
    pub language: Option<String>,
}

impl TranscriptionRequest {
    pub fn new(
        audio: impl Into<Vec<u8>>,
        mime: impl Into<String>,
        filename: impl Into<String>,
    ) -> Self {
        Self {
            audio: audio.into(),
            mime: mime.into(),
            filename: filename.into(),
            language: None,
        }
    }

    /// Tell the model what language the audio is in.
    pub fn language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }
}

/// The engine's transport and key: audited with the plugin as the module.
#[async_trait]
pub trait Model: Send + Sync {
    async fn complete(&self, role: Role, request: ModelRequest) -> Result<String>;

    /// Embed a batch of texts with the `embedding` role. Returns one vector per input, in order.
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;

    /// The identity of the model behind `embed`: provider slug and model id. A vector is only
    /// comparable with a vector from the same identity, even when the dimensions happen to match.
    async fn embedding_model(&self) -> Result<String>;

    /// Turn speech into text with the `transcription` role.
    async fn transcribe(&self, request: TranscriptionRequest) -> Result<String>;
}
