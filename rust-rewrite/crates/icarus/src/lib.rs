//! Икар: сервис.
//!
//! Библиотека, а не только бинарник: десктопное приложение (Tauri) поднимает этот же сервер
//! в своём процессе и открывает окно на `127.0.0.1`.

use std::sync::Arc;

use sea_orm::DatabaseConnection;

pub mod chat_api;
pub mod config;
pub mod container;
pub mod db;
pub mod entity;
pub mod http;
pub mod migration;
pub mod openai;
pub mod pi;
pub mod repo;

/// Всё, что нужно серверу, чтобы жить: настройки и база.
pub struct App {
    pub config: config::Config,
    pub db: DatabaseConnection,
}

impl App {
    pub async fn new(config: config::Config) -> anyhow::Result<Self> {
        let db = db::connect(&config.database_url)
            .await
            .map_err(|error| error.context("подключение к PostgreSQL"))?;
        Ok(Self { config, db })
    }

    pub async fn serve(self) -> anyhow::Result<()> {
        if let Some(user) = &self.config.panel_dev_user {
            tracing::warn!(
                user = %user,
                "panel.devUser задан: панель открывается без SSO; в проде так нельзя"
            );
        }
        let listener = tokio::net::TcpListener::bind(&self.config.addr).await?;
        tracing::info!(addr = %self.config.addr, "Икар слушает");

        let pi = Arc::new(pi::Pi::new(
            &self.config,
            Arc::new(container::DockerRuntime),
        ));
        // После падения сервиса контейнеры pi остаются жить: убираем их, а строки в базе
        // закрываем, чтобы watchdog не считал их работающими.
        if let Err(error) = pi.cleanup_stale(&self.db).await {
            tracing::error!(error = %error, "уборка pi-контейнеров: docker недоступен?");
        }
        pi::spawn_watchdog(pi.clone(), self.db.clone());

        let router = http::router(http::AppState {
            db: self.db,
            config: self.config,
            pi,
        });
        axum::serve(listener, router).await?;
        Ok(())
    }
}
