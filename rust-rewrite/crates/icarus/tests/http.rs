//! Контракт HTTP: что видят панель и внешние клиенты.
//!
//! `#[sqlx::test]` сам создаёт временную базу и прогоняет миграции, поэтому нужен живой
//! PostgreSQL. Локально его поднимает `./script/test`, в CI — сервис-контейнер.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::http::{AppState, router};
use tower::ServiceExt;

async fn get(pool: sqlx::PgPool, uri: &str) -> Response {
    router(AppState { pool })
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

#[sqlx::test]
async fn health_reports_database(pool: sqlx::PgPool) {
    let response = get(pool, "/api/health").await;
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let health: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["db"], true);
}

#[sqlx::test]
async fn unknown_api_is_404(pool: sqlx::PgPool) {
    let response = get(pool, "/api/nope").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn unknown_path_serves_panel(pool: sqlx::PgPool) {
    let response = get(pool, "/chat/42").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "text/html");
}
