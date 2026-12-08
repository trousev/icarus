//! API панели чата: «Недавние», лента и стрим одного хода pi.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::http::{AppState, router};
use icarus::repo;
use serde_json::{Value, json};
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
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/chats/{id}/messages"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "text": message }).to_string()))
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
    body(response).await.as_array().unwrap().clone()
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
    let id = create_id(fixture.state.clone(), "Дизайн-система").await;

    let chats = list(fixture.state.clone()).await;
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0]["id"], id.to_string());
    assert_eq!(chats[0]["title"], "Дизайн-система");

    let chat = detail(fixture.state.clone(), id).await;
    assert_eq!(chat["title"], "Дизайн-система");
    assert_eq!(chat["messages"], json!([]));
}

#[sqlx::test(migrations = false)]
async fn chat_without_title_is_named_new_chat(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let response = create(fixture.state.clone(), None).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(body(response).await["title"], "Новый чат");
}

#[sqlx::test(migrations = false)]
async fn send_streams_deltas_and_persists_visible_messages(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Первый").await;

    let response = send(fixture.state.clone(), id, "привет").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );

    let events = events(&text(response).await);
    assert_eq!(content(&events), "echo: привет");
    assert_eq!(events.last().unwrap()["type"], "done");

    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["text"], "привет");
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["text"], "echo: привет");
    assert!(messages[0]["ts"].as_i64().unwrap() > 0);

    // system из снапшота pi в ленту не попадает.
    let rows = repo::chat_history(&fixture.db, id).await.unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].role, "system");
}

#[sqlx::test(migrations = false)]
async fn next_message_continues_the_same_chat(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Разговор").await;

    let first = send(fixture.state.clone(), id, "первая").await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(content(&events(&text(first).await)), "echo: первая");

    let second = send(fixture.state.clone(), id, "вторая").await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(content(&events(&text(second).await)), "echo: вторая");

    let chat = detail(fixture.state.clone(), id).await;
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    let texts: Vec<&str> = messages
        .iter()
        .map(|message| message["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["первая", "echo: первая", "вторая", "echo: вторая"]);

    assert_eq!(fixture.prompts(), vec!["первая", "вторая"]);
    assert_eq!(list(fixture.state.clone()).await.len(), 1);
}

#[sqlx::test(migrations = false)]
async fn first_message_names_an_untitled_chat(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "").await;
    let long = "Собери палитру для тёплой тёмной темы и покажи токены";
    assert_eq!(
        send(fixture.state.clone(), id, long).await.status(),
        StatusCode::OK
    );

    let chats = list(fixture.state.clone()).await;
    assert_eq!(chats[0]["title"], "Собери палитру для тёплой тёмной т…");
}

#[sqlx::test(migrations = false)]
async fn empty_message_and_unknown_chat_are_rejected(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Чат").await;

    let empty = send(fixture.state.clone(), id, "   ").await;
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);

    let missing = send(fixture.state.clone(), Uuid::new_v4(), "привет").await;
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
    body(response).await.as_array().unwrap().clone()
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

    let created = call(
        fixture.state.clone(),
        with_user(
            Request::builder()
                .method("POST")
                .uri("/api/chats")
                .header(header::CONTENT_TYPE, "application/json"),
            Some("alice"),
        )
        .body(Body::from(json!({ "title": "Алискин чат" }).to_string()))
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
        .body(Body::from(json!({ "text": "чужое" }).to_string()))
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
        .body(Body::from(json!({ "text": "привет" }).to_string()))
        .unwrap(),
    )
    .await;
    assert_eq!(own_send.status(), StatusCode::OK);
    assert_eq!(content(&events(&text(own_send).await)), "echo: привет");
}

#[sqlx::test(migrations = false)]
async fn no_header_and_no_dev_user_is_401(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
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

    let named = call(
        fixture.state.clone(),
        with_user(Request::builder().uri("/api/chats"), Some("alice"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(named.status(), StatusCode::OK);
    assert!(body(named).await.as_array().unwrap().is_empty());
}

#[sqlx::test(migrations = false)]
async fn thinking_and_tools_are_grouped_into_one_assistant_turn(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let id = create_id(fixture.state.clone(), "Инструменты").await;

    let response = send(fixture.state.clone(), id, "[[tools]] покажи файлы").await;
    assert_eq!(response.status(), StatusCode::OK);
    let events = events(&text(response).await);

    let thinking: String = events
        .iter()
        .filter(|event| event["type"] == "thinking_delta")
        .filter_map(|event| event["text"].as_str())
        .collect();
    assert_eq!(thinking, "Надо посмотреть файл.");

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
    assert_eq!(messages.len(), 2, "ход — одна реплика ассистента");
    assert_eq!(messages[0]["role"], "user");
    let assistant = &messages[1];
    assert_eq!(assistant["text"], "Готово: file.txt.");
    assert_eq!(
        assistant["thinking"],
        "Надо посмотреть файл.\n\nСейчас проверю."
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
