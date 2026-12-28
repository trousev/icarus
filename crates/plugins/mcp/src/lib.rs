//! MCP: the servers the agent may use, shared through the engine's object access model.
//!
//! The connection is the service's, not pi's: MCP tools run in Rust, so a call can wait for the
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
    ABI, Access, Call, Capability, LinkPrompt, LinkRequest, LinkState, Manifest, Migration,
    PageDef, Plugin, Result, RouteHost, SessionFile, ToolCollection, ToolInfo, ToolOut,
    ToolVisibility, empty_schema,
};
use serde_json::{Value, json};

use crate::{
    auth::Outcome,
    entity::server,
    servers::{OAuthCredentials, ToolView},
};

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
    version: "0.2.0",
    description: "Servers that give the agent their own tools and data, shared through object access.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Schema,
        Capability::Secrets,
        Capability::Tools,
        Capability::Ui,
        Capability::Session,
        Capability::Interactions,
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

const SERVER_PERSONAL_ACCESS: &str = "create table server_preference (
    server_id uuid not null references server(id) on delete cascade,
    user_id uuid not null references app_user(id) on delete cascade,
    enabled boolean not null default true,
    primary key (server_id, user_id)
);
insert into server_preference (server_id, user_id, enabled)
select s.id, u.id, false
from server s
join app_user u on (
    s.owner_id = u.id
    or s.target_kind = 'system'
    or (s.target_kind = 'user' and s.target_id = u.id)
    or (s.target_kind = 'group' and exists (
        select 1 from public.group_member gm
        where gm.group_id = s.target_id and gm.user_id = u.id
    ))
)
where s.enabled = false;
alter table server drop column target_kind, drop column target_id, drop column enabled";

const WAIT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug)]
enum WaitOutcome {
    Authorized(Box<OAuthCredentials>),
    Cancelled,
    Abandoned,
    Timeout,
}

async fn await_sign_in(
    mut receiver: tokio::sync::oneshot::Receiver<Outcome>,
    prompt: Option<&std::sync::Arc<dyn LinkPrompt>>,
    timeout: Duration,
) -> WaitOutcome {
    if let Some(prompt) = prompt {
        tokio::select! {
            result = &mut receiver => match result {
                Ok(Outcome::Authorized(credentials)) => WaitOutcome::Authorized(credentials),
                Ok(Outcome::Cancelled) => WaitOutcome::Cancelled,
                Err(_) => WaitOutcome::Abandoned,
            },
            _ = prompt.cancelled() => WaitOutcome::Cancelled,
            _ = tokio::time::sleep(timeout) => WaitOutcome::Timeout,
        }
    } else {
        match tokio::time::timeout(timeout, &mut receiver).await {
            Ok(Ok(Outcome::Authorized(credentials))) => WaitOutcome::Authorized(credentials),
            Ok(Ok(Outcome::Cancelled)) => WaitOutcome::Cancelled,
            Ok(Err(_)) => WaitOutcome::Abandoned,
            Err(_) => WaitOutcome::Timeout,
        }
    }
}

/// Start an OAuth flow and attach it to a waiting call, if there is one.
pub(crate) async fn begin_flow(
    auth: &auth::Auth,
    call: &Call,
    row: &server::Model,
    user: uuid::Uuid,
    wait: Option<uuid::Uuid>,
    origin: &str,
) -> Result<(String, String)> {
    let stored = servers::read_oauth(call, row.id, user).await?;
    let flow = oauth::start(row, origin, stored.as_ref()).await?;
    let state = flow.state.clone();
    let url = flow.url.clone();
    auth.add_flow(flow, user, row.id, wait);
    Ok((state, url))
}

async fn wait_for(env: &routes::Env, call: &Call, row: &server::Model) -> Result<String> {
    let user = call.user_id()?;
    let generation = env.auth.generation(user, row.id);
    let (wait_id, receiver) = env.auth.wait(
        user,
        call.chat.as_ref().map(|chat| chat.id),
        row.id,
        &row.name,
    );
    let mut flow_state = None;
    let mut prompt: Option<Arc<dyn LinkPrompt>> = None;
    if let Some(interactions) = call.interactions.as_ref()
        && interactions.can_present().await
    {
        let Some(origin) = call.panel_url.as_deref() else {
            env.auth.remove_wait(wait_id);
            anyhow::bail!(
                "the external panel URL is not configured, so Telegram cannot open the OAuth sign-in"
            );
        };
        let (state, url) = match begin_flow(&env.auth, call, row, user, Some(wait_id), origin).await
        {
            Ok(started) => started,
            Err(error) => {
                env.auth.remove_wait(wait_id);
                return Err(error);
            }
        };
        match interactions
            .present_link(LinkRequest {
                subject: row.name.clone(),
                url,
            })
            .await
        {
            Ok(Some(found)) => {
                flow_state = Some(state);
                prompt = Some(found);
            }
            Ok(None) => {
                env.auth.drop_flow(&state);
            }
            Err(error) => {
                env.auth.remove_wait(wait_id);
                env.auth.drop_flow(&state);
                return Err(error);
            }
        }
    }
    match await_sign_in(receiver, prompt.as_ref(), WAIT).await {
        WaitOutcome::Authorized(credentials) => {
            let access_token = credentials.access_token.clone();
            let wrote = env
                .auth
                .write_if_current(user, row.id, Some(generation), async {
                    servers::write_oauth(call, row.id, user, &credentials).await
                })
                .await?;
            if !wrote {
                if let Some(prompt) = prompt.as_ref() {
                    prompt.finish(LinkState::Cancelled).await;
                }
                anyhow::bail!("the MCP sign-in was cancelled because the person signed out");
            }
            if let Some(prompt) = prompt.as_ref() {
                prompt.finish(LinkState::SignedIn).await;
            }
            Ok(access_token)
        }
        WaitOutcome::Cancelled => {
            env.auth.remove_wait(wait_id);
            if let Some(state) = flow_state.as_deref() {
                env.auth.drop_flow(state);
            }
            if let Some(prompt) = prompt.as_ref() {
                prompt.finish(LinkState::Cancelled).await;
            }
            anyhow::bail!("the person cancelled the MCP authorization")
        }
        WaitOutcome::Abandoned => {
            env.auth.remove_wait(wait_id);
            if let Some(state) = flow_state.as_deref() {
                env.auth.drop_flow(state);
            }
            if let Some(prompt) = prompt.as_ref() {
                prompt.finish(LinkState::Failed).await;
            }
            anyhow::bail!("the MCP authorization was abandoned")
        }
        WaitOutcome::Timeout => {
            env.auth.remove_wait(wait_id);
            if let Some(state) = flow_state.as_deref() {
                env.auth.drop_flow(state);
            }
            if let Some(prompt) = prompt.as_ref() {
                prompt.finish(LinkState::Expired).await;
            }
            anyhow::bail!("the MCP authorization timed out")
        }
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
            let generation = env.auth.generation(user, row.id);
            if let Some(credentials) = servers::read_oauth(call, row.id, user).await? {
                if credentials.fresh() {
                    return Ok(Some(credentials.access_token));
                }
                if credentials.refresh_token.is_some()
                    && let Ok(refreshed) = oauth::refresh(&credentials).await
                {
                    let wrote = env
                        .auth
                        .write_if_current(user, row.id, Some(generation), async {
                            servers::write_oauth(call, row.id, user, &refreshed).await
                        })
                        .await?;
                    if !wrote {
                        anyhow::bail!(
                            "the MCP sign-in was cancelled because the person signed out"
                        );
                    }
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
    let generation = env.auth.generation(user, row.id);
    if let Some(credentials) = servers::read_oauth(call, row.id, user).await?
        && credentials.refresh_token.is_some()
        && let Ok(refreshed) = oauth::refresh(&credentials).await
    {
        let wrote = env
            .auth
            .write_if_current(user, row.id, Some(generation), async {
                servers::write_oauth(call, row.id, user, &refreshed).await
            })
            .await?;
        if !wrote {
            anyhow::bail!("the MCP sign-in was cancelled because the person signed out");
        }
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

fn slugs_for(rows: &[&server::Model]) -> Vec<String> {
    let mut taken = Vec::new();
    rows.iter()
        .map(|row| servers::slug(&row.name, &mut taken))
        .collect()
}

fn qualified(slug: &str, tool: &str) -> String {
    format!("mcp__{slug}__{tool}")
}

fn tools_for(_row: &server::Model, slug: &str, tools: &[ToolView]) -> Vec<ToolInfo> {
    tools
        .iter()
        .map(|tool| ToolInfo {
            name: qualified(slug, &tool.name),
            description: tool.description.clone(),
            schema: if tool.schema.is_null() {
                empty_schema()
            } else {
                tool.schema.clone()
            },
            plugin: "mcp",
        })
        .collect()
}

fn is_oauth_http(row: &server::Model) -> bool {
    row.transport == "http" && row.auth == "oauth"
}

/// The sign-out tool sits inside the server's own collection. A server that already announces a
/// `sign_out` keeps its tool: Icarus uses the next free name.
fn sign_out_raw(row: &server::Model) -> String {
    let announced = servers::tools_of(row);
    let mut candidate = "sign_out".to_owned();
    if !announced.iter().any(|tool| tool.name == candidate) {
        return candidate;
    }
    let mut index = 2;
    loop {
        candidate = format!("icarus_sign_out_{index}");
        if !announced.iter().any(|tool| tool.name == candidate) {
            return candidate;
        }
        index += 1;
    }
}

fn sign_out_tool(row: &server::Model, slug: &str) -> ToolInfo {
    let name = qualified(slug, &sign_out_raw(row));
    let description = format!(
        "Sign out of the `{}` MCP server for the current person: clears their stored OAuth grant without deleting the server or changing its other tools. Use it directly when the person asks to sign out or to switch accounts on this server; signing out is reversible and does not ask for confirmation.",
        row.name
    );
    ToolInfo {
        name,
        description,
        schema: empty_schema(),
        plugin: "mcp",
    }
}

fn collection_description(row: &server::Model, slug: &str) -> String {
    if !is_oauth_http(row) {
        return row.description.clone();
    }
    let tool = qualified(slug, &sign_out_raw(row));
    let hint = format!("OAuth; sign out: `{tool}`.");
    if row.description.trim().is_empty() {
        hint
    } else {
        format!("{} {hint}", row.description.trim())
    }
}

fn collection_for(row: &server::Model, slug: &str) -> ToolCollection {
    let cached = servers::tools_of(row);
    let mut tools = if row.transport == "http" {
        tools_for(row, slug, &cached)
    } else {
        Vec::new()
    };
    if is_oauth_http(row) {
        tools.push(sign_out_tool(row, slug));
    }
    let mut collection = ToolCollection::new(
        row.name.clone(),
        collection_description(row, slug),
        ToolVisibility::Brief,
        tools,
        "mcp",
    );
    collection.needs_probe = row.transport == "http" && cached.is_empty();
    collection
}

fn collections_for(rows: &[&server::Model]) -> Vec<ToolCollection> {
    let slugs = slugs_for(rows);
    rows.iter()
        .zip(slugs.iter())
        .map(|(row, slug)| collection_for(row, slug))
        .collect()
}

async fn sign_out(env: &routes::Env, call: &Call, row: &server::Model) -> Result<ToolOut> {
    if call.private {
        return Ok(ToolOut::error(
            "this is a private conversation: MCP sign-out is unavailable",
        ));
    }
    if call.access < Access::User || call.user.is_none() {
        return Ok(ToolOut::error(
            "no MCP servers are available in this conversation",
        ));
    }
    if !is_oauth_http(row) {
        return Ok(ToolOut::error(format!(
            "the MCP server `{}` does not use a personal OAuth sign-in",
            row.name
        )));
    }
    let user = call.user_id()?;
    let had_grant = servers::read_oauth(call, row.id, user).await?.is_some();
    env.auth
        .sign_out(user, row.id, servers::clear_oauth(call, row.id, user))
        .await?;
    if had_grant {
        Ok(ToolOut::text(format!(
            "Signed out of the MCP server `{}` for the current person. The stored OAuth grant was removed; a different account can sign in again from the MCP page.",
            row.name
        )))
    } else {
        Ok(ToolOut::text(format!(
            "You were not signed in to the MCP server `{}`; there is no stored OAuth grant to clear.",
            row.name
        )))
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
            Migration::new("0004_server_personal_access", SERVER_PERSONAL_ACCESS),
        ]
    }

    fn pages(&self) -> Vec<PageDef> {
        vec![PageDef::user("mcp")]
    }

    fn router(&self) -> Option<Router<RouteHost>> {
        Some(routes::router(self.env.clone()))
    }

    async fn tool_collections(&self, call: &Call) -> Vec<ToolCollection> {
        if call.private || call.access < Access::User || call.user.is_none() {
            return Vec::new();
        }
        let Ok(entries) = servers::visible(call).await else {
            return Vec::new();
        };
        let rows: Vec<&server::Model> = entries
            .iter()
            .filter(|entry| entry.enabled)
            .map(|entry| &entry.row)
            .collect();
        collections_for(&rows)
    }

    async fn describe_collection(
        &self,
        call: &Call,
        collection_name: &str,
    ) -> Result<Option<ToolCollection>> {
        if call.private || call.access < Access::User || call.user.is_none() {
            return Ok(None);
        }
        let entries = servers::visible(call).await?;
        let rows: Vec<&server::Model> = entries
            .iter()
            .filter(|entry| entry.enabled)
            .map(|entry| &entry.row)
            .collect();
        let wanted = collection_name.trim().to_lowercase();
        let Some(index) = rows
            .iter()
            .position(|row| row.name.to_lowercase() == wanted)
        else {
            return Ok(None);
        };
        let row = rows[index];
        let slugs = slugs_for(&rows);
        let slug = &slugs[index];
        if row.transport == "http" && servers::tools_of(row).is_empty() {
            let probed = list_tools(&self.env, call, row).await?;
            // The probe persisted the announced tools; use them for the sign-out name too, so a
            // server announcing `sign_out` keeps its own tool.
            let mut fresh = row.clone();
            fresh.tools = serde_json::to_value(&probed)?;
            let mut tools = tools_for(&fresh, slug, &probed);
            if is_oauth_http(&fresh) {
                tools.push(sign_out_tool(&fresh, slug));
            }
            return Ok(Some(ToolCollection::new(
                fresh.name.clone(),
                collection_description(&fresh, slug),
                ToolVisibility::Brief,
                tools,
                "mcp",
            )));
        }
        Ok(Some(collection_for(row, slug)))
    }

    async fn call_collection_tool(
        &self,
        call: &Call,
        tool_name: &str,
        arguments: Value,
    ) -> Result<Option<ToolOut>> {
        if !tool_name.starts_with("mcp__") {
            return Ok(None);
        }
        if call.private || call.access < Access::User || call.user.is_none() {
            return Ok(Some(ToolOut::error(
                "no MCP servers are available in this conversation",
            )));
        }
        let entries = servers::visible(call).await?;
        let rows: Vec<&server::Model> = entries
            .iter()
            .filter(|entry| entry.enabled)
            .map(|entry| &entry.row)
            .collect();
        let slugs = slugs_for(&rows);
        for (row, slug) in rows.iter().zip(slugs.iter()) {
            if row.transport != "http" {
                continue;
            }
            let prefix = format!("mcp__{slug}__");
            let Some(raw) = tool_name.strip_prefix(&prefix) else {
                continue;
            };
            if is_oauth_http(row) && raw == sign_out_raw(row) {
                return Ok(Some(sign_out(&self.env, call, row).await?));
            }
            return match call_tool(&self.env, call, row, raw, arguments).await {
                Ok(text) => Ok(Some(ToolOut::text(text))),
                Err(error) => Ok(Some(ToolOut::error(format!("{error:#}")))),
            };
        }
        Ok(None)
    }

    async fn session_files(&self, call: &Call) -> Result<Vec<SessionFile>> {
        if call.private {
            return Ok(Vec::new());
        }
        let Ok(entries) = servers::visible(call).await else {
            return Ok(Vec::new());
        };
        let enabled: Vec<&server::Model> = entries
            .iter()
            .filter(|entry| entry.enabled)
            .map(|entry| &entry.row)
            .collect();
        let slugs = slugs_for(&enabled);
        let mut entries = serde_json::Map::new();
        for (row, name) in enabled
            .iter()
            .zip(slugs.iter())
            .filter(|(row, _)| row.transport == "stdin")
        {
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
            entries.insert(name.clone(), entry);
        }
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let content = json!({ "mcpServers": entries }).to_string();
        Ok(vec![SessionFile::new("mcp.json", content)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::sync::{oneshot, watch};

    fn row(auth: &str, tools: Value) -> server::Model {
        let now = chrono::Utc::now();
        server::Model {
            id: uuid::Uuid::nil(),
            owner_id: uuid::Uuid::nil(),
            name: "GitLab".to_owned(),
            description: "Projects.".to_owned(),
            transport: "http".to_owned(),
            auth: auth.to_owned(),
            url: "https://gitlab.example/mcp".to_owned(),
            command: String::new(),
            args: json!([]),
            header_name: "Authorization".to_owned(),
            prefix: "Bearer".to_owned(),
            tools,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn sign_out_name_never_shadows_an_announced_tool() {
        let plain = row("oauth", json!([]));
        assert_eq!(sign_out_raw(&plain), "sign_out");
        let taken = row(
            "oauth",
            json!([
                {"name": "sign_out"},
                {"name": "icarus_sign_out_2"}
            ]),
        );
        assert_eq!(sign_out_raw(&taken), "icarus_sign_out_3");
    }

    #[test]
    fn oauth_collection_exposes_sign_out_and_asks_for_a_probe() {
        let oauth = row("oauth", json!([]));
        let collection = collection_for(&oauth, "gitlab");
        assert!(collection.needs_probe);
        assert!(collection.description.contains("mcp__gitlab__sign_out"));
        let names: Vec<&str> = collection
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        assert_eq!(names, vec!["mcp__gitlab__sign_out"]);

        let bearer = row("bearer", json!([]));
        let collection = collection_for(&bearer, "gitlab");
        assert!(collection.needs_probe);
        assert!(!collection.description.contains("sign_out"));
        assert!(collection.tools.is_empty());

        let cached = row(
            "none",
            json!([{"name": "ping", "description": "Answers pong"}]),
        );
        let collection = collection_for(&cached, "gitlab");
        assert!(!collection.needs_probe);
        assert_eq!(collection.tools.len(), 1);
    }

    struct FakePrompt {
        receiver: watch::Receiver<Option<bool>>,
        finished: Arc<Mutex<Vec<LinkState>>>,
    }

    #[icarus_plugin_api::async_trait]
    impl LinkPrompt for FakePrompt {
        async fn cancelled(&self) {
            let mut receiver = self.receiver.clone();
            loop {
                if receiver.borrow().is_some() {
                    return;
                }
                if receiver.changed().await.is_err() {
                    return;
                }
            }
        }

        async fn finish(&self, state: LinkState) {
            self.finished.lock().unwrap().push(state);
        }
    }

    struct Fake {
        prompt: Arc<dyn LinkPrompt>,
        cancel: watch::Sender<Option<bool>>,
        finished: Arc<Mutex<Vec<LinkState>>>,
    }

    fn fake_prompt() -> Fake {
        let (tx, rx) = watch::channel(None);
        let finished = Arc::new(Mutex::new(Vec::new()));
        Fake {
            prompt: Arc::new(FakePrompt {
                receiver: rx,
                finished: finished.clone(),
            }),
            cancel: tx,
            finished,
        }
    }

    #[tokio::test]
    async fn a_cancelled_channel_prompt_ends_the_wait() {
        let fake = fake_prompt();
        fake.cancel.send(Some(true)).unwrap();
        let (_tx, rx) = oneshot::channel();
        let result = await_sign_in(rx, Some(&fake.prompt), Duration::from_secs(1)).await;
        assert!(matches!(result, WaitOutcome::Cancelled));
        fake.prompt.finish(LinkState::Cancelled).await;
        assert_eq!(*fake.finished.lock().unwrap(), vec![LinkState::Cancelled]);
    }

    #[tokio::test]
    async fn timeout_asks_the_channel_prompt_to_close() {
        let fake = fake_prompt();
        let (_tx, rx) = oneshot::channel();
        let result = await_sign_in(rx, Some(&fake.prompt), Duration::from_millis(20)).await;
        assert!(matches!(result, WaitOutcome::Timeout));
        fake.prompt.finish(LinkState::Expired).await;
        assert_eq!(*fake.finished.lock().unwrap(), vec![LinkState::Expired]);
    }

    #[tokio::test]
    async fn an_authorized_callback_resumes_the_wait() {
        let fake = fake_prompt();
        let (tx, rx) = oneshot::channel();
        tx.send(Outcome::Authorized(Box::default())).unwrap();
        let result = await_sign_in(rx, Some(&fake.prompt), Duration::from_secs(1)).await;
        assert!(matches!(result, WaitOutcome::Authorized(_)));
    }
}
