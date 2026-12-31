//! pi instances: settings, limits, idle, cleanup after a restart and the container spec.
//! They need no real Docker — the `FakeRuntime` from `common` does the work.

mod common;

use std::{
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::{
    container::{ContainerRuntime, ContainerSpec},
    entity::{pi_instance, service_setting},
    pi::Pi,
    providers::{CatalogModel, ModelCost, ModelKind},
    repo,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;
use tokio::process::{Child, Command};
use tower::ServiceExt;
use uuid::Uuid;

use common::Fixture;

fn prompt(conversation: &str, user: Option<&str>, text: &str) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-icarus-conversation-id", conversation);
    if let Some(user) = user {
        builder = builder.header("x-icarus-user-id", user);
    }
    builder
        .body(Body::from(
            json!({"messages": [{"role": "user", "content": text}]}).to_string(),
        ))
        .unwrap()
}

async fn ask(fixture: &Fixture, conversation: &str, user: Option<&str>, text: &str) -> Response {
    if let Some(user) = user {
        let row = repo::find_or_create_user(&fixture.db, user, user)
            .await
            .unwrap();
        repo::set_user_role(&fixture.db, row.id, "user")
            .await
            .unwrap();
    }
    icarus::http::router(fixture.state.clone())
        .oneshot(prompt(conversation, user, text))
        .await
        .unwrap()
}

async fn chat(fixture: &Fixture, conversation: &str) -> icarus::entity::chat::Model {
    repo::find_chat_by_conversation_id(&fixture.db, conversation)
        .await
        .unwrap()
        .unwrap()
}

async fn latest_instance(fixture: &Fixture, chat_id: Uuid) -> pi_instance::Model {
    pi_instance::Entity::find()
        .filter(pi_instance::Column::ChatId.eq(chat_id))
        .order_by_desc(pi_instance::Column::StartedAt)
        .one(&fixture.db)
        .await
        .unwrap()
        .unwrap()
}

async fn instance_by_id(fixture: &Fixture, id: Uuid) -> pi_instance::Model {
    pi_instance::Entity::find_by_id(id)
        .one(&fixture.db)
        .await
        .unwrap()
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn service_setting_is_seeded_and_settings_are_loaded(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;

    let seeded: Vec<String> = service_setting::Entity::find()
        .all(&fixture.db)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.key)
        .collect();
    for key in [
        repo::MAX_INSTANCES_KEY,
        repo::MAX_PER_USER_KEY,
        repo::IDLE_TIMEOUT_KEY,
        repo::WATCHDOG_INTERVAL_KEY,
        repo::PI_MEMORY_MB_KEY,
    ] {
        assert!(seeded.contains(&key.to_owned()), "no {key}: {seeded:?}");
    }
    let settings = repo::settings(&fixture.db).await.unwrap();
    assert_eq!(settings.max_instances, 20);
    assert_eq!(settings.max_per_user, 10);
    assert_eq!(settings.idle_timeout, Duration::from_secs(3600));
    assert_eq!(settings.watchdog_interval, Duration::from_secs(60));
    assert_eq!(settings.memory_limit_mb, 1024);

    // A change in the database applies without a restart: settings are read again.
    repo::set_setting(&fixture.db, repo::MAX_INSTANCES_KEY, json!(3))
        .await
        .unwrap();
    repo::set_setting(&fixture.db, repo::IDLE_TIMEOUT_KEY, json!(7))
        .await
        .unwrap();
    repo::set_setting(&fixture.db, repo::PI_MEMORY_MB_KEY, json!(2048))
        .await
        .unwrap();
    let settings = repo::settings(&fixture.db).await.unwrap();
    assert_eq!(settings.max_instances, 3);
    assert_eq!(settings.idle_timeout, Duration::from_secs(7));
    assert_eq!(settings.max_per_user, 10);
    assert_eq!(settings.memory_limit_mb, 2048);
}

#[sqlx::test(migrations = false)]
async fn container_spec_is_hardened_and_mounts_chat_dirs(pool: sqlx::PgPool) {
    // The fixture starts with a DeepSeek provider whose key is "sk-test".
    let fixture = Fixture::new(pool).await;

    let response = ask(&fixture, "conv-1", Some("alice"), "hello").await;
    assert_eq!(response.status(), StatusCode::OK);

    let chat = chat(&fixture, "conv-1").await;
    let dir = fixture.chat_dir(chat.id);
    let specs = fixture.runtime.specs();
    assert_eq!(specs.len(), 1);
    let spec = &specs[0];

    assert!(spec.name.starts_with("icarus-pi-"), "{}", spec.name);
    assert_eq!(spec.image, "icarus-pi:test");
    assert_eq!(spec.workspace, fixture.user_workspace(chat.owner_id));
    assert_eq!(spec.sessions, dir.join("sessions"));
    assert_eq!(spec.agent, dir.join("agent"));
    assert_eq!(
        spec.env,
        vec![
            (
                "ICARUS_HISTORY_PATH".to_owned(),
                "/sessions/history.json".to_owned()
            ),
            ("PI_CODING_AGENT_DIR".to_owned(), "/agent".to_owned()),
            ("DEEPSEEK_API_KEY".to_owned(), "sk-test".to_owned()),
        ]
    );

    let args = spec.docker_args().join(" ");
    assert!(
        !args.contains("sk-test") && !args.contains("DEEPSEEK_API_KEY="),
        "the key must not be in docker's argv: {args}"
    );
    for flag in [
        "--read-only",
        "--cap-drop ALL",
        "--security-opt no-new-privileges",
        "--pids-limit 256",
        "--workdir /workspace",
        "--memory 1024m",
        "--memory-swap 1024m",
    ] {
        assert!(args.contains(flag), "no {flag}: {args}");
    }
    assert!(
        args.contains(&format!(
            "-v {}:/workspace:rw",
            fixture.user_workspace(chat.owner_id).display()
        )),
        "{args}"
    );
    assert!(
        args.contains(&format!("-v {}:/sessions", dir.join("sessions").display())),
        "{args}"
    );
    assert!(
        args.contains(&format!("-v {}:/agent", dir.join("agent").display())),
        "{args}"
    );
    assert!(args.contains("--session-dir /sessions"), "{args}");
    assert!(
        args.contains(&format!("--session-id {}", chat.pi_session_id)),
        "{args}"
    );
    assert!(
        args.contains("/opt/icarus/extensions/icarus-history.ts"),
        "{args}"
    );
    assert!(args.contains("--no-mcp"), "{args}");
    assert!(args.contains("--no-skills"), "{args}");
    assert!(args.contains("--no-context-files"), "{args}");
    assert!(args.contains("--no-extensions"), "{args}");
}

#[sqlx::test(migrations = false)]
async fn deepinfra_models_json_describes_custom_provider(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    // DeepInfra is not in pi's catalog: the service describes it in models.json from the
    // capabilities the catalog gave the model when the administrator saved the provider.
    let deepinfra = fixture
        .add_provider_with(
            "deepinfra",
            "DeepInfra",
            "https://api.deepinfra.com/v1/openai",
            &[CatalogModel {
                id: "deepseek-ai/DeepSeek-V4.1-Flash-1017".to_owned(),
                kind: ModelKind::Chat,
                reasoning: true,
                vision: true,
                context_window: 1_048_576,
                max_tokens: 65_536,
                cost: Some(ModelCost {
                    input: 0.2,
                    output: 0.6,
                    cache_read: 0.006,
                    cache_write: 0.2,
                }),
            }],
        )
        .await;
    repo::set_model_role(
        &fixture.db,
        repo::MAIN_ROLE,
        &deepinfra.slug,
        "deepseek-ai/DeepSeek-V4.1-Flash-1017",
        "high",
    )
    .await
    .unwrap();

    let response = ask(&fixture, "conv-1", Some("alice"), "hello").await;
    assert_eq!(response.status(), StatusCode::OK);

    let chat = chat(&fixture, "conv-1").await;
    let dir = fixture.chat_dir(chat.id);
    let spec = &fixture.runtime.specs()[0];
    assert_eq!(spec.agent, dir.join("agent"));
    assert!(spec.env.contains(&(
        "ICARUS_PROVIDER_APIDEEPINFRACOMV1OPENAI_KEY".to_owned(),
        "sk-test".to_owned(),
    )));
    assert!(
        spec.env
            .contains(&("DEEPSEEK_API_KEY".to_owned(), "sk-test".to_owned())),
        "every connected provider reaches pi: {:?}",
        spec.env
    );
    let args = spec.docker_args().join(" ");
    assert!(
        args.contains("--provider apideepinfracomv1openai"),
        "a provider pi does not know is addressed by its slug: {args}"
    );
    assert!(
        args.contains("--thinking high"),
        "the default role's effort reaches pi: {args}"
    );

    let raw = std::fs::read_to_string(dir.join("agent/models.json")).unwrap();
    let file: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let provider = &file["providers"]["apideepinfracomv1openai"];
    assert_eq!(provider["baseUrl"], "https://api.deepinfra.com/v1/openai");
    assert_eq!(provider["api"], "openai-completions");
    assert_eq!(
        provider["apiKey"],
        "$ICARUS_PROVIDER_APIDEEPINFRACOMV1OPENAI_KEY"
    );
    assert_eq!(provider["compat"]["supportsDeveloperRole"], false);
    assert_eq!(provider["compat"]["thinkingFormat"], "openai");

    let model = &provider["models"][0];
    assert_eq!(model["id"], "deepseek-ai/DeepSeek-V4.1-Flash-1017");
    assert_eq!(model["reasoning"], true);
    assert_eq!(model["input"], json!(["text", "image"]));
    assert_eq!(model["thinkingLevelMap"]["off"], "none");
    assert_eq!(model["contextWindow"], 1_048_576);
    assert_eq!(model["cost"]["output"], 0.6);

    let args = spec.docker_args().join(" ");
    assert!(
        args.contains(&format!("-v {}:/agent", dir.join("agent").display())),
        "{args}"
    );
}

#[sqlx::test(migrations = false)]
async fn max_instances_evicts_oldest_and_records_limit(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    repo::set_setting(&fixture.db, repo::MAX_INSTANCES_KEY, json!(1))
        .await
        .unwrap();

    assert_eq!(
        ask(&fixture, "conv-1", None, "first").await.status(),
        StatusCode::OK
    );
    let first_chat = chat(&fixture, "conv-1").await;
    let first = latest_instance(&fixture, first_chat.id).await;

    assert_eq!(
        ask(&fixture, "conv-2", None, "second").await.status(),
        StatusCode::OK
    );
    let second_chat = chat(&fixture, "conv-2").await;
    let second = latest_instance(&fixture, second_chat.id).await;

    let first = instance_by_id(&fixture, first.id).await;
    assert_eq!(first.stop_reason.as_deref(), Some("limit"));
    assert!(first.stopped_at.is_some());
    assert_eq!(second.stop_reason, None);
    assert_eq!(second.stopped_at, None);
    assert!(
        fixture.runtime.removed().contains(&first.container_name),
        "FakeRuntime.remove was not called for {}",
        first.container_name
    );

    // The first chat works again: a new container with the same session id.
    assert_eq!(
        ask(&fixture, "conv-1", None, "once more").await.status(),
        StatusCode::OK
    );
    let third = latest_instance(&fixture, first_chat.id).await;
    assert_eq!(third.session_id, first_chat.pi_session_id);
    assert_eq!(third.stop_reason, None);
    assert!(fixture.prompts().contains(&"once more".to_owned()));
}

#[sqlx::test(migrations = false)]
async fn max_per_user_evicts_only_that_users_oldest(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    repo::set_setting(&fixture.db, repo::MAX_PER_USER_KEY, json!(1))
        .await
        .unwrap();

    assert_eq!(
        ask(&fixture, "alice-1", Some("alice"), "one")
            .await
            .status(),
        StatusCode::OK
    );
    let alice_first = latest_instance(&fixture, chat(&fixture, "alice-1").await.id).await;

    assert_eq!(
        ask(&fixture, "bob-1", Some("bob"), "two").await.status(),
        StatusCode::OK
    );
    let bob = latest_instance(&fixture, chat(&fixture, "bob-1").await.id).await;

    assert_eq!(
        ask(&fixture, "alice-2", Some("alice"), "three")
            .await
            .status(),
        StatusCode::OK
    );
    let alice_second = latest_instance(&fixture, chat(&fixture, "alice-2").await.id).await;

    let alice_first = instance_by_id(&fixture, alice_first.id).await;
    let bob = instance_by_id(&fixture, bob.id).await;
    assert_eq!(alice_first.stop_reason.as_deref(), Some("limit"));
    assert!(alice_first.stopped_at.is_some());
    assert_eq!(bob.stop_reason, None, "we do not touch someone else's chat");
    assert_eq!(bob.stopped_at, None);
    assert_eq!(alice_second.stop_reason, None);
    assert!(
        fixture
            .runtime
            .removed()
            .contains(&alice_first.container_name)
    );
    assert!(!fixture.runtime.removed().contains(&bob.container_name));
}

#[sqlx::test(migrations = false)]
async fn watchdog_kills_idle_instance_but_not_fresh(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    repo::set_setting(&fixture.db, repo::IDLE_TIMEOUT_KEY, json!(1))
        .await
        .unwrap();

    assert_eq!(
        ask(&fixture, "conv-young", None, "fresh").await.status(),
        StatusCode::OK
    );
    let young = latest_instance(&fixture, chat(&fixture, "conv-young").await.id).await;

    // An old row without a live session: the activity was long ago.
    let user = repo::find_or_create_user(&fixture.db, "old", "Old")
        .await
        .unwrap();
    let old_chat = repo::create_chat(&fixture.db, user.id, "conv-old", "pi-old", None)
        .await
        .unwrap();
    let old = repo::start_instance(&fixture.db, old_chat.id, user.id, "icarus-pi-old", "pi-old")
        .await
        .unwrap();
    let old_id = old.id;
    let mut old_row: pi_instance::ActiveModel = old.into();
    old_row.last_active_at = Set(chrono::Utc::now() - chrono::Duration::seconds(10));
    old_row.update(&fixture.db).await.unwrap();

    fixture.state.pi.watchdog_once(&fixture.db).await.unwrap();

    let old = instance_by_id(&fixture, old_id).await;
    assert_eq!(old.stop_reason.as_deref(), Some("idle"));
    assert!(old.stopped_at.is_some());
    assert!(
        fixture
            .runtime
            .removed()
            .contains(&"icarus-pi-old".to_owned())
    );

    let young = instance_by_id(&fixture, young.id).await;
    assert_eq!(young.stop_reason, None, "we do not touch a fresh instance");
    assert_eq!(young.stopped_at, None);
}

#[sqlx::test(migrations = false)]
async fn cleanup_stale_marks_previous_instances_stopped(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let user = repo::find_or_create_user(&fixture.db, "alice", "Alice")
        .await
        .unwrap();
    let chat = repo::create_chat(&fixture.db, user.id, "conv-1", "pi-1", None)
        .await
        .unwrap();
    let instance = repo::start_instance(&fixture.db, chat.id, user.id, "icarus-pi-x", "pi-1")
        .await
        .unwrap();
    assert!(repo::running_instances(&fixture.db).await.unwrap().len() == 1);

    fixture.state.pi.cleanup_stale(&fixture.db).await.unwrap();

    let instance = instance_by_id(&fixture, instance.id).await;
    assert_eq!(instance.stop_reason.as_deref(), Some("restart"));
    assert!(instance.stopped_at.is_some());
    assert!(
        repo::running_instances(&fixture.db)
            .await
            .unwrap()
            .is_empty()
    );
}

#[sqlx::test(migrations = false)]
async fn watchdog_keeps_instances_at_limit_and_evicts_above_it(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    repo::set_setting(&fixture.db, repo::MAX_INSTANCES_KEY, json!(2))
        .await
        .unwrap();

    assert_eq!(
        ask(&fixture, "conv-1", None, "one").await.status(),
        StatusCode::OK
    );
    assert_eq!(
        ask(&fixture, "conv-2", None, "two").await.status(),
        StatusCode::OK
    );
    let first = latest_instance(&fixture, chat(&fixture, "conv-1").await.id).await;
    let second = latest_instance(&fixture, chat(&fixture, "conv-2").await.id).await;

    // Exactly at the limit (2 of 2) — the watchdog touches nobody.
    fixture.state.pi.watchdog_once(&fixture.db).await.unwrap();
    assert_eq!(instance_by_id(&fixture, first.id).await.stopped_at, None);
    assert_eq!(instance_by_id(&fixture, second.id).await.stopped_at, None);

    // The limit was lowered: 2 > 1, the longest idle instance dies.
    repo::set_setting(&fixture.db, repo::MAX_INSTANCES_KEY, json!(1))
        .await
        .unwrap();
    fixture.state.pi.watchdog_once(&fixture.db).await.unwrap();

    let first = instance_by_id(&fixture, first.id).await;
    assert_eq!(first.stop_reason.as_deref(), Some("limit"));
    assert!(first.stopped_at.is_some());
    let second = instance_by_id(&fixture, second.id).await;
    assert_eq!(second.stop_reason, None);
    assert_eq!(second.stopped_at, None);
}

#[sqlx::test(migrations = false)]
async fn workspace_belongs_to_the_owner_and_keeps_files(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    // The previous run left a file in the person's workspace.
    let user = repo::find_or_create_user(&fixture.db, "alice", "Alice")
        .await
        .unwrap();
    let chat = repo::create_chat(&fixture.db, user.id, "conv-1", "pi-1", None)
        .await
        .unwrap();
    let workspace = fixture.user_workspace(user.id);
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("leftover.txt"),
        "a file from the previous run",
    )
    .unwrap();

    assert_eq!(
        ask(&fixture, "conv-1", Some("alice"), "hello")
            .await
            .status(),
        StatusCode::OK
    );

    assert!(
        workspace.join("leftover.txt").exists(),
        "the workspace is not cleaned between runs"
    );
    assert_eq!(fixture.runtime.specs()[0].workspace, workspace);

    // Another chat of the same person works in the same folder.
    assert_eq!(
        ask(&fixture, "conv-2", Some("alice"), "hello")
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(fixture.runtime.specs()[1].workspace, workspace);
    assert!(
        fixture
            .chat_dir(chat.id)
            .join("sessions/history.json")
            .exists(),
        "we do not touch sessions and history"
    );
}

/// Docker is unavailable or the image is not built: an honest 503, without running pi on the host.
struct BrokenRuntime {
    spec: Mutex<Option<ContainerSpec>>,
}

impl BrokenRuntime {
    fn new() -> Self {
        Self {
            spec: Mutex::new(None),
        }
    }
}

#[async_trait::async_trait]
impl ContainerRuntime for BrokenRuntime {
    async fn run(&self, spec: &ContainerSpec) -> anyhow::Result<Child> {
        *self.spec.lock().unwrap() = Some(spec.clone());
        anyhow::bail!("image icarus-pi:test not found")
    }

    async fn remove(&self, _name: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn running(&self, _name: &str) -> anyhow::Result<bool> {
        Ok(false)
    }

    async fn list(&self, _prefix: &str) -> anyhow::Result<Vec<icarus::container::ContainerInfo>> {
        Ok(Vec::new())
    }

    async fn remove_orphans(&self, _prefix: &str) -> anyhow::Result<usize> {
        Ok(0)
    }

    async fn image(&self, _image: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

#[sqlx::test(migrations = false)]
async fn unavailable_runtime_is_503(pool: sqlx::PgPool) {
    let mut fixture = Fixture::new(pool).await;
    let config = fixture.state.config.clone();
    fixture.state.pi = Arc::new(
        Pi::new(
            &config,
            Arc::new(BrokenRuntime::new()),
            fixture.state.keys.clone(),
        )
        .await
        .unwrap(),
    );

    let response = ask(&fixture, "conv-1", None, "hello").await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], "pi_unavailable");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("image"))
    );
    assert!(
        fixture.prompts().is_empty(),
        "there must be no host run of pi"
    );
}

#[sqlx::test(migrations = false)]
async fn failed_pi_start_revokes_bridge_token(pool: sqlx::PgPool) {
    let mut fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.bridge_socket = Some(PathBuf::from("/tmp/icarus-test-bridge.sock"));
    })
    .await;
    let runtime = Arc::new(BrokenRuntime::new());
    let config = fixture.state.config.clone();
    let host = fixture.state.plugins.clone();
    let keys = fixture.state.keys.clone();
    let pi = Arc::new(Pi::new(&config, runtime.clone(), keys).await.unwrap());
    pi.attach(host.clone()).await;
    fixture.state.pi = pi;

    let response = ask(&fixture, "conv-1", None, "hello").await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let spec = runtime
        .spec
        .lock()
        .unwrap()
        .clone()
        .expect("the container spec reached docker run");
    let token = spec
        .env
        .iter()
        .find(|(key, _)| key == "ICARUS_BRIDGE_TOKEN")
        .map(|(_, token)| token.clone())
        .expect("the spec carries a bridge token");
    assert!(
        host.chat_of_token(&token).is_none(),
        "a failed container start must revoke its bridge token"
    );
}

/// A runtime that starts a child without the pipes the session needs.
struct NoStdioRuntime {
    spec: Mutex<Option<ContainerSpec>>,
    removed: Mutex<Vec<String>>,
}

impl NoStdioRuntime {
    fn new() -> Self {
        Self {
            spec: Mutex::new(None),
            removed: Mutex::new(Vec::new()),
        }
    }

    fn removed(&self) -> Vec<String> {
        self.removed.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl ContainerRuntime for NoStdioRuntime {
    async fn run(&self, spec: &ContainerSpec) -> anyhow::Result<Child> {
        *self.spec.lock().unwrap() = Some(spec.clone());
        let mut command = Command::new("true");
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        Ok(command.spawn()?)
    }

    async fn remove(&self, name: &str) -> anyhow::Result<()> {
        self.removed.lock().unwrap().push(name.to_owned());
        Ok(())
    }

    async fn running(&self, _name: &str) -> anyhow::Result<bool> {
        Ok(false)
    }

    async fn list(&self, _prefix: &str) -> anyhow::Result<Vec<icarus::container::ContainerInfo>> {
        Ok(Vec::new())
    }

    async fn remove_orphans(&self, _prefix: &str) -> anyhow::Result<usize> {
        Ok(0)
    }

    async fn image(&self, _image: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

#[sqlx::test(migrations = false)]
async fn failed_session_start_stops_instance_and_revokes_bridge_token(pool: sqlx::PgPool) {
    let mut fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.bridge_socket = Some(PathBuf::from("/tmp/icarus-test-bridge.sock"));
    })
    .await;
    let runtime = Arc::new(NoStdioRuntime::new());
    let config = fixture.state.config.clone();
    let host = fixture.state.plugins.clone();
    let keys = fixture.state.keys.clone();
    let pi = Arc::new(Pi::new(&config, runtime.clone(), keys).await.unwrap());
    pi.attach(host.clone()).await;
    fixture.state.pi = pi;

    let response = ask(&fixture, "conv-1", None, "hello").await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let spec = runtime
        .spec
        .lock()
        .unwrap()
        .clone()
        .expect("the container spec reached docker run");
    let token = spec
        .env
        .iter()
        .find(|(key, _)| key == "ICARUS_BRIDGE_TOKEN")
        .map(|(_, token)| token.clone())
        .expect("the spec carries a bridge token");
    assert!(
        host.chat_of_token(&token).is_none(),
        "a failed session start must revoke its bridge token"
    );

    assert_eq!(
        runtime.removed(),
        vec![spec.name.clone()],
        "a failed session start must remove the started container"
    );

    let chat = chat(&fixture, "conv-1").await;
    let instance = latest_instance(&fixture, chat.id).await;
    assert!(instance.stopped_at.is_some());
    assert_eq!(instance.stop_reason.as_deref(), Some("exited"));
}

#[sqlx::test(migrations = false)]
async fn dropping_a_live_session_revokes_its_bridge_token(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.bridge_socket = Some(PathBuf::from("/tmp/icarus-test-bridge.sock"));
    })
    .await;
    let host = fixture.state.plugins.clone();
    assert_eq!(
        ask(&fixture, "conv-1", None, "hello").await.status(),
        StatusCode::OK
    );

    let spec = fixture.runtime.specs().pop().expect("the container spec");
    let token = spec
        .env
        .iter()
        .find(|(key, _)| key == "ICARUS_BRIDGE_TOKEN")
        .map(|(_, token)| token.clone())
        .expect("the spec carries a bridge token");
    assert_eq!(
        host.chat_of_token(&token),
        Some(chat(&fixture, "conv-1").await.id),
        "the running session keeps its bridge token valid"
    );

    drop(fixture);
    assert!(
        host.chat_of_token(&token).is_none(),
        "dropping the session must revoke its bridge token"
    );
}

#[sqlx::test(migrations = false)]
async fn a_custom_provider_is_described_with_its_own_url(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture
        .add_provider(
            "custom",
            "Local",
            "http://127.0.0.1:9999/v1",
            &["llama-3.1-70b"],
        )
        .await;

    let response = ask(&fixture, "conv-1", Some("alice"), "hello").await;
    assert_eq!(response.status(), StatusCode::OK);

    let chat = chat(&fixture, "conv-1").await;
    let dir = fixture.chat_dir(chat.id);
    let spec = &fixture.runtime.specs()[0];
    assert!(spec.env.contains(&(
        "ICARUS_PROVIDER_1270019999V1_KEY".to_owned(),
        "sk-test".to_owned(),
    )));
    let args = spec.docker_args().join(" ");
    assert!(args.contains("--provider 1270019999v1"), "{args}");
    assert!(args.contains("--model llama-3.1-70b"), "{args}");

    let raw = std::fs::read_to_string(dir.join("agent/models.json")).unwrap();
    let file: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let provider = &file["providers"]["1270019999v1"];
    assert_eq!(provider["baseUrl"], "http://127.0.0.1:9999/v1");
    assert_eq!(provider["apiKey"], "$ICARUS_PROVIDER_1270019999V1_KEY");
    assert!(provider["compat"].is_null(), "compat is DeepInfra's");
    assert_eq!(provider["models"][0]["id"], "llama-3.1-70b");
    assert_eq!(provider["models"][0]["reasoning"], false);
}

#[sqlx::test(migrations = false)]
async fn service_memory_limit_applies_to_new_containers(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    repo::set_setting(&fixture.db, repo::PI_MEMORY_MB_KEY, json!(2048))
        .await
        .unwrap();

    assert_eq!(
        ask(&fixture, "conv-memory", None, "hello").await.status(),
        StatusCode::OK
    );
    let spec = &fixture.runtime.specs()[0];
    let args = spec.docker_args().join(" ");
    assert!(args.contains("--memory 2048m"), "{args}");
    assert!(args.contains("--memory-swap 2048m"), "{args}");
}

async fn service_settings_call(
    fixture: &Fixture,
    user: Option<&str>,
    method: &str,
    body: Option<serde_json::Value>,
) -> Response {
    let mut builder = Request::builder()
        .method(method)
        .uri("/api/settings/service");
    if let Some(user) = user {
        builder = builder.header("Remote-User", user);
    }
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    icarus::http::router(fixture.state.clone())
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn service_settings_api_is_admin_only_and_validates(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;

    let response = service_settings_call(&fixture, Some("local"), "GET", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["piMemoryMb"], 1024);
    assert_eq!(value["maxInstances"], 20);
    assert_eq!(value["maxPerUser"], 10);
    assert_eq!(value["idleTimeoutSeconds"], 3600);
    assert_eq!(value["watchdogIntervalSeconds"], 60);

    // A regular member cannot read or change the service settings.
    let user = repo::find_or_create_user(&fixture.db, "member", "Member")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, user.id, "user")
        .await
        .unwrap();
    assert_eq!(
        service_settings_call(&fixture, Some("member"), "GET", None)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        service_settings_call(
            &fixture,
            Some("member"),
            "PATCH",
            Some(json!({"piMemoryMb": 2048})),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        service_settings_call(
            &fixture,
            Some("member"),
            "PATCH",
            Some(json!({"telegramToken": "test-token"})),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        service_settings_call(
            &fixture,
            Some("member"),
            "PATCH",
            Some(json!({"clearTelegramToken": true})),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        service_settings_call(
            &fixture,
            Some("member"),
            "PATCH",
            Some(json!({"mounts": [{"hostPath": "/host/tools", "containerPath": "/tools", "readOnly": true}]})),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    // Out of range values are refused without touching the stored value.
    for body in [
        json!({"piMemoryMb": 64}),
        json!({"piMemoryMb": 65537}),
        json!({"maxInstances": 0}),
        json!({"maxInstances": 1001}),
        json!({"maxPerUser": 0}),
        json!({"maxPerUser": 1001}),
        json!({"idleTimeoutSeconds": 0}),
        json!({"idleTimeoutSeconds": 31536001}),
        json!({"watchdogIntervalSeconds": 0}),
        json!({"watchdogIntervalSeconds": 86401}),
    ] {
        assert_eq!(
            service_settings_call(&fixture, Some("local"), "PATCH", Some(body.clone()))
                .await
                .status(),
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
    let settings = repo::settings(&fixture.db).await.unwrap();
    assert_eq!(settings.memory_limit_mb, 1024);
    assert_eq!(settings.max_instances, 20);
    assert_eq!(settings.max_per_user, 10);
    assert_eq!(settings.idle_timeout, Duration::from_secs(3600));
    assert_eq!(settings.watchdog_interval, Duration::from_secs(60));

    // A mixed request with one invalid field changes nothing.
    assert_eq!(
        service_settings_call(
            &fixture,
            Some("local"),
            "PATCH",
            Some(json!({"piMemoryMb": 4096, "maxInstances": 0})),
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    let settings = repo::settings(&fixture.db).await.unwrap();
    assert_eq!(settings.memory_limit_mb, 1024);
    assert_eq!(settings.max_instances, 20);

    // Boundary values are accepted.
    for body in [
        json!({"maxInstances": 1, "maxPerUser": 1000}),
        json!({"maxInstances": 1000, "maxPerUser": 1}),
        json!({"idleTimeoutSeconds": 1, "watchdogIntervalSeconds": 86400}),
        json!({"idleTimeoutSeconds": 31536000, "watchdogIntervalSeconds": 1}),
        json!({"piMemoryMb": 128}),
        json!({"piMemoryMb": 65536}),
    ] {
        let response =
            service_settings_call(&fixture, Some("local"), "PATCH", Some(body.clone())).await;
        assert_eq!(response.status(), StatusCode::OK, "{body}");
    }

    // A partial update leaves the other fields alone.
    let response = service_settings_call(
        &fixture,
        Some("local"),
        "PATCH",
        Some(json!({"piMemoryMb": 2048})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let settings = repo::settings(&fixture.db).await.unwrap();
    assert_eq!(settings.memory_limit_mb, 2048);
    assert_eq!(settings.max_instances, 1000);
    assert_eq!(settings.max_per_user, 1);
    assert_eq!(settings.idle_timeout, Duration::from_secs(31_536_000));
    assert_eq!(settings.watchdog_interval, Duration::from_secs(1));

    let response = service_settings_call(
        &fixture,
        Some("local"),
        "PATCH",
        Some(json!({
            "piMemoryMb": 4096,
            "maxInstances": 5,
            "maxPerUser": 2,
            "idleTimeoutSeconds": 120,
            "watchdogIntervalSeconds": 15,
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["piMemoryMb"], 4096);
    assert_eq!(value["maxInstances"], 5);
    assert_eq!(value["maxPerUser"], 2);
    assert_eq!(value["idleTimeoutSeconds"], 120);
    assert_eq!(value["watchdogIntervalSeconds"], 15);
    let settings = repo::settings(&fixture.db).await.unwrap();
    assert_eq!(settings.memory_limit_mb, 4096);
    assert_eq!(settings.max_instances, 5);
    assert_eq!(settings.max_per_user, 2);
    assert_eq!(settings.idle_timeout, Duration::from_secs(120));
    assert_eq!(settings.watchdog_interval, Duration::from_secs(15));
}

#[sqlx::test(migrations = false)]
async fn service_settings_mounts_are_validated_and_saved(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;

    let response = service_settings_call(&fixture, Some("local"), "GET", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["mounts"], json!([]));

    for body in [
        json!({"mounts": [{"hostPath": "relative/tools", "containerPath": "/tools", "readOnly": true}]}),
        json!({"mounts": [{"hostPath": "/host/tools", "containerPath": "tools", "readOnly": true}]}),
        json!({"mounts": [{"hostPath": "", "containerPath": "/tools", "readOnly": true}]}),
        json!({"mounts": [{"hostPath": "/host/a:b", "containerPath": "/tools", "readOnly": true}]}),
        json!({"mounts": [{"hostPath": "/host/tools", "containerPath": "/workspace/tools", "readOnly": true}]}),
        json!({"mounts": [{"hostPath": "/host/tools", "containerPath": "/opt/icarus", "readOnly": true}]}),
        json!({"mounts": [{"hostPath": "/host/tools", "containerPath": "/", "readOnly": true}]}),
        json!({"mounts": [{"hostPath": "/host/tools", "containerPath": "/workspace/..", "readOnly": true}]}),
        json!({"mounts": [{"hostPath": "/host/tools", "containerPath": "//workspace", "readOnly": true}]}),
        json!({"mounts": [{"hostPath": "/host/tools", "containerPath": "/opt/x/../icarus", "readOnly": true}]}),
        json!({"mounts": [{"hostPath": "/../host", "containerPath": "/tools", "readOnly": true}]}),
        json!({"mounts": [
            {"hostPath": "/host/a", "containerPath": "/tools", "readOnly": true},
            {"hostPath": "/host/b", "containerPath": "/tools/", "readOnly": true}
        ]}),
        json!({"mounts": [
            {"hostPath": "/host/a", "containerPath": "/tools", "readOnly": true},
            {"hostPath": "/host/b", "containerPath": "/tools", "readOnly": true}
        ]}),
    ] {
        assert_eq!(
            service_settings_call(&fixture, Some("local"), "PATCH", Some(body.clone()))
                .await
                .status(),
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
    assert!(repo::settings(&fixture.db).await.unwrap().mounts.is_empty());

    let response = service_settings_call(
        &fixture,
        Some("local"),
        "PATCH",
        Some(json!({"mounts": [
            {"hostPath": " /host/./tools/ ", "containerPath": " /tools/ ", "readOnly": true},
            {"hostPath": "/host/cache", "containerPath": "/cache", "readOnly": false}
        ]})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        value["mounts"],
        json!([
            {"hostPath": "/host/tools", "containerPath": "/tools", "readOnly": true},
            {"hostPath": "/host/cache", "containerPath": "/cache", "readOnly": false}
        ])
    );
    let settings = repo::settings(&fixture.db).await.unwrap();
    assert_eq!(settings.mounts.len(), 2);
    assert_eq!(settings.mounts[0].host_path, "/host/tools");
    assert!(settings.mounts[0].read_only);
    assert_eq!(settings.mounts[1].container_path, "/cache");
    assert!(!settings.mounts[1].read_only);

    // Editing a limit keeps the mounts.
    let response = service_settings_call(
        &fixture,
        Some("local"),
        "PATCH",
        Some(json!({"piMemoryMb": 2048})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let settings = repo::settings(&fixture.db).await.unwrap();
    assert_eq!(settings.mounts.len(), 2);

    // An empty list removes every mount.
    let response = service_settings_call(
        &fixture,
        Some("local"),
        "PATCH",
        Some(json!({"mounts": []})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(repo::settings(&fixture.db).await.unwrap().mounts.is_empty());
}

#[sqlx::test(migrations = false)]
async fn admin_mounts_reach_every_pi_container(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    repo::set_setting(
        &fixture.db,
        repo::MOUNTS_KEY,
        json!([
            {"hostPath": "/srv/tools", "containerPath": "/opt/tools", "readOnly": true},
            {"hostPath": "/srv/cache", "containerPath": "/cache", "readOnly": false}
        ]),
    )
    .await
    .unwrap();

    let response = ask(&fixture, "conv-mounts", Some("alice"), "hello").await;
    assert_eq!(response.status(), StatusCode::OK);

    let spec = &fixture.runtime.specs()[0];
    assert_eq!(spec.mounts.len(), 2);
    let args = spec.docker_args();
    assert!(
        args.windows(2)
            .any(|pair| pair == ["-v", "/srv/tools:/opt/tools:ro"]),
        "{args:?}"
    );
    assert!(
        args.windows(2)
            .any(|pair| pair == ["-v", "/srv/cache:/cache:rw"]),
        "{args:?}"
    );
}
