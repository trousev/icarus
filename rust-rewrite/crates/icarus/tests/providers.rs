//! AI providers API: the panel's provider screen and the key stored behind it.

mod common;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::Response;
use axum::{Json, Router, routing::get};
use http_body_util::BodyExt;
use icarus::http::{AppState, router};
use icarus::keys::{Actor, Feature, Module, Owner};
use icarus::repo;
use serde_json::{Value, json};
use tower::ServiceExt;

use common::Fixture;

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
    call_as(state, None, method, uri, body).await
}

async fn body(response: Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn providers(state: AppState) -> Vec<Value> {
    let response = call(state, "GET", "/api/providers", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await.as_array().unwrap().clone()
}

fn new_provider(url: &str, key: &str) -> Value {
    json!({
        "kind": "openai",
        "name": "OpenAI",
        "url": url,
        "key": key,
        "models": ["gpt-4o", "o3"],
    })
}

#[sqlx::test(migrations = false)]
async fn the_fixture_provider_is_visible_and_active(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let list = providers(fixture.state.clone()).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["slug"], "apideepseekcom");
    assert_eq!(list[0]["kind"], "deepseek");
    assert_eq!(list[0]["url"], "https://api.deepseek.com");
    assert_eq!(list[0]["models"], json!(["deepseek-flash"]));
    assert_eq!(list[0]["keyHint"], "test");
    assert_eq!(list[0]["active"], true);
    assert_eq!(list[0]["model"], "deepseek-flash");
}

#[sqlx::test(migrations = false)]
async fn an_admin_adds_a_provider_with_its_key(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/providers",
        Some(new_provider("https://api.openai.com/v1", "sk-openai-1234")),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = body(response).await;
    assert_eq!(created["slug"], "apiopenaicomv1");
    assert_eq!(created["keyHint"], "1234");
    assert_eq!(
        created["active"], false,
        "the fixture provider is still the one pi uses"
    );

    let list = providers(fixture.state.clone()).await;
    assert_eq!(list.len(), 2);
    // The key is in the vault where only the service can read it.
    let secret = fixture
        .state
        .keys
        .read(
            Actor::Service,
            Feature::AiProvider,
            "apiopenaicomv1",
            Owner::System,
            Module::Pi,
            "a test reads the key",
        )
        .await
        .unwrap();
    assert_eq!(secret.expose(), "sk-openai-1234");
}

#[sqlx::test(migrations = false)]
async fn the_same_url_is_the_same_provider(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let add = || {
        call(
            fixture.state.clone(),
            "POST",
            "/api/providers",
            Some(new_provider("https://api.openai.com/v1", "sk-openai-1234")),
        )
    };
    assert_eq!(add().await.status(), StatusCode::CREATED);
    assert_eq!(add().await.status(), StatusCode::CONFLICT);
}

#[sqlx::test(migrations = false)]
async fn only_an_admin_manages_providers(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let listed = call_as(
        fixture.state.clone(),
        Some("bob"),
        "GET",
        "/api/providers",
        None,
    )
    .await;
    assert_eq!(listed.status(), StatusCode::FORBIDDEN);

    let created = call_as(
        fixture.state.clone(),
        Some("bob"),
        "POST",
        "/api/providers",
        Some(new_provider("https://api.openai.com/v1", "sk-openai-1234")),
    )
    .await;
    assert_eq!(created.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn editing_keeps_the_slug_and_rotates_the_key(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    call(
        fixture.state.clone(),
        "POST",
        "/api/providers",
        Some(new_provider("https://api.openai.com/v1", "sk-openai-1234")),
    )
    .await;

    let response = call(
        fixture.state.clone(),
        "PATCH",
        "/api/providers/apiopenaicomv1",
        Some(json!({
            "url": "https://proxy.example.com/v1",
            "key": "sk-proxy-5678",
            "models": ["gpt-4o-mini"],
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let edited = body(response).await;
    assert_eq!(
        edited["slug"], "apiopenaicomv1",
        "the address never changes"
    );
    assert_eq!(edited["url"], "https://proxy.example.com/v1");
    assert_eq!(edited["models"], json!(["gpt-4o-mini"]));
    assert_eq!(edited["keyHint"], "5678");

    let secret = fixture
        .state
        .keys
        .read(
            Actor::Service,
            Feature::AiProvider,
            "apiopenaicomv1",
            Owner::System,
            Module::Pi,
            "a test reads the key",
        )
        .await
        .unwrap();
    assert_eq!(secret.expose(), "sk-proxy-5678");
}

#[sqlx::test(migrations = false)]
async fn activating_switches_pi_to_the_provider(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    call(
        fixture.state.clone(),
        "POST",
        "/api/providers",
        Some(new_provider("https://api.openai.com/v1", "sk-openai-1234")),
    )
    .await;

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/providers/apiopenaicomv1/activate",
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let active = body(response).await;
    assert_eq!(active["active"], true);
    assert_eq!(active["model"], "gpt-4o");

    let chosen = repo::active_provider(&fixture.db).await.unwrap().unwrap();
    assert_eq!(chosen.provider.slug, "apiopenaicomv1");
    assert_eq!(chosen.model, "gpt-4o");

    let list = providers(fixture.state.clone()).await;
    let seeded = list
        .iter()
        .find(|provider| provider["slug"] == "apideepseekcom")
        .unwrap();
    assert_eq!(seeded["active"], false);
}

#[sqlx::test(migrations = false)]
async fn deleting_forgets_the_key_and_the_setting(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    call(
        fixture.state.clone(),
        "POST",
        "/api/providers",
        Some(new_provider("https://api.openai.com/v1", "sk-openai-1234")),
    )
    .await;
    call(
        fixture.state.clone(),
        "POST",
        "/api/providers/apiopenaicomv1/activate",
        None,
    )
    .await;

    let response = call(
        fixture.state.clone(),
        "DELETE",
        "/api/providers/apiopenaicomv1",
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let list = providers(fixture.state.clone()).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["slug"], "apideepseekcom");
    assert_eq!(
        repo::setting_text(&fixture.db, repo::AI_PROVIDER_KEY)
            .await
            .unwrap(),
        None,
        "a setting that names a deleted provider must not survive"
    );
    assert!(
        !fixture
            .state
            .keys
            .hints(Feature::AiProvider, Owner::System)
            .await
            .unwrap()
            .contains_key("apiopenaicomv1"),
        "the key goes with the provider"
    );
}

#[sqlx::test(migrations = false)]
async fn the_request_is_validated(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    for (body, why) in [
        (
            json!({"kind": "unknown", "name": "X", "url": "https://x.example/v1", "key": "k", "models": ["m"]}),
            "an unknown kind",
        ),
        (
            json!({"kind": "openai", "name": "X", "url": "not-a-url", "key": "k", "models": ["m"]}),
            "a relative URL",
        ),
        (
            json!({"kind": "openai", "name": "X", "url": "https://x.example/v1", "key": "k", "models": []}),
            "no models",
        ),
        (
            json!({"kind": "openai", "name": "", "url": "https://x.example/v1", "key": "k", "models": ["m"]}),
            "no name",
        ),
        (
            json!({"kind": "openai", "name": "X", "url": "https://x.example/v1", "key": " ", "models": ["m"]}),
            "no key",
        ),
    ] {
        let response = call(fixture.state.clone(), "POST", "/api/providers", Some(body)).await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "should reject {why}"
        );
    }
}

/// A provider that lists two models and takes one key, so a test can see which key was used.
async fn fake_provider() -> String {
    async fn models(headers: HeaderMap) -> (StatusCode, Json<Value>) {
        let authorized = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            == Some("Bearer sk-local-1234");
        if authorized {
            (
                StatusCode::OK,
                Json(json!({"data": [{"id": "local-a"}, {"id": "local-b"}]})),
            )
        } else {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": {"message": "the key is wrong"}})),
            )
        }
    }

    let app = Router::new().route("/v1/models", get(models));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/v1")
}

#[sqlx::test(migrations = false)]
async fn the_models_come_from_the_provider(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let url = fake_provider().await;
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/providers/models",
        Some(json!({"kind": "custom", "url": url, "key": "sk-local-1234"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, json!(["local-a", "local-b"]));
}

#[sqlx::test(migrations = false)]
async fn a_saved_provider_lists_its_models_with_the_stored_key(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let url = fake_provider().await;
    let created = call(
        fixture.state.clone(),
        "POST",
        "/api/providers",
        Some(json!({
            "kind": "custom",
            "name": "Local",
            "url": url,
            "key": "sk-local-1234",
            "models": ["local-a"],
        })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let slug = body(created).await["slug"].as_str().unwrap().to_owned();

    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/providers/models",
        Some(json!({"kind": "custom", "url": url, "slug": slug})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, json!(["local-a", "local-b"]));
}

#[sqlx::test(migrations = false)]
async fn a_refused_key_comes_back_with_the_providers_words(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let url = fake_provider().await;
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/providers/models",
        Some(json!({"kind": "custom", "url": url, "key": "sk-wrong"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let message = body(response).await["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(message.contains("the key is wrong"), "{message}");
}

#[sqlx::test(migrations = false)]
async fn the_panel_cannot_ask_without_a_key(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/providers/models",
        Some(json!({"kind": "custom", "url": "https://x.example/v1"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}
