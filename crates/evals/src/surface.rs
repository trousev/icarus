//! The plugin's AI surface: the system prompt it adds, the tools the model may call, and the
//! settings that change both. This is what the service would hand to pi for one session, without
//! the engine around it.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, bail};
use icarus_plugin_api::{
    Access, Call, Capability, Event, Extension, GET_TOOL_SCHEMA, GET_TOOLS, Plugin, Prompt,
    PromptPart, Section, SettingKind, Settings, Tool, ToolCollection, ToolInfo, ToolMode,
    system_collection, system_tools,
};
use serde_json::{Map, Value, json};

use crate::{
    dataset::{Case, SeedCollection},
    extension::{ExtensionRunner, RegisteredTool},
    world::World,
};

/// One conversation as the model sees it: a base prompt, the plugin's sections and the catalog.
pub struct Surface {
    pub plugin: Box<dyn Plugin>,
    rust_tools: Vec<Tool>,
    extensions: Vec<Extension>,
    definitions: Vec<ToolDef>,
    runner: Option<ExtensionRunner>,
    /// Engine-owned language benchmark: prepend the host's current reply-language rule.
    engine_language: bool,
}

/// A pluginless subject for engine behaviours such as the profile reply language. The manifest
/// only names the eval subject; the engine rule itself comes from the host.
struct EngineSubject;

static ENGINE_SUBJECT: icarus_plugin_api::Manifest = icarus_plugin_api::Manifest {
    id: "language",
    name: "Engine language",
    description: "The host's reply-language rule from the person's profile.",
    version: "0.0.0",
    abi: icarus_plugin_api::ABI,
    requires: &[],
    capabilities: &[],
};

#[icarus_plugin_api::async_trait]
impl Plugin for EngineSubject {
    fn manifest(&self) -> &'static icarus_plugin_api::Manifest {
        &ENGINE_SUBJECT
    }
}

#[derive(Clone)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub schema: Value,
    kind: ToolKind,
    /// Writes files, memory or other state; left out of private conversations.
    writes: bool,
}

#[derive(Clone)]
enum ToolKind {
    Rust,
    Extension { file: String },
    Builtin(Builtin),
}

/// pi's own coding tools. The real bridge keeps them active next to the host's; the harness
/// implements the file ones so a plugin that edits a workspace document is evaluated the same
/// way.
#[derive(Clone, Copy)]
enum Builtin {
    Read,
    Write,
    Edit,
}

impl Builtin {
    fn definitions() -> Vec<ToolDef> {
        vec![
            ToolDef {
                name: "read".to_owned(),
                description: "Read the contents of a file. Use offset/limit for large files."
                    .to_owned(),
                schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Path to the file to read (relative or absolute)"},
                        "offset": {"type": "number", "description": "Line number to start reading from (1-indexed)"},
                        "limit": {"type": "number", "description": "Maximum number of lines to read"}
                    },
                    "required": ["path"]
                }),
                kind: ToolKind::Builtin(Builtin::Read),
                writes: false,
            },
            ToolDef {
                name: "write".to_owned(),
                description: "Write content to a file. Creates the file if it does not exist, overwrites if it does. Automatically creates parent directories.".to_owned(),
                schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Path to the file to write (relative or absolute)"},
                        "content": {"type": "string", "description": "Content to write to the file"}
                    },
                    "required": ["path", "content"]
                }),
                kind: ToolKind::Builtin(Builtin::Write),
                writes: true,
            },
            ToolDef {
                name: "edit".to_owned(),
                description: "Edit a single file using exact text replacement. Every edits[].oldText must match a unique, non-overlapping region of the original file.".to_owned(),
                schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Path to the file to edit (relative or absolute)"},
                        "edits": {
                            "type": "array",
                            "description": "One or more targeted replacements, matched against the original file",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "oldText": {"type": "string"},
                                    "newText": {"type": "string"}
                                },
                                "required": ["oldText", "newText"]
                            }
                        }
                    },
                    "required": ["path", "edits"]
                }),
                kind: ToolKind::Builtin(Builtin::Edit),
                writes: true,
            },
        ]
    }

    fn call(self, name: &str, args: &Value, world: &World) -> anyhow::Result<(String, bool)> {
        match self {
            Builtin::Read => read_file(args, world),
            Builtin::Write => write_file(args, world),
            Builtin::Edit => edit_file(args, world),
        }
        .map_err(|error| anyhow::anyhow!("{name}: {error}"))
        .map(|text| (text, false))
    }
}

fn resolve_path(world: &World, path: &str) -> PathBuf {
    // In a real container the agent directory is mounted at /agent; the harness puts it under
    // the workspace at .pi/agent so one temporary directory holds everything.
    if let Some(rest) = path
        .strip_prefix("/agent/")
        .or_else(|| path.strip_prefix("agent/"))
    {
        return world.workspace().join(".pi").join("agent").join(rest);
    }
    let relative = path.strip_prefix("/workspace/").unwrap_or(path);
    let relative = relative.strip_prefix('/').unwrap_or(relative);
    world.workspace().join(relative)
}

fn read_file(args: &Value, world: &World) -> anyhow::Result<String> {
    let path = args["path"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("`path` is required"))?;
    let content = std::fs::read_to_string(resolve_path(world, path))
        .with_context(|| format!("reading {path}"))?;
    let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = args["limit"].as_u64().map(|limit| limit as usize);
    let lines: Vec<&str> = content.lines().skip(offset - 1).collect();
    let lines = match limit {
        Some(limit) => &lines[..lines.len().min(limit)],
        None => &lines[..],
    };
    Ok(lines.join(
        "
",
    ))
}

fn write_file(args: &Value, world: &World) -> anyhow::Result<String> {
    let path = args["path"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("`path` is required"))?;
    let content = args["content"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("`content` is required"))?;
    let absolute = resolve_path(world, path);
    if let Some(parent) = absolute.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&absolute, content).with_context(|| format!("writing {path}"))?;
    Ok(format!("Wrote {} bytes to {path}.", content.len()))
}

fn edit_file(args: &Value, world: &World) -> anyhow::Result<String> {
    let path = args["path"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("`path` is required"))?;
    let absolute = resolve_path(world, path);
    let mut content = std::fs::read_to_string(&absolute)
        .with_context(|| format!("reading {path} before the edit"))?;
    let mut edits: Vec<(String, String)> = Vec::new();
    let mut add = |value: &Value| -> anyhow::Result<()> {
        let old = value["oldText"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("`oldText` is required"))?;
        let new = value["newText"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("`newText` is required"))?;
        edits.push((old.to_owned(), new.to_owned()));
        Ok(())
    };
    match &args["edits"] {
        Value::Array(list) => {
            for edit in list {
                add(edit)?;
            }
        }
        Value::Object(_) => add(&args["edits"])?,
        Value::String(text) => {
            let parsed: Value =
                serde_json::from_str(text).with_context(|| "`edits` is a string but not JSON")?;
            match parsed {
                Value::Array(list) => {
                    for edit in &list {
                        add(edit)?;
                    }
                }
                Value::Object(_) => add(&parsed)?,
                _ => anyhow::bail!("`edits` must be an array or an object"),
            }
        }
        _ => {
            if !args["oldText"].is_null() {
                add(args)?;
            } else {
                anyhow::bail!("`edits` must contain at least one replacement");
            }
        }
    }
    if edits.is_empty() {
        anyhow::bail!("`edits` must contain at least one replacement");
    }
    for (old, new) in &edits {
        if old.is_empty() {
            anyhow::bail!("`oldText` must not be empty");
        }
        let count = content.matches(old).count();
        if count == 0 {
            anyhow::bail!("could not find the exact text in {path}");
        }
        if count > 1 {
            anyhow::bail!("found {count} occurrences of the text in {path}; it must be unique");
        }
        content = content.replacen(old, new, 1);
    }
    std::fs::write(&absolute, &content).with_context(|| format!("writing {path}"))?;
    Ok(format!(
        "Successfully replaced {} block(s) in {path}.",
        edits.len()
    ))
}

impl Surface {
    pub async fn build(plugin: Box<dyn Plugin>, work_dir: &Path) -> anyhow::Result<Self> {
        Self::build_with(plugin, work_dir, false).await
    }

    pub async fn build_engine_language(work_dir: &Path) -> anyhow::Result<Self> {
        Self::build_with(Box::new(EngineSubject), work_dir, true).await
    }

    async fn build_with(
        plugin: Box<dyn Plugin>,
        work_dir: &Path,
        engine_language: bool,
    ) -> anyhow::Result<Self> {
        let manifest = plugin.manifest();
        let rust_tools: Vec<Tool> = plugin
            .tools()
            .into_iter()
            .filter(|tool| tool.min_access <= Access::User)
            .collect();
        let extensions = plugin.extensions();
        let defaults = default_settings(plugin.as_ref());

        let mut definitions: Vec<ToolDef> = Builtin::definitions();
        definitions.extend(rust_tools.iter().map(|tool| ToolDef {
            name: tool.name.to_owned(),
            description: tool.description.to_owned(),
            schema: tool.schema.clone(),
            kind: ToolKind::Rust,
            writes: tool.mode == ToolMode::Writes,
        }));

        let mut runner = None;
        if !extensions.is_empty() {
            let extension_runner = ExtensionRunner::new(work_dir, manifest.id, &extensions)?;
            let env = extension_env(manifest, &plugin.settings(), &defaults);
            for extension in &extensions {
                let registered = extension_runner
                    .list(extension.file, &env)
                    .await
                    .with_context(|| {
                        format!(
                            "loading the pi extension `{}` of plugin `{}`",
                            extension.file, manifest.id
                        )
                    })?;
                let mut by_name: HashMap<String, RegisteredTool> = registered
                    .into_iter()
                    .map(|tool| (tool.name.clone(), tool))
                    .collect();
                for (name, description, mode) in extension.tools {
                    if *name == GET_TOOLS || *name == GET_TOOL_SCHEMA {
                        bail!(
                            "the pi extension `{}` declares the reserved system tool `{name}`",
                            extension.file
                        );
                    }
                    let Some(tool) = by_name.remove(*name) else {
                        bail!(
                            "the pi extension `{}` declares `{name}` to the host but does not register it",
                            extension.file
                        );
                    };
                    let description = if tool.description.trim().is_empty() {
                        (*description).to_owned()
                    } else {
                        tool.description
                    };
                    definitions.push(ToolDef {
                        name: (*name).to_owned(),
                        description,
                        schema: parameters(tool.parameters),
                        kind: ToolKind::Extension {
                            file: extension.file.to_owned(),
                        },
                        writes: *mode == ToolMode::Writes,
                    });
                }
            }
            runner = Some(extension_runner);
        }

        let mut seen = std::collections::HashSet::new();
        for definition in &definitions {
            if !seen.insert(definition.name.as_str()) {
                bail!(
                    "plugin `{}` declares the tool `{}` twice",
                    manifest.id,
                    definition.name
                );
            }
        }

        Ok(Self {
            plugin,
            rust_tools,
            extensions,
            definitions,
            runner,
            engine_language,
        })
    }

    pub fn tool_names(&self) -> Vec<&str> {
        self.definitions
            .iter()
            .map(|tool| tool.name.as_str())
            .collect()
    }

    /// The system prompt for one case: the dataset's base, then the plugin's own sections.
    pub async fn system_prompt(
        &self,
        world: &World,
        case: &Case,
        base: &str,
    ) -> anyhow::Result<(String, Settings)> {
        let settings = self.settings_for(case)?;
        let call = self.call(&settings, world);
        let mut sections: Vec<Section> = self
            .plugin
            .prompt(&call)
            .await
            .into_iter()
            .filter(|section| {
                self.plugin
                    .manifest()
                    .has(icarus_plugin_api::Capability::Prompt(section.part))
            })
            .collect();
        sections.sort_by_key(|section| section.order);

        let mut prompt = Prompt::default();
        for section in sections {
            match section.part {
                PromptPart::Soul => prompt.soul.push(section),
                PromptPart::Context => prompt.context.push(section),
                PromptPart::Rules => prompt.rules.push(section),
            }
        }
        if self.engine_language {
            prompt.rules.push(icarus_plugin_host::language_rule(
                case.language.as_deref().unwrap_or("en"),
            ));
        }
        prompt.collections = if case.tools {
            self.collections(&settings, world).await
        } else {
            Vec::new()
        };

        let mut blocks = Vec::new();
        let base = base.trim();
        if !base.is_empty() {
            blocks.push(base.to_owned());
        }
        let rendered = prompt.render();
        if !rendered.trim().is_empty() {
            blocks.push(rendered);
        }
        if self
            .plugin
            .manifest()
            .has(icarus_plugin_api::Capability::Session)
        {
            let catalog = self.skill_catalog(&call, world).await?;
            if !catalog.is_empty() {
                blocks.push(catalog);
            }
        }
        Ok((blocks.join("\n\n"), settings))
    }

    /// Write the plugin's session files into the harness `agent` directory and render the
    /// skill catalog the way pi does: name, description and the file path the model can read.
    async fn skill_catalog(&self, call: &Call, world: &World) -> anyhow::Result<String> {
        let files = self.plugin.session_files(call).await?;
        let agent = world.workspace().join(".pi").join("agent");
        let mut entries = Vec::new();
        for file in files {
            let path = agent.join(&file.path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, &file.content)?;
            if !file.path.starts_with("skills/") {
                continue;
            }
            let Some((name, description)) = skill_frontmatter(&file.content) else {
                continue;
            };
            entries.push(format!(
                "  <skill>\n    <name>{}</name>\n    <description>{}</description>\n    <location>/workspace/.pi/agent/{}</location>\n  </skill>",
                escape_xml(&name),
                escape_xml(&description),
                file.path
            ));
        }
        if entries.is_empty() {
            return Ok(String::new());
        }
        Ok(format!(
            "<available_skills>\n{}\n</available_skills>",
            entries.join("\n")
        ))
    }

    /// The tools as an OpenAI-compatible `tools` array. A private conversation gets no writing
    /// tools, matching the host's catalog and pi's excluded built-ins.
    pub async fn openai_tools(
        &self,
        settings: &Settings,
        world: &World,
        private: bool,
    ) -> Vec<Value> {
        let extension_allowed = self.extensions_allowed(private);
        let collections = self.collections(settings, world).await;
        let mut definitions: Vec<(String, String, Value)> = self
            .definitions
            .iter()
            .filter(|tool| match &tool.kind {
                ToolKind::Extension { .. } => !private || (extension_allowed && !tool.writes),
                _ => !private || !tool.writes,
            })
            .map(|tool| {
                (
                    tool.name.clone(),
                    tool.description.clone(),
                    tool.schema.clone(),
                )
            })
            .collect();
        if !collections.is_empty() {
            for tool in system_tools() {
                if !definitions.iter().any(|known| known.0 == tool.name) {
                    definitions.push((tool.name, tool.description, tool.schema));
                }
            }
            for collection in &collections {
                if collection.source == "engine" {
                    continue;
                }
                for tool in &collection.tools {
                    if definitions.iter().any(|known| known.0 == tool.name) {
                        continue;
                    }
                    definitions.push((
                        tool.name.clone(),
                        tool.description.clone(),
                        parameters(tool.schema.clone()),
                    ));
                }
            }
        }
        definitions
            .into_iter()
            .map(|(name, description, schema)| {
                json!({
                    "type": "function",
                    "function": {
                        "name": name,
                        "description": description,
                        "parameters": schema,
                    },
                })
            })
            .collect()
    }

    /// Run one tool call. A tool error is text for the model, exactly like the bridge's answer.
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: &str,
        settings: &Settings,
        world: &World,
    ) -> anyhow::Result<(String, bool)> {
        self.call_tool_with(name, arguments, settings, world, false)
            .await
    }

    async fn call_tool_with(
        &self,
        name: &str,
        arguments: &str,
        settings: &Settings,
        world: &World,
        setup: bool,
    ) -> anyhow::Result<(String, bool)> {
        let args: Value = if arguments.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(arguments)
                .with_context(|| format!("the arguments of `{name}` are not JSON: {arguments}"))?
        };
        if name == GET_TOOLS || name == GET_TOOL_SCHEMA {
            return Ok(self.call_system_tool(name, &args, settings, world).await);
        }
        if let Some(definition) = self.definitions.iter().find(|tool| tool.name == name) {
            if !setup && world.private() && definition.writes {
                return Ok((
                    format!(
                        "This is a private conversation: files and memory are read-only, so `{name}` is unavailable. Nothing was changed."
                    ),
                    true,
                ));
            }
            return match &definition.kind {
                ToolKind::Rust => {
                    let tool = self
                        .rust_tools
                        .iter()
                        .find(|tool| tool.name == name)
                        .with_context(|| format!("the tool `{name}` has no handler"))?;
                    let private = if setup { false } else { world.private() };
                    let call = self.call_with_private(settings, world, private);
                    match tool.call(args, call).await {
                        Ok(out) => Ok((out.text, out.is_error)),
                        Err(error) => Ok((format!("the tool `{name}` failed: {error}"), true)),
                    }
                }
                ToolKind::Extension { file } => {
                    let runner = self
                        .runner
                        .as_ref()
                        .context("the plugin has no extension runner")?;
                    let mut env =
                        extension_env(self.plugin.manifest(), &self.plugin.settings(), settings);
                    env.push((
                        "EVAL_CWD".to_owned(),
                        world.workspace().to_string_lossy().into_owned(),
                    ));
                    runner.call(file, name, &args, &env).await
                }
                ToolKind::Builtin(builtin) => builtin.call(name, &args, world),
            };
        }
        // A dynamic collection tool (for example one exposed by an MCP server).
        let private = if setup { false } else { world.private() };
        let call = self.call_with_private(settings, world, private);
        for collection in self.plugin.tool_collections(&call).await {
            if !collection.tools.iter().any(|tool| tool.name == name) {
                continue;
            }
            if !setup && world.private() {
                return Ok((
                    format!(
                        "This is a private conversation: files and memory are read-only, so `{name}` is unavailable. Nothing was changed."
                    ),
                    true,
                ));
            }
            return match self.plugin.call_collection_tool(&call, name, args).await {
                Ok(Some(out)) => Ok((out.text, out.is_error)),
                Ok(None) => anyhow::bail!("the model called an unknown tool `{name}`"),
                Err(error) => Ok((format!("the tool `{name}` failed: {error}"), true)),
            };
        }
        if !setup && world.private() {
            return Ok((
                format!(
                    "This is a private conversation: files and memory are read-only, so `{name}` is unavailable. Nothing was changed."
                ),
                true,
            ));
        }
        // A lazy collection tool may not be listed yet (MCP discovered on demand).
        match self.plugin.call_collection_tool(&call, name, args).await {
            Ok(Some(out)) => Ok((out.text, out.is_error)),
            Ok(None) => anyhow::bail!("the model called an unknown tool `{name}`"),
            Err(error) => Ok((format!("the tool `{name}` failed: {error}"), true)),
        }
    }

    /// The plugin's tool collection plus any dynamic collections, prefixed by the built-in Tools
    /// collection when at least one collection exists.
    async fn collections(&self, settings: &Settings, world: &World) -> Vec<ToolCollection> {
        let private = world.private();
        let call = self.call(settings, world);
        let mut tools: Vec<ToolInfo> = self
            .rust_tools
            .iter()
            .filter(|tool| !private || tool.mode == ToolMode::ReadOnly)
            .map(|tool| ToolInfo {
                name: tool.name.to_owned(),
                description: tool.description.to_owned(),
                schema: tool.schema.clone(),
                plugin: self.plugin.manifest().id,
            })
            .collect();
        if self.extensions_allowed(private) {
            for extension in &self.extensions {
                for (name, description, _) in extension.tools {
                    if tools.iter().any(|known| known.name == *name) {
                        continue;
                    }
                    tools.push(ToolInfo {
                        name: (*name).to_owned(),
                        description: (*description).to_owned(),
                        schema: Value::Null,
                        plugin: self.plugin.manifest().id,
                    });
                }
            }
        }
        let mut collections = Vec::new();
        if !tools.is_empty() {
            let manifest = self.plugin.manifest();
            collections.push(ToolCollection::new(
                manifest.name,
                manifest.description,
                self.plugin.tool_visibility(),
                tools,
                manifest.id,
            ));
        }
        if self.plugin.manifest().has(Capability::Tools) {
            for mut collection in self.plugin.tool_collections(&call).await {
                collection.source = self.plugin.manifest().id;
                collections.push(collection);
            }
        }
        if !collections.is_empty() {
            collections.insert(0, system_collection());
        }
        collections
    }

    async fn call_system_tool(
        &self,
        name: &str,
        args: &Value,
        settings: &Settings,
        world: &World,
    ) -> (String, bool) {
        if name == GET_TOOLS {
            let Some(collection_name) = args
                .get("collection_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            else {
                return ("`collection_name` is required".to_owned(), true);
            };
            let collections = self.collections(settings, world).await;
            let wanted = collection_name.to_lowercase();
            if let Some(collection) = collections
                .iter()
                .find(|collection| collection.name.to_lowercase() == wanted)
            {
                if collection.source != "engine"
                    && (collection.tools.is_empty() || collection.needs_probe)
                {
                    let call = self.call(settings, world);
                    match self
                        .plugin
                        .describe_collection(&call, collection_name)
                        .await
                    {
                        Ok(Some(probed)) => return (probed.described(), false),
                        Ok(None) => {}
                        Err(error) => return (format!("{error:#}"), true),
                    }
                }
                return (collection.described(), false);
            }
            let call = self.call(settings, world);
            match self
                .plugin
                .describe_collection(&call, collection_name)
                .await
            {
                Ok(Some(collection)) => return (collection.described(), false),
                Ok(None) => {}
                Err(error) => return (format!("{error:#}"), true),
            }
            return (
                format!("there is no tool collection `{collection_name}` in this conversation"),
                true,
            );
        }
        if name == GET_TOOL_SCHEMA {
            let Some(tool_name) = args
                .get("tool_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            else {
                return ("`tool_name` is required".to_owned(), true);
            };
            let collections = self.collections(settings, world).await;
            for collection in &collections {
                if let Some(tool) = collection.tools.iter().find(|tool| tool.name == tool_name) {
                    let schema = if tool.schema.is_null() {
                        "(not available)".to_owned()
                    } else {
                        serde_json::to_string_pretty(&tool.schema)
                            .unwrap_or_else(|_| "{}".to_owned())
                    };
                    return (
                        format!(
                            "Tool: `{}`\nCollection: {}\nDescription: {}\nSchema:\n{}",
                            tool.name, collection.name, tool.description, schema
                        ),
                        false,
                    );
                }
            }
            return (
                format!("there is no tool `{tool_name}` in this conversation"),
                true,
            );
        }
        (format!("there is no system tool `{name}`"), true)
    }

    /// Per-turn volatile text the plugin contributes to the last user message.
    pub async fn context(&self, settings: &Settings, world: &World) -> Option<String> {
        if !self.plugin.manifest().has(Capability::Context) {
            return None;
        }
        let text = self.plugin.context(&self.call(settings, world)).await?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }

    /// Run one event the way the host does: every plugin that declared `Events` gets it.
    pub async fn emit(
        &self,
        event: &Event,
        settings: &Settings,
        world: &World,
    ) -> anyhow::Result<()> {
        if !self.plugin.manifest().has(Capability::Events) {
            return Ok(());
        }
        self.plugin.event(event, &self.call(settings, world)).await
    }

    /// One `Call` with this case's settings and world. The world is what the dataset declares:
    /// a person, a chat, groups and the plugin's own rows; nothing else is faked.
    fn call(&self, settings: &Settings, world: &World) -> Call {
        self.call_with_private(settings, world, world.private())
    }

    fn call_with_private(&self, settings: &Settings, world: &World, private: bool) -> Call {
        let manifest = self.plugin.manifest();
        Call {
            plugin: manifest.id,
            user: world.user().cloned(),
            access: world.user().map(|user| user.access).unwrap_or(Access::User),
            chat: world.chat(),
            db: world.db().clone(),
            objects: world.objects(),
            settings: Arc::new(settings.clone()),
            files: None,
            workspace: Some(world.workspace().to_path_buf()),
            panel_url: world.panel_url().map(str::to_owned),
            network: None,
            secrets: if manifest.has(Capability::Secrets) {
                Some(world.secrets())
            } else {
                None
            },
            user_secrets: if manifest.has(Capability::UserSecrets) {
                Some(world.user_secrets())
            } else {
                None
            },
            browser: if manifest.has(Capability::Browser) {
                Some(world.browser())
            } else {
                None
            },
            model: if manifest.has(Capability::Model) {
                world.model()
            } else {
                None
            },
            turns: None,
            delivery: if manifest.has(Capability::Delivery) {
                Some(world.delivery())
            } else {
                None
            },
            interactions: if manifest.has(Capability::Interactions) {
                Some(world.interactions())
            } else {
                None
            },
            read_only: false,
            private,
        }
    }

    /// Seed the case's collections and records through the plugin's own tools, so they get
    /// real vectors and follow the same validation as the live system.
    pub async fn seed_collections(
        &self,
        world: &World,
        collections: &[SeedCollection],
        settings: &Settings,
    ) -> anyhow::Result<()> {
        for collection in collections {
            let scope = if collection
                .group
                .as_deref()
                .map(str::trim)
                .is_some_and(|group| !group.is_empty())
            {
                "group".to_owned()
            } else {
                collection
                    .scope
                    .clone()
                    .unwrap_or_else(|| "personal".to_owned())
            };
            let description = if collection.description.trim().is_empty() {
                format!("Facts about {}", collection.name)
            } else {
                collection.description.clone()
            };
            let args = json!({
                "name": collection.name,
                "description": description,
                "scope": scope,
                "group": collection.group,
            });
            let (text, is_error) = self
                .call_tool_with(
                    "create_collection",
                    &args.to_string(),
                    settings,
                    world,
                    true,
                )
                .await?;
            if is_error {
                bail!("seeding collection `{}` failed: {text}", collection.name);
            }
            for record in &collection.records {
                let args = json!({
                    "collection": collection.name,
                    "text": record.text,
                    "scope": scope,
                    "group": collection.group,
                    "distinct": true,
                });
                let (text, is_error) = self
                    .call_tool_with("add_memory", &args.to_string(), settings, world, true)
                    .await?;
                if is_error {
                    bail!(
                        "seeding collection `{}` record {:?} failed: {text}",
                        collection.name,
                        record.text
                    );
                }
            }
        }
        Ok(())
    }

    pub fn settings_for(&self, case: &Case) -> anyhow::Result<Settings> {
        let declared = self.plugin.settings();
        for key in case.settings.keys() {
            if !declared.iter().any(|def| def.key == key) {
                bail!(
                    "the case `{}` sets `{key}`, which plugin `{}` does not declare",
                    case.id,
                    self.plugin.manifest().id
                );
            }
        }
        let values: BTreeMap<String, Value> = case.settings.clone().into_iter().collect();
        Ok(Settings::new(values).with_defaults(&declared))
    }

    fn extensions_allowed(&self, private: bool) -> bool {
        !private
            || self.extensions.iter().all(|extension| {
                extension
                    .tools
                    .iter()
                    .all(|(_, _, mode)| *mode == ToolMode::ReadOnly)
            })
    }
}

fn default_settings(plugin: &dyn Plugin) -> Settings {
    Settings::default().with_defaults(&plugin.settings())
}

/// The setting environment the host writes for a pi extension at session start (D14).
fn extension_env(
    manifest: &icarus_plugin_api::Manifest,
    definitions: &[icarus_plugin_api::SettingDef],
    settings: &Settings,
) -> Vec<(String, String)> {
    let mut object = Map::new();
    let mut env = Vec::new();
    for (key, value) in settings.as_map() {
        let declared = definitions
            .iter()
            .find(|def| def.key == key)
            .is_some_and(|def| def.kind != SettingKind::Secret);
        if !declared {
            continue;
        }
        object.insert(key.clone(), value.clone());
        let value = match value.as_str() {
            Some(text) => text.to_owned(),
            None => value.to_string(),
        };
        env.push((
            icarus_plugin_api::settings::setting_env(manifest, key),
            value,
        ));
    }
    env.push((
        icarus_plugin_api::settings::settings_env(manifest),
        Value::Object(object).to_string(),
    ));
    env
}

fn parameters(schema: Value) -> Value {
    if schema.get("type").and_then(Value::as_str) == Some("object") {
        schema
    } else {
        json!({ "type": "object", "properties": {} })
    }
}

fn skill_frontmatter(content: &str) -> Option<(String, String)> {
    let normalized = content.replace("\r\n", "\n");
    let rest = normalized.strip_prefix("---\n")?;
    let end = rest.find("\n---")?;
    let front = &rest[..end];
    let mut name = None;
    let mut description = None;
    for line in front.lines() {
        if let Some(value) = line.strip_prefix("name:") {
            name = Some(yaml_scalar(value));
        } else if let Some(value) = line.strip_prefix("description:") {
            description = Some(yaml_scalar(value));
        }
    }
    Some((name?, description?))
}

fn yaml_scalar(raw: &str) -> String {
    let value = raw.trim();
    if value.starts_with('"') {
        serde_json::from_str::<String>(value).unwrap_or_else(|_| value.trim_matches('"').to_owned())
    } else {
        value.to_owned()
    }
}

fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
