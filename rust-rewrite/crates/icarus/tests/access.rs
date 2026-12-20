//! Access levels: what a guest, a user and an administrator may do.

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

async fn body(response: Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn signed_in(fixture: &Fixture, login: &str, role: &str) -> Uuid {
    let user = repo::find_or_create_user(&fixture.db, login, login)
        .await
        .unwrap();
    repo::set_user_role(&fixture.db, user.id, role)
        .await
        .unwrap();
    user.id
}

#[sqlx::test(migrations = false)]
async fn a_guest_sees_the_refusal_screen_and_nothing_else(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let state = fixture.state.clone();

    let profile = call(state.clone(), "GET", "/api/profile", Some("newcomer"), None).await;
    assert_eq!(profile.status(), StatusCode::OK);
    assert_eq!(body(profile).await["role"], "guest");

    for uri in ["/api/chats", "/api/users", "/api/groups"] {
        let response = call(state.clone(), "GET", uri, Some("newcomer"), None).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "GET {uri}");
    }

    let created = call(
        state.clone(),
        "POST",
        "/api/chats",
        Some("newcomer"),
        Some(json!({ "title": "nope" })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::FORBIDDEN);

    let language = call(
        state.clone(),
        "PATCH",
        "/api/profile",
        Some("newcomer"),
        Some(json!({ "uiLanguage": "en" })),
    )
    .await;
    assert_eq!(language.status(), StatusCode::FORBIDDEN);

    let avatar = Request::builder()
        .method("PUT")
        .uri("/api/profile/avatar")
        .header("Remote-User", "newcomer")
        .header(header::CONTENT_TYPE, "image/png")
        .body(Body::from(b"\x89PNG\r\n\x1a\nnope".to_vec()))
        .unwrap();
    let response = router(state).oneshot(avatar).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn a_user_chats_but_does_not_manage_people(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    signed_in(&fixture, "alice", "user").await;
    let bob = signed_in(&fixture, "bob", "guest").await;
    let group = repo::create_group(&fixture.db, "Design").await.unwrap();
    let state = fixture.state.clone();

    let created = call(
        state.clone(),
        "POST",
        "/api/chats",
        Some("alice"),
        Some(json!({ "title": "Alice's chat" })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);

    for uri in ["/api/users", "/api/groups"] {
        let response = call(state.clone(), "GET", uri, Some("alice"), None).await;
        assert_eq!(response.status(), StatusCode::OK, "GET {uri}");
    }

    for (method, uri, body) in [
        (
            "POST",
            "/api/groups".to_owned(),
            Some(json!({ "name": "Nope" })),
        ),
        (
            "PATCH",
            format!("/api/groups/{}", group.id),
            Some(json!({ "name": "Nope" })),
        ),
        (
            "PUT",
            format!("/api/groups/{}/members/{bob}", group.id),
            None,
        ),
        (
            "DELETE",
            format!("/api/groups/{}/members/{bob}", group.id),
            None,
        ),
        ("DELETE", format!("/api/groups/{}", group.id), None),
        (
            "PATCH",
            format!("/api/users/{bob}"),
            Some(json!({ "role": "admin" })),
        ),
    ] {
        let response = call(state.clone(), method, &uri, Some("alice"), body).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method} {uri}");
    }

    // The forbidden request changed nothing.
    let bob = repo::find_user(&fixture.db, bob).await.unwrap().unwrap();
    assert_eq!(bob.role, "guest");
    assert!(
        repo::group_members(&fixture.db, group.id)
            .await
            .unwrap()
            .is_empty()
    );
}

#[sqlx::test(migrations = false)]
async fn a_user_opens_plugin_pages_but_not_the_admin_sides(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("personas").await;
    fixture.enable("skills").await;
    fixture.enable("artifact").await;
    fixture.enable("websearch").await;
    signed_in(&fixture, "alice", "user").await;
    signed_in(&fixture, "stranger", "guest").await;
    let state = fixture.state.clone();

    // The full plugin list and its switches stay the administrator's.
    let admin_list = call(state.clone(), "GET", "/api/plugins", None, None).await;
    assert_eq!(admin_list.status(), StatusCode::OK);
    let user_list = call(state.clone(), "GET", "/api/plugins", Some("alice"), None).await;
    assert_eq!(user_list.status(), StatusCode::FORBIDDEN);

    // A user gets only enabled pages at their level, without WebSearch.
    let pages = call(
        state.clone(),
        "GET",
        "/api/plugin-pages",
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(pages.status(), StatusCode::OK);
    let pages = body(pages).await;
    let listed: Vec<(&str, &str)> = pages
        .as_array()
        .unwrap()
        .iter()
        .map(|page| {
            (
                page["plugin"].as_str().unwrap(),
                page["id"].as_str().unwrap(),
            )
        })
        .collect();
    assert!(listed.contains(&("personas", "personas")));
    assert!(listed.contains(&("skills", "skills")));
    assert!(!listed.iter().any(|(plugin, _)| *plugin == "artifact"));
    assert!(!listed.iter().any(|(plugin, _)| *plugin == "websearch"));

    let guest_pages = call(
        state.clone(),
        "GET",
        "/api/plugin-pages",
        Some("stranger"),
        None,
    )
    .await;
    assert_eq!(guest_pages.status(), StatusCode::FORBIDDEN);

    // A user opens and writes the regular plugin pages.
    for uri in [
        "/api/plugins/personas/data/overview",
        "/api/plugins/skills/data/overview",
        "/api/plugins/artifact/data/artifacts",
    ] {
        let response = call(state.clone(), "GET", uri, Some("alice"), None).await;
        assert_eq!(response.status(), StatusCode::OK, "GET {uri}");
    }
    let created = call(
        state.clone(),
        "POST",
        "/api/plugins/personas/data/personas",
        Some("alice"),
        Some(json!({
            "name": "Regular",
            "instruction": "Speak plainly.",
            "target": {"kind": "user"},
        })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK, "{}", body(created).await);

    // A guest cannot open a plugin page.
    let guest_page = call(
        state.clone(),
        "GET",
        "/api/plugins/personas/data/overview",
        Some("stranger"),
        None,
    )
    .await;
    assert_eq!(guest_page.status(), StatusCode::FORBIDDEN);

    // Providers, plugin switches, maintenance and the WebSearch page stay the administrator's.
    for (method, uri, body) in [
        ("GET", "/api/providers", None),
        ("GET", "/api/providers/roles", None),
        ("GET", "/api/maintenance", None),
        (
            "PATCH",
            "/api/plugins/personas",
            Some(json!({ "enabled": false })),
        ),
        ("GET", "/api/plugins/websearch/data/overview", None),
    ] {
        let response = call(state.clone(), method, uri, Some("alice"), body).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method} {uri}");
    }
}

#[sqlx::test(migrations = false)]
async fn an_admin_changes_access_levels(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice = signed_in(&fixture, "alice", "guest").await;
    let state = fixture.state.clone();

    let promoted = call(
        state.clone(),
        "PATCH",
        &format!("/api/users/{alice}"),
        None,
        Some(json!({ "role": "user" })),
    )
    .await;
    assert_eq!(promoted.status(), StatusCode::OK);
    assert_eq!(body(promoted).await["role"], "user");

    let users = call(state.clone(), "GET", "/api/users", None, None).await;
    let users = body(users).await;
    let listed = users
        .as_array()
        .unwrap()
        .iter()
        .find(|user| user["id"] == alice.to_string());
    assert_eq!(listed.unwrap()["role"], "user");

    let demoted = call(
        state.clone(),
        "PATCH",
        &format!("/api/users/{alice}"),
        None,
        Some(json!({ "role": "guest" })),
    )
    .await;
    assert_eq!(demoted.status(), StatusCode::OK);
    assert_eq!(body(demoted).await["role"], "guest");

    let unknown = call(
        state.clone(),
        "PATCH",
        &format!("/api/users/{alice}"),
        None,
        Some(json!({ "role": "owner" })),
    )
    .await;
    assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);

    let missing = call(
        state,
        "PATCH",
        &format!("/api/users/{}", Uuid::new_v4()),
        None,
        Some(json!({ "role": "user" })),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = false)]
async fn the_development_user_is_pinned_to_its_configured_level(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let state = fixture.state.clone();
    let profile = call(state.clone(), "GET", "/api/profile", None, None).await;
    let profile = body(profile).await;
    assert_eq!(profile["role"], "admin");
    let local = profile["id"].as_str().unwrap();

    let demoted = call(
        state.clone(),
        "PATCH",
        &format!("/api/users/{local}"),
        None,
        Some(json!({ "role": "user" })),
    )
    .await;
    assert_eq!(demoted.status(), StatusCode::OK);

    // The config is the source of truth for this profile, so the next request is admin again.
    let profile = call(state, "GET", "/api/profile", None, None).await;
    assert_eq!(body(profile).await["role"], "admin");
}
