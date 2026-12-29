//! OpenAI-compatible API: a conversation by header, only the last message into pi,
//! stream/non-stream, a history snapshot in PostgreSQL.

mod common;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::entity::{app_user, chat, chat_message};
use icarus::http::{AppState, router};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use common::Fixture;

fn post(conversation: Option<&str>, body: Value) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(conversation) = conversation {
        builder = builder.header("x-icarus-conversation-id", conversation);
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

fn completion(stream: bool, messages: Value) -> Value {
    json!({"model": "test-model", "stream": stream, "messages": messages})
}

fn only_user(text: &str) -> Value {
    json!([{"role": "user", "content": text}])
}

async fn send(state: AppState, request: Request<Body>) -> Response {
    router(state).oneshot(request).await.unwrap()
}

async fn json_body(response: Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn text_body(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

async fn chat_by_conversation(fixture: &Fixture, conversation_id: &str) -> chat::Model {
    icarus::repo::find_chat_by_conversation_id(&fixture.db, conversation_id)
        .await
        .unwrap()
        .unwrap()
}

async fn snapshot(fixture: &Fixture, chat_id: Uuid) -> Vec<chat_message::Model> {
    chat_message::Entity::find()
        .filter(chat_message::Column::ChatId.eq(chat_id))
        .order_by_asc(chat_message::Column::Seq)
        .all(&fixture.db)
        .await
        .unwrap()
}

fn history_file(fixture: &Fixture, chat_id: Uuid) -> Value {
    // The extension writes into /sessions (in the container) — on the host that is the chat session directory.
    let path = fixture.chat_dir(chat_id).join("sessions/history.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[sqlx::test(migrations = false)]
async fn missing_or_empty_conversation_id_is_openai_400(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;

    for conversation in [None, Some(""), Some("   ")] {
        let response = send(
            fixture.state.clone(),
            post(conversation, completion(false, only_user("hello"))),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let body = json_body(response).await;
        assert_eq!(body["error"]["type"], "invalid_request_error");
        assert!(body["error"]["param"].is_null());
        assert_eq!(body["error"]["code"], "missing_conversation_id");
        assert!(
            body["error"]["message"]
                .as_str()
                .is_some_and(|m| !m.is_empty())
        );
    }

    assert!(fixture.prompts().is_empty(), "pi must not start");
    assert!(!fixture.data_dir.join("chats").exists());
}

#[sqlx::test(migrations = false)]
async fn non_stream_echoes_only_last_user_message(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let messages = json!([
        {"role": "system", "content": "old system"},
        {"role": "user", "content": "old message"},
        {"role": "assistant", "content": "old answer"},
        {"role": "user", "content": "new message"}
    ]);

    let response = send(
        fixture.state.clone(),
        post(Some("conv-1"), completion(false, messages)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let body = json_body(response).await;
    assert_eq!(body["object"], "chat.completion");
    assert_eq!(body["model"], "test-model");
    assert_eq!(body["choices"][0]["message"]["role"], "assistant");
    assert_eq!(body["choices"][0]["finish_reason"], "stop");
    let content = body["choices"][0]["message"]["content"].as_str().unwrap();
    assert_eq!(content, "echo: new message");
    assert!(!content.contains("old message"));
    assert_eq!(body["usage"]["prompt_tokens"], 11);
    assert_eq!(body["usage"]["completion_tokens"], 7);
    assert_eq!(body["usage"]["total_tokens"], 18);

    assert_eq!(fixture.prompts(), vec!["new message".to_owned()]);
}

#[sqlx::test(migrations = false)]
async fn stream_sends_role_deltas_finish_and_done(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let response = send(
        fixture.state.clone(),
        post(Some("conv-1"), completion(true, only_user("stream"))),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );

    let raw = text_body(response).await;
    let data: Vec<&str> = raw
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .collect();
    assert_eq!(data.last(), Some(&"[DONE]"));

    let chunks: Vec<Value> = data[..data.len() - 1]
        .iter()
        .map(|chunk| serde_json::from_str(chunk).unwrap())
        .collect();
    assert_eq!(chunks[0]["choices"][0]["delta"]["role"], "assistant");

    let content: String = chunks
        .iter()
        .filter_map(|chunk| chunk["choices"][0]["delta"]["content"].as_str())
        .collect();
    assert_eq!(content, "echo: stream");

    let last = chunks.last().unwrap();
    assert_eq!(last["choices"][0]["finish_reason"], "stop");
    assert_eq!(last["usage"]["total_tokens"], 18);
}

#[sqlx::test(migrations = false)]
async fn history_snapshot_matches_pi_and_grows_on_next_turn(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;

    let first = send(
        fixture.state.clone(),
        post(Some("conv-1"), completion(false, only_user("first"))),
    )
    .await;
    assert_eq!(first.status(), StatusCode::OK);

    let chat = chat_by_conversation(&fixture, "conv-1").await;
    assert_eq!(chat.title.as_deref(), Some("first"));

    let file = history_file(&fixture, chat.id);
    assert_eq!(file["sessionId"], chat.pi_session_id);
    let messages = file["messages"].as_array().unwrap();

    let rows = snapshot(&fixture, chat.id).await;
    assert_eq!(rows.len(), messages.len());
    assert_eq!(rows.len(), 3);
    let roles: Vec<&str> = rows.iter().map(|row| row.role.as_str()).collect();
    assert_eq!(roles, ["system", "user", "assistant"]);
    for (seq, (row, message)) in rows.iter().zip(messages).enumerate() {
        assert_eq!(row.seq, seq as i32);
        assert_eq!(&row.payload, message);
    }

    let users = app_user::Entity::find().count(&fixture.db).await.unwrap();
    let second = send(
        fixture.state.clone(),
        post(Some("conv-1"), completion(false, only_user("second"))),
    )
    .await;
    assert_eq!(second.status(), StatusCode::OK);
    let body = json_body(second).await;
    assert_eq!(body["choices"][0]["message"]["content"], "echo: second");

    // The same chat and the same pi: the process survived the first turn and remembers the session.
    let chat_after = chat_by_conversation(&fixture, "conv-1").await;
    assert_eq!(chat_after.id, chat.id);
    assert_eq!(chat_after.pi_session_id, chat.pi_session_id);
    assert_eq!(fixture.prompts(), vec!["first", "second"]);

    let file = history_file(&fixture, chat_after.id);
    let messages = file["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 5);

    let rows = snapshot(&fixture, chat_after.id).await;
    assert_eq!(rows.len(), 5, "the old snapshot is replaced by the new one");
    let roles: Vec<&str> = rows.iter().map(|row| row.role.as_str()).collect();
    assert_eq!(roles, ["system", "user", "assistant", "user", "assistant"]);
    for (seq, (row, message)) in rows.iter().zip(messages).enumerate() {
        assert_eq!(row.seq, seq as i32);
        assert_eq!(&row.payload, message);
    }
    assert_eq!(rows[3].payload["content"], "second");

    assert_eq!(
        app_user::Entity::find().count(&fixture.db).await.unwrap(),
        users,
        "a second turn creates no new person"
    );
    assert_eq!(chat::Entity::find().count(&fixture.db).await.unwrap(), 1);
}

#[sqlx::test(migrations = false)]
async fn empty_chat_title_is_filled_from_last_user_message(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let user = icarus::repo::find_or_create_user(&fixture.db, "alice", "Alice")
        .await
        .unwrap();
    icarus::repo::set_user_role(&fixture.db, user.id, "user")
        .await
        .unwrap();
    let existing = icarus::repo::create_chat(&fixture.db, user.id, "conv-1", "pi-1", None)
        .await
        .unwrap();

    let mut request = post(Some("conv-1"), completion(false, only_user("hello")));
    request
        .headers_mut()
        .insert("x-icarus-user-id", "alice".parse().unwrap());
    let response = send(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);

    let chat = chat_by_conversation(&fixture, "conv-1").await;
    assert_eq!(chat.id, existing.id);
    assert_eq!(chat.title.as_deref(), Some("hello"));
}

#[sqlx::test(migrations = false)]
async fn long_prompt_title_uses_the_shared_title_rule(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let prompt = "We moved our service from sqlx to sea-orm last month, and now the connection pool behaves differently under load: requests queue for seconds and the health check starts failing.";
    let response = send(
        fixture.state.clone(),
        post(
            Some("conv-long-title"),
            completion(false, only_user(prompt)),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let chat = chat_by_conversation(&fixture, "conv-long-title").await;
    assert_eq!(
        chat.title.as_deref(),
        Some(icarus_core::title_of(prompt).as_str())
    );
}

#[sqlx::test(migrations = false)]
async fn second_request_while_answer_is_running_is_409(pool: sqlx::PgPool) {
    let fixture = Fixture::with_env(pool, vec![("FAKE_PI_DELAY".to_owned(), "1".to_owned())]).await;

    let first = send(
        fixture.state.clone(),
        post(Some("conv-1"), completion(true, only_user("slow"))),
    )
    .await;
    assert_eq!(first.status(), StatusCode::OK);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while fixture.prompts().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "pi received no message"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let second = send(
        fixture.state.clone(),
        post(Some("conv-1"), completion(false, only_user("again"))),
    )
    .await;
    assert_eq!(second.status(), StatusCode::CONFLICT);
    let body = json_body(second).await;
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert_eq!(body["error"]["code"], "chat_busy");

    // The first turn finishes and does not start a second process.
    let raw = text_body(first).await;
    assert!(raw.contains("[DONE]"));
    assert_eq!(fixture.prompts(), vec!["slow"]);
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

async fn wait_for_idle(fixture: &Fixture, chat_id: Uuid) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while fixture.state.pi.is_busy(chat_id).await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("chat became idle");
}

#[sqlx::test(migrations = false)]
async fn disconnected_stream_client_cancels_the_turn(pool: sqlx::PgPool) {
    let fixture =
        Fixture::with_env(pool, vec![("FAKE_PI_DELAY".to_owned(), "0.4".to_owned())]).await;
    let response = send(
        fixture.state.clone(),
        post(
            Some("conv-cancel-stream"),
            completion(true, only_user("slow")),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    wait_for_prompt(&fixture, "slow").await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    drop(response);

    let chat = chat_by_conversation(&fixture, "conv-cancel-stream").await;
    wait_for_idle(&fixture, chat.id).await;
    let rows = snapshot(&fixture, chat.id).await;
    let last = rows.last().expect("saved history");
    assert_eq!(last.role, "assistant");
    assert_eq!(last.payload["stopReason"], "aborted");
    assert_eq!(last.payload["content"][0]["text"], "echo: ");
}

#[sqlx::test(migrations = false)]
async fn disconnected_non_stream_client_cancels_the_turn(pool: sqlx::PgPool) {
    let fixture =
        Fixture::with_env(pool, vec![("FAKE_PI_DELAY".to_owned(), "0.4".to_owned())]).await;
    let state = fixture.state.clone();
    let request = post(
        Some("conv-cancel-plain"),
        completion(false, only_user("slow")),
    );
    let task = tokio::spawn(async move { send(state, request).await });
    wait_for_prompt(&fixture, "slow").await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    task.abort();
    let _ = task.await;

    let chat = chat_by_conversation(&fixture, "conv-cancel-plain").await;
    wait_for_idle(&fixture, chat.id).await;
    let rows = snapshot(&fixture, chat.id).await;
    let last = rows.last().expect("saved history");
    assert_eq!(last.role, "assistant");
    assert_eq!(last.payload["stopReason"], "aborted");
    assert_eq!(last.payload["content"][0]["text"], "echo: ");
}

#[sqlx::test(migrations = false)]
async fn models_lists_configured_model(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let response = send(fixture.state.clone(), get("/v1/models")).await;
    assert_eq!(response.status(), StatusCode::OK);

    let body = json_body(response).await;
    assert_eq!(body["object"], "list");
    assert_eq!(body["data"][0]["id"], "deepseek-flash");
    assert_eq!(body["data"][0]["object"], "model");
    assert_eq!(body["data"][0]["owned_by"], "apideepseekcom");
}

#[sqlx::test(migrations = false)]
async fn models_lists_every_connected_provider(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture
        .add_provider(
            "custom",
            "Local",
            "http://127.0.0.1:9999/v1",
            &["llama-3.1-70b"],
        )
        .await;

    let response = send(fixture.state.clone(), get("/v1/models")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    let models = body["data"].as_array().unwrap();
    let seen: Vec<(&str, &str)> = models
        .iter()
        .map(|model| {
            (
                model["id"].as_str().unwrap(),
                model["owned_by"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        vec![
            ("deepseek-flash", "apideepseekcom"),
            ("llama-3.1-70b", "1270019999v1")
        ]
    );
}

#[sqlx::test(migrations = false)]
async fn api_key_is_required_only_when_configured(pool: sqlx::PgPool) {
    let mut fixture = Fixture::new(pool).await;
    fixture.state.config.api_key = Some("secret".to_owned());

    let unauthorized = send(fixture.state.clone(), get("/v1/models")).await;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let body = json_body(unauthorized).await;
    assert_eq!(body["error"]["type"], "authentication_error");

    let authorized = Request::builder()
        .uri("/v1/models")
        .header(header::AUTHORIZATION, "Bearer secret")
        .body(Body::empty())
        .unwrap();
    let response = send(fixture.state.clone(), authorized).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[sqlx::test(migrations = false)]
async fn private_header_marks_a_new_conversation_and_stays_on_it(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let request = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-icarus-conversation-id", "conv-private")
        .header("x-icarus-private", "1")
        .body(Body::from(
            completion(false, only_user("hello")).to_string(),
        ))
        .unwrap();
    let response = send(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);

    let chat = chat_by_conversation(&fixture, "conv-private").await;
    assert!(chat.private);

    // A later request without the header keeps the same conversation private.
    let response = send(
        fixture.state.clone(),
        post(Some("conv-private"), completion(false, only_user("again"))),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let chat_after = chat_by_conversation(&fixture, "conv-private").await;
    assert_eq!(chat_after.id, chat.id);
    assert!(chat_after.private);

    // A normal conversation stays normal even if a client sends the header after creation.
    let request = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-icarus-conversation-id", "conv-normal")
        .body(Body::from(
            completion(false, only_user("hello")).to_string(),
        ))
        .unwrap();
    let response = send(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let normal = chat_by_conversation(&fixture, "conv-normal").await;
    assert!(!normal.private);

    let request = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-icarus-conversation-id", "conv-normal")
        .header("x-icarus-private", "true")
        .body(Body::from(
            completion(false, only_user("again")).to_string(),
        ))
        .unwrap();
    let response = send(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let normal_after = chat_by_conversation(&fixture, "conv-normal").await;
    assert_eq!(normal_after.id, normal.id);
    assert!(!normal_after.private);
}
