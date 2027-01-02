//! What a plugin declares about itself, and what that grants it.

use serde::Serialize;

/// One declared privilege. Everything the host checks at startup is one of these: a tool needs
/// `Tools`, a migration needs `Schema`, a panel page needs `Ui`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Capability {
    /// A PostgreSQL schema of its own, `plugin_<id>`, with migrations.
    Schema,
    /// The engine API: chats, folders, people, groups.
    Objects,
    /// Start a turn in a read-only chat owned by a named person: scheduled tasks.
    Turns,
    /// `data_dir/plugins/<id>` and nothing else.
    Files,
    /// Named doors in the vault, audited like every other key read.
    Secrets,
    /// A person's own named secrets in the vault, scoped to that person and audited.
    UserSecrets,
    /// Declared settings, install-, group- or person-scoped.
    Settings,
    /// A part of the system prompt.
    Prompt(PromptPart),
    /// Per-turn volatile text appended to the last user message, never to the system prompt.
    Context,
    /// Tools and their handlers.
    Tools,
    /// Slash commands and their handlers, offered in the palette and in Telegram.
    Commands,
    /// One-shot completions by role.
    Model,
    /// `turn.settled`, `chat.created`, `chat.titled`, `person.created`.
    Events,
    /// Periodic work, single-flight.
    Jobs,
    /// Pages in "AI capabilities", and their routes.
    Ui,
    /// Reading the assembled prompt report for the panel, without side effects.
    PromptInspect,
    /// A typed API other plugins may call.
    PluginApi,
    /// A file the plugin owns, resolved for a local-file path in a chat answer.
    LocalFiles,
    /// A TypeScript pi extension shipped into the container.
    PiExtension,
    /// Files written into the agent directory before pi starts, for the person the session is
    /// for: a harness feature configured through its own file rather than through an extension.
    Session,
    /// Direct Telegram messages to the caller or people who share a group with them.
    Delivery,
    /// Prompts the person in the conversation's channel (a link button with a cancel action,
    /// or a secure credential request in the panel).
    Interactions,
    /// A browser driven on the chat owner's behalf by the service.
    Browser,
    /// TCP connections through the host's network door (`Call::network`), which routes through
    /// enabled providers such as tailscale before falling back to plain TCP.
    Network,
    /// Contributes a route to the host's network door (`Plugin::network_provider`): hosts this
    /// plugin can reach are dialled through it by any plugin with `Network`.
    NetworkProvider,
}

/// Which part of the system prompt a section is. Soul and tools are deliberately separate: a
/// voice-only plugin and a tool-only plugin are different products.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PromptPart {
    /// The identity: who the assistant is. Replaces the whole soul; empty until a persona exists.
    Soul,
    /// Stable context: memory core, channel, workspace.
    Context,
    /// Trailing rules: output format, channel instructions.
    Rules,
}

/// What a plugin is. `id` names the schema (`plugin_<id>`), its routes (`/api/plugins/<id>`), its
/// settings prefix and the env prefix of its pi extension, so it is lowercase ASCII.
pub struct Manifest {
    pub id: &'static str,
    pub name: &'static str,
    /// One sentence for the panel's plugin list: what the plugin gives the agent.
    pub description: &'static str,
    pub version: &'static str,
    /// The [`crate::ABI`] the plugin was written against.
    pub abi: u32,
    /// Plugins whose API this one calls. Turning this one on turns them on first.
    pub requires: &'static [&'static str],
    pub capabilities: &'static [Capability],
}

impl Manifest {
    pub fn has(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }

    /// The PostgreSQL schema the host creates for it.
    pub fn schema(&self) -> String {
        format!("plugin_{}", self.id)
    }
}
