//! Icarus: the service.
//!
//! A library, not only a binary: the desktop app (Tauri) starts this same server
//! in its own process and opens a window on `127.0.0.1`.

use std::sync::Arc;

use sea_orm::DatabaseConnection;

pub mod access;
pub mod admin_api;
pub mod api_error;
pub mod chat_api;
pub mod config;
pub mod container;
pub mod db;
pub mod entity;
pub mod http;
pub mod impersonation;
pub mod migration;
pub mod openai;
pub mod pi;
pub mod profile_api;
pub mod repo;

/// Everything the server needs to live: settings and the database.
pub struct App {
    pub config: config::Config,
    pub db: DatabaseConnection,
}

impl App {
    pub async fn new(config: config::Config) -> anyhow::Result<Self> {
        let db = db::connect(&config.database_url)
            .await
            .map_err(|error| error.context("connecting to PostgreSQL"))?;
        Ok(Self { config, db })
    }

    pub async fn serve(self) -> anyhow::Result<()> {
        if let Some(user) = &self.config.panel_dev_user {
            tracing::warn!(
                user = %user,
                "panel.devUser is set: the panel opens without SSO; never do this in production"
            );
        }
        let listener = tokio::net::TcpListener::bind(&self.config.addr).await?;
        tracing::info!(addr = %self.config.addr, "Icarus is listening");

        let pi = Arc::new(pi::Pi::new(
            &self.config,
            Arc::new(container::DockerRuntime),
        ));
        // After a crash pi containers keep running: we remove them and close their rows in the
        // database so the watchdog does not count them as alive.
        if let Err(error) = pi.cleanup_stale(&self.db).await {
            tracing::error!(error = %error, "pi container cleanup: is docker down?");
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
