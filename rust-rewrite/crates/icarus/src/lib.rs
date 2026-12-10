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
pub mod keys;
pub mod migration;
pub mod openai;
pub mod pi;
pub mod profile_api;
pub mod providers;
pub mod providers_api;
pub mod repo;
pub mod secrets;

/// Everything the server needs to live: settings, the database and the key vault.
pub struct App {
    pub config: config::Config,
    pub db: DatabaseConnection,
    pub keys: Arc<keys::Vault>,
}

impl App {
    pub async fn new(config: config::Config) -> anyhow::Result<Self> {
        // Before the database: the master key seals every key stored there, and a broken
        // `.secrets` must stop the service rather than leave the panel writing unreadable rows.
        let secrets = secrets::Secrets::load_or_create(&config.data_dir)?;
        let db = db::connect(&config.database_url)
            .await
            .map_err(|error| error.context("connecting to PostgreSQL"))?;
        let keys = Arc::new(keys::Vault::new(db.clone(), secrets));
        Ok(Self { config, db, keys })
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
            self.keys.clone(),
        ));
        // After a crash pi containers keep running: we remove them and close their rows in the
        // database so the watchdog does not count them as alive.
        if let Err(error) = pi.cleanup_stale(&self.db).await {
            tracing::error!(error = %error, "pi container cleanup: is docker down?");
        }
        pi::spawn_watchdog(pi.clone(), self.db.clone());
        keys::spawn_purge(self.db.clone());

        let router = http::router(http::AppState {
            db: self.db,
            config: self.config,
            pi,
            keys: self.keys,
        });
        axum::serve(listener, router).await?;
        Ok(())
    }
}
