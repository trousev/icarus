//! Voice input endpoint: access, audio parsing and the transcription role.

mod common;

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use http_body_util::BodyExt;
use icarus::{
    http::{AppState, router},
    repo,
    transcription_api::MAX_AUDIO_BYTES,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

use common::Fixture;

#[derive(Clone)]
struct FakeVoiceState {
    bodies: Arc<Mutex<Vec<Vec<u8>>>>,
    text: Arc<Mutex<String>>,
    fail: Arc<AtomicBool>,
}

struct FakeVoice {
    base: String,
    state: FakeVoiceState,
}

impl FakeVoice {
    async fn start() -> Self {
        let state = FakeVoiceState {
            bodies: Arc::new(Mutex::new(Vec::new())),
            text: Arc::new(Mutex::new("hello from the panel".to_owned())),
            fail: Arc::new(AtomicBool::new(false)),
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

    fn bodies(&self) -> Vec<Vec<u8>> {
        self.state.bodies.lock().unwrap().clone()
    }

    fn respond(&self, text: &str) {
        *self.state.text.lock().unwrap() = text.to_owned();
    }

    fn fail(&self) {
        self.state.fail.store(true, Ordering::Relaxed);
    }
}

async fn fake_handler(State(state): State<FakeVoiceState>, bytes: Bytes) -> Response {
    state.bodies.lock().unwrap().push(bytes.to_vec());
    if state.fail.load(Ordering::Relaxed) {
        return (StatusCode::INTERNAL_SERVER_ERROR, "provider broke").into_response();
    }
    let text = state.text.lock().unwrap().clone();
    Json(json!({"text": text})).into_response()
}

async fn call(state: AppState, request: Request<axum::body::Body>) -> Response {
    router(state).oneshot(request).await.unwrap()
}

async fn set_role(fixture: &Fixture, external_id: &str, role: &str) {
    let user = repo::find_or_create_user(&fixture.db, external_id, external_id)
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, user.id, role)
        .await
        .unwrap();
}

fn multipart_request(login: &str, mime: &str, bytes: &[u8]) -> Request<axum::body::Body> {
    let boundary = "icarus-voice-boundary";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"audio\"; filename=\"voice.webm\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    Request::builder()
        .method(Method::POST)
        .uri("/api/transcribe")
        .header("Remote-User", login)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(axum::body::Body::from(body))
        .unwrap()
}

async fn body_json(response: Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

#[sqlx::test(migrations = false)]
async fn a_guest_cannot_transcribe(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    set_role(&fixture, "guest", "guest").await;
    let request = multipart_request("guest", "audio/webm", b"fake-audio");
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn a_member_transcribes_multipart_audio(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    set_role(&fixture, "alice", "user").await;
    let fake = FakeVoice::start().await;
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

    let request = multipart_request("alice", "audio/webm", b"fake-audio-bytes");
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(body["text"], "hello from the panel");

    let bodies = fake.bodies();
    assert_eq!(bodies.len(), 1);
    let sent = &bodies[0];
    assert!(
        sent.windows(b"fake-audio-bytes".len())
            .any(|window| window == b"fake-audio-bytes"),
        "the provider receives the recording bytes"
    );
    assert!(
        sent.windows(b"voice.webm".len())
            .any(|window| window == b"voice.webm"),
        "the provider receives a matching filename"
    );
}

#[sqlx::test(migrations = false)]
async fn a_member_can_send_raw_audio(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    set_role(&fixture, "alice", "user").await;
    let fake = FakeVoice::start().await;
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

    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/transcribe")
        .header("Remote-User", "alice")
        .header(header::CONTENT_TYPE, "audio/ogg;codecs=opus")
        .body(axum::body::Body::from(&b"fake-ogg-bytes"[..]))
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(body["text"], "hello from the panel");
    let bodies = fake.bodies();
    assert_eq!(bodies.len(), 1);
    assert!(
        bodies[0]
            .windows(b"voice.ogg".len())
            .any(|window| window == b"voice.ogg")
    );
}

#[sqlx::test(migrations = false)]
async fn the_endpoint_reports_a_missing_transcription_role(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    set_role(&fixture, "alice", "user").await;
    let request = multipart_request("alice", "audio/webm", b"fake-audio");
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
    let body = body_json(response).await;
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("transcription model role")
    );
}

#[sqlx::test(migrations = false)]
async fn the_endpoint_rejects_bad_input(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    set_role(&fixture, "alice", "user").await;

    let not_audio = multipart_request("alice", "text/plain", b"hello");
    let response = call(fixture.state.clone(), not_audio).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let empty = multipart_request("alice", "audio/webm", b"");
    let response = call(fixture.state.clone(), empty).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let raw_not_audio = Request::builder()
        .method(Method::POST)
        .uri("/api/transcribe")
        .header("Remote-User", "alice")
        .header(header::CONTENT_TYPE, "image/png")
        .body(axum::body::Body::from(&b"png"[..]))
        .unwrap();
    let response = call(fixture.state.clone(), raw_not_audio).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = false)]
async fn an_oversized_recording_is_rejected(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    set_role(&fixture, "alice", "user").await;
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/transcribe")
        .header("Remote-User", "alice")
        .header(header::CONTENT_TYPE, "audio/webm")
        .header(header::CONTENT_LENGTH, (MAX_AUDIO_BYTES + 1).to_string())
        .body(axum::body::Body::empty())
        .unwrap();
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[sqlx::test(migrations = false)]
async fn an_empty_transcript_is_returned_as_empty_text(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    set_role(&fixture, "alice", "user").await;
    let fake = FakeVoice::start().await;
    fake.respond("   ");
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

    let request = multipart_request("alice", "audio/webm", b"silence");
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(body["text"], "");
}

#[sqlx::test(migrations = false)]
async fn a_provider_failure_is_a_bad_gateway(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    set_role(&fixture, "alice", "user").await;
    let fake = FakeVoice::start().await;
    fake.fail();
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

    let request = multipart_request("alice", "audio/webm", b"fake-audio");
    let response = call(fixture.state.clone(), request).await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body = body_json(response).await;
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("transcription failed")
    );
}
