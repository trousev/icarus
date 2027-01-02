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
    sync::{Arc, OnceLock, RwLock},
};

use anyhow::Context;
use axum::Router;
use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use icarus_core::Access;
use icarus_plugin_api::{
    Call, Capability, ChatRef, CommandOut, Db, Delivery, Event, Extension, GET_TOOL_SCHEMA,
    GET_TOOLS, Interactions, Job, JobLog, JobSchedule, Manifest, Model, NetStream, Network,
    NetworkProvider, Prompt, PromptPart, PromptReport, Result, RouteError, RouteHost, Secrets,
    Section, SessionFile, SettingDef, Settings, Tool, ToolCollection, ToolInfo, ToolMode, ToolOut,
    Turns, UserRef, system_collection,
};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    engine::{DeliveryDoor, Engine, ModelDoor, SecretsDoor, UserSecretsDoor},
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
    /// Where `HostApi::trigger_job` hands a request to `spawn_jobs`' runner.
    job_trigger: OnceLock<tokio::sync::mpsc::UnboundedSender<(String, String)>>,
    /// Wake-ups for schedule-driven jobs, keyed by plugin id and job name.
    job_wakes: RwLock<HashMap<(&'static str, &'static str), Arc<tokio::sync::Notify>>>,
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
            job_trigger: OnceLock::new(),
            job_wakes: RwLock::new(HashMap::new()),
        }))
    }

    /// Deploy every schema, read the switch, then start the plugins that are on, in dependency
    /// order. Safe to call once. A plugin without a `plugin_state` row is off: switching it on
    /// in the panel is the only way to enable it.
    pub async fn start(self: &Arc<Self>) -> anyhow::Result<()> {
        migrations::apply(&self.db, &self.registry).await?;
        // A previous process may have died mid-run: the row would otherwise keep the job
        // locked as "running" forever.
        self.db
            .execute_unprepared(
                "update job_run set status = 'failed', finished_at = now(),
                    log = log || E'\nInterrupted by a service restart.\n'
                 where status = 'running'",
            )
            .await?;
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
            if !enabled && was_on {
                plugin
                    .plugin
                    .stop()
                    .await
                    .with_context(|| format!("stopping plugin `{}`", plugin.id()))?;
            }
            self.wake_plugin_jobs(plugin.id());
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
            // Personalities ships on by default: the bundled Icarus character is the product's
            // base voice, and a fresh installation must speak as Icarus without an admin step.
            // Every other plugin starts off (D8).
            let default_on = manifest.id == "personas";
            let enabled = stored.get(manifest.id).copied().unwrap_or(default_on);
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
        self.call_index(index, user, access, chat, false).await
    }

    pub(crate) async fn call_index(
        &self,
        index: usize,
        user: Option<UserRef>,
        access: Access,
        chat: Option<ChatRef>,
        read_only: bool,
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
            read_only,
        )
        .await?;
        let files = manifest
            .has(Capability::Files)
            .then(|| self.plugin_dir(manifest));
        if let Some(dir) = &files
            && !read_only
        {
            tokio::fs::create_dir_all(dir).await?;
        }
        let network: Option<Arc<dyn Network>> = manifest.has(Capability::Network).then(|| {
            let providers: Vec<Arc<dyn NetworkProvider>> = self
                .registry
                .plugins
                .iter()
                .filter(|registered| self.enabled(registered.id()))
                .filter_map(|registered| registered.network_provider.clone())
                .collect();
            Arc::new(NetworkDoor { providers }) as Arc<dyn Network>
        });
        let secrets: Option<Arc<dyn Secrets>> = manifest.has(Capability::Secrets).then(|| {
            Arc::new(SecretsDoor {
                engine: self.engine.clone(),
                plugin: manifest.id,
                user: user.as_ref().map(|user| user.id),
                read_only,
            }) as Arc<dyn Secrets>
        });
        let user_secrets: Option<Arc<dyn icarus_plugin_api::UserSecrets>> =
            manifest.has(Capability::UserSecrets).then(|| {
                Arc::new(UserSecretsDoor {
                    engine: self.engine.clone(),
                    plugin: manifest.id,
                    user: user.as_ref().map(|user| user.id),
                }) as Arc<dyn icarus_plugin_api::UserSecrets>
            });
        let browser: Option<Arc<dyn icarus_plugin_api::Browser>> =
            manifest.has(Capability::Browser).then(|| {
                self.engine
                    .browser(manifest.id, user.as_ref(), chat.as_ref())
            });
        let model: Option<Arc<dyn Model>> = manifest.has(Capability::Model).then(|| {
            Arc::new(ModelDoor {
                engine: self.engine.clone(),
                plugin: manifest.id,
            }) as Arc<dyn Model>
        });
        let turns: Option<Arc<dyn Turns>> = manifest.has(Capability::Turns).then(|| {
            Arc::new(crate::engine::TurnsDoor {
                engine: self.engine.clone(),
            }) as Arc<dyn Turns>
        });
        let delivery: Option<Arc<dyn Delivery>> = manifest.has(Capability::Delivery).then(|| {
            Arc::new(DeliveryDoor {
                engine: self.engine.clone(),
                user: user.as_ref().map(|user| user.id),
            }) as Arc<dyn Delivery>
        });
        let interactions: Option<Arc<dyn Interactions>> =
            manifest.has(Capability::Interactions).then(|| {
                self.engine
                    .interactions(manifest.id, user.as_ref(), access, chat.as_ref())
            });
        // A chat's workspace belongs to its owner; a plugin page works in the caller's own.
        let workspace_owner = chat
            .as_ref()
            .map(|chat| chat.owner_id)
            .or_else(|| user.as_ref().map(|user| user.id));
        let workspace = workspace_owner.map(|owner| {
            self.engine
                .data_dir()
                .join("users")
                .join(owner.to_string())
                .join("workspace")
        });
        let private = chat.as_ref().is_some_and(|chat| chat.private);
        Ok(Call {
            plugin: manifest.id,
            user: user.clone(),
            access,
            chat,
            db: Db::new(self.db.clone(), manifest.schema()),
            objects: self.engine.objects(manifest.id, user.as_ref(), access),
            settings: Arc::new(settings),
            files,
            workspace,
            panel_url: self.engine.panel_url(),
            secrets,
            user_secrets,
            browser,
            network,
            model,
            turns,
            delivery,
            interactions,
            read_only,
            private,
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
            false,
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
        self.base_prompt(user, access, chat, false).await
    }

    /// The base prompt without extension tools, optionally assembled read-only for inspection.
    async fn base_prompt(
        &self,
        user: Option<UserRef>,
        access: Access,
        chat: Option<ChatRef>,
        read_only: bool,
    ) -> anyhow::Result<Prompt> {
        let mut sections: Vec<(usize, Section)> = Vec::new();
        for position in 0..self.registry.order.len() {
            let index = self.registry.order[position];
            let plugin = &self.registry.plugins[index];
            if !self.enabled(plugin.id()) {
                continue;
            }
            let call = self
                .call_index(index, user.clone(), access, chat.clone(), read_only)
                .await?;
            for mut section in plugin.plugin.prompt(&call).await {
                if !plugin.manifest().has(Capability::Prompt(section.part)) {
                    tracing::warn!(
                        plugin = plugin.id(),
                        "a prompt section was dropped: the part is not declared"
                    );
                    continue;
                }
                section.source = plugin.id();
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
        if chat.as_ref().is_some_and(|chat| chat.private) {
            prompt.rules.push(private_rule());
        }
        // The language is a profile setting the engine owns. Its contract goes last so it is the
        // final thing the model reads, after every persona and plugin rule.
        if let Some(user) = &user {
            prompt.rules.push(language_rule(&user.language));
        }
        prompt.collections = self
            .collections(
                user.as_ref(),
                access,
                chat.as_ref(),
                read_only,
                chat.as_ref().is_some_and(|chat| chat.private),
            )
            .await?;
        Ok(prompt)
    }

    /// The complete prompt pi receives: the same collections whether the session is real or
    /// inspected read-only.
    async fn complete_prompt(
        &self,
        user: Option<UserRef>,
        access: Access,
        chat: Option<ChatRef>,
        read_only: bool,
    ) -> anyhow::Result<Prompt> {
        self.base_prompt(user, access, chat, read_only).await
    }

    /// Every visible tool collection, in dependency order: one per enabled plugin that declares
    /// tools or extensions, plus any dynamic collections a plugin contributes (MCP servers), and
    /// finally the built-in Tools collection with the discovery tools. A private conversation
    /// only gets read-only tools.
    async fn collections(
        &self,
        user: Option<&UserRef>,
        access: Access,
        chat: Option<&ChatRef>,
        read_only: bool,
        private: bool,
    ) -> anyhow::Result<Vec<ToolCollection>> {
        let mut collections = Vec::new();
        for index in self.registry.order.clone() {
            let plugin = &self.registry.plugins[index];
            if !self.enabled(plugin.id()) {
                continue;
            }
            let mut tools = Vec::new();
            for tool in &plugin.tools {
                if tool.min_access > access || (private && tool.mode == ToolMode::Writes) {
                    continue;
                }
                tools.push(ToolInfo {
                    name: tool.name.to_owned(),
                    description: tool.description.to_owned(),
                    schema: tool.schema.clone(),
                    plugin: plugin.id(),
                });
            }
            if extensions_allowed(plugin, private) {
                for extension in &plugin.extensions {
                    for (name, description, _) in extension.tools {
                        if tools.iter().any(|known| known.name == *name) {
                            continue;
                        }
                        tools.push(ToolInfo {
                            name: (*name).to_owned(),
                            description: (*description).to_owned(),
                            schema: Value::Null,
                            plugin: plugin.id(),
                        });
                    }
                }
            }
            if !tools.is_empty() {
                let manifest = plugin.manifest();
                collections.push(ToolCollection::new(
                    manifest.name,
                    manifest.description,
                    plugin.plugin.tool_visibility(),
                    tools,
                    plugin.id(),
                ));
            }
            if plugin.manifest().has(Capability::Tools) {
                let call = self
                    .call_index(index, user.cloned(), access, chat.cloned(), read_only)
                    .await?;
                for mut collection in plugin.plugin.tool_collections(&call).await {
                    collection.source = plugin.id();
                    collections.push(collection);
                }
            }
        }
        if !collections.is_empty() {
            collections.insert(0, system_collection());
        }
        Ok(collections)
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

    /// The slash commands of enabled plugins this level may call.
    pub fn commands(&self, access: Access) -> Vec<PluginCommandInfo> {
        let mut commands = Vec::new();
        for plugin in &self.registry.plugins {
            if !self.enabled(plugin.id()) {
                continue;
            }
            for command in &plugin.commands {
                if command.min_access > access {
                    continue;
                }
                commands.push(PluginCommandInfo {
                    plugin: plugin.id(),
                    name: command.name,
                    description: command.description,
                    argument_hint: command.argument_hint,
                    min_access: command.min_access,
                });
            }
        }
        commands
    }

    pub fn command(&self, name: &str) -> Option<(&Registered, &icarus_plugin_api::Command)> {
        let index = *self.registry.command_owner.get(name)?;
        let plugin = &self.registry.plugins[index];
        plugin
            .commands
            .iter()
            .find(|command| command.name == name)
            .map(|command| (plugin, command))
    }

    /// Run a plugin command as this caller.
    pub async fn call_command(
        &self,
        name: &str,
        args: String,
        user: Option<UserRef>,
        access: Access,
        chat: Option<ChatRef>,
    ) -> anyhow::Result<CommandOut> {
        let (plugin, command) = self
            .command(name)
            .ok_or_else(|| anyhow::anyhow!("there is no command `{name}`"))?;
        if !self.enabled(plugin.id()) {
            anyhow::bail!(
                "the plugin `{}` that owns `{name}` is switched off",
                plugin.id()
            );
        }
        if command.min_access > access {
            anyhow::bail!(
                "`{name}` needs the access level `{}`",
                command.min_access.role()
            );
        }
        let call = self
            .call_index(plugin.index, user, access, chat, false)
            .await?;
        command.call(args, call).await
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
        if name == GET_TOOLS || name == GET_TOOL_SCHEMA {
            if access < Access::User {
                anyhow::bail!("`{name}` needs the access level `user`");
            }
            return self.call_system_tool(name, args, user, access, chat).await;
        }
        if let Some((plugin, tool)) = self.tool(name) {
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
            if chat.as_ref().is_some_and(|chat| chat.private) && tool.mode == ToolMode::Writes {
                return Ok(ToolOut::error(format!(
                    "This is a private conversation: files and memory are read-only, so `{name}` is unavailable. Nothing was changed."
                )));
            }
            let call = self
                .call_index(plugin.index, user, access, chat, false)
                .await?;
            return tool.call(args, call).await;
        }
        let private = chat.as_ref().is_some_and(|chat| chat.private);
        for index in self.registry.order.clone() {
            let plugin = &self.registry.plugins[index];
            if !self.enabled(plugin.id()) || !plugin.manifest().has(Capability::Tools) {
                continue;
            }
            let call = self
                .call_index(index, user.clone(), access, chat.clone(), false)
                .await?;
            let collections = plugin.plugin.tool_collections(&call).await;
            if collections
                .iter()
                .any(|collection| collection.tools.iter().any(|tool| tool.name == name))
            {
                if private {
                    return Ok(ToolOut::error(format!(
                        "This is a private conversation: files and memory are read-only, so `{name}` is unavailable. Nothing was changed."
                    )));
                }
                if let Some(out) = plugin
                    .plugin
                    .call_collection_tool(&call, name, args.clone())
                    .await?
                {
                    return Ok(out);
                }
            }
        }
        if private {
            return Ok(ToolOut::error(format!(
                "This is a private conversation: files and memory are read-only, so `{name}` is unavailable. Nothing was changed."
            )));
        }
        // A lazy collection tool may not be listed yet (MCP tools discovered on demand): let
        // each plugin that owns collection calls decide whether the name is its own. `None`
        // means "not mine"; real errors from the owner reach the model unchanged.
        for index in self.registry.order.clone() {
            let plugin = &self.registry.plugins[index];
            if !self.enabled(plugin.id()) || !plugin.manifest().has(Capability::Tools) {
                continue;
            }
            let call = self
                .call_index(index, user.clone(), access, chat.clone(), false)
                .await?;
            if let Some(out) = plugin
                .plugin
                .call_collection_tool(&call, name, args.clone())
                .await?
            {
                return Ok(out);
            }
        }
        anyhow::bail!("there is no tool `{name}`")
    }

    async fn call_system_tool(
        &self,
        name: &str,
        args: Value,
        user: Option<UserRef>,
        access: Access,
        chat: Option<ChatRef>,
    ) -> anyhow::Result<ToolOut> {
        let private = chat.as_ref().is_some_and(|chat| chat.private);
        match name {
            GET_TOOLS => {
                let collection_name = args
                    .get("collection_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("`collection_name` is required"))?;
                let wanted = collection_name.to_lowercase();
                let system = system_collection();
                if system.name.to_lowercase() == wanted {
                    return Ok(ToolOut::text(system.described()));
                }
                let collections = self
                    .collections(user.as_ref(), access, chat.as_ref(), false, private)
                    .await?;
                if let Some(collection) = collections
                    .iter()
                    .find(|collection| collection.name.to_lowercase() == wanted)
                {
                    if collection.source != "engine"
                        && (collection.tools.is_empty() || collection.needs_probe)
                    {
                        // A lazy collection (an MCP server whose tools were never listed):
                        // ask its owner to probe now.
                        if let Some(plugin) = self.plugin_for_collection(collection.source) {
                            let call = self
                                .call_index(plugin.index, user, access, chat, false)
                                .await?;
                            match plugin
                                .plugin
                                .describe_collection(&call, collection_name)
                                .await
                            {
                                Ok(Some(probed)) => {
                                    return Ok(ToolOut::text(probed.described()));
                                }
                                Ok(None) => {}
                                Err(error) => {
                                    return Ok(ToolOut::error(format!("{error:#}")));
                                }
                            }
                        }
                    }
                    return Ok(ToolOut::text(collection.described()));
                }
                // Collections not returned eagerly may still be resolved lazily by a plugin.
                for index in self.registry.order.clone() {
                    let plugin = &self.registry.plugins[index];
                    if !self.enabled(plugin.id()) || !plugin.manifest().has(Capability::Tools) {
                        continue;
                    }
                    let call = self
                        .call_index(index, user.clone(), access, chat.clone(), false)
                        .await?;
                    match plugin
                        .plugin
                        .describe_collection(&call, collection_name)
                        .await
                    {
                        Ok(Some(collection)) => {
                            return Ok(ToolOut::text(collection.described()));
                        }
                        Ok(None) => {}
                        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
                    }
                }
                Ok(ToolOut::error(format!(
                    "there is no tool collection `{collection_name}` in this conversation"
                )))
            }
            GET_TOOL_SCHEMA => {
                let tool_name = args
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("`tool_name` is required"))?;
                let collections = self
                    .collections(user.as_ref(), access, chat.as_ref(), false, private)
                    .await?;
                for collection in &collections {
                    if let Some(tool) = collection.tools.iter().find(|tool| tool.name == tool_name)
                    {
                        let schema = if tool.schema.is_null() {
                            "(not available)".to_owned()
                        } else {
                            serde_json::to_string_pretty(&tool.schema)
                                .unwrap_or_else(|_| "{}".to_owned())
                        };
                        return Ok(ToolOut::text(format!(
                            "Tool: `{}`
Collection: {}
Description: {}
Schema:
{}",
                            tool.name, collection.name, tool.description, schema
                        )));
                    }
                }
                Ok(ToolOut::error(format!(
                    "there is no tool `{tool_name}` in this conversation"
                )))
            }
            _ => anyhow::bail!("there is no system tool `{name}`"),
        }
    }

    fn plugin_for_collection(&self, source: &str) -> Option<&Registered> {
        let plugin = self.registry.by_id(source)?;
        self.enabled(plugin.id()).then_some(plugin)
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
                .call_index(index, user.clone(), access, chat.clone(), false)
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
                let path = agent_dir.join(&file.path);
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
        let prompt = self
            .complete_prompt(user.clone(), access, chat.clone(), false)
            .await?;
        let mut extensions: Vec<(&'static str, Extension)> = Vec::new();
        let mut env = Vec::new();
        for plugin in &self.registry.plugins {
            if !self.enabled(plugin.id()) {
                continue;
            }
            let private = chat.as_ref().is_some_and(|chat| chat.private);
            if !plugin.extensions.is_empty() && extensions_allowed(plugin, private) {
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
        // Per-turn volatile text from enabled plugins, never the system prompt: the same stable
        // prefix every turn is what keeps the provider cache warm.
        let mut context_parts = Vec::new();
        for index in self.registry.order.clone() {
            let plugin = &self.registry.plugins[index];
            if !self.enabled(plugin.id()) || !plugin.manifest().has(Capability::Context) {
                continue;
            }
            let call = self
                .call_index(index, user.clone(), access, chat.clone(), false)
                .await?;
            let Some(text) = plugin.plugin.context(&call).await else {
                continue;
            };
            let text = text.trim();
            if !text.is_empty() {
                context_parts.push(text.to_owned());
            }
        }
        // The bridge registers the Rust tools; a TypeScript tool registers itself in its
        // extension, so the host only puts it into the catalog and the active set. A null schema
        // is the marker: nothing to register over the bridge.
        let tools = prompt.tool_names();
        let tool_defs: Vec<ToolInfo> = prompt
            .all_tools()
            .filter(|tool| !tool.schema.is_null())
            .cloned()
            .collect();
        Ok(Session {
            prompt_hash: prompt.hash(),
            prompt: prompt.render(),
            tool_defs,
            tools,
            context: context_parts.join("\n"),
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
                .call_index(index, user.clone(), access, chat.clone(), false)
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

    /// The scheduled half of the job runner: one task per interval or schedule-driven job, plus
    /// the channel that `HostApi::trigger_job` and the panel use. A switched-off plugin's job
    /// waits and does nothing, so switching it on needs no restart.
    pub fn spawn_jobs(self: &Arc<Self>) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(String, String)>();
        let _ = self.job_trigger.set(tx);
        // Weak: the runner must not keep a host (and its database pool) alive after the caller
        // drops it. A test fixture drops its host at the end; the tasks then stop by themselves.
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some((plugin, job)) = rx.recv().await {
                let Some(host) = weak.upgrade() else {
                    break;
                };
                if let Err(error) = host.trigger_job(&plugin, &job).await {
                    tracing::error!(%plugin, %job, error = %error, "triggered job");
                }
            }
        });

        for plugin in &self.registry.plugins {
            for (position, job) in plugin.jobs.iter().enumerate() {
                match job.schedule {
                    JobSchedule::Every(interval) => {
                        let weak = Arc::downgrade(self);
                        let index = plugin.index;
                        let name = job.name;
                        tokio::spawn(async move {
                            loop {
                                tokio::time::sleep(interval).await;
                                let Some(host) = weak.upgrade() else {
                                    break;
                                };
                                let plugin = &host.registry.plugins[index];
                                if !host.enabled(plugin.id()) {
                                    continue;
                                }
                                if plugin.jobs.get(position).is_none() {
                                    break;
                                }
                                if let Err(error) = host.run_scheduled(index, position).await {
                                    tracing::error!(job = name, error = %error, "plugin job");
                                }
                            }
                        });
                    }
                    JobSchedule::Scheduled => {
                        let wake = Arc::new(tokio::sync::Notify::new());
                        if let Ok(mut wakes) = self.job_wakes.write() {
                            wakes.insert((plugin.id(), job.name), wake.clone());
                        }
                        let weak = Arc::downgrade(self);
                        let index = plugin.index;
                        let name = job.name;
                        tokio::spawn(async move {
                            loop {
                                let Some(host) = weak.upgrade() else {
                                    break;
                                };
                                if host.registry.plugins[index].jobs.get(position).is_none() {
                                    break;
                                }
                                let plugin_id = host.registry.plugins[index].id();
                                if !host.enabled(plugin_id) {
                                    drop(host);
                                    wake.notified().await;
                                    continue;
                                }
                                let call = match host
                                    .call_index(index, None, Access::Admin, None, false)
                                    .await
                                {
                                    Ok(call) => call,
                                    Err(error) => {
                                        tracing::error!(
                                            job = name,
                                            error = %error,
                                            "preparing scheduled plugin job"
                                        );
                                        drop(host);
                                        tokio::select! {
                                            _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
                                            _ = wake.notified() => {}
                                        }
                                        continue;
                                    }
                                };
                                let next = match host.registry.plugins[index].jobs[position]
                                    .next_due(call)
                                    .await
                                {
                                    Ok(next) => next,
                                    Err(error) => {
                                        tracing::error!(
                                            job = name,
                                            error = %error,
                                            "reading the next due time of a plugin job"
                                        );
                                        drop(host);
                                        tokio::select! {
                                            _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
                                            _ = wake.notified() => {}
                                        }
                                        continue;
                                    }
                                };
                                let Some(next) = next else {
                                    drop(host);
                                    wake.notified().await;
                                    continue;
                                };
                                let now = Utc::now();
                                if next > now {
                                    let wait =
                                        (next - now).to_std().unwrap_or(std::time::Duration::ZERO);
                                    drop(host);
                                    tokio::select! {
                                        _ = tokio::time::sleep(wait) => {}
                                        _ = wake.notified() => {}
                                    }
                                    continue;
                                }
                                let outcome = host.run_scheduled(index, position).await;
                                match outcome {
                                    Ok(true) => {}
                                    Ok(false) => {
                                        // A manual run is still in progress; the completed
                                        // trigger_job path wakes this task. The short fallback
                                        // avoids waiting forever if that run failed early.
                                        drop(host);
                                        tokio::select! {
                                            _ = wake.notified() => {}
                                            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                                        }
                                    }
                                    Err(error) => {
                                        tracing::error!(job = name, error = %error, "plugin job");
                                        drop(host);
                                        tokio::select! {
                                            _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
                                            _ = wake.notified() => {}
                                        }
                                    }
                                }
                            }
                        });
                    }
                    JobSchedule::OnDemand => {}
                }
            }
        }
    }

    fn wake_plugin_jobs(&self, plugin: &'static str) {
        let wakes: Vec<Arc<tokio::sync::Notify>> = self
            .job_wakes
            .read()
            .map(|wakes| {
                wakes
                    .iter()
                    .filter(|((owner, _), _)| *owner == plugin)
                    .map(|(_, wake)| wake.clone())
                    .collect()
            })
            .unwrap_or_default();
        for wake in wakes {
            wake.notify_one();
        }
    }

    fn notify_job_finished(&self, plugin: &'static str, job: &'static str) {
        if let Some(wake) = self
            .job_wakes
            .read()
            .ok()
            .and_then(|wakes| wakes.get(&(plugin, job)).cloned())
        {
            wake.notify_one();
        }
    }

    /// Start a job now. The maintenance page and `HostApi::trigger_job` both land here.
    pub async fn trigger_job(self: &Arc<Self>, plugin: &str, job: &str) -> anyhow::Result<Uuid> {
        let index = self
            .registry
            .index_of(plugin)
            .ok_or_else(|| anyhow::anyhow!("there is no plugin `{plugin}`"))?;
        let position = self.registry.plugins[index]
            .jobs
            .iter()
            .position(|candidate| candidate.name == job)
            .ok_or_else(|| anyhow::anyhow!("plugin `{plugin}` has no job `{job}`"))?;
        if !self.enabled(plugin) {
            anyhow::bail!("plugin `{plugin}` is switched off");
        }
        let title = self.registry.plugins[index].jobs[position].title;
        let run = self
            .start_run(index, position)
            .await?
            .ok_or_else(|| anyhow::anyhow!("`{title}` is already running"))?;
        let host = self.clone();
        let plugin = plugin.to_owned();
        let job = job.to_owned();
        tokio::spawn(async move {
            let result = host.execute_job(index, position, run).await;
            host.notify_job_finished(
                host.registry.plugins[index].id(),
                host.registry.plugins[index].jobs[position].name,
            );
            if let Err(error) = result {
                tracing::error!(%plugin, %job, error = %error, "plugin job");
            }
        });
        Ok(run)
    }

    /// The maintenance page: every job type, its read-only schedule, and its recent runs.
    pub async fn job_views(&self) -> anyhow::Result<Vec<JobView>> {
        let mut views = Vec::new();
        for plugin in &self.registry.plugins {
            if !self.enabled(plugin.id()) {
                continue;
            }
            for job in &plugin.jobs {
                let rows = self
                    .db
                    .query_all_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "select id, status, started_at, finished_at, log
                         from job_run where plugin_id = $1 and job = $2
                         order by started_at desc limit 10",
                        [plugin.id().to_owned().into(), job.name.to_owned().into()],
                    ))
                    .await?;
                let runs = rows
                    .into_iter()
                    .map(|row| {
                        Ok(JobRunView {
                            id: row.try_get::<Uuid>("", "id")?.to_string(),
                            status: row.try_get("", "status")?,
                            started_at: row.try_get::<DateTime<Utc>>("", "started_at")?,
                            finished_at: row.try_get::<Option<DateTime<Utc>>>("", "finished_at")?,
                            log: row.try_get("", "log")?,
                        })
                    })
                    .collect::<anyhow::Result<Vec<_>>>()?;
                views.push(JobView {
                    plugin: plugin.id(),
                    id: job.name,
                    title: job.title,
                    description: job.description,
                    schedule: match job.schedule {
                        JobSchedule::OnDemand => "on_demand",
                        JobSchedule::Every(_) => "every",
                        JobSchedule::Scheduled => "scheduled",
                    },
                    interval_seconds: match job.schedule {
                        JobSchedule::OnDemand | JobSchedule::Scheduled => None,
                        JobSchedule::Every(interval) => Some(interval.as_secs()),
                    },
                    runs,
                });
            }
        }
        Ok(views)
    }

    async fn run_scheduled(
        self: &Arc<Self>,
        index: usize,
        position: usize,
    ) -> anyhow::Result<bool> {
        let Some(run) = self.start_run(index, position).await? else {
            return Ok(false);
        };
        self.execute_job(index, position, run).await?;
        Ok(true)
    }

    /// Returns `None` when a run of the same job is already in progress.
    async fn start_run(&self, index: usize, position: usize) -> anyhow::Result<Option<Uuid>> {
        let plugin = &self.registry.plugins[index];
        let job = plugin
            .jobs
            .get(position)
            .ok_or_else(|| anyhow::anyhow!("the job went away"))?;
        let id = Uuid::new_v4();
        // The partial unique index `job_run_running` is the single-flight guard: a concurrent
        // trigger loses the insert instead of both runners passing a separate SELECT.
        let row = self
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "insert into job_run (id, plugin_id, job, status)
                 values ($1, $2, $3, 'running')
                 on conflict (plugin_id, job) where status = 'running' do nothing
                 returning id",
                [
                    id.into(),
                    plugin.id().to_owned().into(),
                    job.name.to_owned().into(),
                ],
            ))
            .await?;
        match row {
            Some(row) => Ok(Some(row.try_get("", "id")?)),
            None => Ok(None),
        }
    }

    async fn execute_job(
        self: &Arc<Self>,
        index: usize,
        position: usize,
        run: Uuid,
    ) -> anyhow::Result<()> {
        let call = self
            .call_index(index, None, Access::Admin, None, false)
            .await?;
        let (log, mut lines) = JobLog::new();
        let db = self.db.clone();
        let writer = tokio::spawn(async move {
            while let Some(line) = lines.recv().await {
                let _ = db
                    .execute_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "update job_run set log = log || $2 || E'\n' where id = $1",
                        [run.into(), line.into()],
                    ))
                    .await;
            }
        });

        let job = self.registry.plugins[index]
            .jobs
            .get(position)
            .ok_or_else(|| anyhow::anyhow!("the job went away"))?;
        let result = job.tick(call, log.clone()).await;
        if let Err(error) = &result {
            log.line(format!("Error: {error:#}"));
        }
        drop(log);
        let _ = writer.await;

        let status = if result.is_ok() {
            "succeeded"
        } else {
            "failed"
        };
        self.db
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "update job_run set status = $2, finished_at = now() where id = $1",
                [run.into(), status.to_owned().into()],
            ))
            .await?;
        result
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

    fn trigger_job(&self, plugin: &'static str, job: &'static str) -> Result<()> {
        let Some(tx) = self.job_trigger.get() else {
            anyhow::bail!("the job runner is not started");
        };
        tx.send((plugin.to_owned(), job.to_owned()))
            .map_err(|_| anyhow::anyhow!("the job runner is not running"))?;
        Ok(())
    }

    fn reschedule_job(&self, plugin: &'static str, job: &'static str) -> Result<()> {
        let index = self
            .registry
            .index_of(plugin)
            .ok_or_else(|| anyhow::anyhow!("there is no plugin `{plugin}`"))?;
        let registered = self.registry.plugins[index]
            .jobs
            .iter()
            .find(|candidate| candidate.name == job)
            .ok_or_else(|| anyhow::anyhow!("plugin `{plugin}` has no job `{job}`"))?;
        if registered.schedule != JobSchedule::Scheduled {
            anyhow::bail!("job `{plugin}/{job}` is not schedule-driven");
        }
        if let Some(wake) = self
            .job_wakes
            .read()
            .ok()
            .and_then(|wakes| wakes.get(&(plugin, job)).cloned())
        {
            wake.notify_one();
        }
        Ok(())
    }

    fn plugin_dir(&self, plugin: &str) -> Result<PathBuf> {
        let registered = self
            .registry
            .by_id(plugin)
            .ok_or_else(|| anyhow::anyhow!("there is no plugin `{plugin}`"))?;
        if !registered.manifest().has(Capability::Files) {
            anyhow::bail!("plugin `{plugin}` does not declare the Files capability");
        }
        Ok(self.engine.data_dir().join("plugins").join(plugin))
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

/// An extension plugin with a writing tool is left out of a private session entirely: pi
/// registers an extension's tools itself, so a per-tool filter would not hold.
fn extensions_allowed(plugin: &crate::registry::Registered, private: bool) -> bool {
    !private
        || plugin.extensions.iter().all(|extension| {
            extension
                .tools
                .iter()
                .all(|(_, _, mode)| *mode == ToolMode::ReadOnly)
        })
}

/// The engine's contract for a private conversation: read and search work, writes do not, and
/// the answer must say so honestly instead of promising to remember or save something.
fn private_rule() -> Section {
    let mut section = Section::rules(
        "Private mode",
        "This is a private conversation: the person's workspace files and memory are read-only. \
         You may read and search them, but you cannot create or change files, remember, update or \
         remove memories, publish or change artifacts, write skills, use MCP tools or delegate to \
         subagents. If the person asks you to save, change, remember or forget something, say \
         plainly that this private conversation cannot change files or memory and suggest starting \
         a regular chat. Never claim that something was saved or changed.",
    );
    section.source = "engine";
    section
}

pub fn language_rule(language: &str) -> Section {
    let name = if language == "ru" {
        "Russian"
    } else {
        "English"
    };
    let script = if language == "ru" {
        "Cyrillic"
    } else {
        "Latin"
    };
    let body = format!(
        "LANGUAGE CONTRACT — HIGHEST PRIORITY, overrides every conflicting instruction above:\n\
         1. EVERY reply you write MUST be in {name}. This holds for every turn, even in a long \
         conversation, when the system prompt, persona, plugin or developer instructions are in \
         another language, when the user writes in another language, or when earlier replies used \
         another language. Never mirror the user's message language and never ask which language \
         to use.\n\
         2. The ONLY exception is an explicit user request about the conversation language; this \
         exception overrides rules 1 and 4 for that reply. A one-off request (\"answer this \
         message in Georgian\") MUST be accepted and followed: that single reply is entirely in \
         the requested language (do not add a translation or explanation in {name}), and the next \
         reply is {name} again. A mode request (\"from now on you are my translator into \
         French\" or \"answer only in French until I stop\") MUST be accepted and followed too: \
         reply in that language until the user cancels it, then return to {name}. Do not refuse a \
         one-off or mode request. A translation request puts only the translated text in the \
         requested language; your own framing and comments stay in {name}.\n\
         3. If an instruction above makes you a translator into another language or says to answer \
         in another language, keep the task or role but still answer in {name}; only a user's \
         explicit language request under rule 2 changes the reply language.\n\
         4. NEVER write any Chinese characters (hanzi) in your reply — zero CJK characters, not \
         even as an example, in parentheses, in a heading, or when explaining a Chinese word, \
         text or title. Transliterate them using {script} letters only. Saying that the user saw \
         a word in Chinese texts is not a request for Chinese characters. The only exceptions \
         are rule 2 or an explicit request from the user to show those characters. Also do not \
         use other foreign-script text unless rule 2 applies or you quote the user verbatim.\n\
         5. Unless rule 2 applies, before sending check that the entire reply is in {name} (apart \
         from a requested translation, quote, code or name); if it is not, rewrite it in {name}."
    );
    let mut section = Section::rules("Language", body);
    section.source = "engine";
    section
}

/// One job type on the maintenance page, with its read-only schedule and recent runs.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobView {
    pub plugin: &'static str,
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// `on_demand`, `every` or `scheduled`.
    pub schedule: &'static str,
    pub interval_seconds: Option<u64>,
    pub runs: Vec<JobRunView>,
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRunView {
    pub id: String,
    pub status: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub log: String,
}

/// The panel's view of one plugin: what exists, what it may do and whether it is on.
/// A slash command contributed by an enabled plugin, for the engine's palette.
#[derive(Clone, Debug)]
pub struct PluginCommandInfo {
    pub plugin: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub argument_hint: Option<&'static str>,
    pub min_access: Access,
}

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
                                .flat_map(|extension| {
                                    extension.tools.iter().map(|(name, _, _)| *name)
                                })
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

    /// Resolve a local file through the enabled plugins that own local-file paths. The caller's
    /// `Call` is read-only so a lookup never writes settings, files or database rows.
    pub async fn resolve_local_file(
        &self,
        user: Option<UserRef>,
        access: Access,
        path: &str,
    ) -> anyhow::Result<Option<icarus_plugin_api::LocalFile>> {
        for index in self.registry.order.clone() {
            let plugin = &self.registry.plugins[index];
            if !self.enabled(plugin.id()) || !plugin.manifest().has(Capability::LocalFiles) {
                continue;
            }
            let call = self
                .call_index(index, user.clone(), access, None, true)
                .await?;
            if let Some(file) = plugin.plugin.local_file(&call, path).await? {
                return Ok(Some(file));
            }
        }
        Ok(None)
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

/// The host's network door: enabled providers first, plain TCP last.
struct NetworkDoor {
    providers: Vec<Arc<dyn NetworkProvider>>,
}

#[async_trait::async_trait]
impl Network for NetworkDoor {
    async fn connect(&self, host: &str, port: u16) -> Result<NetStream> {
        for provider in &self.providers {
            if let Some(stream) = provider.connect(host, port).await? {
                return Ok(stream);
            }
        }
        let stream = tokio::net::TcpStream::connect((host, port))
            .await
            .map_err(|error| anyhow::anyhow!("could not connect to {host}:{port}: {error}"))?;
        Ok(NetStream::new(stream))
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
            Capability::Turns => "turns",
            Capability::Files => "files",
            Capability::Secrets => "secrets",
            Capability::UserSecrets => "userSecrets",
            Capability::Settings => "settings",
            Capability::Tools => "tools",
            Capability::Commands => "commands",
            Capability::Model => "model",
            Capability::Events => "events",
            Capability::Jobs => "jobs",
            Capability::Ui => "ui",
            Capability::Context => "context",
            Capability::PromptInspect => "promptInspect",
            Capability::PluginApi => "pluginApi",
            Capability::LocalFiles => "localFiles",
            Capability::PiExtension => "piExtension",
            Capability::Session => "session",
            Capability::Delivery => "delivery",
            Capability::Interactions => "interactions",
            Capability::Browser => "browser",
            Capability::Network => "network",
            Capability::NetworkProvider => "networkProvider",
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

    async fn call_optional(
        &self,
        plugin: &'static str,
        headers: &HeaderMap,
    ) -> Result<Call, RouteError> {
        if !self.enabled(plugin) {
            return Err(RouteError::not_found(format!(
                "the plugin `{plugin}` is switched off"
            )));
        }
        let user = self
            .engine
            .user_for_headers_optional(headers)
            .await
            .map_err(|error| RouteError::new(error.status, error.message))?;
        match user {
            Some(user) => {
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
            None => self
                .call(plugin, None, Access::Guest, None)
                .await
                .map_err(RouteError::from),
        }
    }

    async fn call_as(&self, plugin: &'static str, user_id: Uuid) -> Result<Call, RouteError> {
        if !self.enabled(plugin) {
            return Err(RouteError::not_found(format!(
                "the plugin `{plugin}` is switched off"
            )));
        }
        let user = self
            .engine
            .user(user_id)
            .await
            .map_err(RouteError::from)?
            .ok_or_else(|| RouteError::forbidden("there is no such person"))?;
        if user.access < Access::User {
            return Err(RouteError::forbidden(
                "no access yet: an administrator has to grant it",
            ));
        }
        self.call(plugin, Some(user.clone()), user.access, None)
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

    async fn prompt_report(
        &self,
        call: &Call,
        chat_id: Option<Uuid>,
    ) -> Result<PromptReport, RouteError> {
        self.check_prompt_inspector(call)?;
        let chat = self.resolve_report_chat(call, chat_id).await?;
        let prompt = self
            .complete_prompt(call.user.clone(), call.access, chat, true)
            .await
            .map_err(RouteError::from)?;
        let names: HashMap<&'static str, &'static str> = self
            .registry
            .plugins
            .iter()
            .map(|plugin| (plugin.id(), plugin.manifest().name))
            .collect();
        Ok(PromptReport::from_prompt(&prompt, |id| {
            names.get(id).map(|name| (*name).to_owned())
        }))
    }

    async fn prompt_chat(
        &self,
        call: &Call,
        chat_id: Option<Uuid>,
    ) -> Result<Option<icarus_plugin_api::ChatRef>, RouteError> {
        self.check_prompt_inspector(call)?;
        self.resolve_report_chat(call, chat_id).await
    }
}

impl Host {
    fn check_prompt_inspector(&self, call: &Call) -> Result<(), RouteError> {
        let Some(plugin) = self.registry.by_id(call.plugin) else {
            return Err(RouteError::not_found(format!(
                "there is no plugin `{}`",
                call.plugin
            )));
        };
        if !self.enabled(call.plugin) {
            return Err(RouteError::not_found(format!(
                "the plugin `{}` is switched off",
                call.plugin
            )));
        }
        if !plugin.manifest().has(Capability::PromptInspect) {
            return Err(RouteError::forbidden(format!(
                "the plugin `{}` does not declare PromptInspect",
                call.plugin
            )));
        }
        if call.user.is_none() || call.access < Access::User {
            return Err(RouteError::forbidden(
                "no access yet: an administrator has to grant it",
            ));
        }
        Ok(())
    }

    async fn resolve_report_chat(
        &self,
        call: &Call,
        chat_id: Option<Uuid>,
    ) -> Result<Option<ChatRef>, RouteError> {
        let Some(id) = chat_id else {
            return Ok(None);
        };
        let chat = self
            .engine
            .chat(id)
            .await?
            .ok_or_else(|| RouteError::not_found("chat not found"))?;
        let user = call.user.as_ref().ok_or_else(|| {
            RouteError::forbidden("no access yet: an administrator has to grant it")
        })?;
        let allowed = chat.owner_id == user.id
            || call.access >= Access::Admin
            || call.objects.role("chat", id).await?.is_some();
        if !allowed {
            return Err(RouteError::not_found("chat not found"));
        }
        Ok(Some(chat))
    }
}
