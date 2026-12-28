//! The plugin API: the administrator's switch, the pages' data, and the bridge inside the
//! container.
//!
//! The bridge routes (`/internal/…`) are not on the public port at all: they are served on a
//! unix socket that only the pi containers have mounted, and every call carries a token that
//! names one conversation.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use icarus_core::Access;
use icarus_plugin_api::ScopeKind;
use icarus_plugin_host::PluginView;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{access, api_error::ApiError, http::AppState};

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<PluginView>>, ApiError> {
    access::admin(&state, &headers).await?;
    Ok(Json(state.plugins.view()))
}

/// The plugin pages a signed-in person may open, in navigation order: only enabled plugins and
/// only pages at or below the caller's level. The full plugin list stays the administrator's.
pub async fn pages(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<PluginPageView>>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let access = access::level(&user);
    let pages = state
        .plugins
        .view()
        .into_iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin.pages.into_iter().filter_map(move |page| {
                let min = Access::parse(page.min_access)?;
                (access >= min).then_some(PluginPageView {
                    plugin: plugin.id,
                    id: page.id,
                    min_access: page.min_access,
                })
            })
        })
        .collect();
    Ok(Json(pages))
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPageView {
    plugin: &'static str,
    id: &'static str,
    min_access: &'static str,
}

#[derive(Deserialize)]
pub struct Toggle {
    enabled: bool,
}

pub async fn toggle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<Toggle>,
) -> Result<Json<Value>, ApiError> {
    let user = access::admin(&state, &headers).await?;
    state
        .plugins
        .set_enabled(&id, request.enabled, Some(user.id))
        .await
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(Json(json!({"id": id, "enabled": request.enabled})))
}

pub async fn settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let caller = crate::plugin_engine::caller(&user);
    let views = state
        .plugins
        .settings_view(&id, Some(&caller))
        .await
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(Json(json!({ "settings": views })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingWrite {
    key: String,
    /// `install`, `group` or `user`.
    scope: String,
    #[serde(default)]
    scope_id: Option<Uuid>,
    value: Value,
}

pub async fn write_setting(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<SettingWrite>,
) -> Result<Json<Value>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let level = access::level(&user);
    let scope = match request.scope.as_str() {
        "install" => ScopeKind::Install,
        "group" => ScopeKind::Group,
        "user" => ScopeKind::User,
        other => return Err(ApiError::bad_request(format!("unknown scope `{other}`"))),
    };
    let scope_id = match scope {
        ScopeKind::Install => None,
        // A person writes their own settings by default; an administrator may name someone else.
        ScopeKind::User => Some(request.scope_id.unwrap_or(user.id)),
        ScopeKind::Group => Some(
            request
                .scope_id
                .ok_or_else(|| ApiError::bad_request("the group scope needs a group"))?,
        ),
    };
    if !icarus_plugin_host::settings::may_write(level, scope, scope_id, Some(user.id)) {
        return Err(ApiError::forbidden("this setting is not yours to write"));
    }
    state
        .plugins
        .write_setting(
            &id,
            &request.key,
            scope,
            scope_id,
            &request.value,
            Some(user.id),
        )
        .await
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewQuery {
    #[serde(default)]
    chat_id: Option<Uuid>,
}

/// The assembled prompt, for the administrator's preview: exactly the string and tool set pi
/// receives, including the tools a plugin's pi extension declares.
pub async fn preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PreviewQuery>,
) -> Result<Json<Value>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let caller = crate::plugin_engine::caller(&user);
    let chat = match query.chat_id {
        Some(id) => {
            let chat = crate::repo::find_chat(&state.db, id)
                .await
                .map_err(ApiError::db)?
                .ok_or_else(|| ApiError::not_found("chat not found"))?;
            let shared = crate::permissions::role_for(
                &state.db,
                crate::permissions::CHAT,
                chat.id,
                crate::permissions::Viewer::User(user.id),
            )
            .await
            .map_err(ApiError::db)?
            .is_some();
            if chat.owner_id != user.id && access::level(&user) < Access::Admin && !shared {
                return Err(ApiError::not_found("chat not found"));
            }
            Some(icarus_plugin_api::ChatRef {
                id: chat.id,
                owner_id: chat.owner_id,
                title: chat.title,
                private: chat.private,
            })
        }
        None => None,
    };
    let session = state
        .plugins
        .session(Some(caller), access::level(&user), chat)
        .await
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(Json(json!({
        "hash": session.prompt_hash,
        "prompt": session.prompt,
        "tools": session.tools,
        "context": session.context,
    })))
}

/// `POST /internal/turn`: the prompt when the bridge's copy is stale, the tool set and the
/// volatile context.
#[derive(Deserialize)]
pub struct TurnRequest {
    token: String,
    #[serde(default)]
    hash: String,
}

pub async fn turn(
    State(state): State<AppState>,
    Json(request): Json<TurnRequest>,
) -> Result<Json<icarus_plugin_host::Turn>, ApiError> {
    let chat = state
        .plugins
        .chat_of_token(&request.token)
        .ok_or_else(|| ApiError::new(axum::http::StatusCode::UNAUTHORIZED, "unknown token"))?;
    let turn = state
        .plugins
        .turn(chat, &request.hash)
        .await
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(Json(turn))
}

/// `POST /internal/tools/{name}`: pi's `execute` arrives here and leaves as a tool result.
#[derive(Deserialize)]
pub struct ToolRequest {
    token: String,
    #[serde(default)]
    arguments: Value,
}

pub async fn tool(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(request): Json<ToolRequest>,
) -> Json<Value> {
    let Some(chat_id) = state.plugins.chat_of_token(&request.token) else {
        return Json(tool_error("the bridge token is not valid"));
    };
    let chat = match state.plugins.engine().chat(chat_id).await.ok().flatten() {
        Some(chat) => chat,
        None => return Json(tool_error("the chat is gone")),
    };
    let user = match state.plugins.engine().user(chat.owner_id).await {
        Ok(user) => user,
        Err(error) => return Json(tool_error(&format!("{error:#}"))),
    };
    let access = user
        .as_ref()
        .map(|user| user.access)
        .unwrap_or(Access::Admin);
    let result = state
        .plugins
        .call_tool(&name, request.arguments, user, access, Some(chat))
        .await;
    match result {
        Ok(out) if out.is_error => Json(tool_error(&out.text)),
        Ok(out) => Json(json!({
            "content": [{"type": "text", "text": out.text}],
            "isError": false,
        })),
        Err(error) => Json(tool_error(&format!("{error:#}"))),
    }
}

fn tool_error(message: &str) -> Value {
    json!({
        "content": [{"type": "text", "text": message}],
        "isError": true,
    })
}
