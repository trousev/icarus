//! Private conversations: files and memory are read-only, the chat itself stays normal.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::http::{AppState, router};
use icarus::repo;
use icarus_plugin_api::ChatRef;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use common::Fixture;

async fn call(state: AppState, method: &str, uri: &str, body: Option<Value>) -> Response {
    let mut builder = Request::builder().method(method).uri(uri);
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

async fn body(response: Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

async fn create(fixture: &Fixture, title: &str, private: bool) -> Uuid {
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/chats",
        Some(json!({"title": title, "private": private})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = body(response).await;
    assert_eq!(created["private"], private, "{created}");
    created["id"].as_str().unwrap().parse().unwrap()
}

#[sqlx::test(migrations = false)]
async fn private_flag_is_stored_visible_and_immutable(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let private = create(&fixture, "Private talk", true).await;
    let normal = create(&fixture, "Normal talk", false).await;

    let response = call(fixture.state.clone(), "GET", "/api/chats", None).await;
    let chats = body(response).await;
    let items = chats["items"].as_array().unwrap();
    let private_row = items
        .iter()
        .find(|item| item["id"] == private.to_string())
        .unwrap();
    assert_eq!(private_row["private"], true, "{private_row}");
    let normal_row = items
        .iter()
        .find(|item| item["id"] == normal.to_string())
        .unwrap();
    assert_eq!(normal_row["private"], false, "{normal_row}");

    let response = call(
        fixture.state.clone(),
        "GET",
        &format!("/api/chats/{private}"),
        None,
    )
    .await;
    let detail = body(response).await;
    assert_eq!(detail["private"], true, "{detail}");

    // The flag belongs to creation: renaming works, asking to turn it off changes nothing.
    let response = call(
        fixture.state.clone(),
        "PATCH",
        &format!("/api/chats/{private}"),
        Some(json!({"title": "Still private", "private": false})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let updated = body(response).await;
    assert_eq!(updated["title"], "Still private");
    assert_eq!(updated["private"], true, "{updated}");

    let stored = repo::find_chat(&fixture.db, private)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.private);

    // A private chat is still a normal conversation: a message starts a turn.
    let response = call(
        fixture.state.clone(),
        "POST",
        &format!("/api/chats/{private}/messages"),
        Some(json!({"text": "hello"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let stream = response.into_body().collect().await.unwrap().to_bytes();
    let stream = String::from_utf8(stream.to_vec()).unwrap();
    assert!(
        stream.contains("echo: ") && stream.contains("hello"),
        "{stream}"
    );
}

#[sqlx::test(migrations = false)]
async fn private_container_gets_a_read_only_workspace_and_no_write_builtins(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let private = create(&fixture, "Private", true).await;
    let response = call(
        fixture.state.clone(),
        "POST",
        &format!("/api/chats/{private}/messages"),
        Some(json!({"text": "hello"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = response.into_body().collect().await.unwrap();

    let private_chat = repo::find_chat(&fixture.db, private)
        .await
        .unwrap()
        .unwrap();
    let specs = fixture.runtime.specs();
    let spec = specs.last().unwrap();
    assert!(spec.workspace_read_only);
    assert_eq!(
        spec.workspace,
        fixture.user_workspace(private_chat.owner_id)
    );
    let args = spec.docker_args();
    assert!(
        args.contains(&format!(
            "{}:/workspace:ro",
            fixture.user_workspace(private_chat.owner_id).display()
        )),
        "{args:?}"
    );
    let exclude = args
        .iter()
        .position(|arg| arg == "--exclude-tools")
        .expect("--exclude-tools");
    assert_eq!(args[exclude + 1], "write,edit,bash");

    // A normal chat of the same person keeps the writable mount and all tools.
    let normal = create(&fixture, "Normal", false).await;
    let response = call(
        fixture.state.clone(),
        "POST",
        &format!("/api/chats/{normal}/messages"),
        Some(json!({"text": "hello"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = response.into_body().collect().await.unwrap();
    let specs = fixture.runtime.specs();
    let normal_spec = specs.last().unwrap();
    assert!(!normal_spec.workspace_read_only);
    let normal_args = normal_spec.docker_args();
    assert!(
        normal_args.contains(&format!(
            "{}:/workspace:rw",
            fixture.user_workspace(private_chat.owner_id).display()
        )),
        "{normal_args:?}"
    );
    assert!(!normal_args.iter().any(|arg| arg == "--exclude-tools"));
}

#[sqlx::test(migrations = false)]
async fn private_chat_hides_write_tools_and_refuses_them_server_side(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    for plugin in [
        "memory",
        "artifact",
        "mcp",
        "subagents",
        "skills",
        "titles",
        "clock",
        "websearch",
    ] {
        fixture.enable(plugin).await;
    }
    let private = create(&fixture, "Private", true).await;
    let chat = repo::find_chat(&fixture.db, private)
        .await
        .unwrap()
        .unwrap();
    let user = repo::find_user(&fixture.db, chat.owner_id)
        .await
        .unwrap()
        .unwrap();
    let caller = icarus::plugin_engine::caller(&user);
    let chat_ref = ChatRef {
        id: chat.id,
        owner_id: chat.owner_id,
        title: chat.title.clone(),
        private: true,
    };
    fixture
        .db
        .execute_unprepared(&format!(
            "insert into plugin_mcp.server
                (id, owner_id, name, description, transport, auth, url, command, args,
                 header_name, prefix, tools, created_at, updated_at)
             values ('44444444-4444-4444-8444-444444444499', '{}', 'Echo',
                     'Answers pong.', 'http', 'none', 'http://127.0.0.1:9/mcp', '', '[]'::jsonb,
                     'Authorization', 'Bearer',
                     '[{{\"name\":\"ping\",\"description\":\"Answers pong\"}}]'::jsonb,
                     now(), now());
             insert into object_access (object_kind, object_id, subject_kind, subject_id, role)
             values ('mcp_server', '44444444-4444-4444-8444-444444444499', 'user', '{}', 'owner')",
            user.id, user.id
        ))
        .await
        .unwrap();

    let session = fixture
        .state
        .plugins
        .session(
            Some(caller.clone()),
            icarus_plugin_api::Access::User,
            Some(chat_ref.clone()),
        )
        .await
        .unwrap();
    assert!(
        session.extensions.is_empty(),
        "writing extensions leaked into a private session: {:?}",
        session
            .extensions
            .iter()
            .map(|extension| extension.file)
            .collect::<Vec<_>>()
    );
    for present in [
        "get_tools",
        "get_tool_schema",
        "list_artifacts",
        "search_artifacts",
        "search_memory",
        "web_search",
        "web_fetch",
        "clock_now",
    ] {
        assert!(
            session.tools.iter().any(|name| name == present),
            "missing read tool {present}: {:?}",
            session.tools
        );
    }
    for absent in [
        "add_memory",
        "update_memory",
        "remove_memory",
        "publish_artifact",
        "update_artifact",
        "fetch_artifact",
        "propose_scheduled_task",
        "confirm_scheduled_task",
        "subagent",
        "skill_writer",
        "fetch_skill",
        "update_skill",
        "rename_chat",
    ] {
        assert!(
            !session.tools.iter().any(|name| name == absent),
            "write tool {absent} leaked: {:?}",
            session.tools
        );
        assert!(
            !session.prompt.contains(&format!("`{absent}`")),
            "{absent} leaked into the prompt: {}",
            session.prompt
        );
    }
    assert!(
        session.prompt.contains("Private mode"),
        "{}",
        session.prompt
    );
    assert!(
        session.prompt.contains(
            "This is a private conversation: the person's workspace files and memory are read-only"
        ),
        "{}",
        session.prompt
    );
    assert!(
        !session
            .prompt
            .contains("You MUST call remove_memory or update_memory"),
        "the normal memory rules leaked: {}",
        session.prompt
    );
    assert!(
        !session.prompt.contains("### Echo"),
        "the MCP collection leaked into a private prompt: {}",
        session.prompt
    );
    assert!(
        !session.tools.iter().any(|name| name.starts_with("mcp__")),
        "an MCP tool leaked into a private session: {:?}",
        session.tools
    );

    // The host guard holds even when the bridge calls any write tool directly.
    for (name, args) in [
        (
            "add_memory",
            json!({"text": "Should not be stored.", "section": "general"}),
        ),
        (
            "publish_artifact",
            json!({"title": "Nope", "local_html": "/workspace/x.html"}),
        ),
        (
            "skill_writer",
            json!({"name": "nope", "description": "Nope", "body": "Nope"}),
        ),
        ("fetch_skill", json!({"skill": "nope"})),
        (
            "update_skill",
            json!({"skill_id": "44444444-4444-4444-8444-444444444444"}),
        ),
        ("rename_chat", json!({"title": "Nope"})),
        ("mcp__echo__ping", json!({})),
    ] {
        let out = fixture
            .state
            .plugins
            .call_tool(
                name,
                args,
                Some(caller.clone()),
                icarus_plugin_api::Access::User,
                Some(chat_ref.clone()),
            )
            .await
            .unwrap();
        assert!(out.is_error, "{name}: {out:?}");
        assert!(out.text.contains("private conversation"), "{name}: {out:?}");
    }
    let rows = fixture
        .db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id from plugin_memory.memory_record".to_owned(),
        ))
        .await
        .unwrap();
    assert!(rows.is_empty());

    // A normal chat still gets the writing tools and the normal rules.
    let normal = create(&fixture, "Normal", false).await;
    let normal_chat = repo::find_chat(&fixture.db, normal).await.unwrap().unwrap();
    let normal_ref = ChatRef {
        id: normal_chat.id,
        owner_id: normal_chat.owner_id,
        title: normal_chat.title.clone(),
        private: false,
    };
    let normal_session = fixture
        .state
        .plugins
        .session(
            Some(caller),
            icarus_plugin_api::Access::User,
            Some(normal_ref),
        )
        .await
        .unwrap();
    for present in [
        "add_memory",
        "update_memory",
        "remove_memory",
        "publish_artifact",
        "rename_chat",
        "subagent",
    ] {
        assert!(
            normal_session.tools.iter().any(|name| name == present),
            "normal chat lost {present}: {:?}",
            normal_session.tools
        );
    }
    assert!(!normal_session.prompt.contains("Private mode"));
}
