//! The real thing: a real pi 1.8.0 container, the stock bridge, a plugin tool called by the
//! model and a plugin extension loaded from the service's own directory.
//!
//! Docker and the pi image are needed, so the test does nothing unless `ICARUS_DOCKER_TESTS=1`:
//!
//! ```text
//! ./script/pi-image
//! ICARUS_DOCKER_TESTS=1 DATABASE_URL=… cargo test -p icarus --test pi_bridge
//! ```

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use http_body_util::BodyExt;
use icarus::{
    config::{Config, DatabaseSource},
    container::DockerRuntime,
    http::{AppState, router},
    keys::{Actor, Feature, Owner, Vault},
    migration::Migrator,
    pi::Pi,
    plugin_engine,
    providers::{self, CatalogModel},
    repo,
    secrets::Secrets,
};
use icarus_plugin_host::Host;
use sea_orm::DatabaseConnection;
use sea_orm_migration::MigratorTrait;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

fn enabled() -> bool {
    std::env::var("ICARUS_DOCKER_TESTS").is_ok()
}

/// The image `./script/pi-image` just built: its tag is the product version, not the pi version.
fn image() -> String {
    if let Ok(image) = std::env::var("ICARUS_PI_IMAGE") {
        return image;
    }
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../script/version");
    if let Ok(output) = std::process::Command::new(script).output()
        && output.status.success()
    {
        return format!(
            "icarus-pi:{}",
            String::from_utf8_lossy(&output.stdout).trim()
        );
    }
    format!("icarus-pi:{}", env!("ICARUS_VERSION"))
}

/// The mock model: an OpenAI-compatible SSE endpoint that first calls the plugin's tool with a
/// fixed argument, then answers in text once it sees the tool result.
#[derive(Clone, Default)]
struct MockModel {
    seen: Arc<Mutex<Vec<Value>>>,
}

impl MockModel {
    fn seen(&self) -> Vec<Value> {
        self.seen.lock().unwrap().clone()
    }
}

async fn chat_completions(State(model): State<MockModel>, Json(request): Json<Value>) -> Response {
    let messages = request["messages"].as_array().cloned().unwrap_or_default();
    let called = messages.iter().any(|message| message["role"] == "tool");
    model.seen.lock().unwrap().push(request);

    let mut chunks: Vec<String> = Vec::new();
    if called {
        chunks.push(sse(json!({
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": "Renamed it."}, "finish_reason": null}]
        })));
        chunks.push(sse(json!({
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
        })));
    } else {
        chunks.push(sse(json!({
            "choices": [{"index": 0, "delta": {
                "role": "assistant",
                "tool_calls": [{
                    "index": 0,
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "rename_chat", "arguments": "{\"title\": \"Bridge works\"}"}
                }]
            }, "finish_reason": null}]
        })));
        chunks.push(sse(json!({
            "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
        })));
    }
    chunks.push("data: [DONE]\n\n".to_owned());
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        Body::from(chunks.concat()),
    )
        .into_response()
}

fn sse(value: Value) -> String {
    let mut envelope = json!({
        "id": "chatcmpl-1",
        "object": "chat.completion.chunk",
        "created": 1,
        "model": "mock-model",
    });
    envelope["choices"] = value["choices"].clone();
    format!("data: {envelope}\n\n")
}

async fn migrate(pool: sqlx::PgPool) -> DatabaseConnection {
    let db = DatabaseConnection::from(pool);
    Migrator::up(&db, None).await.unwrap();
    db
}

async fn call(
    state: AppState,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("Remote-User", "local");
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = router(state)
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[sqlx::test(migrations = false)]
async fn a_real_pi_container_gets_the_prompt_and_calls_a_plugin_tool(pool: sqlx::PgPool) {
    if !enabled() {
        eprintln!("ICARUS_DOCKER_TESTS is not set: skipping the real pi run");
        return;
    }
    let db = migrate(pool).await;
    let data_dir = std::env::temp_dir().join(format!("icarus-docker-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&data_dir).unwrap();
    let socket = data_dir.join("bridge.sock");
    let config = Config {
        database: DatabaseSource::External(String::new()),
        addr: String::new(),
        data_dir: data_dir.clone(),
        data_volume: None,
        // The container runs as the owner of the mounted directories: this test's own user.
        uid: std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&data_dir).unwrap()),
        gid: std::os::unix::fs::MetadataExt::gid(&std::fs::metadata(&data_dir).unwrap()),
        pi_image: image(),
        browser_image: "icarus-moli:test".to_owned(),
        // Only this installation's containers: the test's own, never another one's.
        pi_orphans_own: true,
        api_key: None,
        panel_user_header: "Remote-User".to_owned(),
        panel_dev_user: Some("local".to_owned()),
        panel_dev_role: Some("admin".to_owned()),
        bridge_socket: Some(socket.clone()),
        default_timezone: None,
        telegram_api_base: "http://127.0.0.1:1".to_owned(),
        panel_url: None,
    };
    let secrets = Secrets::load_or_create(&data_dir).unwrap();
    let keys = Arc::new(Vault::new(db.clone(), secrets));
    let pi = Arc::new(
        Pi::new(&config, Arc::new(DockerRuntime), keys.clone())
            .await
            .unwrap(),
    );
    let engine = Arc::new(plugin_engine::Service::new(
        db.clone(),
        config.clone(),
        keys.clone(),
    ));
    let host = Host::new(db.clone(), engine.clone(), icarus_pluginset::install()).unwrap();
    host.start().await.unwrap();
    engine.attach_runtime(&pi, Arc::downgrade(&host));
    // The model must see the plugin tools, so the two extensions are switched on as the panel does.
    host.set_enabled("titles", true, None).await.unwrap();
    host.set_enabled("clock", true, None).await.unwrap();
    pi.attach(host.clone()).await;

    let state = AppState {
        db: db.clone(),
        config: config.clone(),
        pi: pi.clone(),
        keys: keys.clone(),
        plugins: host.clone(),
        telegram: Arc::new(icarus::telegram::Controller::new()),
        panel: Arc::new(icarus::panel_events::PanelBus::new()),
        interactions: engine.interactions.clone(),
        credentials: engine.credentials.clone(),
        browser: engine.browser_manager(),
    };
    // The bridge socket the containers have mounted.
    let bridge = tokio::net::UnixListener::bind(&socket).unwrap();
    let bridge_state = state.clone();
    tokio::spawn(async move {
        axum::serve(bridge, icarus::http::internal(bridge_state))
            .await
            .unwrap();
    });

    // The mock model on the docker bridge: the container reaches it as the host gateway.
    let model = MockModel::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .with_state(model.clone());
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let gateway = String::from_utf8(
        std::process::Command::new("docker")
            .args([
                "network",
                "inspect",
                "bridge",
                "--format",
                "{{(index .IPAM.Config 0).Gateway}}",
            ])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();
    let url = format!("http://{gateway}:{port}/v1");

    // A provider for the mock model, with the key in the vault.
    let admin = repo::find_or_create_user(&db, "local", "local")
        .await
        .unwrap();
    let admin = repo::set_user_role(&db, admin.id, "admin").await.unwrap();
    let slug = providers::slug(&url).unwrap();
    repo::create_provider(
        &db,
        &slug,
        "Mock",
        "custom",
        &url,
        &[CatalogModel::text("mock-model")],
    )
    .await
    .unwrap();
    keys.put(
        Actor::Person(&admin),
        Feature::AiProvider,
        &slug,
        Owner::System,
        "sk-mock",
    )
    .await
    .unwrap();
    repo::set_model_role(&db, repo::MAIN_ROLE, &slug, "mock-model", "off")
        .await
        .unwrap();

    // A chat and one message — the whole path: router → pi container → bridge → service → pi.
    let (status, created) = call(state.clone(), "POST", "/api/chats", Some(json!({}))).await;
    assert_eq!(status, StatusCode::CREATED);
    let chat_id: Uuid = created["id"].as_str().unwrap().parse().unwrap();

    let answered = tokio::time::timeout(
        Duration::from_secs(180),
        call(
            state.clone(),
            "POST",
            &format!("/api/chats/{chat_id}/messages"),
            Some(json!({"text": "how do I deploy this"})),
        ),
    )
    .await
    .expect("pi answered in time");
    assert_eq!(answered.0, StatusCode::OK);

    // 1. The model was reached through the container and given the plugin's tool.
    let seen = model.seen();
    assert!(
        seen.len() >= 2,
        "the turn did not reach the mock model: {seen:?}"
    );
    let tools = seen[0]["tools"].as_array().expect("the model got tools");
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap_or_default())
        .collect();
    assert!(names.contains(&"rename_chat"), "{names:?}");
    assert!(
        names.contains(&"clock_now"),
        "the plugin extension's tool: {names:?}"
    );
    // The host's set joins pi's own: a coding harness brings extras, it does not take the
    // builtin tools away.
    for builtin in ["bash", "read", "write", "edit"] {
        assert!(
            names.contains(&builtin),
            "pi's own `{builtin}` is still declared: {names:?}"
        );
    }
    let description = tools
        .iter()
        .find(|tool| tool["function"]["name"] == "rename_chat")
        .unwrap()["function"]["description"]
        .as_str()
        .unwrap();
    assert!(
        description.contains("Rename the current chat"),
        "{description}"
    );

    // 2. The system prompt is the one the service assembled, delivered by the bridge.
    let system = seen[0]["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("## Tools"), "{system}");
    assert!(system.contains("rename_chat"), "{system}");
    assert!(system.contains("## Rules"), "{system}");
    assert!(
        !system.contains("Now: "),
        "the prompt has no volatile time: {system}"
    );

    // 3. The volatile context went into the last user message, not the system prompt.
    let last_user = seen[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|message| message["role"] == "user")
        .unwrap();
    let content = last_user["content"].to_string();
    assert!(content.contains("icarus-context"), "{content}");
    assert!(content.contains("Now:"), "{content}");

    // 4. pi executed the bridged tool: the service renamed the chat.
    let chat = repo::find_chat(&db, chat_id).await.unwrap().unwrap();
    assert_eq!(chat.title.as_deref(), Some("Bridge works"));

    // 5. And the tool result went back to the model.
    let second = seen
        .iter()
        .rev()
        .find(|request| {
            request["messages"]
                .as_array()
                .is_some_and(|messages| messages.iter().any(|message| message["role"] == "tool"))
        })
        .expect("the conversation continued after the tool call");
    let tool_message = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("the tool result reached the model");
    assert!(
        tool_message["content"].to_string().contains("Bridge works"),
        "{tool_message}"
    );

    // 6. A chat restored from PostgreSQL (import, lost data directory, database restore or
    // pi upgrade) starts with the materialized session file accepted by the current real pi.
    // The mock model must see the old turns on the next request, and the database snapshot
    // must keep them alongside the new answer.
    let (status, restored_chat) = call(state.clone(), "POST", "/api/chats", Some(json!({}))).await;
    assert_eq!(status, StatusCode::CREATED);
    let restored_id: Uuid = restored_chat["id"].as_str().unwrap().parse().unwrap();
    let chat = repo::find_chat(&db, restored_id).await.unwrap().unwrap();
    let old_messages = vec![
        json!({"role": "user", "content": "restored old question", "timestamp": 1762768800000i64}),
        json!({
            "role": "assistant",
            "content": [{"type": "text", "text": "restored old answer"}],
            "timestamp": 1762768860000i64
        }),
    ];
    repo::save_history_session(
        &db,
        restored_id,
        &chat.pi_session_id,
        &old_messages,
        false,
        false,
    )
    .await
    .unwrap();
    let before_restore = model.seen().len();
    let restored = tokio::time::timeout(
        Duration::from_secs(180),
        call(
            state.clone(),
            "POST",
            &format!("/api/chats/{restored_id}/messages"),
            Some(json!({"text": "continue after restore"})),
        ),
    )
    .await
    .expect("restored pi answered in time");
    assert_eq!(restored.0, StatusCode::OK);
    let after_restore = model.seen();
    assert!(
        after_restore.len() > before_restore,
        "the restored turn did not reach the mock model"
    );
    for request in &after_restore[before_restore..] {
        let messages = request["messages"].to_string();
        assert!(
            messages.contains("restored old question"),
            "the old user turn reached pi: {messages}"
        );
        assert!(
            messages.contains("restored old answer"),
            "the old assistant turn reached pi: {messages}"
        );
    }
    let stored = repo::chat_history(&db, restored_id).await.unwrap();
    let stored_text = stored
        .iter()
        .map(|row| row.payload.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        stored_text.contains("restored old question"),
        "{stored_text}"
    );
    assert!(stored_text.contains("restored old answer"), "{stored_text}");
    assert!(stored_text.contains("Renamed it."), "{stored_text}");

    let _ = std::fs::remove_dir_all(&data_dir);
}
