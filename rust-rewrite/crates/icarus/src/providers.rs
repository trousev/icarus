//! Provider vocabulary: the kinds the panel may send, the slug derived from the API URL, and
//! what pi needs to reach a provider — its id, the variable that carries the key and, for a
//! provider pi does not know, the `models.json` description.

/// When the provider's catalog says nothing about a model, these keep pi working.
pub const DEFAULT_CONTEXT_WINDOW: u32 = 131_072;
pub const DEFAULT_MAX_TOKENS: u32 = 16_384;

/// What a model is for. Only [`ModelKind::Chat`] can serve a role or answer in a chat; the
/// rest are stored and shown, and a future feature may use them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModelKind {
    #[default]
    Chat,
    Embedding,
    Image,
    Video,
    Speech,
    Transcription,
    Other,
}

impl ModelKind {
    pub const ALL: [ModelKind; 7] = [
        ModelKind::Chat,
        ModelKind::Embedding,
        ModelKind::Image,
        ModelKind::Video,
        ModelKind::Speech,
        ModelKind::Transcription,
        ModelKind::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ModelKind::Chat => "chat",
            ModelKind::Embedding => "embedding",
            ModelKind::Image => "image",
            ModelKind::Video => "video",
            ModelKind::Speech => "speech",
            ModelKind::Transcription => "transcription",
            ModelKind::Other => "other",
        }
    }
}

impl From<&str> for ModelKind {
    /// Unknown values stay chat: a panel that disables a model by a typo would be worse than
    /// a wrong label.
    fn from(value: &str) -> Self {
        ModelKind::ALL
            .into_iter()
            .find(|kind| kind.as_str() == value)
            .unwrap_or_default()
    }
}

/// What a provider's catalog says about one model: everything pi needs in `models.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogModel {
    pub id: String,
    /// What the model is for; only chat models reach pi.
    pub kind: ModelKind,
    /// Whether the model can think: pi sends `reasoning_effort` only then.
    pub reasoning: bool,
    /// Whether the model takes images (`input = ["text", "image"]` in `models.json`).
    pub vision: bool,
    pub context_window: u32,
    pub max_tokens: u32,
    pub cost: Option<ModelCost>,
}

impl CatalogModel {
    /// A model the catalog knows nothing about: text, no reasoning, cautious limits.
    pub fn text(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            kind: kind_from_id(id),
            reasoning: false,
            vision: false,
            context_window: DEFAULT_CONTEXT_WINDOW,
            max_tokens: DEFAULT_MAX_TOKENS,
            cost: None,
        }
    }
}

impl From<&crate::entity::ai_provider_model::Model> for CatalogModel {
    fn from(model: &crate::entity::ai_provider_model::Model) -> Self {
        Self {
            id: model.model_id.clone(),
            kind: ModelKind::from(model.model_type.as_str()),
            reasoning: model.reasoning,
            vision: model.vision,
            context_window: model.context_window as u32,
            max_tokens: model.max_tokens as u32,
            cost: model.cost_input.map(|input| ModelCost {
                input,
                output: model.cost_output.unwrap_or(input),
                cache_read: model.cost_cache_read.unwrap_or(input),
                cache_write: model.cost_cache_write.unwrap_or(input),
            }),
        }
    }
}

/// Prices in USD per million tokens, the unit pi counts in.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelCost {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

/// pi knows these providers itself: address, dialect and key variable.
const BUILTIN: [&str; 6] = [
    "openai",
    "anthropic",
    "google",
    "mistral",
    "openrouter",
    "deepseek",
];

/// The kinds the panel may send. `deepinfra` and `custom` are OpenAI-compatible hosts that
/// pi's catalog does not have: the service describes them in `models.json`.
const KINDS: [&str; 8] = [
    "openai",
    "anthropic",
    "google",
    "mistral",
    "openrouter",
    "deepseek",
    "deepinfra",
    "custom",
];

/// The dialects the service itself speaks for a one-shot completion (D11). `anthropic` and
/// `google` are pi's own dialects and are not translated here yet.
pub fn speaks_openai(kind: &str) -> bool {
    matches!(
        kind,
        "openai" | "deepseek" | "mistral" | "openrouter" | "deepinfra" | "custom"
    )
}

/// The thinking efforts a role may ask pi for.
pub const EFFORTS: [&str; 5] = ["off", "low", "medium", "high", "max"];

/// A name longer than this is a paste, not a name.
const NAME_LIMIT: usize = 120;

/// Enough models for a whole catalog — providers like OpenRouter list hundreds — and few enough
/// for a mistake.
const MODEL_LIMIT: usize = 500;

pub fn is_known(kind: &str) -> bool {
    KINDS.contains(&kind)
}

pub fn is_builtin(kind: &str) -> bool {
    BUILTIN.contains(&kind)
}

/// The provider id inside the container: pi's own name for a built-in one, the slug for
/// a provider the service describes in `models.json`.
pub fn pi_id<'a>(kind: &'a str, slug: &'a str) -> &'a str {
    if is_builtin(kind) { kind } else { slug }
}

/// The variable pi reads the key from. A described provider gets a variable of its own: more
/// than one of them may be connected, each with its own key.
pub fn key_env(kind: &str, slug: &str) -> String {
    match kind {
        "openai" => "OPENAI_API_KEY".to_owned(),
        "anthropic" => "ANTHROPIC_API_KEY".to_owned(),
        "google" => "GEMINI_API_KEY".to_owned(),
        "mistral" => "MISTRAL_API_KEY".to_owned(),
        "openrouter" => "OPENROUTER_API_KEY".to_owned(),
        "deepseek" => "DEEPSEEK_API_KEY".to_owned(),
        _ => format!("ICARUS_PROVIDER_{}_KEY", slug.to_ascii_uppercase()),
    }
}

/// Whether the panel may ask for this thinking effort.
pub fn is_effort(effort: &str) -> bool {
    EFFORTS.contains(&effort)
}

/// The API address must be absolute: without a host the provider is useless.
pub fn valid_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    rest.is_some_and(|rest| {
        rest.split('/')
            .next()
            .is_some_and(|host| host.contains('.'))
    })
}

/// `https://api.openai.com/v1` → `apiopenaicomv1`, once and forever: the slug is the address
/// everything else uses, so it must not follow a URL change.
pub fn slug(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let slug: String = rest
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .take(64)
        .collect();
    (!slug.is_empty()).then_some(slug)
}

/// The display name, trimmed and short enough for the panel.
pub fn clean_name(name: &str) -> Option<String> {
    let name: String = name.trim().chars().take(NAME_LIMIT).collect();
    (!name.is_empty()).then_some(name)
}

/// Model ids: trimmed, without empties and duplicates, order kept.
pub fn clean_models(models: &[String]) -> Vec<String> {
    let mut clean: Vec<String> = Vec::new();
    for model in models {
        let model = model.trim();
        if model.is_empty() || clean.iter().any(|known| known == model) {
            continue;
        }
        clean.push(model.to_owned());
        if clean.len() == MODEL_LIMIT {
            break;
        }
    }
    clean
}

/// Where a provider lists its models: the dialects put the list in different places.
pub fn models_url(kind: &str, url: &str) -> String {
    let base = url.trim().trim_end_matches('/');
    match kind {
        "anthropic" => format!("{}/v1/models", base.strip_suffix("/v1").unwrap_or(base)),
        "google" => format!("{base}/v1beta/models"),
        _ => format!("{base}/models"),
    }
}

/// The headers that carry the key, in the dialect of the provider.
pub fn key_headers(kind: &str, key: &str) -> Vec<(&'static str, String)> {
    match kind {
        "anthropic" => vec![
            ("x-api-key", key.to_owned()),
            ("anthropic-version", "2023-06-01".to_owned()),
        ],
        "google" => vec![("x-goog-api-key", key.to_owned())],
        _ => vec![("authorization", format!("Bearer {key}"))],
    }
}

/// pi asks a provider for at most this much output; some catalogs report the context window
/// as `max_tokens`, and a request above this ceiling is pointless.
const MAX_OUTPUT_TOKENS: u32 = 65_536;

/// The models of a `/models` answer with what the provider says about each: OpenAI's `data[]`
/// or Google's `models[]`. DeepInfra and its kin describe capabilities in `metadata`; a host
/// that lists bare ids leaves the cautious defaults.
pub fn catalog(body: &str) -> Vec<CatalogModel> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let entries = value
        .get("data")
        .or_else(|| value.get("models"))
        .and_then(serde_json::Value::as_array);
    let mut models: Vec<CatalogModel> = entries
        .into_iter()
        .flatten()
        .filter_map(catalog_model)
        .collect();
    let mut seen = std::collections::HashSet::new();
    models.retain(|model| seen.insert(model.id.clone()));
    models.truncate(MODEL_LIMIT);
    models
}

/// One catalog entry: the id, plus the capabilities and the price when the provider lists them.
fn catalog_model(entry: &serde_json::Value) -> Option<CatalogModel> {
    let id = entry
        .get("id")
        .or_else(|| entry.get("name"))
        .and_then(serde_json::Value::as_str)?;
    let id = id.strip_prefix("models/").unwrap_or(id).trim();
    if id.is_empty() {
        return None;
    }
    // DeepInfra nests the description under `metadata`; OpenAI lists only the id.
    let details = entry
        .get("metadata")
        .filter(|details| details.is_object())
        .unwrap_or(entry);
    let tags: Vec<&str> = details
        .get("tags")
        .and_then(serde_json::Value::as_array)
        .map(|tags| tags.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();
    let context = number(details, "context_length").or_else(|| number(details, "context_window"));
    let max = number(details, "max_tokens");
    Some(CatalogModel {
        id: id.to_owned(),
        kind: model_kind(id, entry, &tags),
        reasoning: tags.contains(&"reasoning"),
        vision: tags.iter().any(|tag| *tag == "vision" || *tag == "vlm"),
        context_window: context.unwrap_or(DEFAULT_CONTEXT_WINDOW),
        max_tokens: max.unwrap_or(DEFAULT_MAX_TOKENS).min(MAX_OUTPUT_TOKENS),
        cost: details.get("pricing").and_then(cost),
    })
}

/// What the provider says the model is for. Tags, generation methods and endpoints are the
/// provider's own words; only a catalog that lists bare ids falls back to the id itself.
fn model_kind(id: &str, entry: &serde_json::Value, tags: &[&str]) -> ModelKind {
    let from_tags = [
        ("embed", ModelKind::Embedding),
        ("image-gen", ModelKind::Image),
        ("video-gen", ModelKind::Video),
        ("tts", ModelKind::Speech),
        ("stt", ModelKind::Transcription),
        ("chat", ModelKind::Chat),
    ];
    if let Some((_, kind)) = from_tags.iter().find(|(tag, _)| tags.contains(tag)) {
        return *kind;
    }
    if let Some(methods) = strings(entry, "supportedGenerationMethods") {
        if methods.contains(&"embedContent") {
            return ModelKind::Embedding;
        }
        if methods.contains(&"generateContent") || methods.contains(&"generateMessage") {
            return ModelKind::Chat;
        }
        if methods.contains(&"predict") {
            return ModelKind::Image;
        }
        return ModelKind::Other;
    }
    if let Some(endpoints) = strings(entry, "endpoints") {
        let serves = |suffix: &str| endpoints.iter().any(|endpoint| endpoint.ends_with(suffix));
        if serves("/chat/completions") || serves("/responses") || serves("/messages") {
            return ModelKind::Chat;
        }
        if serves("/images") {
            return ModelKind::Image;
        }
        if serves("/videos") {
            return ModelKind::Video;
        }
        if serves("/embeddings") {
            return ModelKind::Embedding;
        }
        if serves("/audio/speech") {
            return ModelKind::Speech;
        }
        if serves("/audio/transcriptions") {
            return ModelKind::Transcription;
        }
        return ModelKind::Other;
    }
    if let Some(outputs) = entry
        .get("architecture")
        .and_then(|architecture| architecture.get("output_modalities"))
        .and_then(serde_json::Value::as_array)
    {
        let outputs: Vec<&str> = outputs
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        if outputs.contains(&"video") {
            return ModelKind::Video;
        }
        if outputs.contains(&"audio") {
            return ModelKind::Speech;
        }
        if outputs.contains(&"image") && !outputs.contains(&"text") {
            return ModelKind::Image;
        }
        if outputs.contains(&"text") {
            return ModelKind::Chat;
        }
        return ModelKind::Other;
    }
    kind_from_id(id)
}

fn strings<'a>(entry: &'a serde_json::Value, field: &str) -> Option<Vec<&'a str>> {
    entry
        .get(field)
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect()
        })
}

/// The few names that cannot be chat models. Anything else is chat: hiding a working model
/// behind a guess is worse than listing a broken one.
fn kind_from_id(id: &str) -> ModelKind {
    let id = id.to_ascii_lowercase();
    let has = |needle: &str| id.contains(needle);
    if has("embedding") || has("embed-") || has("-embed") {
        return ModelKind::Embedding;
    }
    if has("rerank") || has("moderation") {
        return ModelKind::Other;
    }
    if has("whisper") || has("transcrib") || has("speech-to-text") || has("-stt") || has("asr-") {
        return ModelKind::Transcription;
    }
    if has("tts") || has("text-to-speech") {
        return ModelKind::Speech;
    }
    if has("dall-e")
        || has("gpt-image")
        || has("flux")
        || has("stable-diffusion")
        || has("sdxl")
        || has("imagen")
        || has("seedream")
        || has("nano-banana")
        || has("image-gen")
        || id.ends_with("-image")
    {
        return ModelKind::Image;
    }
    if has("sora") || has("veo-") || has("video-gen") {
        return ModelKind::Video;
    }
    ModelKind::Chat
}

fn number(details: &serde_json::Value, field: &str) -> Option<u32> {
    details
        .get(field)
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
}

/// Prices in USD per million tokens, the unit pi counts in. DeepInfra has no cache-write
/// price: a write is billed as plain input.
fn cost(pricing: &serde_json::Value) -> Option<ModelCost> {
    // DeepInfra prices a million tokens by operation.
    if let Some(input) = pricing
        .get("input_tokens")
        .and_then(serde_json::Value::as_f64)
    {
        return Some(ModelCost {
            input,
            output: pricing
                .get("output_tokens")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(input),
            cache_read: pricing
                .get("cache_read_tokens")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(input),
            cache_write: input,
        });
    }
    // OpenRouter prices a single token under `prompt` and `completion`.
    let input = per_million(pricing.get("prompt")?)?;
    let output = pricing
        .get("completion")
        .and_then(per_million)
        .unwrap_or(input);
    Some(ModelCost {
        input,
        output,
        cache_read: input,
        cache_write: input,
    })
}

/// A per-token price as USD per million tokens, the unit pi counts in.
fn per_million(value: &serde_json::Value) -> Option<f64> {
    let per_token = match value {
        serde_json::Value::String(text) => text.parse().ok()?,
        value => value.as_f64()?,
    };
    (per_token >= 0.0).then_some(per_token * 1_000_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slug_is_the_url_without_punctuation() {
        assert_eq!(
            slug("https://api.openai.com/v1").as_deref(),
            Some("apiopenaicomv1")
        );
        assert_eq!(
            slug("http://127.0.0.1:8080/v1").as_deref(),
            Some("1270018080v1")
        );
        assert_eq!(
            slug("https://api.deepinfra.com/v1/openai").as_deref(),
            Some("apideepinfracomv1openai")
        );
    }

    #[test]
    fn the_url_needs_a_host() {
        assert!(valid_url("https://api.openai.com/v1"));
        assert!(valid_url("http://example.com"));
        assert!(!valid_url("api.openai.com"));
        assert!(!valid_url("https:///v1"));
        assert!(!valid_url("https://localhost:8080"));
    }

    #[test]
    fn models_are_trimmed_and_deduplicated() {
        let models = [
            " gpt-4o ".to_owned(),
            "".to_owned(),
            "gpt-4o".to_owned(),
            "o3".to_owned(),
        ];
        assert_eq!(clean_models(&models), vec!["gpt-4o", "o3"]);
    }

    #[test]
    fn the_model_list_sits_where_the_dialect_puts_it() {
        assert_eq!(
            models_url("openai", "https://api.openai.com/v1"),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            models_url("openai", "https://api.openai.com/v1/"),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            models_url("anthropic", "https://api.anthropic.com"),
            "https://api.anthropic.com/v1/models"
        );
        assert_eq!(
            models_url("anthropic", "https://api.anthropic.com/v1"),
            "https://api.anthropic.com/v1/models"
        );
        assert_eq!(
            models_url("google", "https://generativelanguage.googleapis.com"),
            "https://generativelanguage.googleapis.com/v1beta/models"
        );
    }

    #[test]
    fn each_dialect_carries_the_key_its_own_way() {
        let openai = key_headers("openai", "sk-one");
        assert_eq!(openai, vec![("authorization", "Bearer sk-one".to_owned())]);
        let anthropic = key_headers("anthropic", "sk-ant");
        assert_eq!(anthropic[0], ("x-api-key", "sk-ant".to_owned()));
        let google = key_headers("google", "AIza");
        assert_eq!(google, vec![("x-goog-api-key", "AIza".to_owned())]);
    }

    #[test]
    fn the_catalog_carries_what_the_provider_says() {
        let openai = r#"{"object":"list","data":[{"id":"gpt-4o"},{"id":"o3"}]}"#;
        let models = catalog(openai);
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, vec!["gpt-4o", "o3"]);
        assert!(!models[0].reasoning, "a bare id claims no thinking");

        let deepinfra = r#"{"data":[{"id":"deepseek-ai/DeepSeek-V4.1-Flash-1017","metadata":{
            "context_length":1048576,"max_tokens":1048576,
            "pricing":{"input_tokens":0.2,"output_tokens":0.6,"cache_read_tokens":0.006},
            "tags":["chat","vlm","vision","prompt_cache","reasoning"]}}]}"#;
        let model = &catalog(deepinfra)[0];
        assert!(model.reasoning);
        assert!(model.vision);
        assert_eq!(model.context_window, 1_048_576);
        assert_eq!(model.max_tokens, MAX_OUTPUT_TOKENS);
        let cost = model.cost.as_ref().unwrap();
        assert_eq!(cost.output, 0.6);
        assert_eq!(cost.cache_read, 0.006);

        let google = r#"{"models":[{"name":"models/gemini-2.5-pro"}]}"#;
        assert_eq!(catalog(google)[0].id, "gemini-2.5-pro");
        assert!(catalog("not json").is_empty());
        assert!(catalog(r#"{"error":{"message":"no"}}"#).is_empty());
    }

    #[test]
    fn a_catalog_says_what_each_model_is_for() {
        let deepinfra = r#"{"data":[
            {"id":"chat-model","metadata":{"tags":["chat"]}},
            {"id":"embed-model","metadata":{"tags":["embed"]}},
            {"id":"paint-model","metadata":{"tags":["image-gen"]}},
            {"id":"movie-model","metadata":{"tags":["video-gen"]}},
            {"id":"say-model","metadata":{"tags":["tts"]}},
            {"id":"hear-model","metadata":{"tags":["stt"]}}
        ]}"#;
        let kinds: Vec<&str> = catalog(deepinfra)
            .iter()
            .map(|model| model.kind.as_str())
            .collect();
        assert_eq!(
            kinds,
            [
                "chat",
                "embedding",
                "image",
                "video",
                "speech",
                "transcription"
            ]
        );

        let google = r#"{"models":[
            {"name":"models/gemini-3-pro","supportedGenerationMethods":["generateContent"]},
            {"name":"models/text-embedding-004","supportedGenerationMethods":["embedContent"]},
            {"name":"models/imagen-4","supportedGenerationMethods":["predict"]}
        ]}"#;
        let kinds: Vec<&str> = catalog(google)
            .iter()
            .map(|model| model.kind.as_str())
            .collect();
        assert_eq!(kinds, ["chat", "embedding", "image"]);

        let openrouter = r#"{"data":[
            {"id":"a/chat","endpoints":["/api/v1/chat/completions"]},
            {"id":"a/image","endpoints":["/api/v1/images"]},
            {"id":"a/voice","endpoints":["/api/v1/audio/speech"]},
            {"id":"a/video","endpoints":["/api/v1/videos"]}
        ]}"#;
        let kinds: Vec<&str> = catalog(openrouter)
            .iter()
            .map(|model| model.kind.as_str())
            .collect();
        assert_eq!(kinds, ["chat", "image", "speech", "video"]);
    }

    #[test]
    fn a_bare_id_only_hides_what_cannot_be_chat() {
        let body = r#"{"data":[
            {"id":"text-embedding-3-large"},
            {"id":"whisper-1"},
            {"id":"tts-1"},
            {"id":"dall-e-3"},
            {"id":"gpt-4o"},
            {"id":"mistral-embed"}
        ]}"#;
        let kinds: Vec<&str> = catalog(body)
            .iter()
            .map(|model| model.kind.as_str())
            .collect();
        assert_eq!(
            kinds,
            [
                "embedding",
                "transcription",
                "speech",
                "image",
                "chat",
                "embedding"
            ]
        );
    }

    #[test]
    fn a_price_is_in_usd_per_million_tokens() {
        let body = r#"{"data":[
            {"id":"priced","pricing":{"prompt":"0.0000002","completion":"0.0000025"}},
            {"id":"free","pricing":{"prompt":"0","completion":"0"}},
            {"id":"unpriced"}
        ]}"#;
        let parsed = catalog(body);
        let priced = parsed[0].cost.as_ref().unwrap();
        assert!((priced.input - 0.2).abs() < 1e-9);
        assert!((priced.output - 2.5).abs() < 1e-9);
        let free = parsed[1].cost.as_ref().unwrap();
        assert_eq!(free.input, 0.0);
        assert_eq!(free.output, 0.0);
        assert!(parsed[2].cost.is_none());
    }

    #[test]
    fn builtin_providers_keep_pis_names() {
        assert_eq!(pi_id("openai", "apiopenaicomv1"), "openai");
        assert_eq!(pi_id("custom", "apiexamplecomv1"), "apiexamplecomv1");
        assert_eq!(key_env("openai", "apiopenaicomv1"), "OPENAI_API_KEY");
        assert_eq!(
            key_env("custom", "apiexamplecomv1"),
            "ICARUS_PROVIDER_APIEXAMPLECOMV1_KEY"
        );
    }
}
