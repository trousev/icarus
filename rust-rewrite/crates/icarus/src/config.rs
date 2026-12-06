//! То, без чего инсталляция не начнётся (спека §13). Всё остальное живёт в панели.

use std::{env, path::PathBuf};

/// Версия pi из `pi.version`: тот же тег у образа `icarus-pi:<версия>`.
const PI_VERSION: &str = include_str!("../../../pi.version");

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
    /// Имя переменной окружения, в которую кладётся ключ (например, `DEEPSEEK_API_KEY`).
    pub pi_api_key_env: String,
    /// Если задан — `/v1` требует `Authorization: Bearer <ключ>`.
    pub api_key: Option<String>,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let database_url = env::var("DATABASE_URL")
            .map_err(|_| anyhow::anyhow!("DATABASE_URL не задан: см. compose.yaml"))?;
        Ok(Self {
            database_url,
            addr: env::var("ICARUS_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_owned()),
            data_dir: env::var("ICARUS_DATA_DIR")
                .unwrap_or_else(|_| "./data".to_owned())
                .into(),
            pi_image: env::var("ICARUS_PI_IMAGE")
                .unwrap_or_else(|_| format!("icarus-pi:{}", PI_VERSION.trim())),
            pi_provider: env::var("ICARUS_PI_PROVIDER").unwrap_or_else(|_| "deepseek".to_owned()),
            pi_model: env::var("ICARUS_PI_MODEL").unwrap_or_else(|_| "deepseek-flash".to_owned()),
            pi_thinking: env::var("ICARUS_PI_THINKING").unwrap_or_else(|_| "off".to_owned()),
            pi_api_key: env::var("ICARUS_PI_API_KEY")
                .ok()
                .filter(|key| !key.is_empty()),
            pi_api_key_env: env::var("ICARUS_PI_API_KEY_ENV")
                .unwrap_or_else(|_| "DEEPSEEK_API_KEY".to_owned()),
            api_key: env::var("ICARUS_API_KEY")
                .ok()
                .filter(|key| !key.is_empty()),
        })
    }
}
