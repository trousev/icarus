//! Provider vocabulary: the kinds the panel may send, the slug derived from the API URL, and
//! what pi needs to reach a provider — its id, the variable that carries the key and, for a
//! provider pi does not know, the `models.json` description.

use icarus_core::ProviderModel;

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

/// The models of a `/models` answer: OpenAI's `data[].id` or Google's `models[].name`, each with
/// the price when the provider lists one.
pub fn models(body: &str) -> Vec<ProviderModel> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let entries = value
        .get("data")
        .or_else(|| value.get("models"))
        .and_then(serde_json::Value::as_array);
    let mut models: Vec<ProviderModel> = Vec::new();
    for entry in entries.into_iter().flatten() {
        let Some(id) = entry
            .get("id")
            .or_else(|| entry.get("name"))
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        let id = id.strip_prefix("models/").unwrap_or(id).trim();
        if id.is_empty() || models.iter().any(|known| known.id == id) {
            continue;
        }
        models.push(ProviderModel {
            id: id.to_owned(),
            input: price(entry, "prompt"),
            output: price(entry, "completion"),
        });
        if models.len() == MODEL_LIMIT {
            break;
        }
    }
    models
}

/// The price of one model in USD per million tokens. OpenRouter is the provider that lists it, per
/// token under `pricing.prompt` and `pricing.completion`; a host that says nothing leaves both
/// `None`.
fn price(entry: &serde_json::Value, key: &str) -> Option<f64> {
    let value = entry.get("pricing")?.get(key)?;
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

    fn ids(models: Vec<ProviderModel>) -> Vec<String> {
        models.into_iter().map(|model| model.id).collect()
    }

    #[test]
    fn the_models_come_from_either_shape() {
        let openai = r#"{"object":"list","data":[{"id":"gpt-4o"},{"id":"o3"},{"id":"gpt-4o"}]}"#;
        assert_eq!(ids(models(openai)), vec!["gpt-4o", "o3"]);
        let google =
            r#"{"models":[{"name":"models/gemini-2.5-pro"},{"name":"models/gemini-2.5-flash"}]}"#;
        assert_eq!(
            ids(models(google)),
            vec!["gemini-2.5-pro", "gemini-2.5-flash"]
        );
        assert!(models("not json").is_empty());
        assert!(models(r#"{"error":{"message":"no"}}"#).is_empty());
    }

    #[test]
    fn a_price_is_in_usd_per_million_tokens() {
        let body = r#"{"data":[
            {"id":"priced","pricing":{"prompt":"0.0000002","completion":"0.0000025"}},
            {"id":"free","pricing":{"prompt":"0","completion":"0"}},
            {"id":"unpriced"}
        ]}"#;
        let parsed = models(body);
        assert!((parsed[0].input.unwrap() - 0.2).abs() < 1e-9);
        assert!((parsed[0].output.unwrap() - 2.5).abs() < 1e-9);
        assert_eq!(parsed[1].input, Some(0.0));
        assert_eq!(parsed[2].input, None);
        assert_eq!(parsed[2].output, None);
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
