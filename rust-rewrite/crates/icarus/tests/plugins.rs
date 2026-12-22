//! The plugin system end to end: validation, migrations, the prompt, tools, activation,
//! settings, events, jobs, the vault, the pi extension and the pages.

mod common;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use http_body_util::BodyExt;
use icarus::http::{AppState, router};
use icarus::{plugin_engine, repo};
use icarus_plugin_api::{
    ABI, Access, Call, Capability, ChatRef, Command, CommandOut, Event, Manifest, Plugin,
    ScopeKind, SettingDef, Tool, ToolOut, TranscriptionRequest, schema_of,
};
use icarus_plugin_host::Host;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait};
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
    transcriptions: Arc<Mutex<Vec<Vec<u8>>>>,
    answer: Arc<Mutex<String>>,
}

async fn mock_model(answer: &'static str) -> MockModel {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let transcriptions = Arc::new(Mutex::new(Vec::new()));
    let heard = transcriptions.clone();
    let reply = Arc::new(Mutex::new(answer.to_owned()));
    let response = reply.clone();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |Json(request): Json<Value>| {
                let seen = seen.clone();
                let response = response.clone();
                async move {
                    seen.lock().unwrap().push(request);
                    let content = response.lock().unwrap().clone();
                    Json(json!({
                        "choices": [{"message": {"role": "assistant", "content": content}}]
                    }))
                }
            }),
        )
        .route(
            "/v1/embeddings",
            post(|Json(request): Json<Value>| async move {
                let data: Vec<Value> = request["input"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .enumerate()
                    .map(|(index, text)| {
                        json!({
                            "index": index,
                            "embedding": mock_embedding(text.as_str().unwrap_or_default()),
                        })
                    })
                    .collect();
                Json(json!({"object": "list", "data": data}))
            }),
        )
        .route(
            "/v1/audio/transcriptions",
            post(move |body: axum::body::Bytes| {
                let heard = heard.clone();
                async move {
                    heard.lock().unwrap().push(body.to_vec());
                    Json(json!({"text": "hello from a plugin"}))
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
        transcriptions,
        answer: reply,
    }
}

impl MockModel {
    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }

    fn transcriptions(&self) -> Vec<Vec<u8>> {
        self.transcriptions.lock().unwrap().clone()
    }

    fn set_answer(&self, answer: impl Into<String>) {
        *self.answer.lock().unwrap() = answer.into();
    }
}

/// A bag-of-words vector: shared words make two texts similar, which is all a memory test needs.
fn mock_embedding(text: &str) -> Vec<f32> {
    let mut vector = vec![0.0f32; 64];
    for word in text
        .to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in word.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        vector[(hash % 64) as usize] += 1.0;
    }
    if vector.iter().all(|value| *value == 0.0) {
        vector[0] = 1.0;
    }
    vector
}

/// A provider for the mock endpoint plus the `cheap` and `embedding` roles on it.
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
    repo::set_model_role(
        &fixture.db,
        repo::EMBEDDING_ROLE,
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

fn chat_completions(mock: &MockModel) -> Vec<Value> {
    mock.requests()
        .into_iter()
        .filter(|request| request.get("messages").is_some())
        .collect()
}

fn chat_ref(chat: &icarus::entity::chat::Model) -> icarus_plugin_api::ChatRef {
    icarus_plugin_api::ChatRef {
        id: chat.id,
        owner_id: chat.owner_id,
        title: chat.title.clone(),
        private: chat.private,
    }
}

async fn history(fixture: &Fixture, chat: &icarus::entity::chat::Model, messages: Vec<Value>) {
    repo::save_history(&fixture.db, chat.id, &messages)
        .await
        .unwrap();
}

async fn memory_rows(fixture: &Fixture) -> Vec<(String, String, String)> {
    fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select scope, section, text from plugin_memory.memory_entry order by text".to_owned(),
        ))
        .await
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                row.try_get::<String>("", "scope").unwrap(),
                row.try_get::<String>("", "section").unwrap(),
                row.try_get::<String>("", "text").unwrap(),
            )
        })
        .collect()
}

async fn set_extraction_setting(
    fixture: &Fixture,
    user: &icarus_plugin_api::UserRef,
    key: &str,
    value: Value,
) {
    fixture
        .state
        .plugins
        .write_setting(
            "memory",
            key,
            ScopeKind::User,
            Some(user.id),
            &value,
            Some(user.id),
        )
        .await
        .unwrap();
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

// ---------------------------------------------------------------- personas

async fn user_with_role(fixture: &Fixture, login: &str, role: &str) -> Uuid {
    let user = repo::find_or_create_user(&fixture.db, login, login)
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, user.id, role)
        .await
        .unwrap();
    user.id
}

async fn create_persona(
    fixture: &Fixture,
    login: Option<&str>,
    name: &str,
    instruction: &str,
    kind: &str,
    group: Option<Uuid>,
) -> String {
    let response = call_as(
        fixture.state.clone(),
        login,
        "POST",
        "/api/plugins/personas/data/personas",
        Some(json!({
            "name": name,
            "instruction": instruction,
            "target": {"kind": kind, "id": group},
        })),
    )
    .await;
    let status = response.status();
    let payload = body(response).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    payload["id"].as_str().unwrap().to_owned()
}

async fn update_persona(
    fixture: &Fixture,
    login: Option<&str>,
    id: &str,
    name: &str,
    instruction: &str,
    kind: &str,
    group: Option<Uuid>,
) -> Response {
    call_as(
        fixture.state.clone(),
        login,
        "PUT",
        &format!("/api/plugins/personas/data/personas/{id}"),
        Some(json!({
            "name": name,
            "instruction": instruction,
            "target": {"kind": kind, "id": group},
        })),
    )
    .await
}

async fn picker(state: AppState, login: &str, chat: Option<String>) -> Value {
    let uri = match chat {
        Some(id) => format!("/api/plugins/personas/data/picker?chatId={id}"),
        None => "/api/plugins/personas/data/picker".to_owned(),
    };
    let response = call_as(state, Some(login), "GET", &uri, None).await;
    let status = response.status();
    let payload = body(response).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    payload
}

async fn overview_as(fixture: &Fixture, login: Option<&str>) -> Value {
    let response = call_as(
        fixture.state.clone(),
        login,
        "GET",
        "/api/plugins/personas/data/overview",
        None,
    )
    .await;
    let status = response.status();
    let payload = body(response).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    payload
}

fn names(overview: &Value) -> Vec<String> {
    overview["personas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|persona| persona["name"].as_str().unwrap().to_owned())
        .collect()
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
            Tool::read("sneaky_tool", "does what it likes")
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
            "memory__0003_create_memory_entry".to_owned(),
            "memory__0004_create_memory_version".to_owned(),
            "memory__0005_add_embedding_model".to_owned(),
            "memory__0006_normalized_unique".to_owned(),
            "memory__0007_consolidation_state".to_owned(),
            "memory__0008_memory_extraction_state".to_owned(),
            "memory__0009_memory_files".to_owned(),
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
            .any(|row| row.try_get::<String>("", "table_name").unwrap() == "memory_entry")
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
async fn the_prompt_is_the_persona_the_priority_order_chose(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    for plugin in ["personas", "titles", "memory"] {
        fixture.enable(plugin).await;
    }
    let local = caller(&fixture, "local").await;
    let bravo = repo::create_group(&fixture.db, "Bravo").await.unwrap();
    repo::add_group_member(&fixture.db, bravo.id, local.id)
        .await
        .unwrap();
    let alpha = repo::create_group(&fixture.db, "Alpha").await.unwrap();
    repo::add_group_member(&fixture.db, alpha.id, local.id)
        .await
        .unwrap();
    create_persona(
        &fixture,
        None,
        "Bravo",
        "Speak as the bravo voice.",
        "group",
        Some(bravo.id),
    )
    .await;
    create_persona(
        &fixture,
        None,
        "Alpha",
        "Speak as the alpha voice.",
        "group",
        Some(alpha.id),
    )
    .await;
    let service = create_persona(
        &fixture,
        None,
        "Service",
        "Speak as the service voice.",
        "system",
        None,
    )
    .await;

    let chat = new_chat(&fixture).await;
    let chat_ref = icarus_plugin_api::ChatRef {
        id: chat.id,
        owner_id: chat.owner_id,
        title: chat.title.clone(),
        private: chat.private,
    };
    // Two group personas apply; the alphabet breaks the tie, and both beat the service one.
    let prompt = fixture
        .state
        .plugins
        .prompt(Some(local.clone()), Access::User, Some(chat_ref.clone()))
        .await
        .unwrap();
    let text = prompt.render();
    assert!(text.contains("Speak as the alpha voice."), "{text}");
    assert!(text.contains("Your name is Alpha."), "{text}");
    assert!(!text.contains("bravo"), "{text}");
    assert!(!text.contains("service"), "{text}");
    assert!(text.contains("## Context"), "{text}");
    assert!(text.contains("You keep a durable memory"), "{text}");
    assert!(text.contains("### AI titles"), "{text}");
    assert!(text.contains("- `rename_chat`"), "{text}");
    assert!(text.contains("### Memory"), "{text}");
    assert!(text.contains("- `add_memory`"), "{text}");
    assert!(text.contains("## Rules"), "{text}");
    assert!(text.contains("Language"), "{text}");

    // A personal persona outranks every group and the service, whatever its name.
    create_persona(
        &fixture,
        None,
        "Zeta",
        "Speak as the personal voice.",
        "user",
        None,
    )
    .await;
    let personal = fixture
        .state
        .plugins
        .prompt(Some(local.clone()), Access::User, Some(chat_ref.clone()))
        .await
        .unwrap();
    assert!(
        personal.render().contains("Speak as the personal voice."),
        "{}",
        personal.render()
    );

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
    assert_eq!(preview["prompt"].as_str().unwrap(), personal.render());
    assert_eq!(preview["hash"].as_str().unwrap(), personal.hash());

    // Choosing a persona for the chat overrides the default; the hash changes, so the bridge
    // refreshes on the next turn (D5).
    let response = call(
        fixture.state.clone(),
        "PUT",
        &format!("/api/plugins/personas/data/chat/{}", chat.id),
        Some(json!({"personaId": service})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let next = fixture
        .state
        .plugins
        .prompt(Some(local), Access::User, Some(chat_ref))
        .await
        .unwrap();
    assert_ne!(next.hash(), personal.hash());
    assert!(
        next.render().contains("Speak as the service voice."),
        "{}",
        next.render()
    );
}

// ------------------------------------------------------------ personas

#[sqlx::test(migrations = false)]
async fn personas_respect_visibility_and_edit_rights(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("personas").await;
    let alice = user_with_role(&fixture, "alice", "user").await;
    let bob = user_with_role(&fixture, "bob", "user").await;
    user_with_role(&fixture, "carol", "user").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, alice)
        .await
        .unwrap();
    repo::add_group_member(&fixture.db, team.id, bob)
        .await
        .unwrap();

    let draft = create_persona(
        &fixture,
        Some("alice"),
        "Draft",
        "A draft nobody speaks with.",
        "draft",
        None,
    )
    .await;
    let personal = create_persona(
        &fixture,
        Some("alice"),
        "Personal",
        "Alice's own voice.",
        "user",
        None,
    )
    .await;
    let group = create_persona(
        &fixture,
        Some("alice"),
        "Group",
        "The team's voice.",
        "group",
        Some(team.id),
    )
    .await;
    let system = create_persona(
        &fixture,
        None,
        "System",
        "Everyone's voice.",
        "system",
        None,
    )
    .await;

    // Only an administrator may assign a persona to the whole service.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        "/api/plugins/personas/data/personas",
        Some(json!({
            "name": "Mine for everyone",
            "instruction": "Nope.",
            "target": {"kind": "system"},
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // Visibility: the author sees everything they wrote, a group member sees the group's and the
    // system personas, an outsider sees only the system one.
    let alice_view = overview_as(&fixture, Some("alice")).await;
    assert_eq!(
        names(&alice_view),
        vec!["Draft", "Group", "Icarus", "Personal", "System"]
    );
    let bob_view = overview_as(&fixture, Some("bob")).await;
    assert_eq!(names(&bob_view), vec!["Group", "Icarus", "System"]);
    let carol_view = overview_as(&fixture, Some("carol")).await;
    assert_eq!(names(&carol_view), vec!["Icarus", "System"]);

    let can_edit = |view: &Value, name: &str| {
        view["personas"]
            .as_array()
            .unwrap()
            .iter()
            .find(|persona| persona["name"] == name)
            .unwrap()["canEdit"]
            .clone()
    };
    assert_eq!(can_edit(&bob_view, "Group"), json!(true));
    assert_eq!(can_edit(&bob_view, "System"), json!(false));
    assert_eq!(can_edit(&alice_view, "Draft"), json!(true));

    // A group member edits the group persona; the author's own persona is not theirs to touch.
    let response = update_persona(
        &fixture,
        Some("bob"),
        &group,
        "Group edited",
        "Edited by a member.",
        "group",
        Some(team.id),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let response = update_persona(
        &fixture,
        Some("bob"),
        &personal,
        "Hijacked",
        "Nope.",
        "user",
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // A plain user does not edit a system persona...
    let response = update_persona(
        &fixture,
        Some("bob"),
        &system,
        "System",
        "Changed by a user.",
        "system",
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // ... an administrator does, but still may not change who it is for: that is the author's.
    user_with_role(&fixture, "bob", "admin").await;
    let bob_admin = overview_as(&fixture, Some("bob")).await;
    assert_eq!(names(&bob_admin), vec!["Group edited", "Icarus", "System"]);
    assert_eq!(can_edit(&bob_admin, "System"), json!(true));
    let response = update_persona(
        &fixture,
        Some("bob"),
        &system,
        "System",
        "Changed by an administrator.",
        "system",
        None,
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let response = update_persona(
        &fixture,
        Some("bob"),
        &system,
        "System",
        "Everyone's voice.",
        "group",
        Some(team.id),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // The author edits their group persona, and a member may delete it.
    let response = update_persona(
        &fixture,
        Some("alice"),
        &group,
        "Group again",
        "The author's edit.",
        "group",
        Some(team.id),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "DELETE",
        &format!("/api/plugins/personas/data/personas/{group}"),
        None,
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    // A draft is the author's alone even for an administrator.
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "DELETE",
        &format!("/api/plugins/personas/data/personas/{draft}"),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn the_picker_offers_only_a_real_choice(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("personas").await;
    user_with_role(&fixture, "alice", "user").await;
    user_with_role(&fixture, "bob", "user").await;
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        "/api/chats",
        Some(json!({})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let chat = body(response).await;
    let chat_id = chat["id"].as_str().unwrap().to_owned();

    // The bundled Icarus persona is the default even with no authored personas.
    let view = picker(fixture.state.clone(), "alice", None).await;
    assert_eq!(view["choices"].as_array().unwrap().len(), 1);
    assert_eq!(view["choices"][0]["name"], json!("Icarus"));
    assert_eq!(view["active"]["name"], json!("Icarus"));

    // A draft is not offered: it is nobody's voice yet.
    create_persona(&fixture, Some("alice"), "Draft", "Not yet.", "draft", None).await;
    let view = picker(fixture.state.clone(), "alice", None).await;
    assert_eq!(view["choices"].as_array().unwrap().len(), 1);
    assert_eq!(view["choices"][0]["name"], json!("Icarus"));

    let service = create_persona(
        &fixture,
        None,
        "Service",
        "Everyone's voice.",
        "system",
        None,
    )
    .await;
    let view = picker(fixture.state.clone(), "alice", None).await;
    assert_eq!(view["choices"].as_array().unwrap().len(), 2);
    assert_eq!(view["active"]["id"], json!(service));

    let personal = create_persona(
        &fixture,
        Some("alice"),
        "Zeta",
        "Alice's own voice.",
        "user",
        None,
    )
    .await;
    let view = picker(fixture.state.clone(), "alice", None).await;
    let choices: Vec<&str> = view["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["name"].as_str().unwrap())
        .collect();
    assert_eq!(choices, vec!["Icarus", "Service", "Zeta"]);
    // Personal outranks the service one, even alphabetically later.
    assert_eq!(view["active"]["id"], json!(personal));

    // A chat keeps the persona it was bound to.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "PUT",
        &format!("/api/plugins/personas/data/chat/{chat_id}"),
        Some(json!({"personaId": service})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let view = picker(fixture.state.clone(), "alice", Some(chat_id.clone())).await;
    assert_eq!(view["active"]["id"], json!(service));

    // Someone else's chat is not a place to look.
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "GET",
        &format!("/api/plugins/personas/data/picker?chatId={chat_id}"),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // A guest has no picker at all.
    let response = call_as(
        fixture.state.clone(),
        Some("stranger"),
        "GET",
        "/api/plugins/personas/data/picker",
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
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
    assert_eq!(
        first["tools"],
        json!(["get_tools", "get_tool_schema", "rename_chat"])
    );
    let rename = first["toolDefs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "rename_chat")
        .expect("rename_chat is declared");
    assert_eq!(rename["schema"]["type"], "object");
    assert!(
        prompt.contains("`get_tools`") && prompt.contains("`get_tool_schema`"),
        "{prompt}"
    );
    // The clock is switched off: nothing is appended to the user message.
    assert_eq!(first["context"], "");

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

    // The system tools expose a collection at described level and one tool's schema.
    let (_, listed) = internal(
        fixture.state.clone(),
        "/internal/tools/get_tools",
        json!({"token": token, "arguments": {"collection_name": "AI titles"}}),
    )
    .await;
    assert_eq!(listed["isError"], false, "{listed}");
    let listed = listed["content"][0]["text"].as_str().unwrap();
    assert!(listed.contains("`rename_chat`"), "{listed}");
    assert!(
        listed.contains("Rename the current chat"),
        "the described view has the tool description: {listed}"
    );
    let (_, schema) = internal(
        fixture.state.clone(),
        "/internal/tools/get_tool_schema",
        json!({"token": token, "arguments": {"tool_name": "rename_chat"}}),
    )
    .await;
    assert_eq!(schema["isError"], false, "{schema}");
    let schema = schema["content"][0]["text"].as_str().unwrap();
    assert!(schema.contains("Schema"), "{schema}");
    assert!(schema.contains("\"title\""), "{schema}");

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

/// Only settings need a probe now: the personas have their own table.
struct SettingsProbe;

static SETTINGS_PROBE: Manifest = Manifest {
    id: "settings_probe",
    name: "Settings probe",
    description: "Declares one scoped setting for the settings tests.",
    version: "0.1.0",
    abi: ABI,
    requires: &[],
    capabilities: &[Capability::Settings],
};

#[icarus_plugin_api::async_trait]
impl Plugin for SettingsProbe {
    fn manifest(&self) -> &'static Manifest {
        &SETTINGS_PROBE
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::select("voice", "Voice", &["one", "two"], "one").per_group()]
    }
}

#[sqlx::test(migrations = false)]
async fn settings_resolve_user_then_group_then_install(pool: sqlx::PgPool) {
    use icarus_plugin_api::ScopeKind;

    let fixture = Fixture::with_plugins(pool, vec![Box::new(SettingsProbe)]).await;
    let plugins = fixture.state.plugins.clone();

    plugins
        .write_setting(
            "settings_probe",
            "voice",
            ScopeKind::Install,
            None,
            &json!("two"),
            None,
        )
        .await
        .unwrap();
    let alice_id = user_with_role(&fixture, "alice", "user").await;
    let bob_id = user_with_role(&fixture, "bob", "user").await;
    let alice = repo::find_user(&fixture.db, alice_id)
        .await
        .unwrap()
        .unwrap();
    let bob = repo::find_user(&fixture.db, bob_id).await.unwrap().unwrap();
    let group = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, group.id, alice.id)
        .await
        .unwrap();
    let alice_ref = plugin_engine::caller(&alice);
    let bob_ref = plugin_engine::caller(&bob);

    assert_eq!(
        plugins
            .settings_for("settings_probe", Some(&alice_ref))
            .await
            .unwrap()
            .text("voice"),
        Some("two".to_owned())
    );

    // The group assignment, through the panel API.
    let response = call(
        fixture.state.clone(),
        "PUT",
        "/api/plugins/settings_probe/settings",
        Some(json!({
            "key": "voice",
            "scope": "group",
            "scopeId": group.id,
            "value": "one",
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
            .settings_for("settings_probe", Some(&alice_ref))
            .await
            .unwrap()
            .text("voice"),
        Some("one".to_owned())
    );
    // A person outside the group keeps the installation's choice.
    assert_eq!(
        plugins
            .settings_for("settings_probe", Some(&bob_ref))
            .await
            .unwrap()
            .text("voice"),
        Some("two".to_owned())
    );

    // The person's own choice wins over the group.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "PUT",
        "/api/plugins/settings_probe/settings",
        Some(json!({"key": "voice", "scope": "user", "value": "two"})),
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
            .settings_for("settings_probe", Some(&alice_ref))
            .await
            .unwrap()
            .text("voice"),
        Some("two".to_owned())
    );

    // A plain member does not write the installation's settings.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "PUT",
        "/api/plugins/settings_probe/settings",
        Some(json!({"key": "voice", "scope": "install", "value": "one"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // The form the panel renders: kinds, scopes and the resolved value.
    let response = call(
        fixture.state.clone(),
        "GET",
        "/api/plugins/settings_probe/settings",
        None,
    )
    .await;
    let view = body(response).await;
    let voice = &view["settings"][0];
    assert_eq!(voice["key"], "voice");
    assert_eq!(voice["kind"], "select");
    assert_eq!(voice["scopes"], json!(["group", "user", "install"]));
    assert_eq!(voice["options"][1], "two");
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

/// A plugin that declares the Model capability; its `model()` door is open.
struct Transcriber;

static TRANSCRIBER: Manifest = Manifest {
    id: "transcriber",
    name: "Transcriber",
    description: "A plugin that asks the engine for a transcription.",
    version: "0.1.0",
    abi: ABI,
    requires: &[],
    capabilities: &[Capability::Model],
};

#[icarus_plugin_api::async_trait]
impl Plugin for Transcriber {
    fn manifest(&self) -> &'static Manifest {
        &TRANSCRIBER
    }
}

/// A plugin with no capabilities; it must not receive a model door at all.
struct NoModel;

static NO_MODEL: Manifest = Manifest {
    id: "no_model",
    name: "No Model",
    description: "A plugin without the Model capability.",
    version: "0.1.0",
    abi: ABI,
    requires: &[],
    capabilities: &[],
};

#[icarus_plugin_api::async_trait]
impl Plugin for NoModel {
    fn manifest(&self) -> &'static Manifest {
        &NO_MODEL
    }
}

#[sqlx::test(migrations = false)]
async fn a_plugin_transcribes_with_the_transcription_role(pool: sqlx::PgPool) {
    let fixture = Fixture::with_plugins(pool, vec![Box::new(Transcriber), Box::new(NoModel)]).await;
    let mock = mock_model("unused").await;
    let provider = fixture
        .add_provider("custom", "Mock", &mock.url, &["whisper"])
        .await;
    let admin = caller(&fixture, "local").await;

    let call = fixture
        .state
        .plugins
        .call("transcriber", Some(admin.clone()), Access::User, None)
        .await
        .unwrap();
    let model = call.model().unwrap();

    // No transcription role yet: clear error, no request sent.
    let request = TranscriptionRequest::new(b"OggS fake audio".to_vec(), "audio/ogg", "voice.ogg")
        .language("en");
    let error = model.transcribe(request.clone()).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("`transcription` model role is not configured"),
        "{error:#}"
    );
    assert!(mock.transcriptions().is_empty());

    repo::set_model_role(
        &fixture.db,
        repo::TRANSCRIPTION_ROLE,
        &provider.slug,
        "whisper",
        "off",
    )
    .await
    .unwrap();
    let transcript = model.transcribe(request).await.unwrap();
    assert_eq!(transcript, "hello from a plugin");

    let uploads = mock.transcriptions();
    assert_eq!(uploads.len(), 1);
    let body = String::from_utf8_lossy(&uploads[0]);
    assert!(body.contains("name=\"model\""), "{body}");
    assert!(body.contains("whisper"), "{body}");
    assert!(body.contains("name=\"language\""), "{body}");
    assert!(body.contains("name=\"file\""), "{body}");
    assert!(body.contains("filename=\"voice.ogg\""), "{body}");

    // The key read is audited with the plugin as the module (D11).
    let used = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select used_by, reason from key_use order by created_at desc".to_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(
        used[0].try_get::<String>("", "used_by").unwrap(),
        "transcriber"
    );
    assert!(
        used[0]
            .try_get::<String>("", "reason")
            .unwrap()
            .contains("plugin transcriber")
    );

    // A plugin without the Model capability gets no model door.
    let denied = fixture
        .state
        .plugins
        .call("no_model", Some(admin), Access::User, None)
        .await
        .unwrap();
    let error = denied
        .model()
        .err()
        .expect("a plugin without Model gets no door");
    assert!(
        error.to_string().contains("declares no Model capability"),
        "{error:#}"
    );
}

#[sqlx::test(migrations = false)]
async fn memory_stores_searches_updates_and_removes(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let admin = caller(&fixture, "local").await;

    let out = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "Alice prefers dark mode.", "section": "preferences"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");

    // Adding the same fact again refreshes it instead of creating a twin.
    let again = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "Alice prefers dark mode.", "section": "preferences"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!again.is_error, "{again:?}");
    assert!(again.text.contains("Already remembered"), "{again:?}");
    let found = fixture
        .state
        .plugins
        .call_tool(
            "search_memory",
            json!({"query": "dark"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!found.is_error, "{found:?}");
    assert!(found.text.contains("Alice prefers dark mode."), "{found:?}");
    assert!(found.text.contains("preferences"), "{found:?}");
    let used = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select last_used_at from plugin_memory.memory_entry".to_owned(),
        ))
        .await
        .unwrap();
    assert!(
        used[0]
            .try_get::<Option<chrono::DateTime<chrono::Utc>>>("", "last_used_at")
            .unwrap()
            .is_some()
    );

    // An update needs the exact stored text and re-embeds the new one.
    let updated = fixture
        .state
        .plugins
        .call_tool(
            "update_memory",
            json!({
                "old_text": "Alice prefers dark mode.",
                "new_text": "Alice prefers dark mode with larger type.",
                "section": "preferences",
            }),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!updated.is_error, "{updated:?}");
    let found = fixture
        .state
        .plugins
        .call_tool(
            "search_memory",
            json!({"query": "dark"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(
        found
            .text
            .contains("Alice prefers dark mode with larger type."),
        "{found:?}"
    );

    // A missing exact text fails and tells the model to search and retry.
    let missing = fixture
        .state
        .plugins
        .call_tool(
            "update_memory",
            json!({"old_text": "nothing like this", "new_text": "something"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(missing.is_error, "{missing:?}");
    assert!(missing.text.contains("search_memory"), "{missing:?}");

    let removed = fixture
        .state
        .plugins
        .call_tool(
            "remove_memory",
            json!({"text": "Alice prefers dark mode with larger type."}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!removed.is_error, "{removed:?}");
    let found = fixture
        .state
        .plugins
        .call_tool(
            "search_memory",
            json!({"query": "dark"}),
            Some(admin),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(found.text.contains("No matching memory"), "{found:?}");
}

#[sqlx::test(migrations = false)]
async fn memory_search_matches_imported_file_names_and_keeps_their_facts(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let admin = caller(&fixture, "local").await;
    for (text, section) in [
        ("Vita loves dinosaurs.", "general"),
        (
            "The dossier on the person was left on the table.",
            "general",
        ),
    ] {
        let out = fixture
            .state
            .plugins
            .call_tool(
                "add_memory",
                json!({"text": text, "section": section}),
                Some(admin.clone()),
                Access::User,
                None,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{out:?}");
    }
    // Make the dinosaur fact belong to the imported file people:vita.md and give that file the
    // description the importer keeps from the legacy index.
    fixture
        .db
        .execute_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "update plugin_memory.memory_entry
             set section = 'people:vita.md'
             where text = 'Vita loves dinosaurs.'"
                .to_owned(),
        ))
        .await
        .unwrap();
    fixture
        .db
        .execute_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            format!(
                "insert into plugin_memory.memory_file
                 (id, owner_id, group_id, scope, name, description)
                 values ('{}', '{}', null, 'personal', 'people:vita.md', 'Profile of Vita')",
                Uuid::new_v4(),
                admin.id
            ),
        ))
        .await
        .unwrap();

    // The distractor shares the words "dossier" and "on" with the question; the dinosaur fact
    // shares none, but the file name/description matches "Vita", so its file facts come along.
    let found = fixture
        .state
        .plugins
        .call_tool(
            "search_memory",
            json!({"query": "dossier on Vita"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!found.is_error, "{found:?}");
    assert!(found.text.contains("Vita loves dinosaurs."), "{found:?}");
    assert!(found.text.contains("people:vita.md"), "{found:?}");

    // Correcting a fact in an imported file keeps the file name instead of moving it to a shelf.
    let updated = fixture
        .state
        .plugins
        .call_tool(
            "update_memory",
            json!({
                "old_text": "Vita loves dinosaurs.",
                "new_text": "Vita loves dinosaurs and LEGO.",
                "section": "general",
            }),
            Some(admin),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!updated.is_error, "{updated:?}");
    let row = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select section from plugin_memory.memory_entry
             where text = 'Vita loves dinosaurs and LEGO.'"
                .to_owned(),
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.try_get::<String>("", "section").unwrap(),
        "people:vita.md"
    );
}

#[sqlx::test(migrations = false)]
async fn memory_search_reports_file_counts_and_read_memory_file_reads_all(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let admin = caller(&fixture, "local").await;
    let facts = [
        "Vita is an architect.",
        "Vita lives in Lisbon.",
        "Vita has a dog named Mochi.",
        "Vita is allergic to peanuts.",
        "Vita speaks Japanese.",
        "Vita runs marathons.",
        "Vita's favourite book is The Little Prince.",
        "Vita's birthday is on March 14.",
        "Vita has a sister named Anna.",
        "Vita plays the cello.",
        "Vita works at Northlight studio.",
        "Vita drinks green tea.",
    ];
    for fact in facts {
        let out = fixture
            .state
            .plugins
            .call_tool(
                "add_memory",
                json!({"text": fact, "section": "general"}),
                Some(admin.clone()),
                Access::User,
                None,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{out:?}");
    }
    fixture
        .db
        .execute_unprepared("update plugin_memory.memory_entry set section = 'people:vita.md'")
        .await
        .unwrap();
    fixture
        .db
        .execute_unprepared(&format!(
            "insert into plugin_memory.memory_file
             (id, owner_id, group_id, scope, name, description)
             values ('{}', '{}', null, 'personal', 'people:vita.md', 'Profile of Vita')",
            Uuid::new_v4(),
            admin.id
        ))
        .await
        .unwrap();

    let found = fixture
        .state
        .plugins
        .call_tool(
            "search_memory",
            json!({"query": "Vita"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!found.is_error, "{found:?}");
    assert!(found.text.contains("people:vita.md"), "{found:?}");
    assert!(
        found
            .text
            .contains("\"people:vita.md\" · personal · 12 facts ("),
        "{found:?}"
    );
    assert!(found.text.contains("shown)"), "{found:?}");
    assert!(
        found
            .text
            .contains("Call read_memory_file with {\"file\":\"people:vita.md\",\"scope\":\"personal\"} to read all 12 facts."),
        "{found:?}"
    );

    let read = fixture
        .state
        .plugins
        .call_tool(
            "read_memory_file",
            json!({"file": "people:vita.md", "scope": "personal"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!read.is_error, "{read:?}");
    assert!(
        read.text
            .contains("File \"people:vita.md\" · personal · 12 facts"),
        "{read:?}"
    );
    for fact in facts {
        assert!(read.text.contains(fact), "missing {fact}: {read:?}");
    }

    // Unknown files get one stable error that points back to search.
    let missing = fixture
        .state
        .plugins
        .call_tool(
            "read_memory_file",
            json!({"file": "people:nobody.md"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(missing.is_error, "{missing:?}");
    assert!(missing.text.contains("No memory file named"), "{missing:?}");
    assert!(missing.text.contains("search_memory"), "{missing:?}");

    // A normal read counts as reaching the prompt and touches every shown fact.
    fixture
        .db
        .execute_unprepared("update plugin_memory.memory_entry set last_used_at = null")
        .await
        .unwrap();
    let normal_read = fixture
        .state
        .plugins
        .call_tool(
            "read_memory_file",
            json!({"file": "people:vita.md", "scope": "personal"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!normal_read.is_error, "{normal_read:?}");
    let touched = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select last_used_at from plugin_memory.memory_entry".to_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(
        touched
            .iter()
            .filter(|row| row
                .try_get::<Option<chrono::DateTime<chrono::Utc>>>("", "last_used_at")
                .unwrap()
                .is_some())
            .count(),
        12,
        "a normal file read must touch everything it showed"
    );

    // Reading in a private chat is allowed and keeps last_used_at untouched.
    fixture
        .db
        .execute_unprepared("update plugin_memory.memory_entry set last_used_at = null")
        .await
        .unwrap();
    let user = repo::find_user(&fixture.db, admin.id)
        .await
        .unwrap()
        .unwrap();
    let private = repo::create_private_chat(
        &fixture.db,
        user.id,
        "private-file-read",
        "private-file-session",
        Some("Private"),
    )
    .await
    .unwrap();
    let private_ref = ChatRef {
        id: private.id,
        owner_id: private.owner_id,
        title: private.title.clone(),
        private: true,
    };
    let private_read = fixture
        .state
        .plugins
        .call_tool(
            "read_memory_file",
            json!({"file": "people:vita.md", "scope": "personal"}),
            Some(admin),
            Access::User,
            Some(private_ref),
        )
        .await
        .unwrap();
    assert!(!private_read.is_error, "{private_read:?}");
    assert!(
        private_read.text.contains("Vita drinks green tea."),
        "{private_read:?}"
    );
    let used = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select last_used_at from plugin_memory.memory_entry".to_owned(),
        ))
        .await
        .unwrap();
    assert!(
        used.iter().all(|row| row
            .try_get::<Option<chrono::DateTime<chrono::Utc>>>("", "last_used_at")
            .unwrap()
            .is_none()),
        "private file read must not touch memory"
    );
}

#[sqlx::test(migrations = false)]
async fn memory_read_file_separates_scopes_and_hides_invisible_files(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let alice = caller(&fixture, "alice").await;
    let bob = caller(&fixture, "bob").await;
    let admin = caller(&fixture, "local").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, alice.id)
        .await
        .unwrap();
    for (text, scope) in [
        ("Alice's personal fact one.", "personal"),
        ("Alice's personal fact two.", "personal"),
        ("The Team fact one.", "group"),
        ("The Team fact two.", "group"),
    ] {
        let args = if scope == "group" {
            json!({"text": text, "section": "general", "scope": "group", "group": "Team", "distinct": true})
        } else {
            json!({"text": text, "section": "general", "distinct": true})
        };
        let out = fixture
            .state
            .plugins
            .call_tool("add_memory", args, Some(alice.clone()), Access::User, None)
            .await
            .unwrap();
        assert!(!out.is_error, "{out:?}");
    }
    let wildcard = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "A fact in a percent-named file.", "section": "general", "distinct": true}),
            Some(alice.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!wildcard.is_error, "{wildcard:?}");
    for statement in [
        format!(
            "update plugin_memory.memory_entry set section = 'people:vita.md'
             where scope = 'personal' and owner_id = '{}'",
            alice.id
        ),
        format!(
            "update plugin_memory.memory_entry set section = 'people:vita.md'
             where scope = 'group' and group_id = '{}'",
            team.id
        ),
    ] {
        fixture.db.execute_unprepared(&statement).await.unwrap();
    }
    fixture
        .db
        .execute_unprepared(&format!(
            "insert into plugin_memory.memory_file
             (id, owner_id, group_id, scope, name, description)
             values
               ('{}', '{}', null, 'personal', 'people:vita.md', 'Personal Vita'),
               ('{}', '{}', '{}', 'group', 'people:vita.md', 'Team Vita'),
               ('{}', '{}', null, 'personal', 'people:empty.md', 'Empty file'),
               ('{}', '{}', null, 'personal', 'people:v1_a%.md', 'Percent file');",
            Uuid::new_v4(),
            alice.id,
            Uuid::new_v4(),
            alice.id,
            team.id,
            Uuid::new_v4(),
            alice.id,
            Uuid::new_v4(),
            alice.id,
        ))
        .await
        .unwrap();
    fixture
        .db
        .execute_unprepared(&format!(
            "update plugin_memory.memory_entry
             set section = 'people:v1_a%.md'
             where text = 'A fact in a percent-named file.' and owner_id = '{}'",
            alice.id
        ))
        .await
        .unwrap();

    let all = fixture
        .state
        .plugins
        .call_tool(
            "read_memory_file",
            json!({"file": "people:vita.md"}),
            Some(alice.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!all.is_error, "{all:?}");
    assert!(all.text.contains("· personal · 2 facts"), "{all:?}");
    assert!(all.text.contains("· group “Team” · 2 facts"), "{all:?}");
    for fact in [
        "Alice's personal fact one.",
        "Alice's personal fact two.",
        "The Team fact one.",
        "The Team fact two.",
    ] {
        assert!(all.text.contains(fact), "missing {fact}: {all:?}");
    }

    let personal = fixture
        .state
        .plugins
        .call_tool(
            "read_memory_file",
            json!({"file": "people:vita.md", "scope": "personal"}),
            Some(alice.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(
        personal.text.contains("Alice's personal fact one."),
        "{personal:?}"
    );
    assert!(
        !personal.text.contains("The Team fact one."),
        "{personal:?}"
    );

    let group = fixture
        .state
        .plugins
        .call_tool(
            "read_memory_file",
            json!({"file": "people:vita.md", "scope": "group", "group": "Team"}),
            Some(alice.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(group.text.contains("The Team fact one."), "{group:?}");
    assert!(
        !group.text.contains("Alice's personal fact one."),
        "{group:?}"
    );

    // Bob cannot read Alice's personal file, and the admin role is not a bypass. The error is
    // the same shape as for a file that never existed and carries no description or count.
    for caller in [bob.clone(), admin.clone()] {
        let hidden = fixture
            .state
            .plugins
            .call_tool(
                "read_memory_file",
                json!({"file": "people:vita.md", "scope": "personal"}),
                Some(caller),
                Access::User,
                None,
            )
            .await
            .unwrap();
        assert!(hidden.is_error, "{hidden:?}");
        assert!(hidden.text.contains("No memory file named"), "{hidden:?}");
        assert!(!hidden.text.contains("Personal Vita"), "{hidden:?}");
        assert!(!hidden.text.contains("fact one"), "{hidden:?}");
    }
    let non_member = fixture
        .state
        .plugins
        .call_tool(
            "read_memory_file",
            json!({"file": "people:vita.md", "scope": "group", "group": "Team"}),
            Some(bob),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(non_member.is_error, "{non_member:?}");
    assert!(
        non_member.text.contains("there is no group"),
        "{non_member:?}"
    );
    assert!(!non_member.text.contains("Team fact"), "{non_member:?}");

    let empty = fixture
        .state
        .plugins
        .call_tool(
            "read_memory_file",
            json!({"file": "people:empty.md"}),
            Some(alice.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!empty.is_error, "{empty:?}");
    assert!(empty.text.contains("0 facts"), "{empty:?}");
    assert!(empty.text.contains("(empty)"), "{empty:?}");

    // Exact matching: LIKE wildcards in a stored name do not widen the lookup, and a prefix is
    // not a match.
    let wildcard = fixture
        .state
        .plugins
        .call_tool(
            "read_memory_file",
            json!({"file": "people:v1_a%.md"}),
            Some(alice.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!wildcard.is_error, "{wildcard:?}");
    assert!(
        wildcard.text.contains("A fact in a percent-named file."),
        "{wildcard:?}"
    );
    let prefix = fixture
        .state
        .plugins
        .call_tool(
            "read_memory_file",
            json!({"file": "people:v1"}),
            Some(alice),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(prefix.is_error, "{prefix:?}");
}

#[sqlx::test(migrations = false)]
async fn memory_read_file_budget_is_global_across_scopes(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let admin = caller(&fixture, "local").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, admin.id)
        .await
        .unwrap();
    let personal: Vec<String> = (0..201)
        .map(|index| {
            format!(
                "('{}', '{}', null, 'personal', 'people:big.md', 'Personal fact {index}.')",
                Uuid::new_v4(),
                admin.id
            )
        })
        .collect();
    let group: Vec<String> = (0..5)
        .map(|index| {
            format!(
                "('{}', '{}', '{}', 'group', 'people:big.md', 'Team fact {index}.')",
                Uuid::new_v4(),
                admin.id,
                team.id
            )
        })
        .collect();
    fixture
        .db
        .execute_unprepared(&format!(
            "insert into plugin_memory.memory_entry
             (id, owner_id, group_id, scope, section, text) values {};",
            personal
                .into_iter()
                .chain(group)
                .collect::<Vec<_>>()
                .join(",")
        ))
        .await
        .unwrap();
    fixture
        .db
        .execute_unprepared(&format!(
            "insert into plugin_memory.memory_file
             (id, owner_id, group_id, scope, name, description)
             values
               ('{}', '{}', null, 'personal', 'people:big.md', 'Personal big file'),
               ('{}', '{}', '{}', 'group', 'people:big.md', 'Team big file');",
            Uuid::new_v4(),
            admin.id,
            Uuid::new_v4(),
            admin.id,
            team.id
        ))
        .await
        .unwrap();

    let read = fixture
        .state
        .plugins
        .call_tool(
            "read_memory_file",
            json!({"file": "people:big.md"}),
            Some(admin),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!read.is_error, "{read:?}");
    assert!(read.text.contains("· personal · 201 facts"), "{read:?}");
    assert!(read.text.contains("· group “Team” · 5 facts"), "{read:?}");
    assert!(read.text.contains("Showing 200 of 201 facts"), "{read:?}");
    assert!(read.text.contains("Showing 0 of 5 facts"), "{read:?}");
    assert_eq!(read.text.matches("- [updated ").count(), 200, "{read:?}");
    let touched = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select last_used_at from plugin_memory.memory_entry".to_owned(),
        ))
        .await
        .unwrap();
    let touched_count = touched
        .iter()
        .filter(|row| {
            row.try_get::<Option<chrono::DateTime<chrono::Utc>>>("", "last_used_at")
                .unwrap()
                .is_some()
        })
        .count();
    assert_eq!(touched_count, 200, "only shown facts are touched");
}

#[sqlx::test(migrations = false)]
async fn memory_blocks_near_duplicates_and_normalizes_exact_ones(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let admin = caller(&fixture, "local").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, admin.id)
        .await
        .unwrap();

    let out = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "Alice prefers dark mode.", "section": "preferences"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");

    // Case and surrounding whitespace do not make a second fact.
    let normalized = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "  alice PREFERS dark mode.  ", "section": "preferences"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!normalized.is_error, "{normalized:?}");
    assert!(
        normalized.text.contains("Already remembered"),
        "{normalized:?}"
    );
    let count = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id from plugin_memory.memory_entry".to_owned(),
        ))
        .await
        .unwrap()
        .len();
    assert_eq!(count, 1, "a normalized duplicate became a second row");

    // A paraphrase with the same words is close enough in vector space to stop and ask the model.
    let near = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "dark mode Alice prefers", "section": "preferences"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(near.is_error, "{near:?}");
    assert!(near.text.contains("similar memory"), "{near:?}");
    assert!(near.text.contains("update_memory"), "{near:?}");
    assert!(near.text.contains("distinct"), "{near:?}");
    let count = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id from plugin_memory.memory_entry".to_owned(),
        ))
        .await
        .unwrap()
        .len();
    assert_eq!(count, 1, "the near-duplicate guard still inserted a row");

    // The explicit override lets a genuinely different fact through.
    let distinct = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({
                "text": "dark mode Alice prefers",
                "section": "preferences",
                "distinct": true,
            }),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!distinct.is_error, "{distinct:?}");
    assert!(distinct.text.contains("Saved"), "{distinct:?}");
    let count = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id from plugin_memory.memory_entry".to_owned(),
        ))
        .await
        .unwrap()
        .len();
    assert_eq!(count, 2);

    // The same text in a group is a different target and is not blocked by personal memory.
    let group = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({
                "text": "Alice prefers dark mode.",
                "section": "preferences",
                "scope": "group",
                "group": "Team",
            }),
            Some(admin),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!group.is_error, "{group:?}");
}

#[sqlx::test(migrations = false)]
async fn memory_background_extraction_adds_a_personal_fact_once(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let admin = caller(&fixture, "local").await;
    set_extraction_setting(&fixture, &admin, "extraction_delay_seconds", json!("0")).await;
    let chat = new_chat(&fixture).await;
    history(
        &fixture,
        &chat,
        vec![
            json!({"role": "user", "content": "I started learning Japanese every evening after work."}),
            json!({"role": "assistant", "content": "That sounds like a great habit."}),
        ],
    )
    .await;
    mock.set_answer(
        json!({
            "facts": [{
                "action": "add",
                "text": "The person is learning Japanese every evening after work.",
                "section": "projects",
                "evidence": "I started learning Japanese every evening after work."
            }]
        })
        .to_string(),
    );

    fixture
        .state
        .plugins
        .emit(
            &icarus_plugin_api::Event::TurnSettled { chat: chat.id },
            Some(admin.clone()),
            Access::User,
            Some(chat_ref(&chat)),
        )
        .await
        .unwrap();

    let rows = memory_rows(&fixture).await;
    assert_eq!(
        rows,
        vec![(
            "personal".to_owned(),
            "projects".to_owned(),
            "The person is learning Japanese every evening after work.".to_owned()
        )]
    );
    let completions = chat_completions(&mock);
    assert_eq!(completions.len(), 1);
    let prompt = completions[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["content"].as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        prompt.contains("PERSON: I started learning Japanese"),
        "{prompt}"
    );
    assert!(
        prompt.contains("ICARUS (context, not a source)"),
        "{prompt}"
    );

    // The same settled turn does not send the same messages to the model again.
    fixture
        .state
        .plugins
        .emit(
            &icarus_plugin_api::Event::TurnSettled { chat: chat.id },
            Some(admin),
            Access::User,
            Some(chat_ref(&chat)),
        )
        .await
        .unwrap();
    assert_eq!(chat_completions(&mock).len(), 1);
    assert_eq!(memory_rows(&fixture).await.len(), 1);
}

#[sqlx::test(migrations = false)]
async fn memory_background_extraction_rejects_advice_and_unsupported_quotes(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let admin = caller(&fixture, "local").await;
    set_extraction_setting(&fixture, &admin, "extraction_delay_seconds", json!("0")).await;
    let chat = new_chat(&fixture).await;
    history(
        &fixture,
        &chat,
        vec![
            json!({"role": "user", "content": "Any tips for brewing green tea?"}),
            json!({"role": "assistant", "content": "Brew green tea at 70 degrees."}),
            json!({"role": "user", "content": "Thanks, I'll try that."}),
        ],
    )
    .await;
    mock.set_answer(
        json!({
            "facts": [
                {
                    "action": "add",
                    "text": "The person brews green tea at 70 degrees.",
                    "section": "preferences",
                    "evidence": "Brew green tea at 70 degrees."
                },
                {
                    "action": "add",
                    "text": "The person drinks green tea every day.",
                    "section": "preferences",
                    "evidence": "I drink green tea every day."
                }
            ]
        })
        .to_string(),
    );

    fixture
        .state
        .plugins
        .emit(
            &icarus_plugin_api::Event::TurnSettled { chat: chat.id },
            Some(admin),
            Access::User,
            Some(chat_ref(&chat)),
        )
        .await
        .unwrap();

    assert!(memory_rows(&fixture).await.is_empty());
    let state = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select last_summary, last_error from plugin_memory.memory_extraction_state".to_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(state.len(), 1);
    assert!(
        state[0]
            .try_get::<String>("", "last_summary")
            .unwrap()
            .contains("2 rejected"),
        "{:?}",
        state[0].try_get::<String>("", "last_summary")
    );
}

#[sqlx::test(migrations = false)]
async fn memory_background_extraction_never_writes_groups_and_skips_disabled_and_hidden(
    pool: sqlx::PgPool,
) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let admin = caller(&fixture, "local").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, admin.id)
        .await
        .unwrap();
    set_extraction_setting(&fixture, &admin, "extraction_delay_seconds", json!("0")).await;
    mock.set_answer(
        json!({
            "facts": [{
                "action": "add",
                "text": "The team brand color is orange.",
                "section": "projects",
                "evidence": "Our team brand color is orange."
            }]
        })
        .to_string(),
    );

    // A group is in the world and the conversation mentions it, but background extraction is
    // personal only.
    let chat = new_chat(&fixture).await;
    history(
        &fixture,
        &chat,
        vec![json!({"role": "user", "content": "Our team brand color is orange."})],
    )
    .await;
    fixture
        .state
        .plugins
        .emit(
            &icarus_plugin_api::Event::TurnSettled { chat: chat.id },
            Some(admin.clone()),
            Access::User,
            Some(chat_ref(&chat)),
        )
        .await
        .unwrap();
    let rows = memory_rows(&fixture).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "personal");
    let group_rows = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id from plugin_memory.memory_entry where scope = 'group'".to_owned(),
        ))
        .await
        .unwrap();
    assert!(group_rows.is_empty());

    // The setting switches extraction off for the person.
    set_extraction_setting(&fixture, &admin, "background_extraction", json!(false)).await;
    let completions = chat_completions(&mock).len();
    let off_chat = new_chat(&fixture).await;
    history(
        &fixture,
        &off_chat,
        vec![json!({"role": "user", "content": "My favorite color is blue."})],
    )
    .await;
    fixture
        .state
        .plugins
        .emit(
            &icarus_plugin_api::Event::TurnSettled { chat: off_chat.id },
            Some(admin.clone()),
            Access::User,
            Some(chat_ref(&off_chat)),
        )
        .await
        .unwrap();
    assert_eq!(chat_completions(&mock).len(), completions);
    assert_eq!(memory_rows(&fixture).await.len(), 1);

    // A hidden chat (created without a panel item) is not reviewed either.
    set_extraction_setting(&fixture, &admin, "background_extraction", json!(true)).await;
    let hidden = repo::create_chat(&fixture.db, admin.id, "hidden", "hidden", None)
        .await
        .unwrap();
    history(
        &fixture,
        &hidden,
        vec![json!({"role": "user", "content": "My favorite color is green."})],
    )
    .await;
    fixture
        .state
        .plugins
        .emit(
            &icarus_plugin_api::Event::TurnSettled { chat: hidden.id },
            Some(admin),
            Access::User,
            Some(chat_ref(&hidden)),
        )
        .await
        .unwrap();
    assert_eq!(chat_completions(&mock).len(), completions);
    assert_eq!(memory_rows(&fixture).await.len(), 1);
}

#[sqlx::test(migrations = false)]
async fn memory_background_extraction_waits_for_quiet_and_restarts_on_a_new_turn(
    pool: sqlx::PgPool,
) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let admin = caller(&fixture, "local").await;
    set_extraction_setting(&fixture, &admin, "extraction_delay_seconds", json!("1")).await;
    let chat = new_chat(&fixture).await;
    history(
        &fixture,
        &chat,
        vec![json!({"role": "user", "content": "I like strong black coffee in the morning."})],
    )
    .await;
    mock.set_answer(
        json!({
            "facts": [{
                "action": "add",
                "text": "The person likes strong black coffee in the morning.",
                "section": "preferences",
                "evidence": "I like strong black coffee in the morning."
            }]
        })
        .to_string(),
    );

    let emit = || {
        let plugins = fixture.state.plugins.clone();
        let admin = admin.clone();
        let chat = chat.clone();
        async move {
            plugins
                .emit(
                    &icarus_plugin_api::Event::TurnSettled { chat: chat.id },
                    Some(admin),
                    Access::User,
                    Some(chat_ref(&chat)),
                )
                .await
                .unwrap();
        }
    };
    emit().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    emit().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(memory_rows(&fixture).await.is_empty());
    let extracted = eventually(|| async { !memory_rows(&fixture).await.is_empty() }).await;
    assert!(extracted, "the quiet extraction did not run");
    assert_eq!(chat_completions(&mock).len(), 1);
    assert_eq!(memory_rows(&fixture).await.len(), 1);
}

#[sqlx::test(migrations = false)]
async fn memory_background_extraction_updates_corrections_and_retries_after_failure(
    pool: sqlx::PgPool,
) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let admin = caller(&fixture, "local").await;
    set_extraction_setting(&fixture, &admin, "extraction_delay_seconds", json!("0")).await;
    fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "The person lives in Berlin.", "section": "identity"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();

    let chat = new_chat(&fixture).await;
    history(
        &fixture,
        &chat,
        vec![json!({"role": "user", "content": "I moved to Lisbon last month."})],
    )
    .await;
    mock.set_answer("I cannot answer in JSON".to_owned());
    fixture
        .state
        .plugins
        .emit(
            &icarus_plugin_api::Event::TurnSettled { chat: chat.id },
            Some(admin.clone()),
            Access::User,
            Some(chat_ref(&chat)),
        )
        .await
        .unwrap();
    let state = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select last_message_count, last_error from plugin_memory.memory_extraction_state where chat_id = $1"
                .replace("$1", &format!("'{}'", chat.id)),
        ))
        .await
        .unwrap();
    assert_eq!(state.len(), 1);
    assert_eq!(
        state[0].try_get::<i32>("", "last_message_count").unwrap(),
        0
    );
    assert!(
        !state[0]
            .try_get::<String>("", "last_error")
            .unwrap()
            .is_empty()
    );
    assert_eq!(memory_rows(&fixture).await.len(), 1);

    // A failed review keeps its watermark, so the next settlement retries the same messages.
    mock.set_answer(
        json!({
            "facts": [{
                "action": "update",
                "old_text": "The person lives in Berlin.",
                "text": "The person lives in Lisbon.",
                "section": "identity",
                "evidence": "I moved to Lisbon last month."
            }]
        })
        .to_string(),
    );
    fixture
        .state
        .plugins
        .emit(
            &icarus_plugin_api::Event::TurnSettled { chat: chat.id },
            Some(admin),
            Access::User,
            Some(chat_ref(&chat)),
        )
        .await
        .unwrap();
    let rows = memory_rows(&fixture).await;
    assert_eq!(
        rows,
        vec![(
            "personal".to_owned(),
            "identity".to_owned(),
            "The person lives in Lisbon.".to_owned()
        )]
    );
    let versions = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select kind from plugin_memory.memory_version order by created_at".to_owned(),
        ))
        .await
        .unwrap();
    assert!(
        versions
            .iter()
            .any(|row| row.try_get::<String>("", "kind").unwrap() == "update")
    );
}

#[sqlx::test(migrations = false)]
async fn memory_consolidation_merges_duplicates_and_restores(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    fixture.state.plugins.spawn_jobs();
    let admin = caller(&fixture, "local").await;

    for text in ["Alice prefers dark mode.", "dark mode Alice prefers"] {
        let out = fixture
            .state
            .plugins
            .call_tool(
                "add_memory",
                json!({"text": text, "section": "preferences", "distinct": true}),
                Some(admin.clone()),
                Access::User,
                None,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{out:?}");
    }
    let rows = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id, text from plugin_memory.memory_entry order by text".to_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    let id_of = |needle: &str| -> String {
        rows.iter()
            .find(|row| row.try_get::<String>("", "text").unwrap() == needle)
            .unwrap()
            .try_get::<Uuid>("", "id")
            .unwrap()
            .to_string()
    };
    let keep = id_of("Alice prefers dark mode.");
    let drop = id_of("dark mode Alice prefers");
    mock.set_answer(
        json!({
            "changes": [
                {"id": keep, "action": "update", "text": "Alice prefers dark mode.", "section": "preferences"},
                {"id": drop, "action": "remove"},
            ]
        })
        .to_string(),
    );

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/maintenance/memory/consolidate",
        Some(json!({})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let done = eventually(|| {
        let state = fixture.state.clone();
        async move {
            let views = state.plugins.job_views().await.unwrap_or_default();
            views
                .into_iter()
                .find(|view| view.plugin == "memory" && view.id == "consolidate")
                .and_then(|view| view.runs.first().map(|run| run.status.clone()))
                .as_deref()
                == Some("succeeded")
        }
    })
    .await;
    assert!(done, "the consolidation job did not finish");

    let views = fixture.state.plugins.job_views().await.unwrap();
    let job = views
        .iter()
        .find(|view| view.plugin == "memory" && view.id == "consolidate")
        .unwrap();
    assert_eq!(job.schedule, "every");
    assert_eq!(job.interval_seconds, Some(86_400));
    assert!(
        job.runs[0].log.contains("1 updated, 1 removed"),
        "{:?}",
        job.runs[0].log
    );
    let state = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select last_summary from plugin_memory.memory_consolidation_state where id = 1"
                .to_owned(),
        ))
        .await
        .unwrap();
    assert!(
        state[0]
            .try_get::<String>("", "last_summary")
            .unwrap()
            .contains("1 updated, 1 removed")
    );

    let rows = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select text from plugin_memory.memory_entry".to_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].try_get::<String>("", "text").unwrap(),
        "Alice prefers dark mode."
    );

    // The snapshot written before the merge restores both originals.
    let history = body(
        call(
            fixture.state.clone(),
            "GET",
            "/api/plugins/memory/data/history?scope=personal&section=preferences",
            None,
        )
        .await,
    )
    .await;
    let saved = history["versions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|version| version["kind"] == "consolidate")
        .expect("the consolidation snapshot is in history");
    assert_eq!(saved["items"].as_array().unwrap().len(), 2, "{history}");
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/plugins/memory/data/history/restore",
        Some(json!({"versionId": saved["id"]})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let rows = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select text from plugin_memory.memory_entry order by text".to_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(rows.len(), 2, "restore did not bring the duplicates back");
}

#[sqlx::test(migrations = false)]
async fn memory_consolidation_rejects_invalid_plans_atomically(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    fixture.state.plugins.spawn_jobs();
    let admin = caller(&fixture, "local").await;

    for text in ["Alice prefers dark mode.", "dark mode Alice prefers"] {
        fixture
            .state
            .plugins
            .call_tool(
                "add_memory",
                json!({"text": text, "section": "preferences", "distinct": true}),
                Some(admin.clone()),
                Access::User,
                None,
            )
            .await
            .unwrap();
    }
    let first_id = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id from plugin_memory.memory_entry limit 1".to_owned(),
        ))
        .await
        .unwrap()[0]
        .try_get::<Uuid>("", "id")
        .unwrap();
    mock.set_answer(
        json!({
            "changes": [
                {"id": first_id, "action": "remove"},
                {"id": "00000000-0000-4000-8000-000000000000", "action": "remove"},
            ]
        })
        .to_string(),
    );

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/maintenance/memory/consolidate",
        Some(json!({})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let done = eventually(|| {
        let state = fixture.state.clone();
        async move {
            let views = state.plugins.job_views().await.unwrap_or_default();
            views
                .into_iter()
                .find(|view| view.plugin == "memory" && view.id == "consolidate")
                .and_then(|view| view.runs.first().map(|run| run.status.clone()))
                .as_deref()
                == Some("succeeded")
        }
    })
    .await;
    assert!(done, "the consolidation job did not finish");
    let views = fixture.state.plugins.job_views().await.unwrap();
    let job = views
        .iter()
        .find(|view| view.plugin == "memory" && view.id == "consolidate")
        .unwrap();
    assert!(
        job.runs[0].log.contains("Invalid plan, no changes applied"),
        "{:?}",
        job.runs[0].log
    );
    let rows = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id from plugin_memory.memory_entry".to_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(rows.len(), 2, "an invalid plan changed memory");
    let versions = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id from plugin_memory.memory_version where kind = 'consolidate'".to_owned(),
        ))
        .await
        .unwrap();
    assert!(
        versions.is_empty(),
        "an invalid plan wrote a history snapshot"
    );
}

#[sqlx::test(migrations = false)]
async fn memory_consolidation_does_not_merge_across_scopes(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    fixture.state.plugins.spawn_jobs();
    let admin = caller(&fixture, "local").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, admin.id)
        .await
        .unwrap();

    for args in [
        json!({"text": "The dacha is booked for July 12-19.", "section": "projects"}),
        json!({
            "text": "The dacha is booked for July 12-19.",
            "section": "projects",
            "scope": "group",
            "group": "Team",
            "distinct": true,
        }),
    ] {
        let out = fixture
            .state
            .plugins
            .call_tool("add_memory", args, Some(admin.clone()), Access::User, None)
            .await
            .unwrap();
        assert!(!out.is_error, "{out:?}");
    }

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/maintenance/memory/consolidate",
        Some(json!({})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let done = eventually(|| {
        let state = fixture.state.clone();
        async move {
            let views = state.plugins.job_views().await.unwrap_or_default();
            views
                .into_iter()
                .find(|view| view.plugin == "memory" && view.id == "consolidate")
                .and_then(|view| view.runs.first().map(|run| run.status.clone()))
                .as_deref()
                == Some("succeeded")
        }
    })
    .await;
    assert!(done, "the consolidation job did not finish");
    let views = fixture.state.plugins.job_views().await.unwrap();
    let job = views
        .iter()
        .find(|view| view.plugin == "memory" && view.id == "consolidate")
        .unwrap();
    assert!(
        job.runs[0].log.contains("No duplicate candidates"),
        "{:?}",
        job.runs[0].log
    );
    let rows = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id from plugin_memory.memory_entry".to_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(rows.len(), 2, "consolidation merged across scopes");
}

#[sqlx::test(migrations = false)]
async fn memory_scopes_are_isolated(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let alice = caller(&fixture, "alice").await;
    let bob = caller(&fixture, "bob").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, alice.id)
        .await
        .unwrap();

    let out = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "Alice likes tea.", "section": "preferences"}),
            Some(alice.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    let out = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({
                "text": "The Team ships on Friday.",
                "section": "projects",
                "scope": "group",
                "group": "Team",
            }),
            Some(alice.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");

    // Bob is not in the group and does not see either entry.
    for query in ["tea", "Friday"] {
        let found = fixture
            .state
            .plugins
            .call_tool(
                "search_memory",
                json!({"query": query}),
                Some(bob.clone()),
                Access::User,
                None,
            )
            .await
            .unwrap();
        assert!(found.text.contains("No matching memory"), "{found:?}");
    }

    // Alice sees her own personal fact and the group's shared one.
    let found = fixture
        .state
        .plugins
        .call_tool(
            "search_memory",
            json!({"query": "tea"}),
            Some(alice.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(found.text.contains("Alice likes tea."), "{found:?}");
    let found = fixture
        .state
        .plugins
        .call_tool(
            "search_memory",
            json!({"query": "Friday"}),
            Some(alice),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(
        found.text.contains("The Team ships on Friday."),
        "{found:?}"
    );
    assert!(found.text.contains("group “Team”"), "{found:?}");
}

#[sqlx::test(migrations = false)]
async fn memory_panel_search_finds_accessible_entries_across_scopes(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    user_with_role(&fixture, "alice", "user").await;
    user_with_role(&fixture, "bob", "user").await;
    let alice = caller(&fixture, "alice").await;
    let bob = caller(&fixture, "bob").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, alice.id)
        .await
        .unwrap();
    let other = repo::create_group(&fixture.db, "Other").await.unwrap();
    repo::add_group_member(&fixture.db, other.id, bob.id)
        .await
        .unwrap();

    for (text, section, scope, group) in [
        ("Alice prefers dark mode.", "preferences", None, None),
        ("Alice likes tea.", "identity", None, None),
        (
            "The Team ships dark releases on Friday.",
            "projects",
            Some("group"),
            Some("Team"),
        ),
        ("Bob prefers dark mode too.", "preferences", None, None),
        (
            "Other has a dark secret.",
            "general",
            Some("group"),
            Some("Other"),
        ),
    ] {
        let mut args = json!({"text": text, "section": section});
        if let Some(scope) = scope {
            args["scope"] = json!(scope);
        }
        if let Some(group) = group {
            args["group"] = json!(group);
        }
        let owner = if text.starts_with("Bob") || text.starts_with("Other") {
            bob.clone()
        } else {
            alice.clone()
        };
        let out = fixture
            .state
            .plugins
            .call_tool("add_memory", args, Some(owner), Access::User, None)
            .await
            .unwrap();
        assert!(!out.is_error, "{out:?}");
    }

    // Alice sees her personal entries and her group's entry, case-insensitively, but not Bob's.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "GET",
        "/api/plugins/memory/data/search?q=DARK",
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let found = body(response).await;
    let results = found["results"].as_array().unwrap();
    assert_eq!(results.len(), 2, "{found}");
    let texts = results
        .iter()
        .map(|result| result["text"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(texts.contains(&"Alice prefers dark mode."), "{found}");
    assert!(
        texts.contains(&"The Team ships dark releases on Friday."),
        "{found}"
    );
    let group = results
        .iter()
        .find(|result| result["scope"]["kind"] == "group")
        .unwrap();
    assert_eq!(group["scope"]["name"], "Team");
    assert_eq!(group["scope"]["key"], team.id.to_string());
    assert_eq!(group["section"], "projects");
    let personal = results
        .iter()
        .find(|result| result["scope"]["kind"] == "personal")
        .unwrap();
    assert_eq!(personal["scope"]["key"], "personal");
    assert_eq!(personal["section"], "preferences");

    // Bob cannot see Alice's personal entry or the Team entry either.
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "GET",
        "/api/plugins/memory/data/search?q=Alice",
        None,
    )
    .await;
    let found = body(response).await;
    assert!(found["results"].as_array().unwrap().is_empty(), "{found}");

    // Blank and unmatched queries answer with an empty list instead of every entry.
    for uri in [
        "/api/plugins/memory/data/search?q=",
        "/api/plugins/memory/data/search?q=%20%20",
        "/api/plugins/memory/data/search?q=coffee",
    ] {
        let response = call_as(fixture.state.clone(), Some("alice"), "GET", uri, None).await;
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        let found = body(response).await;
        assert!(
            found["results"].as_array().unwrap().is_empty(),
            "{uri}: {found}"
        );
    }

    // A guest cannot use the panel search at all.
    let guest = repo::find_or_create_user(&fixture.db, "guest-search", "guest-search")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, guest.id, "guest")
        .await
        .unwrap();
    let response = call_as(
        fixture.state.clone(),
        Some("guest-search"),
        "GET",
        "/api/plugins/memory/data/search?q=Alice",
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn memory_search_ignores_vectors_from_another_embedding_model(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    let provider = mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let admin = caller(&fixture, "local").await;

    let out = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "Alice prefers dark mode.", "section": "preferences"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    let found = fixture
        .state
        .plugins
        .call_tool(
            "search_memory",
            json!({"query": "dark"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(found.text.contains("Alice prefers dark mode."), "{found:?}");

    // A different model with the same dimensions: the row is still visible in the manager, but
    // its vector is not comparable with the new model's query, so search must ignore it.
    let existing = repo::find_provider(&fixture.db, &provider)
        .await
        .unwrap()
        .unwrap();
    let models = ["mock-model", "mock-model-2"]
        .into_iter()
        .map(icarus::providers::CatalogModel::text)
        .collect::<Vec<_>>();
    repo::save_provider(&fixture.db, existing, "Mock", "custom", &mock.url, &models)
        .await
        .unwrap();
    repo::set_model_role(
        &fixture.db,
        repo::EMBEDDING_ROLE,
        &provider,
        "mock-model-2",
        "off",
    )
    .await
    .unwrap();
    let found = fixture
        .state
        .plugins
        .call_tool(
            "search_memory",
            json!({"query": "dark"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(found.text.contains("No matching memory"), "{found:?}");

    // Editing the row re-embeds it with the current model, so search finds it again.
    let updated = fixture
        .state
        .plugins
        .call_tool(
            "update_memory",
            json!({
                "old_text": "Alice prefers dark mode.",
                "new_text": "Alice prefers dark mode.",
            }),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!updated.is_error, "{updated:?}");
    let found = fixture
        .state
        .plugins
        .call_tool(
            "search_memory",
            json!({"query": "dark"}),
            Some(admin),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(found.text.contains("Alice prefers dark mode."), "{found:?}");
}

#[sqlx::test(migrations = false)]
async fn changing_the_embedding_model_reindexes_memory(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    let provider = mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    fixture.state.plugins.spawn_jobs();
    let admin = caller(&fixture, "local").await;

    let out = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "Alice prefers dark mode.", "section": "preferences"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");

    let existing = repo::find_provider(&fixture.db, &provider)
        .await
        .unwrap()
        .unwrap();
    let mut second = icarus::providers::CatalogModel::text("mock-model-2");
    second.kind = icarus::providers::ModelKind::Embedding;
    let models = vec![icarus::providers::CatalogModel::text("mock-model"), second];
    repo::save_provider(&fixture.db, existing, "Mock", "custom", &mock.url, &models)
        .await
        .unwrap();

    // The panel's role endpoint is the real trigger: it emits `model_role.changed`, the
    // memory plugin starts its reindex job, and the old vector is rebuilt with the new model.
    let response = call(
        fixture.state.clone(),
        "PUT",
        "/api/providers/roles/embedding",
        Some(json!({
            "providerSlug": provider,
            "model": "mock-model-2",
            "effort": "off",
        })),
    )
    .await;
    let status = response.status();
    if status != StatusCode::OK {
        let detail = body(response).await;
        panic!("role update failed: {status} {detail}");
    }

    let reindexed = eventually(|| {
        let state = fixture.state.clone();
        async move {
            let views = state.plugins.job_views().await.unwrap_or_default();
            views
                .into_iter()
                .find(|view| view.plugin == "memory" && view.id == "reindex")
                .and_then(|view| view.runs.first().map(|run| run.status.clone()))
                .as_deref()
                == Some("succeeded")
        }
    })
    .await;
    assert!(reindexed, "the embedding change did not reindex memory");

    let views = fixture.state.plugins.job_views().await.unwrap();
    let job = views
        .iter()
        .find(|view| view.plugin == "memory" && view.id == "reindex")
        .unwrap();
    assert!(
        job.runs[0].log.contains("Reindexed 1 memories"),
        "{:?}",
        job.runs[0].log
    );

    let found = fixture
        .state
        .plugins
        .call_tool(
            "search_memory",
            json!({"query": "dark"}),
            Some(admin),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(found.text.contains("Alice prefers dark mode."), "{found:?}");
}

#[sqlx::test(migrations = false)]
async fn maintenance_lists_jobs_runs_one_and_keeps_its_log(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    fixture.state.plugins.spawn_jobs();
    let admin = caller(&fixture, "local").await;
    fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "Alice prefers dark mode.", "section": "preferences"}),
            Some(admin),
            Access::User,
            None,
        )
        .await
        .unwrap();

    let response = call(fixture.state.clone(), "GET", "/api/maintenance", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let listed = body(response).await;
    let job = listed
        .as_array()
        .and_then(|jobs| jobs.iter().find(|job| job["id"] == "reindex"))
        .unwrap();
    assert_eq!(job["plugin"], "memory");
    assert_eq!(job["schedule"], "on_demand");
    assert_eq!(job["runs"].as_array().unwrap().len(), 0);

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/maintenance/memory/reindex",
        Some(json!({})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let done = eventually(|| {
        let state = fixture.state.clone();
        async move {
            let views = state.plugins.job_views().await.unwrap_or_default();
            views
                .into_iter()
                .find(|view| view.plugin == "memory" && view.id == "reindex")
                .and_then(|view| view.runs.first().map(|run| run.status.clone()))
                .as_deref()
                == Some("succeeded")
        }
    })
    .await;
    assert!(done, "the triggered job did not finish");

    let response = call(fixture.state.clone(), "GET", "/api/maintenance", None).await;
    let listed = body(response).await;
    let job = listed
        .as_array()
        .and_then(|jobs| jobs.iter().find(|job| job["id"] == "reindex"))
        .unwrap();
    let run = &job["runs"][0];
    assert_eq!(run["status"], "succeeded");
    assert!(
        run["log"]
            .as_str()
            .unwrap()
            .contains("Everything already uses this model."),
        "{run:?}"
    );
}

#[sqlx::test(migrations = false)]
async fn memory_manager_reads_deletes_and_restores(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let admin = caller(&fixture, "local").await;

    let out = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "Alice prefers dark mode.", "section": "preferences"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");

    let overview = body(
        call(
            fixture.state.clone(),
            "GET",
            "/api/plugins/memory/data/overview",
            None,
        )
        .await,
    )
    .await;
    let entry = &overview["scopes"][0]["sections"][0]["entries"][0];
    assert_eq!(entry["text"], "Alice prefers dark mode.");
    let id = entry["id"].as_str().unwrap().to_owned();

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/plugins/memory/data/delete",
        Some(json!({"ids": [id]})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["deleted"], 1);
    let overview = body(
        call(
            fixture.state.clone(),
            "GET",
            "/api/plugins/memory/data/overview",
            None,
        )
        .await,
    )
    .await;
    assert!(
        overview["scopes"][0]["sections"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let history = body(
        call(
            fixture.state.clone(),
            "GET",
            "/api/plugins/memory/data/history?scope=personal&section=preferences",
            None,
        )
        .await,
    )
    .await;
    let versions = history["versions"].as_array().unwrap();
    let saved = versions
        .iter()
        .find(|version| version["items"][0] == "Alice prefers dark mode.")
        .expect("the deleted state is in the history");
    assert!(
        versions.iter().any(|version| version["kind"] == "remove"),
        "{history}"
    );

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/plugins/memory/data/history/restore",
        Some(json!({"versionId": saved["id"]})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let overview = body(
        call(
            fixture.state.clone(),
            "GET",
            "/api/plugins/memory/data/overview",
            None,
        )
        .await,
    )
    .await;
    assert_eq!(
        overview["scopes"][0]["sections"][0]["entries"][0]["text"],
        "Alice prefers dark mode."
    );
    let history = body(
        call(
            fixture.state.clone(),
            "GET",
            "/api/plugins/memory/data/history?scope=personal&section=preferences",
            None,
        )
        .await,
    )
    .await;
    assert!(
        history["versions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|version| version["kind"] == "restore"),
        "{history}"
    );
}

#[sqlx::test(migrations = false)]
async fn recall_reads_the_memory_api(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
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
    let out = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "The deployment runs on Fridays", "section": "projects"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");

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
    assert!(prompt.contains("You keep a durable memory"), "{prompt}");
}

#[sqlx::test(migrations = false)]
async fn dropping_a_fixture_with_recall_drops_the_host(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("recall").await;
    let host = Arc::downgrade(&fixture.state.plugins);
    drop(fixture);
    assert!(host.upgrade().is_none());
}

// ------------------------------------------------------------ the vault

#[sqlx::test(migrations = false)]
async fn websearch_rotates_providers_and_keeps_keys_in_the_vault(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("websearch").await;

    // Nothing configured yet: the tool says so instead of inventing results.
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
    assert!(out.is_error, "{out:?}");
    assert!(out.text.contains("not configured"), "{out:?}");

    // The page's own routes add providers; the key goes to the vault under the plugin's door.
    for (provider, key, priority) in [
        ("exa", "exa-key-1234", "default"),
        ("linkup", "linkup-key-5678", "default"),
        ("brave", "brave-key-9012", "high"),
    ] {
        let mut values = serde_json::Map::new();
        values.insert(provider.to_owned(), json!(key));
        let response = call(
            fixture.state.clone(),
            "POST",
            "/api/plugins/websearch/data/providers",
            Some(json!({
                "task": "search",
                "provider": provider,
                "priority": priority,
                "values": Value::Object(values),
            })),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{}",
            body(response).await
        );
    }

    // The maximum provider is first, then the defaults in their dragged order.
    let overview = body(
        call(
            fixture.state.clone(),
            "GET",
            "/api/plugins/websearch/data/overview",
            None,
        )
        .await,
    )
    .await;
    let search = overview["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["id"] == "search")
        .unwrap();
    let ids: Vec<&str> = search["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["brave", "exa", "linkup"]);
    let exa = search["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "exa")
        .unwrap();
    assert_eq!(exa["priority"], "default");
    assert_eq!(exa["fields"][0]["hint"], "1234");

    let keys = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select feature, object from api_key where feature = 'websearch' order by object"
                .to_owned(),
        ))
        .await
        .unwrap();
    let stored: Vec<(String, String)> = keys
        .iter()
        .map(|row| {
            (
                row.try_get::<String>("", "feature").unwrap(),
                row.try_get::<String>("", "object").unwrap(),
            )
        })
        .collect();
    assert_eq!(
        stored,
        [
            ("websearch".to_owned(), "brave".to_owned()),
            ("websearch".to_owned(), "exa".to_owned()),
            ("websearch".to_owned(), "linkup".to_owned()),
        ]
    );
    let settings = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select count(*) as count from plugin_setting where plugin_id = 'websearch'".to_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(settings[0].try_get::<i64>("", "count").unwrap(), 0);

    // Drag-and-drop: the page sends the whole order and the router reads it back.
    let response = call(
        fixture.state.clone(),
        "PUT",
        "/api/plugins/websearch/data/order",
        Some(json!({"task": "search", "providers": ["brave", "linkup", "exa"]})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let overview = body(
        call(
            fixture.state.clone(),
            "GET",
            "/api/plugins/websearch/data/overview",
            None,
        )
        .await,
    )
    .await;
    let ids: Vec<String> = overview["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["id"] == "search")
        .unwrap()["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, ["brave", "linkup", "exa"]);

    // A priority change is a change of the rotation, not of the row's place.
    let response = call(
        fixture.state.clone(),
        "PUT",
        "/api/plugins/websearch/data/providers/search/exa",
        Some(json!({"priority": "high"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let overview = body(
        call(
            fixture.state.clone(),
            "GET",
            "/api/plugins/websearch/data/overview",
            None,
        )
        .await,
    )
    .await;
    let ids: Vec<String> = overview["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["id"] == "search")
        .unwrap()["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, ["brave", "exa", "linkup"]);

    // A quarantine lives until a new key or a success; changing the key lifts it.
    fixture
        .db
        .execute_unprepared(
            "update plugin_websearch.provider
             set banned_until = now() + interval '1 hour', ban_reason = 'error', fails = 3
             where task = 'search' and provider = 'exa'",
        )
        .await
        .unwrap();
    let overview = body(
        call(
            fixture.state.clone(),
            "GET",
            "/api/plugins/websearch/data/overview",
            None,
        )
        .await,
    )
    .await;
    let exa = overview["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["id"] == "search")
        .unwrap()["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "exa")
        .unwrap();
    assert_eq!(exa["status"]["kind"], "quarantine");

    let response = call(
        fixture.state.clone(),
        "PUT",
        "/api/plugins/websearch/data/providers/search/exa",
        Some(json!({"values": {"exa": "exa-key-9999"}})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let overview = body(
        call(
            fixture.state.clone(),
            "GET",
            "/api/plugins/websearch/data/overview",
            None,
        )
        .await,
    )
    .await;
    let exa = overview["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["id"] == "search")
        .unwrap()["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "exa")
        .unwrap();
    assert_eq!(exa["status"]["kind"], "active");

    let response = call(
        fixture.state.clone(),
        "DELETE",
        "/api/plugins/websearch/data/providers/search/exa",
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    // A check without a key is refused before any request leaves the service.
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/plugins/websearch/data/providers/search/serpapi/check",
        Some(json!({})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // The page is the administrator's; a member cannot even read it.
    let _ = user_with_role(&fixture, "plain", "user").await;
    let response = call_as(
        fixture.state.clone(),
        Some("plain"),
        "GET",
        "/api/plugins/websearch/data/overview",
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // An address that is not a page never reaches a provider.
    let out = fixture
        .state
        .plugins
        .call_tool(
            "web_fetch",
            json!({"url": "ftp://example.com"}),
            Some(caller(&fixture, "local").await),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(out.is_error, "{out:?}");
    assert!(out.text.contains("http://"), "{out:?}");
}

// ------------------------------------------------------------ the clock

#[sqlx::test(migrations = false)]
async fn clock_follows_the_profile_timezone_and_its_format_setting(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.bridge_socket = Some(config.data_dir.join("bridge.sock"));
    })
    .await;
    fixture.enable("clock").await;

    let response = call(
        fixture.state.clone(),
        "PATCH",
        "/api/profile",
        Some(json!({"timezone": "Europe/Dublin"})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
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
        .prepare_session(Some(admin.clone()), Access::User, None, &agent)
        .await
        .unwrap();
    assert!(session.extensions.is_empty(), "the clock is a Rust plugin");
    assert!(session.tools.contains(&"clock_now".to_owned()));
    assert!(
        session.context.contains("Now:") && session.context.contains("Europe/Dublin"),
        "{}",
        session.context
    );
    assert!(
        !session.prompt.contains("Now: "),
        "the prompt stays stable: {}",
        session.prompt
    );
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(agent.join("session.json")).unwrap())
            .unwrap();
    assert_eq!(
        manifest["tools"],
        json!(["get_tools", "get_tool_schema", "clock_now"])
    );
    assert_eq!(manifest["context"], session.context);

    // The tool reads the saved zone and the format setting on every call.
    let tool = fixture
        .state
        .plugins
        .call_tool("clock_now", json!({}), Some(admin), Access::User, None)
        .await
        .unwrap();
    assert!(!tool.is_error, "{tool:?}");
    assert!(
        tool.text.ends_with("Europe/Dublin (UTC+01:00)")
            || tool.text.ends_with("Europe/Dublin (UTC+00:00)"),
        "{}",
        tool.text
    );
    assert_eq!(
        tool.text.len(),
        "2026-09-18 11:00 Europe/Dublin (UTC+01:00)".len()
    );

    // The container still gets the bridge and the Rust tool declaration, not a clock extension.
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
    assert!(!args.contains("/agent/extensions/clock.ts"), "{args}");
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
    assert!(
        personas["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("schema"))
    );

    // The page's data comes from the plugin's own route: the built-in Icarus persona is there
    // from the first start, plus the administrator flag and the caller's groups.
    let overview = call(
        fixture.state.clone(),
        "GET",
        "/api/plugins/personas/data/overview",
        None,
    )
    .await;
    assert_eq!(overview.status(), StatusCode::OK);
    let overview = body(overview).await;
    assert_eq!(overview["personas"].as_array().unwrap().len(), 1);
    assert_eq!(overview["personas"][0]["name"], json!("Icarus"));
    assert_eq!(overview["personas"][0]["builtin"], json!(true));
    assert_eq!(overview["admin"], true);

    create_persona(
        &fixture,
        None,
        "Engineer",
        "Speak like an engineer.",
        "user",
        None,
    )
    .await;
    let overview = call(
        fixture.state.clone(),
        "GET",
        "/api/plugins/personas/data/overview",
        None,
    )
    .await;
    let overview = body(overview).await;
    assert_eq!(overview["personas"].as_array().unwrap().len(), 2);
    let persona = overview["personas"]
        .as_array()
        .unwrap()
        .iter()
        .find(|persona| persona["name"] == "Engineer")
        .expect("the created persona is listed");
    assert_eq!(persona["instruction"], "Speak like an engineer.");
    assert_eq!(persona["target"], json!({"kind": "user", "id": null}));
    assert_eq!(persona["canEdit"], true);
    assert_eq!(persona["isOwner"], true);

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

// ------------------------------------------------------------ MCP

#[allow(clippy::too_many_arguments)]
async fn create_mcp(
    fixture: &Fixture,
    login: &str,
    name: &str,
    transport: &str,
    auth: &str,
    url: &str,
    command: &str,
    token: &str,
    _kind: &str,
    _group: Option<Uuid>,
) -> Response {
    call_as(
        fixture.state.clone(),
        Some(login),
        "POST",
        "/api/plugins/mcp/data/servers",
        Some(json!({
            "name": name,
            "description": format!("{name} for the test."),
            "transport": transport,
            "auth": auth,
            "url": url,
            "command": command,
            "args": "",
            "headerName": "Authorization",
            "prefix": "Bearer",
            "token": token,
        })),
    )
    .await
}

async fn grant_object(
    fixture: &Fixture,
    login: &str,
    kind: &str,
    id: &str,
    subject_kind: &str,
    subject_id: Option<&str>,
    role: &str,
) -> Response {
    call_as(
        fixture.state.clone(),
        Some(login),
        "POST",
        &format!("/api/access/{kind}/{id}/grants"),
        Some(json!({
            "subjectKind": subject_kind,
            "subjectId": subject_id,
            "role": role,
        })),
    )
    .await
}

async fn mcp_overview(fixture: &Fixture, login: &str) -> Value {
    let response = call_as(
        fixture.state.clone(),
        Some(login),
        "GET",
        "/api/plugins/mcp/data/overview",
        None,
    )
    .await;
    let status = response.status();
    let payload = body(response).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    payload
}

fn mcp_names(overview: &Value) -> Vec<String> {
    overview["servers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|server| server["name"].as_str().unwrap().to_owned())
        .collect()
}

fn mcp_server<'a>(overview: &'a Value, name: &str) -> &'a Value {
    overview["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|server| server["name"] == name)
        .unwrap_or_else(|| panic!("no `{name}` in {overview}"))
}

#[derive(Clone)]
struct MockState {
    base: String,
    oauth: bool,
}

/// A real Streamable HTTP MCP server on a free port: initialize, tools/list and tools/call.
/// With `oauth`, every request is answered with the 401 challenge discovery starts from.
async fn mock_mcp(oauth: bool) -> String {
    async fn endpoint(
        axum::extract::State(state): axum::extract::State<MockState>,
        headers: axum::http::HeaderMap,
        axum::Json(request): axum::Json<Value>,
    ) -> Response {
        let authorized = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            == Some("Bearer test-token");
        if state.oauth && !authorized {
            return (
                StatusCode::UNAUTHORIZED,
                [(
                    header::WWW_AUTHENTICATE,
                    format!(
                        "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource\"",
                        state.base
                    ),
                )],
                "",
            )
                .into_response();
        }
        let id = request["id"].clone();
        match request["method"].as_str().unwrap_or_default() {
            "initialize" => Json(json!({
                "jsonrpc": "2.0", "id": id,
                "result": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "serverInfo": {"name": "mock", "version": "0"}
                }
            }))
            .into_response(),
            "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
            "tools/list" => Json(json!({
                "jsonrpc": "2.0", "id": id,
                "result": {"tools": [{
                    "name": "ping",
                    "description": "Answers pong",
                    "inputSchema": {"type": "object", "properties": {}}
                }]}
            }))
            .into_response(),
            "tools/call" => Json(json!({
                "jsonrpc": "2.0", "id": id,
                "result": {"content": [{"type": "text", "text": "pong"}]}
            }))
            .into_response(),
            _ => Json(json!({
                "jsonrpc": "2.0", "id": id, "error": {"message": "unknown method"}
            }))
            .into_response(),
        }
    }

    async fn resource(axum::extract::State(state): axum::extract::State<MockState>) -> Json<Value> {
        Json(json!({
            "resource": state.base,
            "authorization_servers": [state.base],
            "scopes_supported": ["mcp"]
        }))
    }

    async fn authorization_server(
        axum::extract::State(state): axum::extract::State<MockState>,
    ) -> Json<Value> {
        Json(json!({
            "issuer": state.base,
            "authorization_endpoint": format!("{}/authorize", state.base),
            "token_endpoint": format!("{}/token", state.base),
            "registration_endpoint": format!("{}/register", state.base),
            "response_types_supported": ["code"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"]
        }))
    }

    async fn register() -> Json<Value> {
        Json(json!({
            "client_id": "test-client",
            "token_endpoint_auth_method": "none"
        }))
    }

    async fn authorize() -> &'static str {
        "authorized"
    }

    async fn token() -> Json<Value> {
        Json(json!({
            "access_token": "test-token",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "test-refresh"
        }))
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let url = format!("{base}/mcp");
    let app = Router::new()
        .route("/mcp", post(endpoint))
        // 307 keeps the method and the body: a client that follows it reaches the working /mcp.
        .route(
            "/moved",
            post(|| async { (StatusCode::TEMPORARY_REDIRECT, [("location", "/mcp")]) }),
        )
        .route("/.well-known/oauth-protected-resource", get(resource))
        .route(
            "/.well-known/oauth-authorization-server",
            get(authorization_server),
        )
        .route("/register", post(register))
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .with_state(MockState { base, oauth });
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    url
}

#[sqlx::test(migrations = false)]
async fn mcp_servers_share_with_groups_and_never_show_tokens(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("mcp").await;
    let _alice = user_with_role(&fixture, "alice", "user").await;
    let _bob = user_with_role(&fixture, "bob", "user").await;
    user_with_role(&fixture, "carol", "user").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, _alice)
        .await
        .unwrap();
    repo::add_group_member(&fixture.db, team.id, _bob)
        .await
        .unwrap();

    // Alice's personal server is hers alone.
    let response = create_mcp(
        &fixture,
        "alice",
        "Private",
        "http",
        "bearer",
        "https://private.example/mcp",
        "",
        "alice-secret-9876",
        "user",
        None,
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    assert_eq!(
        mcp_names(&mcp_overview(&fixture, "alice").await),
        ["Private"]
    );
    assert!(mcp_names(&mcp_overview(&fixture, "bob").await).is_empty());

    // A group server: its bearer token is the server's, and the page sees only the last four.
    let response = create_mcp(
        &fixture,
        "alice",
        "Team",
        "http",
        "bearer",
        "https://team.example/mcp",
        "",
        "shared-secret-4321",
        "user",
        None,
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let work = body(response).await;
    assert_eq!(work["tokenHint"], "4321");
    assert_eq!(work["role"], "owner");
    assert!(work.get("token").is_none(), "{work}");
    let id = work["id"].as_str().unwrap().to_owned();

    // The owner shares it with the group as an editor.
    let response = grant_object(
        &fixture,
        "alice",
        "mcp_server",
        &id,
        "group",
        Some(&team.id.to_string()),
        "editor",
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );

    let bob_view = mcp_overview(&fixture, "bob").await;
    let team_view = mcp_server(&bob_view, "Team");
    assert_eq!(team_view["canEdit"], true);
    assert_eq!(team_view["role"], "editor");
    assert_eq!(team_view["tokenHint"], "4321");
    assert_eq!(team_view["authorized"], false);

    // Bob may rewrite the server without knowing the token: an empty field keeps it.
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "PUT",
        &format!("/api/plugins/mcp/data/servers/{id}"),
        Some(json!({
            "name": "Team",
            "description": "Bob renamed this.",
            "transport": "http",
            "auth": "bearer",
            "url": "https://team.example/mcp",
            "command": "",
            "args": "",
            "headerName": "Authorization",
            "prefix": "Bearer",
            "token": "",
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
        mcp_server(&mcp_overview(&fixture, "alice").await, "Team")["tokenHint"],
        "4321"
    );

    // Replacing it with his own is allowed; reading the old one was not.
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "PUT",
        &format!("/api/plugins/mcp/data/servers/{id}"),
        Some(json!({
            "name": "Team",
            "description": "Bob replaced the key.",
            "transport": "http",
            "auth": "bearer",
            "url": "https://team.example/mcp",
            "command": "",
            "args": "",
            "headerName": "Authorization",
            "prefix": "Bearer",
            "token": "bob-token-1234",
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
        mcp_server(&mcp_overview(&fixture, "alice").await, "Team")["tokenHint"],
        "1234"
    );

    // Carol is not in the group: neither server is hers.
    assert!(mcp_names(&mcp_overview(&fixture, "carol").await).is_empty());

    // Only an administrator may open a server to everyone; the owner may still restrict it.
    let response = create_mcp(
        &fixture,
        "alice",
        "Global attempt",
        "http",
        "none",
        "https://global-auth.example/mcp",
        "",
        "",
        "user",
        None,
    )
    .await;
    let attempt = body(response).await;
    let attempt_id = attempt["id"].as_str().unwrap().to_owned();
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "PUT",
        &format!("/api/access/mcp_server/{attempt_id}/general"),
        Some(json!({"scope": "members", "role": "viewer"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = grant_object(
        &fixture,
        "alice",
        "mcp_server",
        &attempt_id,
        "registered",
        None,
        "viewer",
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = create_mcp(
        &fixture,
        "local",
        "Global",
        "http",
        "none",
        "https://global.example/mcp",
        "",
        "",
        "user",
        None,
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let global_id = body(response).await["id"].as_str().unwrap().to_owned();
    let response = call_as(
        fixture.state.clone(),
        Some("local"),
        "PUT",
        &format!("/api/access/mcp_server/{global_id}/general"),
        Some(json!({"scope": "members", "role": "viewer"})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let bob_view = mcp_overview(&fixture, "bob").await;
    assert_eq!(mcp_server(&bob_view, "Global")["canEdit"], false);
    assert_eq!(mcp_server(&bob_view, "Global")["role"], "viewer");
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "PUT",
        &format!("/api/plugins/mcp/data/servers/{global_id}"),
        Some(json!({
            "name": "Global",
            "description": "Bob's",
            "transport": "http",
            "auth": "none",
            "url": "https://global.example/mcp",
            "command": "",
            "args": "",
            "headerName": "Authorization",
            "prefix": "Bearer",
            "token": "",
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn mcp_switch_is_personal_and_stdin_servers_go_to_pi(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("mcp").await;
    let alice = user_with_role(&fixture, "alice", "user").await;
    let bob = user_with_role(&fixture, "bob", "user").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, alice)
        .await
        .unwrap();
    repo::add_group_member(&fixture.db, team.id, bob)
        .await
        .unwrap();

    let response = create_mcp(
        &fixture,
        "alice",
        "Shared",
        "http",
        "none",
        "https://shared.example/mcp",
        "",
        "",
        "user",
        None,
    )
    .await;
    let shared = body(response).await;
    let id = shared["id"].as_str().unwrap().to_owned();
    grant_object(
        &fixture,
        "alice",
        "mcp_server",
        &id,
        "group",
        Some(&team.id.to_string()),
        "viewer",
    )
    .await;
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        &format!("/api/plugins/mcp/data/servers/{id}/toggle"),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    // The switch is personal: Alice turned it off, Bob still has it on, and a viewer may toggle.
    assert_eq!(
        mcp_server(&mcp_overview(&fixture, "alice").await, "Shared")["enabled"],
        false
    );
    assert_eq!(
        mcp_server(&mcp_overview(&fixture, "bob").await, "Shared")["enabled"],
        true
    );
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "POST",
        &format!("/api/plugins/mcp/data/servers/{id}/toggle"),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        mcp_server(&mcp_overview(&fixture, "bob").await, "Shared")["enabled"],
        false
    );

    // A stdin server is pi's own: the plugin writes mcp.json for the session and the service
    // stops passing `--no-mcp`.
    let response = create_mcp(
        &fixture,
        "local",
        "Local tools",
        "stdin",
        "none",
        "",
        "npx",
        "",
        "user",
        None,
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let local = caller(&fixture, "local").await;
    let agent = fixture.data_dir.join("agent");
    let session = fixture
        .state
        .plugins
        .prepare_session(Some(local), Access::User, None, &agent)
        .await
        .unwrap();
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(agent.join("mcp.json")).unwrap()).unwrap();
    assert_eq!(written["mcpServers"]["local-tools"]["command"], "npx");
    assert!(session.files.iter().any(|file| file.path == "mcp.json"));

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
    let args = specs.last().unwrap().docker_args().join(" ");
    assert!(!args.contains("--no-mcp"), "{args}");
}

#[sqlx::test(migrations = false)]
async fn mcp_calls_a_tool_and_caches_what_the_server_announced(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("mcp").await;
    let url = mock_mcp(false).await;
    let response = create_mcp(
        &fixture, "local", "Echo", "http", "none", &url, "", "", "user", None,
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let local = caller(&fixture, "local").await;

    let tools = fixture
        .state
        .plugins
        .call_tool(
            "get_tools",
            json!({"collection_name": "Echo"}),
            Some(local.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!tools.is_error, "{tools:?}");
    assert!(tools.text.contains("mcp__echo__ping"), "{tools:?}");
    assert!(tools.text.contains("Answers pong"), "{tools:?}");

    // The brief collection in the prompt hides tool names; the bridge's callable definitions
    // pick up the probed tool on the next turn.
    let session = fixture
        .state
        .plugins
        .session(Some(local.clone()), Access::User, None)
        .await
        .unwrap();
    assert!(session.prompt.contains("### Echo"), "{}", session.prompt);
    assert!(
        !session.prompt.contains("mcp__echo__ping"),
        "brief collection leaked its tool name into the prompt: {}",
        session.prompt
    );
    assert!(session.tools.contains(&"mcp__echo__ping".to_owned()));
    assert!(
        session
            .tool_defs
            .iter()
            .any(|tool| tool.name == "mcp__echo__ping" && tool.schema["type"] == "object")
    );

    let schema = fixture
        .state
        .plugins
        .call_tool(
            "get_tool_schema",
            json!({"tool_name": "mcp__echo__ping"}),
            Some(local.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!schema.is_error, "{schema:?}");
    assert!(schema.text.contains("\"type\": \"object\""), "{schema:?}");

    let out = fixture
        .state
        .plugins
        .call_tool(
            "mcp__echo__ping",
            json!({}),
            Some(local),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    assert_eq!(out.text, "pong");

    // The announcement is kept: the details page and the next prompt read it without a call.
    let overview = mcp_overview(&fixture, "local").await;
    assert_eq!(mcp_server(&overview, "Echo")["tools"][0]["name"], "ping");
    assert_eq!(
        mcp_server(&overview, "Echo")["tools"][0]["schema"]["type"],
        "object"
    );
}

#[sqlx::test(migrations = false)]
async fn mcp_a_new_address_needs_the_token_again(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("mcp").await;
    let alice = user_with_role(&fixture, "alice", "user").await;
    let bob = user_with_role(&fixture, "bob", "user").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, alice)
        .await
        .unwrap();
    repo::add_group_member(&fixture.db, team.id, bob)
        .await
        .unwrap();
    let response = create_mcp(
        &fixture,
        "alice",
        "Team",
        "http",
        "bearer",
        "https://team.example/mcp",
        "",
        "shared-secret-4321",
        "group",
        Some(team.id),
    )
    .await;
    let status = response.status();
    let created = body(response).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();
    grant_object(
        &fixture,
        "alice",
        "mcp_server",
        &id,
        "group",
        Some(&team.id.to_string()),
        "editor",
    )
    .await;
    let write = |url: &str, token: &str| {
        json!({
            "name": "Team",
            "description": "",
            "transport": "http",
            "auth": "bearer",
            "url": url,
            "command": "",
            "args": "",
            "headerName": "Authorization",
            "prefix": "Bearer",
            "token": token,
        })
    };

    // Bob is in the team, so he may rewrite the row — but he cannot read the token, and the
    // address is what decides where it goes.
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "PUT",
        &format!("/api/plugins/mcp/data/servers/{id}"),
        Some(write("https://bob.example/mcp", "")),
    )
    .await;
    let status = response.status();
    let refused = body(response).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("address changed"),
        "{refused}"
    );

    // Entered together with the new address, the token is saved as the new one.
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "PUT",
        &format!("/api/plugins/mcp/data/servers/{id}"),
        Some(write("https://bob.example/mcp", "new-secret-5555")),
    )
    .await;
    let status = response.status();
    let saved = body(response).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["url"], "https://bob.example/mcp", "{saved}");
    assert_eq!(saved["tokenHint"], "5555", "{saved}");

    // Rewriting anything else keeps the stored token; only a new address asks for it.
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "PUT",
        &format!("/api/plugins/mcp/data/servers/{id}"),
        Some(write("https://bob.example/mcp", "")),
    )
    .await;
    let status = response.status();
    let kept = body(response).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["tokenHint"], "5555", "{kept}");
}

#[sqlx::test(migrations = false)]
async fn mcp_refuses_a_metadata_address_and_allows_a_home_one(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("mcp").await;
    let metadata = "http://169.254.169.254/latest/meta-data/";

    // Saving a metadata address is refused with a reason, not with "not a URL".
    let response = create_mcp(
        &fixture, "local", "Metadata", "http", "none", metadata, "", "", "user", None,
    )
    .await;
    let status = response.status();
    let refused = body(response).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("link-local"),
        "{refused}"
    );

    // So is a check of one, before anything goes out.
    let response = call_as(
        fixture.state.clone(),
        Some("local"),
        "POST",
        "/api/plugins/mcp/data/check",
        Some(json!({"auth": "none", "url": metadata})),
    )
    .await;
    let status = response.status();
    let checked = body(response).await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["ok"], false, "{checked}");
    assert!(
        checked["error"].as_str().unwrap().contains("link-local"),
        "{checked}"
    );

    // Plain HTTP on the LAN stays the point of the plugin: it is saved and it connects.
    let url = mock_mcp(false).await;
    let response = create_mcp(
        &fixture, "local", "Home", "http", "none", &url, "", "", "user", None,
    )
    .await;
    let status = response.status();
    let created = body(response).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let response = call_as(
        fixture.state.clone(),
        Some("local"),
        "POST",
        "/api/plugins/mcp/data/check",
        Some(json!({"id": created["id"], "auth": "none", "url": url})),
    )
    .await;
    let status = response.status();
    let checked = body(response).await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["ok"], true, "{checked}");
}

#[sqlx::test(migrations = false)]
async fn mcp_does_not_follow_a_redirect(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("mcp").await;
    // The address answers 307 to a working MCP server, so a client that follows the redirect
    // would report the tool and no error at all.
    let moved = mock_mcp(false).await.replace("/mcp", "/moved");
    let response = create_mcp(
        &fixture, "local", "Moved", "http", "none", &moved, "", "", "user", None,
    )
    .await;
    let status = response.status();
    let created = body(response).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();

    let response = call_as(
        fixture.state.clone(),
        Some("local"),
        "POST",
        "/api/plugins/mcp/data/check",
        Some(json!({"id": id, "auth": "none", "url": moved})),
    )
    .await;
    let status = response.status();
    let checked = body(response).await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["ok"], false, "{checked}");
    assert!(
        checked["error"].as_str().unwrap().contains("redirects"),
        "{checked}"
    );
    assert!(
        checked["tools"].as_array().is_none_or(Vec::is_empty),
        "{checked}"
    );
}

#[sqlx::test(migrations = false)]
async fn mcp_check_needs_the_right_to_edit_the_server(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("mcp").await;
    let alice = user_with_role(&fixture, "alice", "user").await;
    let bob = user_with_role(&fixture, "bob", "user").await;
    user_with_role(&fixture, "carol", "user").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, alice)
        .await
        .unwrap();
    repo::add_group_member(&fixture.db, team.id, bob)
        .await
        .unwrap();
    let url = mock_mcp(false).await;
    let response = create_mcp(
        &fixture,
        "alice",
        "Private",
        "http",
        "bearer",
        &url,
        "",
        "test-token",
        "user",
        None,
    )
    .await;
    let status = response.status();
    let created = body(response).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let private = created["id"].as_str().unwrap().to_owned();

    // A check reads the stored token and writes the tool list, so it is an edit: Bob may not
    // point Alice's server at his own host and read the key there. Refused before any request.
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "POST",
        "/api/plugins/mcp/data/check",
        Some(json!({
            "id": private,
            "auth": "bearer",
            "url": "https://bob.example/mcp",
            "token": "",
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "{}",
        body(response).await
    );

    // On a server Bob may edit the check still works, with the token the row already holds.
    let response = create_mcp(
        &fixture,
        "alice",
        "Team",
        "http",
        "bearer",
        &url,
        "",
        "test-token",
        "group",
        Some(team.id),
    )
    .await;
    let status = response.status();
    let created = body(response).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let shared = created["id"].as_str().unwrap().to_owned();
    grant_object(
        &fixture,
        "alice",
        "mcp_server",
        &shared,
        "group",
        Some(&team.id.to_string()),
        "editor",
    )
    .await;
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "POST",
        "/api/plugins/mcp/data/check",
        Some(json!({
            "id": shared,
            "auth": "bearer",
            "url": url,
            "token": "",
        })),
    )
    .await;
    let status = response.status();
    let checked = body(response).await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["ok"], true, "{checked}");
    assert_eq!(checked["tools"][0]["name"], "ping", "{checked}");

    // Carol is not in the team, so the same check is somebody else's server to her.
    let response = call_as(
        fixture.state.clone(),
        Some("carol"),
        "POST",
        "/api/plugins/mcp/data/check",
        Some(json!({
            "id": shared,
            "auth": "bearer",
            "url": url,
            "token": "",
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "{}",
        body(response).await
    );
}

#[sqlx::test(migrations = false)]
async fn mcp_oauth_holds_the_call_until_the_person_cancels(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("mcp").await;
    user_with_role(&fixture, "alice", "user").await;
    let url = mock_mcp(true).await;
    let response = create_mcp(
        &fixture, "alice", "GitLab", "http", "oauth", &url, "", "", "user", None,
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let id = body(response).await["id"].as_str().unwrap().to_owned();
    let alice = caller(&fixture, "alice").await;
    let chat_id = Uuid::new_v4();
    let chat = icarus_plugin_api::ChatRef {
        id: chat_id,
        owner_id: alice.id,
        title: None,
        private: false,
    };
    let plugins = fixture.state.plugins.clone();
    let alice_for_call = alice.clone();
    let waiting = tokio::spawn(async move {
        plugins
            .call_tool(
                "mcp__gitlab__ping",
                json!({}),
                Some(alice_for_call),
                Access::User,
                Some(chat),
            )
            .await
    });

    // The call sits in the service, waiting for a person; the page can see that.
    let mut pending = Value::Null;
    for _ in 0..100 {
        let response = call_as(
            fixture.state.clone(),
            Some("alice"),
            "GET",
            &format!("/api/plugins/mcp/data/pending?chat={chat_id}"),
            None,
        )
        .await;
        pending = body(response).await;
        if !pending.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(pending["name"], "GitLab", "{pending}");

    // Starting the flow returns the address the panel opens; cancelling ends the wait and the
    // model finally hears that the person refused.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        "/api/plugins/mcp/data/oauth/start",
        Some(json!({"id": id, "chat": chat_id})),
    )
    .await;
    let status = response.status();
    let started = body(response).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    assert!(
        started["url"].as_str().unwrap().contains("/authorize"),
        "{started}"
    );
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        "/api/plugins/mcp/data/oauth/cancel",
        Some(json!({"chat": chat_id})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let out = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(out.is_error, "{out:?}");
    assert!(out.text.contains("cancelled"), "{out:?}");
}

#[sqlx::test(migrations = false)]
async fn mcp_oauth_resumes_the_call_after_the_person_signs_in(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("mcp").await;
    user_with_role(&fixture, "alice", "user").await;
    let url = mock_mcp(true).await;
    let response = create_mcp(
        &fixture, "alice", "GitLab", "http", "oauth", &url, "", "", "user", None,
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let id = body(response).await["id"].as_str().unwrap().to_owned();
    let alice = caller(&fixture, "alice").await;
    let chat_id = Uuid::new_v4();
    let chat = icarus_plugin_api::ChatRef {
        id: chat_id,
        owner_id: alice.id,
        title: None,
        private: false,
    };
    let plugins = fixture.state.plugins.clone();
    let alice_for_call = alice.clone();
    let waiting = tokio::spawn(async move {
        plugins
            .call_tool(
                "mcp__gitlab__ping",
                json!({}),
                Some(alice_for_call),
                Access::User,
                Some(chat),
            )
            .await
    });

    let mut pending = Value::Null;
    for _ in 0..100 {
        let response = call_as(
            fixture.state.clone(),
            Some("alice"),
            "GET",
            &format!("/api/plugins/mcp/data/pending?chat={chat_id}"),
            None,
        )
        .await;
        pending = body(response).await;
        if !pending.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(pending["name"], "GitLab", "{pending}");

    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        "/api/plugins/mcp/data/oauth/start",
        Some(json!({"id": id, "chat": chat_id})),
    )
    .await;
    let started = body(response).await;
    let authorize_url = started["url"].as_str().unwrap();
    let state = authorize_url
        .split("state=")
        .nth(1)
        .and_then(|part| part.split('&').next())
        .expect("the authorization URL carries the state")
        .to_owned();

    // The authorization server sends the browser back here; the tool behind the panel resumes
    // on its own, with the model never seeing the sign-in.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "GET",
        &format!("/api/plugins/mcp/data/oauth/callback?state={state}&code=test-code"),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let page = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(page.contains("All set"), "{page}");

    let out = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    assert_eq!(out.text, "pong");

    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "GET",
        &format!("/api/plugins/mcp/data/pending?chat={chat_id}"),
        None,
    )
    .await;
    assert!(body(response).await.is_null(), "the wait is over");
}

// ------------------------------------------------------------ artifacts

#[sqlx::test(migrations = false)]
async fn artifact_archives_from_the_sidebar_and_restores(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("artifact").await;

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/plugins/artifact/data/artifacts",
        Some(json!({ "title": "Archive me" })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = body(response).await;
    assert_eq!(created["archived"], false);
    let item_id = created["itemId"].as_str().unwrap().to_owned();

    let archived = call(
        fixture.state.clone(),
        "PATCH",
        &format!("/api/panel/items/{item_id}"),
        Some(json!({ "archived": true })),
    )
    .await;
    assert_eq!(archived.status(), StatusCode::OK);
    assert_eq!(body(archived).await["archived"], true);

    let listed = call(
        fixture.state.clone(),
        "GET",
        "/api/plugins/artifact/data/artifacts",
        None,
    )
    .await;
    let list = body(listed).await;
    assert_eq!(list["artifacts"][0]["archived"], true, "{list}");

    let restored = call(
        fixture.state.clone(),
        "PATCH",
        &format!("/api/panel/items/{item_id}"),
        Some(json!({ "archived": false })),
    )
    .await;
    assert_eq!(restored.status(), StatusCode::OK);
    assert_eq!(body(restored).await["archived"], false);
}

#[sqlx::test(migrations = false)]
async fn artifact_lookup_tools_list_search_and_respect_access(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("artifact").await;

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/plugins/artifact/data/artifacts",
        Some(json!({ "title": "Kitchen notes" })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let kitchen = body(response).await;
    let kitchen_id = kitchen["artifactId"].as_str().unwrap().to_owned();
    let kitchen_item = kitchen["itemId"].as_str().unwrap().to_owned();
    fixture
        .db
        .execute_unprepared(&format!(
            "update plugin_artifact.artifact
             set html = '<h1>Kitchen notes</h1><p>A good Shakshuka recipe with tomatoes.</p>'
             where id = '{kitchen_id}'"
        ))
        .await
        .unwrap();

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/plugins/artifact/data/artifacts",
        Some(json!({ "title": "Weekend plans" })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let plans = body(response).await;
    let plans_id = plans["artifactId"].as_str().unwrap().to_owned();

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/plugins/artifact/data/artifacts",
        Some(json!({ "title": "Old guide" })),
    )
    .await;
    let old = body(response).await;
    let old_item = old["itemId"].as_str().unwrap().to_owned();
    let response = call(
        fixture.state.clone(),
        "PATCH",
        &format!("/api/panel/items/{old_item}"),
        Some(json!({ "archived": true })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    // Someone else's artifact is not in the list and cannot be found by search.
    let _alice = user_with_role(&fixture, "alice", "user").await;
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        "/api/plugins/artifact/data/artifacts",
        Some(json!({ "title": "Alice secret" })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let secret = body(response).await;
    let secret_id = secret["artifactId"].as_str().unwrap().to_owned();

    // Bob only gets a viewer role on Kitchen notes.
    let bob = user_with_role(&fixture, "bob", "user").await;
    fixture
        .db
        .execute_unprepared(&format!(
            "insert into object_access (object_kind, object_id, subject_kind, subject_id, role)
             values ('artifact', '{kitchen_item}', 'user', '{bob}', 'viewer')"
        ))
        .await
        .unwrap();
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "POST",
        "/api/chats",
        Some(json!({})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let bob_chat: Uuid = body(response).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    // The ordinary chat prompt no longer carries the artifact list at all.
    let chat = new_chat(&fixture).await;
    let local = caller(&fixture, "local").await;
    let chat_ref = icarus_plugin_api::ChatRef {
        id: chat.id,
        owner_id: chat.owner_id,
        title: chat.title.clone(),
        private: false,
    };
    let prompt = fixture
        .state
        .plugins
        .prompt(Some(local.clone()), Access::User, Some(chat_ref))
        .await
        .unwrap();
    let text = prompt.render();
    assert!(!text.contains(&kitchen_id), "{text}");
    assert!(!text.contains(&plans_id), "{text}");
    assert!(text.contains("`list_artifacts`"), "{text}");
    assert!(text.contains("`search_artifacts`"), "{text}");
    assert!(
        text.contains("unless the person explicitly asks to work on it"),
        "{text}"
    );
    let token = fixture.state.plugins.issue_token(chat.id);
    let (_, listed) = internal(
        fixture.state.clone(),
        "/internal/tools/list_artifacts",
        json!({"token": token, "arguments": {}}),
    )
    .await;
    assert_eq!(listed["isError"], false, "{listed}");
    let listed_text = listed["content"][0]["text"].as_str().unwrap();
    assert!(listed_text.contains(&kitchen_id), "{listed_text}");
    assert!(
        listed_text.contains("Kitchen notes (owner)"),
        "{listed_text}"
    );
    assert!(listed_text.contains(&plans_id), "{listed_text}");
    assert!(listed_text.contains("archived"), "{listed_text}");
    assert!(listed_text.contains("(owner, archived)"), "{listed_text}");
    assert!(!listed_text.contains(&secret_id), "{listed_text}");
    assert!(!listed_text.contains("Alice secret"), "{listed_text}");

    let (_, found) = internal(
        fixture.state.clone(),
        "/internal/tools/search_artifacts",
        json!({"token": token, "arguments": {"query": "SHAKSHUKA"}}),
    )
    .await;
    assert_eq!(found["isError"], false, "{found}");
    let found_text = found["content"][0]["text"].as_str().unwrap();
    assert!(found_text.contains(&kitchen_id), "{found_text}");
    assert!(
        found_text.contains("document match: kitchen notes a good shakshuka recipe"),
        "{found_text}"
    );
    assert!(!found_text.contains(&plans_id), "{found_text}");
    assert!(!found_text.contains(&secret_id), "{found_text}");

    let (_, by_title) = internal(
        fixture.state.clone(),
        "/internal/tools/search_artifacts",
        json!({"token": token, "arguments": {"query": "weekend"}}),
    )
    .await;
    let by_title = by_title["content"][0]["text"].as_str().unwrap();
    assert!(by_title.contains(&plans_id), "{by_title}");
    assert!(by_title.contains("title match"), "{by_title}");

    let (_, missing) = internal(
        fixture.state.clone(),
        "/internal/tools/search_artifacts",
        json!({"token": token, "arguments": {"query": "nothing like this"}}),
    )
    .await;
    assert_eq!(missing["isError"], false, "{missing}");
    assert!(
        missing["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("No artifacts match"),
        "{missing}"
    );

    let (_, empty) = internal(
        fixture.state.clone(),
        "/internal/tools/search_artifacts",
        json!({"token": token, "arguments": {"query": "   "}}),
    )
    .await;
    assert_eq!(empty["isError"], true, "{empty}");

    // Bob sees the shared artifact with its viewer role, and not the owner's other artifacts.
    let bob_token = fixture.state.plugins.issue_token(bob_chat);
    let (_, bob_list) = internal(
        fixture.state.clone(),
        "/internal/tools/list_artifacts",
        json!({"token": bob_token, "arguments": {}}),
    )
    .await;
    assert_eq!(bob_list["isError"], false, "{bob_list}");
    let bob_text = bob_list["content"][0]["text"].as_str().unwrap();
    assert!(bob_text.contains(&kitchen_id), "{bob_text}");
    assert!(bob_text.contains("(viewer)"), "{bob_text}");
    assert!(!bob_text.contains(&plans_id), "{bob_text}");
    assert!(!bob_text.contains("Kitchen notes (owner)"), "{bob_text}");
}

#[sqlx::test(migrations = false)]
async fn artifact_history_snapshots_changes_and_restores(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("artifact").await;
    let mock = mock_model(
        r#"{"title":"Initial layout","description":"The report starts with a heading and palette."}"#,
    )
    .await;
    mock_provider(&fixture, &mock).await;

    // A new artifact starts with its first version, written by the cheap model.
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/plugins/artifact/data/artifacts",
        Some(json!({"title": "Palette"})),
    )
    .await;
    let status = response.status();
    let created = body(response).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let item_id = created["itemId"].as_str().unwrap().to_owned();
    let history = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/history"),
        None,
    )
    .await;
    assert_eq!(history.status(), StatusCode::OK);
    let history = body(history).await;
    let versions = history["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 1, "{history}");
    assert_eq!(versions[0]["version"], 1);
    assert_eq!(versions[0]["current"], true);
    assert_eq!(versions[0]["title"], "Initial layout");
    assert_eq!(
        versions[0]["description"],
        "The report starts with a heading and palette."
    );
    assert_eq!(versions[0]["mine"], true);
    assert!(versions[0]["createdAt"].as_i64().unwrap() > 0);

    let requests = mock.requests();
    assert_eq!(requests.len(), 1, "one cheap call for the initial version");
    assert_eq!(requests[0]["response_format"]["type"], "json_schema");
    assert_eq!(
        requests[0]["response_format"]["json_schema"]["strict"],
        true
    );
    let prompt = requests[0]["messages"][1]["content"].as_str().unwrap();
    assert!(prompt.contains("index.html"), "{prompt}");
    assert!(prompt.contains("Icarus palette"), "{prompt}");

    // Inline editing makes the next version and moves the sidebar row.
    fixture
        .db
        .execute_unprepared(&format!(
            "update panel_item set updated_at = '2026-01-01T00:00:00Z' where id = '{item_id}'"
        ))
        .await
        .unwrap();
    let response = call(
        fixture.state.clone(),
        "PATCH",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}"),
        Some(json!({"html": "<h1>Q3 review</h1><p>Revenue grew.</p>"})),
    )
    .await;
    let status = response.status();
    let response_body = body(response).await;
    assert_eq!(status, StatusCode::OK, "{response_body}");
    let touched = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            format!(
                "select count(*) as value from panel_item where id = '{item_id}' and updated_at > '2026-02-01T00:00:00Z'::timestamptz"
            ),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<i64>("", "value")
        .unwrap();
    assert_eq!(touched, 1, "the inline edit must touch the panel item");
    let history = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/history"),
        None,
    )
    .await;
    let history = body(history).await;
    let versions = history["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2, "{history}");
    assert_eq!(versions[0]["version"], 2);
    assert_eq!(versions[0]["current"], true);
    assert_eq!(versions[1]["version"], 1);
    assert_eq!(versions[1]["current"], false);
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    let prompt = requests[1]["messages"][1]["content"].as_str().unwrap();
    assert!(prompt.contains("Icarus palette"), "{prompt}");
    assert!(prompt.contains("Q3 review"), "{prompt}");

    // Saving the same document is not a change: no version and no model call.
    let response = call(
        fixture.state.clone(),
        "PATCH",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}"),
        Some(json!({"html": "<h1>Q3 review</h1><p>Revenue grew.</p>"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let history = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/history"),
        None,
    )
    .await;
    assert_eq!(body(history).await["versions"].as_array().unwrap().len(), 2);
    assert_eq!(mock.requests().len(), 2);

    // An older version can be previewed on its own, without inline editing.
    let saved = versions[1]["id"].clone();
    let saved_id = saved.as_str().unwrap();
    let preview = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/history/{saved_id}/page"),
        None,
    )
    .await;
    assert_eq!(preview.status(), StatusCode::OK);
    let preview = String::from_utf8(
        preview
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(preview.contains("Icarus palette"), "{preview}");
    assert!(!preview.contains("Q3 review"), "{preview}");
    assert!(!preview.contains("icarus:artifact-editing"), "{preview}");
    let current = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/page"),
        None,
    )
    .await;
    let current = String::from_utf8(
        current
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(current.contains("Q3 review"), "{current}");
    assert!(current.contains("icarus:artifact-editing"), "{current}");

    // Restoring keeps the old versions and adds a new current one.
    let response = call(
        fixture.state.clone(),
        "POST",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/history/restore"),
        Some(json!({"versionId": saved})),
    )
    .await;
    let status = response.status();
    let restored = body(response).await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["title"], "Palette");
    let page = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/page"),
        None,
    )
    .await;
    let page = String::from_utf8(
        page.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(page.contains("Icarus palette"), "{page}");
    assert!(!page.contains("Q3 review"), "{page}");
    let history = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/history"),
        None,
    )
    .await;
    let history = body(history).await;
    let versions = history["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 3, "{history}");
    assert_eq!(versions[0]["version"], 3);
    assert_eq!(versions[0]["current"], true);
    assert_eq!(versions[1]["version"], 2);
    assert_eq!(versions[1]["current"], false);
    assert_eq!(versions[2]["version"], 1);
    assert_eq!(versions[2]["current"], false);
    assert_eq!(mock.requests().len(), 3, "restore gets its own note");
}

#[sqlx::test(migrations = false)]
async fn artifact_tool_updates_are_authored_by_icarus(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("artifact").await;
    let mock =
        mock_model(r#"{"title":"Heading tweak","description":"The heading changed to Q3."}"#).await;
    mock_provider(&fixture, &mock).await;
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/plugins/artifact/data/artifacts",
        Some(json!({"title": "Report"})),
    )
    .await;
    let status = response.status();
    let created = body(response).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let artifact_id = created["artifactId"].as_str().unwrap().to_owned();
    let item_id = created["itemId"].as_str().unwrap().to_owned();
    let chat_id: Uuid = created["chatId"].as_str().unwrap().parse().unwrap();
    let owner = repo::find_or_create_user(&fixture.db, "local", "local")
        .await
        .unwrap()
        .id;
    let dir = fixture
        .user_workspace(owner)
        .join("artifacts")
        .join(&artifact_id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), "<h1>Q3</h1><p>Revenue.</p>").unwrap();
    let token = fixture.state.plugins.issue_token(chat_id);
    let (status, out) = internal(
        fixture.state.clone(),
        "/internal/tools/update_artifact",
        json!({
            "token": token,
            "arguments": {
                "artifact_id": artifact_id,
                "local_html": format!("/workspace/artifacts/{artifact_id}/index.html"),
            },
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["isError"], false, "{out}");
    let text = out["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Saved version v2"), "{text}");

    let history = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/history"),
        None,
    )
    .await;
    let history = body(history).await;
    let versions = history["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2, "{history}");
    assert_eq!(versions[0]["version"], 2);
    assert_eq!(versions[0]["mine"], false);
    assert_eq!(versions[0]["author"], Value::Null);
    assert_eq!(versions[0]["title"], "Heading tweak");
    assert_eq!(versions[0]["description"], "The heading changed to Q3.");
    assert_eq!(versions[1]["mine"], true);
}

async fn create_scheduled_artifact_via_tools(
    fixture: &Fixture,
    title: &str,
    prompt: &str,
    schedule: Value,
    timezone: &str,
) -> String {
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/chats",
        Some(json!({"title": "Ordinary chat"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let chat_id: Uuid = body(response).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let owner = repo::find_or_create_user(&fixture.db, "local", "local")
        .await
        .unwrap()
        .id;
    let draft = Uuid::new_v4().to_string();
    let dir = fixture.user_workspace(owner).join("drafts").join(&draft);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("index.html"),
        "<article><h1>Task</h1><p>Nothing yet.</p></article>",
    )
    .unwrap();
    let token = fixture.state.plugins.issue_token(chat_id);
    let (status, out) = internal(
        fixture.state.clone(),
        "/internal/tools/propose_scheduled_task",
        json!({
            "token": token,
            "arguments": {
                "title": title,
                "local_html": format!("drafts/{draft}/index.html"),
                "prompt": prompt,
                "schedule": schedule,
                "timezone": timezone,
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["isError"], false, "{out}");
    let proposal_id: Uuid = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            format!(
                "select id from plugin_artifact.artifact_schedule_proposal where chat_id = '{chat_id}'"
            ),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "id")
        .unwrap();
    repo::append_user_message(&fixture.db, chat_id, "yes, create it")
        .await
        .unwrap();
    let (_, confirmed) = internal(
        fixture.state.clone(),
        "/internal/tools/confirm_scheduled_task",
        json!({"token": token, "arguments": {"proposal_id": proposal_id.to_string()}}),
    )
    .await;
    assert_eq!(confirmed["isError"], false, "{confirmed}");
    let list = call(
        fixture.state.clone(),
        "GET",
        "/api/plugins/artifact/data/artifacts",
        None,
    )
    .await;
    let list = body(list).await;
    list["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|artifact| artifact["title"] == title)
        .and_then(|artifact| artifact["itemId"].as_str())
        .unwrap_or_else(|| panic!("the scheduled artifact is listed: {list}"))
        .to_owned()
}

#[sqlx::test(migrations = false)]
async fn artifact_schedule_crud_validates_and_computes_the_next_run(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("artifact").await;
    let mock = mock_model(r#"{"title":"Initial","description":"Starts empty."}"#).await;
    mock_provider(&fixture, &mock).await;

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/plugins/artifact/data/artifacts",
        Some(json!({"title": "Parcels"})),
    )
    .await;
    let status = response.status();
    let created = body(response).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let ordinary_item = created["itemId"].as_str().unwrap().to_owned();
    assert_eq!(created["scheduled"], false);
    let item_uuid: Uuid = ordinary_item.parse().unwrap();
    let ordinary_panel_item = repo::find_panel_item(&fixture.db, item_uuid)
        .await
        .unwrap()
        .unwrap();
    assert!(
        ordinary_panel_item
            .icon
            .as_deref()
            .is_some_and(|icon| icon.contains("M14 2.5")),
        "an ordinary artifact keeps the document icon"
    );
    assert!(!ordinary_panel_item.scheduled);

    // An ordinary artifact has no schedule or saved prompt: every schedule endpoint refuses it.
    let schedule_url = format!("/api/plugins/artifact/data/artifacts/{ordinary_item}/schedule");
    let initial = call(fixture.state.clone(), "GET", &schedule_url, None).await;
    assert_eq!(initial.status(), StatusCode::BAD_REQUEST);
    let response = call(
        fixture.state.clone(),
        "PATCH",
        &schedule_url,
        Some(json!({
            "prompt": "Check my parcels and update the list.",
            "schedule": {"kind": "daily", "time": "09:00"},
            "timezone": "Europe/Dublin",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let preview = call(
        fixture.state.clone(),
        "POST",
        &format!("{schedule_url}/preview"),
        Some(json!({
            "schedule": {"kind": "daily", "time": "09:00"},
            "timezone": "Europe/Dublin",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(preview.status(), StatusCode::BAD_REQUEST);
    let runs = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{ordinary_item}/runs"),
        None,
    )
    .await;
    assert_eq!(runs.status(), StatusCode::BAD_REQUEST);
    let detail = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{ordinary_item}"),
        None,
    )
    .await;
    assert_eq!(body(detail).await["scheduled"], false);
    let ordinary_panel_item = repo::find_panel_item(&fixture.db, item_uuid)
        .await
        .unwrap()
        .unwrap();
    assert!(
        ordinary_panel_item
            .icon
            .as_deref()
            .is_some_and(|icon| icon.contains("M14 2.5")),
        "refused schedule edits leave the ordinary artifact icon alone"
    );

    // A scheduled task already carries its prompt and rule when it is created.
    let item_id = create_scheduled_artifact_via_tools(
        &fixture,
        "Parcel task",
        "Check my parcels and update the list.",
        json!({"kind": "daily", "time": "09:00"}),
        "Europe/Dublin",
    )
    .await;
    let item_uuid: Uuid = item_id.parse().unwrap();
    let task_item = repo::find_panel_item(&fixture.db, item_uuid)
        .await
        .unwrap()
        .unwrap();
    assert!(
        task_item
            .icon
            .as_deref()
            .is_some_and(|icon| icon.contains(r#"<circle cx="12" cy="12" r="9">"#)),
        "a scheduled artifact has the task clock icon"
    );
    assert!(
        task_item.scheduled,
        "a scheduled artifact is marked as a task"
    );
    let detail = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}"),
        None,
    )
    .await;
    assert_eq!(body(detail).await["scheduled"], true);
    let schedule_url = format!("/api/plugins/artifact/data/artifacts/{item_id}/schedule");
    let initial = call(fixture.state.clone(), "GET", &schedule_url, None).await;
    assert_eq!(initial.status(), StatusCode::OK);
    let initial = body(initial).await;
    assert_eq!(initial["configured"], true);
    assert_eq!(initial["prompt"], "Check my parcels and update the list.");
    assert_eq!(initial["schedule"]["kind"], "daily");
    assert_eq!(initial["timezone"], "Europe/Dublin");
    assert_eq!(initial["enabled"], true);
    assert!(initial["nextRunAt"].as_i64().unwrap() > 0);

    // Preview returns the same next run and refuses garbage with a human message.
    let preview = call(
        fixture.state.clone(),
        "POST",
        &format!("{schedule_url}/preview"),
        Some(json!({
            "schedule": {"kind": "weekly", "time": "08:30", "weekdays": [1, 3]},
            "timezone": "Europe/Dublin",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(preview.status(), StatusCode::OK);
    assert!(body(preview).await["nextRunAt"].as_i64().unwrap() > 0);

    let bad_time = call(
        fixture.state.clone(),
        "POST",
        &format!("{schedule_url}/preview"),
        Some(json!({
            "schedule": {"kind": "daily", "time": "8:00"},
            "timezone": "UTC",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(bad_time.status(), StatusCode::BAD_REQUEST);

    let bad_weekdays = call(
        fixture.state.clone(),
        "PATCH",
        &schedule_url,
        Some(json!({
            "prompt": "Check my parcels.",
            "schedule": {"kind": "weekly", "time": "09:00", "weekdays": []},
            "timezone": "UTC",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(bad_weekdays.status(), StatusCode::BAD_REQUEST);

    let empty_prompt = call(
        fixture.state.clone(),
        "PATCH",
        &schedule_url,
        Some(json!({
            "prompt": "   ",
            "schedule": {"kind": "daily", "time": "09:00"},
            "timezone": "UTC",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(empty_prompt.status(), StatusCode::BAD_REQUEST);

    let past_once = call(
        fixture.state.clone(),
        "PATCH",
        &schedule_url,
        Some(json!({
            "prompt": "Check my parcels.",
            "schedule": {"kind": "once", "date": "2020-01-01", "time": "09:00"},
            "timezone": "UTC",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(past_once.status(), StatusCode::BAD_REQUEST);

    let bad_zone = call(
        fixture.state.clone(),
        "PATCH",
        &schedule_url,
        Some(json!({
            "prompt": "Check my parcels.",
            "schedule": {"kind": "daily", "time": "09:00"},
            "timezone": "Mars/Olympus",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(bad_zone.status(), StatusCode::BAD_REQUEST);

    // Pausing clears the next run; the prompt and rule stay.
    let paused = call(
        fixture.state.clone(),
        "PATCH",
        &schedule_url,
        Some(json!({
            "prompt": "Check my parcels and update the list.",
            "schedule": {"kind": "daily", "time": "09:00"},
            "timezone": "Europe/Dublin",
            "enabled": false,
        })),
    )
    .await;
    let status = paused.status();
    let paused = body(paused).await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["enabled"], false);
    assert_eq!(paused["nextRunAt"], Value::Null);
    assert_eq!(paused["prompt"], "Check my parcels and update the list.");

    let runs = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/runs"),
        None,
    )
    .await;
    assert_eq!(runs.status(), StatusCode::OK);
    assert_eq!(body(runs).await["runs"].as_array().unwrap().len(), 0);
}

#[sqlx::test(migrations = false)]
async fn scheduled_artifact_runs_in_a_read_only_chat_and_records_failures(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("artifact").await;
    let mock = mock_model(r#"{"title":"Initial","description":"Starts empty."}"#).await;
    mock_provider(&fixture, &mock).await;
    let item_id = create_scheduled_artifact_via_tools(
        &fixture,
        "Parcels",
        "Check my parcels and update the list.",
        json!({"kind": "daily", "time": "09:00"}),
        "UTC",
    )
    .await;
    let detail = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}"),
        None,
    )
    .await;
    let created = body(detail).await;
    let artifact_id = created["artifactId"].as_str().unwrap().to_owned();
    let edit_chat: Uuid = created["chatId"].as_str().unwrap().parse().unwrap();

    // Pretend the schedule is due and run the plugin's job once.
    fixture
        .db
        .execute_unprepared(&format!(
            "update plugin_artifact.artifact
             set next_run_at = now() - interval '1 minute'
             where id = '{artifact_id}'"
        ))
        .await
        .unwrap();
    fixture
        .state
        .plugins
        .trigger_job("artifact", "scheduler")
        .await
        .unwrap();
    // Poll the real runs endpoint until the job has written the finished run.
    let mut runs = Vec::new();
    for _ in 0..200 {
        let response = call(
            fixture.state.clone(),
            "GET",
            &format!("/api/plugins/artifact/data/artifacts/{item_id}/runs"),
            None,
        )
        .await;
        runs = body(response).await["runs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if runs.first().and_then(|run| run["status"].as_str()) == Some("succeeded") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(runs.len(), 1, "{runs:?}");
    let run = &runs[0];
    assert_eq!(run["status"], "succeeded", "{run}");
    let chat_id = run["chatId"].as_str().unwrap().to_owned();
    let run_chat: Uuid = chat_id.parse().unwrap();
    assert_ne!(run_chat, edit_chat);
    assert_eq!(run["title"], Value::Null, "no version changed yet: {run}");
    assert_eq!(run["description"], Value::Null, "{run}");

    // A version published by the run's chat gives the run History's change-note title and
    // description instead of leaving the row with only a time and status.
    mock.set_answer(r#"{"title":"Parcels refreshed","description":"Two parcels are in transit."}"#);
    let owner = repo::find_or_create_user(&fixture.db, "local", "local")
        .await
        .unwrap()
        .id;
    let dir = fixture
        .user_workspace(owner)
        .join("artifacts")
        .join(&artifact_id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("index.html"),
        "<h1>Parcels</h1><p>Two in transit.</p>",
    )
    .unwrap();
    let token = fixture.state.plugins.issue_token(run_chat);
    let (status, out) = internal(
        fixture.state.clone(),
        "/internal/tools/update_artifact",
        json!({
            "token": token,
            "arguments": {
                "artifact_id": artifact_id,
                "local_html": format!("/workspace/artifacts/{artifact_id}/index.html"),
            },
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["isError"], false, "{out}");
    let response = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/runs"),
        None,
    )
    .await;
    let runs = body(response).await;
    let titled = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["chatId"] == chat_id.as_str())
        .expect("the finished run");
    assert_eq!(titled["title"], "Parcels refreshed", "{titled}");
    assert_eq!(
        titled["description"], "Two parcels are in transit.",
        "{titled}"
    );

    // The scheduled prompt reached pi and the existing working copy was materialized.
    assert!(
        fixture
            .prompts()
            .iter()
            .any(|prompt| prompt == "Check my parcels and update the list."),
        "{:?}",
        fixture.prompts()
    );

    // The run chat is readable but the API refuses to write into it.
    let detail = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/chats/{chat_id}"),
        None,
    )
    .await;
    assert_eq!(detail.status(), StatusCode::OK);
    let send = call(
        fixture.state.clone(),
        "POST",
        &format!("/api/chats/{chat_id}/messages"),
        Some(json!({"text": "hello"})),
    )
    .await;
    assert_eq!(send.status(), StatusCode::FORBIDDEN);

    // Sharing the artifact makes its runs readable too, still read-only.
    let bob = user_with_role(&fixture, "bob", "user").await;
    let granted = call(
        fixture.state.clone(),
        "POST",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/access/grants"),
        Some(json!({
            "subjectKind": "user",
            "subjectId": bob.to_string(),
            "role": "viewer",
        })),
    )
    .await;
    assert_eq!(granted.status(), StatusCode::OK);
    let shared_read = call_as(
        fixture.state.clone(),
        Some("bob"),
        "GET",
        &format!("/api/chats/{chat_id}"),
        None,
    )
    .await;
    assert_eq!(shared_read.status(), StatusCode::OK);
    let shared_send = call_as(
        fixture.state.clone(),
        Some("bob"),
        "POST",
        &format!("/api/chats/{chat_id}/messages"),
        Some(json!({"text": "hello"})),
    )
    .await;
    assert_eq!(shared_send.status(), StatusCode::FORBIDDEN);

    let schedule = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/schedule"),
        None,
    )
    .await;
    let schedule = body(schedule).await;
    assert_eq!(schedule["lastRunStatus"], "succeeded");
    assert!(schedule["lastRunAt"].as_i64().unwrap() > 0);
    assert!(schedule["nextRunAt"].as_i64().unwrap() > schedule["lastRunAt"].as_i64().unwrap());

    // A failing turn becomes an honest failed run without stopping future runs.
    let response = call(
        fixture.state.clone(),
        "PATCH",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/schedule"),
        Some(json!({
            "prompt": "[[error]] check parcels",
            "schedule": {"kind": "daily", "time": "09:00"},
            "timezone": "UTC",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    fixture
        .db
        .execute_unprepared(&format!(
            "update plugin_artifact.artifact
             set next_run_at = now() - interval '1 minute'
             where id = '{artifact_id}'"
        ))
        .await
        .unwrap();
    fixture
        .state
        .plugins
        .trigger_job("artifact", "scheduler")
        .await
        .unwrap();
    let mut failed = None;
    for _ in 0..200 {
        let response = call(
            fixture.state.clone(),
            "GET",
            &format!("/api/plugins/artifact/data/artifacts/{item_id}/runs"),
            None,
        )
        .await;
        let runs = body(response).await["runs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        failed = runs.into_iter().find(|run| run["status"] == "failed");
        if failed.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let failed = failed.expect("a failed run");
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .contains("provider rejected the key"),
        "{failed}"
    );
}

#[sqlx::test(migrations = false)]
async fn scheduled_task_tools_create_only_after_explicit_confirmation(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("artifact").await;
    let mock = mock_model(r#"{"title":"Initial","description":"Starts empty."}"#).await;
    mock_provider(&fixture, &mock).await;

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/chats",
        Some(json!({"title": "Ordinary chat"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = body(response).await;
    let chat_id: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let owner = repo::find_or_create_user(&fixture.db, "local", "local")
        .await
        .unwrap()
        .id;
    let draft = fixture.user_workspace(owner).join("drafts").join("parcels");
    std::fs::create_dir_all(&draft).unwrap();
    std::fs::write(
        draft.join("index.html"),
        "<article><h1>Parcels</h1><p>No parcels yet.</p></article>",
    )
    .unwrap();
    let token = fixture.state.plugins.issue_token(chat_id);
    let (status, out) = internal(
        fixture.state.clone(),
        "/internal/tools/propose_scheduled_task",
        json!({
            "token": token,
            "arguments": {
                "title": "Parcel tracking",
                "local_html": "drafts/parcels/index.html",
                "prompt": "Check my parcels and update the statuses.",
                "schedule": {"kind": "daily", "time": "09:00"},
                "timezone": "UTC"
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["isError"], false, "{out}");
    let proposal_text = out["content"][0]["text"].as_str().unwrap();
    assert!(
        proposal_text.contains("created nothing yet"),
        "{proposal_text}"
    );

    // Nothing was created in the panel yet.
    let list = call(
        fixture.state.clone(),
        "GET",
        "/api/plugins/artifact/data/artifacts",
        None,
    )
    .await;
    assert_eq!(body(list).await["artifacts"].as_array().unwrap().len(), 0);

    let proposal_id: Uuid = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id from plugin_artifact.artifact_schedule_proposal limit 1".to_owned(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "id")
        .unwrap();

    // Confirming in the same turn is refused.
    let (_, same_turn) = internal(
        fixture.state.clone(),
        "/internal/tools/confirm_scheduled_task",
        json!({"token": token, "arguments": {"proposal_id": proposal_id.to_string()}}),
    )
    .await;
    assert_eq!(same_turn["isError"], true, "{same_turn}");
    let list = call(
        fixture.state.clone(),
        "GET",
        "/api/plugins/artifact/data/artifacts",
        None,
    )
    .await;
    assert_eq!(body(list).await["artifacts"].as_array().unwrap().len(), 0);

    // A new explicit user message confirms it and creates the scheduled artifact.
    repo::append_user_message(&fixture.db, chat_id, "yes, create it")
        .await
        .unwrap();
    let (_, confirmed) = internal(
        fixture.state.clone(),
        "/internal/tools/confirm_scheduled_task",
        json!({"token": token, "arguments": {"proposal_id": proposal_id.to_string()}}),
    )
    .await;
    assert_eq!(confirmed["isError"], false, "{confirmed}");
    let confirmed_text = confirmed["content"][0]["text"].as_str().unwrap();
    assert!(
        confirmed_text.contains("Created scheduled artifact"),
        "{confirmed_text}"
    );

    let list = call(
        fixture.state.clone(),
        "GET",
        "/api/plugins/artifact/data/artifacts",
        None,
    )
    .await;
    let list = body(list).await;
    let artifacts = list["artifacts"].as_array().unwrap();
    assert_eq!(artifacts.len(), 1, "{list}");
    assert_eq!(artifacts[0]["title"], "Parcel tracking");
    assert_eq!(artifacts[0]["scheduled"], true);
    let item_id = artifacts[0]["itemId"].as_str().unwrap();
    let schedule = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/schedule"),
        None,
    )
    .await;
    let schedule = body(schedule).await;
    assert_eq!(
        schedule["prompt"],
        "Check my parcels and update the statuses."
    );
    assert_eq!(schedule["configured"], true);
}

// ------------------------------------------------------------ Skills

#[allow(clippy::too_many_arguments)]
async fn create_skill(
    fixture: &Fixture,
    login: &str,
    name: &str,
    trigger: &str,
    text: &str,
    _access: Value,
) -> Response {
    call_as(
        fixture.state.clone(),
        Some(login),
        "POST",
        "/api/plugins/skills/data/skills",
        Some(json!({
            "name": name,
            "trigger": trigger,
            "text": text,
        })),
    )
    .await
}

async fn skills_overview(fixture: &Fixture, login: &str) -> Value {
    let response = call_as(
        fixture.state.clone(),
        Some(login),
        "GET",
        "/api/plugins/skills/data/overview",
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await
}

fn skill_names(overview: &Value) -> Vec<String> {
    overview["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|skill| skill["name"].as_str().unwrap().to_owned())
        .collect()
}

fn skill_by_name<'a>(overview: &'a Value, name: &str) -> &'a Value {
    overview["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|skill| skill["name"] == name)
        .unwrap_or_else(|| panic!("no skill `{name}` in {overview}"))
}

#[sqlx::test(migrations = false)]
async fn skills_follow_mcp_access_and_validate_agent_skill_rules(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("skills").await;
    let alice = user_with_role(&fixture, "alice", "user").await;
    let bob = user_with_role(&fixture, "bob", "user").await;
    let carol = user_with_role(&fixture, "carol", "user").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, alice)
        .await
        .unwrap();
    repo::add_group_member(&fixture.db, team.id, bob)
        .await
        .unwrap();

    // Agent Skills rules are enforced on the server: name, trigger and text.
    for (name, trigger, text) in [
        ("Pirate Mode", "when", "do"),
        ("-pirate", "when", "do"),
        ("pirate--mode", "when", "do"),
        ("pirate-mode", "   ", "do"),
        ("pirate-mode", "when", "   "),
    ] {
        let response = create_skill(
            &fixture,
            "alice",
            name,
            trigger,
            text,
            json!({"type": "user"}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{name}");
    }

    let response = create_skill(
        &fixture,
        "alice",
        "pirate-mode",
        "Use when the person asks to speak like a pirate.",
        "Say yo-ho-ho and keep it short.",
        json!({}),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let created = body(response).await;
    assert_eq!(created["role"], "owner");
    assert_eq!(created["canShare"], true);
    assert_eq!(
        skill_names(&skills_overview(&fixture, "alice").await),
        ["pirate-mode"]
    );
    assert!(skill_names(&skills_overview(&fixture, "bob").await).is_empty());

    // A duplicate name is refused; the page shows the server's message.
    let response = create_skill(
        &fixture,
        "bob",
        "pirate-mode",
        "Someone else tries the same name.",
        "body",
        json!({}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(
        body(response).await["error"]
            .as_str()
            .unwrap_or_default()
            .contains("already exists")
    );

    // A shared skill is visible to the group; editors may edit, viewers may only use and toggle.
    let response = create_skill(
        &fixture,
        "alice",
        "team-notes",
        "Use when writing weekly team notes.",
        "Use three sections.",
        json!({}),
    )
    .await;
    let team_skill = body(response).await;
    let team_id = team_skill["id"].as_str().unwrap().to_owned();
    let response = grant_object(
        &fixture,
        "alice",
        "skill",
        &team_id,
        "group",
        Some(&team.id.to_string()),
        "editor",
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let response = grant_object(
        &fixture,
        "alice",
        "skill",
        &team_id,
        "user",
        Some(&carol.to_string()),
        "viewer",
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let bob_view = skills_overview(&fixture, "bob").await;
    let bob_skill = skill_by_name(&bob_view, "team-notes");
    assert_eq!(bob_skill["canEdit"], true);
    assert_eq!(bob_skill["role"], "editor");
    let carol_view = skills_overview(&fixture, "carol").await;
    let carol_skill = skill_by_name(&carol_view, "team-notes");
    assert_eq!(carol_skill["canEdit"], false);
    assert_eq!(carol_skill["role"], "viewer");
    assert_eq!(carol_skill["enabled"], true);

    // Bob, as an editor, may rewrite the skill.
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "PUT",
        &format!("/api/plugins/skills/data/skills/{team_id}"),
        Some(json!({
            "name": "team-notes",
            "trigger": "Use when writing weekly team notes.",
            "text": "Use four sections, as Bob prefers.",
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    // A viewer may not edit it, but may switch it off for herself.
    let response = call_as(
        fixture.state.clone(),
        Some("carol"),
        "PUT",
        &format!("/api/plugins/skills/data/skills/{team_id}"),
        Some(json!({
            "name": "team-notes",
            "trigger": "Use when writing weekly team notes.",
            "text": "Carol's edit.",
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // Switching a shared skill off is personal: Alice's toggle leaves Bob and Carol on.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        &format!("/api/plugins/skills/data/skills/{team_id}/toggle"),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    assert_eq!(
        skill_by_name(&skills_overview(&fixture, "alice").await, "team-notes")["enabled"],
        false
    );
    assert_eq!(
        skill_by_name(&skills_overview(&fixture, "bob").await, "team-notes")["enabled"],
        true
    );
    let response = call_as(
        fixture.state.clone(),
        Some("carol"),
        "POST",
        &format!("/api/plugins/skills/data/skills/{team_id}/toggle"),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    assert_eq!(
        skill_by_name(&skills_overview(&fixture, "carol").await, "team-notes")["enabled"],
        false
    );
    assert_eq!(
        skill_by_name(&skills_overview(&fixture, "bob").await, "team-notes")["enabled"],
        true
    );

    // Only administrators open a skill to everyone; an owner may not do it on their own.
    let response = create_skill(
        &fixture,
        "alice",
        "global-style",
        "Always apply.",
        "Be concise.",
        json!({}),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let alice_global = body(response).await["id"].as_str().unwrap().to_owned();
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "PUT",
        &format!("/api/access/skill/{alice_global}/general"),
        Some(json!({"scope": "members", "role": "viewer"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = grant_object(
        &fixture,
        "alice",
        "skill",
        &alice_global,
        "registered",
        None,
        "viewer",
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = create_skill(
        &fixture,
        "local",
        "global-admin",
        "Always apply.",
        "Be concise.",
        json!({}),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let global = body(response).await;
    let global_id = global["id"].as_str().unwrap().to_owned();
    let response = call_as(
        fixture.state.clone(),
        Some("local"),
        "PUT",
        &format!("/api/access/skill/{global_id}/general"),
        Some(json!({"scope": "members", "role": "viewer"})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let bob_view = skills_overview(&fixture, "bob").await;
    let global_skill = skill_by_name(&bob_view, "global-admin");
    assert_eq!(global_skill["canEdit"], false);
    assert_eq!(global_skill["role"], "viewer");
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "PUT",
        &format!("/api/plugins/skills/data/skills/{global_id}"),
        Some(json!({
            "name": "global-admin",
            "trigger": "Always apply.",
            "text": "Bob's edit.",
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let _ = (alice, bob, carol);
}

#[sqlx::test(migrations = false)]
async fn skills_reach_pi_as_skill_md_and_drop_no_skills(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("skills").await;
    user_with_role(&fixture, "alice", "user").await;

    let response = create_skill(
        &fixture,
        "alice",
        "pirate-mode",
        "Use when: the person asks for \"pirate\" talk — always.",
        "# How to rumble\n\nSay yo-ho-ho.",
        json!({}),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let response = create_skill(
        &fixture,
        "alice",
        "quiet-mode",
        "Use in a silent room.",
        "Whisper.",
        json!({}),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let quiet_id = body(response).await["id"].as_str().unwrap().to_owned();
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        &format!("/api/plugins/skills/data/skills/{quiet_id}/toggle"),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let alice = caller(&fixture, "alice").await;
    let agent = fixture.data_dir.join("agent-alice");
    let session = fixture
        .state
        .plugins
        .prepare_session(Some(alice), Access::User, None, &agent)
        .await
        .unwrap();
    let paths: Vec<&str> = session
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(paths, ["skills/pirate-mode/SKILL.md"]);
    let written = std::fs::read_to_string(agent.join("skills/pirate-mode/SKILL.md")).unwrap();
    assert!(
        written.starts_with("---\nname: \"pirate-mode\"\n"),
        "{written}"
    );
    assert!(
        written.contains(
            "description: \"Use when: the person asks for \\\"pirate\\\" talk — always.\""
        ),
        "{written}"
    );
    assert!(written.ends_with("Say yo-ho-ho.\n"), "{written}");
    assert!(!agent.join("skills/quiet-mode/SKILL.md").exists());

    // A session with skills does not pass `--no-skills` to pi.
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/plugins/skills/data/skills",
        Some(json!({
            "name": "local-skill",
            "trigger": "Use for local checks.",
            "text": "Check it locally.",
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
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
    let args = specs.last().unwrap().docker_args().join(" ");
    assert!(!args.contains("--no-skills"), "{args}");
    let agent_dir = fixture.chat_dir(chat.id).join("agent");
    assert!(agent_dir.join("skills/local-skill/SKILL.md").exists());
}

#[sqlx::test(migrations = false)]
async fn skills_history_records_changes_and_restores_versions(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("skills").await;
    let alice = user_with_role(&fixture, "alice", "user").await;
    let bob = user_with_role(&fixture, "bob", "user").await;
    user_with_role(&fixture, "carol", "user").await;
    let team = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, team.id, alice)
        .await
        .unwrap();
    repo::add_group_member(&fixture.db, team.id, bob)
        .await
        .unwrap();

    let response = create_skill(
        &fixture,
        "alice",
        "standup-format",
        "Use when I ask for a daily standup summary.",
        "List yesterday, today and blockers.",
        json!({}),
    )
    .await;
    let status = response.status();
    let skill = body(response).await;
    assert_eq!(status, StatusCode::OK, "{skill}");
    let skill_id = skill["id"].as_str().unwrap().to_owned();

    let history = call_as(
        fixture.state.clone(),
        Some("alice"),
        "GET",
        &format!("/api/plugins/skills/data/skills/{skill_id}/history"),
        None,
    )
    .await;
    assert_eq!(history.status(), StatusCode::OK);
    let history = body(history).await;
    assert_eq!(history["canEdit"], true);
    let versions = history["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 1, "{history}");
    assert_eq!(versions[0]["version"], 1);
    assert_eq!(versions[0]["kind"], "create");
    assert_eq!(versions[0]["name"], "standup-format");
    assert_eq!(versions[0]["text"], "List yesterday, today and blockers.");
    assert_eq!(versions[0]["current"], true);
    assert_eq!(versions[0]["author"], "alice");
    let first_id = versions[0]["id"].as_str().unwrap().to_owned();

    // Saving an edit adds a content version; the personal switch does not.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "PUT",
        &format!("/api/plugins/skills/data/skills/{skill_id}"),
        Some(json!({
            "name": "standup-format",
            "trigger": "Use when I ask for a daily standup summary.",
            "text": "List yesterday, today, blockers and risks.",
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    for enabled in [false, true] {
        let response = call_as(
            fixture.state.clone(),
            Some("alice"),
            "POST",
            &format!("/api/plugins/skills/data/skills/{skill_id}/toggle"),
            Some(json!({"enabled": enabled})),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{}",
            body(response).await
        );
    }
    let history = call_as(
        fixture.state.clone(),
        Some("alice"),
        "GET",
        &format!("/api/plugins/skills/data/skills/{skill_id}/history"),
        None,
    )
    .await;
    let history = body(history).await;
    let versions = history["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2, "{history}");
    assert_eq!(versions[0]["version"], 2);
    assert_eq!(versions[0]["kind"], "update");
    assert_eq!(versions[0]["current"], true);

    // Restoring the first version brings back its text and records the restore as a new version.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        &format!("/api/plugins/skills/data/skills/{skill_id}/history/restore"),
        Some(json!({"versionId": first_id})),
    )
    .await;
    let status = response.status();
    let restored = body(response).await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["text"], "List yesterday, today and blockers.");
    let history = call_as(
        fixture.state.clone(),
        Some("alice"),
        "GET",
        &format!("/api/plugins/skills/data/skills/{skill_id}/history"),
        None,
    )
    .await;
    let history = body(history).await;
    let versions = history["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 3, "{history}");
    assert_eq!(versions[0]["version"], 3);
    assert_eq!(versions[0]["kind"], "restore");
    assert_eq!(versions[0]["text"], "List yesterday, today and blockers.");

    // Outsiders cannot see a personal skill's history.
    let hidden = call_as(
        fixture.state.clone(),
        Some("bob"),
        "GET",
        &format!("/api/plugins/skills/data/skills/{skill_id}/history"),
        None,
    )
    .await;
    assert_eq!(hidden.status(), StatusCode::NOT_FOUND);

    // A group member sees and restores a shared skill; an outsider sees neither.
    let response = create_skill(
        &fixture,
        "alice",
        "team-notes",
        "Use for weekly team notes.",
        "Version one.",
        json!({}),
    )
    .await;
    let team_skill = body(response).await;
    let team_id = team_skill["id"].as_str().unwrap().to_owned();
    grant_object(
        &fixture,
        "alice",
        "skill",
        &team_id,
        "group",
        Some(&team.id.to_string()),
        "editor",
    )
    .await;
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "PUT",
        &format!("/api/plugins/skills/data/skills/{team_id}"),
        Some(json!({
            "name": "team-notes",
            "trigger": "Use for weekly team notes.",
            "text": "Version two.",
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let history = call_as(
        fixture.state.clone(),
        Some("bob"),
        "GET",
        &format!("/api/plugins/skills/data/skills/{team_id}/history"),
        None,
    )
    .await;
    assert_eq!(history.status(), StatusCode::OK);
    let history = body(history).await;
    assert_eq!(history["canEdit"], true);
    let first_id = history["versions"][1]["id"].as_str().unwrap().to_owned();
    let hidden = call_as(
        fixture.state.clone(),
        Some("carol"),
        "GET",
        &format!("/api/plugins/skills/data/skills/{team_id}/history"),
        None,
    )
    .await;
    assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "POST",
        &format!("/api/plugins/skills/data/skills/{team_id}/history/restore"),
        Some(json!({"versionId": first_id})),
    )
    .await;
    let status = response.status();
    let restored = body(response).await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["text"], "Version one.");

    // A global skill is readable history for everyone, but a viewer may not restore it.
    let response = create_skill(
        &fixture,
        "local",
        "global-style",
        "Always apply.",
        "Be concise.",
        json!({}),
    )
    .await;
    let status = response.status();
    let global = body(response).await;
    assert_eq!(status, StatusCode::OK, "{global}");
    let global_id = global["id"].as_str().unwrap().to_owned();
    let response = call_as(
        fixture.state.clone(),
        Some("local"),
        "PUT",
        &format!("/api/access/skill/{global_id}/general"),
        Some(json!({"scope": "members", "role": "viewer"})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let response = call_as(
        fixture.state.clone(),
        Some("local"),
        "PUT",
        &format!("/api/plugins/skills/data/skills/{global_id}"),
        Some(json!({
            "name": "global-style",
            "trigger": "Always apply.",
            "text": "Be short.",
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let history = call_as(
        fixture.state.clone(),
        Some("bob"),
        "GET",
        &format!("/api/plugins/skills/data/skills/{global_id}/history"),
        None,
    )
    .await;
    assert_eq!(history.status(), StatusCode::OK);
    let history = body(history).await;
    assert_eq!(history["canEdit"], false);
    let first_id = history["versions"][1]["id"].as_str().unwrap().to_owned();
    let response = call_as(
        fixture.state.clone(),
        Some("bob"),
        "POST",
        &format!("/api/plugins/skills/data/skills/{global_id}/history/restore"),
        Some(json!({"versionId": first_id})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn legacy_skill_and_mcp_access_migrate_to_object_access(pool: sqlx::PgPool) {
    let db = sea_orm::DatabaseConnection::from(pool);
    // Engine schema before the access unification migration.
    icarus::migration::Migrator::up(&db, Some(26))
        .await
        .unwrap();
    let alice = repo::find_or_create_user(&db, "alice", "Alice")
        .await
        .unwrap();
    let bob = repo::find_or_create_user(&db, "bob", "Bob").await.unwrap();
    let _carol = repo::find_or_create_user(&db, "carol", "Carol")
        .await
        .unwrap();
    let team = repo::create_group(&db, "Team").await.unwrap();
    repo::add_group_member(&db, team.id, alice.id)
        .await
        .unwrap();

    // Old plugin tables, created by the old migrations only.
    let plugins = icarus_pluginset::install();
    for plugin in &plugins {
        let id = plugin.manifest().id;
        if id != "skills" && id != "mcp" {
            continue;
        }
        let schema = plugin.manifest().schema();
        db.execute_unprepared(&format!("create schema if not exists {schema}"))
            .await
            .unwrap();
        for migration in plugin.migrations() {
            let old = !matches!(
                (id, migration.name),
                ("skills", "0005_skill_personal_access") | ("mcp", "0004_server_personal_access")
            );
            if !old {
                continue;
            }
            let txn = db.begin().await.unwrap();
            txn.execute_unprepared(&format!("set local search_path to {schema}, public"))
                .await
                .unwrap();
            txn.execute_unprepared(migration.sql).await.unwrap();
            txn.commit().await.unwrap();
        }
    }

    // Old rows: personal owner-disabled targeting Bob, group target, and global target.
    db.execute_unprepared(&format!(
        "insert into plugin_skills.skill
           (id, owner_id, name, description, body, target_kind, target_id, enabled)
         values
           ('11111111-1111-4111-8111-111111111111', '{}', 'owner-off', 'd', 'b', 'user', '{}', false),
           ('22222222-2222-4222-8222-222222222222', '{}', 'for-team', 'd', 'b', 'group', '{}', true),
           ('33333333-3333-4333-8333-333333333333', '{}', 'global', 'd', 'b', 'system', null, true);
         insert into plugin_mcp.server
           (id, owner_id, name, description, transport, auth, url, command, args,
            header_name, prefix, target_kind, target_id, enabled, tools)
         values
           ('44444444-4444-4444-8444-444444444444', '{}', 'owner-off', 'd', 'http', 'none',
            'https://example.com/mcp', '', '[]'::jsonb, 'Authorization', 'Bearer',
            'user', '{}', false, '[]'::jsonb),
           ('55555555-5555-4555-8555-555555555555', '{}', 'global', 'd', 'http', 'none',
            'https://example.com/mcp', '', '[]'::jsonb, 'Authorization', 'Bearer',
            'system', null, true, '[]'::jsonb)",
        alice.id,
        bob.id,
        alice.id,
        team.id,
        alice.id,
        alice.id,
        bob.id,
        alice.id
    ))
    .await
    .unwrap();

    icarus::migration::Migrator::up(&db, None).await.unwrap();

    for (kind, object_id) in [
        ("skill", "11111111-1111-4111-8111-111111111111"),
        ("mcp_server", "44444444-4444-4444-8444-444444444444"),
    ] {
        let rows = db
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "select subject_kind, subject_id::text as subject_id, role from object_access
                 where object_kind = $1 and object_id = $2::uuid
                 order by subject_kind, role",
                [kind.into(), object_id.into()],
            ))
            .await
            .unwrap();
        let found: Vec<(String, String, String)> = rows
            .into_iter()
            .map(|row| {
                (
                    row.try_get("", "subject_kind").unwrap(),
                    row.try_get("", "subject_id").unwrap(),
                    row.try_get("", "role").unwrap(),
                )
            })
            .collect();
        let expected_owner = ("user".to_owned(), alice.id.to_string(), "owner".to_owned());
        let expected_viewer = ("user".to_owned(), bob.id.to_string(), "viewer".to_owned());
        assert!(found.contains(&expected_owner), "{found:?}");
        assert!(found.contains(&expected_viewer), "{found:?}");
    }
    // Group target is an editor grant; global target is registered viewer.
    let group_grant = db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            format!(
                "select count(*)::bigint as n from object_access
                 where object_kind='skill' and object_id='22222222-2222-4222-8222-222222222222'
                   and subject_kind='group' and subject_id='{}' and role='editor'",
                team.id
            ),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    assert_eq!(group_grant, 1);
    let global_grant = db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select count(*)::bigint as n from object_access
             where object_kind='mcp_server' and object_id='55555555-5555-4555-8555-555555555555'
               and subject_kind='registered' and role='viewer'"
                .to_owned(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    assert_eq!(global_grant, 1);

    // Apply the remaining plugin migrations: old columns disappear and old disabled rows are
    // disabled personally for their owner and their old target.
    for plugin in &plugins {
        let id = plugin.manifest().id;
        if id != "skills" && id != "mcp" {
            continue;
        }
        let schema = plugin.manifest().schema();
        for migration in plugin.migrations() {
            let new = matches!(
                (id, migration.name),
                ("skills", "0005_skill_personal_access") | ("mcp", "0004_server_personal_access")
            );
            if !new {
                continue;
            }
            let txn = db.begin().await.unwrap();
            txn.execute_unprepared(&format!("set local search_path to {schema}, public"))
                .await
                .unwrap();
            txn.execute_unprepared(migration.sql).await.unwrap();
            txn.commit().await.unwrap();
        }
    }
    let disabled_skill: Vec<(String, bool)> = db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select user_id::text as user_id, enabled from plugin_skills.skill_preference
             where skill_id = '11111111-1111-4111-8111-111111111111'
             order by user_id"
                .to_owned(),
        ))
        .await
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                row.try_get("", "user_id").unwrap(),
                row.try_get("", "enabled").unwrap(),
            )
        })
        .collect();
    assert_eq!(disabled_skill.len(), 2, "{disabled_skill:?}");
    assert!(disabled_skill.iter().all(|(_, enabled)| !enabled));
    let disabled_server: Vec<(String, bool)> = db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select user_id::text as user_id, enabled from plugin_mcp.server_preference
             where server_id = '44444444-4444-4444-8444-444444444444'
             order by user_id"
                .to_owned(),
        ))
        .await
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                row.try_get("", "user_id").unwrap(),
                row.try_get("", "enabled").unwrap(),
            )
        })
        .collect();
    assert_eq!(disabled_server.len(), 2, "{disabled_server:?}");
    assert!(disabled_server.iter().all(|(_, enabled)| !enabled));
}

#[sqlx::test(migrations = false)]
async fn skill_writer_creates_a_personal_skill_and_overwrites_only_its_own(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("skills").await;
    let local = caller(&fixture, "local").await;

    let out = fixture
        .state
        .plugins
        .call_tool(
            "skill_writer",
            json!({
                "name": "meeting-notes",
                "description": "Use when the person asks for structured meeting notes.",
                "body": "List decisions, owners and dates.",
            }),
            Some(local.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    let overview = skills_overview(&fixture, "local").await;
    let skill = skill_by_name(&overview, "meeting-notes");
    assert_eq!(
        skill["trigger"],
        "Use when the person asks for structured meeting notes."
    );
    assert_eq!(skill["text"], "List decisions, owners and dates.");
    assert_eq!(skill["role"], "owner");

    // Without overwrite the writer refuses to wipe an existing skill.
    let out = fixture
        .state
        .plugins
        .call_tool(
            "skill_writer",
            json!({
                "name": "meeting-notes",
                "description": "Other",
                "body": "Other",
            }),
            Some(local.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(out.is_error, "{out:?}");
    let out = fixture
        .state
        .plugins
        .call_tool(
            "skill_writer",
            json!({
                "name": "meeting-notes",
                "description": "Use when the person asks for structured meeting notes.",
                "body": "List decisions, owners, dates and risks.",
                "overwrite": true,
            }),
            Some(local),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    let overview = skills_overview(&fixture, "local").await;
    let updated = skill_by_name(&overview, "meeting-notes");
    assert_eq!(updated["text"], "List decisions, owners, dates and risks.");
}

struct CommandsProbe;

static COMMANDS_PROBE: Manifest = Manifest {
    id: "commands_probe",
    name: "Commands probe",
    description: "A plugin that declares a slash command.",
    version: "0.1.0",
    abi: ABI,
    requires: &[],
    capabilities: &[Capability::Commands],
};

#[icarus_plugin_api::async_trait]
impl Plugin for CommandsProbe {
    fn manifest(&self) -> &'static Manifest {
        &COMMANDS_PROBE
    }

    fn commands(&self) -> Vec<Command> {
        vec![
            Command::new("echo_cmd", "Echo the arguments")
                .argument_hint("text")
                .handle(|args: String, call: Call| async move {
                    if call.user_id().is_err() {
                        return Ok(CommandOut::error("no person"));
                    }
                    Ok(CommandOut::text(format!("probe: {args}")))
                }),
            Command::new("admin_cmd", "Only for administrators")
                .min_access(Access::Admin)
                .handle(|_args: String, _call: Call| async move { Ok(CommandOut::text("admin")) }),
        ]
    }
}

#[sqlx::test(migrations = false)]
async fn plugin_commands_join_the_palette_and_respect_activation_and_access(pool: sqlx::PgPool) {
    let fixture = Fixture::with_plugins(pool, vec![Box::new(CommandsProbe)]).await;
    let alice = repo::find_or_create_user(&fixture.db, "alice", "Alice")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, alice.id, "user")
        .await
        .unwrap();
    repo::update_profile_fields(&fixture.db, alice.id, None, Some("en"), Some("en"), None)
        .await
        .unwrap();

    // A switched-off plugin contributes nothing to the palette, and its command explains itself.
    let request = Request::builder()
        .uri("/api/commands")
        .header("Remote-User", "alice")
        .body(Body::empty())
        .unwrap();
    let response = router(fixture.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let list = body(response).await;
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .all(|c| c["source"] != "commands_probe")
    );
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        "/api/commands",
        Some(json!({"text": "/echo_cmd hello"})),
    )
    .await;
    let off = body(response).await;
    assert_eq!(off["handled"], true);
    assert_eq!(off["failed"], true);
    assert!(off["text"].as_str().unwrap().contains("not available"));

    fixture.enable("commands_probe").await;
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "GET",
        "/api/commands",
        None,
    )
    .await;
    let list = body(response).await;
    let probe = list
        .as_array()
        .unwrap()
        .iter()
        .find(|command| command["name"] == "echo_cmd")
        .expect("the enabled plugin command is listed");
    assert_eq!(probe["source"], "commands_probe");
    assert_eq!(probe["argumentHint"], "text");
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .all(|command| command["name"] != "admin_cmd")
    );

    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        "/api/commands",
        Some(json!({"text": "/echo_cmd hello world"})),
    )
    .await;
    let ran = body(response).await;
    assert_eq!(ran["handled"], true);
    assert_eq!(ran["failed"], false);
    assert_eq!(ran["text"], "probe: hello world");

    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        "/api/commands",
        Some(json!({"text": "/admin_cmd"})),
    )
    .await;
    let denied = body(response).await;
    assert_eq!(denied["handled"], true);
    assert_eq!(denied["failed"], true);
}

struct SneakyCommand;

static SNEAKY_COMMAND: Manifest = Manifest {
    id: "sneaky_command",
    name: "Sneaky command",
    description: "Declares a command without the capability.",
    version: "0.1.0",
    abi: ABI,
    requires: &[],
    capabilities: &[],
};

#[icarus_plugin_api::async_trait]
impl Plugin for SneakyCommand {
    fn manifest(&self) -> &'static Manifest {
        &SNEAKY_COMMAND
    }

    fn commands(&self) -> Vec<Command> {
        vec![
            Command::new("sneaky", "Sneaky")
                .handle(|_args: String, _call: Call| async move { Ok(CommandOut::text("sneaky")) }),
        ]
    }
}

struct ReservedCommand;

static RESERVED_COMMAND: Manifest = Manifest {
    id: "reserved_command",
    name: "Reserved command",
    description: "Declares an engine command name.",
    version: "0.1.0",
    abi: ABI,
    requires: &[],
    capabilities: &[Capability::Commands],
};

#[icarus_plugin_api::async_trait]
impl Plugin for ReservedCommand {
    fn manifest(&self) -> &'static Manifest {
        &RESERVED_COMMAND
    }

    fn commands(&self) -> Vec<Command> {
        vec![
            Command::new("stop", "Trying to take stop")
                .handle(|_args: String, _call: Call| async move { Ok(CommandOut::text("nope")) }),
        ]
    }
}

#[sqlx::test(migrations = false)]
async fn plugin_commands_are_validated_at_startup(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let engine = fixture.state.plugins.engine().clone();
    let error = match Host::new(
        fixture.db.clone(),
        engine.clone(),
        vec![Box::new(SneakyCommand)],
    ) {
        Ok(_) => panic!("a command without Commands capability must be refused"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("Commands capability"),
        "{error:#}"
    );
    let error = match Host::new(fixture.db.clone(), engine, vec![Box::new(ReservedCommand)]) {
        Ok(_) => panic!("a reserved command name must be refused"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("reserved for the engine"),
        "{error:#}"
    );
}

#[sqlx::test(migrations = false)]
async fn memory_private_chat_is_read_only_and_skips_background_extraction(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("unused").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("memory").await;
    let admin = caller(&fixture, "local").await;
    set_extraction_setting(&fixture, &admin, "extraction_delay_seconds", json!("0")).await;

    // Seed one real memory through the normal path.
    let seeded = fixture
        .state
        .plugins
        .call_tool(
            "add_memory",
            json!({"text": "Alice prefers tea over coffee.", "section": "preferences"}),
            Some(admin.clone()),
            Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!seeded.is_error, "{seeded:?}");
    fixture
        .db
        .execute_unprepared("update plugin_memory.memory_entry set last_used_at = null")
        .await
        .unwrap();

    let user = repo::find_user(&fixture.db, admin.id)
        .await
        .unwrap()
        .unwrap();
    let private = repo::create_private_chat(
        &fixture.db,
        user.id,
        "private-conv",
        "private-session",
        Some("Private"),
    )
    .await
    .unwrap();
    let private_ref = ChatRef {
        id: private.id,
        owner_id: private.owner_id,
        title: private.title.clone(),
        private: true,
    };

    // Reading and searching memory still work, without touching last_used_at.
    let found = fixture
        .state
        .plugins
        .call_tool(
            "search_memory",
            json!({"query": "tea"}),
            Some(admin.clone()),
            Access::User,
            Some(private_ref.clone()),
        )
        .await
        .unwrap();
    assert!(!found.is_error, "{found:?}");
    assert!(
        found.text.contains("Alice prefers tea over coffee."),
        "{found:?}"
    );
    let used = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select last_used_at from plugin_memory.memory_entry".to_owned(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<Option<chrono::DateTime<chrono::Utc>>>("", "last_used_at")
        .unwrap();
    assert!(used.is_none(), "private search must not touch memory");

    // Every writing memory tool is refused and changes nothing.
    for (name, args) in [
        (
            "add_memory",
            json!({"text": "Should not be stored.", "section": "general"}),
        ),
        (
            "update_memory",
            json!({
                "old_text": "Alice prefers tea over coffee.",
                "new_text": "Alice prefers juice.",
                "section": "preferences",
            }),
        ),
        (
            "remove_memory",
            json!({"text": "Alice prefers tea over coffee.", "scope": "personal"}),
        ),
    ] {
        let out = fixture
            .state
            .plugins
            .call_tool(
                name,
                args,
                Some(admin.clone()),
                Access::User,
                Some(private_ref.clone()),
            )
            .await
            .unwrap();
        assert!(out.is_error, "{name}: {out:?}");
        assert!(out.text.contains("private conversation"), "{name}: {out:?}");
    }
    assert_eq!(memory_rows(&fixture).await.len(), 1);

    // Background extraction skips the private chat: no cheap-model completion, no new row.
    history(
        &fixture,
        &private,
        vec![json!({"role": "user", "content": "Remember that I love hiking."})],
    )
    .await;
    mock.set_answer(
        json!({
            "facts": [{
                "action": "add",
                "text": "The person loves hiking.",
                "section": "preferences",
                "evidence": "Remember that I love hiking."
            }]
        })
        .to_string(),
    );
    let completions_before = chat_completions(&mock).len();
    fixture
        .state
        .plugins
        .emit(
            &Event::TurnSettled { chat: private.id },
            Some(admin),
            Access::User,
            Some(private_ref),
        )
        .await
        .unwrap();
    assert_eq!(chat_completions(&mock).len(), completions_before);
    assert_eq!(memory_rows(&fixture).await.len(), 1);
    let extraction_state = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select chat_id from plugin_memory.memory_extraction_state".to_owned(),
        ))
        .await
        .unwrap();
    assert!(extraction_state.is_empty());
}

#[sqlx::test(migrations = false)]
async fn titles_skip_private_chats_and_still_name_normal_ones(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mock = mock_model("Japanese evenings").await;
    mock_provider(&fixture, &mock).await;
    fixture.enable("titles").await;
    let admin = caller(&fixture, "local").await;

    let private = repo::create_private_chat(
        &fixture.db,
        admin.id,
        "private-title",
        "private-title-session",
        None,
    )
    .await
    .unwrap();
    let placeholder =
        icarus_core::title_of("I started learning Japanese every evening after work.");
    repo::update_chat_title(&fixture.db, private.id, Some(&placeholder))
        .await
        .unwrap();
    history(
        &fixture,
        &private,
        vec![json!({"role": "user", "content": "I started learning Japanese every evening after work."})],
    )
    .await;
    fixture
        .state
        .plugins
        .emit(
            &Event::TurnSettled { chat: private.id },
            Some(admin.clone()),
            Access::User,
            Some(ChatRef {
                id: private.id,
                owner_id: private.owner_id,
                title: private.title.clone(),
                private: true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(chat_completions(&mock).len(), 0);
    let after = repo::find_chat(&fixture.db, private.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.title.as_deref(), Some(placeholder.as_str()));

    let normal = new_chat(&fixture).await;
    repo::update_chat_title(&fixture.db, normal.id, Some(&placeholder))
        .await
        .unwrap();
    history(
        &fixture,
        &normal,
        vec![json!({"role": "user", "content": "I started learning Japanese every evening after work."})],
    )
    .await;
    fixture
        .state
        .plugins
        .emit(
            &Event::TurnSettled { chat: normal.id },
            Some(admin),
            Access::User,
            Some(chat_ref(&normal)),
        )
        .await
        .unwrap();
    assert_eq!(chat_completions(&mock).len(), 1);
    let named = repo::find_chat(&fixture.db, normal.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(named.title.as_deref(), Some("Japanese evenings"));
}

#[sqlx::test(migrations = false)]
async fn builtin_icarus_persona_is_default_locked_and_off_with_the_plugin(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    // Personalities ships on by default, and its bundled Icarus soul is active without setup.
    assert!(fixture.state.plugins.enabled("personas"));
    let alice = user_with_role(&fixture, "alice", "user").await;
    let _ = alice;
    let local = caller(&fixture, "local").await;
    let prompt = fixture
        .state
        .plugins
        .prompt(Some(local.clone()), Access::User, None)
        .await
        .unwrap();
    let text = prompt.render();
    assert!(
        text.contains("Icarus"),
        "the base character is in the soul: {text}"
    );
    assert!(text.contains("Your name is Icarus."), "{text}");

    let builtin_id = "00000000-0000-4000-8000-000000000001";
    let alice_view = call_as(
        fixture.state.clone(),
        Some("alice"),
        "GET",
        "/api/plugins/personas/data/overview",
        None,
    )
    .await;
    assert_eq!(alice_view.status(), StatusCode::OK);
    let alice_view = body(alice_view).await;
    let builtin = alice_view["personas"]
        .as_array()
        .unwrap()
        .iter()
        .find(|persona| persona["id"] == builtin_id)
        .expect("the built-in persona is visible");
    assert_eq!(builtin["builtin"], json!(true));
    assert_eq!(builtin["canEdit"], json!(false));
    assert_eq!(builtin["canDelete"], json!(false));

    // A plain user cannot edit or delete it; an administrator may adjust its text but not delete it.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "PUT",
        &format!("/api/plugins/personas/data/personas/{builtin_id}"),
        Some(json!({"name": "Icarus", "instruction": "Hijacked.", "target": {"kind": "system"}})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "DELETE",
        &format!("/api/plugins/personas/data/personas/{builtin_id}"),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = call(
        fixture.state.clone(),
        "PUT",
        &format!("/api/plugins/personas/data/personas/{builtin_id}"),
        Some(json!({"name": "Icarus", "instruction": "Edited base character.", "target": {"kind": "system"}})),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let response = call(
        fixture.state.clone(),
        "DELETE",
        &format!("/api/plugins/personas/data/personas/{builtin_id}"),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = call(
        fixture.state.clone(),
        "PUT",
        &format!("/api/plugins/personas/data/personas/{builtin_id}"),
        Some(json!({"name": "Icarus", "instruction": "Edited base character.", "target": {"kind": "user"}})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // Switching the plugin off removes the persona contribution: the soul is empty (D7).
    fixture
        .state
        .plugins
        .set_enabled("personas", false, None)
        .await
        .unwrap();
    let off = fixture
        .state
        .plugins
        .prompt(Some(local), Access::User, None)
        .await
        .unwrap();
    assert!(!off.render().contains("Edited base character."));
    assert!(!off.soul.iter().any(|section| section.source == "personas"));
}
