//! What the host caches out of the plugins at startup, and the checks that let it.

use std::collections::{HashMap, HashSet};

use icarus_plugin_api::{
    ABI, Capability, Command, Extension, GET_TOOL_SCHEMA, GET_TOOLS, Job, Manifest,
    NetworkProvider, PageDef, Plugin, SettingDef, Tool,
};

/// One compiled plugin with every list the host needs, taken once at startup.
pub struct Registered {
    pub plugin: Box<dyn Plugin>,
    pub index: usize,
    pub tools: Vec<Tool>,
    pub commands: Vec<Command>,
    pub pages: Vec<PageDef>,
    pub jobs: Vec<Job>,
    pub extensions: Vec<Extension>,
    pub settings: Vec<SettingDef>,
    pub network_provider: Option<std::sync::Arc<dyn NetworkProvider>>,
}

impl Registered {
    pub fn manifest(&self) -> &'static Manifest {
        self.plugin.manifest()
    }

    pub fn id(&self) -> &'static str {
        self.plugin.manifest().id
    }
}

/// Everything the host took from the plugins, in registration order.
pub struct Registry {
    pub plugins: Vec<Registered>,
    /// Plugin indexes in dependency order: requirements first.
    pub order: Vec<usize>,
    /// Tool name → plugin index. Names are global: the model calls them by name.
    pub tool_owner: HashMap<&'static str, usize>,
    /// Command name → plugin index. Names are global too: the palette and Telegram call them by name.
    pub command_owner: HashMap<&'static str, usize>,
}

impl Registry {
    /// Take the lists and refuse the installation when they contradict the manifests.
    pub fn build(plugins: Vec<Box<dyn Plugin>>) -> anyhow::Result<Self> {
        let mut registered = Vec::with_capacity(plugins.len());
        let mut ids: HashMap<&'static str, usize> = HashMap::new();
        for (index, plugin) in plugins.into_iter().enumerate() {
            let manifest = plugin.manifest();
            check_manifest(manifest)?;
            if let Some(first) = ids.insert(manifest.id, index) {
                anyhow::bail!(
                    "two plugins share the id `{}` (indexes {first} and {index})",
                    manifest.id
                );
            }
            registered.push(Registered {
                plugin,
                index,
                tools: Vec::new(),
                commands: Vec::new(),
                pages: Vec::new(),
                jobs: Vec::new(),
                extensions: Vec::new(),
                settings: Vec::new(),
                network_provider: None,
            });
        }
        for plugin in &mut registered {
            let manifest = plugin.plugin.manifest();
            plugin.tools = plugin.plugin.tools();
            plugin.commands = plugin.plugin.commands();
            plugin.pages = plugin.plugin.pages();
            plugin.jobs = plugin.plugin.jobs();
            plugin.extensions = plugin.plugin.extensions();
            plugin.settings = plugin.plugin.settings();
            plugin.network_provider = plugin.plugin.network_provider();
            check_items(manifest, plugin)?;
        }
        let order = dependency_order(&registered, &ids)?;
        let owners = check_unique(&registered)?;
        Ok(Self {
            plugins: registered,
            order,
            tool_owner: owners.tools,
            command_owner: owners.commands,
        })
    }

    pub fn by_id(&self, id: &str) -> Option<&Registered> {
        self.plugins.iter().find(|plugin| plugin.id() == id)
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.plugins.iter().position(|plugin| plugin.id() == id)
    }

    /// Plugins that name `id` in their `requires`, directly.
    pub fn dependents(&self, id: &str) -> Vec<&'static str> {
        self.plugins
            .iter()
            .filter(|plugin| plugin.manifest().requires.contains(&id))
            .map(Registered::id)
            .collect()
    }
}

fn check_manifest(manifest: &Manifest) -> anyhow::Result<()> {
    if manifest.abi != ABI {
        anyhow::bail!(
            "plugin `{}` declares abi {}, this host is abi {ABI}",
            manifest.id,
            manifest.abi
        );
    }
    if manifest.id.is_empty()
        || !manifest
            .id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        anyhow::bail!(
            "plugin id `{}` must be lowercase ascii, digits and underscores: it names a schema",
            manifest.id
        );
    }
    if manifest.requires.contains(&manifest.id) {
        anyhow::bail!("plugin `{}` requires itself", manifest.id);
    }
    Ok(())
}

/// A plugin may only hand out what it declared.
fn check_items(manifest: &Manifest, plugin: &Registered) -> anyhow::Result<()> {
    let id = manifest.id;
    if !plugin.tools.is_empty() && !manifest.has(Capability::Tools) {
        anyhow::bail!("plugin `{id}` returns tools without the Tools capability");
    }
    if !plugin.commands.is_empty() && !manifest.has(Capability::Commands) {
        anyhow::bail!("plugin `{id}` returns commands without the Commands capability");
    }
    if !plugin.pages.is_empty() && !manifest.has(Capability::Ui) {
        anyhow::bail!("plugin `{id}` returns pages without the Ui capability");
    }
    if plugin.plugin.router().is_some() && !manifest.has(Capability::Ui) {
        anyhow::bail!("plugin `{id}` returns routes without the Ui capability");
    }
    if !plugin.jobs.is_empty() && !manifest.has(Capability::Jobs) {
        anyhow::bail!("plugin `{id}` returns jobs without the Jobs capability");
    }
    if !plugin.extensions.is_empty() && !manifest.has(Capability::PiExtension) {
        anyhow::bail!("plugin `{id}` ships pi extensions without the PiExtension capability");
    }
    if !plugin.settings.is_empty() && !manifest.has(Capability::Settings) {
        anyhow::bail!("plugin `{id}` declares settings without the Settings capability");
    }
    if plugin.plugin.api().is_some() && !manifest.has(Capability::PluginApi) {
        anyhow::bail!("plugin `{id}` publishes an API without the PluginApi capability");
    }
    if plugin.network_provider.is_some() && !manifest.has(Capability::NetworkProvider) {
        anyhow::bail!(
            "plugin `{id}` provides a network route without the NetworkProvider capability"
        );
    }
    let schemas = plugin.plugin.migrations();
    if !schemas.is_empty() && !manifest.has(Capability::Schema) {
        anyhow::bail!("plugin `{id}` has migrations without the Schema capability");
    }
    if manifest.name.eq_ignore_ascii_case("tools") {
        anyhow::bail!("plugin `{id}` uses the reserved collection name `Tools`");
    }
    for tool in &plugin.tools {
        if !tool.has_handler() {
            anyhow::bail!(
                "plugin `{id}` declares the tool `{}` without a handler",
                tool.name
            );
        }
        if tool.name == GET_TOOLS || tool.name == GET_TOOL_SCHEMA {
            anyhow::bail!(
                "plugin `{id}` declares the reserved system tool `{}`",
                tool.name
            );
        }
    }
    for extension in &plugin.extensions {
        for (name, _, _) in extension.tools {
            if *name == GET_TOOLS || *name == GET_TOOL_SCHEMA {
                anyhow::bail!(
                    "plugin `{id}` declares the reserved system tool `{name}` in extension `{}`",
                    extension.file
                );
            }
        }
    }
    for command in &plugin.commands {
        if !command.has_handler() {
            anyhow::bail!(
                "plugin `{id}` declares the command `{}` without a handler",
                command.name
            );
        }
        if command.name.is_empty()
            || !command
                .name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            anyhow::bail!(
                "plugin `{id}` declares the command `{}`: names are lowercase ascii, digits and underscores",
                command.name
            );
        }
        if icarus_core::CORE_COMMAND_NAMES.contains(&command.name) {
            anyhow::bail!(
                "plugin `{id}` declares the command `{}`, which is reserved for the engine",
                command.name
            );
        }
    }
    let mut seen = HashSet::new();
    for setting in &plugin.settings {
        if !seen.insert(setting.key) {
            anyhow::bail!("plugin `{id}` declares the setting `{}` twice", setting.key);
        }
        if setting.scopes.is_empty() {
            anyhow::bail!(
                "plugin `{id}` declares the setting `{}` without a scope",
                setting.key
            );
        }
    }
    Ok(())
}

/// Global names mapped to the plugin that owns them.
struct Owners {
    tools: HashMap<&'static str, usize>,
    commands: HashMap<&'static str, usize>,
}

/// Name collisions across plugins: the model and the panel see one namespace.
fn check_unique(plugins: &[Registered]) -> anyhow::Result<Owners> {
    let mut tools = HashMap::new();
    let mut commands = HashMap::new();
    let mut pages: HashSet<&'static str> = HashSet::new();
    let mut jobs: HashSet<&'static str> = HashSet::new();
    let mut files: HashSet<&'static str> = HashSet::new();
    for plugin in plugins {
        for tool in &plugin.tools {
            if let Some(other) = tools.insert(tool.name, plugin.index) {
                anyhow::bail!(
                    "the tool `{}` is declared by `{}` and `{}`: names are global",
                    tool.name,
                    plugins[other].id(),
                    plugin.id()
                );
            }
        }
        for command in &plugin.commands {
            if let Some(other) = commands.insert(command.name, plugin.index) {
                anyhow::bail!(
                    "the command `{}` is declared by `{}` and `{}`: names are global",
                    command.name,
                    plugins[other].id(),
                    plugin.id()
                );
            }
        }
        for page in &plugin.pages {
            if !pages.insert(page.id) {
                anyhow::bail!("the plugin page `{}` is declared twice", page.id);
            }
        }
        for job in &plugin.jobs {
            if !jobs.insert(job.name) {
                anyhow::bail!("the plugin job `{}` is declared twice", job.name);
            }
        }
        for extension in &plugin.extensions {
            if !files.insert(extension.file) {
                anyhow::bail!("the pi extension `{}` is shipped twice", extension.file);
            }
        }
    }
    Ok(Owners { tools, commands })
}

/// Requirements first: the plugins are started and asked for prompt sections in this order.
fn dependency_order(
    plugins: &[Registered],
    ids: &HashMap<&'static str, usize>,
) -> anyhow::Result<Vec<usize>> {
    for plugin in plugins {
        for required in plugin.manifest().requires {
            if !ids.contains_key(required) {
                anyhow::bail!(
                    "plugin `{}` requires `{required}`, which is not installed",
                    plugin.id()
                );
            }
        }
    }
    fn visit(
        index: usize,
        plugins: &[Registered],
        ids: &HashMap<&'static str, usize>,
        state: &mut [u8],
        order: &mut Vec<usize>,
    ) -> anyhow::Result<()> {
        match state[index] {
            2 => return Ok(()),
            1 => anyhow::bail!("plugin `{}` is in a requirement cycle", plugins[index].id()),
            _ => {}
        }
        state[index] = 1;
        for required in plugins[index].manifest().requires {
            let next = ids[required];
            visit(next, plugins, ids, state, order)?;
        }
        state[index] = 2;
        order.push(index);
        Ok(())
    }
    let mut state = vec![0u8; plugins.len()];
    let mut order = Vec::with_capacity(plugins.len());
    for index in 0..plugins.len() {
        visit(index, plugins, ids, &mut state, &mut order)?;
    }
    Ok(order)
}
