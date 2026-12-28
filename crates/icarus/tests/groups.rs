//! Users and groups API: the admin panel's lists, group CRUD and membership.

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

async fn call(state: AppState, method: &str, uri: &str, body: Option<Value>) -> Response {
    let mut builder = Request::builder().method(method).uri(uri);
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

async fn groups(state: AppState) -> Vec<Value> {
    let response = call(state, "GET", "/api/groups", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await.as_array().unwrap().clone()
}

async fn create_group(state: AppState, name: &str) -> Value {
    let response = call(state, "POST", "/api/groups", Some(json!({ "name": name }))).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    body(response).await
}

#[sqlx::test(migrations = false)]
async fn groups_start_empty_and_are_created(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    assert!(groups(fixture.state.clone()).await.is_empty());

    let group = create_group(fixture.state.clone(), "Design").await;
    assert_eq!(group["name"], "Design");
    assert_eq!(group["memberIds"], json!([]));
    group["id"].as_str().unwrap().parse::<Uuid>().unwrap();

    let listed = groups(fixture.state.clone()).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["id"], group["id"]);
}

#[sqlx::test(migrations = false)]
async fn a_group_has_a_name(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let response = call(
        fixture.state.clone(),
        "POST",
        "/api/groups",
        Some(json!({ "name": "   " })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = false)]
async fn a_group_is_renamed_and_deleted(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let group = create_group(fixture.state.clone(), "Design").await;
    let id = group["id"].as_str().unwrap();

    let response = call(
        fixture.state.clone(),
        "PATCH",
        &format!("/api/groups/{id}"),
        Some(json!({ "name": "Design team" })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["name"], "Design team");

    let response = call(
        fixture.state.clone(),
        "DELETE",
        &format!("/api/groups/{id}"),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(groups(fixture.state.clone()).await.is_empty());
}

#[sqlx::test(migrations = false)]
async fn members_are_added_and_removed(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice = repo::find_or_create_user(&fixture.db, "alice", "Alice")
        .await
        .unwrap();
    let bob = repo::find_or_create_user(&fixture.db, "bob", "Bob")
        .await
        .unwrap();
    let group = create_group(fixture.state.clone(), "Design").await;
    let id = group["id"].as_str().unwrap();

    for user in [alice.id, bob.id] {
        let response = call(
            fixture.state.clone(),
            "PUT",
            &format!("/api/groups/{id}/members/{user}"),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }

    let listed = groups(fixture.state.clone()).await;
    let members = listed[0]["memberIds"].as_array().unwrap().clone();
    assert_eq!(members.len(), 2);
    assert!(members.contains(&json!(bob.id.to_string())));

    // A rename keeps the members: the reply is the whole group, not just the new name.
    let response = call(
        fixture.state.clone(),
        "PATCH",
        &format!("/api/groups/{id}"),
        Some(json!({ "name": "Design team" })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let renamed = body(response).await;
    assert_eq!(renamed["name"], "Design team");
    assert_eq!(renamed["memberIds"].as_array().unwrap().len(), 2);

    // The same person twice is still a member, not a duplicate and not an error.
    let response = call(
        fixture.state.clone(),
        "PUT",
        &format!("/api/groups/{id}/members/{}", bob.id),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        groups(fixture.state.clone()).await[0]["memberIds"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let response = call(
        fixture.state.clone(),
        "DELETE",
        &format!("/api/groups/{id}/members/{}", bob.id),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let listed = groups(fixture.state.clone()).await;
    assert_eq!(listed[0]["memberIds"], json!([alice.id.to_string()]));
}

#[sqlx::test(migrations = false)]
async fn unknown_group_or_user_is_not_found(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let user = repo::find_or_create_user(&fixture.db, "alice", "Alice")
        .await
        .unwrap();
    let group = create_group(fixture.state.clone(), "Design").await;
    let id = group["id"].as_str().unwrap();
    let missing = Uuid::new_v4();

    for (method, uri) in [
        ("DELETE", format!("/api/groups/{missing}")),
        ("PATCH", format!("/api/groups/{missing}")),
        ("PUT", format!("/api/groups/{missing}/members/{}", user.id)),
        ("PUT", format!("/api/groups/{id}/members/{missing}")),
        ("DELETE", format!("/api/groups/{id}/members/{missing}")),
    ] {
        let response = call(
            fixture.state.clone(),
            method,
            &uri,
            Some(json!({ "name": "Design" })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {uri}");
    }
}

#[sqlx::test(migrations = false)]
async fn users_are_listed_by_name(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    repo::find_or_create_user(&fixture.db, "bob", "Bob")
        .await
        .unwrap();
    repo::find_or_create_user(&fixture.db, "alice", "Alice")
        .await
        .unwrap();

    let response = call(fixture.state.clone(), "GET", "/api/users", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let users = body(response).await;
    let users = users.as_array().unwrap();
    let position = |login: &str| {
        users
            .iter()
            .position(|user| user["externalId"] == login)
            .unwrap()
    };
    assert!(position("alice") < position("bob"));

    let alice = &users[position("alice")];
    assert_eq!(alice["displayName"], "Alice");
    assert_eq!(alice["role"], "guest");
    assert_eq!(users[position("bob")]["displayName"], "Bob");
}
