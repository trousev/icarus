//! Service diagnostics: the admin payload, access control, failure states and cleanup safety.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::{
    entity::pi_instance,
    repo::{self, create_chat, start_instance},
};
use sea_orm::EntityTrait;
use serde_json::Value;
use tower::ServiceExt;

use common::Fixture;

async fn get(fixture: &Fixture, uri: &str) -> Response {
    icarus::http::router(fixture.state.clone())
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn json(response: Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn open_instance(fixture: &Fixture, login: &str, container: &str) -> pi_instance::Model {
    let user = repo::find_or_create_user(&fixture.db, login, login)
        .await
        .unwrap();
    let chat = create_chat(
        &fixture.db,
        user.id,
        &format!("conv-{login}"),
        "pi-session",
        None,
    )
    .await
    .unwrap();
    start_instance(
        &fixture.db,
        chat.id,
        user.id,
        container,
        &chat.pi_session_id,
    )
    .await
    .unwrap()
}

#[sqlx::test(migrations = false)]
async fn diagnostics_reports_the_minimum_and_no_secrets(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.state.pi.cleanup_stale(&fixture.db).await.unwrap();

    let response = get(&fixture, "/api/diagnostics").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = json(response).await;

    assert_eq!(body["ok"], true);
    assert!(
        body["version"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert!(body.get("revision").is_some());
    assert_eq!(body["db"]["ok"], true);
    assert_eq!(body["docker"]["ok"], true);
    assert_eq!(body["image"]["name"], "icarus-pi:test");
    assert_eq!(body["image"]["available"], true);
    assert_eq!(body["pi"]["limits"]["maxInstances"], 20);
    assert_eq!(body["pi"]["limits"]["maxPerUser"], 10);
    assert_eq!(body["pi"]["limits"]["idleTimeoutSeconds"], 3600);
    assert_eq!(body["pi"]["limits"]["watchdogIntervalSeconds"], 60);
    assert_eq!(body["startup"]["ok"], true);
    assert_eq!(body["startup"]["orphansRemoved"], 0);
    assert_eq!(body["startup"]["instancesStopped"], 0);
    assert_eq!(body["discrepancies"], serde_json::json!([]));
    assert!(
        !body.to_string().contains("sk-test"),
        "the key must never leak into diagnostics: {body}"
    );
}

#[sqlx::test(migrations = false)]
async fn diagnostics_is_admin_only(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_role = Some("user".to_owned());
    })
    .await;
    let response = get(&fixture, "/api/diagnostics").await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn diagnostics_reports_docker_and_image_failures(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture
        .runtime
        .set_list_error(Some("docker daemon is down"));
    fixture
        .runtime
        .set_image_error(Some("image icarus-pi:test not found"));

    let response = get(&fixture, "/api/diagnostics").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = json(response).await;
    assert_eq!(body["ok"], false);
    assert_eq!(body["docker"]["ok"], false);
    assert!(
        body["docker"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("daemon is down"))
    );
    assert_eq!(body["image"]["available"], false);
    assert!(
        body["image"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("not found"))
    );
}

#[sqlx::test(migrations = false)]
async fn diagnostics_lists_discrepancies_and_per_user_counts(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let prefix = fixture.state.pi.instance_prefix();
    let missing = format!("{prefix}missing");
    let orphan = format!("{prefix}orphan");
    let instance = open_instance(&fixture, "alice", &missing).await;
    fixture.runtime.add_container(&orphan, true);

    let response = get(&fixture, "/api/diagnostics").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = json(response).await;
    assert_eq!(body["ok"], false);
    assert_eq!(body["pi"]["openInstances"], 1);
    assert_eq!(body["pi"]["activeSessions"], 0);
    assert_eq!(body["pi"]["runningContainers"], 1);

    let discrepancies = body["discrepancies"].as_array().unwrap();
    assert!(discrepancies.iter().any(|item| {
        item["kind"] == "missing"
            && item["container"] == missing
            && item["chatId"] == instance.chat_id.to_string()
    }));
    assert!(
        discrepancies
            .iter()
            .any(|item| item["kind"] == "orphaned" && item["container"] == orphan)
    );
    let alice = body["users"]
        .as_array()
        .unwrap()
        .iter()
        .find(|user| user["login"] == "alice")
        .unwrap();
    assert_eq!(alice["activeInstances"], 1);
}

#[sqlx::test(migrations = false)]
async fn watchdog_removes_an_orphan_container(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let orphan = format!("{}orphan", fixture.state.pi.instance_prefix());
    fixture.runtime.add_container(&orphan, true);

    fixture.state.pi.watchdog_once(&fixture.db).await.unwrap();
    assert!(fixture.runtime.removed().contains(&orphan));
    let status = fixture.state.pi.watchdog_status();
    assert_eq!(status.last_ok, Some(true));
    assert!(status.last_run_at.is_some());
}

#[sqlx::test(migrations = false)]
async fn watchdog_ignores_containers_of_another_installation(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let foreign = "icarus-pi-anotherinstallation-orphan";
    fixture.runtime.add_container(foreign, true);

    fixture.state.pi.watchdog_once(&fixture.db).await.unwrap();
    assert!(
        !fixture.runtime.removed().contains(&foreign.to_owned()),
        "a watchdog must not touch another installation's container"
    );
}

#[sqlx::test(migrations = false)]
async fn cleanup_closes_rows_even_when_docker_is_down(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture
        .runtime
        .set_remove_orphans_error(Some("docker daemon is down"));
    let instance = open_instance(&fixture, "alice", "icarus-pi-old").await;

    let result = fixture.state.pi.cleanup_stale(&fixture.db).await;
    assert!(result.is_err());

    let row = pi_instance::Entity::find_by_id(instance.id)
        .one(&fixture.db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.stop_reason.as_deref(), Some("restart"));
    assert!(row.stopped_at.is_some());
    let startup = fixture.state.pi.startup_status();
    assert_eq!(startup.ok, Some(false));
    assert_eq!(startup.instances_stopped, 1);
    assert!(
        startup
            .error
            .as_deref()
            .is_some_and(|error| error.contains("container cleanup"))
    );
}

#[sqlx::test(migrations = false)]
async fn shutdown_stops_containers_and_rows(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let instance = open_instance(&fixture, "alice", "icarus-pi-live").await;
    fixture.runtime.add_container("icarus-pi-live", true);

    fixture.state.pi.shutdown(&fixture.db).await.unwrap();
    assert!(
        fixture
            .runtime
            .removed()
            .contains(&"icarus-pi-live".to_owned())
    );
    let row = pi_instance::Entity::find_by_id(instance.id)
        .one(&fixture.db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.stop_reason.as_deref(), Some("restart"));
    assert!(row.stopped_at.is_some());
}
