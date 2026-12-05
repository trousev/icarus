//! То, без чего инсталляция не начнётся (спека §13). Всё остальное живёт в панели.

use std::env;

#[derive(Debug, Clone)]
pub struct Config {
    /// Строка подключения к PostgreSQL.
    pub database_url: String,
    /// Где слушать HTTP. Порт по умолчанию — из `compose.yaml`.
    pub addr: String,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let database_url = env::var("DATABASE_URL")
            .map_err(|_| anyhow::anyhow!("DATABASE_URL не задан: см. compose.yaml"))?;
        let addr = env::var("ICARUS_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_owned());
        Ok(Self { database_url, addr })
    }
}
