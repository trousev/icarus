//! pi как harness: один долгоживущий процесс на разговор, JSONL RPC по stdio.
//!
//! `Pi` — registry (`chat_id -> PiSession`). Первый ход запускает pi с `--session-id` и
//! `--session-dir`; следующие ходы переиспользуют живой процесс, а если он умер — поднимают
//! новый с тем же id (история сессии лежит на диске и переживает рестарт сервиса).
//! Один ход на разговор: `try_turn` не даёт второму запросу стартовать (409).
//!
//! Reader task читает stdout постоянно: `response` разносит по pending-запросам, остальные
//! события — в broadcast. Снапшот истории пишет extension в `$ICARUS_HISTORY_PATH`, сервис
//! читает его после `agent_settled` и сохраняет в PostgreSQL. Процесс после хода не гасится:
//! idle-таймаут и лимиты — задача 3.
//!
//! Запуск процесса — единственное место, которое придётся заменить на docker.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, bail};
use sea_orm::DatabaseConnection;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Mutex, OwnedMutexGuard, broadcast, oneshot},
};
use uuid::Uuid;

use crate::{config::Config, entity::chat, repo};

pub struct Pi {
    bin: PathBuf,
    extension: PathBuf,
    data_dir: PathBuf,
    provider: String,
    model: String,
    thinking: String,
    env: Vec<(String, String)>,
    /// Замок на разговор: пока идёт ход, второй запрос не запускает pi.
    turns: Mutex<HashMap<Uuid, Arc<Mutex<()>>>>,
    sessions: Mutex<HashMap<Uuid, Arc<PiSession>>>,
}

/// Расход токенов хода — из `get_session_stats`; нули, если pi их не отдал.
#[derive(Debug, Default, Clone, Copy)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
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

/// Живой процесс pi для одного разговора.
pub struct PiSession {
    chat_id: Uuid,
    history_path: PathBuf,
    shared: Arc<Shared>,
    stdin: Mutex<ChildStdin>,
    /// Держит процесс: `kill_on_drop` гасит его вместе с сессией.
    _child: Child,
}

impl Pi {
    pub fn new(config: &Config) -> Self {
        Self {
            bin: config.pi.clone(),
            extension: config.pi_extension.clone(),
            data_dir: config.data_dir.clone(),
            provider: config.pi_provider.clone(),
            model: config.pi_model.clone(),
            thinking: config.pi_thinking.clone(),
            env: config.pi_env.clone(),
            turns: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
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

    /// Живая сессия разговора; умерший процесс заменяется новым с тем же session id.
    pub async fn session(&self, chat: &chat::Model) -> anyhow::Result<Arc<PiSession>> {
        let mut sessions = self.sessions.lock().await;
        if let Some(session) = sessions.get(&chat.id)
            && !session.is_dead()
        {
            return Ok(session.clone());
        }
        let session = PiSession::spawn(self, chat).await?;
        sessions.insert(chat.id, session.clone());
        Ok(session)
    }

    /// Запуск pi. Здесь же — все аргументы, которые отделяют его от проекта.
    fn launch(
        &self,
        chat: &chat::Model,
        sessions: &Path,
        workspace: &Path,
        history: &Path,
    ) -> io::Result<Child> {
        Command::new(&self.bin)
            .args(["--mode", "rpc"])
            .arg("--provider")
            .arg(&self.provider)
            .arg("--model")
            .arg(&self.model)
            .arg("--thinking")
            .arg(&self.thinking)
            .arg("--session-dir")
            .arg(sessions)
            .arg("--session-id")
            .arg(&chat.pi_session_id)
            .arg("--no-extensions")
            .arg("-e")
            .arg(&self.extension)
            .arg("--no-mcp")
            .arg("--no-skills")
            .arg("--no-prompt-templates")
            .arg("--no-context-files")
            .current_dir(workspace)
            .env("ICARUS_HISTORY_PATH", history)
            .envs(self.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
    }
}

impl PiSession {
    async fn spawn(pi: &Pi, chat: &chat::Model) -> anyhow::Result<Arc<Self>> {
        let dir = pi.data_dir.join("chats").join(chat.id.to_string());
        let sessions = dir.join("sessions");
        let workspace = dir.join("workspace");
        let history_path = dir.join("history.json");
        tokio::fs::create_dir_all(&sessions)
            .await
            .with_context(|| format!("каталог сессий {}", sessions.display()))?;
        tokio::fs::create_dir_all(&workspace)
            .await
            .with_context(|| format!("рабочий каталог {}", workspace.display()))?;
        // Старый снапшот не должен пережить неудачный ход.
        let _ = tokio::fs::remove_file(&history_path).await;

        let mut child = pi.launch(chat, &sessions, &workspace, &history_path)?;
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
            chat_id: chat.id,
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
            bail!("процесс pi завершился");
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

    /// Провести ход: отправить последнюю реплику, стримить дельты в `on_delta`,
    /// дождаться `agent_settled`, сохранить снапшот истории. Процесс остаётся жить.
    pub async fn run_turn(
        &self,
        db: &DatabaseConnection,
        prompt: &str,
        mut on_delta: impl FnMut(&str),
    ) -> anyhow::Result<Usage> {
        // Подписка до prompt: быстрый ответ не должен потеряться.
        let mut events = self.shared.events.subscribe();
        let response = self
            .request(json!({"type": "prompt", "message": prompt}))
            .await?;
        if response["success"] != true {
            bail!("pi отклонил запрос: {}", response["error"]);
        }

        loop {
            match events.recv().await {
                Ok(Event::Pi(record)) => match record["type"].as_str() {
                    Some("message_update") => {
                        let event = &record["assistantMessageEvent"];
                        if event["type"] == "text_delta"
                            && let Some(delta) = event["delta"].as_str()
                        {
                            on_delta(delta);
                        }
                    }
                    Some("extension_error") => {
                        tracing::warn!(error = %record["error"], "ошибка расширения pi");
                    }
                    Some("agent_settled") => break,
                    _ => {}
                },
                Ok(Event::Exited) => bail!("процесс pi завершился до agent_settled"),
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
