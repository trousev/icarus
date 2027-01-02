//! Icarus: the service.
//!
//! A library, not only a binary: the desktop app (Tauri) starts this same server
//! in its own process and opens a window on `127.0.0.1`.

use std::sync::Arc;

use sea_orm::DatabaseConnection;

pub mod access;
pub mod access_api;
pub mod admin_api;
pub mod api_error;
pub mod browser;
pub mod browser_live;
pub mod channel;
pub mod chat_api;
pub mod commands;
pub mod config;
pub mod container;
pub mod credentials;
pub mod db;
pub mod diagnostics;
pub mod entity;
pub mod http;
pub mod impersonation;
pub mod keys;
pub mod local_files;
pub mod maintenance_api;
pub mod migration;
pub mod model_client;
pub mod openai;
pub mod panel_events;
pub mod permissions;
pub mod pi;
mod pi_session;
pub mod plugin_engine;
pub mod plugins_api;
pub mod profile_api;
pub mod providers;
pub mod providers_api;
pub mod repo;
pub mod secrets;
pub mod service_settings_api;
pub mod telegram;
pub mod transcription_api;
pub mod workspace_files;

/// Everything the server needs to live: settings, the database and the key vault.
pub struct App {
    pub config: config::Config,
    pub db: DatabaseConnection,
    pub keys: Arc<keys::Vault>,
    /// The embedded PostgreSQL server, when there is one: the connection does not own it, and
    /// dropping it shuts the database down.
    embedded: Option<pglite::PGlite>,
}

impl App {
    pub async fn new(config: config::Config) -> anyhow::Result<Self> {
        // Before the database: the master key seals every key stored there, and a broken
        // `.secrets` must stop the service rather than leave the panel writing unreadable rows.
        let secrets = secrets::Secrets::load_or_create(&config.data_dir)?;
        let connected = db::connect(&config)
            .await
            .map_err(|error| error.context("connecting to PostgreSQL"))?;
        let keys = Arc::new(keys::Vault::new(connected.db.clone(), secrets));
        Ok(Self {
            config,
            db: connected.db,
            keys,
            embedded: connected.embedded,
        })
    }

    pub async fn shutdown(self) -> anyhow::Result<()> {
        if let Some(embedded) = &self.embedded {
            embedded.shutdown().await?;
        }
        Ok(())
    }

    pub async fn serve(self) -> anyhow::Result<()> {
        if let Some(user) = &self.config.panel_dev_user {
            tracing::warn!(
                user = %user,
                "panel.devUser is set: the panel opens without SSO; never do this in production"
            );
        }
        let listener = tokio::net::TcpListener::bind(&self.config.addr).await?;
        tracing::info!(
            addr = %self.config.addr,
            embedded = self.embedded.is_some(),
            "Icarus is listening"
        );

        let pi = Arc::new(
            pi::Pi::new(
                &self.config,
                Arc::new(container::DockerRuntime),
                self.keys.clone(),
            )
            .await?,
        );
        // After a crash pi containers keep running: we remove them and close their rows in the
        // database so the watchdog does not count them as alive.
        if let Err(error) = pi.cleanup_stale(&self.db).await {
            tracing::error!(error = %error, "pi container cleanup: is docker down?");
        }
        pi::spawn_watchdog(pi.clone(), self.db.clone());
        keys::spawn_purge(self.db.clone());

        // The plugin host: one crate per behaviour, deployed and started before the first turn.
        let engine = Arc::new(plugin_engine::Service::new(
            self.db.clone(),
            self.config.clone(),
            self.keys.clone(),
        ));
        let host = icarus_plugin_host::Host::new(
            self.db.clone(),
            engine.clone(),
            icarus_pluginset::install(),
        )?;
        host.start().await?;
        engine.attach_runtime(&pi, Arc::downgrade(&host));
        host.spawn_jobs();
        pi.attach(host.clone()).await;

        let telegram = Arc::new(telegram::Controller::new());
        let state = http::AppState {
            db: self.db.clone(),
            config: self.config,
            pi: pi.clone(),
            keys: self.keys,
            plugins: host,
            telegram: telegram.clone(),
            panel: engine.panel.clone(),
            interactions: engine.interactions.clone(),
            credentials: engine.credentials.clone(),
            browser: engine.browser_manager(),
        };
        // A provider saved before its catalog was stored gets one refresh at boot.
        providers_api::spawn_refresh(state.clone());
        telegram::start_saved(state.clone()).await;
        if let Some(path) = state.config.bridge_socket.clone() {
            let bridge = state.clone();
            tokio::spawn(async move {
                if let Err(error) = serve_bridge(&path, bridge).await {
                    tracing::error!(error = %error, "the plugin bridge stopped");
                }
            });
        }
        let router = http::router(state);
        axum::serve(listener, router)
            .with_graceful_shutdown(shutdown_signal())
            .await?;
        // Stop accepting Telegram updates and let the queued messages finish before the database
        // and the pi containers are torn down.
        telegram.stop().await;
        // Stop the pi containers while the database is still reachable; leftover containers would
        // only wait for the next startup cleanup otherwise.
        if let Err(error) = pi.shutdown(&self.db).await {
            tracing::error!(error = %error, "pi container shutdown");
        }
        engine.shutdown_browser().await;
        // The embedded postmaster outlives this process otherwise, and the next start would find
        // the cluster locked by a server nobody serves.
        if let Some(embedded) = &self.embedded {
            embedded.shutdown().await?;
        }
        Ok(())
    }
}

/// The bridge socket: one listener for every container, each call carrying its own token. The
/// file is world-connectable on purpose — the container runs as its own user — and the token,
/// not the file mode, is the permission.
#[cfg(unix)]
async fn serve_bridge(path: &std::path::Path, state: http::AppState) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    // A socket left by the previous run is a stale file, not a listener.
    let _ = tokio::fs::remove_file(path).await;
    let listener = tokio::net::UnixListener::bind(path)?;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666)).await?;
    tracing::info!(socket = %path.display(), "plugin bridge is listening");
    axum::serve(listener, http::internal(state)).await?;
    Ok(())
}

#[cfg(not(unix))]
async fn serve_bridge(_path: &std::path::Path, _state: http::AppState) -> anyhow::Result<()> {
    anyhow::bail!("the plugin bridge needs a unix socket")
}

/// SIGINT or SIGTERM: a service has to stop the embedded postmaster before it exits.
async fn shutdown_signal() {
    let interrupt = async {
        tokio::signal::ctrl_c().await.ok();
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                terminate.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = interrupt => {}
        _ = terminate => {}
    }
}
