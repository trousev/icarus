//! The plugin's AI surface: the system prompt it adds, the tools the model may call, and the
//! settings that change both. This is what the service would hand to pi for one session, without
//! the engine around it.

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::Arc,
};

use anyhow::{Context, bail};
use icarus_plugin_api::{
    Access, Call, Capability, Event, Extension, Plugin, Prompt, PromptPart, Section, SettingKind,
    Settings, Tool, ToolInfo,
};
use serde_json::{Map, Value, json};

use crate::{
    dataset::{Case, SeedMemory},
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
}

#[derive(Clone)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub schema: Value,
    kind: ToolKind,
}

#[derive(Clone)]
enum ToolKind {
    Rust,
    Extension { file: String },
}

impl Surface {
    pub async fn build(plugin: Box<dyn Plugin>, work_dir: &Path) -> anyhow::Result<Self> {
        let manifest = plugin.manifest();
        let rust_tools: Vec<Tool> = plugin
            .tools()
            .into_iter()
            .filter(|tool| tool.min_access <= Access::User)
            .collect();
        let extensions = plugin.extensions();
        let defaults = default_settings(plugin.as_ref());

        let mut definitions: Vec<ToolDef> = rust_tools
            .iter()
            .map(|tool| ToolDef {
                name: tool.name.to_owned(),
                description: tool.description.to_owned(),
                schema: tool.schema.clone(),
                kind: ToolKind::Rust,
            })
            .collect();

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
                for (name, description) in extension.tools {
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
        prompt.tools = self.catalog();

        let mut blocks = Vec::new();
        let base = base.trim();
        if !base.is_empty() {
            blocks.push(base.to_owned());
        }
        let rendered = prompt.render();
        if !rendered.trim().is_empty() {
            blocks.push(rendered);
        }
        Ok((blocks.join("\n\n"), settings))
    }

    /// The tools as an OpenAI-compatible `tools` array.
    pub fn openai_tools(&self) -> Vec<Value> {
        self.definitions
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.schema,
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
        let definition = self
            .definitions
            .iter()
            .find(|tool| tool.name == name)
            .with_context(|| format!("the model called an unknown tool `{name}`"))?;
        let args: Value = if arguments.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(arguments)
                .with_context(|| format!("the arguments of `{name}` are not JSON: {arguments}"))?
        };
        match &definition.kind {
            ToolKind::Rust => {
                let tool = self
                    .rust_tools
                    .iter()
                    .find(|tool| tool.name == name)
                    .with_context(|| format!("the tool `{name}` has no handler"))?;
                let call = self.call(settings, world);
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
                let env = extension_env(self.plugin.manifest(), &self.plugin.settings(), settings);
                runner.call(file, name, &args, &env).await
            }
        }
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
            secrets: None,
            model: if manifest.has(Capability::Model) {
                world.model()
            } else {
                None
            },
        }
    }

    /// Seed the case's memories through the plugin's own `add_memory`, so they get vectors.
    pub async fn seed(
        &self,
        world: &World,
        memories: &[SeedMemory],
        settings: &Settings,
    ) -> anyhow::Result<()> {
        for seed in memories {
            let args = json!({
                "text": seed.text,
                "section": seed.section,
                "scope": seed.scope.clone().unwrap_or_else(|| "personal".to_owned()),
                "group": seed.group,
            });
            let (text, is_error) = self
                .call_tool("add_memory", &args.to_string(), settings, world)
                .await?;
            if is_error {
                bail!("seeding {:?} failed: {text}", seed.text);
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

    fn catalog(&self) -> Vec<ToolInfo> {
        let mut tools: Vec<ToolInfo> = self
            .rust_tools
            .iter()
            .map(|tool| ToolInfo {
                name: tool.name.to_owned(),
                description: tool.description.to_owned(),
                schema: tool.schema.clone(),
                plugin: self.plugin.manifest().id,
            })
            .collect();
        for extension in &self.extensions {
            for (name, description) in extension.tools {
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
        tools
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
