//! The plugin itself: a manifest, a few defaulted methods and nothing else.

use std::{any::Any, future::Future, pin::Pin, sync::Arc, time::Duration};

use async_trait::async_trait;
use axum::Router;
use icarus_core::Access;
use sea_orm::DatabaseConnection;

use crate::{Call, Event, Manifest, Migration, Result, RouteHost, Section, SettingDef, Tool};

/// A page in "AI capabilities". The markup is the panel crate's (D3); the service declares the id
/// and the level, so the server stays authoritative for who may open it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageDef {
    pub id: &'static str,
    pub min_access: Access,
}

impl PageDef {
    pub const fn user(id: &'static str) -> Self {
        Self {
            id,
            min_access: Access::User,
        }
    }

    pub const fn admin(id: &'static str) -> Self {
        Self {
            id,
            min_access: Access::Admin,
        }
    }
}

type JobRun = dyn Fn(Call) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> + Send + Sync;

/// Periodic work. The host runs one instance of each at a time, like the existing watchdog.
pub struct Job {
    pub name: &'static str,
    pub interval: Duration,
    run: Arc<JobRun>,
}

impl Job {
    pub fn new<F, Fut>(name: &'static str, interval: Duration, run: F) -> Self
    where
        F: Fn(Call) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let run = Arc::new(run);
        Self {
            name,
            interval,
            run: Arc::new(move |call| {
                let run = run.clone();
                Box::pin(async move { run(call).await })
            }),
        }
    }

    pub async fn tick(&self, call: Call) -> Result<()> {
        (self.run)(call).await
    }
}

/// A TypeScript extension shipped into the container: the host writes the source into the agent
/// directory and passes it to pi with `-e`, in dependency order. Its settings arrive as
/// environment variables fixed at session start (D14).
#[derive(Clone, Debug)]
pub struct Extension {
    /// The file name inside the container's extension directory (`clock.ts`).
    pub file: &'static str,
    pub source: &'static str,
    /// The tools this extension registers itself, with the description the model reads. The host
    /// adds their names to the active set, next to pi's own tools, and puts the descriptions into
    /// the prompt's tool catalog.
    pub tools: &'static [(&'static str, &'static str)],
}

impl Extension {
    pub const fn new(file: &'static str, source: &'static str) -> Self {
        Self {
            file,
            source,
            tools: &[],
        }
    }

    pub const fn tools(mut self, tools: &'static [(&'static str, &'static str)]) -> Self {
        self.tools = tools;
        self
    }
}

/// A file the plugin writes into the container's agent directory before pi starts: the way to
/// configure a harness feature that is read from a file (`mcp.json`) rather than from an
/// extension. The path is relative to the agent directory.
#[derive(Clone, Debug)]
pub struct SessionFile {
    pub path: &'static str,
    pub content: String,
}

/// The host as a plugin sees it at start: who else is installed, what is enabled, and the typed
/// APIs other plugins publish.
#[async_trait]
pub trait HostApi: Send + Sync {
    fn manifests(&self) -> Vec<&'static Manifest>;
    fn enabled(&self, id: &str) -> bool;
    /// Another plugin's typed API, if it is enabled and declares `PluginApi`;
    /// `host.api("memory").and_then(|api| api.downcast_ref::<MemoryApi>())`.
    fn api(&self, id: &str) -> Option<&dyn Any>;
    /// An installation-scoped setting of any plugin.
    async fn setting(&self, plugin: &str, key: &str) -> Result<serde_json::Value>;
    fn db(&self) -> &DatabaseConnection;
}

/// One plugin. Every method is defaulted: a trivial plugin is a struct and a manifest.
#[async_trait]
pub trait Plugin: Send + Sync + 'static {
    fn manifest(&self) -> &'static Manifest;

    /// Needs `Schema`.
    fn migrations(&self) -> Vec<Migration> {
        Vec::new()
    }

    /// Needs `PluginApi`: the typed API dependents call through `HostApi::api::<T>`.
    fn api(&self) -> Option<&dyn Any> {
        None
    }

    /// Runs once at startup, before the first turn, in dependency order. Needs no capability.
    /// The host is an `Arc`, so a plugin that calls another's API keeps it and asks again per
    /// call — `host.api("memory")`.
    async fn start(&self, _host: Arc<dyn HostApi>) -> Result<()> {
        Ok(())
    }

    /// Needs `Prompt(Soul|Context|Rules)`: every returned section declares its part.
    async fn prompt(&self, _call: &Call) -> Vec<Section> {
        Vec::new()
    }

    /// Needs `Tools`.
    fn tools(&self) -> Vec<Tool> {
        Vec::new()
    }

    /// Needs `Ui`.
    fn pages(&self) -> Vec<PageDef> {
        Vec::new()
    }

    /// Needs `Ui`: routes under `/api/plugins/<id>/data`, served with this router as the state.
    fn router(&self) -> Option<Router<RouteHost>> {
        None
    }

    /// Needs `Jobs`.
    fn jobs(&self) -> Vec<Job> {
        Vec::new()
    }

    /// Needs `PiExtension`.
    fn extensions(&self) -> Vec<Extension> {
        Vec::new()
    }

    /// Needs `Session`: files written into the agent directory before pi starts, for this
    /// person. Called once per container start, not per turn.
    async fn session_files(&self, _call: &Call) -> Result<Vec<SessionFile>> {
        Ok(Vec::new())
    }

    /// Needs `Settings`.
    fn settings(&self) -> Vec<SettingDef> {
        Vec::new()
    }

    /// Needs `Events`. A failure is logged and never fails the turn.
    async fn event(&self, _event: &Event, _call: &Call) -> Result<()> {
        Ok(())
    }
}
