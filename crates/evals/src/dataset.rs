//! The dataset: labelled conversations, shaped like the completions API.
//!
//! A case is one conversation and one label. `messages` is the conversation the human drives:
//! every `user` turn is sent to the model in order, an `assistant` turn is fixed history. The
//! model's own answers and tool calls are not in the file — they are the result the eval checks.

use std::{collections::BTreeMap, fs, path::Path};

use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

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
    /// A case-level system prompt replacing the dataset's base prompt.
    #[serde(default)]
    pub system: Option<String>,
    /// The person's reply-language profile setting (`ru` or `en`), when the subject uses one.
    #[serde(default)]
    pub language: Option<String>,
    /// Plugin setting overrides for this case; the declared defaults fill the rest.
    #[serde(default)]
    pub settings: BTreeMap<String, Value>,
    /// Whether the main conversation gets the plugin's tools. `false` isolates a post-turn
    /// behaviour (an event handler such as background extraction) from the assistant's own tools.
    #[serde(default = "default_true")]
    pub tools: bool,
    /// The world the conversation happens in; without one the plugin gets an empty engine.
    #[serde(default)]
    pub world: Option<WorldSpec>,
}

/// The engine state a case needs: who is talking, in which chat, in which groups — and the rows
/// the case puts into the plugin's own schema.
#[derive(Debug, Default, Deserialize)]
pub struct WorldSpec {
    /// The person the conversation belongs to.
    #[serde(default)]
    pub user: Option<Uuid>,
    /// The chat the conversation happens in, bound to its persona when the plugin has one.
    #[serde(default)]
    pub chat: Option<Uuid>,
    /// The title the chat already has, as when a person renamed it themselves.
    #[serde(default)]
    pub title: Option<String>,
    /// The chat is a private conversation: files and memory are read-only.
    #[serde(default)]
    pub private: bool,
    /// The person's IANA time zone; `None` lets the clock fall back to UTC.
    #[serde(default)]
    pub timezone: Option<String>,
    /// External panel address for panel links. Missing means `https://icarus.example`; an
    /// explicit `null` tests an installation with no external URL configured.
    #[serde(default = "default_panel_url")]
    pub panel_url: Option<String>,
    /// The groups the person is a member of.
    #[serde(default)]
    pub groups: Vec<GroupSpec>,
    /// The person's chat folders at the start of the case.
    #[serde(default)]
    pub folders: Vec<FolderSpec>,
    /// Statements run in the plugin's schema after its migrations, in this order.
    #[serde(default)]
    pub sql: Vec<String>,
    /// Values in the plugin's vault door before the conversation, keyed by vault name.
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
    /// Values in the person's own vault door before the conversation, keyed by vault name.
    #[serde(default)]
    pub user_secrets: BTreeMap<String, String>,
    /// Collections with records to seed through the plugin's own tools before the conversation.
    #[serde(default)]
    pub collections: Vec<SeedCollection>,
    /// Pre-filtered delivery recipients for the fixture; shared groups are not recomputed here.
    #[serde(default)]
    pub people: Vec<RecipientSpec>,
    /// Files seeded into the case's workspace for delivery cases.
    #[serde(default)]
    pub files: Vec<WorldFile>,
    /// Whether the caller themselves can receive a Telegram direct message.
    #[serde(default = "default_true")]
    pub self_telegram_ready: bool,
}

/// One workspace file seeded for the case, at an absolute `/workspace/...` path.
#[derive(Debug, Deserialize)]
pub struct WorldFile {
    pub path: String,
    pub content: String,
}

/// One reachable person in a delivery case; the caller is always included separately.
#[derive(Debug, Deserialize)]
pub struct RecipientSpec {
    pub id: Uuid,
    pub display_name: String,
    #[serde(default = "default_true")]
    pub telegram_ready: bool,
}

#[derive(Debug, Deserialize)]
pub struct GroupSpec {
    pub id: Uuid,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct FolderSpec {
    pub id: Uuid,
    pub name: String,
}

/// One memory collection the case starts with. The harness writes it through
/// `create_collection` and `add_memory` (so it carries real vectors), then backdates it.
#[derive(Debug, Deserialize)]
pub struct SeedCollection {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// `personal` (default) or `group`.
    #[serde(default)]
    pub scope: Option<String>,
    /// The group name for `scope = "group"`.
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub records: Vec<SeedRecord>,
}

/// One record inside a seeded collection.
#[derive(Debug, Deserialize)]
pub struct SeedRecord {
    pub text: String,
    /// How many days ago the record was last edited.
    #[serde(default)]
    pub updated_days_ago: i64,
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
            if let Some(language) = &case.language
                && !icarus_core::is_locale(language)
            {
                bail!(
                    "the case `{}` sets language `{language}`: expected `ru` or `en`",
                    case.id
                );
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

pub fn default_panel_url() -> Option<String> {
    Some("https://icarus.example".to_owned())
}

fn default_max_steps() -> usize {
    6
}

fn default_true() -> bool {
    true
}
