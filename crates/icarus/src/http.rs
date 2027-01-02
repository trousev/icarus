//! HTTP: the panel API, the OpenAI-compatible entry and serving the SPA from the binary.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{StatusCode, Uri, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
};
use icarus_core::Health;
use sea_orm::DatabaseConnection;
use tower_http::compression::CompressionLayer;

use icarus_plugin_host::Host;

use crate::{
    access_api, admin_api, browser_live, chat_api, config::Config, credentials, diagnostics,
    impersonation, keys::Vault, local_files, maintenance_api, openai, panel_events::PanelBus,
    pi::Pi, plugins_api, profile_api, providers_api, service_settings_api, transcription_api,
    workspace_files,
};

#[derive(Clone)]
pub struct AppState {
    pub db: DatabaseConnection,
    pub config: Config,
    pub pi: Arc<Pi>,
    pub keys: Arc<Vault>,
    pub plugins: Arc<Host>,
    pub telegram: Arc<crate::telegram::Controller>,
    pub panel: Arc<PanelBus>,
    pub interactions: Arc<crate::telegram::Interactions>,
    pub credentials: Arc<crate::credentials::CredentialBroker>,
    pub browser: Arc<crate::browser::BrowserManager>,
}

pub fn router(state: AppState) -> Router {
    // Plugin pages are services of their own, mounted at `/api/plugins/<id>`.
    let mut app = api(state.clone());
    for (path, plugin) in Host::plugin_routes(&state.plugins) {
        app = app.nest_service(&path, plugin);
    }
    // Compress the panel assets, plugin pages and JSON API. The default predicate skips
    // `text/event-stream`, so live turns keep streaming without buffering.
    app = app.layer(CompressionLayer::new());
    // The layer sits on the outer router so nested plugin page routes pass through it too.
    app.layer(middleware::from_fn_with_state(
        state,
        impersonation::middleware,
    ))
}

/// The bridge: served on a unix socket only the pi containers mount, never on the public port.
pub fn internal(state: AppState) -> Router {
    Router::new()
        .route("/internal/turn", post(plugins_api::turn))
        .route("/internal/tools/{name}", post(plugins_api::tool))
        .with_state(state)
}

fn api(state: AppState) -> Router {
    // The panel is a router of its own: its fallback serves the SPA, while unknown API and `/v1`
    // paths stay plain 404s.
    let panel = Router::<AppState>::new().fallback(asset);

    Router::new()
        .route("/api/health", get(health))
        .route("/api/diagnostics", get(diagnostics::status))
        .route("/api/chats", get(chat_api::chats).post(chat_api::create))
        .route(
            "/api/chats/{id}",
            get(chat_api::detail).patch(chat_api::update),
        )
        .route(
            "/api/panel/items",
            get(chat_api::list).post(chat_api::create),
        )
        .route(
            "/api/panel/items/{id}",
            get(chat_api::item).patch(chat_api::update),
        )
        .route("/api/panel/status", get(chat_api::status))
        .route("/api/panel/events", get(chat_api::bulletin_events))
        .route(
            "/api/folders",
            get(chat_api::folders).post(chat_api::create_folder),
        )
        .route(
            "/api/folders/{id}",
            patch(chat_api::update_folder).delete(chat_api::delete_folder),
        )
        .route("/api/chats/{id}/read", post(chat_api::mark_read))
        .route(
            "/api/chats/{id}/attachments",
            post(chat_api::upload).layer(DefaultBodyLimit::max(50 * 1024 * 1024)),
        )
        .route("/api/chats/{id}/messages", post(chat_api::send))
        .route("/api/chats/{id}/stop", post(chat_api::stop))
        .route(
            "/api/chats/{id}/queue/{item_id}",
            delete(chat_api::remove_queued),
        )
        .route(
            "/api/chats/{id}/queue/{item_id}/now",
            post(chat_api::send_queued_now),
        )
        .route("/api/chats/{id}/events", get(chat_api::events))
        .route(
            "/api/transcribe",
            post(transcription_api::transcribe).layer(DefaultBodyLimit::max(
                transcription_api::MAX_AUDIO_BYTES + 1024 * 1024,
            )),
        )
        .route(
            "/api/commands",
            get(chat_api::list_commands).post(chat_api::run_command),
        )
        .route("/api/attachments/{id}", get(chat_api::download))
        .route("/api/workspace/files", get(workspace_files::list))
        .route(
            "/api/workspace/file",
            get(workspace_files::preview)
                .patch(workspace_files::rename)
                .delete(workspace_files::remove),
        )
        .route("/api/workspace/download", get(workspace_files::download))
        .route("/api/workspace/image", get(workspace_files::image))
        .route("/api/chat/image", get(local_files::image))
        .route("/api/chat/file", get(local_files::file))
        .route("/api/chat/file/meta", get(local_files::meta))
        .route("/api/access/{kind}/{id}", get(access_api::get))
        .route("/api/access/{kind}/{id}/grants", post(access_api::grant))
        .route(
            "/api/access/{kind}/{id}/grants/{subject_kind}/{subject_id}",
            delete(access_api::revoke),
        )
        .route(
            "/api/access/{kind}/{id}/general",
            put(access_api::set_general),
        )
        .route("/api/users", get(admin_api::users))
        .route("/api/users/{id}", patch(admin_api::update_user))
        .route(
            "/api/groups",
            get(admin_api::groups).post(admin_api::create_group),
        )
        .route(
            "/api/groups/{id}",
            patch(admin_api::rename_group).delete(admin_api::delete_group),
        )
        .route(
            "/api/groups/{id}/members/{user_id}",
            put(admin_api::add_member).delete(admin_api::remove_member),
        )
        .route("/api/impersonation/{id}", post(impersonation::start))
        .route("/api/impersonation", delete(impersonation::stop))
        .route(
            "/api/providers",
            get(providers_api::list).post(providers_api::create),
        )
        .route(
            "/api/providers/{slug}",
            patch(providers_api::update).delete(providers_api::delete),
        )
        .route("/api/providers/models", post(providers_api::models))
        .route("/api/providers/roles", get(providers_api::roles))
        .route("/api/providers/roles/{role}", put(providers_api::set_role))
        .route("/api/maintenance", get(maintenance_api::jobs))
        .route(
            "/api/maintenance/{plugin}/{job}",
            post(maintenance_api::trigger),
        )
        .route(
            "/api/settings/service",
            get(service_settings_api::get).patch(service_settings_api::update),
        )
        .route(
            "/api/profile",
            get(profile_api::get).patch(profile_api::update),
        )
        .route(
            "/api/profile/avatar",
            get(profile_api::avatar)
                .put(profile_api::upload_avatar)
                .delete(profile_api::delete_avatar)
                .layer(DefaultBodyLimit::max(3 * 1024 * 1024)),
        )
        .route("/api/plugins", get(plugins_api::list))
        .route("/api/plugin-pages", get(plugins_api::pages))
        .route("/api/plugins/{id}", patch(plugins_api::toggle))
        .route(
            "/api/plugins/{id}/settings",
            get(plugins_api::settings).put(plugins_api::write_setting),
        )
        .route("/api/prompt/preview", get(plugins_api::preview))
        .route("/api/credentials/pending", get(credentials::pending))
        .route("/api/credentials/submit", post(credentials::submit))
        .route("/api/credentials/cancel", post(credentials::cancel))
        .route("/api/browser/status", get(browser_live::status))
        .route("/api/browser/live", get(browser_live::live))
        .route("/v1/models", get(openai::models))
        .route("/v1/chat/completions", post(openai::chat_completions))
        .merge(panel)
        .with_state(state)
}

async fn health(State(state): State<AppState>) -> Response {
    let db = state.db.ping().await.is_ok();
    let status = if db {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let health = Health {
        ok: db,
        version: env!("ICARUS_VERSION").to_owned(),
        revision: diagnostics::revision(),
        db,
    };
    (status, Json(health)).into_response()
}

/// The panel: `crates/panel/dist` is embedded at compile time, or the checked-in stub when it is
/// not built yet (`build.rs` chooses the folder).
#[derive(rust_embed::RustEmbed)]
#[folder = "$ICARUS_PANEL_DIST"]
struct Assets;

/// Anything missing from `dist` gets `index.html`; for `/api` and `/v1` a plain 404.
async fn asset(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path.starts_with("api/") || path.starts_with("v1/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = if path.is_empty() { "index.html" } else { path };
    let (name, file) = match Assets::get(path) {
        Some(file) => (path, file),
        None => match Assets::get("index.html") {
            Some(file) => ("index.html", file),
            None => return StatusCode::NOT_FOUND.into_response(),
        },
    };
    let mime = mime_guess::from_path(name).first_or_octet_stream();
    // Trunk names every file by its content, so only index.html can change under a known name.
    let cache = if name == "index.html" {
        "no-cache"
    } else {
        "public, max-age=31536000, immutable"
    };
    (
        [
            (header::CONTENT_TYPE, mime.to_string()),
            (header::CACHE_CONTROL, cache.to_owned()),
        ],
        file.data.into_owned(),
    )
        .into_response()
}
