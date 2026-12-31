//! Running pi in a container: what gets mounted, how it is isolated,
//! and the runtime that carries it out.
//!
//! `DockerRuntime` is production: one `docker run` per conversation. `ContainerRuntime` is
//! the single substitution point: tests plug in their own runtime and need no Docker.

use std::{path::PathBuf, process::Stdio};

use anyhow::{Context, bail};
use async_trait::async_trait;
use icarus_core::BindMount;
use tokio::process::{Child, Command};

/// Container name prefix. The installation's tag follows it, so that a cleanup can narrow itself
/// to one installation's containers.
pub const CONTAINER_PREFIX: &str = "icarus-pi-";

/// Path of the history extension inside the image (it gets there through `COPY`).
pub const EXTENSION_PATH: &str = "/opt/icarus/extensions/icarus-history.ts";

/// Path of the bridge inside the image: it seeds the prompt from `session.json` and bridges
/// tool calls back over the socket.
pub const BRIDGE_PATH: &str = "/opt/icarus/extensions/icarus-bridge.ts";

/// Where the bridge socket is mounted inside the container. `--read-only` leaves `/tmp` a
/// tmpfs, so a single socket file fits there without creating a directory in the image.
pub const BRIDGE_SOCKET_PATH: &str = "/tmp/icarus-bridge.sock";

/// What the pi container needs: host directories, environment and pi arguments.
#[derive(Debug, Clone)]
pub struct ContainerSpec {
    pub name: String,
    pub image: String,
    /// The owner's workspace. Mounted read-write into `/workspace`, or read-only for a private
    /// conversation.
    pub workspace: PathBuf,
    /// A private conversation mounts `/workspace` read-only.
    pub workspace_read_only: bool,
    /// Host session directory. Mounted read-write into `/sessions`.
    pub sessions: PathBuf,
    /// pi configuration directory: `models.json` for the custom provider and the settings.
    pub agent: PathBuf,
    /// Container environment: the provider key and the history path.
    pub env: Vec<(String, String)>,
    /// pi's own arguments — after the image name.
    pub args: Vec<String>,
    /// The host socket the bridge talks to. Mounted as one file; `None` in tests.
    pub bridge_socket: Option<PathBuf>,
    /// Who pi runs as: the owner of the mounted chat directories.
    pub uid: u32,
    pub gid: u32,
    /// Memory cap for this container, in megabytes; `0` leaves it unlimited.
    pub memory_limit_mb: i64,
    /// Extra host directories the administrator mounted into every pi container.
    pub mounts: Vec<BindMount>,
}

impl ContainerSpec {
    /// Full `docker run` command line. Values are passed by name only (`-e NAME`), so this
    /// string holds no secrets and can be logged.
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
            &format!("/home/node:uid={},gid={},mode=700", self.uid, self.gid),
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--pids-limit",
            "256",
            "--workdir",
            "/workspace",
            "--user",
            &format!("{}:{}", self.uid, self.gid),
        ]
        .map(str::to_owned)
        .to_vec();
        if self.memory_limit_mb > 0 {
            let memory = format!("{}m", self.memory_limit_mb);
            args.push("--memory".to_owned());
            args.push(memory.clone());
            args.push("--memory-swap".to_owned());
            args.push(memory);
        }
        args.push("-v".to_owned());
        args.push(format!(
            "{}:/workspace:{}",
            self.workspace.display(),
            if self.workspace_read_only { "ro" } else { "rw" }
        ));
        args.push("-v".to_owned());
        args.push(format!("{}:/sessions", self.sessions.display()));
        args.push("-v".to_owned());
        args.push(format!("{}:/agent", self.agent.display()));
        for mount in &self.mounts {
            args.push("-v".to_owned());
            args.push(format!(
                "{}:{}:{}",
                mount.host_path,
                mount.container_path,
                if mount.read_only { "ro" } else { "rw" }
            ));
        }
        if let Some(socket) = &self.bridge_socket {
            args.push("-v".to_owned());
            args.push(format!("{}:{BRIDGE_SOCKET_PATH}", socket.display()));
        }
        for (key, _) in &self.env {
            args.push("-e".to_owned());
            args.push(key.clone());
        }
        args.push(self.image.clone());
        args.extend(self.args.iter().cloned());
        args
    }
}

/// One container as Docker reports it, without environment or mounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerInfo {
    pub name: String,
    pub running: bool,
}

/// What starts the container. Production is Docker, tests are a fake without Docker.
#[async_trait]
pub trait ContainerRuntime: Send + Sync {
    /// Start the container and hand out its stdio. An error means docker or the image is unavailable.
    async fn run(&self, spec: &ContainerSpec) -> anyhow::Result<Child>;
    /// Remove the container. Idempotent: an already removed one is not an error.
    async fn remove(&self, name: &str) -> anyhow::Result<()>;
    /// Whether a container with this name is running.
    async fn running(&self, name: &str) -> anyhow::Result<bool>;
    /// List every container whose name starts with the prefix.
    async fn list(&self, prefix: &str) -> anyhow::Result<Vec<ContainerInfo>>;
    /// Remove every container with the name prefix (cleanup of a crashed run; the caller sets the scope).
    /// Returns how many containers were removed.
    async fn remove_orphans(&self, prefix: &str) -> anyhow::Result<usize>;
    /// Fail when the daemon is unavailable or the image is not present.
    async fn image(&self, image: &str) -> anyhow::Result<()>;
}

/// Production: `docker` from PATH, one container per conversation.
pub struct DockerRuntime;

#[async_trait]
impl ContainerRuntime for DockerRuntime {
    async fn run(&self, spec: &ContainerSpec) -> anyhow::Result<Child> {
        self.check_image(&spec.image).await?;
        Command::new("docker")
            .args(spec.docker_args())
            // `-e NAME` takes the value from docker's own environment: a key set here shows
            // up in /proc/<pid>/environ but never in argv, which `ps` shows to everyone.
            .envs(spec.env.iter().cloned())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("running docker: docker is not installed or not running")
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

    async fn list(&self, prefix: &str) -> anyhow::Result<Vec<ContainerInfo>> {
        let filter = format!("name={prefix}");
        let output = docker(&[
            "ps",
            "-a",
            "--filter",
            &filter,
            "--format",
            "{{.Names}} {{.State}}",
        ])
        .await?;
        if !output.status.success() {
            bail!(
                "docker ps: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let (name, state) = line.trim().split_once(' ')?;
                if !name.starts_with(prefix) {
                    return None;
                }
                Some(ContainerInfo {
                    name: name.to_owned(),
                    running: state == "running",
                })
            })
            .collect())
    }

    async fn remove_orphans(&self, prefix: &str) -> anyhow::Result<usize> {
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
            return Ok(0);
        }
        let mut command = Command::new("docker");
        command.args(["rm", "-f"]).args(&names);
        let output = command.output().await.context("running docker rm")?;
        if !output.status.success() {
            bail!(
                "docker rm: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        tracing::info!(count = names.len(), "removed orphaned pi containers");
        Ok(names.len())
    }

    async fn image(&self, image: &str) -> anyhow::Result<()> {
        self.check_image(image).await
    }
}

impl DockerRuntime {
    /// The image must be built beforehand: without it `docker run` starts pulling it from the
    /// network and fails obscurely. So we check explicitly and answer 503 with a hint.
    async fn check_image(&self, image: &str) -> anyhow::Result<()> {
        let output = docker(&["image", "inspect", "--format", "{{.Id}}", image])
            .await
            .context("docker is not responding — start the Docker daemon")?;
        if output.status.success() {
            return Ok(());
        }
        bail!(
            "image {image} not found: build it locally with ./script/pi-image or pull it with `docker pull {image}` ({})",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
}

async fn docker(args: &[&str]) -> anyhow::Result<std::process::Output> {
    Command::new("docker")
        .args(args)
        .output()
        .await
        .context("running docker: docker is not installed")
}

/// Where the daemon keeps a named volume. pi mounts happen on the host docker, so the service
/// cannot hand over its own path: the volume is not a directory this process can see.
pub async fn volume_mountpoint(volume: &str) -> anyhow::Result<PathBuf> {
    let output = docker(&["volume", "inspect", "--format", "{{.Mountpoint}}", volume])
        .await
        .context("docker is not responding — start the Docker daemon")?;
    if !output.status.success() {
        bail!(
            "ICARUS_DATA_VOLUME={volume}: {} — does the volume exist?",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(PathBuf::from(
        String::from_utf8_lossy(&output.stdout).trim(),
    ))
}
