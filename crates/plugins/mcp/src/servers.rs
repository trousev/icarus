//! The rows, their access rules and the panel's view of them.
//!
//! Sharing uses the engine's object access model: the creator is the owner, and the owner may
//! grant other people and groups read (`viewer`) or write (`editor`) access. Whether a server is
//! switched on is a personal preference of each person who can use it. OAuth stays personal even
//! when the server is shared; a bearer token belongs to the server and travels with it.

use std::collections::HashMap;

use chrono::Utc;
use icarus_plugin_api::{Access, Call, ObjectRole, Result};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::entity::{
    server::{self, Entity},
    server_preference,
};

/// The object kind MCP servers use in the engine's shared access table.
pub const OBJECT_KIND: &str = "mcp_server";

/// The vault's object column is a slug: `[a-z0-9][a-z0-9_.-]{0,63}`. A UUID's hex prefix is
/// unique enough for one installation's keys.
fn short(id: Uuid) -> String {
    id.simple().to_string().chars().take(16).collect()
}

/// A bearer token lives under this vault name; the row holds no secret.
pub fn bearer_key(id: Uuid) -> String {
    format!("bearer.{}", short(id))
}

/// One person's OAuth grant on one server, as JSON in the vault.
pub fn oauth_key(id: Uuid, user: Uuid) -> String {
    format!("oauth.{}.{}", short(id), short(user))
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OAuthCredentials {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub token_type: Option<String>,
    pub scope: Option<String>,
    /// Unix milliseconds; `None` means "no expiry said".
    pub expires_at: Option<i64>,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub issuer: String,
    pub resource: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    /// `none`, `client_secret_post` or `client_secret_basic`.
    pub token_endpoint_auth_method: String,
    pub redirect_uri: String,
    pub authorized_at: i64,
}

impl OAuthCredentials {
    /// A half-minute margin: a token that expires while the request is on its way is not fresh.
    pub fn fresh(&self) -> bool {
        match self.expires_at {
            None => true,
            Some(at) => at > chrono::Utc::now().timestamp_millis() + 30_000,
        }
    }
}

/// One server the caller may see, with their role and personal switch.
pub struct Visible {
    pub row: server::Model,
    pub role: ObjectRole,
    pub enabled: bool,
}

fn personal_enabled(preferences: &HashMap<Uuid, bool>, id: Uuid) -> bool {
    preferences.get(&id).copied().unwrap_or(true)
}

/// Every server this person may see, with roles and personal switches.
pub async fn visible(call: &Call) -> Result<Vec<Visible>> {
    let user = call.user_id()?;
    let roles = call.objects.roles(OBJECT_KIND).await?;
    let preferences = server_preference::Entity::find()
        .filter(server_preference::Column::UserId.eq(user))
        .all(call.db.conn())
        .await?
        .into_iter()
        .map(|row| (row.server_id, row.enabled))
        .collect::<HashMap<_, _>>();
    let rows = Entity::find()
        .order_by_asc(server::Column::Name)
        .all(call.db.conn())
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let role = roles.get(&row.id).copied()?;
            let enabled = personal_enabled(&preferences, row.id);
            Some(Visible { row, role, enabled })
        })
        .collect())
}

pub async fn row_for(call: &Call, id: Uuid) -> Result<Visible> {
    visible(call)
        .await?
        .into_iter()
        .find(|entry| entry.row.id == id)
        .ok_or_else(|| anyhow::anyhow!("there is no such MCP server"))
}

/// The server a tool call names, if this person may use it and has it switched on.
pub async fn find_enabled(call: &Call, name: &str) -> Result<server::Model> {
    if call.user.is_none() || call.access < Access::User {
        anyhow::bail!("no MCP servers are available in this conversation");
    }
    let wanted = name.trim().to_lowercase();
    visible(call)
        .await?
        .into_iter()
        .find(|entry| entry.row.name.to_lowercase() == wanted && entry.enabled)
        .map(|entry| entry.row)
        .ok_or_else(|| anyhow::anyhow!("there is no enabled MCP server `{name}` for this person"))
}

/// A slug pi accepts as a server name: `[A-Za-z0-9_-]`, unique in the session.
pub fn slug(name: &str, taken: &mut Vec<String>) -> String {
    let mut base: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    while base.contains("--") {
        base = base.replace("--", "-");
    }
    let base = base.trim_matches('-');
    let mut candidate = if base.is_empty() {
        "mcp".to_owned()
    } else {
        base.chars().take(48).collect()
    };
    let mut index = 2;
    while taken.iter().any(|used| used == &candidate) {
        candidate = format!("{}-{index}", base.chars().take(44).collect::<String>());
        index += 1;
    }
    taken.push(candidate.clone());
    candidate
}

// ---------------------------------------------------------------- the panel's shapes

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolView {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub schema: Value,
}

pub fn tools_of(row: &server::Model) -> Vec<ToolView> {
    row.tools
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let name = item["name"].as_str()?.to_owned();
                    Some(ToolView {
                        name,
                        description: item["description"].as_str().unwrap_or_default().to_owned(),
                        schema: if item["schema"].is_null() {
                            icarus_plugin_api::empty_schema()
                        } else {
                            item["schema"].clone()
                        },
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerView {
    pub id: Uuid,
    pub name: String,
    pub description: String,
    pub transport: String,
    pub auth: String,
    pub url: String,
    pub command: String,
    pub args: Vec<String>,
    pub header_name: String,
    pub prefix: String,
    pub role: ObjectRole,
    pub enabled: bool,
    /// OAuth: this person's grant exists and can still be used (or refreshed).
    pub authorized: bool,
    /// OAuth: this person has a stored grant, even if it has expired and cannot be refreshed.
    pub has_grant: bool,
    /// The last four characters of the shared bearer token, when there is one.
    pub token_hint: Option<String>,
    pub tools: Vec<ToolView>,
    pub can_edit: bool,
    pub can_delete: bool,
    pub can_share: bool,
}

pub fn args_of(row: &server::Model) -> Vec<String> {
    row.args
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

pub async fn view(call: &Call, entry: &Visible) -> Result<ServerView> {
    let row = &entry.row;
    let user = call.user_id()?;
    let editable = entry.role.can_write();
    let credentials = if row.auth == "oauth" {
        read_oauth(call, row.id, user).await?
    } else {
        None
    };
    let has_grant = credentials.is_some();
    let authorized = credentials
        .is_some_and(|credentials| credentials.fresh() || credentials.refresh_token.is_some());
    let token_hint = if row.auth == "bearer" {
        call.secrets()?
            .hints()
            .await?
            .get(&bearer_key(row.id))
            .cloned()
    } else {
        None
    };
    Ok(ServerView {
        id: row.id,
        name: row.name.clone(),
        description: row.description.clone(),
        transport: row.transport.clone(),
        auth: row.auth.clone(),
        url: row.url.clone(),
        command: row.command.clone(),
        args: args_of(row),
        header_name: row.header_name.clone(),
        prefix: row.prefix.clone(),
        role: entry.role,
        enabled: entry.enabled,
        authorized,
        has_grant,
        token_hint,
        tools: tools_of(row),
        can_edit: editable,
        can_delete: editable,
        can_share: entry.role.can_share(),
    })
}

pub async fn views(call: &Call) -> Result<Vec<ServerView>> {
    let entries = visible(call).await?;
    let mut out = Vec::with_capacity(entries.len());
    for entry in &entries {
        out.push(view(call, entry).await?);
    }
    Ok(out)
}

// ---------------------------------------------------------------- reading and writing tokens

pub async fn read_bearer(call: &Call, id: Uuid) -> Result<Option<String>> {
    call.secrets()?.get(&bearer_key(id)).await
}

pub async fn write_bearer(call: &Call, id: Uuid, token: &str) -> Result<()> {
    call.secrets()?.put(&bearer_key(id), token).await
}

pub async fn read_oauth(call: &Call, id: Uuid, user: Uuid) -> Result<Option<OAuthCredentials>> {
    let Some(raw) = call.secrets()?.get(&oauth_key(id, user)).await? else {
        return Ok(None);
    };
    Ok(serde_json::from_str(&raw).ok())
}

pub async fn write_oauth(
    call: &Call,
    id: Uuid,
    user: Uuid,
    credentials: &OAuthCredentials,
) -> Result<()> {
    let raw = serde_json::to_string(credentials)?;
    call.secrets()?.put(&oauth_key(id, user), &raw).await
}

/// Remove this person's OAuth grant on one server. Other people's grants and the server row stay.
pub async fn clear_oauth(call: &Call, id: Uuid, user: Uuid) -> Result<()> {
    call.secrets()?.remove(&oauth_key(id, user)).await
}

// ---------------------------------------------------------------- the form

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerWrite {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub transport: String,
    #[serde(default)]
    pub auth: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub command: String,
    /// The arguments as the form writes them: one string, split on whitespace.
    #[serde(default)]
    pub args: String,
    #[serde(default)]
    pub header_name: String,
    #[serde(default)]
    pub prefix: String,
    /// A new bearer token; empty keeps the stored one.
    #[serde(default)]
    pub token: String,
}

/// The normalized row values, before validation against the stored one.
pub struct Normalized {
    pub name: String,
    pub description: String,
    pub transport: String,
    pub auth: String,
    pub url: String,
    pub command: String,
    pub args: Vec<String>,
    pub header_name: String,
    pub prefix: String,
    pub token: Option<String>,
}

pub fn normalize(write: &ServerWrite) -> Result<Normalized> {
    let name = write.name.trim().to_owned();
    if name.is_empty() {
        anyhow::bail!("the name is required");
    }
    if name.chars().count() > 80 {
        anyhow::bail!("the name is longer than 80 characters");
    }
    if name.eq_ignore_ascii_case("tools") {
        anyhow::bail!("the name `Tools` is reserved for the built-in tool collection");
    }
    let transport = match write.transport.trim() {
        "" | "http" => "http",
        "stdin" => "stdin",
        other => anyhow::bail!("unknown transport `{other}`"),
    };
    let auth = match write.auth.trim() {
        "" | "none" => "none",
        "bearer" => "bearer",
        "oauth" => "oauth",
        other => anyhow::bail!("unknown authorization `{other}`"),
    };
    if transport == "http" {
        crate::client::endpoint(write.url.trim(), "the server URL")
            .map_err(|error| anyhow::anyhow!("{error}"))?;
    }
    let command = write.command.trim().to_owned();
    if transport == "stdin" && command.is_empty() {
        anyhow::bail!("a stdin server needs a command");
    }
    let token = {
        let token = write.token.trim();
        (auth == "bearer" && !token.is_empty()).then(|| token.to_owned())
    };
    Ok(Normalized {
        name,
        description: write.description.trim().to_owned(),
        transport: transport.to_owned(),
        auth: auth.to_owned(),
        url: if transport == "http" {
            write.url.trim().to_owned()
        } else {
            String::new()
        },
        command: if transport == "stdin" {
            command
        } else {
            String::new()
        },
        args: if transport == "stdin" {
            write.args.split_whitespace().map(str::to_owned).collect()
        } else {
            Vec::new()
        },
        header_name: if write.header_name.trim().is_empty() {
            "Authorization".to_owned()
        } else {
            write.header_name.trim().to_owned()
        },
        prefix: write.prefix.trim().to_owned(),
        token,
    })
}

/// The error the database gives for a taken name is the page's one useful validation message.
pub fn unique_error(error: &sea_orm::DbErr) -> Option<String> {
    let text = error.to_string();
    text.contains("server_name")
        .then(|| "a server with this name already exists".to_owned())
}

pub async fn insert(call: &Call, normalized: Normalized) -> Result<server::Model> {
    let now = Utc::now();
    let row = server::ActiveModel {
        id: Set(Uuid::new_v4()),
        owner_id: Set(call.user_id()?),
        name: Set(normalized.name),
        description: Set(normalized.description),
        transport: Set(normalized.transport),
        auth: Set(normalized.auth),
        url: Set(normalized.url),
        command: Set(normalized.command),
        args: Set(json!(normalized.args)),
        header_name: Set(normalized.header_name),
        prefix: Set(normalized.prefix),
        tools: Set(json!([])),
        created_at: Set(now),
        updated_at: Set(now),
    };
    let row = match row.insert(call.db.conn()).await {
        Ok(model) => model,
        Err(error) => {
            return Err(anyhow::anyhow!(
                "{}",
                unique_error(&error).unwrap_or_else(|| error.to_string())
            ));
        }
    };
    call.objects.own(OBJECT_KIND, row.id).await?;
    Ok(row)
}

pub async fn update(
    call: &Call,
    row: &server::Model,
    normalized: Normalized,
) -> Result<server::Model> {
    let mut active: server::ActiveModel = row.clone().into();
    active.name = Set(normalized.name);
    active.description = Set(normalized.description);
    active.transport = Set(normalized.transport);
    active.auth = Set(normalized.auth);
    active.url = Set(normalized.url);
    active.command = Set(normalized.command);
    active.args = Set(json!(normalized.args));
    active.header_name = Set(normalized.header_name);
    active.prefix = Set(normalized.prefix);
    active.updated_at = Set(Utc::now());
    match active.update(call.db.conn()).await {
        Ok(model) => Ok(model),
        Err(error) => Err(anyhow::anyhow!(
            "{}",
            unique_error(&error).unwrap_or_else(|| error.to_string())
        )),
    }
}

/// Store this person's personal switch. It never touches the sharing grants.
pub async fn set_enabled(call: &Call, server_id: Uuid, enabled: bool) -> Result<bool> {
    let user = call.user_id()?;
    let existing = server_preference::Entity::find()
        .filter(server_preference::Column::ServerId.eq(server_id))
        .filter(server_preference::Column::UserId.eq(user))
        .one(call.db.conn())
        .await?;
    match existing {
        Some(row) => {
            let mut active: server_preference::ActiveModel = row.into();
            active.enabled = Set(enabled);
            active.update(call.db.conn()).await?;
        }
        None => {
            server_preference::ActiveModel {
                server_id: Set(server_id),
                user_id: Set(user),
                enabled: Set(enabled),
            }
            .insert(call.db.conn())
            .await?;
        }
    }
    Ok(enabled)
}

pub async fn set_tools(call: &Call, id: Uuid, tools: &[ToolView]) -> Result<()> {
    let Some(row) = Entity::find_by_id(id).one(call.db.conn()).await? else {
        return Ok(());
    };
    let mut active: server::ActiveModel = row.into();
    active.tools = Set(serde_json::to_value(tools)?);
    active.update(call.db.conn()).await?;
    Ok(())
}

pub async fn remove(call: &Call, id: Uuid) -> Result<()> {
    Entity::delete_by_id(id).exec(call.db.conn()).await?;
    call.objects.forget(OBJECT_KIND, id).await?;
    Ok(())
}
