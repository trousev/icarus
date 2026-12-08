//! То, без чего инсталляция не начнётся (спека §13). Всё остальное живёт в панели.

use std::{env, path::Path, path::PathBuf};

use anyhow::Context;
use serde::Deserialize;

/// Версия pi из `pi.version`: тот же тег у образа `icarus-pi:<версия>`.
const PI_VERSION: &str = include_str!("../../../pi.version");

/// Провайдер по умолчанию — DeepInfra, как в старом Икаре.
pub const DEFAULT_PI_PROVIDER: &str = "deepinfra";
pub const DEFAULT_PI_MODEL: &str = "deepseek-ai/DeepSeek-V4.1-Flash";
pub const DEFAULT_PI_API_KEY_ENV: &str = "DEEPINFRA_API_KEY";

/// Заголовок, которым SSO-прокси называет вошедшего (Authelia/nginx — `Remote-User`).
pub const DEFAULT_PANEL_USER_HEADER: &str = "Remote-User";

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
    /// Заголовок, которым SSO-прокси называет вошедшего в панель.
    pub panel_user_header: String,
    /// Кого считать вошедшим, если заголовка нет. Только для локального запуска без прокси.
    pub panel_dev_user: Option<String>,
}

/// Часть `config.yaml`, которая нужна сервису сейчас. Остальное появится вместе с панелью.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct FileConfig {
    panel: PanelConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct PanelConfig {
    user_header: Option<String>,
    dev_user: Option<String>,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let file = load_file()?;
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
            panel_user_header: file
                .panel
                .user_header
                .map(|header| header.trim().to_owned())
                .filter(|header| !header.is_empty())
                .unwrap_or_else(|| DEFAULT_PANEL_USER_HEADER.to_owned()),
            panel_dev_user: file
                .panel
                .dev_user
                .map(|user| user.trim().to_owned())
                .filter(|user| !user.is_empty()),
        })
    }
}

/// `ICARUS_CONFIG`, иначе `config.yaml` рядом с запуском. Без файла сервис живёт на env.
fn load_file() -> anyhow::Result<FileConfig> {
    let configured = env::var("ICARUS_CONFIG")
        .ok()
        .filter(|path| !path.trim().is_empty());
    let path = configured
        .clone()
        .unwrap_or_else(|| "config.yaml".to_owned());
    if !Path::new(&path).exists() {
        if configured.is_some() {
            anyhow::bail!("ICARUS_CONFIG указывает на несуществующий файл: {path}");
        }
        return Ok(FileConfig::default());
    }
    let raw = std::fs::read_to_string(&path).with_context(|| format!("чтение {path}"))?;
    if raw.trim().is_empty() {
        return Ok(FileConfig::default());
    }
    serde_yaml::from_str(&raw).with_context(|| format!("разбор {path}"))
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

    #[test]
    fn panel_is_read_from_yaml() {
        let file: FileConfig =
            serde_yaml::from_str("panel:\n  userHeader: X-Forwarded-User\n  devUser: probe\n")
                .unwrap();
        assert_eq!(file.panel.user_header.as_deref(), Some("X-Forwarded-User"));
        assert_eq!(file.panel.dev_user.as_deref(), Some("probe"));
    }

    #[test]
    fn missing_panel_keeps_defaults() {
        let file: FileConfig = serde_yaml::from_str("host: 0.0.0.0\n").unwrap();
        assert!(file.panel.user_header.is_none());
        assert!(file.panel.dev_user.is_none());
    }
}
