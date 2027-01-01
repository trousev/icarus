//! Telegram channel end to end: a fake Bot API, the real bot and the fake pi engine.

mod common;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{Method, Request, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::any,
};
use http_body_util::BodyExt;
use icarus::{
    http::{AppState, router},
    keys::{Feature, Owner},
    repo,
    telegram::{TelegramBot, api::TelegramApi},
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

use common::Fixture;

#[derive(Clone, Debug)]
struct FakeCall {
    method: String,
    body: Value,
}

#[derive(Clone)]
struct FakeState {
    calls: Arc<Mutex<Vec<FakeCall>>>,
    next_message_id: Arc<AtomicI64>,
    /// Method name -> Bot API error payload.
    failures: Arc<Mutex<HashMap<String, Value>>>,
    /// One-shot failures removed by the first matching call.
    fail_once: Arc<Mutex<HashMap<String, Value>>>,
    /// Method name -> (call number, Bot API error payload) for a single failing call.
    fail_at: Arc<Mutex<HashMap<String, (usize, Value)>>>,
    /// Method name -> (calls before the delay starts, artificial delay).
    delays: Arc<Mutex<HashMap<String, (usize, Duration)>>>,
}

struct FakeBot {
    base: String,
    state: FakeState,
}

impl FakeBot {
    async fn start() -> Self {
        let state = FakeState {
            calls: Arc::new(Mutex::new(Vec::new())),
            next_message_id: Arc::new(AtomicI64::new(100)),
            failures: Arc::new(Mutex::new(HashMap::new())),
            fail_once: Arc::new(Mutex::new(HashMap::new())),
            fail_at: Arc::new(Mutex::new(HashMap::new())),
            delays: Arc::new(Mutex::new(HashMap::new())),
        };
        let app = Router::new()
            .fallback(any(fake_handler))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base: format!("http://{addr}"),
            state,
        }
    }

    fn calls(&self) -> Vec<FakeCall> {
        self.state.calls.lock().unwrap().clone()
    }

    fn messages(&self) -> Vec<Value> {
        self.calls()
            .into_iter()
            .filter(|call| call.method == "sendMessage" || call.method == "editMessageText")
            .map(|call| call.body)
            .collect()
    }

    fn has_text(&self, needle: &str) -> bool {
        self.messages().iter().any(|body| {
            body["text"]
                .as_str()
                .is_some_and(|text| text.contains(needle))
        })
    }

    fn fail(&self, method: &str) {
        self.state.failures.lock().unwrap().insert(
            method.to_owned(),
            json!({
                "ok": false,
                "error_code": 500,
                "description": format!("{method} failed")
            }),
        );
    }

    fn fail_once(&self, method: &str) {
        self.state.fail_once.lock().unwrap().insert(
            method.to_owned(),
            json!({
                "ok": false,
                "error_code": 500,
                "description": format!("{method} failed")
            }),
        );
    }

    fn fail_on_call(&self, method: &str, call_number: usize) {
        self.state.fail_at.lock().unwrap().insert(
            method.to_owned(),
            (
                call_number,
                json!({
                    "ok": false,
                    "error_code": 500,
                    "description": format!("{method} failed on call {call_number}")
                }),
            ),
        );
    }

    fn fail_with(&self, method: &str, code: u16, retry_after: Option<u64>) {
        let mut body = json!({
            "ok": false,
            "error_code": code,
            "description": format!("{method} failed")
        });
        if let Some(seconds) = retry_after {
            body["parameters"] = json!({"retry_after": seconds});
        }
        self.state
            .failures
            .lock()
            .unwrap()
            .insert(method.to_owned(), body);
    }

    fn call_count(&self, method: &str) -> usize {
        self.calls()
            .into_iter()
            .filter(|call| call.method == method)
            .count()
    }

    fn delay(&self, method: &str, delay: Duration) {
        self.delay_from(method, 0, delay);
    }

    fn delay_from(&self, method: &str, skip: usize, delay: Duration) {
        self.state
            .delays
            .lock()
            .unwrap()
            .insert(method.to_owned(), (skip, delay));
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn multipart_quoted(line: &str, key: &str) -> Option<String> {
    let marker = format!(" {key}=\"");
    let start = line.find(&marker)? + marker.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

fn parse_multipart_body(bytes: &[u8]) -> Option<Value> {
    if !bytes.starts_with(b"--") {
        return None;
    }
    let first_line_end = find_bytes(bytes, b"\r\n")?;
    let boundary = &bytes[2..first_line_end];
    let mut separator = b"\r\n--".to_vec();
    separator.extend_from_slice(boundary);
    let mut fields = serde_json::Map::new();
    let mut files = Vec::new();
    let mut rest = &bytes[first_line_end + 2..];
    loop {
        if rest.starts_with(b"--") {
            break;
        }
        let header_end = find_bytes(rest, b"\r\n\r\n")?;
        let headers = String::from_utf8_lossy(&rest[..header_end]);
        let after_headers = &rest[header_end + 4..];
        let next = find_bytes(after_headers, &separator);
        let content = match next {
            Some(index) => &after_headers[..index],
            None => after_headers,
        };
        let mut name = None;
        let mut filename = None;
        let mut content_type = None;
        for line in headers.lines() {
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("content-disposition:") {
                name = multipart_quoted(line, "name");
                filename = multipart_quoted(line, "filename");
            } else if lower.starts_with("content-type:") {
                content_type = Some(
                    line.split_once(':')
                        .map(|(_, value)| value.trim().to_owned())
                        .unwrap_or_default(),
                );
            }
        }
        let name = name?;
        if let Some(filename) = filename {
            files.push(json!({
                "field": name,
                "filename": filename,
                "content_type": content_type,
                "content": String::from_utf8_lossy(content),
            }));
        } else {
            fields.insert(name, json!(String::from_utf8_lossy(content)));
        }
        let Some(index) = next else {
            break;
        };
        let tail = &after_headers[index + separator.len()..];
        if tail.starts_with(b"--") {
            break;
        }
        if !tail.starts_with(b"\r\n") {
            break;
        }
        rest = &tail[2..];
    }
    Some(json!({"fields": fields, "files": files}))
}

async fn fake_handler(State(state): State<FakeState>, uri: Uri, bytes: Bytes) -> Response {
    let path = uri.path().to_owned();
    if path.starts_with("/file/") {
        return (StatusCode::OK, vec![0xff, 0xd8, 0xff, 0xd9]).into_response();
    }
    if path == "/audio/transcriptions" {
        state.calls.lock().unwrap().push(FakeCall {
            method: "transcribe".to_owned(),
            body: json!({}),
        });
        return Json(json!({"text": "hello voice"})).into_response();
    }
    let method = path.rsplit('/').next().unwrap_or("").to_owned();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        parse_multipart_body(&bytes)
            .map(|form| json!({"multipart": form}))
            .unwrap_or_else(|| json!({"raw": bytes.len()}))
    });
    state.calls.lock().unwrap().push(FakeCall {
        method: method.clone(),
        body: body.clone(),
    });
    let call_number = state
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|call| call.method == method)
        .count();
    let delay = state
        .delays
        .lock()
        .unwrap()
        .get(&method)
        .and_then(|(skip, delay)| (call_number > *skip).then_some(*delay));
    if let Some(delay) = delay {
        tokio::time::sleep(delay).await;
    }
    if let Some(failure) = state.failures.lock().unwrap().get(&method).cloned() {
        return Json(failure).into_response();
    }
    if let Some(failure) = state.fail_once.lock().unwrap().remove(&method) {
        return Json(failure).into_response();
    }
    if let Some(failure) = state
        .fail_at
        .lock()
        .unwrap()
        .get(&method)
        .filter(|(at, _)| *at == call_number)
        .map(|(_, failure)| failure.clone())
    {
        return Json(failure).into_response();
    }
    match method.as_str() {
        "getMe" => {
            Json(json!({"ok": true, "result": {"id": 1, "username": "test_bot"}})).into_response()
        }
        "setMyCommands" | "editMessageText" | "sendChatAction" | "editForumTopic"
        | "deleteForumTopic" => Json(json!({"ok": true, "result": true})).into_response(),
        "getUpdates" => Json(json!({"ok": true, "result": []})).into_response(),
        "sendMessage" | "sendPhoto" | "sendDocument" => {
            let id = state.next_message_id.fetch_add(1, Ordering::SeqCst);
            Json(json!({"ok": true, "result": {"message_id": id}})).into_response()
        }
        "getFile" => Json(json!({
            "ok": true,
            "result": {"file_id": "f", "file_path": "photos/pic.jpg", "file_size": 4}
        }))
        .into_response(),
        _ => Json(json!({"ok": true, "result": {}})).into_response(),
    }
}

async fn person(fixture: &Fixture, external_id: &str, telegram: &str) -> uuid::Uuid {
    let user = repo::find_or_create_user(&fixture.db, external_id, external_id)
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, user.id, "user")
        .await
        .unwrap();
    repo::update_user_profile(&fixture.db, user.id, Some(Some(telegram)), Some("en"))
        .await
        .unwrap();
    user.id
}

fn update_json(message: Value) -> icarus::telegram::api::Update {
    serde_json::from_value(json!({"update_id": 1, "message": message})).unwrap()
}

fn private_message(message_id: i64, user_id: i64, username: &str, text: &str) -> Value {
    json!({
        "message_id": message_id,
        "chat": {"id": 900, "type": "private"},
        "from": {"id": user_id, "username": username},
        "text": text
    })
}

async fn call(state: AppState, request: Request<axum::body::Body>) -> Response {
    router(state).oneshot(request).await.unwrap()
}

async fn panel_chats(fixture: &Fixture, login: &str) -> Vec<Value> {
    let request = Request::builder()
        .uri("/api/chats")
        .header("Remote-User", login)
        .body(axum::body::Body::empty())
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let page: Value = serde_json::from_slice(&bytes).unwrap();
    page["items"].as_array().unwrap().clone()
}

async fn panel_detail(fixture: &Fixture, login: &str, id: &str) -> Value {
    let request = Request::builder()
        .uri(format!("/api/chats/{id}"))
        .header("Remote-User", login)
        .body(axum::body::Body::empty())
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn panel_patch(fixture: &Fixture, login: &str, id: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(Method::PATCH)
        .uri(format!("/api/chats/{id}"))
        .header("Remote-User", login)
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

async fn wait_for_call(fake: &FakeBot, method: &str, predicate: impl Fn(&FakeCall) -> bool) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if fake
                .calls()
                .iter()
                .any(|call| call.method == method && predicate(call))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {method}"));
}

async fn wait_for_typing(fake: &FakeBot, expected: usize, within: Duration) {
    tokio::time::timeout(within, async {
        while fake.call_count("sendChatAction") < expected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for {expected} typing refresh(es), got {}",
            fake.call_count("sendChatAction")
        )
    });
}

async fn wait_for_send_message(fake: &FakeBot, within: Duration) {
    tokio::time::timeout(within, async {
        while fake.call_count("sendMessage") == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for sendMessage");
}

async fn wait_for_count(fake: &FakeBot, method: &str, expected: usize) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if fake.call_count(method) >= expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {expected} calls of {method}"));
}

async fn wait_for_place_title(
    db: &sea_orm::DatabaseConnection,
    chat_id: uuid::Uuid,
    expected: &str,
) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let places = repo::channel_places_for_chat(db, chat_id).await.unwrap();
            if places
                .iter()
                .any(|place| place.metadata["topic_title"] == expected)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for topic_title {expected}"));
}

async fn panel_send(fixture: &Fixture, login: &str, id: &str, text: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/chats/{id}/messages"))
        .header("Remote-User", login)
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(json!({"text": text}).to_string()))
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[sqlx::test(migrations = false)]
async fn telegram_turn_creates_a_visible_chat_and_continues_from_the_panel(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice_id = person(&fixture, "alice", "alice_tg").await;
    let fake = FakeBot::start().await;
    let api = TelegramApi::new(&fake.base, "test-token");
    let bot = TelegramBot::new(fixture.state.clone(), api);

    bot.handle_update(update_json(private_message(
        10,
        700,
        "alice_tg",
        "hello telegram",
    )))
    .await;

    assert_eq!(fixture.prompts(), vec!["hello telegram"]);
    assert!(fake.has_text("echo: hello telegram"));
    assert!(
        !fake.has_text("Continuing the conversation"),
        "a new chat must not claim it continues a panel conversation"
    );

    let chats = panel_chats(&fixture, "alice").await;
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0]["channel"], "telegram");
    let chat_id = chats[0]["chatId"].as_str().unwrap().to_owned();
    let detail = panel_detail(&fixture, "alice", &chat_id).await;
    assert_eq!(detail["messages"][0]["text"], "hello telegram");
    assert_eq!(detail["messages"][1]["text"], "echo: hello telegram");

    let before_panel = fake.messages().len();
    let stream = panel_send(&fixture, "alice", &chat_id, "from panel").await;
    assert!(stream.contains("echo: ") && stream.contains("from panel"));
    let after_panel = fake.messages().len();
    assert_eq!(
        before_panel, after_panel,
        "the panel answer must not be delivered to Telegram"
    );

    bot.handle_update(update_json(private_message(
        11,
        700,
        "alice_tg",
        "back in telegram",
    )))
    .await;
    assert!(
        fixture
            .prompts()
            .last()
            .unwrap()
            .contains("back in telegram")
    );
    assert!(fake.has_text("Continuing the conversation"));

    // The same place did not create a second chat, and the owner sees one conversation.
    let chats = panel_chats(&fixture, "alice").await;
    assert_eq!(chats.len(), 1);
    let detail = panel_detail(&fixture, "alice", &chat_id).await;
    let texts: Vec<&str> = detail["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        texts,
        [
            "hello telegram",
            "echo: hello telegram",
            "from panel",
            "echo: from panel",
            "back in telegram",
            "echo: back in telegram",
        ]
    );
    let _ = alice_id;
}

#[sqlx::test(migrations = false)]
async fn telegram_answer_waits_and_is_sent_once_without_edits(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    person(&fixture, "alice", "alice_tg").await;
    let fake = FakeBot::start().await;
    let api = TelegramApi::new(&fake.base, "test-token");
    let bot = TelegramBot::new(fixture.state.clone(), api);

    bot.handle_update(update_json(private_message(11, 700, "alice_tg", "short")))
        .await;
    assert_eq!(fake.call_count("sendMessage"), 1);
    assert!(fake.has_text("echo: short"));

    let prompt = format!("long answer {}", "word ".repeat(900));
    bot.handle_update(update_json(private_message(12, 700, "alice_tg", &prompt)))
        .await;

    assert_eq!(
        fake.call_count("editMessageText"),
        0,
        "the answer must not be edited while it grows"
    );
    assert!(
        fake.calls().iter().any(|call| {
            call.method == "sendChatAction" && call.body["action"] == json!("typing")
        })
    );
    let sent: Vec<String> = fake
        .calls()
        .into_iter()
        .filter(|call| call.method == "sendMessage")
        .filter_map(|call| call.body["text"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(sent.len(), 3, "a long answer is split without edits");
    assert_eq!(
        sent[1..].concat().split_whitespace().collect::<Vec<_>>(),
        format!("echo: {prompt}")
            .split_whitespace()
            .collect::<Vec<_>>()
    );
}

#[sqlx::test(migrations = false)]
async fn telegram_typing_stays_alive_through_long_thinking_and_stops_on_finish(pool: sqlx::PgPool) {
    let fixture = Fixture::with_env(
        pool,
        vec![("FAKE_PI_THINK_DELAY".to_owned(), "8".to_owned())],
    )
    .await;
    person(&fixture, "alice", "alice_tg").await;
    let fake = FakeBot::start().await;
    // A slow final message proves the heartbeat was stopped before sending the answer:
    // otherwise it would tick again while sendMessage is still in flight.
    fake.delay("sendMessage", Duration::from_secs(5));
    let api = TelegramApi::new(&fake.base, "test-token");
    let bot = Arc::new(TelegramBot::new(fixture.state.clone(), api));

    let running = {
        let bot = Arc::clone(&bot);
        tokio::spawn(async move {
            bot.handle_update(update_json(private_message(
                14,
                700,
                "alice_tg",
                "slow think",
            )))
            .await;
        })
    };
    wait_for_typing(&fake, 2, Duration::from_millis(6500)).await;
    assert!(
        fake.messages().is_empty(),
        "typing must refresh before the answer is sent"
    );
    wait_for_send_message(&fake, Duration::from_secs(20)).await;
    let sending = fake.call_count("sendChatAction");
    tokio::time::sleep(Duration::from_millis(4500)).await;
    assert_eq!(
        fake.call_count("sendChatAction"),
        sending,
        "typing must stop when the turn finishes, before the final message"
    );
    running.await.unwrap();
    assert!(fake.has_text("echo: slow think"));
}

#[sqlx::test(migrations = false)]
async fn telegram_typing_stays_alive_through_long_tool_execution(pool: sqlx::PgPool) {
    let fixture = Fixture::with_env(
        pool,
        vec![("FAKE_PI_TOOL_DELAY".to_owned(), "8".to_owned())],
    )
    .await;
    person(&fixture, "alice", "alice_tg").await;
    let fake = FakeBot::start().await;
    let api = TelegramApi::new(&fake.base, "test-token");
    let bot = Arc::new(TelegramBot::new(fixture.state.clone(), api));

    let running = {
        let bot = Arc::clone(&bot);
        tokio::spawn(async move {
            bot.handle_update(update_json(private_message(
                15,
                700,
                "alice_tg",
                "[[tools]] slow tool",
            )))
            .await;
        })
    };
    wait_for_typing(&fake, 2, Duration::from_millis(6500)).await;
    assert!(
        fake.messages().is_empty(),
        "typing must refresh while the tool is still running"
    );
    running.await.unwrap();

    assert!(fake.has_text("Done: file.txt."));
}

#[sqlx::test(migrations = false)]
async fn telegram_typing_stops_on_turn_error(pool: sqlx::PgPool) {
    let fixture = Fixture::with_env(
        pool,
        vec![("FAKE_PI_THINK_DELAY".to_owned(), "8".to_owned())],
    )
    .await;
    person(&fixture, "alice", "alice_tg").await;
    let fake = FakeBot::start().await;
    fake.delay("sendMessage", Duration::from_secs(5));
    let api = TelegramApi::new(&fake.base, "test-token");
    let bot = Arc::new(TelegramBot::new(fixture.state.clone(), api));

    let running = {
        let bot = Arc::clone(&bot);
        tokio::spawn(async move {
            bot.handle_update(update_json(private_message(
                16,
                700,
                "alice_tg",
                "[[error]] broken",
            )))
            .await;
        })
    };
    wait_for_typing(&fake, 2, Duration::from_millis(6500)).await;
    wait_for_send_message(&fake, Duration::from_secs(20)).await;
    let sending = fake.call_count("sendChatAction");
    tokio::time::sleep(Duration::from_millis(4500)).await;
    assert_eq!(
        fake.call_count("sendChatAction"),
        sending,
        "typing must stop when the turn fails, before the warning is sent"
    );
    running.await.unwrap();
    assert!(fake.has_text("The turn failed"));
}

#[sqlx::test(migrations = false)]
async fn telegram_typing_stops_on_stop(pool: sqlx::PgPool) {
    let fixture =
        Fixture::with_env(pool, vec![("FAKE_PI_DELAY".to_owned(), "15".to_owned())]).await;
    person(&fixture, "alice", "alice_tg").await;
    let fake = FakeBot::start().await;
    let api = TelegramApi::new(&fake.base, "test-token");
    let bot = Arc::new(TelegramBot::new(fixture.state.clone(), api));

    let running = {
        let bot = Arc::clone(&bot);
        tokio::spawn(async move {
            bot.handle_update(update_json(private_message(
                17,
                700,
                "alice_tg",
                "slow stop",
            )))
            .await;
        })
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        while fixture.prompts().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the turn did not start");
    wait_for_typing(&fake, 2, Duration::from_millis(6500)).await;

    bot.handle_update(update_json(private_message(18, 700, "alice_tg", "/stop")))
        .await;
    tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("stop must cancel the turn before it finishes naturally")
        .unwrap();

    let settled = fake.call_count("sendChatAction");
    tokio::time::sleep(Duration::from_millis(4500)).await;
    assert_eq!(
        fake.call_count("sendChatAction"),
        settled,
        "typing must stop when the person stops the turn"
    );
}

#[sqlx::test(migrations = false)]
async fn telegram_typing_stop_does_not_wait_for_an_in_flight_refresh(pool: sqlx::PgPool) {
    let fixture =
        Fixture::with_env(pool, vec![("FAKE_PI_DELAY".to_owned(), "4.5".to_owned())]).await;
    person(&fixture, "alice", "alice_tg").await;
    let fake = FakeBot::start().await;
    // Only the heartbeat after the initial action hangs; stopping the turn must not wait 60s.
    fake.delay_from("sendChatAction", 1, Duration::from_secs(60));
    let api = TelegramApi::new(&fake.base, "test-token");
    let bot = Arc::new(TelegramBot::new(fixture.state.clone(), api));

    let running = {
        let bot = Arc::clone(&bot);
        tokio::spawn(async move {
            bot.handle_update(update_json(private_message(
                19,
                700,
                "alice_tg",
                "slow heartbeat",
            )))
            .await;
        })
    };
    wait_for_typing(&fake, 2, Duration::from_millis(6500)).await;
    tokio::time::timeout(Duration::from_secs(20), running)
        .await
        .expect("finishing must not wait for the stalled typing refresh")
        .unwrap();
    assert!(fake.has_text("echo: slow heartbeat"));
}

#[sqlx::test(migrations = false)]
async fn telegram_failed_chunk_still_reports_the_error(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    person(&fixture, "alice", "alice_tg").await;
    let fake = FakeBot::start().await;
    fake.fail_once("sendMessage");
    let api = TelegramApi::new(&fake.base, "test-token");
    let bot = TelegramBot::new(fixture.state.clone(), api);

    let prompt = format!("long answer {}", "word ".repeat(900));
    bot.handle_update(update_json(private_message(13, 700, "alice_tg", &prompt)))
        .await;

    assert_eq!(fake.call_count("editMessageText"), 0);
    assert!(fake.has_text("I could not answer"));
}

#[sqlx::test(migrations = false)]
async fn photo_becomes_an_attachment_and_reaches_vision(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    person(&fixture, "alice", "alice_tg").await;
    let fake = FakeBot::start().await;
    let api = TelegramApi::new(&fake.base, "test-token");
    let bot = TelegramBot::new(fixture.state.clone(), api);

    bot.handle_update(update_json(json!({
        "message_id": 20,
        "chat": {"id": 900, "type": "private"},
        "from": {"id": 700, "username": "alice_tg"},
        "caption": "look at this",
        "photo": [{"file_id": "small", "width": 10, "height": 10},
                  {"file_id": "big", "width": 100, "height": 100, "file_size": 4}]
    })))
    .await;

    assert_eq!(fixture.prompts(), vec!["look at this"]);
    let chats = panel_chats(&fixture, "alice").await;
    assert_eq!(chats.len(), 1);
    let chat_id = chats[0]["chatId"].as_str().unwrap();
    let detail = panel_detail(&fixture, "alice", chat_id).await;
    assert_eq!(
        detail["messages"][0]["attachments"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        detail["messages"][0]["attachments"][0]["mime"],
        "image/jpeg"
    );
    assert_eq!(
        detail["messages"][1]["text"],
        "echo: look at this [images:1]"
    );
}

#[sqlx::test(migrations = false)]
async fn voice_is_transcribed_with_the_transcription_role(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    person(&fixture, "alice", "alice_tg").await;
    let fake = FakeBot::start().await;
    // Point the provider at the fake server and choose the transcription role.
    let provider = fixture
        .add_provider("openai", "Voice", &fake.base, &["whisper"])
        .await;
    repo::set_model_role(
        &fixture.db,
        "transcription",
        &provider.slug,
        "whisper",
        "off",
    )
    .await
    .unwrap();
    let api = TelegramApi::new(&fake.base, "test-token");
    let bot = TelegramBot::new(fixture.state.clone(), api);

    bot.handle_update(update_json(json!({
        "message_id": 30,
        "chat": {"id": 900, "type": "private"},
        "from": {"id": 700, "username": "alice_tg"},
        "voice": {"file_id": "v", "duration": 2, "mime_type": "audio/ogg", "file_size": 4}
    })))
    .await;

    assert_eq!(fixture.prompts(), vec!["[voice message, 2s] hello voice"]);
    assert!(fake.has_text("echo: [voice message, 2s] hello voice"));
}

#[sqlx::test(migrations = false)]
async fn local_file_link_in_the_answer_is_sent_as_a_document(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice_id = person(&fixture, "alice", "alice_tg").await;
    let workspace = fixture.user_workspace(alice_id);
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("report.txt"), b"quarterly report").unwrap();
    let fake = FakeBot::start().await;
    let api = TelegramApi::new(&fake.base, "test-token");
    let bot = TelegramBot::new(fixture.state.clone(), api);

    bot.handle_update(update_json(private_message(
        35,
        700,
        "alice_tg",
        "Send [report](/workspace/report.txt)",
    )))
    .await;

    // The fake pi echoes the prompt, so the final answer contains the local link.
    let messages = fake.messages();
    assert!(messages.iter().any(|body| {
        body["text"]
            .as_str()
            .is_some_and(|text| text.contains("echo:"))
    }));
    assert!(
        !messages.iter().any(|body| {
            body["text"]
                .as_str()
                .is_some_and(|text| text.contains("/workspace/"))
        }),
        "the local path must not appear in the message"
    );
    assert!(
        fake.calls()
            .iter()
            .any(|call| call.method == "sendDocument")
    );
}

#[sqlx::test(migrations = false)]
async fn topics_are_separate_chats(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    person(&fixture, "alice", "alice_tg").await;
    let fake = FakeBot::start().await;
    let api = TelegramApi::new(&fake.base, "test-token");
    let bot = TelegramBot::new(fixture.state.clone(), api);

    bot.handle_update(update_json(private_message(
        40,
        700,
        "alice_tg",
        "root chat",
    )))
    .await;
    let mut topic = private_message(41, 700, "alice_tg", "topic hello");
    topic["message_thread_id"] = json!(42);
    topic["is_topic_message"] = json!(true);
    bot.handle_update(update_json(topic)).await;
    let mut topic_again = private_message(42, 700, "alice_tg", "topic second");
    topic_again["message_thread_id"] = json!(42);
    topic_again["is_topic_message"] = json!(true);
    bot.handle_update(update_json(topic_again)).await;

    let chats = panel_chats(&fixture, "alice").await;
    assert_eq!(chats.len(), 2, "root and one topic are two chats");
    let prompts = fixture.prompts();
    assert_eq!(prompts.len(), 3);
    assert_eq!(prompts[1], "topic hello");
    assert_eq!(prompts[2], "topic second");
    // The topic reply carries message_thread_id.
    assert!(
        fake.calls()
            .iter()
            .any(|call| call.method == "sendMessage" && call.body["message_thread_id"] == 42)
    );
}

#[sqlx::test(migrations = false)]
async fn no_username_unknown_and_guest_are_refused(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    person(&fixture, "alice", "alice_tg").await;
    let guest = repo::find_or_create_user(&fixture.db, "guest", "guest")
        .await
        .unwrap();
    repo::update_user_profile(&fixture.db, guest.id, Some(Some("guest_tg")), Some("en"))
        .await
        .unwrap();
    let fake = FakeBot::start().await;
    let bot = TelegramBot::new(
        fixture.state.clone(),
        TelegramApi::new(&fake.base, "test-token"),
    );

    let mut no_username = private_message(1, 700, "", "hello");
    no_username["from"] = json!({"id": 700});
    bot.handle_update(update_json(no_username)).await;
    bot.handle_update(update_json(private_message(2, 701, "nobody_tg", "hello")))
        .await;
    bot.handle_update(update_json(private_message(3, 702, "guest_tg", "hello")))
        .await;

    assert!(
        fixture.prompts().is_empty(),
        "refusals must not start a turn"
    );
    assert!(panel_chats(&fixture, "alice").await.is_empty());
    let texts: Vec<String> = fake
        .messages()
        .into_iter()
        .filter_map(|body| body["text"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(texts.len(), 3, "{texts:?}");
    assert!(texts[2].contains("do not have access"), "{texts:?}");
}

#[sqlx::test(migrations = false)]
async fn topic_title_and_archive_follow_panel_and_plugin_changes(pool: sqlx::PgPool) {
    let fake = FakeBot::start().await;
    let base = fake.base.clone();
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.telegram_api_base = base;
    })
    .await;
    fixture.set_telegram_token("test-token").await;
    person(&fixture, "alice", "alice_tg").await;
    fixture.enable("titles").await;
    let bot = TelegramBot::new(
        fixture.state.clone(),
        TelegramApi::new(&fake.base, "test-token"),
    );

    let mut created = private_message(40, 700, "alice_tg", "");
    created.as_object_mut().unwrap().remove("text");
    created["message_thread_id"] = json!(42);
    created["forum_topic_created"] = json!({"name": "Initial topic"});
    bot.handle_update(update_json(created)).await;
    let mut topic = private_message(41, 700, "alice_tg", "topic hello");
    topic["message_thread_id"] = json!(42);
    topic["is_topic_message"] = json!(true);
    bot.handle_update(update_json(topic)).await;

    let chats = panel_chats(&fixture, "alice").await;
    assert_eq!(chats.len(), 1);
    let chat_id = chats[0]["chatId"].as_str().unwrap().to_owned();
    let chat_uuid = uuid::Uuid::parse_str(&chat_id).unwrap();
    assert_eq!(chats[0]["title"], "Initial topic");
    let places = repo::channel_places_for_chat(&fixture.db, chat_uuid)
        .await
        .unwrap();
    assert_eq!(places[0].metadata["topic_title"], "Initial topic");

    // Renaming in the panel renames the Telegram topic and records the applied name.
    let (status, renamed) = panel_patch(
        &fixture,
        "alice",
        &chat_id,
        json!({"title": "Garden notes"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["title"], "Garden notes");
    wait_for_call(&fake, "editForumTopic", |call| {
        call.body["chat_id"] == 900
            && call.body["message_thread_id"] == 42
            && call.body["name"] == "Garden notes"
    })
    .await;
    wait_for_place_title(&fixture.db, chat_uuid, "Garden notes").await;

    // Telegram echoes our own rename: the chat and the topic must not be touched again.
    let edits_before = fake.call_count("editForumTopic");
    let mut echoed = private_message(42, 700, "alice_tg", "");
    echoed.as_object_mut().unwrap().remove("text");
    echoed["message_thread_id"] = json!(42);
    echoed["forum_topic_edited"] = json!({"name": "Garden notes"});
    bot.handle_update(update_json(echoed)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(fake.call_count("editForumTopic"), edits_before);
    let detail = panel_detail(&fixture, "alice", &chat_id).await;
    assert_eq!(detail["title"], "Garden notes");

    // A title that normalizes differently is applied to the topic, but Telegram's echo must not
    // rewrite the raw chat title stored for the panel.
    let raw_title = "Wide   title";
    let (status, _) = panel_patch(&fixture, "alice", &chat_id, json!({"title": raw_title})).await;
    assert_eq!(status, StatusCode::OK);
    wait_for_call(&fake, "editForumTopic", |call| {
        call.body["name"] == "Wide title"
    })
    .await;
    wait_for_place_title(&fixture.db, chat_uuid, "Wide title").await;
    let edits_before_echo = fake.call_count("editForumTopic");
    let mut normalized_echo = private_message(45, 700, "alice_tg", "");
    normalized_echo.as_object_mut().unwrap().remove("text");
    normalized_echo["message_thread_id"] = json!(42);
    normalized_echo["forum_topic_edited"] = json!({"name": "Wide title"});
    bot.handle_update(update_json(normalized_echo)).await;
    let detail = panel_detail(&fixture, "alice", &chat_id).await;
    assert_eq!(detail["title"], raw_title);
    assert_eq!(fake.call_count("editForumTopic"), edits_before_echo);

    // /rename is not a command any more: with no arguments it gets the unknown-command hint
    // instead of being sent to pi or renaming anything.
    let mut old_command = private_message(44, 700, "alice_tg", "/rename");
    old_command["message_thread_id"] = json!(42);
    bot.handle_update(update_json(old_command)).await;
    let detail = panel_detail(&fixture, "alice", &chat_id).await;
    assert_eq!(detail["title"], raw_title);
    assert!(fake.has_text("I do not know that command."));
    assert_eq!(
        fixture.prompts().len(),
        1,
        "an unknown command must not start a turn"
    );
    let edits_before_user = fake.call_count("editForumTopic");

    // A person renames the topic in Telegram: the panel follows, Telegram is not called back.
    let mut user_renamed = private_message(43, 700, "alice_tg", "");
    user_renamed.as_object_mut().unwrap().remove("text");
    user_renamed["message_thread_id"] = json!(42);
    user_renamed["forum_topic_edited"] = json!({"name": "My own name"});
    bot.handle_update(update_json(user_renamed)).await;
    let detail = panel_detail(&fixture, "alice", &chat_id).await;
    assert_eq!(detail["title"], "My own name");
    assert_eq!(fake.call_count("editForumTopic"), edits_before_user);
    wait_for_place_title(&fixture.db, chat_uuid, "My own name").await;

    // The AI rename tool goes through the same engine hook.
    let token = fixture.state.plugins.issue_token(chat_uuid);
    let request = Request::builder()
        .method(Method::POST)
        .uri("/internal/tools/rename_chat")
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(
            json!({"token": token, "arguments": {"title": "AI title"}}).to_string(),
        ))
        .unwrap();
    let response = icarus::http::internal(fixture.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    wait_for_call(&fake, "editForumTopic", |call| {
        call.body["name"] == "AI title" && call.body["message_thread_id"] == 42
    })
    .await;
    wait_for_place_title(&fixture.db, chat_uuid, "AI title").await;

    // Archiving deletes the topic; restoring and archiving again do not call Telegram again.
    let (status, archived) =
        panel_patch(&fixture, "alice", &chat_id, json!({"archived": true})).await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    assert_eq!(archived["archived"], true);
    wait_for_call(&fake, "deleteForumTopic", |call| {
        call.body["chat_id"] == 900 && call.body["message_thread_id"] == 42
    })
    .await;
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if repo::channel_places_for_chat(&fixture.db, chat_uuid)
                .await
                .unwrap()
                .is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the topic place must be removed after deletion");
    let deletes = fake.call_count("deleteForumTopic");

    panel_patch(&fixture, "alice", &chat_id, json!({"archived": false})).await;
    panel_patch(&fixture, "alice", &chat_id, json!({"archived": true})).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(fake.call_count("deleteForumTopic"), deletes);
}

#[sqlx::test(migrations = false)]
async fn shared_viewer_archive_does_not_delete_the_telegram_topic(pool: sqlx::PgPool) {
    let fake = FakeBot::start().await;
    let base = fake.base.clone();
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.telegram_api_base = base;
    })
    .await;
    fixture.set_telegram_token("test-token").await;
    person(&fixture, "alice", "alice_tg").await;
    let bob = person(&fixture, "bob", "bob_tg").await;
    fixture.enable("titles").await;
    let bot = TelegramBot::new(
        fixture.state.clone(),
        TelegramApi::new(&fake.base, "test-token"),
    );

    let mut created = private_message(40, 700, "alice_tg", "");
    created.as_object_mut().unwrap().remove("text");
    created["message_thread_id"] = json!(42);
    created["forum_topic_created"] = json!({"name": "Initial topic"});
    bot.handle_update(update_json(created)).await;
    let mut topic = private_message(41, 700, "alice_tg", "topic hello");
    topic["message_thread_id"] = json!(42);
    topic["is_topic_message"] = json!(true);
    bot.handle_update(update_json(topic)).await;

    let chats = panel_chats(&fixture, "alice").await;
    assert_eq!(chats.len(), 1);
    let chat_id = chats[0]["chatId"].as_str().unwrap().to_owned();
    let chat_uuid = uuid::Uuid::parse_str(&chat_id).unwrap();
    assert_eq!(
        repo::channel_places_for_chat(&fixture.db, chat_uuid)
            .await
            .unwrap()
            .len(),
        1
    );

    let grant = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/access/chat/{chat_id}/grants"))
        .header("Remote-User", "alice")
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(
            json!({
                "subjectKind": "user",
                "subjectId": bob.to_string(),
                "role": "viewer",
            })
            .to_string(),
        ))
        .unwrap();
    assert_eq!(
        call(fixture.state.clone(), grant).await.status(),
        StatusCode::OK
    );

    // Bob archives the shared chat in his own sidebar; the owner's Telegram topic stays.
    let (status, archived) =
        panel_patch(&fixture, "bob", &chat_id, json!({"archived": true})).await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    assert_eq!(archived["archived"], true);
    assert_eq!(archived["sharedWithMe"], true);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(fake.call_count("deleteForumTopic"), 0);
    assert_eq!(
        repo::channel_places_for_chat(&fixture.db, chat_uuid)
            .await
            .unwrap()
            .len(),
        1
    );

    // The owner's own archive still removes the topic.
    let (status, archived) =
        panel_patch(&fixture, "alice", &chat_id, json!({"archived": true})).await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    wait_for_count(&fake, "deleteForumTopic", 1).await;
}

#[sqlx::test(migrations = false)]
async fn telegram_topic_failures_do_not_break_panel_changes(pool: sqlx::PgPool) {
    let fake = FakeBot::start().await;
    fake.fail("editForumTopic");
    fake.fail("deleteForumTopic");
    let base = fake.base.clone();
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.telegram_api_base = base;
    })
    .await;
    fixture.set_telegram_token("test-token").await;
    person(&fixture, "alice", "alice_tg").await;
    let bot = TelegramBot::new(
        fixture.state.clone(),
        TelegramApi::new(&fake.base, "test-token"),
    );
    let mut topic = private_message(41, 700, "alice_tg", "topic hello");
    topic["message_thread_id"] = json!(42);
    topic["is_topic_message"] = json!(true);
    bot.handle_update(update_json(topic)).await;
    assert!(
        !fake.has_text("Continuing the conversation"),
        "a new topic must not claim it continues a panel conversation"
    );
    let chats = panel_chats(&fixture, "alice").await;
    let chat_id = chats[0]["chatId"].as_str().unwrap().to_owned();
    let chat_uuid = uuid::Uuid::parse_str(&chat_id).unwrap();

    let (status, renamed) =
        panel_patch(&fixture, "alice", &chat_id, json!({"title": "Garden"})).await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["title"], "Garden");
    wait_for_count(&fake, "editForumTopic", 1).await;
    let places = repo::channel_places_for_chat(&fixture.db, chat_uuid)
        .await
        .unwrap();
    assert_eq!(places.len(), 1);
    assert!(places[0].metadata.get("topic_title").is_none());

    let (status, archived) =
        panel_patch(&fixture, "alice", &chat_id, json!({"archived": true})).await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    assert_eq!(archived["archived"], true);
    wait_for_count(&fake, "deleteForumTopic", 1).await;
    let places = repo::channel_places_for_chat(&fixture.db, chat_uuid)
        .await
        .unwrap();
    assert_eq!(places.len(), 1, "a failed delete keeps the place mapping");
}

#[sqlx::test(migrations = false)]
async fn poll_stops_on_auth_failure(pool: sqlx::PgPool) {
    let fake = FakeBot::start().await;
    let base = fake.base.clone();
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.telegram_api_base = base;
    })
    .await;
    fixture.set_telegram_token("test-token").await;
    fake.fail_with("getUpdates", 401, None);
    fixture
        .state
        .telegram
        .run(fixture.state.clone(), "test-token".to_owned(), None)
        .await;
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(error) = fixture.state.telegram.status().await.error {
                assert!(error.contains("getUpdates failed"), "{error}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the bot did not stop after 401");
    assert!(fake.call_count("getUpdates") >= 1);
}

#[sqlx::test(migrations = false)]
async fn shutdown_interrupts_retry_after_sleep(pool: sqlx::PgPool) {
    let fake = FakeBot::start().await;
    let base = fake.base.clone();
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.telegram_api_base = base;
    })
    .await;
    fixture.set_telegram_token("test-token").await;
    fake.fail_with("getUpdates", 429, Some(30));
    fixture
        .state
        .telegram
        .run(fixture.state.clone(), "test-token".to_owned(), None)
        .await;
    wait_for_count(&fake, "getUpdates", 1).await;
    // Let the 429 response arrive and the bot enter the 30-second retry sleep.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(fake.call_count("getUpdates"), 1);
    tokio::time::timeout(Duration::from_secs(2), fixture.state.telegram.stop())
        .await
        .expect("shutdown did not interrupt the retry sleep");
}

#[sqlx::test(migrations = false)]
async fn group_messages_are_ignored(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    person(&fixture, "alice", "alice_tg").await;
    let fake = FakeBot::start().await;
    let bot = TelegramBot::new(
        fixture.state.clone(),
        TelegramApi::new(&fake.base, "test-token"),
    );

    bot.handle_update(update_json(json!({
        "message_id": 50,
        "chat": {"id": -100900, "type": "group"},
        "from": {"id": 700, "username": "alice_tg"},
        "text": "hello group"
    })))
    .await;

    assert!(fixture.prompts().is_empty());
    assert!(panel_chats(&fixture, "alice").await.is_empty());
    assert!(fake.messages().is_empty());
}

#[sqlx::test(migrations = false)]
async fn openai_title_fills_an_empty_chat_and_renames_the_topic(pool: sqlx::PgPool) {
    let fake = FakeBot::start().await;
    let base = fake.base.clone();
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.telegram_api_base = base;
    })
    .await;
    fixture.set_telegram_token("test-token").await;
    let alice_id = person(&fixture, "alice", "alice_tg").await;
    let chat = repo::create_chat(&fixture.db, alice_id, "conv-openai", "sess", None)
        .await
        .unwrap();
    repo::create_chat_item(&fixture.db, &chat).await.unwrap();
    repo::create_channel_place(
        &fixture.db,
        "telegram",
        "900",
        "42",
        "700",
        chat.id,
        json!({"topic_title": "Old topic"}),
    )
    .await
    .unwrap();

    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-icarus-user-id", "alice")
        .header("x-icarus-conversation-id", "conv-openai")
        .body(axum::body::Body::from(
            json!({
                "messages": [{"role": "user", "content": "openai title"}],
                "stream": false
            })
            .to_string(),
        ))
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let updated = repo::find_chat(&fixture.db, chat.id)
        .await
        .unwrap()
        .unwrap();
    let title = updated.title.unwrap_or_default();
    assert!(!title.is_empty());
    wait_for_call(&fake, "editForumTopic", |call| {
        call.body["name"] == title.as_str() && call.body["message_thread_id"] == 42
    })
    .await;
    wait_for_place_title(&fixture.db, chat.id, &title).await;
}

#[sqlx::test(migrations = false)]
async fn telegram_commands_use_the_shared_executor(pool: sqlx::PgPool) {
    let fake = FakeBot::start().await;
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.telegram_api_base = fake.base.clone();
    })
    .await;
    person(&fixture, "alice", "alice_tg").await;
    let bot = TelegramBot::new(
        fixture.state.clone(),
        TelegramApi::new(&fake.base, "test-token"),
    );

    bot.handle_update(update_json(private_message(1, 700, "alice_tg", "hello")))
        .await;
    assert_eq!(fixture.prompts().len(), 1);

    bot.handle_update(update_json(private_message(2, 700, "alice_tg", "/compact")))
        .await;
    assert!(fake.has_text("40 → 12 tokens"));

    bot.handle_update(update_json(private_message(3, 700, "alice_tg", "/clear")))
        .await;
    assert!(fake.has_text("clean context"));
    let chats = panel_chats(&fixture, "alice").await;
    let id = chats[0]["chatId"].as_str().unwrap().to_owned();
    let detail = panel_detail(&fixture, "alice", &id).await;
    assert!(
        detail["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "divider")
    );

    bot.handle_update(update_json(private_message(4, 700, "alice_tg", "/stats")))
        .await;
    assert!(fake.has_text("Tokens: 21"));

    bot.handle_update(update_json(private_message(5, 700, "alice_tg", "/nope")))
        .await;
    assert!(fake.has_text("I do not know that command."));
    bot.handle_update(update_json(private_message(5, 700, "alice_tg", "/archive")))
        .await;
    assert!(fake.has_text("Archived. The conversation is kept in Archived."));
    assert_eq!(
        fixture.prompts().len(),
        1,
        "commands must not reach pi as messages"
    );
}

#[sqlx::test(migrations = false)]
async fn archiving_a_telegram_topic_replies_before_deleting_it(pool: sqlx::PgPool) {
    let fake = FakeBot::start().await;
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.telegram_api_base = fake.base.clone();
    })
    .await;
    fixture.set_telegram_token("test-token").await;
    person(&fixture, "alice", "alice_tg").await;
    let bot = TelegramBot::new(
        fixture.state.clone(),
        TelegramApi::new(&fake.base, "test-token"),
    );

    let mut hello = private_message(1, 700, "alice_tg", "hello topic");
    hello["message_thread_id"] = json!(42);
    hello["is_topic_message"] = json!(true);
    bot.handle_update(update_json(hello)).await;
    let mut archive = private_message(2, 700, "alice_tg", "/archive");
    archive["message_thread_id"] = json!(42);
    archive["is_topic_message"] = json!(true);
    bot.handle_update(update_json(archive)).await;

    wait_for_call(&fake, "deleteForumTopic", |call| {
        call.body["message_thread_id"] == 42
    })
    .await;
    let calls = fake.calls();
    let reply = calls
        .iter()
        .position(|call| {
            call.method == "sendMessage"
                && call.body["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("Archived"))
        })
        .expect("the archive answer was sent");
    let delete = calls
        .iter()
        .position(|call| call.method == "deleteForumTopic")
        .expect("the topic was deleted");
    assert!(
        reply < delete,
        "the confirmation must be sent before the topic is deleted"
    );
}

async fn service_settings(
    fixture: &Fixture,
    method: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri("/api/settings/service")
        .header("Remote-User", "local");
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            axum::body::Body::from(value.to_string())
        }
        None => axum::body::Body::empty(),
    };
    let response = call(fixture.state.clone(), builder.body(body).unwrap()).await;
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[sqlx::test(migrations = false)]
async fn service_settings_saves_validates_and_clears_the_bot_token(pool: sqlx::PgPool) {
    let fake = FakeBot::start().await;
    let base = fake.base.clone();
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.telegram_api_base = base;
    })
    .await;

    let (status, value) = service_settings(&fixture, "GET", None).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["telegram"]["configured"], false);
    assert!(value["telegram"]["tokenHint"].is_null());

    let (status, value) = service_settings(
        &fixture,
        "PATCH",
        Some(json!({"telegramToken": "  test-token  "})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["telegram"]["configured"], true);
    assert_eq!(value["telegram"]["tokenHint"], "oken");
    assert_eq!(value["telegram"]["botId"], 1);
    assert_eq!(value["telegram"]["botUsername"], "test_bot");
    assert!(!value.to_string().contains("test-token"));
    wait_for_call(&fake, "getUpdates", |_| true).await;

    // The token lives in the vault, not in service_setting.
    let hints = fixture
        .state
        .keys
        .hints(Feature::Telegram, Owner::System)
        .await
        .unwrap();
    assert_eq!(hints.get("bot").map(String::as_str), Some("oken"));

    // A refused token is not stored and leaves the working bot in place.
    fake.fail_with("getMe", 401, None);
    let (status, value) = service_settings(
        &fixture,
        "PATCH",
        Some(json!({"telegramToken": "other-token"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Telegram refused the token"),
        "{value}"
    );
    // A Telegram outage is not a bad token: it answers 502 and keeps the old token too.
    fake.fail("getMe");
    let (status, value) = service_settings(
        &fixture,
        "PATCH",
        Some(json!({"telegramToken": "other-token"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{value}");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Could not check the token"),
        "{value}"
    );
    let (status, value) = service_settings(&fixture, "GET", None).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["telegram"]["configured"], true);
    assert_eq!(value["telegram"]["tokenHint"], "oken");
    assert_eq!(value["telegram"]["botUsername"], "test_bot");

    let (status, value) =
        service_settings(&fixture, "PATCH", Some(json!({"clearTelegramToken": true}))).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["telegram"]["configured"], false);
    assert!(value["telegram"]["tokenHint"].is_null());
    assert!(value["telegram"]["botUsername"].is_null());
    let hints = fixture
        .state
        .keys
        .hints(Feature::Telegram, Owner::System)
        .await
        .unwrap();
    assert!(hints.is_empty());

    // Polling stopped with the token: no further getUpdates calls arrive.
    let stopped_at = fake.call_count("getUpdates");
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(fake.call_count("getUpdates"), stopped_at);
}

#[sqlx::test(migrations = false)]
async fn saved_token_starts_the_bot_at_boot(pool: sqlx::PgPool) {
    let fake = FakeBot::start().await;
    let base = fake.base.clone();
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.telegram_api_base = base;
    })
    .await;
    fixture.set_telegram_token("test-token").await;

    icarus::telegram::start_saved(fixture.state.clone()).await;
    wait_for_call(&fake, "getUpdates", |_| true).await;
    let (status, value) = service_settings(&fixture, "GET", None).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["telegram"]["configured"], true);
    assert_eq!(value["telegram"]["botId"], 1);
    assert_eq!(value["telegram"]["botUsername"], "test_bot");
    fixture.state.telegram.stop().await;
}

#[sqlx::test(migrations = false)]
async fn incoming_message_saves_the_telegram_chat_id(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice_id = person(&fixture, "alice", "alice_tg").await;
    let fake = FakeBot::start().await;
    let bot = TelegramBot::new(
        fixture.state.clone(),
        TelegramApi::new(&fake.base, "test-token"),
    );

    bot.handle_update(update_json(private_message(
        50,
        700,
        "alice_tg",
        "remember my chat",
    )))
    .await;

    let saved = repo::find_user(&fixture.db, alice_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.telegram_chat_id, Some(900));

    // Saving the same username keeps the link; switching to another account clears it until
    // the new Telegram account messages the bot.
    let same = repo::update_user_profile(&fixture.db, alice_id, Some(Some("alice_tg")), Some("en"))
        .await
        .unwrap();
    assert_eq!(same.telegram_chat_id, Some(900));
    let changed =
        repo::update_user_profile(&fixture.db, alice_id, Some(Some("alice_other")), Some("en"))
            .await
            .unwrap();
    assert_eq!(changed.telegram_chat_id, None);

    // A group update never reaches identify and cannot set or overwrite the private chat id.
    repo::update_user_profile(&fixture.db, alice_id, Some(Some("alice_tg")), Some("en"))
        .await
        .unwrap();
    let mut group_message = private_message(51, 701, "alice_tg", "from a group");
    group_message["chat"] = json!({"id": -100123, "type": "group"});
    bot.handle_update(update_json(group_message)).await;
    let still_unset = repo::find_user(&fixture.db, alice_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(still_unset.telegram_chat_id, None);

    // Capturing with a username that no longer matches the profile is refused, so a stale
    // incoming message cannot attach the previous account's chat id.
    let captured = repo::capture_user_telegram_chat_id(&fixture.db, alice_id, 123, "alice_other")
        .await
        .unwrap();
    assert!(captured.is_none());
    let still_unset = repo::find_user(&fixture.db, alice_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(still_unset.telegram_chat_id, None);
}

#[sqlx::test(migrations = false)]
async fn direct_messages_respect_groups_access_and_telegram_link(pool: sqlx::PgPool) {
    let fake = FakeBot::start().await;
    let base = fake.base.clone();
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.telegram_api_base = base;
    })
    .await;
    fixture.set_telegram_token("test-token").await;
    fixture.enable("messaging").await;

    let alice = repo::find_or_create_user(&fixture.db, "alice", "Alice")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, alice.id, "user")
        .await
        .unwrap();
    repo::update_user_profile(&fixture.db, alice.id, Some(Some("alice_tg")), Some("en"))
        .await
        .unwrap();
    let alice = repo::set_user_telegram_chat_id(&fixture.db, alice.id, 444)
        .await
        .unwrap();

    let vitya = repo::find_or_create_user(&fixture.db, "vitya", "Vitya")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, vitya.id, "user")
        .await
        .unwrap();
    repo::set_user_telegram_chat_id(&fixture.db, vitya.id, 555)
        .await
        .unwrap();

    let outsider = repo::find_or_create_user(&fixture.db, "outsider", "Outsider")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, outsider.id, "user")
        .await
        .unwrap();
    repo::set_user_telegram_chat_id(&fixture.db, outsider.id, 666)
        .await
        .unwrap();

    let boris = repo::find_or_create_user(&fixture.db, "boris", "Boris")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, boris.id, "user")
        .await
        .unwrap();
    repo::update_user_profile(&fixture.db, boris.id, Some(Some("boris_tg")), Some("en"))
        .await
        .unwrap();

    let guest = repo::find_or_create_user(&fixture.db, "guest", "Guest")
        .await
        .unwrap();
    repo::update_user_profile(&fixture.db, guest.id, Some(Some("guest_tg")), Some("en"))
        .await
        .unwrap();
    repo::set_user_telegram_chat_id(&fixture.db, guest.id, 777)
        .await
        .unwrap();

    let group = repo::create_group(&fixture.db, "Team").await.unwrap();
    for member in [alice.id, vitya.id, boris.id, guest.id] {
        repo::add_group_member(&fixture.db, group.id, member)
            .await
            .unwrap();
    }

    let caller = icarus::plugin_engine::caller(&alice);
    let args = json!({"recipient": "Vitya", "text": "hello Vitya"});
    let out = fixture
        .state
        .plugins
        .call_tool(
            "send_telegram_message",
            args,
            Some(caller.clone()),
            icarus_plugin_api::Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.contains("Vitya"));
    let sent = fake
        .calls()
        .into_iter()
        .find(|call| call.method == "sendMessage")
        .expect("a Telegram sendMessage call");
    assert_eq!(sent.body["chat_id"], json!(555));
    assert_eq!(sent.body["text"], json!("hello Vitya"));

    // Sending to oneself works and uses the saved private chat id.
    let out = fixture
        .state
        .plugins
        .call_tool(
            "send_telegram_message",
            json!({"recipient": "me", "text": "note to self"}),
            Some(caller.clone()),
            icarus_plugin_api::Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.text);
    assert!(fake.calls().iter().any(|call| call.method == "sendMessage"
        && call.body["chat_id"] == json!(444)
        && call.body["text"] == json!("note to self")));

    // A shared person who has not started the bot is refused with a clear reason.
    let out = fixture
        .state
        .plugins
        .call_tool(
            "send_telegram_message",
            json!({"recipient": "Boris", "text": "report is ready"}),
            Some(caller.clone()),
            icarus_plugin_api::Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(out.text.contains("Boris"));
    assert!(out.text.contains("Telegram"), "{}", out.text);

    // Someone outside every shared group is not offered as a recipient.
    let out = fixture
        .state
        .plugins
        .call_tool(
            "send_telegram_message",
            json!({"recipient": "Outsider", "text": "should not send"}),
            Some(caller.clone()),
            icarus_plugin_api::Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(out.text.contains("No reachable person"), "{}", out.text);

    // Even a direct engine call enforces the shared-group rule and target access.
    let engine = fixture.state.plugins.engine();
    let error = engine
        .send_delivery(Some(alice.id), outsider.id, "not allowed", &[])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("share a group"), "{error}");
    let error = engine
        .send_delivery(Some(alice.id), guest.id, "not allowed", &[])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no access"), "{error}");
    let error = engine
        .send_delivery(Some(guest.id), guest.id, "not allowed", &[])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("access level"), "{error}");
    let error = engine
        .send_delivery(None, vitya.id, "not allowed", &[])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("only a person"), "{error}");
    let error = engine.delivery_recipients(None).await.unwrap_err();
    assert!(error.to_string().contains("only a person"), "{error}");

    // A private conversation refuses the write tool server-side and calls no Telegram API.
    let private_chat = icarus_plugin_api::ChatRef {
        id: uuid::Uuid::new_v4(),
        owner_id: alice.id,
        title: Some("Private".to_owned()),
        private: true,
    };
    let out = fixture
        .state
        .plugins
        .call_tool(
            "send_telegram_message",
            json!({"recipient": "Vitya", "text": "not here"}),
            Some(caller.clone()),
            icarus_plugin_api::Access::User,
            Some(private_chat),
        )
        .await
        .unwrap();
    assert!(out.is_error, "{}", out.text);
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| call.method == "sendMessage")
            .count(),
        2,
        "refused sends must not call Telegram"
    );

    // A Telegram API failure comes back as a tool error the model can relay.
    fake.fail("sendMessage");
    let out = fixture
        .state
        .plugins
        .call_tool(
            "send_telegram_message",
            json!({"recipient": "Vitya", "text": "will fail"}),
            Some(caller),
            icarus_plugin_api::Access::User,
            None,
        )
        .await
        .unwrap();
    assert!(out.is_error, "{}", out.text);
    assert!(out.text.contains("Could not send"), "{}", out.text);
}

#[sqlx::test(migrations = false)]
async fn direct_messages_send_files_with_access_checks_and_limits(pool: sqlx::PgPool) {
    let fake = FakeBot::start().await;
    let base = fake.base.clone();
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.telegram_api_base = base;
    })
    .await;
    fixture.set_telegram_token("test-token").await;
    fixture.enable("messaging").await;

    let alice = repo::find_or_create_user(&fixture.db, "alice", "Alice")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, alice.id, "user")
        .await
        .unwrap();
    let alice = repo::set_user_telegram_chat_id(&fixture.db, alice.id, 444)
        .await
        .unwrap();
    let vitya = repo::find_or_create_user(&fixture.db, "vitya", "Vitya")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, vitya.id, "user")
        .await
        .unwrap();
    repo::set_user_telegram_chat_id(&fixture.db, vitya.id, 555)
        .await
        .unwrap();
    let group = repo::create_group(&fixture.db, "Team").await.unwrap();
    repo::add_group_member(&fixture.db, group.id, alice.id)
        .await
        .unwrap();
    repo::add_group_member(&fixture.db, group.id, vitya.id)
        .await
        .unwrap();

    let workspace = fixture.user_workspace(alice.id);
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("report.txt"), b"quarterly report").unwrap();
    std::fs::write(workspace.join("notes.txt"), b"meeting notes").unwrap();
    std::fs::write(workspace.join("chart.png"), b"png-bytes").unwrap();
    std::fs::write(workspace.join("empty.txt"), b"").unwrap();
    let big = std::fs::File::create(workspace.join("big.bin")).unwrap();
    big.set_len(50 * 1024 * 1024 + 1).unwrap();

    let caller = icarus::plugin_engine::caller(&alice);
    let send = |args: Value| {
        let state = fixture.state.clone();
        let caller = caller.clone();
        async move {
            state
                .plugins
                .call_tool(
                    "send_telegram_message",
                    args,
                    Some(caller),
                    icarus_plugin_api::Access::User,
                    None,
                )
                .await
                .unwrap()
        }
    };

    // Text plus a document and a photo: captions are escaped plain text, local paths never
    // appear in the message text.
    let out = send(json!({
        "recipient": "Vitya",
        "text": "Here it is",
        "files": [
            {"path": "/workspace/report.txt", "caption": "<Q3 & final>"},
            {"path": "/workspace/chart.png", "caption": "<chart>"}
        ]
    }))
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        out.text.contains("Sent the message and 2 files"),
        "{}",
        out.text
    );
    assert!(out.text.contains("/workspace/report.txt"), "{}", out.text);
    let calls = fake.calls();
    let text_message = calls
        .iter()
        .find(|call| call.method == "sendMessage")
        .expect("a text message");
    assert_eq!(text_message.body["chat_id"], json!(555));
    assert_eq!(text_message.body["text"], json!("Here it is"));
    assert!(
        !text_message.body["text"]
            .as_str()
            .unwrap()
            .contains("/workspace/")
    );
    let document = calls
        .iter()
        .find(|call| call.method == "sendDocument")
        .expect("a document upload");
    let form = &document.body["multipart"];
    assert_eq!(form["fields"]["chat_id"], json!("555"));
    assert_eq!(form["fields"]["caption"], json!("&lt;Q3 &amp; final&gt;"));
    assert_eq!(form["files"][0]["field"], json!("document"));
    assert_eq!(form["files"][0]["filename"], json!("report.txt"));
    assert_eq!(form["files"][0]["content"], json!("quarterly report"));
    let photo = calls
        .iter()
        .find(|call| call.method == "sendPhoto")
        .expect("a photo upload");
    let form = &photo.body["multipart"];
    assert_eq!(form["fields"]["chat_id"], json!("555"));
    assert_eq!(form["fields"]["caption"], json!("&lt;chart&gt;"));
    assert_eq!(form["files"][0]["field"], json!("photo"));
    assert_eq!(form["files"][0]["filename"], json!("chart.png"));
    assert_eq!(form["files"][0]["content"], json!("png-bytes"));

    // Files can be sent to oneself.
    let out = send(json!({
        "recipient": "me",
        "files": [{"path": "/workspace/report.txt"}]
    }))
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.contains("Sent 1 file"), "{}", out.text);
    let self_document = fake
        .calls()
        .into_iter()
        .rfind(|call| call.method == "sendDocument")
        .unwrap();
    assert_eq!(
        self_document.body["multipart"]["fields"]["chat_id"],
        json!("444")
    );

    // Missing, outside-workspace, empty and oversized files are refused before any upload.
    let uploads_before = fake.call_count("sendDocument") + fake.call_count("sendPhoto");
    for (args, needle) in [
        (
            json!({"recipient": "Vitya", "files": [{"path": "/workspace/missing.epub"}]}),
            "was not found or is unavailable",
        ),
        (
            json!({"recipient": "Vitya", "files": [{"path": "/etc/passwd"}]}),
            "was not found or is unavailable",
        ),
        (
            json!({"recipient": "Vitya", "files": [{"path": "/workspace/../secret.txt"}]}),
            "was not found or is unavailable",
        ),
        (
            json!({"recipient": "Vitya", "files": [{"path": "/workspace/empty.txt"}]}),
            "is empty",
        ),
        (
            json!({"recipient": "Vitya", "files": [{"path": "/workspace/big.bin"}]}),
            "larger than 50 MB",
        ),
        (json!({"recipient": "Vitya"}), "Nothing to send"),
    ] {
        let out = send(args).await;
        assert!(out.is_error, "{}", out.text);
        if !needle.is_empty() {
            assert!(out.text.contains(needle), "{}", out.text);
        }
    }
    assert_eq!(
        fake.call_count("sendDocument") + fake.call_count("sendPhoto"),
        uploads_before,
        "refused sends must not upload anything"
    );

    // All files are validated before any text is sent: a later missing file stops the whole call.
    let messages_before = fake.call_count("sendMessage");
    let out = send(json!({
        "recipient": "Vitya",
        "text": "must not be sent",
        "files": [
            {"path": "/workspace/report.txt"},
            {"path": "/workspace/missing.epub"}
        ]
    }))
    .await;
    assert!(out.is_error, "{}", out.text);
    assert!(out.text.contains("/workspace/missing.epub"), "{}", out.text);
    assert_eq!(fake.call_count("sendMessage"), messages_before);
    assert_eq!(
        fake.call_count("sendDocument") + fake.call_count("sendPhoto"),
        uploads_before,
        "pre-validation failure must not upload anything"
    );

    // Three 40 MB files exceed the 100 MB total cap and are rejected before anything is sent.
    for name in ["total1.bin", "total2.bin", "total3.bin"] {
        let file = std::fs::File::create(workspace.join(name)).unwrap();
        file.set_len(40 * 1024 * 1024).unwrap();
    }
    let messages_before = fake.call_count("sendMessage");
    let out = send(json!({
        "recipient": "Vitya",
        "text": "too big in total",
        "files": [
            {"path": "/workspace/total1.bin"},
            {"path": "/workspace/total2.bin"},
            {"path": "/workspace/total3.bin"}
        ]
    }))
    .await;
    assert!(out.is_error, "{}", out.text);
    assert!(
        out.text.contains("together are larger than 100 MB"),
        "{}",
        out.text
    );
    assert_eq!(fake.call_count("sendMessage"), messages_before);
    assert_eq!(
        fake.call_count("sendDocument") + fake.call_count("sendPhoto"),
        uploads_before,
        "total-limit failure must not upload anything"
    );

    // At most ten files per call, and the direct engine call enforces the same limit.
    let too_many: Vec<_> = (0..11)
        .map(|_| icarus_plugin_api::DeliveryFile {
            path: "/workspace/report.txt".to_owned(),
            caption: None,
        })
        .collect();
    let error = fixture
        .state
        .plugins
        .engine()
        .send_delivery(Some(alice.id), vitya.id, "", &too_many)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("at most 10 files"), "{error}");

    // Partial upload failure: the text and the other file are sent, and the tool reports both
    // sides without pretending nothing happened.
    let docs_before = fake.call_count("sendDocument");
    fake.fail_on_call("sendDocument", docs_before + 1);
    let out = send(json!({
        "recipient": "Vitya",
        "text": "Partial delivery",
        "files": [
            {"path": "/workspace/report.txt"},
            {"path": "/workspace/notes.txt"}
        ]
    }))
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        out.text.contains("Sent the message and 1 file"),
        "{}",
        out.text
    );
    assert!(out.text.contains("could not send"), "{}", out.text);
    assert!(out.text.contains("/workspace/report.txt"), "{}", out.text);
    assert_eq!(fake.call_count("sendDocument"), docs_before + 2);

    // A long text split into chunks where the second chunk fails reports a partial send.
    let messages_before = fake.call_count("sendMessage");
    fake.fail_on_call("sendMessage", messages_before + 2);
    let out = send(json!({
        "recipient": "Vitya",
        "text": "a".repeat(5000)
    }))
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.contains("part of the message"), "{}", out.text);
    assert!(out.text.contains("could not send"), "{}", out.text);
    assert_eq!(fake.call_count("sendMessage"), messages_before + 2);

    // A failed text send does not upload any of the files.
    let uploads_before = fake.call_count("sendDocument") + fake.call_count("sendPhoto");
    fake.fail_once("sendMessage");
    let out = send(json!({
        "recipient": "Vitya",
        "text": "This message fails",
        "files": [{"path": "/workspace/report.txt"}]
    }))
    .await;
    assert!(out.is_error, "{}", out.text);
    assert!(out.text.contains("Could not send"), "{}", out.text);
    assert_eq!(
        fake.call_count("sendDocument") + fake.call_count("sendPhoto"),
        uploads_before,
        "a failed text send must not upload files"
    );

    // Every file failing leaves nothing sent, so the tool returns an error.
    let docs_before = fake.call_count("sendDocument");
    fake.fail_once("sendDocument");
    let out = send(json!({
        "recipient": "Vitya",
        "files": [{"path": "/workspace/report.txt"}]
    }))
    .await;
    assert!(out.is_error, "{}", out.text);
    assert!(out.text.contains("Could not send files"), "{}", out.text);
    assert!(out.text.contains("/workspace/report.txt"), "{}", out.text);
    assert_eq!(fake.call_count("sendDocument"), docs_before + 1);
}

#[sqlx::test(migrations = false)]
async fn direct_message_needs_a_configured_bot(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice = repo::find_or_create_user(&fixture.db, "alice", "Alice")
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, alice.id, "user")
        .await
        .unwrap();
    repo::set_user_telegram_chat_id(&fixture.db, alice.id, 444)
        .await
        .unwrap();
    let error = fixture
        .state
        .plugins
        .engine()
        .send_delivery(Some(alice.id), alice.id, "hello", &[])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not configured"), "{error}");
}
