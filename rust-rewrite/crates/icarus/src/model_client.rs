//! One-shot completions for plugins (D11): the plugin asks for a role, the engine owns the
//! provider, the URL and the key, and the read is audited like any other key use.
//!
//! Only the OpenAI-shaped dialects go through here. Anthropic and Google are not spoken by the
//! service yet, so a role on one of them answers with a clear "role is not configured" error
//! instead of a half-implemented translation.

use std::sync::Arc;

use anyhow::{Context, bail};
use reqwest::Client;
use sea_orm::DatabaseConnection;
use serde_json::json;

use crate::{
    keys::{Actor, Feature, Module, Owner, Vault},
    providers, repo,
};

use icarus_plugin_api::{ModelRequest, Role, TranscriptionRequest};

pub struct ModelClient {
    db: DatabaseConnection,
    keys: Arc<Vault>,
    http: Client,
}

impl ModelClient {
    pub fn new(db: DatabaseConnection, keys: Arc<Vault>) -> Self {
        Self {
            db,
            keys,
            http: Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .timeout(std::time::Duration::from_secs(60))
                .build()
                .unwrap_or_default(),
        }
    }

    /// What a role resolves to. A missing `cheap` role uses `main`: an installation that never
    /// chose a cheap model still gets titles.
    async fn role(&self, role: Role) -> anyhow::Result<repo::ModelRole> {
        let chosen = match repo::model_role(&self.db, role.slug()).await? {
            Some(active) => Some(active),
            None if role == Role::Cheap => repo::model_role(&self.db, repo::MAIN_ROLE).await?,
            None => None,
        };
        let Some(active) = chosen else {
            bail!(
                "the `{}` model role is not configured: choose a model on the Providers screen",
                role.slug()
            );
        };
        Ok(active)
    }

    pub async fn complete(
        &self,
        plugin: &'static str,
        role: Role,
        request: ModelRequest,
    ) -> anyhow::Result<String> {
        if role == Role::Transcription {
            bail!("the `transcription` role has no completions: use `transcribe` instead");
        }
        let role_model = self.role(role).await?;
        let kind = role_model.provider.kind.as_str();
        if !providers::speaks_openai(kind) {
            bail!(
                "the service does not speak the `{kind}` dialect yet, so the `{}` role cannot answer",
                role.slug()
            );
        }
        let key = self
            .keys
            .read(
                Actor::Service,
                Feature::AiProvider,
                &role_model.provider.slug,
                Owner::System,
                Module::plugin(plugin),
                &format!("one-shot `{}` for plugin {plugin}", role.slug()),
            )
            .await
            .with_context(|| format!("the key of provider {}", role_model.provider.slug))?;

        let mut messages = Vec::new();
        if let Some(system) = &request.system {
            messages.push(json!({"role": "system", "content": system}));
        }
        messages.push(json!({"role": "user", "content": request.prompt}));
        let mut body = json!({
            "model": role_model.model,
            "messages": messages,
            "stream": false,
        });
        if let Some(max_tokens) = request.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }
        if role_model.effort != "off" {
            body["reasoning_effort"] = json!(role_model.effort);
        }
        if let Some(schema) = &request.schema {
            body["response_format"] = Self::response_format(schema);
        }

        let url = format!(
            "{}/chat/completions",
            role_model.provider.base_url.trim_end_matches('/')
        );
        let response = self
            .http
            .post(&url)
            .bearer_auth(key.expose())
            .json(&body)
            .send()
            .await
            .with_context(|| format!("calling {url}"))?;
        let status = response.status();
        let raw = response.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!(
                "the provider answered {status}: {}",
                raw.chars().take(400).collect::<String>()
            );
        }
        let answer: serde_json::Value =
            serde_json::from_str(&raw).context("parsing the provider answer")?;
        let text = answer["choices"][0]["message"]["content"]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "the provider returned no content: {}",
                    raw.chars().take(400).collect::<String>()
                )
            })?;
        Ok(text.to_owned())
    }

    /// The OpenAI-compatible structured-output request: one named, strict JSON Schema.
    pub fn response_format(schema: &serde_json::Value) -> serde_json::Value {
        json!({
            "type": "json_schema",
            "json_schema": {
                "name": "response",
                "strict": true,
                "schema": schema,
            },
        })
    }

    /// Turn speech into text with the `transcription` role (Whisper and the like). The caller
    /// names the module and reason that own the key read, so Telegram and plugins audit correctly.
    pub async fn transcribe(
        &self,
        module: crate::keys::Module,
        reason: &str,
        request: &TranscriptionRequest,
    ) -> anyhow::Result<String> {
        let role_model = self.role(Role::Transcription).await?;
        let kind = role_model.provider.kind.as_str();
        if !providers::speaks_openai(kind) {
            bail!(
                "the service does not speak the `{kind}` dialect yet, so audio cannot be transcribed"
            );
        }
        let key = self
            .keys
            .read(
                Actor::Service,
                Feature::AiProvider,
                &role_model.provider.slug,
                Owner::System,
                module,
                reason,
            )
            .await
            .with_context(|| format!("the key of provider {}", role_model.provider.slug))?;
        let part = reqwest::multipart::Part::bytes(request.audio.clone())
            .file_name(request.filename.clone())
            .mime_str(&request.mime)
            .context("audio mime")?;
        let mut form = reqwest::multipart::Form::new()
            .text("model", role_model.model.clone())
            .part("file", part);
        if let Some(language) = request
            .language
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            form = form.text("language", language.to_owned());
        }
        let url = format!(
            "{}/audio/transcriptions",
            role_model.provider.base_url.trim_end_matches('/')
        );
        let response = self
            .http
            .post(&url)
            .bearer_auth(key.expose())
            .multipart(form)
            .send()
            .await
            .with_context(|| format!("calling {url}"))?;
        let status = response.status();
        let raw = response.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!(
                "the transcription provider answered {status}: {}",
                raw.chars().take(400).collect::<String>()
            );
        }
        let answer: serde_json::Value =
            serde_json::from_str(&raw).context("parsing the transcription answer")?;
        let text = answer["text"].as_str().ok_or_else(|| {
            anyhow::anyhow!(
                "the transcription provider returned no transcript: {}",
                raw.chars().take(400).collect::<String>()
            )
        })?;
        Ok(text.trim().to_owned())
    }

    /// The identity of the model behind `embed`, as `provider/model`.
    pub async fn embedding_model(&self, _plugin: &'static str) -> anyhow::Result<String> {
        let role = self.role(Role::Embedding).await?;
        Ok(format!("{}/{}", role.provider.slug, role.model))
    }

    /// Turn texts into vectors with the `embedding` role. The vectors are stored by the plugin;
    /// the engine only owns the provider, the key and the audit record.
    pub async fn embed(
        &self,
        plugin: &'static str,
        texts: &[String],
    ) -> anyhow::Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let role_model = self.role(Role::Embedding).await?;
        let kind = role_model.provider.kind.as_str();
        if !providers::speaks_openai(kind) {
            bail!(
                "the service does not speak the `{kind}` dialect yet, so the embedding role cannot answer"
            );
        }
        let key = self
            .keys
            .read(
                Actor::Service,
                Feature::AiProvider,
                &role_model.provider.slug,
                Owner::System,
                Module::plugin(plugin),
                &format!("embeddings for plugin {plugin} ({} texts)", texts.len()),
            )
            .await
            .with_context(|| format!("the key of provider {}", role_model.provider.slug))?;

        let body = json!({
            "model": role_model.model,
            "input": texts,
        });
        let url = format!(
            "{}/embeddings",
            role_model.provider.base_url.trim_end_matches('/')
        );
        let response = self
            .http
            .post(&url)
            .bearer_auth(key.expose())
            .json(&body)
            .send()
            .await
            .with_context(|| format!("calling {url}"))?;
        let status = response.status();
        let raw = response.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!(
                "the provider answered {status}: {}",
                raw.chars().take(400).collect::<String>()
            );
        }
        let answer: serde_json::Value =
            serde_json::from_str(&raw).context("parsing the provider answer")?;
        let data = answer["data"].as_array().ok_or_else(|| {
            anyhow::anyhow!(
                "the provider returned no embeddings: {}",
                raw.chars().take(400).collect::<String>()
            )
        })?;
        let mut vectors = vec![Vec::new(); texts.len()];
        for item in data {
            let Some(index) = item["index"].as_u64().map(|index| index as usize) else {
                bail!("an embedding came without an index: {}", item);
            };
            let Some(vector) = item["embedding"].as_array() else {
                bail!("an embedding came without a vector: {}", item);
            };
            let target = vectors
                .get_mut(index)
                .ok_or_else(|| anyhow::anyhow!("an embedding index is out of range: {index}"))?;
            *target = vector
                .iter()
                .map(|value| value.as_f64().map(|value| value as f32))
                .collect::<Option<Vec<f32>>>()
                .ok_or_else(|| anyhow::anyhow!("an embedding value is not a number"))?;
        }
        if let Some(empty) = vectors.iter().position(Vec::is_empty) {
            bail!("the provider returned no vector for input {empty}");
        }
        Ok(vectors)
    }
}

impl std::fmt::Debug for ModelClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelClient").finish_non_exhaustive()
    }
}
