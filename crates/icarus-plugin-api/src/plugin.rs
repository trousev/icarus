//! The plugin itself: a manifest, a few defaulted methods and nothing else.

use std::{any::Any, future::Future, pin::Pin, sync::Arc, time::Duration};

use async_trait::async_trait;
use axum::Router;
use chrono::{DateTime, Utc};
use icarus_core::Access;
use sea_orm::DatabaseConnection;

use crate::{
    Call, Command, Event, LocalFile, Manifest, Migration, NetworkProvider, Result, RouteHost,
    Section, SettingDef, Tool, ToolCollection, ToolMode, ToolVisibility,
};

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

/// When a job runs. A schedule is the plugin's declaration and is read-only in the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobSchedule {
    /// Started by the panel or by another plugin (`HostApi::trigger_job`).
    OnDemand,
    /// Started by the host every interval, one instance at a time.
    Every(Duration),
    /// Started by the host when the job's `next_due` callback reports a time; the callback is
    /// re-read after every run, at startup and whenever the plugin calls
    /// [`HostApi::reschedule_job`].
    Scheduled,
}

/// Progress lines a running job writes into its run log. The host persists them while the job
/// runs, so the maintenance page can show what a long reindex is doing.
#[derive(Clone)]
pub struct JobLog {
    tx: tokio::sync::mpsc::UnboundedSender<String>,
}

impl JobLog {
    pub fn new() -> (Self, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (Self { tx }, rx)
    }

    pub fn line(&self, text: impl Into<String>) {
        let _ = self.tx.send(text.into());
    }
}

type JobRun =
    dyn Fn(Call, JobLog) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> + Send + Sync;
type JobNextDue = dyn Fn(Call) -> Pin<Box<dyn Future<Output = Result<Option<DateTime<Utc>>>> + Send>>
    + Send
    + Sync;

/// Background work. The host runs one instance of each at a time and records every run.
pub struct Job {
    pub name: &'static str,
    /// The human name on the maintenance page; the id stays `name`.
    pub title: &'static str,
    pub description: &'static str,
    pub schedule: JobSchedule,
    run: Arc<JobRun>,
    next_due: Option<Arc<JobNextDue>>,
}

impl Job {
    /// The old periodic form: no progress log, the host records success or failure.
    pub fn new<F, Fut>(name: &'static str, interval: Duration, run: F) -> Self
    where
        F: Fn(Call) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let run = Arc::new(run);
        Self::with(
            name,
            name,
            "",
            JobSchedule::Every(interval),
            move |call, _log| {
                let run = run.clone();
                Box::pin(async move { run(call).await })
            },
        )
    }

    /// A scheduled job with a title, a description and a progress log, started by the host every
    /// `interval`; the maintenance page shows the same run on demand as well.
    pub fn every<F, Fut>(
        name: &'static str,
        title: &'static str,
        description: &'static str,
        interval: Duration,
        run: F,
    ) -> Self
    where
        F: Fn(Call, JobLog) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let run = Arc::new(run);
        Self::with(
            name,
            title,
            description,
            JobSchedule::Every(interval),
            move |call, log| {
                let run = run.clone();
                Box::pin(async move { run(call, log).await })
            },
        )
    }

    /// A long job the maintenance page starts on demand; `title` is what the page shows.
    pub fn on_demand<F, Fut>(
        name: &'static str,
        title: &'static str,
        description: &'static str,
        run: F,
    ) -> Self
    where
        F: Fn(Call, JobLog) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let run = Arc::new(run);
        Self::with(
            name,
            title,
            description,
            JobSchedule::OnDemand,
            move |call, log| {
                let run = run.clone();
                Box::pin(async move { run(call, log).await })
            },
        )
    }

    /// A schedule-driven job: `next_due` reads the next time the job should run (for example
    /// from the plugin's own table), and the host sleeps until it instead of polling. Call
    /// [`HostApi::reschedule_job`] after a change that could make the next due time earlier.
    pub fn scheduled<Next, NextFut, Run, RunFut>(
        name: &'static str,
        title: &'static str,
        description: &'static str,
        next_due: Next,
        run: Run,
    ) -> Self
    where
        Next: Fn(Call) -> NextFut + Send + Sync + 'static,
        NextFut: Future<Output = Result<Option<DateTime<Utc>>>> + Send + 'static,
        Run: Fn(Call, JobLog) -> RunFut + Send + Sync + 'static,
        RunFut: Future<Output = Result<()>> + Send + 'static,
    {
        let run = Arc::new(run);
        let next_due = Arc::new(next_due);
        Self {
            name,
            title,
            description,
            schedule: JobSchedule::Scheduled,
            run: Arc::new(move |call, log| {
                let run = run.clone();
                Box::pin(async move { run(call, log).await })
            }),
            next_due: Some(Arc::new(move |call| {
                let next_due = next_due.clone();
                Box::pin(async move { next_due(call).await })
            })),
        }
    }

    fn with<F>(
        name: &'static str,
        title: &'static str,
        description: &'static str,
        schedule: JobSchedule,
        run: F,
    ) -> Self
    where
        F: Fn(Call, JobLog) -> Pin<Box<dyn Future<Output = Result<()>> + Send>>
            + Send
            + Sync
            + 'static,
    {
        Self {
            name,
            title,
            description,
            schedule,
            run: Arc::new(run),
            next_due: None,
        }
    }

    pub async fn tick(&self, call: Call, log: JobLog) -> Result<()> {
        (self.run)(call, log).await
    }

    /// The next instant a schedule-driven job should run, or `None` when nothing is scheduled.
    pub async fn next_due(&self, call: Call) -> Result<Option<DateTime<Utc>>> {
        match &self.next_due {
            Some(next_due) => (next_due)(call).await,
            None => Ok(None),
        }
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
    /// The tools this extension registers itself, with the description the model reads and
    /// whether it writes. The host adds read-only names to a private conversation's active set,
    /// next to pi's own tools, and puts the descriptions into the prompt's tool catalog. An
    /// extension with any writing tool is left out of a private session entirely.
    pub tools: &'static [(&'static str, &'static str, ToolMode)],
}

impl Extension {
    pub const fn new(file: &'static str, source: &'static str) -> Self {
        Self {
            file,
            source,
            tools: &[],
        }
    }

    pub const fn tools(mut self, tools: &'static [(&'static str, &'static str, ToolMode)]) -> Self {
        self.tools = tools;
        self
    }
}

/// A file the plugin writes into the container's agent directory before pi starts: the way to
/// configure a harness feature that is read from a file (`mcp.json`) rather than from an
/// extension. The path is relative to the agent directory.
#[derive(Clone, Debug)]
pub struct SessionFile {
    pub path: String,
    pub content: String,
}

impl SessionFile {
    pub fn new(path: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            content: content.into(),
        }
    }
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
    /// Start one of this plugin's jobs on demand. The host refuses a second concurrent run.
    fn trigger_job(&self, plugin: &'static str, job: &'static str) -> Result<()>;
    /// Ask the host to re-read a scheduled job's next due time and re-arm its timer. Call it
    /// after changing the plugin's schedule state; calling it before the job runner starts is
    /// safe because the runner reads the current due time when it starts.
    fn reschedule_job(&self, plugin: &'static str, job: &'static str) -> Result<()>;
    /// The plugin's private directory (`data_dir/plugins/<id>`), for a plugin that needs it
    /// before its first call (for example to reconnect a saved session at startup). Fails when
    /// the plugin does not exist or does not declare `Files`.
    fn plugin_dir(&self, plugin: &str) -> Result<std::path::PathBuf>;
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

    /// Needs `NetworkProvider`: routes the host's network door to hosts on this plugin's
    /// network. Enabled providers are asked in registration order before plain TCP.
    fn network_provider(&self) -> Option<Arc<dyn NetworkProvider>> {
        None
    }

    /// Runs once at startup, before the first turn, in dependency order. Needs no capability.
    /// The host is an `Arc`, so a plugin that calls another's API keeps a `Weak<dyn HostApi>`
    /// (`Arc::downgrade` here, `Weak::upgrade` per call) and asks again per call —
    /// `host.api("memory")`. Storing a strong `Arc` would create a Host↔plugin cycle and keep
    /// both alive.
    async fn start(&self, _host: Arc<dyn HostApi>) -> Result<()> {
        Ok(())
    }

    /// Runs when the administrator switches the plugin off: stop background work, close
    /// listeners and release resources. A later `start` may run in the same process and sees
    /// any durable data the plugin left behind.
    async fn stop(&self) -> Result<()> {
        Ok(())
    }

    /// Needs `Prompt(Soul|Context|Rules)`: every returned section declares its part.
    async fn prompt(&self, _call: &Call) -> Vec<Section> {
        Vec::new()
    }

    /// Needs `Context`: per-turn volatile text appended to the last user message, never to the
    /// system prompt (a clock, a fresh recall). Computed once per turn.
    async fn context(&self, _call: &Call) -> Option<String> {
        None
    }

    /// Needs `Tools`.
    fn tools(&self) -> Vec<Tool> {
        Vec::new()
    }

    /// How much of this plugin's tool collection the prompt shows. Brief and normal are the
    /// cheap defaults; a plugin that wants its tools described up front can ask for more.
    fn tool_visibility(&self) -> ToolVisibility {
        ToolVisibility::Normal
    }

    /// Extra tool collections this plugin contributes for this caller (for example one per MCP
    /// server). The tool descriptors travel to pi and their calls come back to
    /// [`Plugin::call_collection_tool`].
    async fn tool_collections(&self, _call: &Call) -> Vec<ToolCollection> {
        Vec::new()
    }

    /// Resolve one collection by name for `get_tools`: the default checks this plugin's
    /// collections; a plugin that discovers tools lazily (MCP) can probe and answer here.
    async fn describe_collection(
        &self,
        call: &Call,
        collection_name: &str,
    ) -> Result<Option<ToolCollection>> {
        let wanted = collection_name.trim().to_lowercase();
        Ok(self
            .tool_collections(call)
            .await
            .into_iter()
            .find(|collection| collection.name.to_lowercase() == wanted))
    }

    /// Invoke a tool from one of this plugin's [`Plugin::tool_collections`]. `Ok(None)` means
    /// the tool is not this plugin's; `Ok(Some(..))` is the tool result, and `Err` is a real
    /// failure the model should see.
    async fn call_collection_tool(
        &self,
        _call: &Call,
        _tool_name: &str,
        _arguments: serde_json::Value,
    ) -> Result<Option<crate::ToolOut>> {
        Ok(None)
    }

    /// Needs `Commands`. Slash commands shown in the palette and accepted in Telegram.
    fn commands(&self) -> Vec<Command> {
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

    /// Resolve a local-file reference owned by this plugin (for example an artifact workspace
    /// path) after the plugin's own access check. Needs `LocalFiles`.
    async fn local_file(&self, _call: &Call, _path: &str) -> Result<Option<LocalFile>> {
        Ok(None)
    }
}
