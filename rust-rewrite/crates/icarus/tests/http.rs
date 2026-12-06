//! Контракт HTTP: что видят панель и внешние клиенты.
//!
//! `#[sqlx::test]` сам создаёт временную базу, миграции накатывает SeaORM.
//! Поэтому нужен живой PostgreSQL: локально его поднимает `./script/test`, в CI — сервис-контейнер.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::http::{AppState, router};
use sea_orm::DatabaseConnection;
use tower::ServiceExt;

async fn get(db: DatabaseConnection, uri: &str) -> Response {
    router(AppState { db })
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn health_reports_database(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let response = get(db, "/api/health").await;
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let health: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["db"], true);
}

#[sqlx::test(migrations = false)]
async fn unknown_api_is_404(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let response = get(db, "/api/nope").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = false)]
async fn unknown_path_serves_panel(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let response = get(db, "/chat/42").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "text/html");
}
