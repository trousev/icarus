//! MCP: the servers the agent may use, shared with a person, a group or everyone.
//!
//! The connection is the service's, not pi's: `mcp_call` runs in Rust, so a call can wait for the
//! person to sign in and then continue as if nothing happened. OAuth belongs to one person even
//! when the server belongs to a group; a bearer token belongs to the server and travels with it.

pub mod auth;
pub mod client;
pub mod entity;
pub mod oauth;
pub mod routes;
pub mod servers;

use std::{sync::Arc, time::Duration};

use axum::Router;
use icarus_plugin_api::{
    ABI, Access, Call, Capability, JsonSchema, Manifest, Migration, PageDef, Plugin, PromptPart,
    Result, RouteHost, Section, SessionFile, Tool, ToolOut, schema_of,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{auth::Outcome, entity::server, servers::ToolView};

pub struct Mcp {
    env: Arc<routes::Env>,
}

impl Default for Mcp {
    fn default() -> Self {
        Self::new()
    }
}

impl Mcp {
    pub fn new() -> Self {
        Self {
            env: Arc::new(routes::Env {
                auth: auth::Auth::default(),
            }),
        }
    }
}

static MANIFEST: Manifest = Manifest {
    id: "mcp",
    name: "MCP",
    version: "0.1.0",
    description: "Servers that give the agent their own tools and data, shared with a person, a group or everyone.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Schema,
        Capability::Secrets,
        Capability::Tools,
        Capability::Prompt(PromptPart::Context),
        Capability::Ui,
        Capability::Session,
    ],
};

const CREATE_SERVER: &str = "create table server (
    id uuid primary key,
    owner_id uuid not null references app_user(id) on delete cascade,
    name text not null,
    description text not null default '',
    transport text not null default 'http',
    auth text not null default 'none',
    url text not null default '',
    command text not null default '',
    args jsonb not null default '[]'::jsonb,
    header_name text not null default 'Authorization',
    prefix text not null default 'Bearer',
    target_kind text not null default 'user',
    target_id uuid,
    enabled boolean not null default true,
    tools jsonb not null default '[]'::jsonb,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now()
)";

const INDEX_SERVER_NAME: &str = "create unique index server_name on server (lower(name))";
const INDEX_SERVER_TARGET: &str = "create index server_target on server (target_kind, target_id)";

const WAIT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Deserialize, JsonSchema)]
struct ToolsArgs {
    /// The server's name exactly as the MCP list shows it.
    server: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct CallArgs {
    /// The server's name exactly as the MCP list shows it.
    server: String,
    /// The tool name, as `mcp_tools` returned it.
    tool: String,
    /// The arguments object the tool's schema describes; `{}` when it takes none.
    #[serde(default)]
    arguments: serde_json::Map<String, Value>,
}

async fn wait_for(env: &routes::Env, call: &Call, row: &server::Model) -> Result<String> {
    let user = call.user_id()?;
    let (_, receiver) = env.auth.wait(
        user,
        call.chat.as_ref().map(|chat| chat.id),
        row.id,
        &row.name,
    );
    match tokio::time::timeout(WAIT, receiver).await {
        Ok(Ok(Outcome::Authorized(credentials))) => {
            servers::write_oauth(call, row.id, user, &credentials).await?;
            Ok(credentials.access_token)
        }
        Ok(Ok(Outcome::Cancelled)) => anyhow::bail!("the person cancelled the MCP authorization"),
        Ok(Err(_)) => anyhow::bail!("the MCP authorization was abandoned"),
        Err(_) => anyhow::bail!("the MCP authorization timed out"),
    }
}

/// The token this call uses, waiting for the person when there is nothing usable yet.
async fn token_for(env: &routes::Env, call: &Call, row: &server::Model) -> Result<Option<String>> {
    match row.auth.as_str() {
        "none" => Ok(None),
        "bearer" => {
            let token = servers::read_bearer(call, row.id).await?;
            match token {
                Some(token) => Ok(Some(token)),
                None => Err(anyhow::anyhow!(
                    "the MCP server is set to use a bearer token, but no token is stored"
                )),
            }
        }
        "oauth" => {
            let user = call.user_id()?;
            if let Some(credentials) = servers::read_oauth(call, row.id, user).await? {
                if credentials.fresh() {
                    return Ok(Some(credentials.access_token));
                }
                if credentials.refresh_token.is_some()
                    && let Ok(refreshed) = oauth::refresh(&credentials).await
                {
                    servers::write_oauth(call, row.id, user, &refreshed).await?;
                    return Ok(Some(refreshed.access_token));
                }
            }
            wait_for(env, call, row).await.map(Some)
        }
        other => Err(anyhow::anyhow!("unknown MCP authorization `{other}`")),
    }
}

/// A rejected token means the server wants a new grant: refresh once, then wait for a person.
async fn oauth_retry(env: &routes::Env, call: &Call, row: &server::Model) -> Result<String> {
    let user = call.user_id()?;
    if let Some(credentials) = servers::read_oauth(call, row.id, user).await?
        && credentials.refresh_token.is_some()
        && let Ok(refreshed) = oauth::refresh(&credentials).await
    {
        servers::write_oauth(call, row.id, user, &refreshed).await?;
        return Ok(refreshed.access_token);
    }
    wait_for(env, call, row).await
}

async fn list_tools(env: &routes::Env, call: &Call, row: &server::Model) -> Result<Vec<ToolView>> {
    if row.transport == "stdin" {
        anyhow::bail!(
            "the server `{}` runs in the conversation container; its tools are already in the tool list",
            row.name
        );
    }
    let token = token_for(env, call, row).await?;
    let probe = match client::probe(row, token.as_deref()).await {
        Ok(probe) => probe,
        Err(client::ClientError::Auth) => {
            let token = oauth_retry(env, call, row).await?;
            client::probe(row, Some(&token))
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))?
        }
        Err(error) => return Err(anyhow::anyhow!("{error}")),
    };
    servers::set_tools(call, row.id, &probe.tools).await?;
    Ok(probe.tools)
}

async fn call_tool(
    env: &routes::Env,
    call: &Call,
    row: &server::Model,
    tool: &str,
    arguments: Value,
) -> Result<String> {
    let token = token_for(env, call, row).await?;
    match client::call(row, token.as_deref(), tool, arguments.clone()).await {
        Ok(text) => Ok(text),
        Err(client::ClientError::Auth) => {
            let token = oauth_retry(env, call, row).await?;
            client::call(row, Some(&token), tool, arguments)
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))
        }
        Err(error) => Err(anyhow::anyhow!("{error}")),
    }
}

#[icarus_plugin_api::async_trait]
impl Plugin for Mcp {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![
            Migration::new("0001_create_server", CREATE_SERVER),
            Migration::new("0002_server_name_index", INDEX_SERVER_NAME),
            Migration::new("0003_server_target_index", INDEX_SERVER_TARGET),
        ]
    }

    fn pages(&self) -> Vec<PageDef> {
        vec![PageDef::user("mcp")]
    }

    fn router(&self) -> Option<Router<RouteHost>> {
        Some(routes::router(self.env.clone()))
    }

    fn tools(&self) -> Vec<Tool> {
        let list_env = self.env.clone();
        let call_env = self.env.clone();
        vec![
            Tool::write(
                "mcp_tools",
                "List the tools of an MCP server. Call it before `mcp_call` when the server's tools are not in the prompt.",
            )
            .schema(schema_of::<ToolsArgs>())
            .handle(move |args: ToolsArgs, call: Call| {
                let env = list_env.clone();
                async move {
                    let row = match servers::find_enabled(&call, &args.server).await {
                        Ok(row) => row,
                        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
                    };
                    match list_tools(&env, &call, &row).await {
                        Ok(tools) if tools.is_empty() => Ok(ToolOut::text(format!(
                            "The MCP server `{}` announced no tools.",
                            row.name
                        ))),
                        Ok(tools) => {
                            let mut text = format!("Tools of `{}`:\n", row.name);
                            for tool in tools {
                                text.push_str(&format!("- {}: {}\n", tool.name, tool.description));
                            }
                            Ok(ToolOut::text(text))
                        }
                        Err(error) => Ok(ToolOut::error(format!("{error:#}"))),
                    }
                }
            }),
            Tool::write(
                "mcp_call",
                "Call a tool on an MCP server. Use the server name from the MCP list and the tool name `mcp_tools` returned.",
            )
            .schema(schema_of::<CallArgs>())
            .handle(move |args: CallArgs, call: Call| {
                let env = call_env.clone();
                async move {
                    let row = match servers::find_enabled(&call, &args.server).await {
                        Ok(row) => row,
                        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
                    };
                    if row.transport == "stdin" {
                        return Ok(ToolOut::error(format!(
                            "the server `{}` runs in the conversation container; call its `mcp__` tools directly",
                            row.name
                        )));
                    }
                    match call_tool(
                        &env,
                        &call,
                        &row,
                        &args.tool,
                        Value::Object(args.arguments),
                    )
                    .await
                    {
                        Ok(text) => Ok(ToolOut::text(text)),
                        Err(error) => Ok(ToolOut::error(format!("{error:#}"))),
                    }
                }
            }),
        ]
    }

    async fn prompt(&self, call: &Call) -> Vec<Section> {
        if call.private || call.access < Access::User || call.user.is_none() {
            return Vec::new();
        }
        let Ok((rows, _)) = servers::visible_servers(call).await else {
            return Vec::new();
        };
        let rows: Vec<&server::Model> = rows
            .iter()
            .filter(|row| row.enabled && row.transport == "http")
            .collect();
        if rows.is_empty() {
            return Vec::new();
        }
        let mut text = String::from(
            "The person may use these remote MCP servers. Ask for their tools with `mcp_tools` when the list is not given, then call them through `mcp_call` with the server name and the tool name; never invent a tool name.\n",
        );
        for row in rows {
            text.push_str(&format!("\n- {}:", row.name));
            if !row.description.is_empty() {
                text.push(' ');
                text.push_str(&row.description);
            }
            match servers::catalog(row) {
                Some(tools) => {
                    text.push('\n');
                    text.push_str(&tools);
                }
                None => text.push_str(" (tools not known yet: call `mcp_tools`)"),
            }
        }
        vec![Section::context("MCP servers", text).order(30)]
    }

    async fn session_files(&self, call: &Call) -> Result<Vec<SessionFile>> {
        if call.private {
            return Ok(Vec::new());
        }
        let Ok((rows, _)) = servers::visible_servers(call).await else {
            return Ok(Vec::new());
        };
        let mut taken = Vec::new();
        let mut entries = serde_json::Map::new();
        for row in rows
            .iter()
            .filter(|row| row.enabled && row.transport == "stdin")
        {
            let name = servers::slug(&row.name, &mut taken);
            let mut entry = json!({
                "command": row.command,
                "args": servers::args_of(row),
            });
            let description = [row.name.as_str(), row.description.as_str()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(": ");
            if !description.is_empty() {
                entry["description"] = Value::String(description);
            }
            entries.insert(name, entry);
        }
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let content = json!({ "mcpServers": entries }).to_string();
        Ok(vec![SessionFile::new("mcp.json", content)])
    }
}
