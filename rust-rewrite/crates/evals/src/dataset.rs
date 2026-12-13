//! The dataset: labelled conversations, shaped like the completions API.
//!
//! A case is one conversation and one label. `messages` is the conversation the human drives:
//! every `user` turn is sent to the model in order, an `assistant` turn is fixed history. The
//! model's own answers and tool calls are not in the file — they are the result the eval checks.

use std::{collections::BTreeMap, fs, path::Path};

use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Deserialize)]
pub struct Dataset {
    /// The plugin id the dataset belongs to; must match `--plugin` and the manifest.
    pub plugin: String,
    /// The base system prompt; the plugin's own prompt sections go after it.
    #[serde(default)]
    pub system: Option<String>,
    /// How many model turns one user message may take (tool loops included).
    #[serde(default = "default_max_steps")]
    pub max_steps: usize,
    pub cases: Vec<Case>,
}

#[derive(Debug, Deserialize)]
pub struct Case {
    pub id: String,
    pub messages: Vec<Message>,
    /// The labelled correct behaviour. The judge compares the transcript with this.
    pub expect: String,
    /// Plugin setting overrides for this case; the declared defaults fill the rest.
    #[serde(default)]
    pub settings: BTreeMap<String, Value>,
}

#[derive(Debug, Deserialize)]
pub struct Message {
    pub role: String,
    pub content: String,
}

impl Dataset {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("reading the dataset {}", path.display()))?;
        let dataset: Dataset = serde_json::from_str(&text)
            .with_context(|| format!("parsing the dataset {}", path.display()))?;
        dataset.validate()?;
        Ok(dataset)
    }

    fn validate(&self) -> anyhow::Result<()> {
        if self.cases.is_empty() {
            bail!("the dataset has no cases");
        }
        if self.max_steps == 0 || self.max_steps > 20 {
            bail!(
                "`max_steps` must be between 1 and 20, got {}",
                self.max_steps
            );
        }
        let mut seen = std::collections::HashSet::new();
        for case in &self.cases {
            if !seen.insert(case.id.as_str()) {
                bail!("the case id `{}` is used twice", case.id);
            }
            if case.expect.trim().is_empty() {
                bail!("the case `{}` has an empty `expect` label", case.id);
            }
            if case.messages.is_empty() {
                bail!("the case `{}` has no messages", case.id);
            }
            for message in &case.messages {
                match message.role.as_str() {
                    "user" | "assistant" => {}
                    other => bail!(
                        "the case `{}` has a `{other}` message: only `user` and `assistant` belong here, the system prompt is the dataset's `system` field",
                        case.id
                    ),
                }
            }
            if !case.messages.iter().any(|message| message.role == "user") {
                bail!("the case `{}` has no user message", case.id);
            }
        }
        Ok(())
    }
}

fn default_max_steps() -> usize {
    6
}
