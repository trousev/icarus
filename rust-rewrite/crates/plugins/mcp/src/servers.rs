//! The rows, their access rules and the panel's view of them.
//!
//! One server has one audience (`user`, `group` or `system`) and one switch. The switch is
//! global on purpose: turning a shared server on turns it on for everyone it is shared with.
//! What stays personal is OAuth: a token belongs to one person even when the server belongs to
//! a group, because the authorization server grants it to that person.

use chrono::Utc;
use icarus_plugin_api::{Access, Call, GroupRef, Result};
use sea_orm::{ActiveModelTrait, EntityTrait, QueryOrder, Set};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::entity::server::{self, Entity};

pub const USER: &str = "user";
pub const GROUP: &str = "group";
pub const SYSTEM: &str = "system";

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

/// Whether the row is shown to this person at all.
pub fn visible(row: &server::Model, user: Uuid, groups: &[Uuid]) -> bool {
    if row.owner_id == user {
        return true;
    }
    match row.target_kind.as_str() {
        USER => row.target_id == Some(user),
        GROUP => row.target_id.is_some_and(|id| groups.contains(&id)),
        SYSTEM => true,
        _ => false,
    }
}

/// Who may rewrite the row: its author, the group's members, and administrators for a global
/// server. A member of the group may change the token or keep it as it is; nobody may read it.
pub fn may_edit(row: &server::Model, user: Uuid, groups: &[Uuid], access: Access) -> bool {
    if row.owner_id == user {
        return true;
    }
    match row.target_kind.as_str() {
        GROUP => row.target_id.is_some_and(|id| groups.contains(&id)),
        SYSTEM => access >= Access::Admin,
        _ => false,
    }
}

/// Which audiences this person may choose at all.
fn may_target(kind: &str, id: Option<Uuid>, user: Uuid, groups: &[Uuid], access: Access) -> bool {
    match kind {
        USER => id == Some(user) || id.is_none(),
        GROUP => id.is_some_and(|id| groups.contains(&id)),
        SYSTEM => access >= Access::Admin,
        _ => false,
    }
}

fn group_ids(groups: &[GroupRef]) -> Vec<Uuid> {
    groups.iter().map(|group| group.id).collect()
}

/// Every server this person may see, and the groups used for the decision.
pub async fn visible_servers(call: &Call) -> Result<(Vec<server::Model>, Vec<GroupRef>)> {
    let user = call.user_id()?;
    let groups = call.objects.groups().await?;
    let ids = group_ids(&groups);
    let rows = Entity::find()
        .order_by_asc(server::Column::Name)
        .all(call.db.conn())
        .await?;
    Ok((
        rows.into_iter()
            .filter(|row| visible(row, user, &ids))
            .collect(),
        groups,
    ))
}

/// The server a tool call names, if this person may use it and it is switched on.
pub async fn find_enabled(call: &Call, name: &str) -> Result<server::Model> {
    if call.user.is_none() || call.access < Access::User {
        anyhow::bail!("no MCP servers are available in this conversation");
    }
    let (rows, _) = visible_servers(call).await?;
    let wanted = name.trim().to_lowercase();
    rows.into_iter()
        .find(|row| row.name.to_lowercase() == wanted && row.enabled)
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
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessView {
    pub kind: String,
    pub id: Option<Uuid>,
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
    pub access: AccessView,
    pub enabled: bool,
    /// OAuth: this person's grant exists and can still be used (or refreshed).
    pub authorized: bool,
    /// The last four characters of the shared bearer token, when there is one.
    pub token_hint: Option<String>,
    pub tools: Vec<ToolView>,
    pub can_edit: bool,
    pub can_delete: bool,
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

pub async fn view(call: &Call, row: &server::Model, groups: &[Uuid]) -> Result<ServerView> {
    let user = call.user_id()?;
    let editable = may_edit(row, user, groups, call.access);
    let authorized = if row.auth == "oauth" {
        read_oauth(call, row.id, user)
            .await?
            .is_some_and(|credentials| credentials.fresh() || credentials.refresh_token.is_some())
    } else {
        false
    };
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
        access: AccessView {
            kind: row.target_kind.clone(),
            id: row.target_id,
        },
        enabled: row.enabled,
        authorized,
        token_hint,
        tools: tools_of(row),
        can_edit: editable,
        can_delete: editable,
    })
}

pub async fn views(call: &Call) -> Result<Vec<ServerView>> {
    let (rows, groups) = visible_servers(call).await?;
    let ids = group_ids(&groups);
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(view(call, row, &ids).await?);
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

// ---------------------------------------------------------------- the form

#[derive(Clone, Debug, Deserialize)]
pub struct AccessWrite {
    pub kind: String,
    #[serde(default)]
    pub id: Option<Uuid>,
}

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
    pub access: AccessWrite,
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
    pub target_kind: String,
    pub target_id: Option<Uuid>,
}

pub fn normalize(call: &Call, write: &ServerWrite, groups: &[GroupRef]) -> Result<Normalized> {
    let user = call.user_id()?;
    let name = write.name.trim().to_owned();
    if name.is_empty() {
        anyhow::bail!("the name is required");
    }
    if name.chars().count() > 80 {
        anyhow::bail!("the name is longer than 80 characters");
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
        let url = write.url.trim();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            anyhow::bail!("the server URL must start with http:// or https://");
        }
        if url::Url::parse(url).is_err() {
            anyhow::bail!("the server URL is not a URL");
        }
    }
    let command = write.command.trim().to_owned();
    if transport == "stdin" && command.is_empty() {
        anyhow::bail!("a stdin server needs a command");
    }
    let kind = match write.access.kind.trim() {
        "" | "user" => USER,
        "group" => GROUP,
        "system" => SYSTEM,
        other => anyhow::bail!("unknown access level `{other}`"),
    };
    let target_id = match kind {
        USER => Some(user),
        GROUP => Some(
            write
                .access
                .id
                .ok_or_else(|| anyhow::anyhow!("choose a group"))?,
        ),
        _ => None,
    };
    let group_ids: Vec<Uuid> = groups.iter().map(|group| group.id).collect();
    if !may_target(kind, target_id, user, &group_ids, call.access) {
        anyhow::bail!("this person cannot share a server with that audience");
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
        target_kind: kind.to_owned(),
        target_id,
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
        target_kind: Set(normalized.target_kind),
        target_id: Set(normalized.target_id),
        enabled: Set(true),
        tools: Set(json!([])),
        created_at: Set(now),
        updated_at: Set(now),
    };
    match row.insert(call.db.conn()).await {
        Ok(model) => Ok(model),
        Err(error) => Err(anyhow::anyhow!(
            "{}",
            unique_error(&error).unwrap_or_else(|| error.to_string())
        )),
    }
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
    active.target_kind = Set(normalized.target_kind);
    active.target_id = Set(normalized.target_id);
    active.updated_at = Set(Utc::now());
    match active.update(call.db.conn()).await {
        Ok(model) => Ok(model),
        Err(error) => Err(anyhow::anyhow!(
            "{}",
            unique_error(&error).unwrap_or_else(|| error.to_string())
        )),
    }
}

pub async fn set_enabled(call: &Call, row: &server::Model, enabled: bool) -> Result<server::Model> {
    let mut active: server::ActiveModel = row.clone().into();
    active.enabled = Set(enabled);
    active.updated_at = Set(Utc::now());
    Ok(active.update(call.db.conn()).await?)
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
    Ok(())
}

/// The tools as the model reads them in the prompt: `name — description`, one per line.
pub fn catalog(row: &server::Model) -> Option<String> {
    let tools = tools_of(row);
    (!tools.is_empty()).then(|| {
        tools
            .iter()
            .map(|tool| {
                if tool.description.is_empty() {
                    format!("  - {}", tool.name)
                } else {
                    format!("  - {}: {}", tool.name, tool.description)
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    })
}
