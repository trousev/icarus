//! AI providers API: the panel's provider screen and the key stored behind it.

mod common;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::Response;
use axum::{Json, Router, routing::get};
use http_body_util::BodyExt;
use icarus::entity::ai_provider_model;
use icarus::http::{AppState, router};
use icarus::keys::{Actor, Feature, Module, Owner};
use icarus::providers;
use icarus::{providers_api, repo};
use sea_orm::{ActiveModelTrait, Set};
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

async fn roles(state: AppState) -> Vec<Value> {
    let response = call(state, "GET", "/api/providers/roles", None).await;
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
async fn the_fixture_provider_and_its_default_role_are_visible(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let list = providers(fixture.state.clone()).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["slug"], "apideepseekcom");
    assert_eq!(list[0]["kind"], "deepseek");
    assert_eq!(list[0]["url"], "https://api.deepseek.com");
    assert_eq!(
        list[0]["models"],
        json!([{"id": "deepseek-flash", "kind": "chat", "input": null, "output": null}])
    );
    assert_eq!(list[0]["keyHint"], "test");

    let roles = roles(fixture.state.clone()).await;
    assert_eq!(
        json!(roles),
        json!([
            {
                "role": "main",
                "providerSlug": "apideepseekcom",
                "model": "deepseek-flash",
                "effort": "off",
            },
            {
                "role": "cheap",
                "providerSlug": null,
                "model": null,
                "effort": "off",
            },
            {
                "role": "embedding",
                "providerSlug": null,
                "model": null,
                "effort": "off",
            },
            {
                "role": "transcription",
                "providerSlug": null,
                "model": null,
                "effort": "off",
            },
        ])
    );
}

#[sqlx::test(migrations = false)]
async fn an_admin_adds_a_provider_with_its_key(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let url = fake_provider("sk-openai-1234").await;
    let slug = providers::slug(&url).unwrap();
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/providers",
        Some(new_provider(&url, "sk-openai-1234")),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = body(response).await;
    assert_eq!(created["slug"], slug);
    assert_eq!(created["keyHint"], "1234");

    let list = providers(fixture.state.clone()).await;
    assert_eq!(list.len(), 2);
    // The key is in the vault where only the service can read it.
    let secret = fixture
        .state
        .keys
        .read(
            Actor::Service,
            Feature::AiProvider,
            &slug,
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
    let url = fake_provider("sk-openai-1234").await;
    let add = || {
        call(
            fixture.state.clone(),
            "POST",
            "/api/providers",
            Some(new_provider(&url, "sk-openai-1234")),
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
    let first = fake_provider("sk-openai-1234").await;
    let slug = providers::slug(&first).unwrap();
    call(
        fixture.state.clone(),
        "POST",
        "/api/providers",
        Some(new_provider(&first, "sk-openai-1234")),
    )
    .await;

    let second = fake_provider("sk-proxy-5678").await;
    let response = call(
        fixture.state.clone(),
        "PATCH",
        &format!("/api/providers/{slug}"),
        Some(json!({
            "url": second,
            "key": "sk-proxy-5678",
            "models": ["local-a"],
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let edited = body(response).await;
    assert_eq!(edited["slug"], slug, "the address never changes");
    assert_eq!(edited["url"], second);
    assert_eq!(
        edited["models"],
        json!([{"id": "local-a", "kind": "chat", "input": 0.2, "output": 0.6}])
    );
    assert_eq!(edited["keyHint"], "5678");

    let secret = fixture
        .state
        .keys
        .read(
            Actor::Service,
            Feature::AiProvider,
            &slug,
            Owner::System,
            Module::Pi,
            "a test reads the key",
        )
        .await
        .unwrap();
    assert_eq!(secret.expose(), "sk-proxy-5678");
}

#[sqlx::test(migrations = false)]
async fn a_role_is_chosen_independently_of_the_provider(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture
        .add_provider(
            "openai",
            "OpenAI",
            "https://api.openai.com/v1",
            &["gpt-4o", "o3"],
        )
        .await;

    let response = call(
        fixture.state.clone(),
        "PUT",
        "/api/providers/roles/main",
        Some(json!({
            "providerSlug": "apiopenaicomv1",
            "model": "o3",
            "effort": "high",
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let roles = body(response).await;
    assert_eq!(
        roles[0],
        json!({
            "role": "main",
            "providerSlug": "apiopenaicomv1",
            "model": "o3",
            "effort": "high",
        })
    );

    let chosen = repo::model_role(&fixture.db, repo::MAIN_ROLE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chosen.provider.slug, "apiopenaicomv1");
    assert_eq!(chosen.model, "o3");
    assert_eq!(chosen.effort, "high");

    // The other role is untouched, and the provider itself has no "active" state.
    assert_eq!(roles[1]["role"], "cheap");
    assert_eq!(roles[1]["providerSlug"], Value::Null);
}

#[sqlx::test(migrations = false)]
async fn a_role_can_be_changed_and_cleared(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture
        .add_provider(
            "openai",
            "OpenAI",
            "https://api.openai.com/v1",
            &["gpt-4o", "o3"],
        )
        .await;

    let cheap = || {
        call(
            fixture.state.clone(),
            "PUT",
            "/api/providers/roles/cheap",
            Some(json!({
                "providerSlug": "apiopenaicomv1",
                "model": "gpt-4o",
                "effort": "low",
            })),
        )
    };
    assert_eq!(cheap().await.status(), StatusCode::OK);

    let cleared = call(
        fixture.state.clone(),
        "PUT",
        "/api/providers/roles/cheap",
        Some(json!({"providerSlug": "", "model": "", "effort": "off"})),
    )
    .await;
    assert_eq!(cleared.status(), StatusCode::OK);
    let roles = body(cleared).await;
    assert_eq!(roles[1]["providerSlug"], Value::Null);
    assert_eq!(roles[1]["model"], Value::Null);
    assert_eq!(roles[1]["effort"], "off");
    assert!(
        repo::model_role(&fixture.db, repo::CHEAP_ROLE)
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test(migrations = false)]
async fn a_role_choice_is_validated(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    for (body, status, why) in [
        (
            json!({"providerSlug": "apideepseekcom", "model": "deepseek-flash", "effort": "huge"}),
            StatusCode::BAD_REQUEST,
            "an unknown effort",
        ),
        (
            json!({"providerSlug": "nowhere", "model": "deepseek-flash", "effort": "off"}),
            StatusCode::NOT_FOUND,
            "an unknown provider",
        ),
        (
            json!({"providerSlug": "apideepseekcom", "model": "not-on-the-list", "effort": "off"}),
            StatusCode::BAD_REQUEST,
            "a model the provider does not offer",
        ),
    ] {
        let response = call(
            fixture.state.clone(),
            "PUT",
            "/api/providers/roles/main",
            Some(body),
        )
        .await;
        assert_eq!(response.status(), status, "should reject {why}");
    }
}

#[sqlx::test(migrations = false)]
async fn deleting_forgets_the_key_and_the_role(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture
        .add_provider(
            "openai",
            "OpenAI",
            "https://api.openai.com/v1",
            &["gpt-4o", "o3"],
        )
        .await;
    call(
        fixture.state.clone(),
        "PUT",
        "/api/providers/roles/main",
        Some(json!({
            "providerSlug": "apiopenaicomv1",
            "model": "gpt-4o",
            "effort": "off",
        })),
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
    assert!(
        repo::model_role(&fixture.db, repo::MAIN_ROLE)
            .await
            .unwrap()
            .is_none(),
        "the role goes with the provider"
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
async fn fake_provider(key: &str) -> String {
    async fn models(
        State(expected): State<String>,
        headers: HeaderMap,
    ) -> (StatusCode, Json<Value>) {
        let authorized = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            == Some(expected.as_str());
        if authorized {
            (
                StatusCode::OK,
                Json(json!({"data": [
                    {
                        "id": "local-a",
                        "metadata": {
                            "context_length": 1_048_576,
                            "max_tokens": 1_048_576,
                            "pricing": {
                                "input_tokens": 0.2,
                                "output_tokens": 0.6,
                                "cache_read_tokens": 0.006
                            },
                            "tags": ["chat", "reasoning"]
                        }
                    },
                    {"id": "local-b", "metadata": {"context_length": 32_000, "tags": ["chat"]}},
                    {"id": "local-embed", "metadata": {"tags": ["embed"]}},
                    {"id": "whisper-1"}
                ]})),
            )
        } else {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": {"message": "the key is wrong"}})),
            )
        }
    }

    let app = Router::new()
        .route("/v1/models", get(models))
        .with_state(format!("Bearer {key}"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/v1")
}

#[sqlx::test(migrations = false)]
async fn the_models_come_from_the_provider(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let url = fake_provider("sk-local-1234").await;
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/providers/models",
        Some(json!({"kind": "custom", "url": url, "key": "sk-local-1234"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body(response).await,
        json!([
            {"id": "local-a", "kind": "chat", "input": 0.2, "output": 0.6},
            {"id": "local-b", "kind": "chat", "input": null, "output": null},
            {"id": "local-embed", "kind": "embedding", "input": null, "output": null},
            {"id": "whisper-1", "kind": "transcription", "input": null, "output": null},
        ])
    );
}

#[sqlx::test(migrations = false)]
async fn a_saved_provider_lists_its_models_with_the_stored_key(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let url = fake_provider("sk-local-1234").await;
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
    assert_eq!(
        body(response).await,
        json!([
            {"id": "local-a", "kind": "chat", "input": 0.2, "output": 0.6},
            {"id": "local-b", "kind": "chat", "input": null, "output": null},
            {"id": "local-embed", "kind": "embedding", "input": null, "output": null},
            {"id": "whisper-1", "kind": "transcription", "input": null, "output": null},
        ])
    );
}

#[sqlx::test(migrations = false)]
async fn a_saved_provider_keeps_what_the_catalog_said(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let url = fake_provider("sk-local-1234").await;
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

    let models = repo::provider_models(&fixture.db, &slug).await.unwrap();
    let model = &models[0];
    assert_eq!(model.model_type, "chat");
    assert!(model.reasoning, "the catalog said the model can think");
    assert_eq!(model.context_window, 1_048_576);
    assert_eq!(model.max_tokens, 65_536);
    assert_eq!(model.cost_output, Some(0.6));

    // Every save asks the catalog again: the description never freezes.
    let edited = call(
        fixture.state.clone(),
        "PATCH",
        &format!("/api/providers/{slug}"),
        Some(json!({"models": ["local-b"]})),
    )
    .await;
    assert_eq!(edited.status(), StatusCode::OK);
    let models = repo::provider_models(&fixture.db, &slug).await.unwrap();
    assert!(!models[0].reasoning, "local-b does not think");
    assert_eq!(models[0].context_window, 32_000);
}

#[sqlx::test(migrations = false)]
async fn an_embedding_model_cannot_serve_a_role(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let url = fake_provider("sk-local-1234").await;
    let created = call(
        fixture.state.clone(),
        "POST",
        "/api/providers",
        Some(json!({
            "kind": "custom",
            "name": "Local",
            "url": url,
            "key": "sk-local-1234",
            "models": ["local-a", "local-embed"],
        })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let slug = body(created).await["slug"].as_str().unwrap().to_owned();

    let response = call(
        fixture.state.clone(),
        "PUT",
        "/api/providers/roles/main",
        Some(json!({"providerSlug": slug, "model": "local-embed", "effort": "off"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let message = body(response).await["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(message.contains("needs a chat model"), "{message}");
}

#[sqlx::test(migrations = false)]
async fn an_embedding_model_serves_the_embedding_role(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let url = fake_provider("sk-local-1234").await;
    let created = call(
        fixture.state.clone(),
        "POST",
        "/api/providers",
        Some(json!({
            "kind": "custom",
            "name": "Local",
            "url": url,
            "key": "sk-local-1234",
            "models": ["local-embed"],
        })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let slug = body(created).await["slug"].as_str().unwrap().to_owned();

    let response = call(
        fixture.state.clone(),
        "PUT",
        "/api/providers/roles/embedding",
        Some(json!({
            "providerSlug": slug,
            "model": "local-embed",
            "effort": "off",
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let roles = body(response).await;
    assert_eq!(roles[2]["role"], "embedding");
    assert_eq!(roles[2]["model"], "local-embed");
    assert!(
        repo::model_role(&fixture.db, repo::EMBEDDING_ROLE)
            .await
            .unwrap()
            .is_some()
    );
}

#[sqlx::test(migrations = false)]
async fn a_voice_model_serves_the_transcription_role(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let url = fake_provider("sk-local-1234").await;
    let created = call(
        fixture.state.clone(),
        "POST",
        "/api/providers",
        Some(json!({
            "kind": "custom",
            "name": "Local",
            "url": url,
            "key": "sk-local-1234",
            "models": ["whisper-1"],
        })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let slug = body(created).await["slug"].as_str().unwrap().to_owned();

    let response = call(
        fixture.state.clone(),
        "PUT",
        "/api/providers/roles/transcription",
        Some(json!({
            "providerSlug": slug,
            "model": "whisper-1",
            "effort": "off",
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let roles = body(response).await;
    assert_eq!(roles[3]["role"], "transcription");
    assert_eq!(roles[3]["model"], "whisper-1");
    assert!(
        repo::model_role(&fixture.db, repo::TRANSCRIPTION_ROLE)
            .await
            .unwrap()
            .is_some()
    );
}

#[sqlx::test(migrations = false)]
async fn an_old_row_gets_its_capabilities_at_boot(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let url = fake_provider("sk-local-1234").await;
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

    // A row migrated from the old JSON array carries only the cautious defaults.
    let model = repo::provider_models(&fixture.db, &slug)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let mut row: ai_provider_model::ActiveModel = model.into();
    row.reasoning = Set(false);
    row.context_window = Set(131_072);
    row.update(&fixture.db).await.unwrap();

    providers_api::refresh_catalogs(&fixture.state).await;

    let models = repo::provider_models(&fixture.db, &slug).await.unwrap();
    assert!(
        models[0].reasoning,
        "the boot refresh asks the catalog for what the old row lacks"
    );
    assert_eq!(models[0].context_window, 1_048_576);
}

#[sqlx::test(migrations = false)]
async fn a_refused_key_comes_back_with_the_providers_words(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let url = fake_provider("sk-local-1234").await;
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
