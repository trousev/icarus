//! Икар: сервис.
//!
//! Библиотека, а не только бинарник: десктопное приложение (Tauri) поднимает этот же сервер
//! в своём процессе и открывает окно на `127.0.0.1`.

pub mod config;
pub mod db;
pub mod http;

/// Всё, что нужно серверу, чтобы жить: настройки и база.
pub struct App {
    pub config: config::Config,
    pub pool: sqlx::PgPool,
}

impl App {
    pub async fn new(config: config::Config) -> anyhow::Result<Self> {
        let pool = db::connect(&config.database_url)
            .await
            .map_err(|error| error.context("подключение к PostgreSQL"))?;
        Ok(Self { config, pool })
    }

    pub async fn serve(self) -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind(&self.config.addr).await?;
        tracing::info!(addr = %self.config.addr, "Икар слушает");
        let router = http::router(http::AppState { pool: self.pool });
        axum::serve(listener, router).await?;
        Ok(())
    }
}
