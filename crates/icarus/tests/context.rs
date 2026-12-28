//! The context manager: exact prompt inspection without mutating the database or workspace.

mod common;

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::http::AppState;
use icarus::repo;
use icarus_plugin_api::{
    ABI, Access, Call, Capability, Extension, Manifest, Plugin, PromptPart, RouteEnv, ScopeKind,
    Section, SettingDef, Tool, ToolOut, Value,
};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde_json::{Value as Json, json};
use tower::ServiceExt;
use uuid::Uuid;

use common::Fixture;

async fn call_as(
    state: AppState,
    user: Option<&str>,
    method: &str,
    uri: &str,
    body: Option<Json>,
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
    icarus::http::router(state)
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap()
}

async fn body(response: Response) -> Json {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Json::Null)
}

async fn caller(fixture: &Fixture, login: &str) -> icarus_plugin_api::UserRef {
    let user = repo::find_or_create_user(&fixture.db, login, login)
        .await
        .unwrap();
    icarus::plugin_engine::caller(&user)
}

async fn user_with_role(fixture: &Fixture, login: &str, role: &str) -> Uuid {
    let user = repo::find_or_create_user(&fixture.db, login, login)
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, user.id, role)
        .await
        .unwrap();
    user.id
}

async fn new_chat(fixture: &Fixture, login: &str, title: &str) -> Uuid {
    let response = call_as(
        fixture.state.clone(),
        Some(login),
        "POST",
        "/api/chats",
        Some(json!({ "title": title })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = body(response).await;
    created["id"].as_str().unwrap().parse().unwrap()
}

async fn exec(fixture: &Fixture, sql: &str) {
    fixture
        .db
        .execute_unprepared(sql)
        .await
        .unwrap_or_else(|error| panic!("{error}: {sql}"));
}

/// Every file and directory under `root`, sorted, with file contents. A missing root is empty.
fn snapshot_dir(root: &Path) -> Vec<(String, Option<Vec<u8>>)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Option<Vec<u8>>)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if path.is_dir() {
                out.push((relative, None));
                walk(root, &path, out);
            } else {
                out.push((relative, std::fs::read(&path).ok()));
            }
        }
    }
    let mut out = Vec::new();
    if root.exists() {
        out.push((String::new(), None));
        walk(root, root, &mut out);
    }
    out.sort();
    out
}

fn assert_no_words(value: &Json) {
    match value {
        Json::Object(object) => {
            assert!(!object.contains_key("words"), "words leaked: {value}");
            for child in object.values() {
                assert_no_words(child);
            }
        }
        Json::Array(items) => {
            for item in items {
                assert_no_words(item);
            }
        }
        _ => {}
    }
}

fn assert_report_sums(value: &Json) {
    let prompt = value["prompt"].as_str().unwrap();
    let chars = prompt.chars().count();
    assert_eq!(value["chars"], chars, "prompt chars");
    assert_eq!(value["tokensEstimate"], chars.div_ceil(4), "prompt tokens");
    let mut part_chars = 0usize;
    for part in value["parts"].as_array().unwrap() {
        let chars = part["chars"].as_u64().unwrap() as usize;
        assert_eq!(part["tokensEstimate"], chars.div_ceil(4));
        let mut source_chars = 0usize;
        for source in part["sources"].as_array().unwrap() {
            let chars = source["chars"].as_u64().unwrap() as usize;
            assert_eq!(source["tokensEstimate"], chars.div_ceil(4));
            let mut block_chars = 0usize;
            for block in source["blocks"].as_array().unwrap() {
                let text = block["text"].as_str().unwrap();
                let chars = block["chars"].as_u64().unwrap() as usize;
                assert_eq!(chars, text.chars().count(), "block chars");
                assert_eq!(block["tokensEstimate"], chars.div_ceil(4));
                assert!(matches!(
                    block["kind"].as_str(),
                    Some("section" | "collection" | "tool")
                ));
                assert!(block.get("heading").is_none());
                block_chars += chars;
            }
            assert_eq!(source["chars"], block_chars, "source chars");
            source_chars += block_chars;
        }
        assert_eq!(part["chars"], source_chars, "part chars");
        part_chars += source_chars;
    }
    assert_eq!(value["chars"], part_chars, "parts cover the prompt");
    assert_no_words(value);

    let schemas = &value["toolSchemas"];
    let schemas_chars = schemas["chars"].as_u64().unwrap() as usize;
    assert_eq!(schemas["tokensEstimate"], schemas_chars.div_ceil(4));
    let mut total = 0usize;
    for tool in schemas["tools"].as_array().unwrap() {
        let schema = tool["schema"].as_str().unwrap();
        let chars = tool["chars"].as_u64().unwrap() as usize;
        assert_eq!(chars, schema.chars().count());
        assert_eq!(tool["tokensEstimate"], chars.div_ceil(4));
        let parsed: Json = serde_json::from_str(schema).unwrap();
        assert_eq!(
            schema,
            serde_json::to_string(&parsed).unwrap(),
            "compact JSON"
        );
        total += chars;
    }
    assert_eq!(schemas["chars"], total, "schema total");
}

fn part<'a>(report: &'a Json, key: &str) -> Option<&'a Json> {
    report["parts"]
        .as_array()?
        .iter()
        .find(|part| part["key"] == key)
}

fn source<'a>(report: &'a Json, key: &str, id: &str) -> Option<&'a Json> {
    part(report, key)?["sources"]
        .as_array()?
        .iter()
        .find(|source| source["id"] == id)
}

fn source_ids(part: &Json) -> Vec<String> {
    part["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| source["id"].as_str().unwrap().to_owned())
        .collect()
}

// ---------------------------------------------------------------- test plugins

/// A plugin with both a Rust tool and an extension tool: the report merges non-adjacent blocks
/// of one source without reordering the rendered tool catalog.
struct Hybrid;

static HYBRID: Manifest = Manifest {
    id: "hybrid",
    name: "Hybrid",
    version: "0.1.0",
    description: "A test plugin with a Rust tool and an extension tool.",
    abi: ABI,
    requires: &[],
    capabilities: &[Capability::Tools, Capability::PiExtension],
};

#[icarus_plugin_api::async_trait]
impl Plugin for Hybrid {
    fn manifest(&self) -> &'static Manifest {
        &HYBRID
    }

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::read("hybrid_rust", "A Rust tool from the hybrid plugin")
                .handle(|_args: Value, _call: Call| async move { Ok(ToolOut::text("ok")) }),
        ]
    }

    fn extensions(&self) -> Vec<Extension> {
        vec![Extension::new("hybrid.ts", "export {};").tools(&[(
            "hybrid_ext",
            "An extension tool from the hybrid plugin",
            icarus_plugin_api::ToolMode::ReadOnly,
        )])]
    }
}

/// Empty and whitespace-only prompt shapes, to keep the integration partition exact.
struct Shapes;

static SHAPES: Manifest = Manifest {
    id: "shapes",
    name: "Shapes",
    version: "0.1.0",
    description: "A test plugin with empty prompt sections.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Prompt(PromptPart::Soul),
        Capability::Prompt(PromptPart::Context),
        Capability::Prompt(PromptPart::Rules),
    ],
};

#[icarus_plugin_api::async_trait]
impl Plugin for Shapes {
    fn manifest(&self) -> &'static Manifest {
        &SHAPES
    }

    async fn prompt(&self, _call: &Call) -> Vec<Section> {
        vec![
            Section::soul("", "   "),
            Section::context("", ""),
            Section::context("Empty body", ""),
            Section::context("", "Untitled body"),
            Section::context("Body", "Context body"),
            Section::rules("", "   "),
        ]
    }
}

/// A plugin whose prompt reads both a secret setting (resolved by the host) and its own
/// audited vault door, to prove inspection does not touch either.
struct SecretProbe;

static SECRET_PROBE: Manifest = Manifest {
    id: "secret_probe",
    name: "Secret probe",
    version: "0.1.0",
    description: "A test plugin with secret settings and a secret door.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Prompt(PromptPart::Context),
        Capability::Settings,
        Capability::Secrets,
    ],
};

#[icarus_plugin_api::async_trait]
impl Plugin for SecretProbe {
    fn manifest(&self) -> &'static Manifest {
        &SECRET_PROBE
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::secret("token", "Token")]
    }

    async fn prompt(&self, call: &Call) -> Vec<Section> {
        let setting = call.text("token").unwrap_or_default();
        let door = match call.secrets() {
            Ok(secrets) => secrets
                .get("door_token")
                .await
                .unwrap_or_default()
                .unwrap_or_default(),
            Err(_) => String::new(),
        };
        vec![
            Section::context(
                "Secret probe",
                format!("Setting token: {setting}\nDoor token: {door}"),
            )
            .order(15),
        ]
    }
}

/// A mock OpenAI-compatible endpoint, to prove prompt inspection makes no model request.
struct MockModel {
    url: String,
    requests: Arc<Mutex<Vec<Json>>>,
}

async fn mock_model() -> MockModel {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |axum::Json(request): axum::Json<Json>| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(request);
                axum::Json(json!({
                    "choices": [{"message": {"role": "assistant", "content": "unexpected"}}]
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

// ---------------------------------------------------------------- tests

#[sqlx::test(migrations = false)]
async fn context_report_matches_session_and_never_mutates(pool: sqlx::PgPool) {
    let fixture = Fixture::with_plugins(pool, vec![Box::new(Hybrid)]).await;
    let mock = mock_model().await;
    fixture
        .add_provider("custom", "Mock", &mock.url, &["mock-model"])
        .await;
    for plugin in [
        "personas", "memory", "recall", "clock", "artifact", "hybrid",
    ] {
        fixture.enable(plugin).await;
    }
    let local = caller(&fixture, "local").await;
    let owner = local.id;

    let persona = Uuid::new_v4();
    exec(
        &fixture,
        &format!(
            "insert into plugin_personas.persona (id, owner_id, name, instruction, target_kind, target_id)
             values ('{persona}', '{owner}', 'Voice', 'Speak as the report voice.', 'user', '{owner}')"
        ),
    )
    .await;

    let chat_id = new_chat(&fixture, "local", "Report chat").await;
    let chat = repo::find_chat(&fixture.db, chat_id)
        .await
        .unwrap()
        .unwrap();
    let chat_ref = icarus_plugin_api::ChatRef {
        id: chat.id,
        owner_id: chat.owner_id,
        title: chat.title.clone(),
        private: chat.private,
    };

    let memory = Uuid::new_v4();
    let collection = Uuid::new_v4();
    exec(
        &fixture,
        &format!(
            "insert into plugin_memory.memory_collection (id, owner_id, scope, name, description)
             values ('{collection}', '{owner}', 'personal', 'preferences', 'Facts about preferences.');
             insert into plugin_memory.memory_record (id, collection_id, text)
             values ('{memory}', '{collection}', 'The report fact.')"
        ),
    )
    .await;

    let artifact = Uuid::new_v4();
    let item = Uuid::new_v4();
    exec(
        &fixture,
        &format!(
            "insert into plugin_artifact.artifact (id, owner_id, item_id, chat_id, title, html, files)
             values ('{artifact}', '{owner}', '{item}', '{chat_id}', 'Report artifact', '<h1>Report</h1>', '{{\"style.css\":\"body{{}}\"}}')"
        ),
    )
    .await;

    let workspace = fixture.user_workspace(owner);
    let artifact_dir = workspace.join("artifacts").join(artifact.to_string());
    std::fs::create_dir_all(&artifact_dir).unwrap();
    std::fs::write(artifact_dir.join("index.html"), "<h1>Report</h1>").unwrap();
    std::fs::write(artifact_dir.join("style.css"), "body{}").unwrap();

    // The context plugin contributes nothing: enabling it leaves the session unchanged.
    let before_context = fixture
        .state
        .plugins
        .session(Some(local.clone()), Access::User, Some(chat_ref.clone()))
        .await
        .unwrap();
    fixture.enable("context").await;
    let session = fixture
        .state
        .plugins
        .session(Some(local.clone()), Access::User, Some(chat_ref.clone()))
        .await
        .unwrap();
    assert_eq!(before_context.prompt, session.prompt);
    assert_eq!(before_context.prompt_hash, session.prompt_hash);
    assert_eq!(before_context.tools, session.tools);
    assert_eq!(before_context.tool_defs.len(), session.tool_defs.len());

    // The real session touched memory and materialized the artifact. Reset the touch and take
    // snapshots; the report must leave both untouched.
    exec(
        &fixture,
        "update plugin_memory.memory_record set last_used_at = null",
    )
    .await;
    let db_before = db_snapshot(&fixture).await;
    let workspace_before = snapshot_dir(&workspace);

    let response = call_as(
        fixture.state.clone(),
        Some("local"),
        "GET",
        &format!("/api/plugins/context/data/report?chatId={chat_id}"),
        None,
    )
    .await;
    let status = response.status();
    let report = body(response).await;
    assert_eq!(status, StatusCode::OK, "{report}");

    // Exact fidelity with the session prompt and hash.
    assert_eq!(report["prompt"].as_str().unwrap(), session.prompt);
    assert_eq!(report["hash"].as_str().unwrap(), session.prompt_hash);

    // No database or workspace mutation, including memory touch and artifact materialization.
    assert_eq!(db_snapshot(&fixture).await, db_before);
    assert_eq!(snapshot_dir(&workspace), workspace_before);
    assert!(mock.requests.lock().unwrap().is_empty(), "no model call");

    // Chat metadata and own chat list.
    assert_eq!(report["chat"]["id"], chat_id.to_string());
    assert_eq!(report["chat"]["title"], "Report chat");
    assert_eq!(report["chat"]["ownerId"], owner.to_string());
    assert!(
        report["chats"]
            .as_array()
            .unwrap()
            .iter()
            .any(|chat| chat["id"] == chat_id.to_string() && chat["title"] == "Report chat"),
        "{report}"
    );

    assert_report_sums(&report);

    // Sources: persona soul/rules, memory context, recall context, engine language rule.
    let soul = part(&report, "soul").expect("soul part");
    assert_eq!(source_ids(soul), ["personas"]);
    let personas = source(&report, "soul", "personas").unwrap();
    assert_eq!(personas["name"], "Personalities");
    assert_eq!(personas["kind"], "plugin");
    assert!(
        personas["blocks"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Speak as the report voice."),
        "{personas}"
    );

    let context = part(&report, "context").expect("context part");
    let ids = source_ids(context);
    assert!(ids.contains(&"memory".to_owned()), "{ids:?}");
    assert!(ids.contains(&"recall".to_owned()), "{ids:?}");
    let memory_source = source(&report, "context", "memory").unwrap();
    assert_eq!(memory_source["name"], "Memory");
    let recall_source = source(&report, "context", "recall").unwrap();
    assert_eq!(recall_source["name"], "Recall");
    assert!(
        recall_source["blocks"][0]["text"]
            .as_str()
            .unwrap()
            .contains("The report fact."),
        "{recall_source}"
    );
    let artifact_source = source(&report, "context", "artifact").unwrap();
    assert!(
        artifact_source["blocks"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Its working copy is in"),
        "{artifact_source}"
    );

    assert!(part(&report, "rules").is_some(), "rules part");
    let engine = source(&report, "rules", "engine").expect("engine language rule");
    assert_eq!(engine["name"], "System");
    assert_eq!(engine["kind"], "engine");
    assert!(
        engine["blocks"][0]["text"]
            .as_str()
            .unwrap()
            .contains("### Language"),
        "{engine}"
    );
    assert!(source(&report, "rules", "personas").is_some());

    // Extension tool source and grouping: the hybrid Rust tool is before clock_now, and the
    // hybrid extension tool after it, yet both hybrid blocks merge into one source group.
    assert!(part(&report, "tools").is_some(), "tools part");
    let hybrid = source(&report, "tools", "hybrid").expect("hybrid source");
    assert_eq!(hybrid["name"], "Hybrid");
    let titles: Vec<&str> = hybrid["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Hybrid"]);
    assert_eq!(hybrid["blocks"][0]["kind"], "collection");
    let clock = source(&report, "tools", "clock").expect("clock source");
    assert_eq!(clock["name"], "Clock");
    assert_eq!(clock["blocks"][0]["title"], "Clock");
    assert_eq!(clock["blocks"][0]["kind"], "collection");
    assert!(
        clock["blocks"][0]["text"]
            .as_str()
            .unwrap()
            .contains("- `clock_now`"),
        "{clock}"
    );
    let engine = source(&report, "tools", "engine").expect("system tools source");
    assert_eq!(engine["name"], "System");
    assert!(
        engine["blocks"][0]["text"]
            .as_str()
            .unwrap()
            .contains("`get_tools`"),
        "{engine}"
    );

    let prompt = report["prompt"].as_str().unwrap();
    let clock_at = prompt.find("- `clock_now`").unwrap();
    let rust_at = prompt.find("- `hybrid_rust`").unwrap();
    let ext_at = prompt.find("- `hybrid_ext`").unwrap();
    assert!(clock_at < rust_at && rust_at < ext_at, "{prompt}");

    // Context is a pure inspector: it never appears as a prompt source or schema owner.
    for part in report["parts"].as_array().unwrap() {
        for source in part["sources"].as_array().unwrap() {
            assert_ne!(source["id"], "context", "{report}");
            for block in source["blocks"].as_array().unwrap() {
                assert_ne!(
                    block["id"].as_str().unwrap().split(':').nth(1),
                    Some("context")
                );
            }
        }
    }

    // Schemas: extension tools have null schemas and are excluded; compact JSON is measured.
    let schemas = report["toolSchemas"]["tools"].as_array().unwrap();
    let names: Vec<&str> = schemas
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"clock_now"), "{names:?}");
    assert!(!names.contains(&"hybrid_ext"), "{names:?}");
    assert!(names.contains(&"hybrid_rust"), "{names:?}");
    assert!(names.contains(&"add_memory"), "{names:?}");
    for tool in schemas {
        assert_ne!(tool["source"], "context");
    }

    // Removing the working copy does not change the inspected opening: the real session
    // materializes it again, so read-only inspection predicts that same opening and creates
    // nothing.
    std::fs::remove_dir_all(&artifact_dir).unwrap();
    let workspace_before = snapshot_dir(&workspace);
    let response = call_as(
        fixture.state.clone(),
        Some("local"),
        "GET",
        &format!("/api/plugins/context/data/report?chatId={chat_id}"),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let missing = body(response).await;
    assert!(
        missing["prompt"]
            .as_str()
            .unwrap()
            .contains("Its working copy is in"),
        "{missing}"
    );
    assert!(
        !missing["prompt"]
            .as_str()
            .unwrap()
            .contains("Call `fetch_artifact`"),
        "{missing}"
    );
    assert_eq!(snapshot_dir(&workspace), workspace_before);
    assert!(!artifact_dir.exists());
    assert_eq!(db_snapshot(&fixture).await, db_before);

    // The real session recreates the working copy and shows the same opening.
    let session_missing = fixture
        .state
        .plugins
        .session(Some(local.clone()), Access::User, Some(chat_ref.clone()))
        .await
        .unwrap();
    assert!(
        session_missing.prompt.contains("Its working copy is in"),
        "{}",
        session_missing.prompt
    );
    assert_eq!(session_missing.prompt, missing["prompt"].as_str().unwrap());
    assert!(artifact_dir.join("index.html").is_file());
    assert!(artifact_dir.join("style.css").is_file());

    // An invalid file entry makes materialize fail, so both report and session fall back to the
    // fetch text. The report still creates nothing.
    exec(
        &fixture,
        &format!(
            "update plugin_artifact.artifact set files = '{{\"style.css\": 123}}'::jsonb where id = '{artifact}'"
        ),
    )
    .await;
    std::fs::remove_dir_all(&artifact_dir).unwrap();
    exec(
        &fixture,
        "update plugin_memory.memory_record set last_used_at = null",
    )
    .await;
    let db_before = db_snapshot(&fixture).await;
    let workspace_before = snapshot_dir(&workspace);
    let response = call_as(
        fixture.state.clone(),
        Some("local"),
        "GET",
        &format!("/api/plugins/context/data/report?chatId={chat_id}"),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let fallback = body(response).await;
    assert!(
        fallback["prompt"]
            .as_str()
            .unwrap()
            .contains("Call `fetch_artifact`"),
        "{fallback}"
    );
    assert_eq!(snapshot_dir(&workspace), workspace_before);
    assert!(!artifact_dir.exists());
    assert_eq!(db_snapshot(&fixture).await, db_before);

    let session_fallback = fixture
        .state
        .plugins
        .session(Some(local), Access::User, Some(chat_ref))
        .await
        .unwrap();
    assert!(
        session_fallback.prompt.contains("Call `fetch_artifact`"),
        "{}",
        session_fallback.prompt
    );
    assert_eq!(
        session_fallback.prompt,
        fallback["prompt"].as_str().unwrap()
    );
    assert!(
        fixture.prompts().is_empty(),
        "no pi turn was started during inspection"
    );
    assert!(mock.requests.lock().unwrap().is_empty(), "no model call");
}

async fn json_snapshot(fixture: &Fixture, sql: &str) -> String {
    let row = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            sql.to_owned(),
        ))
        .await
        .unwrap()
        .unwrap();
    row.try_get::<String>("", "data").unwrap()
}

/// All rows of the tables prompt assembly can touch, as stable JSON text.
async fn db_snapshot(fixture: &Fixture) -> Vec<String> {
    vec![
        json_snapshot(
            fixture,
            "select coalesce(json_agg(t order by t.id), '[]'::json)::text as data
             from (select id, feature, object, owner_kind, owner_id, hint, used_at, used_by, reason,
                          rotated_at
                   from api_key) t",
        )
        .await,
        json_snapshot(
            fixture,
            "select coalesce(json_agg(t order by t.id), '[]'::json)::text as data
             from (select id, key_id, user_id, used_by, reason, created_at from key_use) t",
        )
        .await,
        json_snapshot(
            fixture,
            "select coalesce(json_agg(t order by t.plugin_id, t.scope_kind, t.scope_id nulls first, t.key), '[]'::json)::text as data
             from (select plugin_id, scope_kind, scope_id, key, value from plugin_setting) t",
        )
        .await,
        json_snapshot(
            fixture,
            "select coalesce(json_agg(t order by t.id), '[]'::json)::text as data
             from (select * from plugin_memory.memory_record) t",
        )
        .await,
        json_snapshot(
            fixture,
            "select coalesce(json_agg(t order by t.id), '[]'::json)::text as data
             from (select * from plugin_memory.memory_collection) t",
        )
        .await,
        json_snapshot(
            fixture,
            "select coalesce(json_agg(t order by t.id), '[]'::json)::text as data
             from (select * from plugin_memory.memory_version) t",
        )
        .await,
    ]
}

#[sqlx::test(migrations = false)]
async fn context_report_handles_empty_shapes(pool: sqlx::PgPool) {
    let fixture = Fixture::with_plugins(pool, vec![Box::new(Shapes)]).await;
    fixture.enable("shapes").await;
    fixture.enable("context").await;
    // Personas ships on by default; this test checks the empty-shape rendering, so switch it off.
    fixture
        .state
        .plugins
        .set_enabled("personas", false, None)
        .await
        .unwrap();
    let local = caller(&fixture, "local").await;

    let base = fixture
        .state
        .plugins
        .prompt(Some(local.clone()), Access::User, None)
        .await
        .unwrap();
    let base_text = base.render();
    let mut blocks_text = String::new();
    for block in base.render_blocks() {
        blocks_text.push_str(&block.text);
    }
    assert_eq!(
        blocks_text, base_text,
        "render_blocks -> render byte for byte"
    );

    let session = fixture
        .state
        .plugins
        .session(Some(local), Access::User, None)
        .await
        .unwrap();
    assert_eq!(session.prompt, base_text);

    let response = call_as(
        fixture.state.clone(),
        Some("local"),
        "GET",
        "/api/plugins/context/data/report",
        None,
    )
    .await;
    let status = response.status();
    let report = body(response).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["prompt"].as_str().unwrap(), session.prompt);
    assert_eq!(report["hash"].as_str().unwrap(), session.prompt_hash);
    assert_eq!(report["chat"], Json::Null);
    assert_report_sums(&report);

    // Empty/whitespace soul disappears; context keeps the heading attached to its real section
    // blocks, including the empty and untitled ones.
    assert!(part(&report, "soul").is_none(), "{report}");
    assert!(part(&report, "context").is_some(), "context part");
    let shapes = source(&report, "context", "shapes").unwrap();
    let blocks = shapes["blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 4, "{shapes}");
    assert!(
        blocks[0]["text"]
            .as_str()
            .unwrap()
            .starts_with("## Context\n"),
        "{shapes}"
    );
    let joined: String = blocks
        .iter()
        .map(|block| block["text"].as_str().unwrap())
        .collect();
    assert!(
        joined.starts_with("## Context\n\n### Empty body\n\nUntitled body\n"),
        "{joined:?}"
    );
    let rules = source(&report, "rules", "shapes").unwrap();
    assert_eq!(rules["blocks"][0]["text"], "## Rules\n", "{rules}");
    let engine = source(&report, "rules", "engine").unwrap();
    assert!(
        engine["blocks"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("\n### Language\nLANGUAGE CONTRACT"),
        "{engine}"
    );
}

#[sqlx::test(migrations = false)]
async fn context_report_enforces_chat_permissions(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("context").await;
    fixture.enable("personas").await;

    let alice = user_with_role(&fixture, "alice", "user").await;
    let bob = user_with_role(&fixture, "bob", "user").await;
    let _carol = user_with_role(&fixture, "carol", "user").await;
    user_with_role(&fixture, "root", "admin").await;
    user_with_role(&fixture, "dave", "guest").await;

    let chat_a = new_chat(&fixture, "alice", "Alice chat").await;
    let chat_b = new_chat(&fixture, "alice", "Alice other").await;

    let alpha = Uuid::new_v4();
    let beta = Uuid::new_v4();
    exec(
        &fixture,
        &format!(
            "insert into plugin_personas.persona (id, owner_id, name, instruction, target_kind, target_id)
             values ('{alpha}', '{alice}', 'Alpha', 'Alpha voice.', 'user', '{alice}'),
                    ('{beta}', '{alice}', 'Beta', 'Beta voice.', 'user', '{alice}')"
        ),
    )
    .await;
    exec(
        &fixture,
        &format!(
            "insert into plugin_personas.chat_persona (chat_id, persona_id)
             values ('{chat_b}', '{beta}')"
        ),
    )
    .await;

    // Bob is a viewer on chat A; Carol has no access at all.
    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        &format!("/api/access/chat/{chat_a}/grants"),
        Some(json!({
            "subjectKind": "user",
            "subjectId": bob.to_string(),
            "role": "viewer",
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );

    async fn get(fixture: &Fixture, login: Option<&str>, query: &str) -> (StatusCode, Json) {
        let response = call_as(
            fixture.state.clone(),
            login,
            "GET",
            &format!("/api/plugins/context/data/report{query}"),
            None,
        )
        .await;
        let status = response.status();
        (status, body(response).await)
    }

    // Alice: default prompt uses Alpha; chat B has the chat-specific Beta persona.
    let (status, default) = get(&fixture, Some("alice"), "").await;
    assert_eq!(status, StatusCode::OK, "{default}");
    assert_eq!(default["chat"], Json::Null);
    let chat_ids: Vec<String> = default["chats"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chat| chat["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(chat_ids.contains(&chat_a.to_string()), "{default}");
    assert!(chat_ids.contains(&chat_b.to_string()), "{default}");
    assert!(
        source(&default, "soul", "personas").unwrap()["blocks"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Alpha voice."),
        "{default}"
    );
    let (status, chat_a_report) = get(&fixture, Some("alice"), &format!("?chatId={chat_a}")).await;
    assert_eq!(status, StatusCode::OK, "{chat_a_report}");
    assert_eq!(chat_a_report["chat"]["id"], chat_a.to_string());
    assert_eq!(chat_a_report["chat"]["title"], "Alice chat");
    assert_eq!(chat_a_report["chat"]["ownerId"], alice.to_string());
    assert!(
        source(&chat_a_report, "soul", "personas").unwrap()["blocks"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Alpha voice."),
        "{chat_a_report}"
    );
    let (status, chat_b_report) = get(&fixture, Some("alice"), &format!("?chatId={chat_b}")).await;
    assert_eq!(status, StatusCode::OK, "{chat_b_report}");
    assert!(
        source(&chat_b_report, "soul", "personas").unwrap()["blocks"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Beta voice."),
        "{chat_b_report}"
    );
    assert!(
        !chat_b_report["prompt"]
            .as_str()
            .unwrap()
            .contains("Alpha voice.")
    );
    assert!(
        !chat_a_report["prompt"]
            .as_str()
            .unwrap()
            .contains("Beta voice.")
    );

    // Bob sees only his own and shared chats, and may inspect the shared chat.
    let (status, bob_report) = get(&fixture, Some("bob"), &format!("?chatId={chat_a}")).await;
    assert_eq!(status, StatusCode::OK, "{bob_report}");
    assert_eq!(bob_report["chat"]["ownerId"], alice.to_string());
    let bob_chats: Vec<String> = bob_report["chats"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chat| chat["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(bob_chats, vec![chat_a.to_string()]);

    // An administrator may inspect by id, gets the chat metadata, but not other people's chats
    // in the selector.
    let (status, admin_report) = get(&fixture, Some("root"), &format!("?chatId={chat_a}")).await;
    assert_eq!(status, StatusCode::OK, "{admin_report}");
    assert_eq!(admin_report["chat"]["id"], chat_a.to_string());
    assert_eq!(admin_report["chat"]["title"], "Alice chat");
    assert_eq!(admin_report["chat"]["ownerId"], alice.to_string());
    assert_eq!(admin_report["chats"].as_array().unwrap().len(), 0);

    // Missing and forbidden chats are the same 404, with no existence leak.
    let (forbidden_status, forbidden) =
        get(&fixture, Some("carol"), &format!("?chatId={chat_a}")).await;
    let missing_id = Uuid::new_v4();
    let (missing_status, missing) =
        get(&fixture, Some("carol"), &format!("?chatId={missing_id}")).await;
    assert_eq!(forbidden_status, StatusCode::NOT_FOUND);
    assert_eq!(missing_status, StatusCode::NOT_FOUND);
    assert_eq!(forbidden, missing);
    assert_eq!(forbidden["error"], "chat not found");

    // A guest is refused; a malformed UUID is a JSON 400.
    let (status, guest) = get(&fixture, Some("dave"), "").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{guest}");
    let (status, malformed) = get(&fixture, Some("alice"), "?chatId=not-a-uuid").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{malformed}");
    assert!(malformed["error"].is_string(), "{malformed}");
    assert!(malformed.get("chat").is_none());

    // Malformed percent-encoding is a JSON 400 too, not axum's plain-text rejection; a valid
    // percent-encoded id still works.
    let (status, bad_encoding) = get(&fixture, Some("alice"), "?chatId=%ZZ").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_encoding}");
    assert!(bad_encoding["error"].is_string(), "{bad_encoding}");
    assert!(bad_encoding.get("chat").is_none());
    let encoded = chat_a.to_string().replace('-', "%2D");
    let (status, encoded_report) =
        get(&fixture, Some("alice"), &format!("?chatId={encoded}")).await;
    assert_eq!(status, StatusCode::OK, "{encoded_report}");
    assert_eq!(encoded_report["chat"]["id"], chat_a.to_string());

    // A switched-off plugin is 404.
    fixture
        .state
        .plugins
        .set_enabled("context", false, None)
        .await
        .unwrap();
    let (status, off) = get(&fixture, Some("alice"), "").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{off}");
}

#[sqlx::test(migrations = false)]
async fn context_report_filters_hidden_chats_from_selector(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("context").await;
    fixture.enable("artifact").await;
    user_with_role(&fixture, "alice", "user").await;

    let visible = new_chat(&fixture, "alice", "Visible chat").await;

    let user = caller(&fixture, "alice").await;
    let call = fixture
        .state
        .plugins
        .call("context", Some(user), Access::User, None)
        .await
        .unwrap();
    let hidden = call
        .objects
        .create_chat(Some("Hidden chat"), false)
        .await
        .unwrap();

    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "POST",
        "/api/plugins/artifact/data/artifacts",
        Some(json!({"title": "Hidden artifact"})),
    )
    .await;
    let status = response.status();
    let artifact = body(response).await;
    assert_eq!(status, StatusCode::CREATED, "{artifact}");
    let artifact_chat: Uuid = artifact["chatId"].as_str().unwrap().parse().unwrap();
    assert_ne!(artifact_chat, hidden.id);
    assert_ne!(artifact_chat, visible);

    let response = call_as(
        fixture.state.clone(),
        Some("alice"),
        "GET",
        "/api/plugins/context/data/report",
        None,
    )
    .await;
    let status = response.status();
    let report = body(response).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let chat_ids: Vec<String> = report["chats"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chat| chat["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(chat_ids, vec![visible.to_string()], "{report}");
    assert!(!chat_ids.contains(&hidden.id.to_string()), "{report}");
    assert!(!chat_ids.contains(&artifact_chat.to_string()), "{report}");

    let chats = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select count(*)::text as n from chat".to_owned(),
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chats.try_get::<String>("", "n").unwrap(), "3");
}

#[sqlx::test(migrations = false)]
async fn context_report_resolves_secrets_without_auditing(pool: sqlx::PgPool) {
    let fixture = Fixture::with_plugins(pool, vec![Box::new(SecretProbe)]).await;
    fixture.enable("secret_probe").await;
    fixture.enable("context").await;
    let local = caller(&fixture, "local").await;
    let owner = local.id;

    fixture
        .state
        .plugins
        .write_setting(
            "secret_probe",
            "token",
            ScopeKind::Install,
            None,
            &json!("setting-secret-1111"),
            Some(owner),
        )
        .await
        .unwrap();
    let user = repo::find_user(&fixture.db, owner).await.unwrap().unwrap();
    fixture
        .state
        .keys
        .put(
            icarus::keys::Actor::Person(&user),
            icarus::keys::Feature::plugin("secret_probe"),
            "door_token",
            icarus::keys::Owner::System,
            "door-secret-2222",
        )
        .await
        .unwrap();

    let secret_rows = || async {
        let rows = fixture
            .db
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                "select feature, object, used_at::text, used_by, reason
                 from api_key where feature = 'secret_probe' order by object"
                    .to_owned(),
            ))
            .await
            .unwrap();
        rows.into_iter()
            .map(|row| {
                format!(
                    "{}|{}|{:?}|{:?}|{:?}",
                    row.try_get::<String>("", "feature").unwrap(),
                    row.try_get::<String>("", "object").unwrap(),
                    row.try_get::<Option<String>>("", "used_at").unwrap(),
                    row.try_get::<Option<String>>("", "used_by").unwrap(),
                    row.try_get::<Option<String>>("", "reason").unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    let key_uses = || async {
        let row = fixture
            .db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                "select count(*)::text as n from key_use where used_by = 'secret_probe'".to_owned(),
            ))
            .await
            .unwrap()
            .unwrap();
        row.try_get::<String>("", "n").unwrap()
    };

    let rows_before = secret_rows().await;
    assert_eq!(rows_before.len(), 2);
    assert!(
        rows_before
            .iter()
            .all(|row| row.ends_with("|None|None|None"))
    );
    assert_eq!(key_uses().await, "0");

    let response = call_as(
        fixture.state.clone(),
        Some("local"),
        "GET",
        "/api/plugins/context/data/report",
        None,
    )
    .await;
    let status = response.status();
    let report = body(response).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let prompt = report["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("Setting token: setting-secret-1111"),
        "{prompt}"
    );
    assert!(prompt.contains("Door token: door-secret-2222"), "{prompt}");
    assert_eq!(secret_rows().await, rows_before);
    assert_eq!(key_uses().await, "0");

    // A real session resolves the same values and audits both reads.
    let session = fixture
        .state
        .plugins
        .session(Some(local), Access::User, None)
        .await
        .unwrap();
    assert_eq!(session.prompt, prompt);
    let rows_after = secret_rows().await;
    assert_eq!(rows_after.len(), 2);
    assert!(
        rows_after
            .iter()
            .all(|row| row.contains("|Some(\"secret_probe\")|Some(\"plugin secret_probe"))
    );
    assert_eq!(key_uses().await, "2");
}

#[sqlx::test(migrations = false)]
async fn context_prompt_report_checks_capability_and_enabled(pool: sqlx::PgPool) {
    let fixture = Fixture::with_plugins(pool, vec![Box::new(Hybrid)]).await;
    fixture.enable("hybrid").await;
    let local = caller(&fixture, "local").await;
    let host = fixture.state.plugins.as_ref();

    let hybrid_call = host
        .call("hybrid", Some(local.clone()), Access::User, None)
        .await
        .unwrap();
    let refused = RouteEnv::prompt_report(host, &hybrid_call, None)
        .await
        .unwrap_err();
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert!(
        refused.message.contains("PromptInspect"),
        "{}",
        refused.message
    );

    let context_call = host
        .call("context", Some(local), Access::User, None)
        .await
        .unwrap();
    let disabled = RouteEnv::prompt_report(host, &context_call, None)
        .await
        .unwrap_err();
    assert_eq!(disabled.status, StatusCode::NOT_FOUND);
    assert!(
        disabled.message.contains("switched off"),
        "{}",
        disabled.message
    );
    let disabled_chat = RouteEnv::prompt_chat(host, &context_call, None)
        .await
        .unwrap_err();
    assert_eq!(disabled_chat.status, StatusCode::NOT_FOUND);
}
