//! The MCP page's API: the list, the form, the switch, the check and the OAuth flow.
//!
//! Everything is checked here, not in the page: a hidden control is not a permission. The page
//! only shows what `canEdit` says, and the server refuses the same calls independently.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post, put},
};
use icarus_plugin_api::{Access, Call, ObjectRole, RouteError, RouteHost};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    auth::Auth,
    client,
    entity::server,
    oauth,
    servers::{self, ServerView, ServerWrite, ToolView},
};

/// The plugin's own state, next to the host the routes already get.
pub struct Env {
    pub auth: Auth,
}

fn bad(error: impl std::fmt::Display) -> RouteError {
    RouteError::new(StatusCode::BAD_REQUEST, error.to_string())
}

async fn row_for(call: &Call, id: Uuid) -> Result<servers::Visible, RouteError> {
    let rows = servers::visible(call).await.map_err(|error| {
        RouteError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
    })?;
    rows.into_iter()
        .find(|entry| entry.row.id == id)
        .ok_or_else(|| RouteError::not_found("there is no such MCP server"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Overview {
    servers: Vec<ServerView>,
    admin: bool,
}

async fn overview(
    State(host): State<RouteHost>,
    headers: HeaderMap,
) -> Result<Json<Overview>, RouteError> {
    let call = host.call("mcp", &headers).await?;
    call.require_page(Access::User)?;
    let servers = servers::views(&call).await.map_err(|error| {
        RouteError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
    })?;
    Ok(Json(Overview {
        servers,
        admin: call.access >= Access::Admin,
    }))
}

async fn create(
    State(host): State<RouteHost>,
    headers: HeaderMap,
    Json(write): Json<ServerWrite>,
) -> Result<Json<ServerView>, RouteError> {
    let call = host.call("mcp", &headers).await?;
    call.require_page(Access::User)?;
    let normalized = servers::normalize(&write).map_err(bad)?;
    if normalized.auth == "bearer" && normalized.token.is_none() {
        return Err(bad("a bearer token is required"));
    }
    let token = normalized.token.clone();
    let row = servers::insert(&call, normalized).await.map_err(bad)?;
    if let Some(token) = token {
        servers::write_bearer(&call, row.id, &token)
            .await
            .map_err(bad)?;
    }
    let entry = servers::Visible {
        row,
        role: ObjectRole::Owner,
        enabled: true,
    };
    let view = servers::view(&call, &entry).await.map_err(bad)?;
    Ok(Json(view))
}

async fn update(
    State(host): State<RouteHost>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(write): Json<ServerWrite>,
) -> Result<Json<ServerView>, RouteError> {
    let call = host.call("mcp", &headers).await?;
    call.require_page(Access::User)?;
    let entry = row_for(&call, id).await?;
    if !entry.role.can_write() {
        return Err(RouteError::forbidden(
            "this MCP server is not yours to edit",
        ));
    }
    let row = entry.row;
    let normalized = servers::normalize(&write).map_err(bad)?;
    let token = normalized.token.clone();
    // A stored token is not something the editor can read, so it must not be moved to an address
    // they chose: whoever changes the address enters the token in the same request.
    if normalized.auth == "bearer" && normalized.url != row.url && token.is_none() {
        return Err(bad(
            "the address changed: enter the token again, so a stored one does not travel to a new host",
        ));
    }
    if normalized.auth == "bearer"
        && token.is_none()
        && servers::read_bearer(&call, row.id)
            .await
            .map_err(bad)?
            .is_none()
    {
        return Err(bad("a bearer token is required"));
    }
    let row = servers::update(&call, &row, normalized)
        .await
        .map_err(bad)?;
    if let Some(token) = token {
        servers::write_bearer(&call, row.id, &token)
            .await
            .map_err(bad)?;
    }
    let updated = servers::Visible {
        row,
        role: entry.role,
        enabled: entry.enabled,
    };
    let view = servers::view(&call, &updated).await.map_err(bad)?;
    Ok(Json(view))
}

async fn remove(
    State(host): State<RouteHost>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, RouteError> {
    let call = host.call("mcp", &headers).await?;
    call.require_page(Access::User)?;
    let entry = row_for(&call, id).await?;
    if !entry.role.can_write() {
        return Err(RouteError::forbidden(
            "this MCP server is not yours to delete",
        ));
    }
    servers::remove(&call, id).await.map_err(bad)?;
    Ok(Json(json!({ "ok": true })))
}

async fn sign_out(
    State(host): State<RouteHost>,
    Extension(plugin): Extension<Arc<Env>>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<ServerView>, RouteError> {
    let call = host.call("mcp", &headers).await?;
    call.require_page(Access::User)?;
    let entry = row_for(&call, id).await?;
    if entry.row.auth != "oauth" || entry.row.transport != "http" {
        return Err(bad("this MCP server does not use OAuth"));
    }
    let user = call.user_id().map_err(bad)?;
    plugin
        .auth
        .sign_out(
            user,
            entry.row.id,
            servers::clear_oauth(&call, entry.row.id, user),
        )
        .await
        .map_err(bad)?;
    let view = servers::view(&call, &entry).await.map_err(bad)?;
    Ok(Json(view))
}

#[derive(Deserialize)]
struct ToggleWrite {
    enabled: bool,
}

async fn toggle(
    State(host): State<RouteHost>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(write): Json<ToggleWrite>,
) -> Result<Json<ServerView>, RouteError> {
    let call = host.call("mcp", &headers).await?;
    call.require_page(Access::User)?;
    let entry = row_for(&call, id).await?;
    let enabled = servers::set_enabled(&call, entry.row.id, write.enabled)
        .await
        .map_err(bad)?;
    let updated = servers::Visible {
        row: entry.row,
        role: entry.role,
        enabled,
    };
    let view = servers::view(&call, &updated).await.map_err(bad)?;
    Ok(Json(view))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckWrite {
    #[serde(default)]
    id: Option<Uuid>,
    #[serde(default)]
    transport: String,
    #[serde(default)]
    auth: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    header_name: String,
    #[serde(default)]
    prefix: String,
    #[serde(default)]
    token: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CheckResult {
    ok: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<ToolView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    needs_auth: bool,
}

fn temporary_row(write: &CheckWrite) -> server::Model {
    let now = chrono::Utc::now();
    server::Model {
        id: write.id.unwrap_or_else(Uuid::nil),
        owner_id: Uuid::nil(),
        name: String::new(),
        description: String::new(),
        transport: "http".to_owned(),
        auth: write.auth.clone(),
        url: write.url.trim().to_owned(),
        command: String::new(),
        args: json!([]),
        header_name: if write.header_name.trim().is_empty() {
            "Authorization".to_owned()
        } else {
            write.header_name.trim().to_owned()
        },
        prefix: write.prefix.trim().to_owned(),
        tools: json!([]),
        created_at: now,
        updated_at: now,
    }
}

async fn check(
    State(host): State<RouteHost>,
    Extension(plugin): Extension<Arc<Env>>,
    headers: HeaderMap,
    Json(write): Json<CheckWrite>,
) -> Result<Json<CheckResult>, RouteError> {
    let call = host.call("mcp", &headers).await?;
    call.require_page(Access::User)?;
    let transport = if write.transport.trim().is_empty() {
        "http"
    } else {
        write.transport.trim()
    };
    if transport == "stdin" {
        return Ok(Json(CheckResult {
            ok: false,
            tools: Vec::new(),
            error: Some(
                "a stdin server is started by the conversation's container; it cannot be checked from here"
                    .to_owned(),
            ),
            needs_auth: false,
        }));
    }
    if let Err(error) = client::endpoint(write.url.trim(), "the server URL") {
        return Ok(Json(CheckResult {
            ok: false,
            tools: Vec::new(),
            error: Some(error.to_string()),
            needs_auth: false,
        }));
    }
    let mut row = temporary_row(&write);
    let user = call.user_id().map_err(bad)?;
    // A check reads the stored token and writes the row's tool list, so it needs the same right
    // as editing that row. Without it any signed-in person could point somebody else's server at
    // a host of their own and read the key there.
    if let Some(id) = write.id {
        let stored = row_for(&call, id).await?;
        if !stored.role.can_write() {
            return Err(RouteError::forbidden(
                "this MCP server is not yours to check",
            ));
        }
    }
    let mut token = None;
    match row.auth.as_str() {
        "bearer" => {
            let typed = write.token.trim();
            token = if typed.is_empty() {
                match write.id {
                    Some(id) => servers::read_bearer(&call, id).await.map_err(bad)?,
                    None => None,
                }
            } else {
                Some(typed.to_owned())
            };
            if token.is_none() {
                return Ok(Json(CheckResult {
                    ok: false,
                    tools: Vec::new(),
                    error: Some("a bearer token is required".to_owned()),
                    needs_auth: false,
                }));
            }
        }
        "oauth" => {
            let Some(id) = write.id else {
                return Ok(Json(CheckResult {
                    ok: false,
                    tools: Vec::new(),
                    error: Some("save the server first, then sign in".to_owned()),
                    needs_auth: true,
                }));
            };
            let generation = plugin.auth.generation(user, id);
            let Some(mut credentials) = servers::read_oauth(&call, id, user).await.map_err(bad)?
            else {
                return Ok(Json(CheckResult {
                    ok: false,
                    tools: Vec::new(),
                    error: Some("sign in before checking the connection".to_owned()),
                    needs_auth: true,
                }));
            };
            if !credentials.fresh()
                && let Ok(refreshed) = oauth::refresh(&credentials).await
            {
                let wrote = plugin
                    .auth
                    .write_if_current(user, id, Some(generation), async {
                        servers::write_oauth(&call, id, user, &refreshed).await
                    })
                    .await
                    .map_err(bad)?;
                if !wrote {
                    return Ok(Json(CheckResult {
                        ok: false,
                        tools: Vec::new(),
                        error: Some("the sign-in was cancelled by signing out".to_owned()),
                        needs_auth: true,
                    }));
                }
                credentials = refreshed;
            }
            if !credentials.fresh() {
                return Ok(Json(CheckResult {
                    ok: false,
                    tools: Vec::new(),
                    error: Some("the OAuth grant expired: sign in again".to_owned()),
                    needs_auth: true,
                }));
            }
            token = Some(credentials.access_token);
            row.id = id;
        }
        _ => {}
    }
    match client::probe(&row, token.as_deref()).await {
        Ok(probe) => {
            if let Some(id) = write.id {
                servers::set_tools(&call, id, &probe.tools)
                    .await
                    .map_err(bad)?;
            }
            Ok(Json(CheckResult {
                ok: true,
                tools: probe.tools,
                error: None,
                needs_auth: false,
            }))
        }
        Err(client::ClientError::Auth) => Ok(Json(CheckResult {
            ok: false,
            tools: Vec::new(),
            error: Some("the server requires authorization".to_owned()),
            needs_auth: true,
        })),
        Err(client::ClientError::Message(message)) => Ok(Json(CheckResult {
            ok: false,
            tools: Vec::new(),
            error: Some(message),
            needs_auth: false,
        })),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartWrite {
    id: Uuid,
    #[serde(default)]
    chat: Option<Uuid>,
}

#[derive(Serialize)]
struct StartResult {
    url: String,
}

async fn oauth_start(
    State(host): State<RouteHost>,
    Extension(plugin): Extension<Arc<Env>>,
    headers: HeaderMap,
    Json(write): Json<StartWrite>,
) -> Result<Json<StartResult>, RouteError> {
    let call = host.call("mcp", &headers).await?;
    call.require_page(Access::User)?;
    let row = row_for(&call, write.id).await?.row;
    if row.auth != "oauth" || row.transport != "http" {
        return Err(bad("this MCP server does not use OAuth"));
    }
    let user = call.user_id().map_err(bad)?;
    let wait = write
        .chat
        .and_then(|chat| plugin.auth.waiter_for(user, Some(chat), row.id));
    let (_, url) = crate::begin_flow(
        &plugin.auth,
        &call,
        &row,
        user,
        wait,
        &oauth::origin(&headers),
    )
    .await
    .map_err(bad)?;
    Ok(Json(StartResult { url }))
}

#[derive(Deserialize)]
struct CallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

/// The error text is external input: it comes from the authorization server's query string.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn page(title: &str, text: &str) -> Html<String> {
    let title = escape(title);
    let text = escape(text);
    Html(format!(
        "<!doctype html><meta charset=\"utf-8\"><title>{title}</title>\
         <body style=\"font-family:system-ui,sans-serif;display:grid;place-items:center;height:100vh;margin:0\">\
         <div style=\"text-align:center;max-width:32rem\"><h1 style=\"font-size:1.25rem\">{title}</h1><p>{text}</p></div>\
         <script>setTimeout(function(){{window.close()}}, 1200)</script></body>"
    ))
}

async fn callback(
    State(host): State<RouteHost>,
    Extension(plugin): Extension<Arc<Env>>,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> Response {
    if let Some(error) = &query.error {
        let text = query.error_description.as_deref().unwrap_or(error);
        return page("Authorization failed", text).into_response();
    }
    let (Some(state), Some(code)) = (query.state.as_deref(), query.code.as_deref()) else {
        return page("Authorization failed", "The server did not return a code.").into_response();
    };
    let Some((flow, user, server, wait, generation)) = plugin.auth.take_flow(state) else {
        return page(
            "Authorization failed",
            "This sign-in link has expired or was already used. Start again.",
        )
        .into_response();
    };
    let call = match host.call_optional("mcp", &headers).await {
        Ok(call) if call.user.is_some() => {
            if call.user_id().ok() != Some(user) {
                return page(
                    "Authorization failed",
                    "This sign-in belongs to another person.",
                )
                .into_response();
            }
            call
        }
        Ok(_) => match host.call_as("mcp", user).await {
            Ok(call) => call,
            Err(error) => {
                return page("Authorization failed", &error.message).into_response();
            }
        },
        Err(error) => {
            return page("Authorization failed", &error.message).into_response();
        }
    };
    match oauth::complete(&flow, code).await {
        Ok(credentials) => {
            let wrote = match plugin
                .auth
                .write_if_current(user, server, Some(generation), async {
                    servers::write_oauth(&call, server, user, &credentials).await
                })
                .await
            {
                Ok(wrote) => wrote,
                Err(error) => {
                    return page("Authorization failed", &format!("{error:#}")).into_response();
                }
            };
            if !wrote {
                return page(
                    "Authorization failed",
                    "This sign-in was cancelled because the person signed out.",
                )
                .into_response();
            }
            plugin.auth.authorize(wait, &credentials);
            page(
                "All set",
                "The MCP server is connected. You can close this window and return to Icarus.",
            )
            .into_response()
        }
        Err(error) => page("Authorization failed", &format!("{error:#}")).into_response(),
    }
}

async fn client_metadata(headers: HeaderMap) -> Response {
    let origin = oauth::origin(&headers);
    (
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        Json(oauth::client_metadata(&origin)),
    )
        .into_response()
}

#[derive(Deserialize)]
struct PendingQuery {
    #[serde(default)]
    chat: Option<Uuid>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingView {
    server: Uuid,
    name: String,
}

async fn pending(
    State(host): State<RouteHost>,
    Extension(plugin): Extension<Arc<Env>>,
    headers: HeaderMap,
    Query(query): Query<PendingQuery>,
) -> Result<Json<Option<PendingView>>, RouteError> {
    let call = host.call("mcp", &headers).await?;
    let Some(chat) = query.chat else {
        return Ok(Json(None));
    };
    let user = call.user_id().map_err(bad)?;
    Ok(Json(
        plugin
            .auth
            .waiting_for(user, chat)
            .map(|(server, name)| PendingView { server, name }),
    ))
}

#[derive(Deserialize)]
struct CancelWrite {
    chat: Uuid,
}

async fn cancel(
    State(host): State<RouteHost>,
    Extension(plugin): Extension<Arc<Env>>,
    headers: HeaderMap,
    Json(write): Json<CancelWrite>,
) -> Result<Json<Value>, RouteError> {
    let call = host.call("mcp", &headers).await?;
    let user = call.user_id().map_err(bad)?;
    let cancelled = plugin.auth.cancel(user, write.chat);
    Ok(Json(json!({ "cancelled": cancelled })))
}

pub fn router(plugin: Arc<Env>) -> Router<RouteHost> {
    Router::new()
        .route("/overview", get(overview))
        .route("/servers", post(create))
        .route("/servers/{id}", put(update).delete(remove))
        .route("/servers/{id}/toggle", post(toggle))
        .route("/servers/{id}/oauth", delete(sign_out))
        .route("/check", post(check))
        .route("/oauth/start", post(oauth_start))
        .route("/oauth/callback", get(callback))
        .route("/oauth/client-metadata.json", get(client_metadata))
        .route("/oauth/cancel", post(cancel))
        .route("/pending", get(pending))
        .layer(Extension(plugin))
}
