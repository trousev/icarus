//! pi extension tools, executed for real.
//!
//! The service writes the plugin's TypeScript into the agent directory and pi loads it. The eval
//! harness does the same: it writes the source next to a tiny shim, imports it with Node's type
//! stripping, and calls the registered tool. No Docker, no pi, the same source the model would
//! reach in a session.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, bail};
use icarus_plugin_api::Extension;
use serde::Deserialize;
use serde_json::Value;
use tokio::process::Command;

const SHIM: &str = r#"
const extension = process.env.EVAL_EXTENSION;
const module = await import(new URL('./' + extension, import.meta.url).href);
const register = module.default;
if (typeof register !== 'function') {
  throw new Error(`the extension ${extension} has no default function`);
}
const tools = new Map();
const pi = {
  registerTool(tool) {
    if (!tool || typeof tool.name !== 'string') throw new Error('a tool without a name');
    tools.set(tool.name, tool);
  },
  on() {},
  getAllTools() { return [...tools.values()].map((tool) => ({ name: tool.name })); },
  getActiveTools() { return [...tools.keys()]; },
  setActiveTools() {},
};
await register(pi);
const mode = process.env.EVAL_MODE;
if (mode === 'list') {
  const list = [...tools.values()].map((tool) => ({
    name: tool.name,
    description: tool.description ?? '',
    parameters: tool.parameters ?? null,
  }));
  process.stdout.write(JSON.stringify(list));
} else if (mode === 'call') {
  const tool = tools.get(process.env.EVAL_TOOL);
  if (!tool) throw new Error(`the extension ${extension} has no tool ${process.env.EVAL_TOOL}`);
  const modelRef = process.env.EVAL_MODEL || '';
  const slash = modelRef.indexOf('/');
  const ctx = {
    cwd: process.env.EVAL_CWD || process.cwd(),
    model: slash > 0 ? { provider: modelRef.slice(0, slash), id: modelRef.slice(slash + 1) } : undefined,
  };
  const signal = new AbortController().signal;
  const result = (await tool.execute('eval-call', JSON.parse(process.env.EVAL_ARGS || '{}'), signal, undefined, ctx)) ?? {};
  process.stdout.write(JSON.stringify(result));
} else {
  throw new Error(`unknown EVAL_MODE ${mode}`);
}
"#;

#[derive(Debug, Deserialize)]
pub struct RegisteredTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub parameters: Value,
}

pub struct ExtensionRunner {
    dir: PathBuf,
}

impl ExtensionRunner {
    pub fn new(work_dir: &Path, plugin: &str, extensions: &[Extension]) -> anyhow::Result<Self> {
        let dir = work_dir.join(plugin);
        if dir.exists() {
            fs::remove_dir_all(&dir).with_context(|| format!("cleaning {}", dir.display()))?;
        }
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        fs::write(dir.join("shim.mjs"), SHIM).context("writing the extension shim")?;
        for extension in extensions {
            fs::write(dir.join(extension.file), extension.source)
                .with_context(|| format!("writing the pi extension {}", extension.file))?;
        }
        Ok(Self { dir })
    }

    pub async fn list(
        &self,
        file: &str,
        env: &[(String, String)],
    ) -> anyhow::Result<Vec<RegisteredTool>> {
        let stdout = self.run(file, "list", None, None, env).await?;
        let tools: Vec<RegisteredTool> =
            serde_json::from_str(&stdout).context("parsing the extension's tool list")?;
        let mut seen = std::collections::HashSet::new();
        for tool in &tools {
            if !seen.insert(tool.name.as_str()) {
                bail!("the extension `{file}` registers `{}` twice", tool.name);
            }
        }
        Ok(tools)
    }

    pub async fn call(
        &self,
        file: &str,
        tool: &str,
        args: &Value,
        env: &[(String, String)],
    ) -> anyhow::Result<(String, bool)> {
        let stdout = self.run(file, "call", Some(tool), Some(args), env).await?;
        let result: Value =
            serde_json::from_str(&stdout).context("parsing the extension's tool result")?;
        let text = result["content"]
            .as_array()
            .with_context(|| format!("the tool `{tool}` returned no content array: {result}"))?
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok((text, is_error))
    }

    async fn run(
        &self,
        file: &str,
        mode: &str,
        tool: Option<&str>,
        args: Option<&Value>,
        env: &[(String, String)],
    ) -> anyhow::Result<String> {
        let node = std::env::var("ICARUS_EVAL_NODE").unwrap_or_else(|_| "node".to_owned());
        let mut command = Command::new(&node);
        command
            .arg("--experimental-strip-types")
            .arg(self.dir.join("shim.mjs"))
            .current_dir(&self.dir)
            .env("EVAL_EXTENSION", file)
            .env("EVAL_MODE", mode)
            .envs(env.iter().map(|(key, value)| (key, value)));
        if let Some(tool) = tool {
            command.env("EVAL_TOOL", tool);
        }
        if let Some(args) = args {
            command.env("EVAL_ARGS", args.to_string());
        }

        let output = tokio::time::timeout(Duration::from_secs(300), command.output())
            .await
            .with_context(|| format!("running node for the extension `{file}`"))??;
        if !output.status.success() {
            bail!(
                "the pi extension `{file}` failed under node: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}
