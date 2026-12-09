//! pi as the harness: one container per conversation, JSONL RPC over stdio.
//!
//! `Pi` is a registry (`chat_id -> PiSession`). The first turn starts a pi container with
//! `--session-id` and `--session-dir`; later turns reuse the live container, and if it has
//! died they start a new one with the same id (the session history is on disk and survives a restart).
//! One turn per conversation: `try_turn` does not let a second request start (409).
//!
//! The reader task reads stdout all the time: `response` routes to pending requests, the other
//! events go to the broadcast. The extension writes a history snapshot to `/sessions/history.json`
//! and the service reads it after `agent_settled` and saves it to PostgreSQL. Limits, idle-kill and
//! cleanup of orphaned containers live in the watchdog, not on every HTTP turn.
//!
//! The container is started only through `ContainerRuntime`: Docker in production,
//! a fake in tests. There is no fallback to running pi on the host.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, bail};
use chrono::Utc;
use sea_orm::DatabaseConnection;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
    sync::{Mutex, OwnedMutexGuard, broadcast, oneshot},
};
use uuid::Uuid;

use crate::{
    config::Config,
    container::{CONTAINER_PREFIX, ContainerRuntime, ContainerSpec, EXTENSION_PATH},
    entity::{chat, pi_instance},
    repo,
};

/// DeepInfra is an OpenAI-compatible host that pi's catalog does not have. Its description
/// goes into `models.json` inside the container (as in the old Icarus).
const DEEPINFRA_BASE_URL: &str = "https://api.deepinfra.com/v1/openai";

pub struct Pi {
    runtime: Arc<dyn ContainerRuntime>,
    image: String,
    data_dir: PathBuf,
    provider: String,
    model: String,
    thinking: String,
    /// The provider key goes into the container as `api_key_env`; it never reaches the logs.
    api_key: Option<String>,
    api_key_env: String,
    /// Per-conversation lock: while a turn runs, a second request does not start pi.
    turns: Mutex<HashMap<Uuid, Arc<Mutex<()>>>>,
    sessions: Mutex<HashMap<Uuid, Arc<PiSession>>>,
    /// Lifecycle lock: limits and start/stop must not overtake each other.
    lifecycle: Mutex<()>,
}

/// Token usage of a turn — from `get_session_stats`; zeros when pi does not report it.
#[derive(Debug, Default, Clone, Copy)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

/// What a turn shows the panel as it arrives. Text is the visible answer, thinking is
/// reasoning, Tool* are tool calls and their results.
#[derive(Debug, Clone)]
pub enum TurnEvent {
    Text(String),
    Thinking(String),
    ToolStart {
        id: String,
        name: String,
        arg: String,
    },
    ToolEnd {
        id: String,
        result: String,
        is_error: bool,
    },
}

/// An image for pi's vision input: base64 without the data prefix.
#[derive(Debug, Clone)]
pub struct ImageInput {
    pub data: String,
    pub mime_type: String,
}

/// The file the extension writes: `{"sessionId": "...", "messages": [...]}`.
#[derive(Deserialize)]
struct History {
    messages: Vec<Value>,
}

#[derive(Clone)]
enum Event {
    Pi(Value),
    Exited,
}

/// What the reader task and the commands share.
struct Shared {
    pending: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    events: broadcast::Sender<Event>,
    dead: AtomicBool,
}

/// A live pi container for one conversation.
pub struct PiSession {
    chat_id: Uuid,
    instance_id: Uuid,
    history_path: PathBuf,
    shared: Arc<Shared>,
    stdin: Mutex<ChildStdin>,
    /// Keeps the `docker run` process: `kill_on_drop` kills it with the session.
    _child: Child,
}

impl Pi {
    pub fn new(config: &Config, runtime: Arc<dyn ContainerRuntime>) -> Self {
        Self {
            runtime,
            image: config.pi_image.clone(),
            data_dir: config.data_dir.clone(),
            provider: config.pi_provider.clone(),
            model: config.pi_model.clone(),
            thinking: config.pi_thinking.clone(),
            api_key: config.pi_api_key.clone(),
            api_key_env: config.pi_api_key_env.clone(),
            turns: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            lifecycle: Mutex::new(()),
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// Take the conversation for a turn. `None` means a turn is already running and the caller answers 409.
    pub async fn try_turn(&self, chat_id: Uuid) -> Option<OwnedMutexGuard<()>> {
        let lock = self.turns.lock().await.entry(chat_id).or_default().clone();
        lock.try_lock_owned().ok()
    }

    /// Whether a turn is running in this chat. The panel needs it for the blinking dot.
    pub async fn is_busy(&self, chat_id: Uuid) -> bool {
        let lock = self.turns.lock().await.get(&chat_id).cloned();
        match lock {
            Some(lock) => lock.try_lock().is_err(),
            None => false,
        }
    }

    /// The live session of a conversation; a dead container is replaced by a new one with the same session id.
    /// Before starting it checks the limits and drops the longest idle instances.
    pub async fn session(
        &self,
        db: &DatabaseConnection,
        chat: &chat::Model,
    ) -> anyhow::Result<Arc<PiSession>> {
        if let Some(session) = self.live(chat.id).await {
            return Ok(session);
        }
        let _lifecycle = self.lifecycle.lock().await;
        // While we waited for the lock another turn of this conversation could start the session.
        if let Some(session) = self.live(chat.id).await {
            return Ok(session);
        }
        self.drop_dead(db, chat.id).await;

        let settings = repo::settings(db).await?;
        // A new instance: free a slot if we are exactly at the limit.
        self.enforce_caps(db, &settings, Some(chat.owner_id), true)
            .await?;

        let session = self.start(db, chat).await?;
        self.sessions.lock().await.insert(chat.id, session.clone());
        Ok(session)
    }

    /// Remove the containers of the previous run and mark its rows as stopped.
    pub async fn cleanup_stale(&self, db: &DatabaseConnection) -> anyhow::Result<()> {
        self.runtime.remove_orphans(CONTAINER_PREFIX).await?;
        let stopped = repo::stop_running(db, "restart").await?;
        if stopped > 0 {
            tracing::info!(
                count = stopped,
                "pi instances of the previous run marked stopped"
            );
        }
        Ok(())
    }

    /// One watchdog tick: idle-kill, reconcile dead containers, limits.
    pub async fn watchdog_once(&self, db: &DatabaseConnection) -> anyhow::Result<()> {
        let settings = repo::settings(db).await?;
        let idle_timeout = chrono::Duration::from_std(settings.idle_timeout)?;
        let _lifecycle = self.lifecycle.lock().await;

        for instance in repo::running_instances(db).await? {
            if Utc::now() - instance.last_active_at >= idle_timeout {
                self.stop(db, &instance, "idle").await?;
                continue;
            }
            if self.live(instance.chat_id).await.is_some() {
                continue;
            }
            // No row in the registry: the container could have died on its own or been left by a crash.
            match self.runtime.running(&instance.container_name).await {
                Ok(true) => self.stop(db, &instance, "exited").await?,
                Ok(false) => {
                    repo::stop_instance(db, instance.id, "exited").await?;
                    self.sessions.lock().await.remove(&instance.chat_id);
                }
                Err(error) => {
                    tracing::warn!(container = %instance.container_name, error = %error, "watchdog: docker ps");
                }
            }
        }

        // Watchdog: exactly at the limit is fine, we kill only past it.
        self.enforce_caps(db, &settings, None, false).await
    }

    async fn live(&self, chat_id: Uuid) -> Option<Arc<PiSession>> {
        let sessions = self.sessions.lock().await;
        sessions
            .get(&chat_id)
            .filter(|session| !session.is_dead())
            .cloned()
    }

    /// Drop a dead session from the registry and close its row.
    async fn drop_dead(&self, db: &DatabaseConnection, chat_id: Uuid) {
        let dead = {
            let mut sessions = self.sessions.lock().await;
            match sessions.get(&chat_id) {
                Some(session) if session.is_dead() => sessions.remove(&chat_id),
                _ => None,
            }
        };
        if let Some(session) = dead
            && let Err(error) = repo::stop_instance(db, session.instance_id, "exited").await
        {
            tracing::warn!(error = %error, "could not mark the pi instance as stopped");
        }
    }

    /// Fit into `max_instances` and `max_per_user` by killing the oldest by `last_active_at`.
    /// `owner` is the person starting a new instance; `None` checks all the rules.
    async fn enforce_caps(
        &self,
        db: &DatabaseConnection,
        settings: &repo::Settings,
        owner: Option<Uuid>,
        reserve_new: bool,
    ) -> anyhow::Result<()> {
        loop {
            let rows = repo::running_instances(db).await?;
            let over_user = |user: Uuid| {
                let count = rows.iter().filter(|row| row.user_id == user).count() as i64;
                if reserve_new {
                    count >= settings.max_per_user
                } else {
                    count > settings.max_per_user
                }
            };
            let total = rows.len() as i64;
            let over_total = if reserve_new {
                total >= settings.max_instances
            } else {
                total > settings.max_instances
            };
            let victim = if over_total {
                rows.first()
            } else if let Some(user) = owner {
                // A new turn must not squeeze out other people's instances: the watchdog tracks their limit.
                if over_user(user) {
                    rows.iter().find(|row| row.user_id == user)
                } else {
                    None
                }
            } else {
                let users: HashSet<Uuid> = rows.iter().map(|row| row.user_id).collect();
                users
                    .into_iter()
                    .find(|user| over_user(*user))
                    .and_then(|user| rows.iter().find(|row| row.user_id == user))
            };
            let Some(victim) = victim else { break };
            self.stop(db, victim, "limit").await?;
        }
        Ok(())
    }

    /// Remove the container, drop the session from the registry and close the row.
    async fn stop(
        &self,
        db: &DatabaseConnection,
        instance: &pi_instance::Model,
        reason: &str,
    ) -> anyhow::Result<()> {
        if let Err(error) = self.runtime.remove(&instance.container_name).await {
            tracing::warn!(container = %instance.container_name, error = %error, "could not remove the pi container");
        }
        self.sessions.lock().await.remove(&instance.chat_id);
        repo::stop_instance(db, instance.id, reason).await?;
        tracing::info!(container = %instance.container_name, reason, "pi instance stopped");
        Ok(())
    }

    /// Start the conversation container: directories, the `pi_instance` row, `docker run`.
    async fn start(
        &self,
        db: &DatabaseConnection,
        chat: &chat::Model,
    ) -> anyhow::Result<Arc<PiSession>> {
        let dir = self.data_dir.join("chats").join(chat.id.to_string());
        let sessions = dir.join("sessions");
        let workspace = dir.join("workspace");
        tokio::fs::create_dir_all(&sessions)
            .await
            .with_context(|| format!("session directory {}", sessions.display()))?;
        // pi must see an empty folder in /workspace: we clean the leftovers of previous runs.
        let _ = tokio::fs::remove_dir_all(&workspace).await;
        tokio::fs::create_dir_all(&workspace)
            .await
            .with_context(|| format!("workspace {}", workspace.display()))?;
        // The old snapshot must not survive a failed turn.
        let history = sessions.join("history.json");
        let _ = tokio::fs::remove_file(&history).await;

        // pi's agent directory: models.json for DeepInfra and the rest of the container config.
        let agent = dir.join("agent");
        tokio::fs::create_dir_all(&agent)
            .await
            .with_context(|| format!("pi configuration directory {}", agent.display()))?;
        self.write_models_json(&agent).await?;

        let restart = Uuid::new_v4().simple().to_string();
        let name = format!("{CONTAINER_PREFIX}{}-{}", chat.id, &restart[..8]);
        let instance =
            repo::start_instance(db, chat.id, chat.owner_id, &name, &chat.pi_session_id).await?;
        let spec = self.spec(chat, name, &workspace, &sessions, &agent);
        let child = match self.runtime.run(&spec).await {
            Ok(child) => child,
            Err(error) => {
                let _ = repo::stop_instance(db, instance.id, "exited").await;
                return Err(error);
            }
        };
        PiSession::start(chat.id, instance.id, history, child)
    }

    /// A custom provider pi does not know. DeepInfra is described in models.json;
    /// a built-in provider must have no such file, otherwise it outlives a model change.
    async fn write_models_json(&self, agent: &Path) -> anyhow::Result<()> {
        let path = agent.join("models.json");
        if self.provider == "deepinfra" {
            tokio::fs::write(&path, deepinfra_models_json(&self.model, &self.api_key_env))
                .await
                .with_context(|| format!("models.json for {}", path.display()))?;
        } else {
            let _ = tokio::fs::remove_file(&path).await;
        }
        Ok(())
    }

    /// Everything that separates pi from the project: read-only workspace, writable sessions,
    /// an agent directory with models.json, no MCP/skills/context files and no `~/.pi` from the host.
    fn spec(
        &self,
        chat: &chat::Model,
        name: String,
        workspace: &Path,
        sessions: &Path,
        agent: &Path,
    ) -> ContainerSpec {
        let mut env = vec![
            (
                "ICARUS_HISTORY_PATH".to_owned(),
                "/sessions/history.json".to_owned(),
            ),
            ("PI_CODING_AGENT_DIR".to_owned(), "/agent".to_owned()),
        ];
        if let Some(key) = &self.api_key {
            env.push((self.api_key_env.clone(), key.clone()));
        }

        let mut args = ["--mode", "rpc"].map(str::to_owned).to_vec();
        for (flag, value) in [
            ("--provider", &self.provider),
            ("--model", &self.model),
            ("--thinking", &self.thinking),
        ] {
            args.push(flag.to_owned());
            args.push(value.clone());
        }
        args.extend(["--session-dir", "/sessions", "--session-id"].map(str::to_owned));
        args.push(chat.pi_session_id.clone());
        args.extend(
            [
                "--no-extensions",
                "-e",
                EXTENSION_PATH,
                "--no-mcp",
                "--no-skills",
                "--no-prompt-templates",
                "--no-context-files",
            ]
            .map(str::to_owned),
        );

        ContainerSpec {
            name,
            image: self.image.clone(),
            workspace: workspace.to_path_buf(),
            sessions: sessions.to_path_buf(),
            agent: agent.to_path_buf(),
            env,
            args,
        }
    }
}

/// Background task: every `pi.watchdog_interval_seconds` (re-read on each tick)
/// it does idle-kill, enforces the caps and reconciles. Not on every HTTP turn.
pub fn spawn_watchdog(pi: Arc<Pi>, db: DatabaseConnection) {
    tokio::spawn(async move {
        loop {
            let interval = match repo::settings(&db).await {
                Ok(settings) => settings.watchdog_interval,
                Err(error) => {
                    tracing::error!(error = %error, "watchdog: service settings");
                    Duration::from_secs(60)
                }
            };
            tokio::time::sleep(interval).await;
            if let Err(error) = pi.watchdog_once(&db).await {
                tracing::error!(error = %error, "watchdog pi");
            }
        }
    });
}

impl PiSession {
    fn start(
        chat_id: Uuid,
        instance_id: Uuid,
        history_path: PathBuf,
        mut child: Child,
    ) -> anyhow::Result<Arc<Self>> {
        let stdin = child.stdin.take().context("pi: no stdin")?;
        let stdout = child.stdout.take().context("pi: no stdout")?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "pi", "{line}");
                }
            });
        }
        let (events, _) = broadcast::channel(1024);
        let shared = Arc::new(Shared {
            pending: Mutex::new(HashMap::new()),
            events,
            dead: AtomicBool::new(false),
        });
        tokio::spawn(read_stdout(stdout, shared.clone()));

        Ok(Arc::new(Self {
            chat_id,
            instance_id,
            history_path,
            shared,
            stdin: Mutex::new(stdin),
            _child: child,
        }))
    }

    fn is_dead(&self) -> bool {
        self.shared.dead.load(Ordering::SeqCst)
    }

    /// Send a command and wait for the `response` with the same id.
    async fn request(&self, mut command: Value) -> anyhow::Result<Value> {
        if self.is_dead() {
            bail!("the pi container exited");
        }
        let id = Uuid::new_v4().to_string();
        let (sender, receiver) = oneshot::channel();
        command["id"] = json!(id);
        self.shared.pending.lock().await.insert(id.clone(), sender);

        let written = {
            let mut stdin = self.stdin.lock().await;
            write_json(&mut stdin, command).await
        };
        if let Err(error) = written {
            self.shared.pending.lock().await.remove(&id);
            return Err(error);
        }
        receiver.await.context("pi exited without answering")
    }

    /// Run a turn: send the last message, stream deltas into `on_event`,
    /// wait for `agent_settled`, save the history snapshot. The container stays alive.
    pub async fn run_turn(
        &self,
        db: &DatabaseConnection,
        prompt: &str,
        images: &[ImageInput],
        mut on_event: impl FnMut(TurnEvent),
    ) -> anyhow::Result<Usage> {
        // The message was accepted — that is what "who wrote last" means.
        repo::touch_instance(db, self.instance_id).await?;

        // Subscribe before the prompt: a fast answer must not be lost.
        let mut events = self.shared.events.subscribe();
        let mut command = json!({"type": "prompt", "message": prompt});
        if !images.is_empty() {
            command["images"] = Value::Array(
                images
                    .iter()
                    .map(|image| {
                        json!({
                            "type": "image",
                            "data": &image.data,
                            "mimeType": &image.mime_type,
                        })
                    })
                    .collect(),
            );
        }
        let response = self.request(command).await?;
        if response["success"] != true {
            bail!("pi rejected the request: {}", response["error"]);
        }

        loop {
            match events.recv().await {
                Ok(Event::Pi(record)) => match record["type"].as_str() {
                    Some("message_update") => {
                        let event = &record["assistantMessageEvent"];
                        if let Some(delta) = event["delta"].as_str() {
                            match event["type"].as_str() {
                                Some("text_delta") => on_event(TurnEvent::Text(delta.to_owned())),
                                Some("thinking_delta") => {
                                    on_event(TurnEvent::Thinking(delta.to_owned()));
                                }
                                _ => {}
                            }
                        }
                    }
                    Some("tool_execution_start") => {
                        let id = record["toolCallId"].as_str().unwrap_or_default();
                        if !id.is_empty() {
                            let name = record["toolName"].as_str().unwrap_or("tool");
                            on_event(TurnEvent::ToolStart {
                                id: id.to_owned(),
                                name: name.to_owned(),
                                arg: tool_arg(name, &record["args"]),
                            });
                        }
                    }
                    Some("tool_execution_end") => {
                        let id = record["toolCallId"].as_str().unwrap_or_default();
                        if !id.is_empty() {
                            on_event(TurnEvent::ToolEnd {
                                id: id.to_owned(),
                                result: tool_result_text(&record["result"]),
                                is_error: record["isError"].as_bool().unwrap_or(false),
                            });
                        }
                    }
                    Some("extension_error") => {
                        tracing::warn!(error = %record["error"], "pi extension error");
                    }
                    Some("agent_settled") => break,
                    _ => {}
                },
                Ok(Event::Exited) => bail!("the pi container exited before agent_settled"),
                Err(broadcast::error::RecvError::Lagged(count)) => {
                    bail!("{count} pi events lost");
                }
                Err(broadcast::error::RecvError::Closed) => bail!("the pi event channel is closed"),
            }
        }

        let usage = match self.request(json!({"type": "get_session_stats"})).await {
            Ok(response) if response["success"] == true => {
                let tokens = &response["data"]["tokens"];
                Usage {
                    prompt_tokens: tokens["input"].as_u64().unwrap_or_default(),
                    completion_tokens: tokens["output"].as_u64().unwrap_or_default(),
                    total_tokens: tokens["total"].as_u64().unwrap_or_default(),
                }
            }
            Ok(_) | Err(_) => Usage::default(),
        };

        let raw = tokio::fs::read_to_string(&self.history_path)
            .await
            .with_context(|| {
                format!(
                    "the extension did not write the history {}",
                    self.history_path.display()
                )
            })?;
        let history: History = serde_json::from_str(&raw).context("parsing the pi history")?;
        repo::save_history(db, self.chat_id, &history.messages).await?;
        repo::touch_instance(db, self.instance_id).await?;
        Ok(usage)
    }
}

/// Reads stdout continuously: `response` goes to pending, the rest to the broadcast.
async fn read_stdout(stdout: ChildStdout, shared: Arc<Shared>) {
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let record: Value = match serde_json::from_str(&line) {
            Ok(record) => record,
            Err(error) => {
                tracing::warn!(%error, "{line}");
                continue;
            }
        };
        if record["type"] == "response" {
            let Some(id) = record["id"].as_str() else {
                continue;
            };
            let sender = shared.pending.lock().await.remove(id);
            if let Some(sender) = sender {
                let _ = sender.send(record);
            }
            continue;
        }
        let _ = shared.events.send(Event::Pi(record));
    }
    shared.dead.store(true, Ordering::SeqCst);
    shared.pending.lock().await.clear();
    let _ = shared.events.send(Event::Exited);
}

async fn write_json(stdin: &mut ChildStdin, value: Value) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(&value)?;
    line.push(b'\n');
    stdin.write_all(&line).await?;
    stdin.flush().await?;
    Ok(())
}

/// The DeepInfra description for `models.json`. The catalog follows the old Icarus: metadata
/// for known models, cautious defaults for an unknown one (text, no reasoning).
fn deepinfra_models_json(model: &str, key_env: &str) -> String {
    let provider = json!({
        "name": "DeepInfra",
        "baseUrl": DEEPINFRA_BASE_URL,
        "api": "openai-completions",
        "apiKey": format!("${key_env}"),
        "compat": {
            // DeepSeek on DeepInfra does not accept the developer role.
            "supportsDeveloperRole": false,
            // DeepInfra knows reasoning_effort, but not thinking:{type} from the DeepSeek API.
            "thinkingFormat": "openai",
            "supportsReasoningEffort": true
        },
        "models": [deepinfra_model(model)]
    });
    let file = json!({ "providers": { "deepinfra": provider } });
    serde_json::to_string_pretty(&file).unwrap_or_default() + "\n"
}

/// Metadata of one DeepInfra model: prices and limits from their pages, for an unknown one
/// a safe text model without reasoning.
fn deepinfra_model(id: &str) -> Value {
    let (name, reasoning, input, context, max, cost) = match id {
        "deepseek-ai/DeepSeek-V4.1-Flash" => (
            "DeepSeek V4.1 Flash",
            true,
            vec!["text", "image"],
            1_048_576,
            65_536,
            Some((0.2, 0.6, 0.006, 0.2)),
        ),
        "deepseek-ai/DeepSeek-V4-Flash-0731" => (
            "DeepSeek V4 Flash 0731",
            true,
            vec!["text"],
            1_048_576,
            65_536,
            Some((0.09, 0.18, 0.018, 0.09)),
        ),
        "deepseek-ai/DeepSeek-V4-Pro-0813" => (
            "DeepSeek V4 Pro 0813",
            true,
            vec!["text"],
            1_048_576,
            65_536,
            Some((1.3, 2.6, 0.1, 1.3)),
        ),
        "zai-org/GLM-5.2" => (
            "GLM-5.2",
            true,
            vec!["text"],
            1_048_576,
            65_536,
            Some((0.75, 2.4, 0.14, 0.75)),
        ),
        "zai-org/GLM-5.3-Flash" => (
            "GLM 5.3 Flash",
            true,
            vec!["text", "image"],
            1_048_576,
            65_536,
            Some((0.15, 0.5, 0.03, 0.15)),
        ),
        _ => (id, false, vec!["text"], 131_072, 16_384, None),
    };

    let mut model = json!({
        "id": id,
        "name": name,
        "reasoning": reasoning,
        "input": input,
        "contextWindow": context,
        "maxTokens": max,
    });
    if reasoning {
        model["thinkingLevelMap"] = json!({
            "off": "none",
            "minimal": "minimal",
            "low": "low",
            "medium": "medium",
            "high": "high",
            "xhigh": "xhigh",
            "max": "max"
        });
    }
    if let Some((input, output, cache_read, cache_write)) = cost {
        model["cost"] = json!({
            "input": input,
            "output": output,
            "cacheRead": cache_read,
            "cacheWrite": cache_write
        });
    }
    model
}

/// Text of a pi message part: a string or an array of parts. Shared by the feed and by
/// tool arguments: the format is the same.
pub(crate) fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect(),
        _ => String::new(),
    }
}

/// A short argument for the tool line: a path, a command or the first meaningful
/// string argument. Everything else is compact JSON.
pub(crate) fn tool_arg(name: &str, args: &Value) -> String {
    let raw = match name {
        "bash" => args["command"].as_str(),
        "read" | "write" | "edit" => args["path"].as_str().or_else(|| args["file_path"].as_str()),
        _ => preferred_arg(args),
    };
    let raw = match raw {
        Some(value) => value.to_owned(),
        None => serde_json::to_string(args).unwrap_or_default(),
    };
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    shorten(&collapsed, 120)
}

fn preferred_arg(args: &Value) -> Option<&str> {
    const KEYS: [&str; 7] = [
        "path",
        "command",
        "query",
        "url",
        "pattern",
        "name",
        "description",
    ];
    let object = args.as_object()?;
    for key in KEYS {
        if let Some(value) = object.get(key).and_then(Value::as_str) {
            return Some(value);
        }
    }
    object.values().find_map(Value::as_str)
}

/// A tool result as one line for the panel. pi returns `content` or
/// arbitrary JSON; anything above the limit is truncated.
pub(crate) fn tool_result_text(result: &Value) -> String {
    let text = match result {
        Value::String(text) => text.clone(),
        Value::Object(object) => object
            .get("content")
            .map(content_text)
            .filter(|text| !text.is_empty())
            .or_else(|| {
                object
                    .get("output")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .or_else(|| {
                object
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| serde_json::to_string(result).unwrap_or_default()),
        Value::Null => String::new(),
        other => serde_json::to_string(other).unwrap_or_default(),
    };
    shorten(&text, 4000)
}

pub(crate) fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(limit).collect();
    short.push('…');
    short
}
