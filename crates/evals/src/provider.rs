//! The model on the other side of the eval: an OpenAI-compatible host, DeepInfra by default.

use std::time::Duration;

use anyhow::{Context, bail};
use icarus_plugin_api::{
    Model as PluginModel, ModelRequest, Role as PluginRole, TranscriptionRequest, async_trait,
};
use reqwest::Client;
use serde_json::{Value, json};

const DEFAULT_BASE_URL: &str = "https://api.deepinfra.com/v1/openai";
const DEFAULT_MODEL: &str = "deepseek-ai/DeepSeek-V4.1-Flash";
const DEFAULT_EMBEDDING_MODEL: &str = "BAAI/bge-m3";

#[derive(Clone, Copy)]
pub enum Role {
    Subject,
    Judge,
}

#[derive(Clone)]
pub struct Model {
    http: Client,
    base_url: String,
    key: String,
    name: String,
    embedding_model: String,
    temperature: f64,
    max_tokens: u32,
    /// The thinking effort a plugin one-shot completion gets, like the service's `cheap` role.
    /// `None` means no `reasoning_effort` is sent, which is what the service does for `off`.
    one_shot_effort: Option<String>,
}

impl Model {
    pub fn from_env(role: Role) -> anyhow::Result<Self> {
        let key = std::env::var("ICARUS_EVAL_API_KEY")
            .or_else(|_| std::env::var("DEEPINFRA_API_KEY"))
            .map_err(|_| {
                anyhow::anyhow!(
                    "no DeepInfra key: put DEEPINFRA_API_KEY into .env (the script reads the \
                     checkout's .env, then the main checkout's) or set ICARUS_EVAL_API_KEY"
                )
            })?;
        if key.trim().is_empty() {
            bail!("DEEPINFRA_API_KEY is empty");
        }
        let base_url =
            std::env::var("ICARUS_EVAL_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.to_owned());
        let subject =
            std::env::var("ICARUS_EVAL_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.to_owned());
        let name = match role {
            Role::Subject => subject,
            Role::Judge => std::env::var("ICARUS_EVAL_JUDGE_MODEL").unwrap_or(subject),
        };
        let temperature = std::env::var("ICARUS_EVAL_TEMPERATURE")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0.0);
        let max_tokens = std::env::var("ICARUS_EVAL_MAX_TOKENS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(1024);
        let embedding_model = std::env::var("ICARUS_EVAL_EMBEDDING_MODEL")
            .unwrap_or_else(|_| DEFAULT_EMBEDDING_MODEL.to_owned());
        // The service sends the `cheap` role's effort on plugin one-shot calls. Rehearse the
        // default thinking setup so reasoning models consume the answer budget in evals too.
        let one_shot_effort = match std::env::var("ICARUS_EVAL_CHEAP_EFFORT")
            .unwrap_or_else(|_| "low".to_owned())
            .as_str()
        {
            "" | "off" => None,
            effort => Some(effort.to_owned()),
        };
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .build()
            .context("building the HTTP client")?;
        Ok(Self {
            http,
            base_url,
            key,
            name,
            embedding_model,
            temperature,
            max_tokens,
            one_shot_effort,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// One completion. Returns the message object: `content` and `tool_calls` when they exist.
    pub async fn chat(&self, messages: &[Value], tools: &[Value]) -> anyhow::Result<Value> {
        self.request(messages, tools, self.max_tokens, None, None)
            .await
    }

    /// One plain completion the way a plugin asks for it: a prompt, an optional system message
    /// and the cap the plugin chose.
    pub async fn complete(
        &self,
        request: &icarus_plugin_api::ModelRequest,
    ) -> anyhow::Result<String> {
        let mut messages = Vec::new();
        if let Some(system) = &request.system {
            messages.push(json!({"role": "system", "content": system}));
        }
        messages.push(json!({"role": "user", "content": request.prompt}));
        let max_tokens = request.max_tokens.unwrap_or(self.max_tokens);
        let answer = self
            .request(
                &messages,
                &[],
                max_tokens,
                request.schema.as_ref(),
                self.one_shot_effort.as_deref(),
            )
            .await?;
        answer["content"]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("the provider returned no content"))
    }

    async fn request(
        &self,
        messages: &[Value],
        tools: &[Value],
        max_tokens: u32,
        schema: Option<&Value>,
        effort: Option<&str>,
    ) -> anyhow::Result<Value> {
        let mut body = json!({
            "model": self.name,
            "messages": messages,
            "temperature": self.temperature,
            "max_tokens": max_tokens,
        });
        if let Some(effort) = effort {
            body["reasoning_effort"] = json!(effort);
        }
        if !tools.is_empty() {
            body["tools"] = json!(tools);
            body["tool_choice"] = json!("auto");
        }
        if let Some(schema) = schema {
            body["response_format"] = json!({
                "type": "json_schema",
                "json_schema": {
                    "name": "response",
                    "strict": true,
                    "schema": schema,
                },
            });
        }
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));

        let mut last_error = None;
        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(attempt)).await;
            }
            let response = match self
                .http
                .post(&url)
                .bearer_auth(&self.key)
                .json(&body)
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    last_error = Some(anyhow::anyhow!("calling {url}: {error}"));
                    continue;
                }
            };
            let status = response.status();
            let raw = response.text().await.unwrap_or_default();
            if status.is_success() {
                let payload: Value =
                    serde_json::from_str(&raw).context("parsing the provider's answer")?;
                let message = payload["choices"][0]["message"].clone();
                if message.is_null() {
                    bail!(
                        "the provider answered without a message: {}",
                        raw.chars().take(400).collect::<String>()
                    );
                }
                return Ok(message);
            }
            if matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504) {
                last_error = Some(anyhow::anyhow!(
                    "the provider answered {status}: {}",
                    raw.chars().take(300).collect::<String>()
                ));
                continue;
            }
            bail!(
                "the provider answered {status}: {}",
                raw.chars().take(400).collect::<String>()
            );
        }
        Err(last_error.unwrap_or_else(|| anyhow::anyhow!("the provider did not answer")))
    }

    /// Embed texts through the same OpenAI-compatible endpoint. The eval does not go through the
    /// service's role table: it is the model the recommendation would set as the `embedding` role.
    pub async fn embed_texts(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let url = format!("{}/embeddings", self.base_url.trim_end_matches('/'));
        let body = json!({ "model": self.embedding_model, "input": texts });
        let response = self
            .http
            .post(&url)
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await
            .with_context(|| format!("calling {url}"))?;
        let status = response.status();
        let raw = response.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!(
                "the embedding endpoint answered {status}: {}",
                raw.chars().take(400).collect::<String>()
            );
        }
        let answer: Value = serde_json::from_str(&raw).context("parsing the embedding answer")?;
        let data = answer["data"].as_array().ok_or_else(|| {
            anyhow::anyhow!(
                "the embedding endpoint returned no data: {}",
                raw.chars().take(400).collect::<String>()
            )
        })?;
        let mut vectors = vec![Vec::new(); texts.len()];
        for item in data {
            let index = item["index"].as_u64().unwrap_or(0) as usize;
            let Some(target) = vectors.get_mut(index) else {
                bail!("an embedding index is out of range: {index}");
            };
            *target = item["embedding"]
                .as_array()
                .map(|values| {
                    values
                        .iter()
                        .filter_map(|value| value.as_f64().map(|value| value as f32))
                        .collect()
                })
                .unwrap_or_default();
        }
        if let Some(empty) = vectors.iter().position(Vec::is_empty) {
            bail!("the embedding endpoint returned no vector for input {empty}");
        }
        Ok(vectors)
    }
}

#[async_trait]
impl PluginModel for Model {
    async fn complete(&self, _role: PluginRole, request: ModelRequest) -> anyhow::Result<String> {
        self.complete(&request).await
    }

    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        self.embed_texts(texts).await
    }

    async fn embedding_model(&self) -> anyhow::Result<String> {
        Ok(format!("eval/{}", self.embedding_model))
    }

    async fn transcribe(&self, _request: TranscriptionRequest) -> anyhow::Result<String> {
        bail!("evals do not provide a transcription model")
    }
}
