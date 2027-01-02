//! The plugin SDK: everything a plugin crate is allowed to touch.
//!
//! A plugin is one Rust crate with a [`Manifest`] and a [`Plugin`] implementation. The host
//! (`icarus-plugin-host`) owns the registry, activation, migrations, the prompt, the tool bridge
//! and the panel routes; this crate is the contract between them. Nothing here reaches into the
//! service: the host hands a plugin a [`Call`] and the call carries the plugin's own schema, the
//! caller, the resolved settings and the few engine doors the plugin declared.

pub mod browser;
pub mod call;
pub mod collection;
pub mod command;
pub mod db;
pub mod delivery;
pub mod event;
pub mod interaction;
pub mod manifest;
pub mod migration;
pub mod model;
pub mod net;
pub mod objects;
pub mod plugin;
pub mod prompt;
pub mod report;
pub mod route;
pub mod settings;
pub mod tool;
pub mod user_secrets;

pub use async_trait::async_trait;
pub use icarus_core::{
    Access, AccessEntry, AccessGrantInput, GeneralAccessInput, GeneralScope, ObjectAccess,
    ObjectRole, SubjectKind,
};
pub use schemars::{JsonSchema, schema_for};
pub use serde_json::{Value, json};

pub use browser::{Browser, BrowserAction, BrowserElement, BrowserPage, BrowserTarget};
pub use call::Call;
pub use collection::{
    GET_TOOL_SCHEMA, GET_TOOLS, SYSTEM_TOOLS_DESCRIPTION, ToolCollection, ToolVisibility,
    empty_schema, system_collection, system_tools,
};
pub use command::{Command, CommandOut};
pub use db::Db;
pub use delivery::{
    Delivery, DeliveryFailure, DeliveryFile, DeliveryOutcome, Recipient, SentDeliveryFile,
};
pub use event::Event;
pub use interaction::{
    CredentialKind, CredentialOutcome, CredentialRequest, Interactions, LinkPrompt, LinkRequest,
    LinkState,
};
pub use manifest::{Capability, Manifest, PromptPart};
pub use migration::Migration;
pub use model::{Model, ModelRequest, Role, TranscriptionRequest};
pub use net::{NetStream, Network, NetworkProvider};
pub use objects::{
    ChatRef, FolderRef, GroupRef, ItemRef, MessageRef, Objects, Secrets, Turns, UserRef,
};
pub use plugin::{Extension, HostApi, Job, JobLog, JobSchedule, PageDef, Plugin, SessionFile};
pub use prompt::{Prompt, Section, ToolInfo};
pub use report::{
    BlockReport, PartReport, PromptReport, RenderedBlock, SourceReport, ToolSchemaCost,
    ToolSchemaReport,
};
pub use route::{RouteEnv, RouteError, RouteHost};
pub use settings::{ScopeKind, SettingDef, SettingKind, Settings};
pub use tool::{Tool, ToolMode, ToolOut, schema_of};
pub use user_secrets::UserSecrets;

/// A local file a plugin resolves for the panel or Telegram: the public name, the MIME type and
/// the bytes. The service owns the HTTP headers, size checks and image/download policy.
#[derive(Clone, Debug)]
pub struct LocalFile {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// The version of this contract. A plugin that declares another one is refused at startup:
/// a compiled-in crate cannot be linked against a different API, but a stale `abi` in a manifest
/// is still a mistake worth reporting.
pub const ABI: u32 = 9;

pub type Result<T, E = anyhow::Error> = std::result::Result<T, E>;
