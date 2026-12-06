//! То, без чего инсталляция не начнётся (спека §13). Всё остальное живёт в панели.

use std::{env, path::PathBuf};

/// Версия pi из `pi.version`: тот же тег у образа `icarus-pi:<версия>`.
const PI_VERSION: &str = include_str!("../../../pi.version");

/// Провайдер по умолчанию — DeepInfra, как в старом Икаре.
pub const DEFAULT_PI_PROVIDER: &str = "deepinfra";
pub const DEFAULT_PI_MODEL: &str = "deepseek-ai/DeepSeek-V4.1-Flash";
pub const DEFAULT_PI_API_KEY_ENV: &str = "DEEPINFRA_API_KEY";

/// Переменная с ключом для встроенных провайдеров pi. Для неизвестного/кастомного
/// провайдера остаётся `DEEPINFRA_API_KEY`; имя можно переопределить `ICARUS_PI_API_KEY_ENV`.
pub fn default_api_key_env(provider: &str) -> &'static str {
    match provider {
        "deepseek" => "DEEPSEEK_API_KEY",
        "openai" => "OPENAI_API_KEY",
        "anthropic" => "ANTHROPIC_API_KEY",
        "google" => "GEMINI_API_KEY",
        "openrouter" => "OPENROUTER_API_KEY",
        "groq" => "GROQ_API_KEY",
        _ => DEFAULT_PI_API_KEY_ENV,
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    /// Строка подключения к PostgreSQL.
    pub database_url: String,
    /// Где слушать HTTP. Порт по умолчанию — из `compose.yaml`.
    pub addr: String,
    /// Данные инсталляции: сессии pi, рабочие каталоги чатов, снапшоты истории.
    pub data_dir: PathBuf,
    /// Образ pi. Собирается `./script/pi-image`, тег — `icarus-pi:<pi.version>`.
    pub pi_image: String,
    pub pi_provider: String,
    pub pi_model: String,
    pub pi_thinking: String,
    /// Ключ провайдера: уходит в контейнер как `pi_api_key_env`. Не логируется.
    pub pi_api_key: Option<String>,
    /// Имя переменной окружения, в которую кладётся ключ (по умолчанию `DEEPINFRA_API_KEY`).
    pub pi_api_key_env: String,
    /// Если задан — `/v1` требует `Authorization: Bearer <ключ>`.
    pub api_key: Option<String>,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let database_url = env::var("DATABASE_URL")
            .map_err(|_| anyhow::anyhow!("DATABASE_URL не задан: см. compose.yaml"))?;
        let pi_provider =
            env::var("ICARUS_PI_PROVIDER").unwrap_or_else(|_| DEFAULT_PI_PROVIDER.to_owned());
        let pi_api_key_env = env::var("ICARUS_PI_API_KEY_ENV")
            .unwrap_or_else(|_| default_api_key_env(&pi_provider).to_owned());
        // ICARUS_PI_API_KEY — общий override; иначе берём ключ из переменной провайдера
        // (DEEPINFRA_API_KEY по умолчанию), чтобы не заставлять дублировать экспорт.
        let pi_api_key = env::var("ICARUS_PI_API_KEY")
            .ok()
            .filter(|key| !key.is_empty())
            .or_else(|| env::var(&pi_api_key_env).ok().filter(|key| !key.is_empty()));
        Ok(Self {
            database_url,
            addr: env::var("ICARUS_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_owned()),
            data_dir: env::var("ICARUS_DATA_DIR")
                .unwrap_or_else(|_| "./data".to_owned())
                .into(),
            pi_image: env::var("ICARUS_PI_IMAGE")
                .unwrap_or_else(|_| format!("icarus-pi:{}", PI_VERSION.trim())),
            pi_provider,
            pi_model: env::var("ICARUS_PI_MODEL").unwrap_or_else(|_| DEFAULT_PI_MODEL.to_owned()),
            pi_thinking: env::var("ICARUS_PI_THINKING").unwrap_or_else(|_| "off".to_owned()),
            pi_api_key,
            pi_api_key_env,
            api_key: env::var("ICARUS_API_KEY")
                .ok()
                .filter(|key| !key.is_empty()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_env_follows_provider() {
        assert_eq!(default_api_key_env("deepinfra"), "DEEPINFRA_API_KEY");
        assert_eq!(default_api_key_env("deepseek"), "DEEPSEEK_API_KEY");
        assert_eq!(default_api_key_env("openai"), "OPENAI_API_KEY");
    }
}
