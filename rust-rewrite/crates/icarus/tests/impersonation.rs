//! Impersonation: an administrator views the panel as another person through a cookie.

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
