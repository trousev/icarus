//! То, без чего инсталляция не начнётся (спека §13). Всё остальное живёт в панели.

use std::{env, path::PathBuf};

#[derive(Debug, Clone)]
pub struct Config {
    /// Строка подключения к PostgreSQL.
    pub database_url: String,
    /// Где слушать HTTP. Порт по умолчанию — из `compose.yaml`.
    pub addr: String,
    /// Данные инсталляции: сессии pi, рабочие каталоги чатов, снапшоты истории.
    pub data_dir: PathBuf,
    /// Бинарник pi. Ставится `./script/pi` в `target/pi`.
    pub pi: PathBuf,
    /// Расширение, которое пишет снапшот истории.
    pub pi_extension: PathBuf,
    pub pi_provider: String,
    pub pi_model: String,
    pub pi_thinking: String,
    /// Если задан — `/v1` требует `Authorization: Bearer <ключ>`.
    pub api_key: Option<String>,
    /// Дополнительные переменные окружения процесса pi: тесты кладут сюда `FAKE_PI_LOG`.
    pub pi_env: Vec<(String, String)>,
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
            pi: env::var("ICARUS_PI")
                .unwrap_or_else(|_| "pi".to_owned())
                .into(),
            pi_extension: env::var("ICARUS_PI_EXTENSION")
                .unwrap_or_else(|_| "extensions/icarus-history.ts".to_owned())
                .into(),
            pi_provider: env::var("ICARUS_PI_PROVIDER").unwrap_or_else(|_| "deepseek".to_owned()),
            pi_model: env::var("ICARUS_PI_MODEL").unwrap_or_else(|_| "deepseek-flash".to_owned()),
            pi_thinking: env::var("ICARUS_PI_THINKING").unwrap_or_else(|_| "off".to_owned()),
            api_key: env::var("ICARUS_API_KEY")
                .ok()
                .filter(|key| !key.is_empty()),
            pi_env: Vec::new(),
        })
    }
}
