//! Provider vocabulary: the kinds the panel may send, the slug derived from the API URL, and
//! what pi needs to reach a provider — its id, the variable that carries the key and, for a
//! provider pi does not know, the `models.json` description.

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

/// The variable that carries the key of a provider the service describes itself.
pub const CUSTOM_KEY_ENV: &str = "ICARUS_PROVIDER_KEY";

/// A name longer than this is a paste, not a name.
const NAME_LIMIT: usize = 120;

/// Enough models for a real catalog and too few for a mistake.
const MODEL_LIMIT: usize = 50;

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

/// The variable pi reads the key from.
pub fn key_env(kind: &str) -> &'static str {
    match kind {
        "openai" => "OPENAI_API_KEY",
        "anthropic" => "ANTHROPIC_API_KEY",
        "google" => "GEMINI_API_KEY",
        "mistral" => "MISTRAL_API_KEY",
        "openrouter" => "OPENROUTER_API_KEY",
        "deepseek" => "DEEPSEEK_API_KEY",
        _ => CUSTOM_KEY_ENV,
    }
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
    fn builtin_providers_keep_pis_names() {
        assert_eq!(pi_id("openai", "apiopenaicomv1"), "openai");
        assert_eq!(pi_id("custom", "apiexamplecomv1"), "apiexamplecomv1");
        assert_eq!(key_env("openai"), "OPENAI_API_KEY");
        assert_eq!(key_env("custom"), CUSTOM_KEY_ENV);
    }
}
