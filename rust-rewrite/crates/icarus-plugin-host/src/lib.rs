//! The plugin host: what turns a list of compiled crates into an installation's AI behaviour.
//!
//! The host owns the parts that must not be a plugin: the registry and its validation, the
//! activation switch, migrations, the assembled prompt, the tool registry, the per-session
//! manifest for pi, the events and the jobs. A plugin sees the world through
//! [`icarus_plugin_api::Call`] and nothing else.

pub mod engine;
pub mod migrations;
pub mod registry;
pub mod settings;

use std::{
    any::Any,
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use anyhow::Context;
use axum::Router;
use axum::http::HeaderMap;
use chrono::Utc;
use icarus_core::Access;
use icarus_plugin_api::{
    Call, Capability, ChatRef, Db, Event, Extension, Job, Manifest, Model, Prompt, PromptPart,
    Result, RouteError, RouteHost, Secrets, Section, SessionFile, SettingDef, Settings, Tool,
    ToolInfo, ToolOut, UserRef,
};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    engine::{Engine, ModelDoor, SecretsDoor},
    registry::{Registered, Registry},
};

/// What the service builds once and hands to every turn.
pub struct Host {
    pub(crate) registry: Registry,
    pub(crate) db: DatabaseConnection,
    pub(crate) engine: Arc<dyn Engine>,
    enabled: RwLock<HashMap<&'static str, bool>>,
    /// Bridge tokens: one per running conversation, revoked when the container stops.
    tokens: RwLock<HashMap<String, Uuid>>,
}

/// What a pi container needs at start: the prompt it snapshots, the tool set, the volatile
/// context, and the plugin extensions with their environment.
#[derive(Clone, Debug)]
pub struct Session {
    pub prompt: String,
    pub prompt_hash: String,
    /// The tools the bridge registers and activates: name, description and schema.
    pub tool_defs: Vec<ToolInfo>,
    pub tools: Vec<String>,
    /// Per-turn text appended to the last user message, never to the system prompt.
    pub context: String,
    pub extensions: Vec<Extension>,
    pub env: Vec<(String, String)>,
    /// Files a plugin wrote into the agent directory (`mcp.json`): written by the service at
    /// container start, not by an extension.
    pub files: Vec<SessionFile>,
}

impl Session {
    /// The file the bridge reads at load, so the first turn needs no call to the service.
    pub fn json(&self) -> String {
        json!({
            "promptHash": self.prompt_hash,
            "prompt": self.prompt,
            "toolDefs": self.tool_defs,
            "tools": self.tools,
            "context": self.context,
        })
        .to_string()
    }
}

/// The answer to `POST /internal/turn`: the prompt only when the bridge's copy is stale.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub prompt_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    pub tools: Vec<String>,
    /// Declared tools and their schemas: a plugin switched on mid-conversation is registered
    /// here, so a tool toggle does not need a new container.
    pub tool_defs: Vec<ToolInfo>,
    pub context: String,
}

impl Host {
    /// Build and validate. Nothing is deployed or started yet: that is [`Host::start`].
    pub fn new(
        db: DatabaseConnection,
        engine: Arc<dyn Engine>,
        plugins: Vec<Box<dyn icarus_plugin_api::Plugin>>,
    ) -> anyhow::Result<Arc<Self>> {
        let registry = Registry::build(plugins)?;
        Ok(Arc::new(Self {
            registry,
            db,
            engine,
            enabled: RwLock::new(HashMap::new()),
            tokens: RwLock::new(HashMap::new()),
        }))
    }

    /// Deploy every schema, read the switch, then start the plugins that are on, in dependency
    /// order. Safe to call once. A plugin without a `plugin_state` row is off: switching it on
    /// in the panel is the only way to enable it.
    pub async fn start(self: &Arc<Self>) -> anyhow::Result<()> {
        migrations::apply(&self.db, &self.registry).await?;
        self.load_state().await?;
        self.prepare_dirs().await?;
        for index in self.registry.order.clone() {
            let plugin = &self.registry.plugins[index];
            if !self.enabled(plugin.id()) {
                continue;
            }
            let api: Arc<dyn icarus_plugin_api::HostApi> = self.clone();
            plugin
                .plugin
                .start(api)
                .await
                .with_context(|| format!("starting plugin `{}`", plugin.id()))?;
        }
        Ok(())
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    pub fn db(&self) -> &DatabaseConnection {
        &self.db
    }

    pub fn engine(&self) -> &Arc<dyn Engine> {
        &self.engine
    }

    pub fn manifests(&self) -> Vec<&'static Manifest> {
        self.registry
            .plugins
            .iter()
            .map(|plugin| plugin.manifest())
            .collect()
    }

    pub fn enabled(&self, id: &str) -> bool {
        self.enabled
            .read()
            .map(|map| map.get(id).copied().unwrap_or(false))
            .unwrap_or(false)
    }

    /// The reason the administrator cannot switch it off, if there is one.
    pub fn blocked_reason(&self, id: &str) -> Option<String> {
        let dependents: Vec<&str> = self
            .registry
            .dependents(id)
            .into_iter()
            .filter(|dependent| self.enabled(dependent))
            .collect();
        (!dependents.is_empty()).then(|| format!("still needed by {}", dependents.join(", ")))
    }

    /// The switch, with its closure: turning a plugin on turns its requirements on; turning one
    /// off is refused while an enabled plugin needs it.
    pub async fn set_enabled(
        self: &Arc<Self>,
        id: &str,
        enabled: bool,
        actor: Option<Uuid>,
    ) -> anyhow::Result<()> {
        let plugin = self
            .registry
            .by_id(id)
            .ok_or_else(|| anyhow::anyhow!("there is no plugin `{id}`"))?;
        let mut changed: Vec<usize> = Vec::new();
        if enabled {
            collect_requirements(&self.registry, plugin.index, &mut changed);
        } else {
            let dependents = self.enabled_dependents(plugin.index);
            if !dependents.is_empty() {
                let names: Vec<&str> = dependents
                    .iter()
                    .map(|index| self.registry.plugins[*index].id())
                    .collect();
                anyhow::bail!(
                    "`{id}` is still needed by {}: switch them off first",
                    names.join(", ")
                );
            }
            changed.push(plugin.index);
        }
        for index in changed {
            let plugin = &self.registry.plugins[index];
            let was_on = self.enabled(plugin.id());
            self.write_state(plugin.id(), enabled, actor).await?;
            if let Ok(mut map) = self.enabled.write() {
                map.insert(plugin.id(), enabled);
            }
            // A plugin switched on after startup starts now: `start` is where a plugin resolves
            // the APIs of its requirements.
            if enabled && !was_on {
                let api: Arc<dyn icarus_plugin_api::HostApi> = self.clone();
                plugin
                    .plugin
                    .start(api)
                    .await
                    .with_context(|| format!("starting plugin `{}`", plugin.id()))?;
            }
        }
        Ok(())
    }

    async fn write_state(
        &self,
        id: &str,
        enabled: bool,
        actor: Option<Uuid>,
    ) -> anyhow::Result<()> {
        self.db
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "insert into plugin_state (plugin_id, enabled, changed_at, changed_by)
                 values ($1, $2, now(), $3)
                 on conflict (plugin_id) do update
                 set enabled = excluded.enabled, changed_at = now(), changed_by = excluded.changed_by",
                [id.to_owned().into(), enabled.into(), actor.into()],
            ))
            .await?;
        Ok(())
    }

    async fn load_state(&self) -> anyhow::Result<()> {
        let rows = self
            .db
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                "select plugin_id, enabled from plugin_state".to_owned(),
            ))
            .await?;
        let mut stored: HashMap<String, bool> = HashMap::new();
        for row in rows {
            let id: String = row.try_get("", "plugin_id")?;
            let enabled: bool = row.try_get("", "enabled")?;
            stored.insert(id, enabled);
        }
        let mut map = HashMap::new();
        for plugin in &self.registry.plugins {
            let manifest = plugin.manifest();
            let enabled = stored.get(manifest.id).copied().unwrap_or(false);
            map.insert(manifest.id, enabled);
        }
        *self
            .enabled
            .write()
            .map_err(|_| anyhow::anyhow!("the activation lock is poisoned"))? = map;
        Ok(())
    }

    /// The plugin directories exist before any handler asks for one.
    async fn prepare_dirs(&self) -> anyhow::Result<()> {
        for plugin in &self.registry.plugins {
            if plugin.manifest().has(Capability::Files) {
                tokio::fs::create_dir_all(self.plugin_dir(plugin.manifest())).await?;
            }
        }
        Ok(())
    }

    fn plugin_dir(&self, manifest: &Manifest) -> PathBuf {
        self.engine.data_dir().join("plugins").join(manifest.id)
    }

    /// A `Call` for one plugin: the caller, their settings, and the doors it declared.
    pub async fn call(
        &self,
        plugin: &str,
        user: Option<UserRef>,
        access: Access,
        chat: Option<ChatRef>,
    ) -> anyhow::Result<Call> {
        let index = self
            .registry
            .index_of(plugin)
            .ok_or_else(|| anyhow::anyhow!("there is no plugin `{plugin}`"))?;
        self.call_index(index, user, access, chat).await
    }

    pub(crate) async fn call_index(
        &self,
        index: usize,
        user: Option<UserRef>,
        access: Access,
        chat: Option<ChatRef>,
    ) -> anyhow::Result<Call> {
        let plugin = &self.registry.plugins[index];
        let manifest = plugin.manifest();
        let groups = match &user {
            Some(user) => self.engine.groups_of(user.id).await?,
            None => Vec::new(),
        };
        let settings = settings::resolve(
            &self.db,
            manifest.id,
            &plugin.settings,
            user.as_ref().map(|user| user.id),
            &groups,
            self.engine.as_ref(),
        )
        .await?;
        let files = manifest
            .has(Capability::Files)
            .then(|| self.plugin_dir(manifest));
        if let Some(dir) = &files {
            tokio::fs::create_dir_all(dir).await?;
        }
        let secrets: Option<Arc<dyn Secrets>> = manifest.has(Capability::Secrets).then(|| {
            Arc::new(SecretsDoor {
                engine: self.engine.clone(),
                plugin: manifest.id,
                user: user.as_ref().map(|user| user.id),
            }) as Arc<dyn Secrets>
        });
        let model: Option<Arc<dyn Model>> = manifest.has(Capability::Model).then(|| {
            Arc::new(ModelDoor {
                engine: self.engine.clone(),
                plugin: manifest.id,
            }) as Arc<dyn Model>
        });
        Ok(Call {
            plugin: manifest.id,
            user: user.clone(),
            access,
            chat,
            db: Db::new(self.db.clone(), manifest.schema()),
            objects: self.engine.objects(user.as_ref(), access),
            settings: Arc::new(settings),
            files,
            secrets,
            model,
        })
    }

    /// The declared settings of a plugin, for the panel form.
    pub fn setting_defs(&self, id: &str) -> &[SettingDef] {
        self.registry
            .by_id(id)
            .map(|plugin| plugin.settings.as_slice())
            .unwrap_or_default()
    }

    /// This person's resolved settings of a plugin, for the panel to show.
    pub async fn settings_for(&self, id: &str, user: Option<&UserRef>) -> anyhow::Result<Settings> {
        let index = self
            .registry
            .index_of(id)
            .ok_or_else(|| anyhow::anyhow!("there is no plugin `{id}`"))?;
        let plugin = &self.registry.plugins[index];
        let groups = match user {
            Some(user) => self.engine.groups_of(user.id).await?,
            None => Vec::new(),
        };
        settings::resolve(
            &self.db,
            plugin.manifest().id,
            &plugin.settings,
            user.map(|user| user.id),
            &groups,
            self.engine.as_ref(),
        )
        .await
    }

    /// Write one declared setting; the caller already decided that this person may.
    pub async fn write_setting(
        &self,
        id: &str,
        key: &str,
        scope: icarus_plugin_api::ScopeKind,
        scope_id: Option<Uuid>,
        value: &Value,
        actor: Option<Uuid>,
    ) -> anyhow::Result<()> {
        let index = self
            .registry
            .index_of(id)
            .ok_or_else(|| anyhow::anyhow!("there is no plugin `{id}`"))?;
        let plugin = &self.registry.plugins[index];
        let def = plugin
            .settings
            .iter()
            .find(|def| def.key == key)
            .ok_or_else(|| anyhow::anyhow!("plugin `{id}` declares no setting `{key}`"))?;
        if def.kind == icarus_plugin_api::SettingKind::Secret {
            let text = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("a secret is a string"))?;
            self.engine
                .put_secret(plugin.manifest().id, key, actor, text)
                .await?;
            return Ok(());
        }
        settings::write(&self.db, plugin.manifest().id, def, scope, scope_id, value).await
    }

    /// The prompt for one turn, assembled from every enabled plugin in dependency order.
    pub async fn prompt(
        &self,
        user: Option<UserRef>,
        access: Access,
        chat: Option<ChatRef>,
    ) -> anyhow::Result<Prompt> {
        let mut sections: Vec<(usize, Section)> = Vec::new();
        for position in 0..self.registry.order.len() {
            let index = self.registry.order[position];
            let plugin = &self.registry.plugins[index];
            if !self.enabled(plugin.id()) {
                continue;
            }
            let call = self
                .call_index(index, user.clone(), access, chat.clone())
                .await?;
            for section in plugin.plugin.prompt(&call).await {
                if !plugin.manifest().has(Capability::Prompt(section.part)) {
                    tracing::warn!(
                        plugin = plugin.id(),
                        "a prompt section was dropped: the part is not declared"
                    );
                    continue;
                }
                sections.push((position, section));
            }
        }
        sections.sort_by_key(|(position, section)| (*position, section.order));

        let mut prompt = Prompt::default();
        for (_, section) in sections {
            match section.part {
                PromptPart::Soul => prompt.soul.push(section),
                PromptPart::Context => prompt.context.push(section),
                PromptPart::Rules => prompt.rules.push(section),
            }
        }
        // The language is a profile setting the engine already owns, so the rule is the engine's
        // and comes before every plugin rule (D12).
        if let Some(user) = &user {
            prompt.rules.insert(0, language_rule(&user.language));
        }
        prompt.tools = self.tool_catalog(access);
        Ok(prompt)
    }

    /// The tools this level may call: the prompt says what they do, the bridge declares them.
    fn tool_catalog(&self, access: Access) -> Vec<ToolInfo> {
        let mut tools = Vec::new();
        for plugin in &self.registry.plugins {
            if !self.enabled(plugin.id()) {
                continue;
            }
            for tool in &plugin.tools {
                if tool.min_access > access {
                    continue;
                }
                tools.push(ToolInfo {
                    name: tool.name.to_owned(),
                    description: tool.description.to_owned(),
                    schema: tool.schema.clone(),
                    plugin: plugin.id(),
                });
            }
        }
        tools
    }

    pub fn tool(&self, name: &str) -> Option<(&Registered, &Tool)> {
        let index = *self.registry.tool_owner.get(name)?;
        let plugin = &self.registry.plugins[index];
        plugin
            .tools
            .iter()
            .find(|tool| tool.name == name)
            .map(|tool| (plugin, tool))
    }

    /// Run a tool as this caller. The bridge answers pi with the text either way.
    pub async fn call_tool(
        &self,
        name: &str,
        args: Value,
        user: Option<UserRef>,
        access: Access,
        chat: Option<ChatRef>,
    ) -> anyhow::Result<ToolOut> {
        let (plugin, tool) = self
            .tool(name)
            .ok_or_else(|| anyhow::anyhow!("there is no tool `{name}`"))?;
        if !self.enabled(plugin.id()) {
            anyhow::bail!(
                "the plugin `{}` that owns `{name}` is switched off",
                plugin.id()
            );
        }
        if tool.min_access > access {
            anyhow::bail!(
                "`{name}` needs the access level `{}`",
                tool.min_access.role()
            );
        }
        let call = self.call_index(plugin.index, user, access, chat).await?;
        tool.call(args, call).await
    }

    /// Everything a pi container needs, and the file the bridge seeds itself from.
    pub async fn prepare_session(
        &self,
        user: Option<UserRef>,
        access: Access,
        chat: Option<ChatRef>,
        agent_dir: &Path,
    ) -> anyhow::Result<Session> {
        let mut session = self.session(user.clone(), access, chat.clone()).await?;
        tokio::fs::create_dir_all(agent_dir.join("extensions")).await?;
        tokio::fs::write(agent_dir.join("session.json"), session.json())
            .await
            .context("writing session.json")?;
        for extension in &session.extensions {
            let path = agent_dir.join("extensions").join(extension.file);
            tokio::fs::write(&path, extension.source)
                .await
                .with_context(|| format!("writing the pi extension {}", path.display()))?;
        }
        // Session files come after the manifest and the extensions: a plugin that configures the
        // harness through a file (`mcp.json`) is asked for that file once per container, for the
        // person the container is for.
        for index in self.registry.order.clone() {
            let plugin = &self.registry.plugins[index];
            if !self.enabled(plugin.id()) || !plugin.manifest().has(Capability::Session) {
                continue;
            }
            let call = self
                .call_index(index, user.clone(), access, chat.clone())
                .await?;
            for file in plugin.plugin.session_files(&call).await? {
                if file.path.is_empty()
                    || file.path.starts_with('/')
                    || file.path.split('/').any(|part| part == "..")
                {
                    anyhow::bail!(
                        "plugin `{}` wants the session file `{}`, which is outside the agent directory",
                        plugin.id(),
                        file.path
                    );
                }
                let path = agent_dir.join(file.path);
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                tokio::fs::write(&path, &file.content)
                    .await
                    .with_context(|| format!("writing the session file {}", path.display()))?;
                session.files.push(file);
            }
        }
        Ok(session)
    }

    pub async fn session(
        &self,
        user: Option<UserRef>,
        access: Access,
        chat: Option<ChatRef>,
    ) -> anyhow::Result<Session> {
        let mut prompt = self.prompt(user.clone(), access, chat).await?;
        let mut extensions: Vec<(&'static str, Extension)> = Vec::new();
        let mut env = Vec::new();
        for plugin in &self.registry.plugins {
            if !self.enabled(plugin.id()) {
                continue;
            }
            if !plugin.extensions.is_empty() {
                extensions.extend(
                    plugin
                        .extensions
                        .iter()
                        .cloned()
                        .map(|extension| (plugin.id(), extension)),
                );
                // D14: the extension reads its settings once, at load.
                let settings = self.settings_for(plugin.id(), user.as_ref()).await?;
                let mut object = serde_json::Map::new();
                for (key, value) in settings.as_map() {
                    let declared = plugin
                        .settings
                        .iter()
                        .find(|def| def.key == key)
                        .is_some_and(|def| def.kind != icarus_plugin_api::SettingKind::Secret);
                    if !declared {
                        continue;
                    }
                    object.insert(key.clone(), value.clone());
                    if let Some(text) = value.as_str() {
                        env.push((
                            icarus_plugin_api::settings::setting_env(plugin.manifest(), key),
                            text.to_owned(),
                        ));
                    } else {
                        env.push((
                            icarus_plugin_api::settings::setting_env(plugin.manifest(), key),
                            value.to_string(),
                        ));
                    }
                }
                env.push((
                    icarus_plugin_api::settings::settings_env(plugin.manifest()),
                    Value::Object(object).to_string(),
                ));
            }
        }
        // The bridge registers the Rust tools; a TypeScript tool registers itself in its
        // extension, so the host only puts it into the catalog and the active set. A null schema
        // is the marker: nothing to register over the bridge.
        let mut tools = prompt.tool_names();
        for (owner, extension) in &extensions {
            for (name, description) in extension.tools {
                if tools.iter().any(|known| known == name) {
                    continue;
                }
                tools.push((*name).to_owned());
                prompt.tools.push(ToolInfo {
                    name: (*name).to_owned(),
                    description: (*description).to_owned(),
                    schema: Value::Null,
                    plugin: owner,
                });
            }
        }
        let tool_defs: Vec<ToolInfo> = prompt
            .tools
            .iter()
            .filter(|tool| !tool.schema.is_null())
            .cloned()
            .collect();
        Ok(Session {
            prompt_hash: prompt.hash(),
            prompt: prompt.render(),
            tool_defs,
            tools,
            context: volatile_context(),
            extensions: extensions
                .into_iter()
                .map(|(_, extension)| extension)
                .collect(),
            env,
            files: Vec::new(),
        })
    }

    /// The bridge's per-run call: the prompt only when the copy it sent is stale.
    pub async fn turn(&self, chat_id: Uuid, bridge_hash: &str) -> anyhow::Result<Turn> {
        let chat = self
            .engine
            .chat(chat_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("there is no chat {chat_id}"))?;
        let user = self.engine.user(chat.owner_id).await?;
        let access = user
            .as_ref()
            .map(|user| user.access)
            .unwrap_or(Access::Admin);
        let session = self.session(user, access, Some(chat)).await?;
        let stale = session.prompt_hash != bridge_hash;
        Ok(Turn {
            prompt_hash: session.prompt_hash,
            prompt: stale.then_some(session.prompt),
            tools: session.tools,
            tool_defs: session.tool_defs,
            context: session.context,
        })
    }

    /// The events of one turn, in dependency order. A failing handler is logged, never fatal.
    pub async fn emit(
        &self,
        event: &Event,
        user: Option<UserRef>,
        access: Access,
        chat: Option<ChatRef>,
    ) -> anyhow::Result<()> {
        for index in self.registry.order.clone() {
            let plugin = &self.registry.plugins[index];
            if !self.enabled(plugin.id()) || !plugin.manifest().has(Capability::Events) {
                continue;
            }
            let call = self
                .call_index(index, user.clone(), access, chat.clone())
                .await?;
            if let Err(error) = plugin.plugin.event(event, &call).await {
                tracing::error!(
                    plugin = plugin.id(),
                    event = event.kind(),
                    error = %error,
                    "plugin event handler"
                );
            }
        }
        Ok(())
    }

    /// One background task per job of every compiled plugin. A switched-off plugin's job ticks
    /// and does nothing, so switching it on needs no restart.
    pub fn spawn_jobs(self: &Arc<Self>) {
        for plugin in &self.registry.plugins {
            for (position, job) in plugin.jobs.iter().enumerate() {
                let host = self.clone();
                let index = plugin.index;
                let interval = job.interval;
                let name = job.name;
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(interval).await;
                        let plugin = &host.registry.plugins[index];
                        if !host.enabled(plugin.id()) {
                            continue;
                        }
                        let Some(job) = plugin.jobs.get(position) else {
                            break;
                        };
                        let call = match host.call_index(index, None, Access::Admin, None).await {
                            Ok(call) => call,
                            Err(error) => {
                                tracing::error!(job = name, error = %error, "job call");
                                continue;
                            }
                        };
                        if let Err(error) = job.tick(call).await {
                            tracing::error!(job = name, error = %error, "plugin job");
                        }
                    }
                });
            }
        }
    }

    /// The bridge token of a conversation: the container mounts one private channel.
    pub fn issue_token(&self, chat: Uuid) -> String {
        let token = Uuid::new_v4().simple().to_string() + &Uuid::new_v4().simple().to_string();
        if let Ok(mut tokens) = self.tokens.write() {
            tokens.insert(token.clone(), chat);
        }
        token
    }

    pub fn chat_of_token(&self, token: &str) -> Option<Uuid> {
        self.tokens
            .read()
            .ok()
            .and_then(|tokens| tokens.get(token).copied())
    }

    pub fn revoke_token(&self, token: &str) {
        if let Ok(mut tokens) = self.tokens.write() {
            tokens.remove(token);
        }
    }

    fn enabled_dependents(&self, index: usize) -> Vec<usize> {
        // Transitive: everything that needs it, directly or through another plugin.
        let mut out = Vec::new();
        for other in &self.registry.plugins {
            if !self.enabled(other.id()) {
                continue;
            }
            if reaches(
                &self.registry,
                other.index,
                self.registry.plugins[index].id(),
            ) {
                out.push(other.index);
            }
        }
        out
    }
}

#[async_trait::async_trait]
impl icarus_plugin_api::HostApi for Host {
    fn manifests(&self) -> Vec<&'static Manifest> {
        Host::manifests(self)
    }

    fn enabled(&self, id: &str) -> bool {
        Host::enabled(self, id)
    }

    fn api(&self, id: &str) -> Option<&dyn Any> {
        let plugin = self.registry.by_id(id)?;
        if !self.enabled(plugin.id()) {
            return None;
        }
        plugin.plugin.api()
    }

    async fn setting(&self, plugin: &str, key: &str) -> Result<Value> {
        let settings = self
            .settings_for(plugin, None)
            .await
            .map_err(|error| anyhow::anyhow!("settings of `{plugin}`: {error:#}"))?;
        Ok(settings.get(key).cloned().unwrap_or(Value::Null))
    }

    fn db(&self) -> &DatabaseConnection {
        &self.db
    }
}

/// The plugin plus everything it requires, requirements first.
fn collect_requirements(registry: &Registry, index: usize, out: &mut Vec<usize>) {
    if out.contains(&index) {
        return;
    }
    for required in registry.plugins[index].manifest().requires {
        if let Some(next) = registry.index_of(required) {
            collect_requirements(registry, next, out);
        }
    }
    out.push(index);
}

/// Whether `from` needs `target`, directly or through another plugin.
fn reaches(registry: &Registry, from: usize, target: &str) -> bool {
    for required in registry.plugins[from].manifest().requires {
        if *required == target {
            return true;
        }
        if let Some(next) = registry.index_of(required)
            && reaches(registry, next, target)
        {
            return true;
        }
    }
    false
}

fn language_rule(language: &str) -> Section {
    let (title, body) = match language {
        "ru" => ("Language", "Answer in Russian."),
        _ => ("Language", "Answer in English."),
    };
    Section::rules(title, body)
}

/// Per-turn text, appended to the last user message and never to the system prompt: the same
/// prefix every turn is what keeps the provider cache warm.
fn volatile_context() -> String {
    format!("Now: {}", Utc::now().format("%A, %-d %B %Y, %H:%M UTC"))
}

/// The panel's view of one plugin: what exists, what it may do and whether it is on.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginView {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub version: &'static str,
    pub enabled: bool,
    pub requires: Vec<&'static str>,
    pub capabilities: Vec<String>,
    pub pages: Vec<PageView>,
    pub tools: Vec<String>,
    pub settings: Vec<SettingView>,
    /// Why the administrator cannot switch it off, when that is the case.
    pub blocked: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageView {
    pub id: &'static str,
    pub min_access: &'static str,
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingView {
    pub key: &'static str,
    pub name: &'static str,
    pub kind: &'static str,
    pub scopes: Vec<&'static str>,
    pub options: Vec<&'static str>,
    pub value: Value,
}

impl Host {
    pub fn view(&self) -> Vec<PluginView> {
        self.registry
            .plugins
            .iter()
            .map(|plugin| {
                let manifest = plugin.manifest();
                PluginView {
                    id: manifest.id,
                    name: manifest.name,
                    description: manifest.description,
                    version: manifest.version,
                    enabled: self.enabled(manifest.id),
                    requires: manifest.requires.to_vec(),
                    capabilities: manifest
                        .capabilities
                        .iter()
                        .map(|capability| capability_label(*capability))
                        .collect(),
                    pages: plugin
                        .pages
                        .iter()
                        .map(|page| PageView {
                            id: page.id,
                            min_access: page.min_access.role(),
                        })
                        .collect(),
                    tools: plugin
                        .tools
                        .iter()
                        .map(|tool| tool.name.to_owned())
                        .chain(
                            plugin
                                .extensions
                                .iter()
                                .flat_map(|extension| extension.tools.iter().map(|(name, _)| *name))
                                .map(str::to_owned),
                        )
                        .collect(),
                    settings: Vec::new(),
                    blocked: self.blocked_reason(manifest.id),
                }
            })
            .collect()
    }

    /// The settings form of one plugin, with the values this person resolves to.
    pub async fn settings_view(
        &self,
        id: &str,
        user: Option<&UserRef>,
    ) -> anyhow::Result<Vec<SettingView>> {
        let defs = self.setting_defs(id);
        let settings = self.settings_for(id, user).await?;
        Ok(defs
            .iter()
            .map(|def| SettingView {
                key: def.key,
                name: def.name,
                kind: def.kind.slug(),
                scopes: def.scopes.iter().map(|scope| scope.slug()).collect(),
                options: def.options.to_vec(),
                value: settings.get(def.key).cloned().unwrap_or(Value::Null),
            })
            .collect())
    }

    /// The plugin routers, already stated: the service nests each at
    /// `/api/plugins/<id>/data`, so the engine keeps `/api/plugins/<id>/settings` for itself.
    pub fn plugin_routes(host: &Arc<Host>) -> Vec<(String, Router<()>)> {
        let mut routes = Vec::new();
        for plugin in &host.registry.plugins {
            if let Some(router) = plugin.plugin.router() {
                let state: RouteHost = host.clone();
                routes.push((
                    format!("/api/plugins/{}/data", plugin.id()),
                    router.with_state(state),
                ));
            }
        }
        routes
    }

    /// The jobs of one plugin, for the tests and for a manual run from the admin page.
    pub fn jobs_of(&self, id: &str) -> Vec<&Job> {
        self.registry
            .by_id(id)
            .map(|plugin| plugin.jobs.iter().collect())
            .unwrap_or_default()
    }
}

fn capability_label(capability: Capability) -> String {
    match capability {
        Capability::Prompt(part) => format!(
            "prompt:{}",
            match part {
                PromptPart::Soul => "soul",
                PromptPart::Context => "context",
                PromptPart::Rules => "rules",
            }
        ),
        other => match other {
            Capability::Schema => "schema",
            Capability::Objects => "objects",
            Capability::Files => "files",
            Capability::Secrets => "secrets",
            Capability::Settings => "settings",
            Capability::Tools => "tools",
            Capability::Model => "model",
            Capability::Events => "events",
            Capability::Jobs => "jobs",
            Capability::Ui => "ui",
            Capability::PluginApi => "pluginApi",
            Capability::PiExtension => "piExtension",
            Capability::Session => "session",
            Capability::Prompt(_) => unreachable!(),
        }
        .to_owned(),
    }
}

#[async_trait::async_trait]
impl icarus_plugin_api::RouteEnv for Host {
    async fn call(&self, plugin: &'static str, headers: &HeaderMap) -> Result<Call, RouteError> {
        if !self.enabled(plugin) {
            return Err(RouteError::not_found(format!(
                "the plugin `{plugin}` is switched off"
            )));
        }
        let user = self
            .engine
            .user_for_headers(headers)
            .await
            .map_err(|error| RouteError::new(error.status, error.message))?;
        let access = user.access;
        if access < Access::User {
            return Err(RouteError::forbidden(
                "no access yet: an administrator has to grant it",
            ));
        }
        self.call(plugin, Some(user), access, None)
            .await
            .map_err(RouteError::from)
    }

    async fn setting_at(
        &self,
        plugin: &'static str,
        key: &str,
        scope: icarus_plugin_api::ScopeKind,
        scope_id: Option<Uuid>,
    ) -> Result<Value, RouteError> {
        let rows = settings::read(&self.db, plugin)
            .await
            .map_err(RouteError::from)?;
        Ok(rows
            .into_iter()
            .find(|(kind, id, setting, _)| {
                kind == scope.slug() && *id == scope_id && setting == key
            })
            .map(|(_, _, _, value)| value)
            .unwrap_or(Value::Null))
    }
}
