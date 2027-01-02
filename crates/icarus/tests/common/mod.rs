//! Shared by the integration tests: a temporary database from `#[sqlx::test]`, SeaORM migrations
//! and a temporary data directory with a fake pi.
//!
//! Docker is not needed in tests: `FakeRuntime` records the container spec and starts
//! `tests/fake_pi` directly, replacing container paths with host ones.

// Every test binary includes the whole module and uses its own part.
#![allow(dead_code)]

use std::{
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use icarus::{
    config::{Config, DatabaseSource},
    container::{ContainerInfo, ContainerRuntime, ContainerSpec},
    entity::{ai_provider, app_user},
    http::AppState,
    keys::{Actor, Feature, Owner, Vault},
    migration::Migrator,
    pi::Pi,
    plugin_engine,
    providers::{self, CatalogModel},
    repo,
    secrets::Secrets,
};
use icarus_plugin_host::Host;
use sea_orm::{ActiveModelTrait, DatabaseConnection, DbErr, Set};
use sea_orm_migration::MigratorTrait;
use tokio::process::{Child, Command};
use uuid::Uuid;

const FAKE_PI: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_pi");

pub async fn migrate(pool: sqlx::PgPool) -> Result<DatabaseConnection, DbErr> {
    let db = DatabaseConnection::from(pool);
    Migrator::up(&db, None).await?;
    Ok(db)
}

/// A Docker fake: instead of `docker run` it starts `tests/fake_pi` with the same arguments,
/// and records the spec and the removed names so the test sees what the service ordered.
pub struct FakeRuntime {
    bin: PathBuf,
    log: PathBuf,
    env: Vec<(String, String)>,
    specs: Mutex<Vec<ContainerSpec>>,
    removed: Mutex<Vec<String>>,
    containers: Mutex<Vec<ContainerInfo>>,
    image_error: Mutex<Option<String>>,
    list_error: Mutex<Option<String>>,
    remove_orphans_error: Mutex<Option<String>>,
}

impl FakeRuntime {
    pub fn new(bin: PathBuf, log: PathBuf, env: Vec<(String, String)>) -> Self {
        Self {
            bin,
            log,
            env,
            specs: Mutex::new(Vec::new()),
            removed: Mutex::new(Vec::new()),
            containers: Mutex::new(Vec::new()),
            image_error: Mutex::new(None),
            list_error: Mutex::new(None),
            remove_orphans_error: Mutex::new(None),
        }
    }

    pub fn specs(&self) -> Vec<ContainerSpec> {
        self.specs.lock().unwrap().clone()
    }

    pub fn removed(&self) -> Vec<String> {
        self.removed.lock().unwrap().clone()
    }

    pub fn set_image_error(&self, error: Option<&str>) {
        *self.image_error.lock().unwrap() = error.map(str::to_owned);
    }

    pub fn set_list_error(&self, error: Option<&str>) {
        *self.list_error.lock().unwrap() = error.map(str::to_owned);
    }

    pub fn set_remove_orphans_error(&self, error: Option<&str>) {
        *self.remove_orphans_error.lock().unwrap() = error.map(str::to_owned);
    }

    pub fn add_container(&self, name: &str, running: bool) {
        self.containers.lock().unwrap().push(ContainerInfo {
            name: name.to_owned(),
            running,
        });
    }
}

#[async_trait]
impl ContainerRuntime for FakeRuntime {
    async fn run(&self, spec: &ContainerSpec) -> anyhow::Result<Child> {
        self.specs.lock().unwrap().push(spec.clone());
        self.containers.lock().unwrap().push(ContainerInfo {
            name: spec.name.clone(),
            running: true,
        });
        // In the container the sessions live in /sessions; fake_pi works with the host path.
        let sessions = spec.sessions.display().to_string();
        let args: Vec<String> = spec
            .args
            .iter()
            .map(|arg| {
                if arg == "/sessions" {
                    sessions.clone()
                } else {
                    arg.clone()
                }
            })
            .collect();

        let mut command = Command::new(&self.bin);
        command
            .args(&args)
            .current_dir(&spec.workspace)
            .env("ICARUS_HISTORY_PATH", spec.sessions.join("history.json"))
            .env("FAKE_PI_LOG", &self.log)
            .envs(self.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        Ok(command.spawn()?)
    }

    async fn remove(&self, name: &str) -> anyhow::Result<()> {
        self.removed.lock().unwrap().push(name.to_owned());
        self.containers.lock().unwrap().retain(|c| c.name != name);
        Ok(())
    }

    async fn running(&self, name: &str) -> anyhow::Result<bool> {
        Ok(self
            .containers
            .lock()
            .unwrap()
            .iter()
            .any(|container| container.name == name && container.running))
    }

    async fn list(&self, prefix: &str) -> anyhow::Result<Vec<ContainerInfo>> {
        if let Some(error) = self.list_error.lock().unwrap().clone() {
            anyhow::bail!(error);
        }
        Ok(self
            .containers
            .lock()
            .unwrap()
            .iter()
            .filter(|container| container.name.starts_with(prefix))
            .cloned()
            .collect())
    }

    async fn remove_orphans(&self, prefix: &str) -> anyhow::Result<usize> {
        if let Some(error) = self.remove_orphans_error.lock().unwrap().clone() {
            anyhow::bail!(error);
        }
        let before = self.containers.lock().unwrap().len();
        self.containers
            .lock()
            .unwrap()
            .retain(|container| !container.name.starts_with(prefix));
        Ok(before - self.containers.lock().unwrap().len())
    }

    async fn image(&self, _image: &str) -> anyhow::Result<()> {
        if let Some(error) = self.image_error.lock().unwrap().clone() {
            anyhow::bail!(error);
        }
        Ok(())
    }
}

/// A test installation: the database, `AppState` with a fake pi and a clean data directory.
pub struct Fixture {
    pub db: DatabaseConnection,
    pub state: AppState,
    pub data_dir: PathBuf,
    pub log: PathBuf,
    pub runtime: Arc<FakeRuntime>,
}

impl Fixture {
    pub async fn new(pool: sqlx::PgPool) -> Self {
        Self::build(pool, Vec::new(), |_| {}, true, Vec::new()).await
    }

    /// The usual installation plus extra plugins, for testing the contract itself.
    pub async fn with_plugins(
        pool: sqlx::PgPool,
        extra: Vec<Box<dyn icarus_plugin_api::Plugin>>,
    ) -> Self {
        Self::build(pool, Vec::new(), |_| {}, true, extra).await
    }

    /// No provider and no keys: for the vault tests, which count rows themselves.
    pub async fn bare(pool: sqlx::PgPool) -> Self {
        Self::build(pool, Vec::new(), |_| {}, false, Vec::new()).await
    }

    /// `env` — environment variables of the fake pi on top of `FAKE_PI_LOG`.
    pub async fn with_env(pool: sqlx::PgPool, env: Vec<(String, String)>) -> Self {
        Self::with_config(pool, env, |_| {}).await
    }

    /// The same, but with a way to adjust the config (for example the dev user).
    pub async fn with_config(
        pool: sqlx::PgPool,
        env: Vec<(String, String)>,
        configure: impl FnOnce(&mut Config),
    ) -> Self {
        Self::build(pool, env, configure, true, Vec::new()).await
    }

    async fn build(
        pool: sqlx::PgPool,
        env: Vec<(String, String)>,
        configure: impl FnOnce(&mut Config),
        seed: bool,
        extra: Vec<Box<dyn icarus_plugin_api::Plugin>>,
    ) -> Self {
        let db = migrate(pool).await.unwrap();
        let data_dir = std::env::temp_dir().join(format!("icarus-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&data_dir).unwrap();
        let log = data_dir.join("fake-pi.log");

        let mut config = Config {
            database: DatabaseSource::External(String::new()),
            addr: String::new(),
            data_dir: data_dir.clone(),
            data_volume: None,
            uid: 1000,
            gid: 1000,
            pi_image: "icarus-pi:test".to_owned(),
            browser_image: "icarus-moli:test".to_owned(),
            pi_orphans_own: true,
            api_key: None,
            panel_user_header: "Remote-User".to_owned(),
            panel_dev_user: Some("local".to_owned()),
            panel_dev_role: Some("admin".to_owned()),
            // Off by default: a test that checks the bridge turns it on through `with_config`.
            bridge_socket: None,
            default_timezone: None,
            telegram_api_base: "http://127.0.0.1:1".to_owned(),
            panel_url: None,
        };
        configure(&mut config);

        let runtime = Arc::new(FakeRuntime::new(FAKE_PI.into(), log.clone(), env));
        let secrets = Secrets::load_or_create(&data_dir).unwrap();
        let keys = Arc::new(Vault::new(db.clone(), secrets));
        let pi = Arc::new(
            Pi::new(&config, runtime.clone(), keys.clone())
                .await
                .unwrap(),
        );
        // The real plugin set: a test turns on what it needs and nothing else runs.
        let engine = Arc::new(plugin_engine::Service::new(
            db.clone(),
            config.clone(),
            keys.clone(),
        ));
        let mut plugins = icarus_pluginset::install();
        plugins.extend(extra);
        let host = Host::new(db.clone(), engine.clone(), plugins).unwrap();
        host.start().await.unwrap();
        engine.attach_runtime(&pi, Arc::downgrade(&host));
        pi.attach(host.clone()).await;
        // pi cannot start without a provider, so every test begins with one.
        if seed {
            add_provider(
                &db,
                &keys,
                "deepseek",
                "DeepSeek",
                "https://api.deepseek.com",
                &["deepseek-flash"],
            )
            .await;
        }
        Self {
            state: AppState {
                db: db.clone(),
                config,
                pi,
                keys,
                plugins: host,
                telegram: Arc::new(icarus::telegram::Controller::new()),
                panel: engine.panel.clone(),
                interactions: engine.interactions.clone(),
                credentials: engine.credentials.clone(),
                browser: engine.browser_manager(),
            },
            db,
            data_dir,
            log,
            runtime,
        }
    }

    /// Add a provider with a test key and make its first model the default one.
    pub async fn add_provider(
        &self,
        kind: &str,
        name: &str,
        url: &str,
        models: &[&str],
    ) -> ai_provider::Model {
        add_provider(&self.db, &self.state.keys, kind, name, url, models).await
    }

    /// The same, for models that arrive with the capabilities of a provider catalog.
    pub async fn add_provider_with(
        &self,
        kind: &str,
        name: &str,
        url: &str,
        models: &[CatalogModel],
    ) -> ai_provider::Model {
        add_provider_with(&self.db, &self.state.keys, kind, name, url, models).await
    }

    /// The messages the fake pi received (one per turn).
    pub fn prompts(&self) -> Vec<String> {
        let Ok(raw) = std::fs::read_to_string(&self.log) else {
            return Vec::new();
        };
        raw.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// Store a Telegram bot token the way the service settings screen would.
    pub async fn set_telegram_token(&self, token: &str) {
        let user = repo::find_or_create_user(&self.db, "local", "local")
            .await
            .unwrap();
        repo::set_user_role(&self.db, user.id, "admin")
            .await
            .unwrap();
        self.state
            .keys
            .put(
                Actor::Person(&user),
                Feature::Telegram,
                icarus::telegram::TOKEN_OBJECT,
                Owner::System,
                token,
            )
            .await
            .unwrap();
    }

    /// Switch a plugin on the way the administrator's page would.
    pub async fn enable(&self, id: &str) {
        self.state
            .plugins
            .set_enabled(id, true, None)
            .await
            .unwrap_or_else(|error| panic!("enabling `{id}`: {error:#}"));
    }

    pub fn chat_dir(&self, chat_id: Uuid) -> PathBuf {
        self.data_dir.join("chats").join(chat_id.to_string())
    }

    /// The person's only workspace: their chats share it.
    pub fn user_workspace(&self, user_id: Uuid) -> PathBuf {
        self.data_dir
            .join("users")
            .join(user_id.to_string())
            .join("workspace")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}

/// A provider with a key in the vault, its first model as the default role. The actor is
/// the local administrator the test config signs in as.
async fn add_provider(
    db: &DatabaseConnection,
    keys: &Vault,
    kind: &str,
    name: &str,
    url: &str,
    models: &[&str],
) -> ai_provider::Model {
    let models: Vec<CatalogModel> = models
        .iter()
        .map(|model| CatalogModel::text(model))
        .collect();
    add_provider_with(db, keys, kind, name, url, &models).await
}

/// A provider whose models carry the capabilities a catalog gave them.
async fn add_provider_with(
    db: &DatabaseConnection,
    keys: &Vault,
    kind: &str,
    name: &str,
    url: &str,
    models: &[CatalogModel],
) -> ai_provider::Model {
    let admin = repo::find_or_create_user(db, "local", "local")
        .await
        .unwrap();
    let mut row: app_user::ActiveModel = admin.into();
    row.role = Set("admin".to_owned());
    let admin = row.update(db).await.unwrap();

    let slug = providers::slug(url).unwrap();
    let provider = repo::create_provider(db, &slug, name, kind, url, models)
        .await
        .unwrap();
    keys.put(
        Actor::Person(&admin),
        Feature::AiProvider,
        &slug,
        Owner::System,
        "sk-test",
    )
    .await
    .unwrap();
    repo::set_model_role(db, repo::MAIN_ROLE, &provider.slug, &models[0].id, "off")
        .await
        .unwrap();
    provider
}
