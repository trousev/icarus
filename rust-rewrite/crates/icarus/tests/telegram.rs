//! Telegram channel end to end: a fake Bot API, the real bot and the fake pi engine.

mod common;

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicI64, Ordering},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{Request, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::any,
};
use http_body_util::BodyExt;
use icarus::{
    http::{AppState, router},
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
    let body: Value =
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"raw": bytes.len()}));
    state.calls.lock().unwrap().push(FakeCall {
        method: method.clone(),
        body: body.clone(),
    });
    match method.as_str() {
        "getMe" => {
            Json(json!({"ok": true, "result": {"id": 1, "username": "test_bot"}})).into_response()
        }
        "setMyCommands" | "editMessageText" | "sendChatAction" | "editForumTopic" => {
            Json(json!({"ok": true, "result": true})).into_response()
        }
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
    serde_json::from_slice::<Vec<Value>>(&bytes).unwrap()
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
