//! Запуск pi в контейнере: описание того, что монтируется и как изолируется,
//! и runtime, который это исполняет.
//!
//! `DockerRuntime` — прод: один `docker run` на разговор. `ContainerRuntime` —
//! единственная точка подмены: тесты подставляют свой runtime и не требуют Docker.

use std::{path::PathBuf, process::Stdio};

use anyhow::{Context, bail};
use async_trait::async_trait;
use tokio::process::{Child, Command};

/// Префикс имени контейнера: по нему убираются осиротевшие контейнеры после падения сервиса.
pub const CONTAINER_PREFIX: &str = "icarus-pi-";

/// Путь расширения истории внутри образа (лежит там через `COPY`).
pub const EXTENSION_PATH: &str = "/opt/icarus/extensions/icarus-history.ts";

/// Что нужно контейнеру pi: хостовые каталоги, окружение и аргументы pi.
#[derive(Debug, Clone)]
pub struct ContainerSpec {
    pub name: String,
    pub image: String,
    /// Пустой рабочий каталог чата. В контейнер монтируется только чтение в `/workspace`.
    pub workspace: PathBuf,
    /// Каталог сессий на хосте. В контейнер монтируется на запись в `/sessions`.
    pub sessions: PathBuf,
    /// Каталог конфигурации pi: `models.json` для кастомного провайдера и настройки.
    pub agent: PathBuf,
    /// Переменные окружения контейнера: ключ провайдера и путь истории.
    pub env: Vec<(String, String)>,
    /// Аргументы самого pi — после имени образа.
    pub args: Vec<String>,
}

impl ContainerSpec {
    /// Полная командная строка `docker run`. Содержит ключ провайдера, поэтому не логируется.
    pub fn docker_args(&self) -> Vec<String> {
        let mut args: Vec<String> = [
            "run",
            "-i",
            "--rm",
            "--name",
            &self.name,
            "--read-only",
            "--tmpfs",
            "/tmp",
            "--tmpfs",
            "/home/node:uid=1000,gid=1000,mode=700",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--pids-limit",
            "256",
            "--workdir",
            "/workspace",
        ]
        .map(str::to_owned)
        .to_vec();
        args.push("-v".to_owned());
        args.push(format!("{}:/workspace:ro", self.workspace.display()));
        args.push("-v".to_owned());
        args.push(format!("{}:/sessions", self.sessions.display()));
        args.push("-v".to_owned());
        args.push(format!("{}:/agent", self.agent.display()));
        for (key, value) in &self.env {
            args.push("-e".to_owned());
            args.push(format!("{key}={value}"));
        }
        args.push(self.image.clone());
        args.extend(self.args.iter().cloned());
        args
    }
}

/// Чем запускается контейнер. Прод — Docker, тесты — подделка без Docker.
#[async_trait]
pub trait ContainerRuntime: Send + Sync {
    /// Запустить контейнер и отдать его stdio. Ошибка — docker или образ недоступны.
    async fn run(&self, spec: &ContainerSpec) -> anyhow::Result<Child>;
    /// Снять контейнер. Идемпотентно: уже удалённый — не ошибка.
    async fn remove(&self, name: &str) -> anyhow::Result<()>;
    /// Работает ли контейнер с таким именем.
    async fn running(&self, name: &str) -> anyhow::Result<bool>;
    /// Снести все контейнеры с префиксом имени (уборка после падения сервиса).
    async fn remove_orphans(&self, prefix: &str) -> anyhow::Result<()>;
}

/// Прод: `docker` из PATH, один контейнер на разговор.
pub struct DockerRuntime;

#[async_trait]
impl ContainerRuntime for DockerRuntime {
    async fn run(&self, spec: &ContainerSpec) -> anyhow::Result<Child> {
        self.check_image(&spec.image).await?;
        Command::new("docker")
            .args(spec.docker_args())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("запуск docker: docker не установлен или не запущен")
    }

    async fn remove(&self, name: &str) -> anyhow::Result<()> {
        let output = docker(&["rm", "-f", name]).await?;
        if output.status.success() {
            return Ok(());
        }
        let error = String::from_utf8_lossy(&output.stderr);
        if error.contains("No such container") {
            return Ok(());
        }
        bail!("docker rm {name}: {}", error.trim());
    }

    async fn running(&self, name: &str) -> anyhow::Result<bool> {
        let filter = format!("name=^{name}$");
        let output = docker(&["ps", "-q", "--filter", &filter]).await?;
        if !output.status.success() {
            bail!(
                "docker ps: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(!output.stdout.is_empty())
    }

    async fn remove_orphans(&self, prefix: &str) -> anyhow::Result<()> {
        let filter = format!("name={prefix}");
        let output = docker(&["ps", "-aq", "--filter", &filter]).await?;
        if !output.status.success() {
            bail!(
                "docker ps: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let names: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        if names.is_empty() {
            return Ok(());
        }
        let mut command = Command::new("docker");
        command.args(["rm", "-f"]).args(&names);
        let output = command.output().await.context("запуск docker rm")?;
        if !output.status.success() {
            bail!(
                "docker rm: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        tracing::info!(count = names.len(), "снял осиротевшие контейнеры pi");
        Ok(())
    }
}

impl DockerRuntime {
    /// Образ должен быть собран заранее: без него `docker run` начинает тянуть его из сети
    /// и падает невнятно. Поэтому проверяем явно и отвечаем 503 с подсказкой.
    async fn check_image(&self, image: &str) -> anyhow::Result<()> {
        let output = docker(&["image", "inspect", "--format", "{{.Id}}", image])
            .await
            .context("docker не отвечает — запусти демон Docker")?;
        if output.status.success() {
            return Ok(());
        }
        bail!(
            "образ {image} не найден: собери его ./script/pi-image ({})",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
}

async fn docker(args: &[&str]) -> anyhow::Result<std::process::Output> {
    Command::new("docker")
        .args(args)
        .output()
        .await
        .context("запуск docker: docker не установлен")
}
