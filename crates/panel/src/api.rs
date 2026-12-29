//! The panel API client: people, groups, providers and the plugin screens.
//!
//! The conversation transport lives in the kit (`icarus_panel_kit::chat_api`), because a plugin
//! page mounts the same conversation outside the sidebar.

use icarus_core::{
    GroupSummary, ModelRoleSummary, Profile, ProviderModel, ProviderSummary, ServiceSettings,
    ServiceSettingsUpdate, ServiceStatus, UserSummary, WorkspaceListing, WorkspacePreview,
};
use serde::{Deserialize, Serialize};
use web_sys::{Headers, RequestInit};

use icarus_panel_kit::http::{
    error_message, fetch, get, json, post_json, request_json, send, send_json,
};

pub use icarus_panel_kit::chat_api::{
    create_folder, delete_folder, list_archived_items, list_folder_items, list_folders, list_items,
    list_pinned_items, panel_status, search_items, update_folder, update_item, FolderChanges,
    ItemChangesOwned,
};

/// A profile edit; missing fields stay unchanged.
#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProfileChanges {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telegram: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_language: Option<String>,
}

#[derive(Serialize)]
struct TimezoneRequest<'a> {
    timezone: &'a str,
}

#[derive(Serialize)]
struct RoleRequest<'a> {
    role: &'a str,
}

/// The provider as the panel sends it. The key is only written, never read back.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInput {
    pub kind: String,
    pub name: String,
    pub url: String,
    pub key: String,
    pub models: Vec<String>,
}

/// An edit of a provider; a missing field stays unchanged. Without `key` the stored one stays.
#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChanges {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
}

/// Which provider to ask for its models: the key being typed, or the stored one of `slug`.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModels {
    pub kind: String,
    pub url: String,
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
}

pub async fn list_users() -> Result<Vec<UserSummary>, String> {
    get("/api/users").await
}

/// The administrator's detailed service diagnostics.
pub async fn service_status() -> Result<ServiceStatus, String> {
    get("/api/diagnostics").await
}

pub async fn update_user_role(id: &str, role: &str) -> Result<UserSummary, String> {
    request_json("PATCH", &format!("/api/users/{id}"), &RoleRequest { role }).await
}

pub async fn start_impersonation(user_id: &str) -> Result<(), String> {
    send("POST", &format!("/api/impersonation/{user_id}")).await
}

pub async fn stop_impersonation() -> Result<(), String> {
    send("DELETE", "/api/impersonation").await
}

pub async fn list_groups() -> Result<Vec<GroupSummary>, String> {
    get("/api/groups").await
}

pub async fn create_group(name: &str) -> Result<GroupSummary, String> {
    #[derive(Serialize)]
    struct Body<'a> {
        name: &'a str,
    }
    post_json("/api/groups", &Body { name }).await
}

pub async fn rename_group(id: &str, name: &str) -> Result<GroupSummary, String> {
    #[derive(Serialize)]
    struct Body<'a> {
        name: &'a str,
    }
    request_json("PATCH", &format!("/api/groups/{id}"), &Body { name }).await
}

pub async fn delete_group(id: &str) -> Result<(), String> {
    send("DELETE", &format!("/api/groups/{id}")).await
}

pub async fn add_group_member(group_id: &str, user_id: &str) -> Result<(), String> {
    send("PUT", &format!("/api/groups/{group_id}/members/{user_id}")).await
}

pub async fn remove_group_member(group_id: &str, user_id: &str) -> Result<(), String> {
    send(
        "DELETE",
        &format!("/api/groups/{group_id}/members/{user_id}"),
    )
    .await
}

pub async fn get_profile() -> Result<Profile, String> {
    get("/api/profile").await
}

/// Save profile settings: Telegram username, bot language and/or interface language.
pub async fn update_profile(changes: &ProfileChanges) -> Result<Profile, String> {
    request_json("PATCH", "/api/profile", changes).await
}

/// Save the IANA time zone used by the clock and tasks.
pub async fn update_timezone(timezone: &str) -> Result<Profile, String> {
    request_json("PATCH", "/api/profile", &TimezoneRequest { timezone }).await
}

/// Replace the avatar. The body is the image itself; its type goes into `Content-Type`.
pub async fn upload_avatar(file: &web_sys::File) -> Result<Profile, String> {
    let mime = file.type_();
    let init = RequestInit::new();
    init.set_method("PUT");
    let headers = Headers::new().map_err(|error| format!("{error:?}"))?;
    headers
        .set("Content-Type", &mime)
        .map_err(|error| format!("{error:?}"))?;
    init.set_headers(&headers);
    init.set_body(file.as_ref());

    let response = fetch("/api/profile/avatar", &init).await?;
    if !response.ok() {
        return Err(error_message(response).await);
    }
    json(response).await
}

pub async fn clear_avatar() -> Result<Profile, String> {
    let init = RequestInit::new();
    init.set_method("DELETE");
    let response = fetch("/api/profile/avatar", &init).await?;
    if !response.ok() {
        return Err(error_message(response).await);
    }
    json(response).await
}

pub async fn list_providers() -> Result<Vec<ProviderSummary>, String> {
    get("/api/providers").await
}

pub async fn create_provider(input: &ProviderInput) -> Result<ProviderSummary, String> {
    post_json("/api/providers", input).await
}

pub async fn update_provider(
    slug: &str,
    changes: &ProviderChanges,
) -> Result<ProviderSummary, String> {
    request_json("PATCH", &format!("/api/providers/{slug}"), changes).await
}

/// One compiled plugin, as the Plugins screen sees it.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub requires: Vec<String>,
    pub capabilities: Vec<String>,
    pub tools: Vec<String>,
    /// Why the administrator cannot switch it off, when that is the case.
    pub blocked: Option<String>,
}

/// One enabled plugin page the signed-in person may open.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PluginPageLink {
    pub plugin: String,
    pub id: String,
    pub min_access: String,
}

/// The maintenance page: one entry per background job type, with its recent runs.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceJob {
    pub plugin: String,
    pub id: String,
    pub title: String,
    pub description: String,
    /// `on_demand`, `every` or `scheduled`.
    pub schedule: String,
    pub interval_seconds: Option<u64>,
    pub runs: Vec<MaintenanceRun>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceRun {
    pub id: String,
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub log: String,
}

pub async fn list_maintenance() -> Result<Vec<MaintenanceJob>, String> {
    get("/api/maintenance").await
}

pub async fn trigger_maintenance(plugin: &str, job: &str) -> Result<(), String> {
    send("POST", &format!("/api/maintenance/{plugin}/{job}")).await
}

pub async fn list_plugins() -> Result<Vec<PluginSummary>, String> {
    get("/api/plugins").await
}

pub async fn list_plugin_pages() -> Result<Vec<PluginPageLink>, String> {
    get("/api/plugin-pages").await
}

pub async fn toggle_plugin(id: &str, enabled: bool) -> Result<(), String> {
    request_json::<serde_json::Value, _>(
        "PATCH",
        &format!("/api/plugins/{id}"),
        &serde_json::json!({"enabled": enabled}),
    )
    .await
    .map(|_| ())
}

/// The installation's model roles, configured or not.
pub async fn list_model_roles() -> Result<Vec<ModelRoleSummary>, String> {
    get("/api/providers/roles").await
}

/// Choose what a role is: a provider, one of its models and the thinking effort.
pub async fn set_model_role(
    role: &str,
    provider_slug: &str,
    model: &str,
    effort: &str,
) -> Result<Vec<ModelRoleSummary>, String> {
    request_json(
        "PUT",
        &format!("/api/providers/roles/{role}"),
        &serde_json::json!({
            "providerSlug": provider_slug,
            "model": model,
            "effort": effort,
        }),
    )
    .await
}

/// The models the provider itself lists for this key: what each one is for and, when the
/// provider prices it, the price.
pub async fn list_provider_models(query: &ProviderModels) -> Result<Vec<ProviderModel>, String> {
    post_json("/api/providers/models", query).await
}

pub async fn delete_provider(slug: &str) -> Result<(), String> {
    send("DELETE", &format!("/api/providers/{slug}")).await
}

/// The installation-wide settings an administrator edits on the service settings screen.
pub async fn get_service_settings() -> Result<ServiceSettings, String> {
    get("/api/settings/service").await
}

pub async fn update_service_settings(
    changes: &ServiceSettingsUpdate,
) -> Result<ServiceSettings, String> {
    request_json("PATCH", "/api/settings/service", changes).await
}

/// One folder of the signed-in person's workspace, loaded lazily by the files panel.
pub async fn workspace_files(path: &str) -> Result<WorkspaceListing, String> {
    let encoded = icarus_panel_kit::markdown::percent_encode(path.as_bytes());
    get(&format!("/api/workspace/files?path={encoded}")).await
}

/// Safe preview of one workspace file: text, markdown, image marker or binary marker.
pub async fn workspace_file(path: &str) -> Result<WorkspacePreview, String> {
    let encoded = icarus_panel_kit::markdown::percent_encode(path.as_bytes());
    get(&format!("/api/workspace/file?path={encoded}")).await
}

/// Rename a workspace file or folder in place.
pub async fn rename_workspace_entry(path: &str, name: &str) -> Result<(), String> {
    #[derive(Serialize)]
    struct Body<'a> {
        name: &'a str,
    }
    let encoded = icarus_panel_kit::markdown::percent_encode(path.as_bytes());
    send_json(
        "PATCH",
        &format!("/api/workspace/file?path={encoded}"),
        &Body { name },
    )
    .await
}

/// Delete a workspace file, or a folder with everything inside it.
pub async fn delete_workspace_entry(path: &str) -> Result<(), String> {
    let encoded = icarus_panel_kit::markdown::percent_encode(path.as_bytes());
    send("DELETE", &format!("/api/workspace/file?path={encoded}")).await
}
