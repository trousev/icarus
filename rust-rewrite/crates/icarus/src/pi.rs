//! pi как harness: один контейнер на разговор, JSONL RPC по stdio.
//!
//! `Pi` — registry (`chat_id -> PiSession`). Первый ход запускает контейнер pi с
//! `--session-id` и `--session-dir`; следующие ходы переиспользуют живой контейнер, а если он
//! умер — поднимают новый с тем же id (история сессии лежит на диске и переживает рестарт).
//! Один ход на разговор: `try_turn` не даёт второму запросу стартовать (409).
//!
//! Reader task читает stdout постоянно: `response` разносит по pending-запросам, остальные
//! события — в broadcast. Снапшот истории пишет extension в `/sessions/history.json`, сервис
//! читает его после `agent_settled` и сохраняет в PostgreSQL. Лимиты, idle-kill и уборка
//! осиротевших контейнеров — в watchdog, а не на каждый HTTP-ход.
//!
//! Контейнер запускается только через `ContainerRuntime`: в проде это Docker, в тестах —
//! подделка. Фолбэка на запуск pi на хосте нет.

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

/// DeepInfra — OpenAI-совместимый хост, которого нет в каталоге pi. Его описание
/// уезжает в `models.json` внутри контейнера (как в старом Икаре).
const DEEPINFRA_BASE_URL: &str = "https://api.deepinfra.com/v1/openai";

pub struct Pi {
    runtime: Arc<dyn ContainerRuntime>,
    image: String,
    data_dir: PathBuf,
    provider: String,
    model: String,
    thinking: String,
    /// Ключ провайдера уходит в контейнер как `api_key_env`; в логи не попадает.
    api_key: Option<String>,
    api_key_env: String,
    /// Замок на разговор: пока идёт ход, второй запрос не запускает pi.
    turns: Mutex<HashMap<Uuid, Arc<Mutex<()>>>>,
    sessions: Mutex<HashMap<Uuid, Arc<PiSession>>>,
    /// Замок на жизненный цикл: лимиты и запуск/остановка не должны обгонять друг друга.
    lifecycle: Mutex<()>,
}

/// Расход токенов хода — из `get_session_stats`; нули, если pi их не отдал.
#[derive(Debug, Default, Clone, Copy)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

/// Что ход показывает панели по мере поступления. Текст — видимый ответ, thinking —
/// размышления, Tool* — вызовы инструментов и их результаты.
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

/// Картинка для vision-входа pi: base64 без data-префикса.
#[derive(Debug, Clone)]
pub struct ImageInput {
    pub data: String,
    pub mime_type: String,
}

/// Файл, который пишет extension: `{"sessionId": "...", "messages": [...]}`.
#[derive(Deserialize)]
struct History {
    messages: Vec<Value>,
}

#[derive(Clone)]
enum Event {
    Pi(Value),
    Exited,
}

/// То, что reader task и команды делят между собой.
struct Shared {
    pending: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    events: broadcast::Sender<Event>,
    dead: AtomicBool,
}

/// Живой контейнер pi для одного разговора.
pub struct PiSession {
    chat_id: Uuid,
    instance_id: Uuid,
    history_path: PathBuf,
    shared: Arc<Shared>,
    stdin: Mutex<ChildStdin>,
    /// Держит процесс `docker run`: `kill_on_drop` гасит его вместе с сессией.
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

    /// Занять разговор на ход. `None` — ход уже идёт, вызывающий отвечает 409.
    pub async fn try_turn(&self, chat_id: Uuid) -> Option<OwnedMutexGuard<()>> {
        let lock = self.turns.lock().await.entry(chat_id).or_default().clone();
        lock.try_lock_owned().ok()
    }

    /// Идёт ли сейчас ход в этом чате. Нужно панели для мигающей точки.
    pub async fn is_busy(&self, chat_id: Uuid) -> bool {
        let lock = self.turns.lock().await.get(&chat_id).cloned();
        match lock {
            Some(lock) => lock.try_lock().is_err(),
            None => false,
        }
    }

    /// Живая сессия разговора; умерший контейнер заменяется новым с тем же session id.
    /// Перед запуском проверяет лимиты и снимает самые давно активные инстансы.
    pub async fn session(
        &self,
        db: &DatabaseConnection,
        chat: &chat::Model,
    ) -> anyhow::Result<Arc<PiSession>> {
        if let Some(session) = self.live(chat.id).await {
            return Ok(session);
        }
        let _lifecycle = self.lifecycle.lock().await;
        // Пока ждали замок, сессию мог поднять другой ход этого разговора.
        if let Some(session) = self.live(chat.id).await {
            return Ok(session);
        }
        self.drop_dead(db, chat.id).await;

        let settings = repo::settings(db).await?;
        // Новый инстанс: место освобождаем, если уже ровно лимит.
        self.enforce_caps(db, &settings, Some(chat.owner_id), true)
            .await?;

        let session = self.start(db, chat).await?;
        self.sessions.lock().await.insert(chat.id, session.clone());
        Ok(session)
    }

    /// Убрать контейнеры прошлого запуска и пометить его строки остановленными.
    pub async fn cleanup_stale(&self, db: &DatabaseConnection) -> anyhow::Result<()> {
        self.runtime.remove_orphans(CONTAINER_PREFIX).await?;
        let stopped = repo::stop_running(db, "restart").await?;
        if stopped > 0 {
            tracing::info!(
                count = stopped,
                "pi-инстансы прошлого запуска помечены остановленными"
            );
        }
        Ok(())
    }

    /// Один тик watchdog: idle-kill, reconcile умерших контейнеров, лимиты.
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
            // Строки нет в registry: контейнер мог умереть сам или остаться от сбоя.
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

        // Watchdog: ровно лимит — это допустимо, убиваем только за его границей.
        self.enforce_caps(db, &settings, None, false).await
    }

    async fn live(&self, chat_id: Uuid) -> Option<Arc<PiSession>> {
        let sessions = self.sessions.lock().await;
        sessions
            .get(&chat_id)
            .filter(|session| !session.is_dead())
            .cloned()
    }

    /// Снять из registry мёртвую сессию и закрыть её строку.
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
            tracing::warn!(error = %error, "не смог пометить pi-инстанс остановленным");
        }
    }

    /// Уложиться в `max_instances` и `max_per_user`, убивая самые давние по `last_active_at`.
    /// `owner` — человек, который запускает новый инстанс; `None` — проверка правил целиком.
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
                // Новый ход не должен выдавливать чужие инстансы: за их лимитом следит watchdog.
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

    /// Снять контейнер, убрать сессию из registry и закрыть строку.
    async fn stop(
        &self,
        db: &DatabaseConnection,
        instance: &pi_instance::Model,
        reason: &str,
    ) -> anyhow::Result<()> {
        if let Err(error) = self.runtime.remove(&instance.container_name).await {
            tracing::warn!(container = %instance.container_name, error = %error, "не смог снять контейнер pi");
        }
        self.sessions.lock().await.remove(&instance.chat_id);
        repo::stop_instance(db, instance.id, reason).await?;
        tracing::info!(container = %instance.container_name, reason, "pi-инстанс остановлен");
        Ok(())
    }

    /// Запустить контейнер разговора: каталоги, строка в `pi_instance`, `docker run`.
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
            .with_context(|| format!("каталог сессий {}", sessions.display()))?;
        // pi должен видеть в /workspace пустую папку: чистим хвосты прошлых запусков.
        let _ = tokio::fs::remove_dir_all(&workspace).await;
        tokio::fs::create_dir_all(&workspace)
            .await
            .with_context(|| format!("рабочий каталог {}", workspace.display()))?;
        // Старый снапшот не должен пережить неудачный ход.
        let history = sessions.join("history.json");
        let _ = tokio::fs::remove_file(&history).await;

        // Agent-каталог pi: models.json для DeepInfra и прочая конфигурация контейнера.
        let agent = dir.join("agent");
        tokio::fs::create_dir_all(&agent)
            .await
            .with_context(|| format!("каталог конфигурации pi {}", agent.display()))?;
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

    /// Кастомный провайдер, которого pi не знает. DeepInfra описывается в models.json;
    /// для встроенных провайдеров файла быть не должно, иначе он переживёт смену модели.
    async fn write_models_json(&self, agent: &Path) -> anyhow::Result<()> {
        let path = agent.join("models.json");
        if self.provider == "deepinfra" {
            tokio::fs::write(&path, deepinfra_models_json(&self.model, &self.api_key_env))
                .await
                .with_context(|| format!("models.json для {}", path.display()))?;
        } else {
            let _ = tokio::fs::remove_file(&path).await;
        }
        Ok(())
    }

    /// Всё, что отделяет pi от проекта: read-only workspace, сессии на запись,
    /// agent-каталог с models.json, без MCP/скиллов/контекстных файлов и без `~/.pi` с хоста.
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

/// Фоновая задача: раз в `pi.watchdog_interval_seconds` (читается заново каждый тик)
/// делает idle-kill, enforce caps и reconcile. Не на каждый HTTP-ход.
pub fn spawn_watchdog(pi: Arc<Pi>, db: DatabaseConnection) {
    tokio::spawn(async move {
        loop {
            let interval = match repo::settings(&db).await {
                Ok(settings) => settings.watchdog_interval,
                Err(error) => {
                    tracing::error!(error = %error, "watchdog: настройки сервиса");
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
        let stdin = child.stdin.take().context("pi: нет stdin")?;
        let stdout = child.stdout.take().context("pi: нет stdout")?;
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

    /// Отправить команду и дождаться `response` с тем же id.
    async fn request(&self, mut command: Value) -> anyhow::Result<Value> {
        if self.is_dead() {
            bail!("контейнер pi завершился");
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
        receiver.await.context("pi завершился, не ответив")
    }

    /// Провести ход: отправить последнюю реплику, стримить дельты в `on_event`,
    /// дождаться `agent_settled`, сохранить снапшот истории. Контейнер остаётся жить.
    pub async fn run_turn(
        &self,
        db: &DatabaseConnection,
        prompt: &str,
        images: &[ImageInput],
        mut on_event: impl FnMut(TurnEvent),
    ) -> anyhow::Result<Usage> {
        // Реплика принята — это и есть «кто написал последним».
        repo::touch_instance(db, self.instance_id).await?;

        // Подписка до prompt: быстрый ответ не должен потеряться.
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
            bail!("pi отклонил запрос: {}", response["error"]);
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
                        tracing::warn!(error = %record["error"], "ошибка расширения pi");
                    }
                    Some("agent_settled") => break,
                    _ => {}
                },
                Ok(Event::Exited) => bail!("контейнер pi завершился до agent_settled"),
                Err(broadcast::error::RecvError::Lagged(count)) => {
                    bail!("потеряно {count} событий pi");
                }
                Err(broadcast::error::RecvError::Closed) => bail!("канал событий pi закрыт"),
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
                    "extension не записал историю {}",
                    self.history_path.display()
                )
            })?;
        let history: History = serde_json::from_str(&raw).context("разбор истории pi")?;
        repo::save_history(db, self.chat_id, &history.messages).await?;
        repo::touch_instance(db, self.instance_id).await?;
        Ok(usage)
    }
}

/// Читает stdout непрерывно: `response` — в pending, остальное — в broadcast.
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

/// Описание DeepInfra для `models.json`. Каталог повторяет старый Икар: метаданные
/// известных моделей, для незнакомой — осторожные defaults (текст, без reasoning).
fn deepinfra_models_json(model: &str, key_env: &str) -> String {
    let provider = json!({
        "name": "DeepInfra",
        "baseUrl": DEEPINFRA_BASE_URL,
        "api": "openai-completions",
        "apiKey": format!("${key_env}"),
        "compat": {
            // DeepSeek на DeepInfra не принимает developer role.
            "supportsDeveloperRole": false,
            // DeepInfra знает reasoning_effort, но не thinking:{type} из DeepSeek API.
            "thinkingFormat": "openai",
            "supportsReasoningEffort": true
        },
        "models": [deepinfra_model(model)]
    });
    let file = json!({ "providers": { "deepinfra": provider } });
    serde_json::to_string_pretty(&file).unwrap_or_default() + "\n"
}

/// Метаданные одной модели DeepInfra: цены и лимиты с их страниц, для незнакомой —
/// безопасный текст без reasoning.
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

/// Текст части сообщения pi: строка или массив частей. Общий для ленты и для
/// аргументов инструментов: формат один и тот же.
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

/// Короткий аргумент для строки инструмента: путь, команда или первый осмысленный
/// строковый аргумент. Всё остальное — компактный JSON.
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

/// Результат инструмента одной строкой для панели. pi отдаёт `content` или
/// произвольный JSON; всё, что больше лимита, обрезается.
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
