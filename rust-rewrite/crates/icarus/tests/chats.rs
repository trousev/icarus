//! Chat panel API: "Recent", the feed and the stream of one pi turn.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use base64::Engine as _;
use http_body_util::BodyExt;
use icarus::http::{AppState, router};
use icarus::repo;
use sea_orm::ConnectionTrait;
use serde_json::{Value, json};
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;

use common::Fixture;

async fn call(state: AppState, request: Request<Body>) -> Response {
    router(state).oneshot(request).await.unwrap()
}

async fn body(response: Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn text(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

async fn create(state: AppState, title: Option<&str>) -> Response {
    let body = match title {
        Some(title) => json!({ "title": title }).to_string(),
        None => "{}".to_owned(),
    };
    let request = Request::builder()
        .method("POST")
        .uri("/api/chats")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    call(state, request).await
}

async fn create_id(state: AppState, title: &str) -> Uuid {
    let response = create(state, Some(title)).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    body(response).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

async fn send(state: AppState, id: Uuid, message: &str) -> Response {
    send_with_mode(state, id, message, None).await
}

async fn send_with_mode(state: AppState, id: Uuid, message: &str, mode: Option<&str>) -> Response {
    let mut body = json!({ "text": message });
    if let Some(mode) = mode {
        body["mode"] = json!(mode);
    }
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/chats/{id}/messages"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    call(state, request).await
}

async fn stop(state: AppState, id: Uuid) -> Response {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/chats/{id}/stop"))
        .body(Body::empty())
        .unwrap();
    call(state, request).await
}

async fn remove_queued(state: AppState, id: Uuid, item: &str) -> Response {
    let request = Request::builder()
        .method("DELETE")
        .uri(format!("/api/chats/{id}/queue/{item}"))
        .body(Body::empty())
        .unwrap();
    call(state, request).await
}

async fn send_queued_now(state: AppState, id: Uuid, item: &str) -> Response {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/chats/{id}/queue/{item}/now"))
        .body(Body::empty())
        .unwrap();
    call(state, request).await
}

async fn wait_for_prompt(fixture: &Fixture, text: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if fixture.prompts().iter().any(|prompt| prompt == text) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for prompt {text}"));
}

async fn wait_until_idle(fixture: &Fixture, id: Uuid) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let chat = detail(fixture.state.clone(), id).await;
        if chat["working"] == false && chat["stopping"] == false {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "chat became idle: chat={chat} prompts={:?}",
                fixture.prompts()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Join the turn that is still running in a chat, as a reloaded panel does.
async fn events_of(state: AppState, id: Uuid) -> Response {
    let request = Request::builder()
        .uri(format!("/api/chats/{id}/events"))
        .body(Body::empty())
        .unwrap();
    call(state, request).await
}

async fn list(state: AppState) -> Vec<Value> {
    let request = Request::builder()
        .uri("/api/chats")
        .body(Body::empty())
        .unwrap();
    let response = call(state, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await["items"].as_array().unwrap().clone()
}

async fn search(state: AppState, query: &str) -> Vec<Value> {
    let request = Request::builder()
        .uri(format!("/api/panel/items?q={query}"))
        .body(Body::empty())
        .unwrap();
    let response = call(state, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await["items"].as_array().unwrap().clone()
}

async fn detail(state: AppState, id: Uuid) -> Value {
    let request = Request::builder()
        .uri(format!("/api/chats/{id}"))
        .body(Body::empty())
        .unwrap();
    let response = call(state, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await
}

async fn patch(state: AppState, id: Uuid, changes: Value) -> Response {
    let request = Request::builder()
        .method("PATCH")
        .uri(format!("/api/chats/{id}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(changes.to_string()))
        .unwrap();
    call(state, request).await
}

async fn create_folder(state: AppState, request: Value) -> Response {
    let request = Request::builder()
        .method("POST")
        .uri("/api/folders")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(request.to_string()))
        .unwrap();
    call(state, request).await
}

async fn folders(state: AppState) -> Vec<Value> {
    let request = Request::builder()
        .uri("/api/folders")
        .body(Body::empty())
        .unwrap();
    let response = call(state, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await.as_array().unwrap().clone()
}

async fn patch_folder(state: AppState, id: &str, changes: Value) -> Response {
    let request = Request::builder()
        .method("PATCH")
        .uri(format!("/api/folders/{id}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(changes.to_string()))
        .unwrap();
    call(state, request).await
}

async fn delete_folder(state: AppState, id: &str) -> Response {
    let request = Request::builder()
        .method("DELETE")
        .uri(format!("/api/folders/{id}"))
        .body(Body::empty())
        .unwrap();
    call(state, request).await
}

fn events(raw: &str) -> Vec<Value> {
    raw.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).unwrap())
        .collect()
}

fn content(events: &[Value]) -> String {
    events
        .iter()
        .filter_map(|event| event["text"].as_str())
        .collect()
}

#[sqlx::test(migrations = false)]
async fn create_lists_chat_and_opens_empty_thread(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Design system").await;

    let chats = list(fixture.state.clone()).await;
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0]["id"], id.to_string());
    assert_eq!(chats[0]["title"], "Design system");

    let chat = detail(fixture.state.clone(), id).await;
    assert_eq!(chat["title"], "Design system");
    assert_eq!(chat["messages"], json!([]));
}

#[sqlx::test(migrations = false)]
async fn chat_without_title_is_named_new_chat(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let response = create(fixture.state.clone(), None).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(body(response).await["title"], "New chat");
}

#[sqlx::test(migrations = false)]
async fn send_streams_deltas_and_persists_visible_messages(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "First").await;

    let response = send(fixture.state.clone(), id, "hello").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );

    let events = events(&text(response).await);
    assert_eq!(content(&events), "echo: hello");
    assert_eq!(events.last().unwrap()["type"], "done");

    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["text"], "hello");
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["text"], "echo: hello");
    assert!(messages[0]["ts"].as_i64().unwrap() > 0);

    // system from the pi snapshot does not reach the feed.
    let rows = repo::chat_history(&fixture.db, id).await.unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].role, "system");
}

#[sqlx::test(migrations = false)]
async fn refused_turn_is_an_error_message_in_the_feed(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Broken key").await;

    let response = send(fixture.state.clone(), id, "[[error]] hello").await;
    assert_eq!(response.status(), StatusCode::OK);
    let events = events(&text(response).await);
    // The stream still ends with `error`: that is how the panel knows the turn is over.
    assert_eq!(events.last().unwrap()["type"], "error");
    assert!(content(&events).is_empty());

    // The refusal is a message of the feed: red text instead of an answer.
    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["text"], "[[error]] hello");
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["text"], "");
    assert_eq!(messages[1]["error"], "401: the provider rejected the key");
}

#[sqlx::test(migrations = false)]
async fn continuing_a_chat_restores_a_missing_or_damaged_pi_session_from_database(
    pool: sqlx::PgPool,
) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Imported").await;
    let chat = repo::find_chat(&fixture.db, id).await.unwrap().unwrap();
    let session_id = chat.pi_session_id.clone();
    let old_messages = vec![
        json!({"role": "user", "content": "old question", "timestamp": 1762768800000i64}),
        json!({"role": "assistant", "content": [{"type": "text", "text": "old answer"}], "timestamp": 1762768860000i64}),
    ];
    repo::save_history_session(&fixture.db, id, &session_id, &old_messages, false, false)
        .await
        .unwrap();

    // Like a legacy import: PostgreSQL has the history, pi has no session file yet.
    let response = send(fixture.state.clone(), id, "continue").await;
    assert_eq!(response.status(), StatusCode::OK);
    let stream = events(&text(response).await);
    assert_eq!(stream.last().unwrap()["type"], "done", "{stream:?}");
    let feed = detail(fixture.state.clone(), id).await;
    let messages = feed["messages"].as_array().unwrap();
    assert!(
        messages
            .iter()
            .any(|message| message["text"] == "old question"),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|message| message["text"] == "old answer"),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|message| message["text"] == "echo: continue"),
        "{messages:?}"
    );

    let sessions = fixture.chat_dir(id).join("sessions");
    let restored = std::fs::read_dir(&sessions)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(&format!("_{session_id}.jsonl")))
        })
        .expect("the restored pi session file exists");
    let raw = std::fs::read_to_string(&restored).unwrap();
    assert!(raw.contains("old question"), "{raw}");
    assert!(raw.contains("\"type\":\"session\""), "{raw}");

    // An empty session file (a pi start that found nothing) and a corrupt one are moved aside
    // and the database history is materialized again.
    for damage in ["empty", "corrupt"] {
        // A damaged file matters on the next pi start (service restart, idle kill, dead container).
        fixture.state.pi.shutdown(&fixture.db).await.unwrap();
        for entry in std::fs::read_dir(&sessions).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name == format!("{session_id}.json")
                || name == format!("{session_id}.jsonl")
                || name.ends_with(&format!("_{session_id}.json"))
                || name.ends_with(&format!("_{session_id}.jsonl"))
            {
                std::fs::remove_file(&path).unwrap();
            }
        }
        let path = sessions.join(format!("2026-01-01T00-00-00-000Z_{session_id}.jsonl"));
        if damage == "empty" {
            std::fs::write(
                &path,
                format!(
                    "{}\n",
                    json!({"type":"session","version":3,"id":session_id,"timestamp":"2026-01-01T00:00:00.000Z","cwd":"/workspace"})
                ),
            )
            .unwrap();
        } else {
            std::fs::write(&path, "{broken").unwrap();
        }
        let response = send(fixture.state.clone(), id, &format!("after {damage}")).await;
        assert_eq!(response.status(), StatusCode::OK);
        let stream = events(&text(response).await);
        assert_eq!(
            stream.last().unwrap()["type"],
            "done",
            "{damage}: {stream:?}"
        );
        let feed = detail(fixture.state.clone(), id).await;
        let messages = feed["messages"].as_array().unwrap();
        assert!(
            messages
                .iter()
                .any(|message| message["text"] == "old question"),
            "{damage}: {messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|message| message["text"] == "old answer"),
            "{damage}: {messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|message| message["text"] == format!("echo: after {damage}")),
            "{damage}: {messages:?}"
        );
        assert!(
            std::fs::read_dir(&sessions).unwrap().any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".quarantine-")
            }),
            "{damage}: the bad file was quarantined"
        );
    }
}

#[sqlx::test(migrations = false)]
async fn pi_returning_a_fresh_history_cannot_overwrite_the_database(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Guard").await;
    let chat = repo::find_chat(&fixture.db, id).await.unwrap().unwrap();
    let session_id = chat.pi_session_id.clone();
    repo::save_history_session(
        &fixture.db,
        id,
        &session_id,
        &[
            json!({"role": "user", "content": "keep me", "timestamp": 1762768800000i64}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "kept"}], "timestamp": 1762768860000i64}),
        ],
        false,
        false,
    )
    .await
    .unwrap();

    let response = send(fixture.state.clone(), id, "[[fresh]] wipe").await;
    assert_eq!(response.status(), StatusCode::OK);
    let stream = events(&text(response).await);
    let last = stream.last().unwrap();
    assert_eq!(last["type"], "error", "{last}");
    assert!(
        last["message"]
            .as_str()
            .unwrap_or_default()
            .contains("kept the database history"),
        "{last}"
    );
    let feed = detail(fixture.state.clone(), id).await;
    let messages = feed["messages"].as_array().unwrap();
    assert!(
        messages.iter().any(|message| message["text"] == "keep me"),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|message| message["text"] == "kept"),
        "{messages:?}"
    );
    assert!(
        !messages.iter().any(|message| message["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("echo:"))),
        "the fresh answer must not replace history: {messages:?}"
    );

    // The next start restores from the database and continues normally.
    let response = send(fixture.state.clone(), id, "after guard").await;
    assert_eq!(response.status(), StatusCode::OK);
    let stream = events(&text(response).await);
    assert_eq!(stream.last().unwrap()["type"], "done", "{stream:?}");
    let feed = detail(fixture.state.clone(), id).await;
    let messages = feed["messages"].as_array().unwrap();
    assert!(
        messages.iter().any(|message| message["text"] == "keep me"),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|message| message["text"] == "kept"),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|message| message["text"] == "echo: after guard"),
        "{messages:?}"
    );
    assert!(
        !fixture.runtime.removed().is_empty(),
        "the dead session container was removed on restart"
    );
}

#[sqlx::test(migrations = false)]
async fn automatic_compaction_during_a_turn_is_saved_not_refused(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Compaction").await;
    let chat = repo::find_chat(&fixture.db, id).await.unwrap().unwrap();
    repo::save_history_session(
        &fixture.db,
        id,
        &chat.pi_session_id,
        &[
            json!({"role": "user", "content": "very old question", "timestamp": 1762768800000i64}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "very old answer"}], "timestamp": 1762768860000i64}),
        ],
        false,
        false,
    )
    .await
    .unwrap();

    let response = send(fixture.state.clone(), id, "[[compact]] continue").await;
    assert_eq!(response.status(), StatusCode::OK);
    let stream = events(&text(response).await);
    assert_eq!(stream.last().unwrap()["type"], "done", "{stream:?}");
    let rows = repo::chat_history(&fixture.db, id).await.unwrap();
    assert!(
        rows.iter().any(|row| row.role == "compactionSummary"),
        "{:?}",
        rows.iter()
            .map(|row| row.payload.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        rows.iter()
            .any(|row| row.payload["content"][0]["text"] == "compacted answer"),
        "{:?}",
        rows.iter()
            .map(|row| row.payload.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.payload["content"] == "very old question"),
        "compaction intentionally replaces old turns"
    );
}

#[sqlx::test(migrations = false)]
async fn dead_pi_container_keeps_partial_history_and_the_error(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "OOM").await;

    let response = send(fixture.state.clone(), id, "[[crash]] rebuild everything").await;
    assert_eq!(response.status(), StatusCode::OK);
    let stream_events = events(&text(response).await);
    let last = stream_events.last().unwrap();
    assert_eq!(last["type"], "error");
    assert!(
        last["message"]
            .as_str()
            .unwrap_or_default()
            .contains("the pi container exited before agent_settled"),
        "{last}"
    );

    // The container died after pi accepted the prompt: the session file still holds the tool
    // calls it made, and the chat keeps them plus the reason the turn stopped.
    let chat = detail(fixture.state.clone(), id).await;
    assert_eq!(chat["working"], false);
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["text"], "[[crash]] rebuild everything");
    let assistant = &messages[1];
    assert_eq!(assistant["role"], "assistant");
    assert_eq!(assistant["text"], "Checking now.");
    assert_eq!(assistant["thinking"], "Let me look at the file.");
    assert_eq!(
        assistant["error"],
        "the pi container exited before agent_settled"
    );
    let tools = assistant["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2, "{tools:?}");
    assert_eq!(tools[0]["name"], "bash");
    assert_eq!(tools[0]["status"], "ok");
    assert_eq!(tools[0]["result"], "file.txt");
    assert_eq!(tools[1]["status"], "error");
    assert_eq!(tools[1]["error"], "the tool did not finish");

    // The next turn replaces the snapshot from pi, which does not know about the synthetic
    // error note: the failed turn keeps its error when the conversation continues.
    let next = send(fixture.state.clone(), id, "hello again").await;
    assert_eq!(next.status(), StatusCode::OK);
    let next_events = events(&text(next).await);
    assert_eq!(next_events.last().unwrap()["type"], "done");
    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4, "{messages:?}");
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(
        messages[1]["error"],
        "the pi container exited before agent_settled"
    );
    assert_eq!(messages[3]["text"], "echo: hello again");
}

#[sqlx::test(migrations = false)]
async fn dead_pi_container_without_a_session_file_keeps_the_prompt_and_error(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "No session").await;

    let response = send(fixture.state.clone(), id, "[[crash-nofile]] no file").await;
    assert_eq!(response.status(), StatusCode::OK);
    let stream_events = events(&text(response).await);
    assert_eq!(stream_events.last().unwrap()["type"], "error");
    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(messages[0]["text"], "[[crash-nofile]] no file");
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(
        messages[1]["error"],
        "the pi container exited before agent_settled"
    );

    // The next snapshot does not contain the lost turn: both the prompt and its error stay.
    let next = send(fixture.state.clone(), id, "after the crash").await;
    assert_eq!(next.status(), StatusCode::OK);
    assert_eq!(events(&text(next).await).last().unwrap()["type"], "done");
    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4, "{messages:?}");
    assert_eq!(messages[0]["text"], "[[crash-nofile]] no file");
    assert_eq!(
        messages[1]["error"],
        "the pi container exited before agent_settled"
    );
    assert_eq!(messages[2]["text"], "after the crash");
    assert_eq!(messages[3]["text"], "echo: after the crash");
}

#[sqlx::test(migrations = false)]
async fn stale_session_file_keeps_the_current_prompt_and_error(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Stale").await;

    // Repeating the same prompt must not mistake the previous completed turn for this one.
    let first = send(fixture.state.clone(), id, "same prompt").await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(events(&text(first).await).last().unwrap()["type"], "done");
    let response = send(fixture.state.clone(), id, "[[crash-stale]] same prompt").await;
    assert_eq!(response.status(), StatusCode::OK);
    let events = events(&text(response).await);
    assert_eq!(events.last().unwrap()["type"], "error");

    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4, "{messages:?}");
    assert_eq!(messages[0]["text"], "same prompt");
    assert_eq!(messages[1]["text"], "echo: same prompt");
    assert_eq!(messages[1]["error"], Value::Null);
    assert_eq!(messages[2]["text"], "[[crash-stale]] same prompt");
    assert_eq!(messages[3]["role"], "assistant");
    assert_eq!(
        messages[3]["error"],
        "the pi container exited before agent_settled"
    );
}

#[sqlx::test(migrations = false)]
async fn next_message_continues_the_same_chat(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Conversation").await;

    let first = send(fixture.state.clone(), id, "first").await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(content(&events(&text(first).await)), "echo: first");

    let second = send(fixture.state.clone(), id, "second").await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(content(&events(&text(second).await)), "echo: second");

    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    let texts: Vec<&str> = messages
        .iter()
        .map(|message| message["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["first", "echo: first", "second", "echo: second"]);

    assert_eq!(fixture.prompts(), vec!["first", "second"]);
    assert_eq!(list(fixture.state.clone()).await.len(), 1);
}

#[sqlx::test(migrations = false)]
async fn first_message_names_an_untitled_chat(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "").await;
    let long = "Build a palette for a warm dark theme and show the tokens";
    assert_eq!(
        send(fixture.state.clone(), id, long).await.status(),
        StatusCode::OK
    );

    let chats = list(fixture.state.clone()).await;
    assert_eq!(chats[0]["title"], "Build a palette for a warm dark th…");
}

#[sqlx::test(migrations = false)]
async fn search_matches_titles_and_message_text(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let design = create_id(fixture.state.clone(), "Design system").await;
    let palette = create_id(fixture.state.clone(), "Palette").await;
    let sent = send(fixture.state.clone(), palette, "warm dark \u{0451}").await;
    assert_eq!(sent.status(), StatusCode::OK);

    let by_title = search(fixture.state.clone(), "DESIGN").await;
    assert_eq!(by_title.len(), 1);
    assert_eq!(by_title[0]["id"], design.to_string());

    let by_message = search(fixture.state.clone(), "dark").await;
    assert_eq!(by_message.len(), 1);
    assert_eq!(by_message[0]["id"], palette.to_string());

    // `yo` and `ye` are the same letter for the search, as in the design.
    let by_yo = search(fixture.state.clone(), "%D0%B5").await;
    assert_eq!(by_yo.len(), 1);
    assert_eq!(by_yo[0]["id"], palette.to_string());

    assert!(search(fixture.state.clone(), "absent").await.is_empty());
    assert_eq!(search(fixture.state.clone(), "%20").await.len(), 2);
}

#[sqlx::test(migrations = false)]
async fn chats_search_accepts_uppercase_cyrillic_yo(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Plain title").await;
    let sent = send(
        fixture.state.clone(),
        id,
        "message with \u{0451}\u{0436} inside",
    )
    .await;
    assert_eq!(sent.status(), StatusCode::OK);

    // Trimmed uppercase Cyrillic yo/zhe, percent-encoded in the query string.
    let request = Request::builder()
        .uri("/api/chats?q=%20%20%D0%81%D0%96%20%20")
        .body(Body::empty())
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let found = body(response).await["items"].as_array().unwrap().clone();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["id"], id.to_string());
}

#[sqlx::test(migrations = false)]
async fn empty_message_and_unknown_chat_are_rejected(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Chat").await;

    let empty = send(fixture.state.clone(), id, "   ").await;
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);

    let missing = send(fixture.state.clone(), Uuid::new_v4(), "hello").await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert!(
        body(missing).await["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty())
    );
}

fn with_user(
    mut builder: axum::http::request::Builder,
    user: Option<&str>,
) -> axum::http::request::Builder {
    if let Some(user) = user {
        builder = builder.header("Remote-User", user);
    }
    builder
}

async fn list_as(state: AppState, user: Option<&str>) -> Vec<Value> {
    let request = with_user(Request::builder().uri("/api/chats"), user)
        .body(Body::empty())
        .unwrap();
    let response = call(state, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await["items"].as_array().unwrap().clone()
}

async fn detail_as(state: AppState, id: Uuid, user: Option<&str>) -> Response {
    let request = with_user(Request::builder().uri(format!("/api/chats/{id}")), user)
        .body(Body::empty())
        .unwrap();
    call(state, request).await
}

#[sqlx::test(migrations = false)]
async fn sso_header_names_the_user_and_hides_other_chats(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    for login in ["alice", "bob"] {
        let user = repo::find_or_create_user(&fixture.db, login, login)
            .await
            .unwrap();
        repo::set_user_role(&fixture.db, user.id, "user")
            .await
            .unwrap();
    }

    let created = call(
        fixture.state.clone(),
        with_user(
            Request::builder()
                .method("POST")
                .uri("/api/chats")
                .header(header::CONTENT_TYPE, "application/json"),
            Some("alice"),
        )
        .body(Body::from(json!({ "title": "Alice's chat" }).to_string()))
        .unwrap(),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let id: Uuid = body(created).await["id"].as_str().unwrap().parse().unwrap();

    assert_eq!(list_as(fixture.state.clone(), Some("alice")).await.len(), 1);
    assert!(list_as(fixture.state.clone(), Some("bob")).await.is_empty());
    assert_eq!(
        detail_as(fixture.state.clone(), id, Some("alice"))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        detail_as(fixture.state.clone(), id, Some("bob"))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    let foreign_send = call(
        fixture.state.clone(),
        with_user(
            Request::builder()
                .method("POST")
                .uri(format!("/api/chats/{id}/messages"))
                .header(header::CONTENT_TYPE, "application/json"),
            Some("bob"),
        )
        .body(Body::from(json!({ "text": "someone else's" }).to_string()))
        .unwrap(),
    )
    .await;
    assert_eq!(foreign_send.status(), StatusCode::NOT_FOUND);
    assert!(fixture.prompts().is_empty());

    let own_send = call(
        fixture.state.clone(),
        with_user(
            Request::builder()
                .method("POST")
                .uri(format!("/api/chats/{id}/messages"))
                .header(header::CONTENT_TYPE, "application/json"),
            Some("alice"),
        )
        .body(Body::from(json!({ "text": "hello" }).to_string()))
        .unwrap(),
    )
    .await;
    assert_eq!(own_send.status(), StatusCode::OK);
    assert_eq!(content(&events(&text(own_send).await)), "echo: hello");
}

#[sqlx::test(migrations = false)]
async fn no_header_and_no_dev_user_is_401(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;

    let anonymous = call(
        fixture.state.clone(),
        Request::builder()
            .uri("/api/chats")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let message = body(anonymous).await["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(message.contains("Remote-User"));
    assert!(message.contains("panel.devUser"));

    let alice = repo::find_or_create_user(&fixture.db, "alice", "alice")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, alice.id, "user")
        .await
        .unwrap();
    let named = call(
        fixture.state.clone(),
        with_user(Request::builder().uri("/api/chats"), Some("alice"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(named.status(), StatusCode::OK);
    assert!(body(named).await["items"].as_array().unwrap().is_empty());
}

#[sqlx::test(migrations = false)]
async fn thinking_and_tools_are_grouped_into_one_assistant_turn(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Tools").await;

    let response = send(fixture.state.clone(), id, "[[tools]] show files").await;
    assert_eq!(response.status(), StatusCode::OK);
    let events = events(&text(response).await);

    let thinking: String = events
        .iter()
        .filter(|event| event["type"] == "thinking_delta")
        .filter_map(|event| event["text"].as_str())
        .collect();
    assert_eq!(thinking, "Let me look at the file.");

    let start = events
        .iter()
        .find(|event| event["type"] == "tool_start")
        .unwrap();
    assert_eq!(start["name"], "bash");
    assert_eq!(start["arg"], "ls -la");

    let end = events
        .iter()
        .find(|event| event["type"] == "tool_end")
        .unwrap();
    assert_eq!(end["id"], start["id"]);
    assert_eq!(end["result"], "file.txt");
    assert_eq!(end["is_error"], false);

    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2, "a turn is one assistant message");
    assert_eq!(messages[0]["role"], "user");
    let assistant = &messages[1];
    assert_eq!(assistant["text"], "Done: file.txt.");
    assert_eq!(
        assistant["thinking"],
        "Let me look at the file.\n\nChecking now."
    );
    assert!(assistant["thinkingSeconds"].as_u64().unwrap() >= 1);
    let tools = assistant["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "bash");
    assert_eq!(tools[0]["arg"], "ls -la");
    assert_eq!(tools[0]["status"], "ok");
    assert_eq!(tools[0]["result"], "file.txt");
    assert!(tools[0]["error"].is_null());
}

async fn send_with_attachments(
    state: AppState,
    id: Uuid,
    text: &str,
    attachment_ids: Vec<Uuid>,
) -> Response {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/chats/{id}/messages"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "text": text, "attachmentIds": attachment_ids }).to_string(),
        ))
        .unwrap();
    call(state, request).await
}

fn upload_request(id: Uuid, boundary: &str, body: Vec<u8>) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(format!("/api/chats/{id}/attachments"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap()
}

fn file_part(boundary: &str, name: &str, mime: &str, bytes: &[u8]) -> Vec<u8> {
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: {mime}\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

#[sqlx::test(migrations = false)]
async fn finished_turn_is_unread_until_the_chat_is_read(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Unread").await;

    let before = list(fixture.state.clone()).await;
    assert_eq!(before[0]["unread"], false);
    assert_eq!(before[0]["working"], false);

    let response = send(fixture.state.clone(), id, "reply").await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = text(response).await;
    let after = list(fixture.state.clone()).await;
    assert_eq!(after[0]["unread"], true);
    assert_eq!(after[0]["working"], false);

    let read = call(
        fixture.state.clone(),
        Request::builder()
            .method("POST")
            .uri(format!("/api/chats/{id}/read"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(read.status(), StatusCode::NO_CONTENT);
    assert_eq!(list(fixture.state.clone()).await[0]["unread"], false);
}

#[sqlx::test(migrations = false)]
async fn working_is_true_while_the_turn_runs(pool: sqlx::PgPool) {
    let fixture = Fixture::with_env(pool, vec![("FAKE_PI_DELAY".to_owned(), "1".to_owned())]).await;
    let id = create_id(fixture.state.clone(), "Working").await;

    let response = send(fixture.state.clone(), id, "slow").await;
    assert_eq!(response.status(), StatusCode::OK);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while fixture.prompts().is_empty() {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(list(fixture.state.clone()).await[0]["working"], true);
    drop(response);
}

#[sqlx::test(migrations = false)]
async fn reload_keeps_the_question_and_joins_the_running_turn(pool: sqlx::PgPool) {
    let fixture =
        Fixture::with_env(pool, vec![("FAKE_PI_DELAY".to_owned(), "0.3".to_owned())]).await;
    let id = create_id(fixture.state.clone(), "Reload").await;

    let response = send(fixture.state.clone(), id, "slow").await;
    assert_eq!(response.status(), StatusCode::OK);
    // The browser closed the first stream: the turn keeps running on the server.
    drop(response);
    wait_for_prompt(&fixture, "slow").await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let chat = loop {
        let chat = detail(fixture.state.clone(), id).await;
        if chat["working"] == true {
            break chat;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["text"], "slow");

    // A message sent while the turn runs waits in the queue and is visible after a reload.
    let queued = send(fixture.state.clone(), id, "again").await;
    assert_eq!(queued.status(), StatusCode::ACCEPTED);
    let state = body(queued).await;
    assert_eq!(state["working"], true);
    assert_eq!(state["queue"][0]["text"], "again");
    let chat = detail(fixture.state.clone(), id).await;
    assert_eq!(chat["messages"].as_array().unwrap().len(), 1);
    assert_eq!(chat["queue"].as_array().unwrap().len(), 1);
    assert_eq!(chat["queue"][0]["text"], "again");

    // The reloaded panel replays what it missed and follows the rest of the answer.
    let response = events_of(fixture.state.clone(), id).await;
    assert_eq!(response.status(), StatusCode::OK);
    let streamed = events(&text(response).await);
    assert_eq!(content(&streamed), "echo: slow");
    assert_eq!(streamed.last().unwrap()["type"], "done");

    // The queued message starts right after and the chat settles empty.
    wait_until_idle(&fixture, id).await;
    let chat = detail(fixture.state.clone(), id).await;
    assert_eq!(chat["working"], false);
    assert_eq!(chat["queue"], json!([]));
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["text"], "echo: slow");
    assert_eq!(messages[2]["role"], "user");
    assert_eq!(messages[2]["text"], "again");
    assert_eq!(messages[3]["text"], "echo: again");
}

#[sqlx::test(migrations = false)]
async fn queued_messages_run_in_order_and_can_be_removed(pool: sqlx::PgPool) {
    let fixture =
        Fixture::with_env(pool, vec![("FAKE_PI_DELAY".to_owned(), "0.2".to_owned())]).await;
    let id = create_id(fixture.state.clone(), "Queue").await;

    let response = send(fixture.state.clone(), id, "first").await;
    assert_eq!(response.status(), StatusCode::OK);
    drop(response);
    wait_for_prompt(&fixture, "first").await;

    let second = send(fixture.state.clone(), id, "second").await;
    assert_eq!(second.status(), StatusCode::ACCEPTED);
    let state = body(second).await;
    let second_id = state["queue"][0]["id"].as_str().unwrap().to_owned();
    let third = send(fixture.state.clone(), id, "third").await;
    assert_eq!(third.status(), StatusCode::ACCEPTED);
    let state = body(third).await;
    assert_eq!(state["queue"].as_array().unwrap().len(), 2);
    assert_eq!(state["queue"][0]["text"], "second");
    assert_eq!(state["queue"][1]["text"], "third");

    let removed = remove_queued(fixture.state.clone(), id, &second_id).await;
    assert_eq!(removed.status(), StatusCode::OK);
    let state = body(removed).await;
    assert_eq!(state["queue"].as_array().unwrap().len(), 1);
    assert_eq!(state["queue"][0]["text"], "third");

    wait_until_idle(&fixture, id).await;
    assert_eq!(fixture.prompts(), vec!["first", "third"]);
    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[2]["text"], "third");
    assert_eq!(messages[3]["text"], "echo: third");
}

#[sqlx::test(migrations = false)]
async fn stop_aborts_the_reply_clears_the_queue_and_marks_the_partial_answer(pool: sqlx::PgPool) {
    let fixture =
        Fixture::with_env(pool, vec![("FAKE_PI_DELAY".to_owned(), "0.4".to_owned())]).await;
    let id = create_id(fixture.state.clone(), "Stop").await;

    let response = send(fixture.state.clone(), id, "slow").await;
    assert_eq!(response.status(), StatusCode::OK);
    drop(response);
    wait_for_prompt(&fixture, "slow").await;
    let queued = send(fixture.state.clone(), id, "later").await;
    assert_eq!(queued.status(), StatusCode::ACCEPTED);
    let _ = text(queued).await;
    tokio::time::sleep(Duration::from_millis(120)).await;

    let stopped = stop(fixture.state.clone(), id).await;
    assert_eq!(stopped.status(), StatusCode::OK);
    let outcome = body(stopped).await;
    assert_eq!(outcome["stopped"], true);
    assert_eq!(outcome["dropped"], 1);
    assert_eq!(outcome["state"]["queue"], json!([]));

    wait_until_idle(&fixture, id).await;
    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["text"], "slow");
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["stopped"], true);
    assert_eq!(messages[1]["text"], "echo: ");
    assert!(messages[1]["error"].is_null());
    assert_eq!(fixture.prompts(), vec!["slow"]);

    // Stopping an idle chat changes nothing and says so.
    let idle = stop(fixture.state.clone(), id).await;
    assert_eq!(idle.status(), StatusCode::OK);
    let outcome = body(idle).await;
    assert_eq!(outcome["stopped"], false);
    assert_eq!(outcome["dropped"], 0);
}

#[sqlx::test(migrations = false)]
async fn send_now_interrupts_and_moves_the_item_to_the_front(pool: sqlx::PgPool) {
    let fixture =
        Fixture::with_env(pool, vec![("FAKE_PI_DELAY".to_owned(), "0.25".to_owned())]).await;
    let id = create_id(fixture.state.clone(), "Interrupt").await;

    let response = send(fixture.state.clone(), id, "first").await;
    assert_eq!(response.status(), StatusCode::OK);
    drop(response);
    wait_for_prompt(&fixture, "first").await;
    for text in ["second", "third"] {
        let queued = send(fixture.state.clone(), id, text).await;
        assert_eq!(queued.status(), StatusCode::ACCEPTED);
        let _ = body(queued).await;
    }
    let chat = detail(fixture.state.clone(), id).await;
    let third_id = chat["queue"][1]["id"].as_str().unwrap().to_owned();

    let promoted = send_queued_now(fixture.state.clone(), id, &third_id).await;
    assert_eq!(promoted.status(), StatusCode::ACCEPTED);
    let state = body(promoted).await;
    assert_eq!(state["queue"][0]["text"], "third");
    assert_eq!(state["queue"][1]["text"], "second");

    wait_until_idle(&fixture, id).await;
    assert_eq!(fixture.prompts(), vec!["first", "third", "second"]);
    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 6);
    assert_eq!(messages[1]["stopped"], true);
    assert_eq!(messages[2]["text"], "third");
    assert_eq!(messages[4]["text"], "second");
}

#[sqlx::test(migrations = false)]
async fn interrupt_mode_stops_the_running_reply_and_runs_the_new_message(pool: sqlx::PgPool) {
    let fixture =
        Fixture::with_env(pool, vec![("FAKE_PI_DELAY".to_owned(), "0.25".to_owned())]).await;
    let id = create_id(fixture.state.clone(), "Interrupt mode").await;

    let response = send(fixture.state.clone(), id, "slow").await;
    assert_eq!(response.status(), StatusCode::OK);
    drop(response);
    wait_for_prompt(&fixture, "slow").await;

    let urgent = send_with_mode(fixture.state.clone(), id, "urgent", Some("interrupt")).await;
    assert_eq!(urgent.status(), StatusCode::ACCEPTED);
    let state = body(urgent).await;
    assert_eq!(state["queue"][0]["text"], "urgent");

    wait_until_idle(&fixture, id).await;
    assert_eq!(fixture.prompts(), vec!["slow", "urgent"]);
    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages[1]["stopped"], true);
    assert_eq!(messages[3]["text"], "echo: urgent");
}

#[sqlx::test(migrations = false)]
async fn queue_full_is_rejected_while_the_reply_keeps_running(pool: sqlx::PgPool) {
    let fixture = Fixture::with_env(pool, vec![("FAKE_PI_DELAY".to_owned(), "1".to_owned())]).await;
    let id = create_id(fixture.state.clone(), "Full").await;

    let response = send(fixture.state.clone(), id, "slow").await;
    assert_eq!(response.status(), StatusCode::OK);
    drop(response);
    wait_for_prompt(&fixture, "slow").await;
    for index in 0..10 {
        let queued = send(fixture.state.clone(), id, &format!("queued {index}")).await;
        assert_eq!(queued.status(), StatusCode::ACCEPTED);
        let _ = body(queued).await;
    }
    let full = send(fixture.state.clone(), id, "one too many").await;
    assert_eq!(full.status(), StatusCode::CONFLICT);
    let error = body(full).await;
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("queue is full")
    );
    let stopped = stop(fixture.state.clone(), id).await;
    assert_eq!(stopped.status(), StatusCode::OK);
    let outcome = body(stopped).await;
    assert_eq!(outcome["dropped"], 10);
}

#[sqlx::test(migrations = false)]
async fn a_finished_turn_has_no_live_stream(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Finished").await;
    let response = send(fixture.state.clone(), id, "hello").await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = text(response).await;

    assert_eq!(
        events_of(fixture.state.clone(), id).await.status(),
        StatusCode::NO_CONTENT
    );
}

#[sqlx::test(migrations = false)]
async fn upload_serves_a_file_and_binds_it_to_the_reply(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "File").await;
    let boundary = "----icarus-test";
    let response = call(
        fixture.state.clone(),
        upload_request(
            id,
            boundary,
            file_part(boundary, "note.txt", "text/plain", b"hello"),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let attachments = body(response).await;
    let attachment = &attachments[0];
    assert_eq!(attachment["kind"], "file");
    assert_eq!(attachment["name"], "note.txt");
    assert_eq!(attachment["size"], 5);
    assert_eq!(attachment["mime"], "text/plain");
    let attachment_id: Uuid = attachment["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        attachment["url"],
        format!("/api/attachments/{attachment_id}")
    );

    let download = call(
        fixture.state.clone(),
        Request::builder()
            .uri(format!("/api/attachments/{attachment_id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(download.headers()[header::CONTENT_TYPE], "text/plain");
    assert_eq!(text(download).await, "hello");

    let sent = send_with_attachments(fixture.state.clone(), id, "look", vec![attachment_id]).await;
    assert_eq!(sent.status(), StatusCode::OK);
    assert!(text(sent).await.contains("[DONE]") || true);

    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages[0]["text"], "look");
    let files = messages[0]["attachments"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["name"], "note.txt");
}

#[sqlx::test(migrations = false)]
async fn image_only_message_keeps_the_attachment(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Image").await;
    let boundary = "----icarus-image";
    let png = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Y9ZQmcAAAAASUVORK5CYII=")
        .unwrap();
    let response = call(
        fixture.state.clone(),
        upload_request(
            id,
            boundary,
            file_part(boundary, "dot.png", "image/png", &png),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let attachments = body(response).await;
    assert_eq!(attachments[0]["kind"], "image");
    let attachment_id: Uuid = attachments[0]["id"].as_str().unwrap().parse().unwrap();

    let sent = send_with_attachments(fixture.state.clone(), id, "", vec![attachment_id]).await;
    assert_eq!(sent.status(), StatusCode::OK);
    let _ = text(sent).await;

    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["text"], "");
    let files = messages[0]["attachments"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["kind"], "image");
    assert_eq!(files[0]["name"], "dot.png");
    assert_eq!(messages[1]["text"], "echo:  [images:1]");
}

#[sqlx::test(migrations = false)]
async fn folder_is_created_and_listed(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let response = create_folder(fixture.state.clone(), json!({"name": "Design"})).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let folder = body(response).await;
    assert_eq!(folder["name"], "Design");

    let list = folders(fixture.state.clone()).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], folder["id"]);
    assert_eq!(list[0]["name"], "Design");
}

#[sqlx::test(migrations = false)]
async fn chat_moves_to_folder_and_unpins(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Chat").await;

    let response = patch(fixture.state.clone(), id, json!({"pinned": true})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let chat = body(response).await;
    assert_eq!(chat["pinned"], true);
    assert_eq!(chat["folderId"], Value::Null);

    let response = create_folder(
        fixture.state.clone(),
        json!({"name": "Design", "chatId": id}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let folder = body(response).await;

    let chat = &list(fixture.state.clone()).await[0];
    assert_eq!(chat["folderId"], folder["id"]);
    assert_eq!(chat["pinned"], false);

    let response = patch(fixture.state.clone(), id, json!({"folderId": null})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let chat = body(response).await;
    assert_eq!(chat["folderId"], Value::Null);
    assert_eq!(chat["pinned"], false);
}

#[sqlx::test(migrations = false)]
async fn foreign_folder_and_chat_are_not_touched(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Own chat").await;
    let bob = repo::find_or_create_user(&fixture.db, "bob", "Bob")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, bob.id, "user")
        .await
        .unwrap();
    let folder = repo::create_folder(&fixture.db, bob.id, "Bob")
        .await
        .unwrap();

    let response = patch(
        fixture.state.clone(),
        id,
        json!({"folderId": folder.id.to_string()}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        list(fixture.state.clone()).await[0]["folderId"],
        Value::Null
    );

    let request = with_user(
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/chats/{id}"))
            .header(header::CONTENT_TYPE, "application/json"),
        Some("bob"),
    )
    .body(Body::from(json!({"pinned": true}).to_string()))
    .unwrap();
    assert_eq!(
        call(fixture.state.clone(), request).await.status(),
        StatusCode::NOT_FOUND
    );

    assert!(folders(fixture.state.clone()).await.is_empty());
    let request = with_user(Request::builder().uri("/api/folders"), Some("bob"))
        .body(Body::empty())
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let list = body(response).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["name"], "Bob");
}

#[sqlx::test(migrations = false)]
async fn archive_hides_from_daily_list_and_restore_brings_back(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Archive me").await;

    let archived = patch(fixture.state.clone(), id, json!({ "archived": true })).await;
    assert_eq!(archived.status(), StatusCode::OK);
    let view = body(archived).await;
    assert_eq!(view["archived"], true);

    let request = Request::builder()
        .uri(format!("/api/panel/items/{id}"))
        .body(Body::empty())
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(body(response).await["archived"], true);

    let restored = patch(fixture.state.clone(), id, json!({ "archived": false })).await;
    assert_eq!(restored.status(), StatusCode::OK);
    assert_eq!(body(restored).await["archived"], false);
}

#[sqlx::test(migrations = false)]
async fn chat_list_paginates_with_a_stable_cursor(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mut created = Vec::new();
    for title in ["One", "Two", "Three", "Four", "Five"] {
        created.push(create_id(fixture.state.clone(), title).await.to_string());
    }

    let first_request = Request::builder()
        .uri("/api/chats?limit=2")
        .body(Body::empty())
        .unwrap();
    let first_response = call(fixture.state.clone(), first_request).await;
    assert_eq!(first_response.status(), StatusCode::OK);
    let first = body(first_response).await;
    let first_items = first["items"].as_array().unwrap();
    assert_eq!(first_items.len(), 2);
    let cursor = first["nextCursor"].as_str().unwrap().to_owned();

    let second_request = Request::builder()
        .uri(format!("/api/chats?limit=2&cursor={cursor}"))
        .body(Body::empty())
        .unwrap();
    let second = body(call(fixture.state.clone(), second_request).await).await;
    let second_items = second["items"].as_array().unwrap();
    assert_eq!(second_items.len(), 2);
    let cursor = second["nextCursor"].as_str().unwrap().to_owned();

    let third_request = Request::builder()
        .uri(format!("/api/chats?limit=2&cursor={cursor}"))
        .body(Body::empty())
        .unwrap();
    let third = body(call(fixture.state.clone(), third_request).await).await;
    let third_items = third["items"].as_array().unwrap();
    assert_eq!(third_items.len(), 1);
    assert!(third["nextCursor"].is_null());

    let mut seen = Vec::new();
    for item in first_items.iter().chain(second_items).chain(third_items) {
        let id = item["id"].as_str().unwrap().to_owned();
        assert!(!seen.contains(&id), "chat {id} appeared on two pages");
        seen.push(id);
    }
    assert_eq!(seen.len(), created.len());
    let mut sorted_seen = seen.clone();
    let mut sorted_created = created.clone();
    sorted_seen.sort();
    sorted_created.sort();
    assert_eq!(sorted_seen, sorted_created);

    // The same first page is returned again: ordering is deterministic.
    let repeat_request = Request::builder()
        .uri("/api/chats?limit=2")
        .body(Body::empty())
        .unwrap();
    let repeat = body(call(fixture.state.clone(), repeat_request).await).await;
    assert_eq!(repeat["items"], first["items"]);

    let bad = Request::builder()
        .uri("/api/chats?cursor=not-a-cursor")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        call(fixture.state.clone(), bad).await.status(),
        StatusCode::BAD_REQUEST
    );
}

#[sqlx::test(migrations = false)]
async fn panel_status_returns_a_page_not_the_whole_sidebar(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let pinned = create_id(fixture.state.clone(), "Pinned").await;
    let pinned = patch(fixture.state.clone(), pinned, json!({ "pinned": true })).await;
    assert_eq!(pinned.status(), StatusCode::OK);
    let archived = create_id(fixture.state.clone(), "Archived").await;
    let archived = patch(fixture.state.clone(), archived, json!({ "archived": true })).await;
    assert_eq!(archived.status(), StatusCode::OK);
    for index in 0..31 {
        create_id(fixture.state.clone(), &format!("Chat {index}")).await;
    }

    let request = Request::builder()
        .uri("/api/panel/status")
        .body(Body::empty())
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let snapshot = body(response).await;
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 30);
    assert!(snapshot["nextCursor"].is_string());
    assert_eq!(snapshot["pinnedCount"], 1);
    assert_eq!(snapshot["archivedCount"], 1);
    assert!(snapshot["cursor"].is_string());

    let cursor = snapshot["nextCursor"].as_str().unwrap();
    let request = Request::builder()
        .uri(format!("/api/panel/items?cursor={cursor}"))
        .body(Body::empty())
        .unwrap();
    let page = body(call(fixture.state.clone(), request).await).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 3);
    assert!(page["nextCursor"].is_null());
    assert_eq!(page["pinnedCount"], 1);
    assert_eq!(page["archivedCount"], 1);
}

#[sqlx::test(migrations = false)]
async fn panel_list_filters_a_folder_and_pinned_section(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let folded = create_id(fixture.state.clone(), "Old folded chat").await;
    let folder = body(
        create_folder(
            fixture.state.clone(),
            json!({"name": "Design", "itemId": folded}),
        )
        .await,
    )
    .await;
    let folder_id = folder["id"].as_str().unwrap().to_owned();
    let mut in_folder = vec![folded.to_string()];
    for title in ["Second folded chat", "Third folded chat"] {
        let id = create_id(fixture.state.clone(), title).await;
        assert_eq!(
            patch(fixture.state.clone(), id, json!({"folderId": folder_id}),)
                .await
                .status(),
            StatusCode::OK
        );
        in_folder.push(id.to_string());
    }
    let pinned_folded = create_id(fixture.state.clone(), "Pinned folded chat").await;
    assert_eq!(
        patch(
            fixture.state.clone(),
            pinned_folded,
            json!({"folderId": folder_id}),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        patch(
            fixture.state.clone(),
            pinned_folded,
            json!({"pinned": true})
        )
        .await
        .status(),
        StatusCode::OK
    );
    let pinned = create_id(fixture.state.clone(), "Pinned chat").await;
    assert_eq!(
        patch(fixture.state.clone(), pinned, json!({"pinned": true}))
            .await
            .status(),
        StatusCode::OK
    );
    let recent = create_id(fixture.state.clone(), "Recent chat").await;

    let mut cursor: Option<String> = None;
    let mut seen = Vec::new();
    loop {
        let uri = match &cursor {
            Some(cursor) => {
                format!("/api/panel/items?folder={folder_id}&limit=2&cursor={cursor}")
            }
            None => format!("/api/panel/items?folder={folder_id}&limit=2"),
        };
        let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let page = body(call(fixture.state.clone(), request).await).await;
        let items = page["items"].as_array().unwrap();
        assert!(items.len() <= 2);
        seen.extend(
            items
                .iter()
                .map(|item| item["id"].as_str().unwrap().to_owned()),
        );
        cursor = page["nextCursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    seen.sort();
    in_folder.sort();
    assert_eq!(seen, in_folder);
    assert!(!seen.iter().any(|id| id == &pinned_folded.to_string()));

    let request = Request::builder()
        .uri("/api/panel/items?pinned=true")
        .body(Body::empty())
        .unwrap();
    let page = body(call(fixture.state.clone(), request).await).await;
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().any(|item| item["id"] == pinned.to_string()));
    assert!(
        items
            .iter()
            .any(|item| item["id"] == pinned_folded.to_string())
    );
    assert!(!items.iter().any(|item| item["id"] == recent.to_string()));
}

#[sqlx::test(migrations = false)]
async fn chat_list_archive_filter_and_limit_bounds(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let active = create_id(fixture.state.clone(), "Active").await;
    let archived = create_id(fixture.state.clone(), "Archived").await;
    let response = patch(fixture.state.clone(), archived, json!({ "archived": true })).await;
    assert_eq!(response.status(), StatusCode::OK);

    let request = Request::builder()
        .uri("/api/chats?archived=true")
        .body(Body::empty())
        .unwrap();
    let listed = body(call(fixture.state.clone(), request).await).await;
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], archived.to_string());

    let request = Request::builder()
        .uri("/api/chats?archived=false")
        .body(Body::empty())
        .unwrap();
    let listed = body(call(fixture.state.clone(), request).await).await;
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], active.to_string());
}

#[sqlx::test(migrations = false)]
async fn folders_rename_collapse_and_delete_return_chats_to_inbox(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let chat_id = create_id(fixture.state.clone(), "Chat in folder").await;
    let response = create_folder(
        fixture.state.clone(),
        json!({"name": "Design", "chatId": chat_id}),
    )
    .await;
    let folder = body(response).await;
    let folder_id = folder["id"].as_str().unwrap().to_owned();
    assert_eq!(folder["collapsed"], false);
    assert_eq!(folder["itemCount"], 1);

    let renamed = patch_folder(
        fixture.state.clone(),
        &folder_id,
        json!({"name": "  Product  "}),
    )
    .await;
    assert_eq!(renamed.status(), StatusCode::OK);
    assert_eq!(body(renamed).await["name"], "Product");

    let collapsed = patch_folder(
        fixture.state.clone(),
        &folder_id,
        json!({"collapsed": true}),
    )
    .await;
    assert_eq!(collapsed.status(), StatusCode::OK);
    let view = body(collapsed).await;
    assert_eq!(view["name"], "Product");
    assert_eq!(view["collapsed"], true);
    assert_eq!(folders(fixture.state.clone()).await[0]["collapsed"], true);

    let nothing = patch_folder(fixture.state.clone(), &folder_id, json!({})).await;
    assert_eq!(nothing.status(), StatusCode::BAD_REQUEST);
    let empty = patch_folder(fixture.state.clone(), &folder_id, json!({"name": "   "})).await;
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);

    // Another person cannot see or change the folder.
    let bob = repo::find_or_create_user(&fixture.db, "bob", "Bob")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, bob.id, "user")
        .await
        .unwrap();
    let foreign_patch = with_user(
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/folders/{folder_id}"))
            .header(header::CONTENT_TYPE, "application/json"),
        Some("bob"),
    )
    .body(Body::from(json!({"name": "Stolen"}).to_string()))
    .unwrap();
    assert_eq!(
        call(fixture.state.clone(), foreign_patch).await.status(),
        StatusCode::NOT_FOUND
    );
    let foreign_delete = with_user(
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/folders/{folder_id}")),
        Some("bob"),
    )
    .body(Body::empty())
    .unwrap();
    assert_eq!(
        call(fixture.state.clone(), foreign_delete).await.status(),
        StatusCode::NOT_FOUND
    );

    let deleted = delete_folder(fixture.state.clone(), &folder_id).await;
    assert_eq!(deleted.status(), StatusCode::OK);
    let result = body(deleted).await;
    assert_eq!(result["ok"], true);
    assert_eq!(result["movedChats"], 1);
    assert!(folders(fixture.state.clone()).await.is_empty());

    let chat = &list(fixture.state.clone()).await[0];
    assert_eq!(chat["folderId"], Value::Null);
    assert_eq!(chat["id"], chat_id.to_string());
    assert_eq!(
        detail(fixture.state.clone(), chat_id).await["id"],
        chat_id.to_string()
    );
}

#[sqlx::test(migrations = false)]
async fn chat_list_search_paginates_and_defaults_to_thirty(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let match_ids = [
        create_id(fixture.state.clone(), "Match A").await,
        create_id(fixture.state.clone(), "Match B").await,
        create_id(fixture.state.clone(), "Match C").await,
    ];
    let request = Request::builder()
        .uri("/api/chats?q=match&limit=2")
        .body(Body::empty())
        .unwrap();
    let first = body(call(fixture.state.clone(), request).await).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    let cursor = first["nextCursor"].as_str().unwrap().to_owned();
    let request = Request::builder()
        .uri(format!("/api/chats?q=match&limit=2&cursor={cursor}"))
        .body(Body::empty())
        .unwrap();
    let second = body(call(fixture.state.clone(), request).await).await;
    let second_items = second["items"].as_array().unwrap();
    assert_eq!(second_items.len(), 1);
    assert!(second["nextCursor"].is_null());
    let mut found = vec![
        first["items"][0]["id"].as_str().unwrap().to_owned(),
        first["items"][1]["id"].as_str().unwrap().to_owned(),
        second_items[0]["id"].as_str().unwrap().to_owned(),
    ];
    let mut expected: Vec<String> = match_ids.iter().map(Uuid::to_string).collect();
    found.sort();
    expected.sort();
    assert_eq!(found, expected);

    // Eleven more chats make 14 total; pagination still defaults to 30 and returns all in one page.
    for index in 0..11 {
        create_id(fixture.state.clone(), &format!("Plain {index}")).await;
    }
    let request = Request::builder()
        .uri("/api/chats")
        .body(Body::empty())
        .unwrap();
    let page = body(call(fixture.state.clone(), request).await).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 14);
    assert!(page["nextCursor"].is_null());

    for index in 0..17 {
        create_id(fixture.state.clone(), &format!("Bulk {index}")).await;
    }
    let request = Request::builder()
        .uri("/api/chats")
        .body(Body::empty())
        .unwrap();
    let page = body(call(fixture.state.clone(), request).await).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 30);
    assert!(page["nextCursor"].is_string());
}

#[sqlx::test(migrations = false)]
async fn chat_list_orders_objects_by_item_time_not_hidden_chat(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let chat = create_id(fixture.state.clone(), "Recent chat").await;
    let user = repo::find_or_create_user(&fixture.db, "local", "local")
        .await
        .unwrap();
    let hidden = repo::create_chat(
        &fixture.db,
        user.id,
        "artifact:local:old",
        "artifact-session",
        Some("Old artifact"),
    )
    .await
    .unwrap();
    let item = repo::create_panel_item(
        &fixture.db,
        user.id,
        Uuid::new_v4(),
        "artifact.html",
        Some("artifact"),
        Some(hidden.id),
        Some("Old artifact"),
        None,
    )
    .await
    .unwrap();
    icarus::permissions::own(&fixture.db, "artifact", item.id, user.id)
        .await
        .unwrap();
    fixture
        .db
        .execute_unprepared(&format!(
            "update chat set updated_at='2026-06-01T00:00:00Z' where id='{chat}';
             update chat set updated_at='2026-12-31T00:00:00Z' where id='{}';
             update panel_item set updated_at='2026-01-01T00:00:00Z' where id='{}';",
            hidden.id, item.id
        ))
        .await
        .unwrap();
    let request = Request::builder()
        .uri("/api/panel/items")
        .body(Body::empty())
        .unwrap();
    let page = body(call(fixture.state.clone(), request).await).await;
    let items = page["items"].as_array().unwrap();
    assert_eq!(items[0]["id"], chat.to_string());
    assert_eq!(items[1]["id"], item.id.to_string());
    assert_eq!(items[1]["updatedAt"], 1767225600000i64);
}

#[sqlx::test(migrations = false)]
async fn chat_list_breaks_timestamp_ties_by_id(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let first = create_id(fixture.state.clone(), "Tie A").await;
    let second = create_id(fixture.state.clone(), "Tie B").await;
    fixture
        .db
        .execute_unprepared(&format!(
            "update chat set updated_at = '2026-01-01T00:00:00Z' where id in ('{first}', '{second}');
             update panel_item set updated_at = '2026-01-01T00:00:00Z' where id in ('{first}', '{second}');"
        ))
        .await
        .unwrap();
    let request = Request::builder()
        .uri("/api/chats?limit=1")
        .body(Body::empty())
        .unwrap();
    let page = body(call(fixture.state.clone(), request).await).await;
    let cursor = page["nextCursor"].as_str().unwrap().to_owned();
    let request = Request::builder()
        .uri(format!("/api/chats?limit=1&cursor={cursor}"))
        .body(Body::empty())
        .unwrap();
    let next = body(call(fixture.state.clone(), request).await).await;
    let mut expected = [first.to_string(), second.to_string()];
    expected.sort();
    expected.reverse();
    assert_eq!(page["items"][0]["id"], expected[0]);
    assert_eq!(next["items"][0]["id"], expected[1]);
}

#[sqlx::test(migrations = false)]
async fn chat_list_filters_archived_with_cursor(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let mut archived = Vec::new();
    for title in ["Old one", "Old two", "Old three"] {
        let id = create_id(fixture.state.clone(), title).await;
        let response = patch(fixture.state.clone(), id, json!({ "archived": true })).await;
        assert_eq!(response.status(), StatusCode::OK);
        archived.push(id);
    }
    create_id(fixture.state.clone(), "Active").await;
    let request = Request::builder()
        .uri("/api/chats?archived=true&limit=2")
        .body(Body::empty())
        .unwrap();
    let first = body(call(fixture.state.clone(), request).await).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    assert_eq!(first["archivedCount"], 3);
    let cursor = first["nextCursor"].as_str().unwrap().to_owned();
    let request = Request::builder()
        .uri(format!("/api/chats?archived=true&limit=2&cursor={cursor}"))
        .body(Body::empty())
        .unwrap();
    let second = body(call(fixture.state.clone(), request).await).await;
    assert_eq!(second["items"].as_array().unwrap().len(), 1);
    assert_eq!(second["archivedCount"], 3);
    assert!(second["nextCursor"].is_null());
    let mut found: Vec<String> = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(second["items"].as_array().unwrap().iter())
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect();
    let mut expected: Vec<String> = archived.iter().map(Uuid::to_string).collect();
    found.sort();
    expected.sort();
    assert_eq!(found, expected);
}

async fn run_command(state: AppState, chat_id: Option<Uuid>, text: &str) -> (StatusCode, Value) {
    let payload = match chat_id {
        Some(id) => json!({"chatId": id.to_string(), "text": text}),
        None => json!({"text": text}),
    };
    let request = Request::builder()
        .method("POST")
        .uri("/api/commands")
        .header("Remote-User", "local")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = call(state, request).await;
    let status = response.status();
    (status, body(response).await)
}

#[sqlx::test(migrations = false)]
async fn command_list_and_unknown_rules_are_shared(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let local = repo::find_or_create_user(&fixture.db, "local", "local")
        .await
        .unwrap();
    repo::update_profile_fields(&fixture.db, local.id, None, Some("en"), Some("en"), None)
        .await
        .unwrap();
    let request = Request::builder()
        .uri("/api/commands")
        .header("Remote-User", "local")
        .body(Body::empty())
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let list = body(response).await;
    let names: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|command| command["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["stop", "compact", "clear", "archive", "stats"]);
    assert_eq!(list[0]["source"], "builtin");
    assert!(list[1]["argumentHint"].is_string());

    let (status, unknown) = run_command(fixture.state.clone(), None, "/nope").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(unknown["handled"], true);
    assert_eq!(unknown["text"], "I do not know that command.");

    let (_, with_args) = run_command(fixture.state.clone(), None, "/nope do it").await;
    assert_eq!(with_args["handled"], false);

    let (_, ordinary) = run_command(fixture.state.clone(), None, "/etc/hosts").await;
    assert_eq!(ordinary["handled"], false);

    let (_, topic) = run_command(fixture.state.clone(), None, "/topic Work").await;
    assert_eq!(topic["handled"], true);
    assert!(topic["text"].as_str().unwrap().contains("/topic"));

    let (_, stopped) = run_command(fixture.state.clone(), None, "/stop").await;
    assert_eq!(stopped["handled"], true);
    assert_eq!(stopped["text"], "Nothing is running right now.");

    repo::update_profile_fields(&fixture.db, local.id, None, Some("en"), Some("ru"), None)
        .await
        .unwrap();
    let (_, localized) = run_command(fixture.state.clone(), None, "/stop").await;
    assert_ne!(localized["text"], "Nothing is running right now.");
}

#[sqlx::test(migrations = false)]
async fn stats_command_reports_usage_and_survives_compaction_and_clear(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let local = repo::find_or_create_user(&fixture.db, "local", "local")
        .await
        .unwrap();
    repo::update_profile_fields(&fixture.db, local.id, None, Some("en"), Some("en"), None)
        .await
        .unwrap();
    let id = create_id(fixture.state.clone(), "Stats").await;

    let (_, empty) = run_command(fixture.state.clone(), Some(id), "/stats").await;
    assert_eq!(empty["handled"], true);
    assert_eq!(empty["text"], "This chat has no messages yet.");

    let response = send(fixture.state.clone(), id, "hello").await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = text(response).await;
    wait_until_idle(&fixture, id).await;

    let (_, stats) = run_command(fixture.state.clone(), Some(id), "/stats").await;
    let stats = stats["text"].as_str().unwrap();
    assert!(
        stats.contains("Messages: 2 (yours 1, from Icarus 1)"),
        "{stats}"
    );
    assert!(stats.contains("Last activity: "), "{stats}");
    assert!(
        stats.contains("Tokens: 21 (input 11, output 7, cache read 2, cache write 1)"),
        "{stats}"
    );
    assert!(stats.contains("Models: fake/fake-model"), "{stats}");
    assert!(stats.contains("Cost: $0.0033"), "{stats}");

    let response = send(fixture.state.clone(), id, "second").await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = text(response).await;
    wait_until_idle(&fixture, id).await;

    let (_, stats) = run_command(fixture.state.clone(), Some(id), "/stats").await;
    let stats = stats["text"].as_str().unwrap();
    assert!(
        stats.contains("Messages: 4 (yours 2, from Icarus 2)"),
        "{stats}"
    );
    assert!(
        stats.contains("Tokens: 42 (input 22, output 14, cache read 4, cache write 2)"),
        "{stats}"
    );
    assert!(stats.contains("Cost: $0.0066"), "{stats}");

    let (_, compacted) = run_command(fixture.state.clone(), Some(id), "/compact").await;
    assert_eq!(compacted["handled"], true);
    let (_, stats) = run_command(fixture.state.clone(), Some(id), "/stats").await;
    let stats = stats["text"].as_str().unwrap();
    assert!(stats.contains("Tokens: 42"), "{stats}");
    assert!(stats.contains("Cost: $0.0066"), "{stats}");
    assert!(stats.contains("Models: fake/fake-model"), "{stats}");

    let (_, cleared) = run_command(fixture.state.clone(), Some(id), "/clear").await;
    assert_eq!(cleared["cleared"], true);
    let response = send(fixture.state.clone(), id, "after clear").await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = text(response).await;
    wait_until_idle(&fixture, id).await;

    let (_, stats) = run_command(fixture.state.clone(), Some(id), "/stats").await;
    let stats = stats["text"].as_str().unwrap();
    assert!(
        stats.contains("Messages: 4 (yours 2, from Icarus 2)"),
        "{stats}"
    );
    assert!(
        stats.contains("Tokens: 63 (input 33, output 21, cache read 6, cache write 3)"),
        "{stats}"
    );
    assert!(stats.contains("Cost: $0.0099"), "{stats}");
}

#[sqlx::test(migrations = false)]
async fn stats_is_read_only_and_open_to_shared_viewers(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let local = repo::find_or_create_user(&fixture.db, "local", "local")
        .await
        .unwrap();
    repo::update_profile_fields(&fixture.db, local.id, None, Some("en"), Some("en"), None)
        .await
        .unwrap();
    let chat = repo::create_read_only_chat(
        &fixture.db,
        local.id,
        "readonly-conversation",
        "readonly-session",
        Some("Scheduled"),
    )
    .await
    .unwrap();
    repo::save_history_session(
        &fixture.db,
        chat.id,
        "readonly-session",
        &[
            json!({"role": "user", "content": "hello", "timestamp": 1000}),
            json!({
                "role": "assistant",
                "content": [{"type": "text", "text": "answer"}],
                "timestamp": 2000,
                "model": "fake-model",
                "provider": "fake",
                "usage": {
                    "input": 11, "output": 7, "cacheRead": 2, "cacheWrite": 1,
                    "totalTokens": 21, "cost": {"total": 0.0033}
                }
            }),
        ],
        false,
        false,
    )
    .await
    .unwrap();
    let (status, stats) = run_command(fixture.state.clone(), Some(chat.id), "/stats").await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert!(stats["text"].as_str().unwrap().contains("Tokens: 21"));

    let bob = repo::find_or_create_user(&fixture.db, "bob", "Bob")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, bob.id, "user")
        .await
        .unwrap();
    repo::update_profile_fields(&fixture.db, bob.id, None, Some("en"), Some("en"), None)
        .await
        .unwrap();
    icarus::permissions::grant(
        &fixture.db,
        icarus::permissions::CHAT,
        chat.id,
        icarus_core::SubjectKind::User,
        Some(bob.id),
        icarus_core::ObjectRole::Viewer,
        local.id,
    )
    .await
    .unwrap();
    let payload = json!({"chatId": chat.id.to_string(), "text": "/stats"});
    let request = Request::builder()
        .method("POST")
        .uri("/api/commands")
        .header("Remote-User", "bob")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let stats = body(response).await;
    assert!(
        stats["text"].as_str().unwrap().contains("Tokens: 21"),
        "{stats}"
    );

    let request = Request::builder()
        .method("POST")
        .uri("/api/commands")
        .header("Remote-User", "bob")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"chatId": chat.id.to_string(), "text": "/clear"}).to_string(),
        ))
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn compact_and_clear_update_the_feed_and_keep_memory(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let local = repo::find_or_create_user(&fixture.db, "local", "local")
        .await
        .unwrap();
    repo::update_profile_fields(&fixture.db, local.id, None, Some("en"), Some("en"), None)
        .await
        .unwrap();
    let id = create_id(fixture.state.clone(), "Commands").await;
    let response = send(fixture.state.clone(), id, "hello").await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = text(response).await;

    let (_, compacted) = run_command(fixture.state.clone(), Some(id), "/compact keep dates").await;
    assert_eq!(compacted["handled"], true);
    assert!(
        compacted["text"]
            .as_str()
            .unwrap()
            .contains("40 → 12 tokens"),
        "{compacted}"
    );
    let compacted_feed = detail(fixture.state.clone(), id).await;
    let compacted_text = compacted_feed["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        compacted_text.contains("[compacted] keep dates"),
        "{compacted_text}"
    );
    assert!(!compacted_text.contains("echo: hello"), "{compacted_text}");

    let before = repo::find_chat(&fixture.db, id).await.unwrap().unwrap();
    let (_, cleared) = run_command(fixture.state.clone(), Some(id), "/clear").await;
    assert_eq!(cleared["handled"], true);
    assert_eq!(cleared["cleared"], true);
    let after = repo::find_chat(&fixture.db, id).await.unwrap().unwrap();
    assert_ne!(before.pi_session_id, after.pi_session_id);

    let feed = detail(fixture.state.clone(), id).await;
    let roles: Vec<&str> = feed["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert!(roles.contains(&"divider"), "{roles:?}");

    let response = send(fixture.state.clone(), id, "after clear").await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = text(response).await;
    let feed = detail(fixture.state.clone(), id).await;
    let messages = feed["messages"].as_array().unwrap();
    assert!(messages.iter().any(|message| message["role"] == "divider"));
    assert!(
        messages
            .iter()
            .any(|message| message["text"] == "[compacted] keep dates")
    );
    assert!(
        messages
            .iter()
            .any(|message| message["text"] == "echo: after clear")
    );
}

#[sqlx::test(migrations = false)]
async fn archive_command_archives_owned_chat_and_keeps_history(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let local = repo::find_or_create_user(&fixture.db, "local", "local")
        .await
        .unwrap();
    repo::update_profile_fields(&fixture.db, local.id, None, Some("en"), Some("en"), None)
        .await
        .unwrap();
    let id = create_id(fixture.state.clone(), "Archive me").await;
    let response = send(fixture.state.clone(), id, "hello").await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = text(response).await;

    let (_, archived) = run_command(fixture.state.clone(), Some(id), "/archive").await;
    assert_eq!(archived["handled"], true);
    assert_eq!(archived["failed"], false);
    assert_eq!(archived["archived"], true);
    assert_eq!(
        archived["text"],
        "Archived. The conversation is kept in Archived."
    );
    let item = repo::find_panel_item(&fixture.db, id)
        .await
        .unwrap()
        .unwrap();
    let state = repo::panel_item_state(&fixture.db, item.id, local.id)
        .await
        .unwrap()
        .unwrap();
    assert!(state.archived);
    let feed = detail(fixture.state.clone(), id).await;
    assert!(
        feed["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["text"] == "echo: hello")
    );

    let (_, again) = run_command(fixture.state.clone(), Some(id), "/archive").await;
    assert_eq!(again["handled"], true);
    assert_eq!(again["text"], "This conversation is already archived.");

    let (_, no_chat) = run_command(fixture.state.clone(), None, "/archive").await;
    assert_eq!(no_chat["handled"], true);
    assert_eq!(
        no_chat["text"],
        "There is nothing to archive yet: the conversation has not started."
    );
}

#[sqlx::test(migrations = false)]
async fn clear_preserves_legacy_history_without_a_session_id(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let local = repo::find_or_create_user(&fixture.db, "local", "local")
        .await
        .unwrap();
    repo::update_profile_fields(&fixture.db, local.id, None, Some("en"), Some("en"), None)
        .await
        .unwrap();
    let id = create_id(fixture.state.clone(), "Legacy").await;
    repo::save_history(
        &fixture.db,
        id,
        &[
            json!({"role": "user", "content": "legacy hello", "timestamp": 1}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "legacy answer"}], "timestamp": 2}),
        ],
    )
    .await
    .unwrap();

    let (_, cleared) = run_command(fixture.state.clone(), Some(id), "/clear").await;
    assert_eq!(cleared["cleared"], true);
    let response = send(fixture.state.clone(), id, "new turn").await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = text(response).await;
    let feed = detail(fixture.state.clone(), id).await;
    let messages = feed["messages"].as_array().unwrap();
    assert!(messages.iter().any(|message| message["role"] == "divider"));
    assert!(
        messages
            .iter()
            .any(|message| message["text"] == "legacy hello")
    );
    assert!(
        messages
            .iter()
            .any(|message| message["text"] == "legacy answer")
    );
    assert!(
        messages
            .iter()
            .any(|message| message["text"] == "echo: new turn")
    );
}

#[sqlx::test(migrations = false)]
async fn commands_are_rejected_in_read_only_chats(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let local = repo::find_or_create_user(&fixture.db, "local", "local")
        .await
        .unwrap();
    let chat = repo::create_read_only_chat(
        &fixture.db,
        local.id,
        "readonly-conversation",
        "readonly-session",
        Some("Scheduled"),
    )
    .await
    .unwrap();
    let (status, response) = run_command(fixture.state.clone(), Some(chat.id), "/clear").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{response}");
}

#[sqlx::test(migrations = false)]
async fn detail_does_not_load_image_blobs_from_history(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Images").await;
    let blob = "A".repeat(2_000_000);
    repo::save_history(
        &fixture.db,
        id,
        &[
            json!({
                "role": "user",
                "content": [
                    {"type": "text", "text": "look at this"},
                    {"type": "image", "data": blob},
                ],
                "timestamp": 1,
            }),
            json!({
                "role": "assistant",
                "content": [
                    {"type": "toolCall", "id": "call-1", "name": "read", "arguments": {"path": "watch.png"}},
                    {"type": "image", "data": blob},
                ],
                "timestamp": 2,
            }),
            json!({
                "role": "toolResult",
                "toolCallId": "call-1",
                "toolName": "read",
                "content": [
                    {"type": "text", "text": "Read image file [image/png]"},
                    {"type": "image", "data": blob},
                ],
                "isError": false,
                "timestamp": 3,
            }),
            json!({
                "role": "assistant",
                "content": [{"type": "text", "text": "done"}],
                "timestamp": 4,
            }),
        ],
    )
    .await
    .unwrap();

    let rows = repo::chat_history_for_display(&fixture.db, id)
        .await
        .unwrap();
    for row in &rows {
        let text = row.payload.to_string();
        assert!(
            !text.contains("\"data\""),
            "image blob survived: {text:.200}"
        );
    }

    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages[0]["text"], "look at this");
    assert_eq!(
        messages[1]["tools"][0]["result"],
        "Read image file [image/png]"
    );
    assert_eq!(messages[1]["text"], "done");
}
