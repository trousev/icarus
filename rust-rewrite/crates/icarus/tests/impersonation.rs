//! Impersonation: an administrator views the panel as another person through a cookie.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::http::{AppState, router};
use icarus::{permissions, repo};
use icarus_core::{GeneralScope, ObjectRole, SubjectKind};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use common::Fixture;

async fn call(
    state: AppState,
    method: &str,
    uri: &str,
    user: Option<&str>,
    cookie: Option<&str>,
    body: Option<Value>,
) -> Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(user) = user {
        builder = builder.header("Remote-User", user);
    }
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, format!("icarus_impersonate={cookie}"));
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

#[allow(clippy::too_many_arguments)]
async fn call_v1(
    state: AppState,
    method: &str,
    uri: &str,
    user: Option<&str>,
    cookie: Option<&str>,
    api_user: Option<&str>,
    conversation: Option<&str>,
    body: Option<Value>,
) -> Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(user) = user {
        builder = builder.header("Remote-User", user);
    }
    if let Some(api_user) = api_user {
        builder = builder.header("x-icarus-user-id", api_user);
    }
    if let Some(conversation) = conversation {
        builder = builder.header("x-icarus-conversation-id", conversation);
    }
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, format!("icarus_impersonate={cookie}"));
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

async fn body(response: Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn set_cookie(response: &Response) -> String {
    response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned()
}

fn cookie_value(response: &Response) -> String {
    set_cookie(response)
        .split(';')
        .next()
        .unwrap()
        .strip_prefix("icarus_impersonate=")
        .unwrap()
        .to_owned()
}

async fn start(state: AppState, target: Uuid) -> String {
    let started = call(
        state,
        "POST",
        &format!("/api/impersonation/{target}"),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(started.status(), StatusCode::NO_CONTENT);
    cookie_value(&started)
}

async fn user(fixture: &Fixture, login: &str, role: &str) -> Uuid {
    let user = repo::find_or_create_user(&fixture.db, login, login)
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, user.id, role)
        .await
        .unwrap();
    user.id
}

#[sqlx::test(migrations = false)]
async fn an_admin_impersonates_a_user(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice = user(&fixture, "alice", "guest").await;
    let state = fixture.state.clone();

    let started = call(
        state.clone(),
        "POST",
        &format!("/api/impersonation/{alice}"),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(started.status(), StatusCode::NO_CONTENT);
    let cookie = set_cookie(&started);
    assert!(cookie.starts_with(&format!("icarus_impersonate={alice}")));
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("SameSite=Lax"));

    // The profile is Alice's, and it names the impersonation for the banner.
    let profile = call(
        state.clone(),
        "GET",
        "/api/profile",
        None,
        Some(&alice.to_string()),
        None,
    )
    .await;
    assert_eq!(profile.status(), StatusCode::OK);
    let profile = body(profile).await;
    assert_eq!(profile["login"], "alice");
    assert_eq!(profile["role"], "guest");
    assert_eq!(profile["impersonating"]["login"], "alice");
    assert_eq!(profile["impersonating"]["displayName"], "alice");

    // A guest's level applies: no chats.
    let chats = call(
        state.clone(),
        "GET",
        "/api/chats",
        None,
        Some(&alice.to_string()),
        None,
    )
    .await;
    assert_eq!(chats.status(), StatusCode::FORBIDDEN);

    repo::set_user_role(&fixture.db, alice, "user")
        .await
        .unwrap();
    let chats = call(
        state.clone(),
        "GET",
        "/api/chats",
        None,
        Some(&alice.to_string()),
        None,
    )
    .await;
    assert_eq!(chats.status(), StatusCode::OK);

    // The effective level is a user's: groups are read-only and creating one is forbidden.
    let forbidden = call(
        state.clone(),
        "POST",
        "/api/groups",
        None,
        Some(&alice.to_string()),
        Some(json!({ "name": "Nope" })),
    )
    .await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let stopped = call(
        state.clone(),
        "DELETE",
        "/api/impersonation",
        None,
        Some(&alice.to_string()),
        None,
    )
    .await;
    assert_eq!(stopped.status(), StatusCode::NO_CONTENT);
    assert!(set_cookie(&stopped).contains("Max-Age=0"));

    let profile = call(state, "GET", "/api/profile", None, None, None).await;
    let profile = body(profile).await;
    assert_eq!(profile["login"], "local");
    assert_eq!(profile["role"], "admin");
    assert_eq!(profile["impersonating"], Value::Null);
}

#[sqlx::test(migrations = false)]
async fn a_non_admin_cookie_is_ignored(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice = user(&fixture, "alice", "guest").await;
    let bob = user(&fixture, "bob", "user").await;
    let state = fixture.state.clone();

    let profile = call(
        state.clone(),
        "GET",
        "/api/profile",
        Some("bob"),
        Some(&alice.to_string()),
        None,
    )
    .await;
    let profile = body(profile).await;
    assert_eq!(profile["id"], bob.to_string());
    assert_eq!(profile["login"], "bob");
    assert_eq!(profile["impersonating"], Value::Null);

    let started = call(
        state,
        "POST",
        &format!("/api/impersonation/{alice}"),
        Some("bob"),
        None,
        None,
    )
    .await;
    assert_eq!(started.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn stopping_needs_no_identity(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice = user(&fixture, "alice", "guest").await;

    let stopped = call(
        fixture.state.clone(),
        "DELETE",
        "/api/impersonation",
        None,
        Some(&alice.to_string()),
        None,
    )
    .await;
    assert_eq!(stopped.status(), StatusCode::NO_CONTENT);
    assert!(set_cookie(&stopped).contains("Max-Age=0"));
}

#[sqlx::test(migrations = false)]
async fn an_admin_impersonates_a_user_on_v1(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice = user(&fixture, "alice", "user").await;
    let state = fixture.state.clone();
    let prompt = Some(json!({
        "model": "test-model",
        "stream": false,
        "messages": [{"role": "user", "content": "hello"}]
    }));

    let cookie = start(state.clone(), alice).await;
    assert_eq!(cookie, alice.to_string());

    // The target wins over the request's own /v1 identity header and owns the created chat.
    let response = call_v1(
        state.clone(),
        "POST",
        "/v1/chat/completions",
        None,
        Some(&cookie),
        Some("bob"),
        Some("conv-v1-impersonated"),
        prompt,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let chat = repo::find_chat_by_conversation_id(&fixture.db, "conv-v1-impersonated")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chat.owner_id, alice);

    let models = call_v1(
        state,
        "GET",
        "/v1/models",
        None,
        Some(&cookie),
        Some("bob"),
        None,
        None,
    )
    .await;
    assert_eq!(models.status(), StatusCode::OK);
}

#[sqlx::test(migrations = false)]
async fn impersonating_a_guest_refuses_v1_requests(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice = user(&fixture, "alice", "guest").await;
    let state = fixture.state.clone();
    let cookie = start(state.clone(), alice).await;
    let prompt = json!({
        "model": "test-model",
        "stream": false,
        "messages": [{"role": "user", "content": "hello"}]
    });

    let response = call_v1(
        state.clone(),
        "POST",
        "/v1/chat/completions",
        None,
        Some(&cookie),
        Some("bob"),
        Some("conv-v1-guest"),
        Some(prompt),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(
        repo::find_chat_by_conversation_id(&fixture.db, "conv-v1-guest")
            .await
            .unwrap()
            .is_none()
    );

    let models = call_v1(
        state,
        "GET",
        "/v1/models",
        None,
        Some(&cookie),
        Some("bob"),
        None,
        None,
    )
    .await;
    assert_eq!(models.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn a_non_admin_cookie_does_not_affect_v1(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice = user(&fixture, "alice", "user").await;
    let bob = user(&fixture, "bob", "user").await;
    let state = fixture.state.clone();
    let cookie = start(state.clone(), alice).await;

    let response = call_v1(
        state,
        "POST",
        "/v1/chat/completions",
        Some("bob"),
        Some(&cookie),
        None,
        Some("conv-v1-bob"),
        Some(json!({
            "model": "test-model",
            "stream": false,
            "messages": [{"role": "user", "content": "hello"}]
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let chat = repo::find_chat_by_conversation_id(&fixture.db, "conv-v1-bob")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chat.owner_id, bob);
}

#[sqlx::test(migrations = false)]
async fn stopping_impersonation_restores_the_real_identity_on_v1(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice = user(&fixture, "alice", "user").await;
    let admin = repo::find_or_create_user(&fixture.db, "local", "local")
        .await
        .unwrap();
    let state = fixture.state.clone();
    let cookie = start(state.clone(), alice).await;
    let prompt = json!({
        "model": "test-model",
        "stream": false,
        "messages": [{"role": "user", "content": "hello"}]
    });

    let first = call_v1(
        state.clone(),
        "POST",
        "/v1/chat/completions",
        None,
        Some(&cookie),
        None,
        Some("conv-v1-before-stop"),
        Some(prompt.clone()),
    )
    .await;
    assert_eq!(first.status(), StatusCode::OK);
    let first_chat = repo::find_chat_by_conversation_id(&fixture.db, "conv-v1-before-stop")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_chat.owner_id, alice);

    let stopped = call(
        state.clone(),
        "DELETE",
        "/api/impersonation",
        None,
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(stopped.status(), StatusCode::NO_CONTENT);

    let second = call_v1(
        state,
        "POST",
        "/v1/chat/completions",
        None,
        None,
        None,
        Some("conv-v1-after-stop"),
        Some(prompt),
    )
    .await;
    assert_eq!(second.status(), StatusCode::OK);
    let second_chat = repo::find_chat_by_conversation_id(&fixture.db, "conv-v1-after-stop")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second_chat.owner_id, admin.id);
}

#[sqlx::test(migrations = false)]
async fn v1_enforces_chat_access_and_read_only_for_the_target(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice = user(&fixture, "alice", "user").await;
    let bob = user(&fixture, "bob", "user").await;
    let bob_chat = repo::create_chat(&fixture.db, bob, "conv-bob", "pi-bob", Some("Bob"))
        .await
        .unwrap();
    repo::create_read_only_chat(&fixture.db, alice, "conv-alice-ro", "pi-ro", Some("RO"))
        .await
        .unwrap();
    let state = fixture.state.clone();
    let cookie = start(state.clone(), alice).await;
    let request = || {
        Some(json!({
            "model": "test-model",
            "stream": false,
            "messages": [{"role": "user", "content": "hello"}]
        }))
    };

    let foreign = call_v1(
        state.clone(),
        "POST",
        "/v1/chat/completions",
        None,
        Some(&cookie),
        None,
        Some("conv-bob"),
        request(),
    )
    .await;
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);

    permissions::grant(
        &fixture.db,
        permissions::CHAT,
        bob_chat.id,
        SubjectKind::User,
        Some(alice),
        ObjectRole::Viewer,
        bob,
    )
    .await
    .unwrap();
    let view_only = call_v1(
        state.clone(),
        "POST",
        "/v1/chat/completions",
        None,
        Some(&cookie),
        None,
        Some("conv-bob"),
        request(),
    )
    .await;
    assert_eq!(view_only.status(), StatusCode::FORBIDDEN);

    let read_only = call_v1(
        state,
        "POST",
        "/v1/chat/completions",
        None,
        Some(&cookie),
        None,
        Some("conv-alice-ro"),
        request(),
    )
    .await;
    assert_eq!(read_only.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn v1_anonymous_fallback_ignores_registered_grants(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;
    let alice = user(&fixture, "alice", "user").await;
    let shared = repo::create_chat(
        &fixture.db,
        alice,
        "conv-shared",
        "pi-shared",
        Some("Shared"),
    )
    .await
    .unwrap();
    permissions::set_general(
        &fixture.db,
        permissions::CHAT,
        shared.id,
        GeneralScope::Members,
        ObjectRole::Editor,
        alice,
    )
    .await
    .unwrap();
    let state = fixture.state.clone();
    let prompt = json!({
        "model": "test-model",
        "stream": false,
        "messages": [{"role": "user", "content": "hello"}]
    });

    let shared_response = call_v1(
        state.clone(),
        "POST",
        "/v1/chat/completions",
        None,
        None,
        None,
        Some("conv-shared"),
        Some(prompt.clone()),
    )
    .await;
    assert_eq!(shared_response.status(), StatusCode::NOT_FOUND);

    let own_response = call_v1(
        state.clone(),
        "POST",
        "/v1/chat/completions",
        None,
        None,
        None,
        Some("conv-anonymous"),
        Some(prompt),
    )
    .await;
    assert_eq!(own_response.status(), StatusCode::OK);
    let chat = repo::find_chat_by_conversation_id(&fixture.db, "conv-anonymous")
        .await
        .unwrap()
        .unwrap();
    let owner = repo::find_or_create_user(&fixture.db, "anonymous", "anonymous")
        .await
        .unwrap();
    assert_eq!(chat.owner_id, owner.id);

    let models = call_v1(state, "GET", "/v1/models", None, None, None, None, None).await;
    assert_eq!(models.status(), StatusCode::OK);
}

#[sqlx::test(migrations = false)]
async fn a_direct_guest_identity_is_refused_on_v1(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let guest = user(&fixture, "guest1", "guest").await;
    let state = fixture.state.clone();
    let response = call_v1(
        state.clone(),
        "POST",
        "/v1/chat/completions",
        None,
        None,
        Some("guest1"),
        Some("conv-guest-direct"),
        Some(json!({
            "model": "test-model",
            "stream": false,
            "messages": [{"role": "user", "content": "hello"}]
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(
        repo::find_chat_by_conversation_id(&fixture.db, "conv-guest-direct")
            .await
            .unwrap()
            .is_none()
    );

    let models = call_v1(
        state,
        "GET",
        "/v1/models",
        None,
        None,
        Some("guest1"),
        None,
        None,
    )
    .await;
    assert_eq!(models.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        guest,
        repo::find_or_create_user(&fixture.db, "guest1", "guest1")
            .await
            .unwrap()
            .id
    );
}

#[sqlx::test(migrations = false)]
async fn impersonation_rewrites_plugin_data_routes(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("personas").await;
    let guest = user(&fixture, "guest1", "guest").await;
    let state = fixture.state.clone();
    let cookie = start(state.clone(), guest).await;

    let overview = call(
        state,
        "GET",
        "/api/plugins/personas/data/overview",
        None,
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(overview.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn an_unknown_target_is_not_found(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let response = call(
        fixture.state.clone(),
        "POST",
        &format!("/api/impersonation/{}", Uuid::new_v4()),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}
