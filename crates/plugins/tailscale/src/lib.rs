//! Tailscale: an in-process tailnet node other plugins reach through the host network door.
//!
//! The admin page joins a tailnet with interactive login and shows the node and its visible
//! hosts. Any plugin with `Capability::Network` calls `Call::network().connect(host, port)`; the
//! host asks enabled network providers first, so this plugin's route handles tailnet hosts
//! automatically without consumers naming tailscale. The pi container and the model never touch
//! the node, its keys or a raw tailnet socket.

use std::{
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Extension, Json, Router,
    extract::State,
    http::HeaderMap,
    routing::{get, post},
};
use icarus_plugin_api::{
    ABI, Access, Capability, HostApi, Manifest, NetStream, NetworkProvider, PageDef, Plugin,
    Result, RouteError, RouteHost,
};
use serde::Serialize;
use tailscale::{Config, Device, DeviceState, Status};
use tokio::sync::{Mutex, RwLock, oneshot};

pub struct Tailscale {
    inner: Arc<Inner>,
    provider: Arc<TailscaleProvider>,
}

static MANIFEST: Manifest = Manifest {
    id: "tailscale",
    name: "Tailscale",
    version: "0.1.0",
    description: "Joins a tailnet and lets other plugins reach its hosts.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Files,
        Capability::Ui,
        Capability::NetworkProvider,
    ],
};

const KEYS_FILE: &str = "keys.json";
const ACCEPTED_FILE: &str = "accepted";

impl Tailscale {
    pub fn new() -> Self {
        let inner = Arc::new(Inner::default());
        let provider = Arc::new(TailscaleProvider {
            inner: inner.clone(),
        });
        Self { inner, provider }
    }
}

impl Default for Tailscale {
    fn default() -> Self {
        Self::new()
    }
}

#[icarus_plugin_api::async_trait]
impl Plugin for Tailscale {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn network_provider(&self) -> Option<Arc<dyn NetworkProvider>> {
        Some(self.provider.clone())
    }

    async fn start(&self, host: Arc<dyn HostApi>) -> Result<()> {
        let dir = host.plugin_dir(MANIFEST.id)?;
        let has_accepted = tokio::fs::try_exists(accepted_path(&dir))
            .await
            .unwrap_or(false);
        self.inner.set_dir(dir).await;
        if has_accepted {
            self.inner.start_node().await;
        }
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        // Stop the node and keep the accepted identity: enabling the plugin again reconnects the
        // same tailnet device without a new confirmation. "Leave tailnet" on the page is the
        // explicit logout that removes it.
        self.inner.shutdown(false, false).await
    }

    fn pages(&self) -> Vec<PageDef> {
        vec![PageDef::admin("tailscale")]
    }

    fn router(&self) -> Option<Router<RouteHost>> {
        let inner = self.inner.clone();
        Some(
            Router::new()
                .route("/status", get(status))
                .route("/connect", post(connect))
                .route("/leave", post(leave))
                .layer(Extension(inner)),
        )
    }
}

struct TailscaleProvider {
    inner: Arc<Inner>,
}

#[icarus_plugin_api::async_trait]
impl NetworkProvider for TailscaleProvider {
    async fn connect(&self, host: &str, port: u16) -> Result<Option<NetStream>> {
        let _read = self.inner.gate.read().await;
        let Some(device) = self.inner.running_device().await else {
            return Ok(None);
        };
        if let Ok(ip) = host.parse::<IpAddr>() {
            if !tailnet_ip(&device, ip).await? {
                return Ok(None);
            }
            let stream = device
                .tcp_connect(SocketAddr::new(ip, port))
                .await
                .map_err(|error| {
                    anyhow::anyhow!("Tailscale connect to {ip}:{port} failed: {error}")
                })?;
            return Ok(Some(NetStream::new(stream)));
        }
        match device
            .resolve(host)
            .await
            .map_err(|error| anyhow::anyhow!("Tailscale lookup of `{host}` failed: {error}"))?
        {
            Some(_) => {}
            None => return Ok(None),
        }
        let stream = device.connect_by_name(host, port).await.map_err(|error| {
            anyhow::anyhow!("Tailscale connect to {host}:{port} failed: {error}")
        })?;
        Ok(Some(NetStream::new(stream)))
    }
}

/// Whether the node knows this IP as one of its own addresses, a peer, or a routed subnet.
async fn tailnet_ip(device: &Device, ip: IpAddr) -> Result<bool> {
    match ip {
        IpAddr::V4(v4) => {
            if device.ipv4_addr().await.ok() == Some(v4) {
                return Ok(true);
            }
        }
        IpAddr::V6(v6) => {
            if device.ipv6_addr().await.ok() == Some(v6) {
                return Ok(true);
            }
        }
    }
    if device
        .peer_by_tailnet_ip(ip)
        .await
        .map_err(|error| anyhow::anyhow!("Tailscale peer lookup failed: {error}"))?
        .is_some()
    {
        return Ok(true);
    }
    if !device
        .peers_with_route(ip)
        .await
        .map_err(|error| anyhow::anyhow!("Tailscale route lookup failed: {error}"))?
        .is_empty()
    {
        return Ok(true);
    }
    Ok(false)
}

#[derive(Default)]
struct NodeState {
    dir: Option<PathBuf>,
    device: Option<Arc<Device>>,
    starting: bool,
    error: Option<String>,
    generation: u64,
    start_task: Option<tokio::task::JoinHandle<()>>,
    watcher: Option<KeyWatcher>,
}

struct KeyWatcher {
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct Inner {
    state: Mutex<NodeState>,
    /// Serializes node start and teardown; a start cannot interleave with a shutdown.
    lifecycle: Mutex<()>,
    /// Read access to the device for status and dials; write access only during teardown, so no
    /// clone of `Arc<Device>` survives long enough to defeat the final shutdown.
    gate: RwLock<()>,
}

impl Inner {
    async fn set_dir(&self, dir: PathBuf) {
        let mut state = self.state.lock().await;
        state.dir = Some(dir);
    }

    async fn running_device(&self) -> Option<Arc<Device>> {
        let state = self.state.lock().await;
        let device = state.device.clone()?;
        matches!(device.device_state(), DeviceState::Running).then_some(device)
    }

    /// Start the node if it is not already running or starting.
    async fn start_node(self: &Arc<Self>) {
        let _lifecycle = self.lifecycle.lock().await;
        self.start_node_locked().await;
    }

    async fn start_node_locked(self: &Arc<Self>) {
        let mut state = self.state.lock().await;
        if state.device.is_some() || state.starting {
            return;
        }
        let Some(dir) = state.dir.clone() else {
            state.error = Some("The plugin directory is not available yet.".to_owned());
            return;
        };
        state.starting = true;
        state.error = None;
        state.generation += 1;
        let generation = state.generation;
        let inner = self.clone();
        let task = tokio::spawn(async move {
            inner.run_start(dir, generation).await;
        });
        state.start_task = Some(task);
    }

    async fn run_start(self: Arc<Self>, dir: PathBuf, generation: u64) {
        let keys = keys_path(&dir);
        let result = async {
            ensure_private_dir(&dir).await?;
            let mut config = Config::default_with_key_file(&keys)
                .await
                .map_err(|error| anyhow::anyhow!("could not read the node key: {error}"))?;
            config.client_name = Some("icarus".to_owned());
            config.requested_hostname = Some("icarus".to_owned());
            config.ephemeral = false;
            Device::new(&config, None)
                .await
                .map_err(|error| anyhow::anyhow!("could not start Tailscale: {error}"))
        }
        .await;

        let mut state = self.state.lock().await;
        if state.generation != generation {
            drop(state);
            if let Ok(device) = result {
                let _ = device.shutdown(Some(Duration::from_secs(2))).await;
            }
            return;
        }
        match result {
            Ok(device) => {
                let device = Arc::new(device);
                let watcher = spawn_watcher(device.clone(), keys, accepted_path(&dir));
                state.device = Some(device);
                state.starting = false;
                state.error = None;
                state.watcher = Some(watcher);
            }
            Err(error) => {
                state.starting = false;
                state.error = Some(format!("{error:#}"));
            }
        }
    }

    /// Start the node for a person's Connect action: a node in a permanent error state is torn
    /// down first (which forgets its identity), a transient state is left to retry.
    async fn connect_node(self: &Arc<Self>) -> Result<()> {
        let _lifecycle = self.lifecycle.lock().await;
        let permanent = {
            let state = self.state.lock().await;
            state
                .device
                .as_ref()
                .is_some_and(|device| permanent_state(&device.device_state()))
        };
        if permanent {
            self.shutdown_locked(true, true).await?;
        }
        self.start_node_locked().await;
        Ok(())
    }

    async fn status(&self) -> StatusView {
        let _read = self.gate.read().await;
        let (device, starting, error) = {
            let state = self.state.lock().await;
            (state.device.clone(), state.starting, state.error.clone())
        };
        if let Some(device) = device {
            return match device.status().await {
                Ok(status) => view_from_status(status),
                Err(error) => StatusView::error(format!("Tailscale status failed: {error}")),
            };
        }
        if starting {
            StatusView::phase("connecting")
        } else if let Some(error) = error {
            StatusView::error(error)
        } else {
            StatusView::phase("disconnected")
        }
    }

    /// Stop the node, its start task and its watcher in that order. `logout` deregisters the
    /// device from control and `remove_keys` deletes the local identity; the page's "Leave
    /// tailnet" passes both, switching the plugin off passes neither.
    async fn shutdown(&self, logout: bool, remove_keys: bool) -> Result<()> {
        let _lifecycle = self.lifecycle.lock().await;
        self.shutdown_locked(logout, remove_keys).await
    }

    async fn shutdown_locked(&self, logout: bool, remove_keys: bool) -> Result<()> {
        let _write = self.gate.write().await;
        let (device, watcher, start_task, dir) = {
            let mut state = self.state.lock().await;
            state.generation += 1;
            state.starting = false;
            state.error = None;
            (
                state.device.take(),
                state.watcher.take(),
                state.start_task.take(),
                state.dir.clone(),
            )
        };
        if let Some(mut watcher) = watcher {
            if let Some(stop) = watcher.stop.take() {
                let _ = stop.send(());
            }
            let _ = watcher.task.await;
        }
        if let Some(task) = start_task {
            task.abort();
            let _ = task.await;
        }
        if let Some(device) = device {
            if logout {
                match tokio::time::timeout(Duration::from_secs(5), device.logout()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => tracing::warn!(
                        error = %error,
                        "Tailscale logout failed; the device may stay registered until its key expires"
                    ),
                    Err(_) => tracing::warn!(
                        "Tailscale logout timed out; the device may stay registered until its key expires"
                    ),
                }
            }
            match Arc::try_unwrap(device) {
                Ok(device) => {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(3),
                        device.shutdown(Some(Duration::from_secs(2))),
                    )
                    .await;
                }
                Err(device) => {
                    tracing::warn!(
                        held = Arc::strong_count(&device) - 1,
                        "Tailscale device still referenced during teardown; dropping the last handles"
                    );
                    drop(device);
                }
            }
        }
        if remove_keys && let Some(dir) = dir {
            let mut first_error = None;
            // Remove the acceptance marker first: a partial removal must never leave a stale
            // marker that makes the next boot auto-start a broken identity.
            for path in [accepted_path(&dir), keys_path(&dir)] {
                if let Err(error) = remove_if_present(&path).await
                    && first_error.is_none()
                {
                    first_error = Some(error);
                }
            }
            if let Some(error) = first_error {
                return Err(error);
            }
        }
        Ok(())
    }

    async fn leave(&self) -> Result<()> {
        self.shutdown(true, true).await
    }
}

fn keys_path(dir: &Path) -> PathBuf {
    dir.join(KEYS_FILE)
}

fn accepted_path(dir: &Path) -> PathBuf {
    dir.join(ACCEPTED_FILE)
}

async fn ensure_private_dir(dir: &Path) -> Result<()> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|error| anyhow::anyhow!("could not create the plugin directory: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) =
            tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await
        {
            tracing::warn!(error = %error, path = %dir.display(), "could not restrict the Tailscale directory permissions");
        }
    }
    Ok(())
}

async fn remove_if_present(path: &Path) -> Result<()> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(anyhow::anyhow!(
            "could not remove {}: {error}",
            path.display()
        )),
    }
}

fn spawn_watcher(device: Arc<Device>, keys: PathBuf, accepted: PathBuf) -> KeyWatcher {
    let (stop, mut stop_rx) = oneshot::channel();
    let mut keys_watch = device.watch_key_state();
    let mut state_watch = device.watch_state();
    let task = tokio::spawn(async move {
        let mut running = matches!(*state_watch.borrow(), DeviceState::Running);
        if running {
            mark_accepted(&accepted).await;
        }
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                changed = keys_watch.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let state = keys_watch.borrow().clone();
                    if let Err(error) = tailscale::config::save_key_file(&keys, state).await {
                        tracing::warn!(error = %error, path = %keys.display(), "could not save the Tailscale key");
                    }
                }
                changed = state_watch.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let now_running = matches!(*state_watch.borrow(), DeviceState::Running);
                    if now_running && !running {
                        mark_accepted(&accepted).await;
                    }
                    running = now_running;
                }
            }
        }
    });
    KeyWatcher {
        stop: Some(stop),
        task,
    }
}

async fn mark_accepted(path: &Path) {
    if let Err(error) = tokio::fs::write(path, b"joined\n").await {
        tracing::warn!(error = %error, path = %path.display(), "could not mark the Tailscale node as accepted");
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StatusView {
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailnet: Option<String>,
    pub hosts: Vec<HostView>,
}

impl StatusView {
    fn phase(state: &'static str) -> Self {
        Self {
            state,
            auth_url: None,
            error: None,
            node: None,
            tailnet: None,
            hosts: Vec::new(),
        }
    }

    fn error(message: String) -> Self {
        Self {
            state: "error",
            auth_url: None,
            error: Some(message),
            node: None,
            tailnet: None,
            hosts: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NodeView {
    pub name: String,
    pub ipv4: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HostView {
    pub name: String,
    pub ipv4: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub online: Option<bool>,
}

fn view_from_status(status: Status) -> StatusView {
    let (state, auth_url, error) = phase_from_device_state(&status.state);
    let node = status.self_node.as_ref().map(|node| NodeView {
        name: node.display_name.clone(),
        ipv4: node.ipv4.to_string(),
        ipv6: (!node.ipv6.is_unspecified()).then(|| node.ipv6.to_string()),
    });
    let tailnet = status
        .current_tailnet
        .as_ref()
        .and_then(|tailnet| tailnet.name.clone())
        .or_else(|| status.magic_dns_suffix.clone());
    let self_id = status.self_node.as_ref().map(|node| node.stable_id.clone());
    let mut hosts: Vec<HostView> = status
        .peers
        .iter()
        .filter(|peer| self_id.as_ref() != Some(&peer.stable_id))
        .map(|peer| HostView {
            name: peer.display_name.clone(),
            ipv4: peer.ipv4.to_string(),
            ipv6: (!peer.ipv6.is_unspecified()).then(|| peer.ipv6.to_string()),
            online: peer.online,
        })
        .collect();
    hosts.sort_by_key(|host| host.name.to_lowercase());
    StatusView {
        state,
        auth_url,
        error,
        node,
        tailnet,
        hosts,
    }
}

fn permanent_state(device_state: &DeviceState) -> bool {
    match device_state {
        DeviceState::Expired | DeviceState::NodeRemoved => true,
        DeviceState::Failed(reason) => reason.is_permanent(),
        _ => false,
    }
}

fn phase_from_device_state(
    device_state: &DeviceState,
) -> (&'static str, Option<String>, Option<String>) {
    match device_state {
        DeviceState::Running => ("connected", None, None),
        DeviceState::NeedsLogin(url) if url.scheme() == "https" => {
            ("authorizing", Some(url.to_string()), None)
        }
        DeviceState::NeedsLogin(_) => (
            "error",
            None,
            Some("The control server returned an insecure login URL.".to_owned()),
        ),
        DeviceState::NeedsMachineAuth => ("approving", None, None),
        DeviceState::Connecting | DeviceState::Reauthenticating => ("connecting", None, None),
        DeviceState::Expired => (
            "error",
            None,
            Some("The node key expired. Connect again to join the tailnet.".to_owned()),
        ),
        DeviceState::NodeRemoved => (
            "error",
            None,
            Some("The device was removed from the tailnet. Connect again to rejoin.".to_owned()),
        ),
        DeviceState::Failed(reason) if reason.is_permanent() => {
            ("error", None, Some(reason.to_string()))
        }
        // Transient registration failures retry in the background; the page keeps waiting.
        DeviceState::Failed(_) => ("connecting", None, None),
        _ => ("connecting", None, None),
    }
}

async fn status(
    State(env): State<RouteHost>,
    Extension(inner): Extension<Arc<Inner>>,
    headers: HeaderMap,
) -> std::result::Result<Json<StatusView>, RouteError> {
    let call = env.call(MANIFEST.id, &headers).await?;
    call.require_page(Access::Admin)?;
    if let Some(files) = call.files {
        inner.set_dir(files).await;
    }
    Ok(Json(inner.status().await))
}

async fn connect(
    State(env): State<RouteHost>,
    Extension(inner): Extension<Arc<Inner>>,
    headers: HeaderMap,
) -> std::result::Result<Json<StatusView>, RouteError> {
    let call = env.call(MANIFEST.id, &headers).await?;
    call.require_page(Access::Admin)?;
    if let Some(files) = call.files {
        inner.set_dir(files).await;
    }
    inner.connect_node().await.map_err(RouteError::from)?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let status = inner.status().await;
        if status.state != "connecting" || Instant::now() >= deadline {
            return Ok(Json(status));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn leave(
    State(env): State<RouteHost>,
    Extension(inner): Extension<Arc<Inner>>,
    headers: HeaderMap,
) -> std::result::Result<Json<StatusView>, RouteError> {
    let call = env.call(MANIFEST.id, &headers).await?;
    call.require_page(Access::Admin)?;
    if let Some(files) = call.files {
        inner.set_dir(files).await;
    }
    inner.leave().await.map_err(RouteError::from)?;
    Ok(Json(inner.status().await))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tailscale::{RegistrationError, Url};

    #[test]
    fn device_states_map_to_page_states() {
        let url = Url::parse("https://login.tailscale.com/a/abc").unwrap();
        assert_eq!(
            phase_from_device_state(&DeviceState::Running),
            ("connected", None, None)
        );
        assert_eq!(
            phase_from_device_state(&DeviceState::NeedsLogin(url.clone())),
            ("authorizing", Some(url.to_string()), None)
        );
        assert_eq!(
            phase_from_device_state(&DeviceState::NeedsMachineAuth).0,
            "approving"
        );
        assert_eq!(
            phase_from_device_state(&DeviceState::Connecting).0,
            "connecting"
        );
        assert_eq!(
            phase_from_device_state(&DeviceState::Reauthenticating).0,
            "connecting"
        );
        assert_eq!(
            phase_from_device_state(&DeviceState::Failed(RegistrationError::NetworkUnreachable)).0,
            "connecting"
        );
        for permanent in [
            DeviceState::Failed(RegistrationError::KeyExpired),
            DeviceState::Failed(RegistrationError::AuthRejected("bad key".into())),
            DeviceState::Failed(RegistrationError::TailnetLocked),
            DeviceState::Failed(RegistrationError::LoggedOut),
            DeviceState::Expired,
            DeviceState::NodeRemoved,
        ] {
            assert_eq!(phase_from_device_state(&permanent).0, "error");
            assert!(permanent_state(&permanent));
        }
        assert!(!permanent_state(&DeviceState::Failed(
            RegistrationError::NetworkUnreachable
        )));
        let insecure = Url::parse("http://login.tailscale.com/a/abc").unwrap();
        assert_eq!(
            phase_from_device_state(&DeviceState::NeedsLogin(insecure)).0,
            "error"
        );
    }

    #[test]
    fn status_view_serializes_camel_case() {
        let view = StatusView {
            state: "connected",
            auth_url: None,
            error: None,
            node: Some(NodeView {
                name: "icarus".into(),
                ipv4: "100.64.0.1".into(),
                ipv6: None,
            }),
            tailnet: Some("example.ts.net".into()),
            hosts: vec![HostView {
                name: "mail.example.ts.net".into(),
                ipv4: "100.64.0.2".into(),
                ipv6: None,
                online: Some(true),
            }],
        };
        let value = serde_json::to_value(&view).unwrap();
        assert_eq!(value["state"], "connected");
        assert_eq!(value["node"]["ipv4"], "100.64.0.1");
        assert_eq!(value["hosts"][0]["online"], true);
        assert!(value.get("authUrl").is_none());
        assert!(value.get("error").is_none());
    }
}
