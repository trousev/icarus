//! Profile API: who is signed in, the avatar and the interface language.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::http::{AppState, router};
use serde_json::Value;
use tower::ServiceExt;

use common::Fixture;

async fn call(state: AppState, request: Request<Body>) -> Response {
    router(state).oneshot(request).await.unwrap()
}

async fn body(response: Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn profile(state: AppState) -> Value {
    let request = Request::builder()
        .uri("/api/profile")
        .body(Body::empty())
        .unwrap();
    let response = call(state, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await
}

async fn put_avatar(state: AppState, mime: &str, bytes: &[u8]) -> Response {
    let request = Request::builder()
        .method("PUT")
        .uri("/api/profile/avatar")
        .header(header::CONTENT_TYPE, mime)
        .body(Body::from(bytes.to_vec()))
        .unwrap();
    call(state, request).await
}

async fn get_avatar(state: AppState) -> Response {
    let request = Request::builder()
        .uri("/api/profile/avatar")
        .body(Body::empty())
        .unwrap();
    call(state, request).await
}

async fn delete_avatar(state: AppState) -> Response {
    let request = Request::builder()
        .method("DELETE")
        .uri("/api/profile/avatar")
        .body(Body::empty())
        .unwrap();
    call(state, request).await
}

async fn patch_profile(state: AppState, body: &str) -> Response {
    patch_profile_as(state, None, body).await
}

async fn patch_profile_as(state: AppState, user: Option<&str>, body: &str) -> Response {
    let mut builder = Request::builder()
        .method("PATCH")
        .uri("/api/profile")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(user) = user {
        builder = builder.header("Remote-User", user);
    }
    let request = builder.body(Body::from(body.to_owned())).unwrap();
    call(state, request).await
}

#[sqlx::test(migrations = false)]
async fn profile_names_the_signed_in_person(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let profile = profile(fixture.state.clone()).await;

    assert_eq!(profile["login"], "local");
    assert_eq!(profile["displayName"], "local");
    assert_eq!(profile["role"], "admin");
    assert_eq!(profile["telegram"], Value::Null);
    assert_eq!(profile["botLanguage"], "ru");
    assert_eq!(profile["uiLanguage"], "ru");
    assert_eq!(profile["timezone"], "UTC");
    assert_eq!(profile["timezoneSet"], false);
    assert_eq!(profile["avatarUrl"], Value::Null);
}

#[sqlx::test(migrations = false)]
async fn avatar_is_uploaded_served_and_removed(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let png = b"\x89PNG\r\n\x1a\nnot-really-a-png";

    let response = put_avatar(fixture.state.clone(), "image/png", png).await;
    assert_eq!(response.status(), StatusCode::OK);
    let profile = body(response).await;
    let url = profile["avatarUrl"].as_str().unwrap();
    assert!(url.starts_with("/api/profile/avatar?v="));
    let id = profile["id"].as_str().unwrap();

    let response = get_avatar(fixture.state.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(bytes.as_ref(), png);
    assert!(fixture.data_dir.join("avatars").join(id).exists());

    let response = delete_avatar(fixture.state.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["avatarUrl"], Value::Null);
    assert_eq!(
        get_avatar(fixture.state.clone()).await.status(),
        StatusCode::NOT_FOUND
    );
    assert!(!fixture.data_dir.join("avatars").join(id).exists());
}

#[sqlx::test(migrations = false)]
async fn avatar_must_be_an_image(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;

    let response = put_avatar(fixture.state.clone(), "text/plain", b"hello").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = put_avatar(fixture.state.clone(), "image/svg+xml", b"<svg/>").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = false)]
async fn avatar_is_limited_to_two_megabytes(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let bytes = vec![0_u8; 2 * 1024 * 1024 + 1];

    let response = put_avatar(fixture.state.clone(), "image/png", &bytes).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[sqlx::test(migrations = false)]
async fn interface_language_is_saved(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;

    let response = patch_profile(fixture.state.clone(), r#"{"uiLanguage":"en"}"#).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["uiLanguage"], "en");
    assert_eq!(profile(fixture.state.clone()).await["uiLanguage"], "en");
}

#[sqlx::test(migrations = false)]
async fn interface_language_is_validated(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;

    let response = patch_profile(fixture.state.clone(), r#"{"uiLanguage":"de"}"#).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(profile(fixture.state.clone()).await["uiLanguage"], "ru");
}

#[sqlx::test(migrations = false)]
async fn timezone_is_saved_and_validated(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;

    let response = patch_profile(fixture.state.clone(), r#"{"timezone":"Europe/Dublin"}"#).await;
    assert_eq!(response.status(), StatusCode::OK);
    let saved = body(response).await;
    assert_eq!(saved["timezone"], "Europe/Dublin");
    assert_eq!(saved["timezoneSet"], true);
    let current = profile(fixture.state.clone()).await;
    assert_eq!(current["timezone"], "Europe/Dublin");
    assert_eq!(current["timezoneSet"], true);

    let response = patch_profile(fixture.state.clone(), r#"{"timezone":"Mars/Olympus"}"#).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        profile(fixture.state.clone()).await["timezone"],
        "Europe/Dublin"
    );

    // An empty value clears it: the effective zone falls back to UTC and auto-detection runs again.
    let response = patch_profile(fixture.state.clone(), r#"{"timezone":""}"#).await;
    assert_eq!(response.status(), StatusCode::OK);
    let cleared = body(response).await;
    assert_eq!(cleared["timezone"], "UTC");
    assert_eq!(cleared["timezoneSet"], false);
}

#[sqlx::test(migrations = false)]
async fn the_old_config_timezone_is_the_fallback_until_a_profile_sets_one(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.default_timezone = Some("Europe/Dublin".to_owned());
    })
    .await;
    let current = profile(fixture.state.clone()).await;
    assert_eq!(current["timezone"], "Europe/Dublin");
    assert_eq!(current["timezoneSet"], false);

    let response = patch_profile(fixture.state.clone(), r#"{"timezone":"Asia/Tokyo"}"#).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["timezone"], "Asia/Tokyo");
}

#[sqlx::test(migrations = false)]
async fn bot_language_is_saved_and_validated(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;

    let response = patch_profile(fixture.state.clone(), r#"{"botLanguage":"en"}"#).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["botLanguage"], "en");
    assert_eq!(profile(fixture.state.clone()).await["botLanguage"], "en");

    let response = patch_profile(fixture.state.clone(), r#"{"botLanguage":"de"}"#).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(profile(fixture.state.clone()).await["botLanguage"], "en");
}

#[sqlx::test(migrations = false)]
async fn telegram_username_is_saved_and_cannot_be_shared(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;

    let response = patch_profile(
        fixture.state.clone(),
        r#"{"telegram":"@Alice_TG","botLanguage":"en"}"#,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let saved = body(response).await;
    assert_eq!(saved["telegram"], "alice_tg");
    assert_eq!(saved["botLanguage"], "en");

    let other = icarus::repo::find_or_create_user(&fixture.db, "bob", "Bob")
        .await
        .unwrap();
    icarus::repo::set_user_role(&fixture.db, other.id, "user")
        .await
        .unwrap();
    let response = patch_profile_as(
        fixture.state.clone(),
        Some("bob"),
        r#"{"telegram":"@ALICE_TG"}"#,
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = patch_profile(fixture.state.clone(), r#"{"telegram":"@bad name"}"#).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = patch_profile(fixture.state.clone(), r#"{"telegram":""}"#).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["telegram"], Value::Null);
}
