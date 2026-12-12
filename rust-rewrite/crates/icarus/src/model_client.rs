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

use icarus_plugin_api::{ModelRequest, Role};

/// The provider and model of one role, already resolved.
pub struct RoleModel {
    pub provider: crate::entity::ai_provider::Model,
    pub model: String,
}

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
    async fn role(&self, role: Role) -> anyhow::Result<RoleModel> {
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
        Ok(RoleModel {
            provider: active.provider,
            model: active.model,
        })
    }

    pub async fn complete(
        &self,
        plugin: &'static str,
        role: Role,
        request: ModelRequest,
    ) -> anyhow::Result<String> {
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
}

impl std::fmt::Debug for ModelClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelClient").finish_non_exhaustive()
    }
}
