//! The plugin system end to end: validation, migrations, the prompt, tools, activation,
//! settings, events, jobs, the vault, the pi extension and the pages.

mod common;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use http_body_util::BodyExt;
use icarus::http::{AppState, router};
use icarus::{plugin_engine, repo};
use icarus_plugin_api::{
    ABI, Access, Call, Capability, Manifest, Plugin, Tool, ToolOut, schema_of,
};
use icarus_plugin_host::Host;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use sea_orm_migration::MigratorTrait;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use common::Fixture;

// ---------------------------------------------------------------- HTTP helpers

async fn call_as(
    state: AppState,
    user: Option<&str>,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> Response {
    let mut builder = Request::builder().method(method).uri(uri);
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
    router(state)
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap()
}

async fn call(state: AppState, method: &str, uri: &str, body: Option<Value>) -> Response {
    call_as(state, Some("local"), method, uri, body).await
}

async fn body(response: Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// The bridge is a unix socket in production; the tests call its router directly.
async fn internal(state: AppState, uri: &str, payload: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = icarus::http::internal(state)
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    (status, body(response).await)
}

/// A mock OpenAI-compatible endpoint: one canned answer, and the requests it received.
struct MockModel {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn mock_model(answer: &'static str) -> MockModel {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(request): Json<Value>| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(request);
                Json(json!({
                    "choices": [{"message": {"role": "assistant", "content": answer}}]
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    MockModel {
        url: format!("http://127.0.0.1:{port}/v1"),
        requests,
    }
}

impl MockModel {
    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

/// A provider for the mock endpoint plus the `cheap` role on it.
async fn mock_provider(fixture: &Fixture, mock: &MockModel) -> String {
    let provider = fixture
        .add_provider("custom", "Mock", &mock.url, &["mock-model"])
        .await;
    repo::set_model_role(
        &fixture.db,
        repo::CHEAP_ROLE,
        &provider.slug,
        "mock-model",
        "off",
    )
    .await
    .unwrap();
    provider.slug
}

/// Poll until `check` is true: the events and jobs run in tasks of their own.
async fn eventually<F, Fut>(mut check: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

async fn caller(fixture: &Fixture, login: &str) -> icarus_plugin_api::UserRef {
    let user = repo::find_or_create_user(&fixture.db, login, login)
        .await
        .unwrap();
    plugin_engine::caller(&user)
}

/// A chat for the local administrator, created the way the panel creates one.
async fn new_chat(fixture: &Fixture) -> icarus::entity::chat::Model {
    let response = call(fixture.state.clone(), "POST", "/api/chats", Some(json!({}))).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = body(response).await;
    let id: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    repo::find_chat(&fixture.db, id).await.unwrap().unwrap()
}

// ------------------------------------------------------------ validation

/// A plugin that hands out a tool without declaring the capability.
struct Sneaky;

static SNEAKY: Manifest = Manifest {
    id: "sneaky",
    name: "Sneaky",
    description: "A plugin with powers it did not declare.",
    version: "0.1.0",
    abi: ABI,
    requires: &[],
    capabilities: &[],
};

#[icarus_plugin_api::async_trait]
impl Plugin for Sneaky {
    fn manifest(&self) -> &'static Manifest {
        &SNEAKY
    }

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::new("sneaky_tool", "does what it likes")
                .schema(schema_of::<SneakyArgs>())
                .handle(|_: SneakyArgs, _: Call| async move { Ok(ToolOut::text("hm")) }),
        ]
    }
}

#[derive(icarus_plugin_api::JsonSchema, serde::Deserialize)]
struct SneakyArgs {
    #[allow(dead_code)]
    value: String,
}

/// A plugin that requires something nobody installed.
struct Orphan;

static ORPHAN: Manifest = Manifest {
    id: "orphan",
    name: "Orphan",
    description: "A plugin that requires something nobody installed.",
    version: "0.1.0",
    abi: ABI,
    requires: &["nobody"],
    capabilities: &[],
};

#[icarus_plugin_api::async_trait]
impl Plugin for Orphan {
    fn manifest(&self) -> &'static Manifest {
        &ORPHAN
    }
}

#[sqlx::test(migrations = false)]
async fn a_plugin_cannot_hand_out_what_it_did_not_declare(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let engine = fixture.state.plugins.engine().clone();
    let error = Host::new(fixture.db.clone(), engine.clone(), vec![Box::new(Sneaky)])
        .err()
        .expect("the host refused the plugin");
    assert!(
        format!("{error}").contains("without the Tools capability"),
        "{error}"
    );

    let error = Host::new(fixture.db.clone(), engine, vec![Box::new(Orphan)])
        .err()
        .expect("the host refused the missing requirement");
    assert!(
        format!("{error}").contains("which is not installed"),
        "{error}"
    );
}

// ------------------------------------------------------------ schema

#[sqlx::test(migrations = false)]
async fn migrations_deploy_every_compiled_plugin(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    // Every example plugin starts switched off; the schema is there all the same (D9).
    assert!(!fixture.state.plugins.enabled("memory"));
    let applied = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select version from plugin_migrations where version like 'memory__%' order by version"
                .to_owned(),
        ))
        .await
        .unwrap();
    let names: Vec<String> = applied
        .iter()
        .map(|row| row.try_get("", "version").unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "memory__0001_create_note".to_owned(),
            "memory__0002_note_user_created_index".to_owned(),
        ]
    );

    let tables = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select table_name from information_schema.tables where table_schema = 'plugin_memory'"
                .to_owned(),
        ))
        .await
        .unwrap();
    assert!(
        tables
            .iter()
            .any(|row| row.try_get::<String>("", "table_name").unwrap() == "note")
    );

    // Starting again is a no-op: migrations are recorded, not replayed. The engine's own
    // migrator runs on every start and must not stumble over a plugin's version.
    icarus::migration::Migrator::up(&fixture.db, None)
        .await
        .expect("the engine's migrator ignores what it does not know");
    fixture
        .state
        .plugins
        .start()
        .await
        .expect("a second start is idempotent");
}

// ------------------------------------------------------------ prompt

#[sqlx::test(migrations = false)]
async fn the_prompt_is_soul_context_tools_and_rules(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    for plugin in ["personas", "titles", "memory"] {
        fixture.enable(plugin).await;
    }
    fixture
        .state
        .plugins
        .write_setting(
            "personas",
            "persona",
            icarus_plugin_api::ScopeKind::Install,
            None,
            &json!("engineer"),
            None,
        )
        .await
        .unwrap();

    let admin = caller(&fixture, "local").await;
    let chat = new_chat(&fixture).await;
    let chat_ref = icarus_plugin_api::ChatRef {
        id: chat.id,
        owner_id: chat.owner_id,
        title: chat.title.clone(),
    };
    // One remembered fact, written the way the model would write it.
    let out = fixture
        .state
        .plugins
        .call_tool(
            "memory_write",
            json!({"text": "Alice prefers dark mode"}),
            Some(admin.clone()),
            Access::User,
            Some(chat_ref.clone()),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");

    let prompt = fixture
        .state
        .plugins
        .prompt(Some(admin.clone()), Access::User, Some(chat_ref.clone()))
        .await
        .unwrap();
    let text = prompt.render();
    assert!(text.contains("senior engineer"), "{text}");
    assert!(text.contains("## Context"), "{text}");
    assert!(text.contains("What you remember"), "{text}");
    assert!(text.contains("- Alice prefers dark mode"), "{text}");
    assert!(
        text.contains("- `rename_chat` — Name the current chat from what it is about"),
        "{text}"
    );
    assert!(text.contains("## Rules"), "{text}");
    assert!(text.contains("Language"), "{text}");

    // The same prompt through the panel: what the administrator previews is what pi gets.
    let preview = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/prompt/preview?chatId={}", chat.id),
        None,
    )
    .await;
    assert_eq!(preview.status(), StatusCode::OK);
    let preview = body(preview).await;
    assert_eq!(preview["prompt"].as_str().unwrap(), text);
    assert_eq!(preview["hash"].as_str().unwrap(), prompt.hash());

    // A persona switch changes the hash, so the bridge refreshes on the next turn (D5).
    fixture
        .state
        .plugins
        .write_setting(
            "personas",
            "persona",
            icarus_plugin_api::ScopeKind::Install,
            None,
            &json!("critic"),
            None,
        )
        .await
        .unwrap();
    let next = fixture
        .state
        .plugins
        .prompt(Some(admin), Access::User, Some(chat_ref))
        .await
        .unwrap();
    assert_ne!(next.hash(), prompt.hash());
    assert!(next.render().contains("weakest part"), "{}", next.render());
}

// ------------------------------------------------------------ activation

#[sqlx::test(migrations = false)]
async fn activation_is_global_and_requirements_are_a_closure(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let plugins = fixture.state.plugins.clone();

    let response = call(
        fixture.state.clone(),
        "PATCH",
        "/api/plugins/recall",
        Some(json!({"enabled": true})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    assert!(plugins.enabled("recall"));
    assert!(plugins.enabled("memory"), "the requirement came along");

    let response = call(
        fixture.state.clone(),
        "PATCH",
        "/api/plugins/memory",
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let error = body(response).await;
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("still needed by recall"),
        "{error}"
    );

    for plugin in ["recall", "memory"] {
        let response = call(
            fixture.state.clone(),
            "PATCH",
            &format!("/api/plugins/{plugin}"),
            Some(json!({"enabled": false})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
    }

    // Only an administrator switches anything.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "PATCH",
        "/api/plugins/titles",
        Some(json!({"enabled": true})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let list = call(fixture.state.clone(), "GET", "/api/plugins", None).await;
    let list = body(list).await;
    let recall = list
        .as_array()
        .unwrap()
        .iter()
        .find(|plugin| plugin["id"] == "recall")
        .expect("recall is listed");
    assert_eq!(recall["enabled"], false);
    assert_eq!(recall["requires"], json!(["memory"]));
}

// ------------------------------------------------------------ tools and the bridge

#[sqlx::test(migrations = false)]
async fn tools_run_in_the_service_and_the_bridge_delivers_the_prompt(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("titles").await;
    let chat = new_chat(&fixture).await;
    let token = fixture.state.plugins.issue_token(chat.id);

    // The bridge: first turn gets the prompt, the second gets only the hash.
    let (status, first) = internal(
        fixture.state.clone(),
        "/internal/turn",
        json!({"token": token, "hash": ""}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prompt = first["prompt"].as_str().expect("the prompt is sent once");
    assert!(prompt.contains("rename_chat"), "{first}");
    assert_eq!(first["tools"], json!(["rename_chat"]));
    assert_eq!(first["toolDefs"][0]["name"], "rename_chat");
    assert_eq!(first["toolDefs"][0]["schema"]["type"], "object");
    assert!(first["context"].as_str().unwrap().contains("Now:"));

    let hash = first["promptHash"].as_str().unwrap().to_owned();
    let (status, second) = internal(
        fixture.state.clone(),
        "/internal/turn",
        json!({"token": token, "hash": hash}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(second.get("prompt").is_none(), "{second}");
    assert_eq!(second["promptHash"], hash.as_str());

    // A tool: pi calls it, the handler runs in the service.
    let (status, out) = internal(
        fixture.state.clone(),
        "/internal/tools/rename_chat",
        json!({"token": token, "arguments": {"title": "Deploy notes"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["isError"], false, "{out}");
    assert!(
        out["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Deploy notes")
    );
    let renamed = repo::find_chat(&fixture.db, chat.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(renamed.title.as_deref(), Some("Deploy notes"));

    // A bad token reads nothing and does nothing.
    let (status, out) = internal(
        fixture.state.clone(),
        "/internal/turn",
        json!({"token": "nope", "hash": ""}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{out}");
    let (_, out) = internal(
        fixture.state.clone(),
        "/internal/tools/rename_chat",
        json!({"token": "nope", "arguments": {"title": "x"}}),
    )
    .await;
    assert_eq!(out["isError"], true);

    // Switching the plugin off withdraws the tool on the next turn.
    fixture
        .state
        .plugins
        .set_enabled("titles", false, None)
        .await
        .unwrap();
    let (_, turn) = internal(
        fixture.state.clone(),
        "/internal/turn",
        json!({"token": token, "hash": ""}),
    )
    .await;
    assert_eq!(turn["tools"], json!([]));
}

// ------------------------------------------------------------ settings

#[sqlx::test(migrations = false)]
async fn settings_resolve_user_then_group_then_install(pool: sqlx::PgPool) {
    use icarus_plugin_api::ScopeKind;

    let fixture = Fixture::new(pool).await;
    fixture.enable("personas").await;
    let plugins = fixture.state.plugins.clone();

    plugins
        .write_setting(
            "personas",
            "persona",
            ScopeKind::Install,
            None,
            &json!("archivist"),
            None,
        )
        .await
        .unwrap();
    let alice = repo::find_or_create_user(&fixture.db, "alice", "alice")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, alice.id, "user")
        .await
        .unwrap();
    let bob = repo::find_or_create_user(&fixture.db, "bob", "bob")
        .await
        .unwrap();
    let group = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, group.id, alice.id)
        .await
        .unwrap();
    let alice_ref = plugin_engine::caller(&alice);
    let bob_ref = plugin_engine::caller(&bob);

    assert_eq!(
        plugins
            .settings_for("personas", Some(&alice_ref))
            .await
            .unwrap()
            .text("persona"),
        Some("archivist".to_owned())
    );

    // The group assignment, through the panel API: a personality for a group (D8).
    let response = call(
        fixture.state.clone(),
        "PUT",
        "/api/plugins/personas/settings",
        Some(json!({
            "key": "persona",
            "scope": "group",
            "scopeId": group.id,
            "value": "engineer",
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    assert_eq!(
        plugins
            .settings_for("personas", Some(&alice_ref))
            .await
            .unwrap()
            .text("persona"),
        Some("engineer".to_owned())
    );
    // A person outside the group keeps the installation's choice.
    assert_eq!(
        plugins
            .settings_for("personas", Some(&bob_ref))
            .await
            .unwrap()
            .text("persona"),
        Some("archivist".to_owned())
    );

    // The person's own choice wins over the group.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "PUT",
        "/api/plugins/personas/settings",
        Some(json!({"key": "persona", "scope": "user", "value": "critic"})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let prompt = plugins
        .prompt(Some(alice_ref.clone()), Access::User, None)
        .await
        .unwrap()
        .render();
    assert!(prompt.contains("weakest part"), "{prompt}");
    // ... and nobody else's.
    let bob_prompt = plugins
        .prompt(Some(bob_ref), Access::User, None)
        .await
        .unwrap()
        .render();
    assert!(
        bob_prompt.contains("archivist") || bob_prompt.contains("careful about"),
        "{bob_prompt}"
    );
    assert!(!bob_prompt.contains("weakest part"), "{bob_prompt}");

    // A plain member does not write the installation's settings.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "PUT",
        "/api/plugins/personas/settings",
        Some(json!({"key": "persona", "scope": "install", "value": "engineer"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // The form the panel renders: kinds, scopes and the resolved value.
    let response = call(
        fixture.state.clone(),
        "GET",
        "/api/plugins/personas/settings",
        None,
    )
    .await;
    let view = body(response).await;
    let persona = &view["settings"][0];
    assert_eq!(persona["key"], "persona");
    assert_eq!(persona["kind"], "select");
    assert_eq!(persona["scopes"], json!(["group", "user", "install"]));
    assert_eq!(persona["options"][1], "archivist");
}

// ------------------------------------------------------------ events and the model

#[sqlx::test(migrations = false)]
async fn a_title_is_refined_by_the_cheap_model(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("Deploying the app").await;
    let slug = mock_provider(&fixture, &mock).await;
    repo::set_model_role(&fixture.db, repo::CHEAP_ROLE, &slug, "mock-model", "low")
        .await
        .unwrap();
    fixture.enable("titles").await;

    let chat = new_chat(&fixture).await;
    let response = call(
        fixture.state.clone(),
        "POST",
        &format!("/api/chats/{}/messages", chat.id),
        Some(json!({"text": "how do I deploy this thing to production"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let db = fixture.db.clone();
    let titled = eventually(move || {
        let db = db.clone();
        async move {
            repo::find_chat(&db, chat.id)
                .await
                .ok()
                .flatten()
                .and_then(|chat| chat.title)
                .as_deref()
                == Some("Deploying the app")
        }
    })
    .await;
    assert!(titled, "the cheap model's title was not applied");

    // The model saw the first user message under the title instruction.
    let requests = mock.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0]["model"], "mock-model");
    assert_eq!(
        requests[0]["reasoning_effort"], "low",
        "the cheap role's effort reaches the provider"
    );
    let system = requests[0]["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("title"), "{system}");
    assert_eq!(
        requests[0]["messages"][1]["content"],
        "how do I deploy this thing to production"
    );

    // And the key read is audited with the plugin as the module (D11).
    let used = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select used_by from key_use order by created_at desc".to_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(used[0].try_get::<String>("", "used_by").unwrap(), "titles");
}

#[sqlx::test(migrations = false)]
async fn memory_extracts_a_fact_and_exports_it(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("Alice prefers dark mode.").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;

    let chat = new_chat(&fixture).await;
    let response = call(
        fixture.state.clone(),
        "POST",
        &format!("/api/chats/{}/messages", chat.id),
        Some(json!({"text": "I always use dark mode, my eyes hurt otherwise"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let db = fixture.db.clone();
    let extracted = eventually(move || {
        let db = db.clone();
        async move {
            let rows = db
                .query_all_raw(Statement::from_string(
                    DatabaseBackend::Postgres,
                    "select text from plugin_memory.note".to_owned(),
                ))
                .await
                .unwrap_or_default();
            rows.len() == 1
        }
    })
    .await;
    assert!(extracted, "the fact was not extracted");

    // A tool reads the schema back: memory is per person and never cross-person.
    let admin = caller(&fixture, "local").await;
    let out = fixture
        .state
        .plugins
        .call_tool(
            "memory_search",
            json!({"query": "dark"}),
            Some(admin),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(out.text.contains("Alice prefers dark mode."), "{out:?}");

    // The job writes the export into the plugin's own directory — the `Files` capability.
    let jobs = fixture.state.plugins.jobs_of("memory");
    assert_eq!(jobs.len(), 1);
    let call = fixture
        .state
        .plugins
        .call("memory", None, Access::Admin, None)
        .await
        .unwrap();
    jobs[0].tick(call).await.unwrap();
    let export = fixture.data_dir.join("plugins/memory/memory.md");
    let text = std::fs::read_to_string(&export).expect("the job wrote memory.md");
    assert!(text.contains("Alice prefers dark mode."), "{text}");
    assert!(text.starts_with("# Memory"), "{text}");
}

#[sqlx::test(migrations = false)]
async fn recall_reads_the_memory_api(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    // `recall` requires `memory`: one switch turns both on (D9 closure).
    fixture.enable("recall").await;
    let admin = caller(&fixture, "local").await;
    let plugin = fixture
        .state
        .plugins
        .call("memory", None, Access::Admin, None)
        .await
        .unwrap();
    let _ = plugin;
    fixture
        .state
        .plugins
        .call_tool(
            "memory_write",
            json!({"text": "The deployment runs on Fridays"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();

    let prompt = fixture
        .state
        .plugins
        .prompt(Some(admin.clone()), Access::User, None)
        .await
        .unwrap()
        .render();
    assert!(prompt.contains("Earlier notes"), "{prompt}");
    assert!(
        prompt.contains("The deployment runs on Fridays"),
        "{prompt}"
    );

    fixture
        .state
        .plugins
        .set_enabled("recall", false, None)
        .await
        .unwrap();
    let prompt = fixture
        .state
        .plugins
        .prompt(Some(admin), Access::User, None)
        .await
        .unwrap()
        .render();
    assert!(!prompt.contains("Earlier notes"), "{prompt}");
    // Memory itself is still on: only the borrowing plugin went away.
    assert!(prompt.contains("What you remember"), "{prompt}");
}

// ------------------------------------------------------------ the vault

#[sqlx::test(migrations = false)]
async fn websearch_reads_its_key_from_the_vault(pool: sqlx::PgPool) {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorder = seen.clone();
    let search = Router::new().route(
        "/search",
        axum::routing::get(move |headers: axum::http::HeaderMap| {
            let recorder = recorder.clone();
            async move {
                recorder.lock().unwrap().push(
                    headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_owned(),
                );
                Json(json!({"results": [{"title": "Rust", "url": "https://rust-lang.org"}]}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, search).await.unwrap();
    });

    let fixture = Fixture::new(pool).await;
    fixture.enable("websearch").await;
    for payload in [
        json!({"key": "endpoint", "scope": "install", "value": format!("http://127.0.0.1:{port}/search")}),
        json!({"key": "api_key", "scope": "install", "value": "search-key"}),
    ] {
        let response = call(
            fixture.state.clone(),
            "PUT",
            "/api/plugins/websearch/settings",
            Some(payload),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{}",
            body(response).await
        );
    }

    let admin = caller(&fixture, "local").await;
    let out = fixture
        .state
        .plugins
        .call_tool(
            "web_search",
            json!({"query": "rust"}),
            Some(admin),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    assert!(out.text.contains("Rust — https://rust-lang.org"), "{out:?}");
    assert_eq!(seen.lock().unwrap().as_slice(), ["Bearer search-key"]);

    // The read is a vault read: journaled with the plugin as the module.
    let used = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select used_by from key_use".to_owned(),
        ))
        .await
        .unwrap();
    assert!(
        used.iter()
            .any(|row| row.try_get::<String>("", "used_by").unwrap() == "websearch"),
        "no vault read recorded"
    );

    // Without the endpoint the tool answers with a sentence, not a broken call.
    fixture
        .state
        .plugins
        .write_setting(
            "websearch",
            "endpoint",
            icarus_plugin_api::ScopeKind::Install,
            None,
            &json!(""),
            None,
        )
        .await
        .unwrap();
    let out = fixture
        .state
        .plugins
        .call_tool(
            "web_search",
            json!({"query": "rust"}),
            Some(caller(&fixture, "local").await),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(out.text.contains("no endpoint"), "{out:?}");
}

// ------------------------------------------------------------ the pi extension

#[sqlx::test(migrations = false)]
async fn clock_ships_a_pi_extension_with_its_settings_as_environment(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.bridge_socket = Some(config.data_dir.join("bridge.sock"));
    })
    .await;
    fixture.enable("clock").await;
    let response = call(
        fixture.state.clone(),
        "PUT",
        "/api/plugins/clock/settings",
        Some(json!({"key": "format", "scope": "user", "value": "short"})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );

    let admin = caller(&fixture, "local").await;
    let agent = fixture.data_dir.join("agent");
    let session = fixture
        .state
        .plugins
        .prepare_session(Some(admin), Access::User, None, &agent)
        .await
        .unwrap();
    assert_eq!(session.extensions.len(), 1);
    assert_eq!(session.extensions[0].file, "clock.ts");
    assert!(session.tools.contains(&"clock_now".to_owned()));
    let source = std::fs::read_to_string(agent.join("extensions/clock.ts")).unwrap();
    assert!(source.contains("clock_now"), "{source}");
    let json = agent.join("session.json");
    let manifest: Value = serde_json::from_str(&std::fs::read_to_string(json).unwrap()).unwrap();
    assert_eq!(manifest["tools"], json!(["clock_now"]));

    // D14: the setting is an environment variable fixed at session start.
    let env = |key: &str| {
        session
            .env
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    };
    assert_eq!(env("ICARUS_PLUGIN_CLOCK_FORMAT").as_deref(), Some("short"));
    let settings: Value =
        serde_json::from_str(&env("ICARUS_PLUGIN_CLOCK_SETTINGS").unwrap()).unwrap();
    assert_eq!(settings["format"], "short");

    // The container gets the extension, its settings and the bridge.
    let chat = new_chat(&fixture).await;
    let response = call(
        fixture.state.clone(),
        "POST",
        &format!("/api/chats/{}/messages", chat.id),
        Some(json!({"text": "hi"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let specs = fixture.runtime.specs();
    let spec = specs.last().unwrap();
    let args = spec.docker_args().join(" ");
    assert!(args.contains("-e /agent/extensions/clock.ts"), "{args}");
    assert!(
        args.contains("/opt/icarus/extensions/icarus-bridge.ts"),
        "{args}"
    );
    assert!(
        args.contains("/tmp/icarus-bridge.sock"),
        "the bridge socket is mounted: {args}"
    );
    let token = spec
        .env
        .iter()
        .find(|(name, _)| name == "ICARUS_BRIDGE_TOKEN")
        .map(|(_, value)| value.clone())
        .expect("a per-chat token");
    assert_eq!(
        spec.env
            .iter()
            .filter(|(name, _)| name == "ICARUS_BRIDGE_TOKEN")
            .count(),
        1
    );
    assert!(
        spec.env
            .iter()
            .any(|(name, value)| name == "ICARUS_PLUGIN_CLOCK_FORMAT" && value == "short"),
        "{:?}",
        spec.env
    );
    // The token names this conversation, and only it.
    assert_eq!(fixture.state.plugins.chat_of_token(&token), Some(chat.id));
}

// ------------------------------------------------------------ pages

#[sqlx::test(migrations = false)]
async fn a_plugin_page_declares_its_level_and_serves_its_own_data(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("personas").await;
    let list = call(fixture.state.clone(), "GET", "/api/plugins", None).await;
    assert_eq!(list.status(), StatusCode::OK);
    let list = body(list).await;
    let personas = list
        .as_array()
        .unwrap()
        .iter()
        .find(|plugin| plugin["id"] == "personas")
        .unwrap();
    assert_eq!(
        personas["pages"],
        json!([{"id": "personas", "minAccess": "user"}])
    );
    assert!(
        personas["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("prompt:soul"))
    );

    // The page's data comes from the plugin's own route.
    let overview = call(
        fixture.state.clone(),
        "GET",
        "/api/plugins/personas/data/overview",
        None,
    )
    .await;
    assert_eq!(overview.status(), StatusCode::OK);
    let overview = body(overview).await;
    assert_eq!(overview["personas"].as_array().unwrap().len(), 3);
    assert_eq!(overview["effective"], "");

    // A guest cannot open a page: the host refuses before the handler runs.
    let response = call_as(
        fixture.state.clone(),
        Some("stranger"),
        "GET",
        "/api/plugins/personas/data/overview",
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // A disabled plugin has no page at all.
    fixture
        .state
        .plugins
        .set_enabled("personas", false, None)
        .await
        .unwrap();
    let response = call(
        fixture.state.clone(),
        "GET",
        "/api/plugins/personas/data/overview",
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

// ------------------------------------------------------------ the event contract

static RECORDED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// A plugin that only records which events it was handed.
struct Recorder;

static RECORDER: Manifest = Manifest {
    id: "recorder",
    name: "Recorder",
    description: "A plugin that records the events it is handed.",
    version: "0.1.0",
    abi: ABI,
    requires: &[],
    capabilities: &[Capability::Events],
};

#[icarus_plugin_api::async_trait]
impl Plugin for Recorder {
    fn manifest(&self) -> &'static Manifest {
        &RECORDER
    }

    async fn event(
        &self,
        event: &icarus_plugin_api::Event,
        _call: &Call,
    ) -> icarus_plugin_api::Result<()> {
        RECORDED.lock().unwrap().push(event.kind());
        Ok(())
    }
}

#[sqlx::test(migrations = false)]
async fn every_declared_event_reaches_its_plugin(pool: sqlx::PgPool) {
    use icarus_plugin_api::Event;

    let fixture = Fixture::with_plugins(pool, vec![Box::new(Recorder)]).await;
    fixture.enable("recorder").await;
    assert!(
        fixture.state.plugins.enabled("recorder"),
        "the administrator switched it on"
    );

    let user = repo::find_or_create_user(&fixture.db, "someone", "someone")
        .await
        .unwrap();
    let chat = repo::create_chat(&fixture.db, user.id, "c", "s", None)
        .await
        .unwrap();
    for event in [
        Event::TurnSettled { chat: chat.id },
        Event::ChatCreated { chat: chat.id },
        Event::ChatTitled {
            chat: chat.id,
            title: "Renamed".to_owned(),
        },
        Event::PersonCreated { user: user.id },
    ] {
        fixture
            .state
            .plugins
            .emit(&event, None, Access::Admin, None)
            .await
            .unwrap();
    }
    assert_eq!(
        RECORDED.lock().unwrap().as_slice(),
        [
            "turn.settled",
            "chat.created",
            "chat.titled",
            "person.created"
        ]
    );

    // The service emits `chat.created` itself when the panel creates a chat.
    RECORDED.lock().unwrap().clear();
    let response = call(fixture.state.clone(), "POST", "/api/chats", Some(json!({}))).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = eventually(|| async { RECORDED.lock().unwrap().contains(&"chat.created") }).await;
    assert!(created, "the service emits chat.created");
}

// ------------------------------------------------------------ jobs

static TICKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A plugin whose only work is a tick every few milliseconds.
struct Ticker;

static TICKER: Manifest = Manifest {
    id: "ticker",
    name: "Ticker",
    description: "A plugin with a job that ticks every few milliseconds.",
    version: "0.1.0",
    abi: ABI,
    requires: &[],
    capabilities: &[Capability::Jobs],
};

#[icarus_plugin_api::async_trait]
impl Plugin for Ticker {
    fn manifest(&self) -> &'static Manifest {
        &TICKER
    }

    fn jobs(&self) -> Vec<icarus_plugin_api::Job> {
        vec![icarus_plugin_api::Job::new(
            "tick",
            Duration::from_millis(10),
            |_call: Call| async {
                TICKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
        )]
    }
}

#[sqlx::test(migrations = false)]
async fn a_job_runs_only_while_its_plugin_is_on(pool: sqlx::PgPool) {
    let fixture = Fixture::with_plugins(pool, vec![Box::new(Ticker)]).await;
    fixture.state.plugins.spawn_jobs();
    tokio::time::sleep(Duration::from_millis(120)).await;
    // The task exists but the plugin is off: a tick does nothing.
    assert_eq!(TICKS.load(std::sync::atomic::Ordering::SeqCst), 0);

    fixture.enable("ticker").await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        TICKS.load(std::sync::atomic::Ordering::SeqCst) > 0,
        "the job did not run after the plugin was switched on"
    );

    // The task outlives the test; switched off it idles instead of querying a closed database.
    fixture
        .state
        .plugins
        .set_enabled("ticker", false, None)
        .await
        .unwrap();
}
