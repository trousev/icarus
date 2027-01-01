//! HTTP contract: what the panel and external clients see.
//!
//! `#[sqlx::test]` creates a temporary database itself, SeaORM applies the migrations.
//! So a live PostgreSQL is needed: locally `./script/test` starts one, in CI a service container.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::http::router;
use tower::ServiceExt;

use common::Fixture;

async fn get(fixture: &Fixture, uri: &str) -> Response {
    router(fixture.state.clone())
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn health_reports_database(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let response = get(&fixture, "/api/health").await;
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let health: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["db"], true);
    assert!(
        health["version"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert!(health.get("revision").is_some());
    assert!(
        health.get("docker").is_none() && health.get("users").is_none(),
        "the public health stays minimal: {health}"
    );
}

#[sqlx::test(migrations = false)]
async fn unknown_api_is_404(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let response = get(&fixture, "/api/nope").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = false)]
async fn unknown_v1_is_404(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let response = get(&fixture, "/v1/nope").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = false)]
async fn unknown_path_serves_panel(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let response = get(&fixture, "/chat/42").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "text/html");
}

#[sqlx::test(migrations = false)]
async fn json_api_is_compressed_when_accepted(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let request = Request::builder()
        .uri("/api/health")
        .header(header::ACCEPT_ENCODING, "gzip")
        .body(Body::empty())
        .unwrap();
    let response = router(fixture.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..2], &[0x1f, 0x8b], "gzip magic");
}

#[sqlx::test(migrations = false)]
async fn event_stream_is_not_compressed(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let request = Request::builder()
        .uri("/api/panel/events")
        .header(header::ACCEPT_ENCODING, "gzip")
        .body(Body::empty())
        .unwrap();
    let response = router(fixture.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
}
