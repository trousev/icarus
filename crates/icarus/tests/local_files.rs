//! Local files in chat: safe roots, headers, ACLs and the shared resolver.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::http::{AppState, router};
use icarus::repo;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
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

async fn bytes(response: Response) -> Vec<u8> {
    response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec()
}

async fn json_body(response: Response) -> Value {
    serde_json::from_slice(&bytes(response).await).unwrap_or(Value::Null)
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

fn encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn uri(route: &str, path: &str) -> String {
    format!("{route}?path={}", encode(path))
}

#[sqlx::test(migrations = false)]
async fn workspace_images_and_files_are_served_safely(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;
    let state = fixture.state.clone();
    let alice = signed_in(&fixture, "alice", "user").await;
    signed_in(&fixture, "bob", "user").await;
    signed_in(&fixture, "guest", "guest").await;
    let workspace = fixture.user_workspace(alice);
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("chart.png"), b"png-bytes").unwrap();
    std::fs::write(workspace.join("report.txt"), b"quarterly report").unwrap();
    std::fs::write(workspace.join("empty.txt"), b"").unwrap();
    std::fs::write(workspace.join("logo.svg"), b"<svg onload=alert(1)></svg>").unwrap();
    std::fs::write(workspace.join("page.html"), b"<script>alert(1)</script>").unwrap();
    let secret = fixture.data_dir.join("outside-secret.txt");
    std::fs::write(&secret, b"not yours").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, workspace.join("escape.png")).unwrap();

    // Raster image: inline with the safe headers.
    let response = call(
        state.clone(),
        "GET",
        &uri("/api/chat/image", "/workspace/chart.png"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(response.headers()[header::CONTENT_DISPOSITION], "inline");
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, max-age=300"
    );
    assert!(
        response.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("sandbox")
    );
    assert_eq!(bytes(response).await, b"png-bytes");

    // Old plural workspace paths map to the one remaining workspace.
    let old = call(
        state.clone(),
        "GET",
        &uri("/api/chat/image", "/workspaces/talk/chart.png"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(old.status(), StatusCode::OK);

    // Any file downloads as an attachment, never inline.
    let response = call(
        state.clone(),
        "GET",
        &uri("/api/chat/file", "/workspace/report.txt"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert!(
        response.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("attachment; filename=\"report.txt\"")
    );
    assert_eq!(bytes(response).await, b"quarterly report");

    // A zero-byte workspace file is still a valid, downloadable file.
    let response = call(
        state.clone(),
        "GET",
        &uri("/api/chat/file", "/workspace/empty.txt"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(bytes(response).await.is_empty());
    let meta = call(
        state.clone(),
        "GET",
        &uri("/api/chat/file/meta", "/workspace/empty.txt"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(meta.status(), StatusCode::OK);
    assert_eq!(json_body(meta).await["size"], 0);

    // Metadata for the panel chip.
    let meta = call(
        state.clone(),
        "GET",
        &uri("/api/chat/file/meta", "/workspace/chart.png"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(meta.status(), StatusCode::OK);
    let meta = json_body(meta).await;
    assert_eq!(meta["kind"], "image");
    assert_eq!(meta["name"], "chart.png");
    assert_eq!(meta["size"], 9);

    // SVG/HTML never render inline, even through the image endpoint; as files they are
    // octet-stream downloads and are marked active.
    for name in ["/workspace/logo.svg", "/workspace/page.html"] {
        let image = call(
            state.clone(),
            "GET",
            &uri("/api/chat/image", name),
            Some("alice"),
            None,
        )
        .await;
        assert_eq!(image.status(), StatusCode::NOT_FOUND, "{name}");
        let file = call(
            state.clone(),
            "GET",
            &uri("/api/chat/file", name),
            Some("alice"),
            None,
        )
        .await;
        assert_eq!(file.status(), StatusCode::OK);
        assert_eq!(
            file.headers()[header::CONTENT_TYPE],
            "application/octet-stream"
        );
        let meta = call(
            state.clone(),
            "GET",
            &uri("/api/chat/file/meta", name),
            Some("alice"),
            None,
        )
        .await;
        let meta = json_body(meta).await;
        assert_eq!(meta["kind"], "file");
        assert_eq!(meta["active"], true);
    }

    // Traversal, absolute foreign paths, symlinks escaping the workspace and unknown roots fail.
    for path in [
        "/workspace/../outside-secret.txt",
        "/workspace/%2e%2e/outside-secret.txt",
        "/workspace/escape.png",
        "/etc/passwd",
        &secret.to_string_lossy(),
        "/workspace/missing.png",
    ] {
        let response = call(
            state.clone(),
            "GET",
            &uri("/api/chat/file", path),
            Some("alice"),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }

    // Another person cannot read Alice's workspace; guests are refused outright.
    let foreign = call(
        state.clone(),
        "GET",
        &uri("/api/chat/file", "/workspace/report.txt"),
        Some("bob"),
        None,
    )
    .await;
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);
    let guest = call(
        state,
        "GET",
        &uri("/api/chat/file", "/workspace/report.txt"),
        Some("guest"),
        None,
    )
    .await;
    assert_eq!(guest.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = false)]
async fn attachments_follow_chat_access(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;
    let state = fixture.state.clone();
    signed_in(&fixture, "alice", "user").await;
    let bob = signed_in(&fixture, "bob", "user").await;
    let created = call(
        state.clone(),
        "POST",
        "/api/chats",
        Some("alice"),
        Some(json!({ "title": "Shared attachment" })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let chat_id: Uuid = json_body(created).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let attachment = icarus::channel::store_attachment(
        &fixture.state,
        chat_id,
        "photo.png",
        "image/png",
        b"attachment-png",
    )
    .await
    .unwrap();
    let path = format!("/sessions/uploads/{}", attachment.id);

    let owner = call(
        state.clone(),
        "GET",
        &uri("/api/chat/image", &path),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(owner.status(), StatusCode::OK);
    assert_eq!(bytes(owner).await, b"attachment-png");

    let stranger = call(
        state.clone(),
        "GET",
        &uri("/api/chat/image", &path),
        Some("bob"),
        None,
    )
    .await;
    assert_eq!(stranger.status(), StatusCode::NOT_FOUND);

    let grant = call(
        state.clone(),
        "POST",
        &format!("/api/access/chat/{chat_id}/grants"),
        Some("alice"),
        Some(json!({ "subjectKind": "user", "subjectId": bob.to_string(), "role": "viewer" })),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let viewer = call(
        state,
        "GET",
        &uri("/api/chat/file/meta", &path),
        Some("bob"),
        None,
    )
    .await;
    assert_eq!(viewer.status(), StatusCode::OK);
    assert_eq!(json_body(viewer).await["name"], "photo.png");
}

#[sqlx::test(migrations = false)]
async fn artifacts_are_served_from_the_bundle_through_the_acl(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;
    let state = fixture.state.clone();
    fixture.enable("artifact").await;
    signed_in(&fixture, "alice", "user").await;
    signed_in(&fixture, "bob", "user").await;

    let created = call(
        state.clone(),
        "POST",
        "/api/plugins/artifact/data/artifacts",
        Some("alice"),
        Some(json!({ "title": "Report" })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let item_id: Uuid = json_body(created).await["itemId"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let row = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            format!("select id from plugin_artifact.artifact where item_id = '{item_id}'"),
        ))
        .await
        .unwrap()
        .unwrap();
    let artifact_id: Uuid = row.try_get("", "id").unwrap();
    fixture
        .db
        .execute_unprepared(&format!(
            "update plugin_artifact.artifact set html = '<h1>Report</h1>',
             files = '{{\"chart.png\":\"png-artifact\"}}'::jsonb where id = '{artifact_id}'"
        ))
        .await
        .unwrap();

    let index_path = format!("/workspace/artifacts/{artifact_id}/index.html");
    let chart_path = format!("/workspace/artifacts/{artifact_id}/chart.png");

    let owner_index = call(
        state.clone(),
        "GET",
        &uri("/api/chat/file/meta", &index_path),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(owner_index.status(), StatusCode::OK);
    let owner_index = json_body(owner_index).await;
    assert_eq!(owner_index["kind"], "file");
    assert_eq!(owner_index["active"], true);

    let owner_chart = call(
        state.clone(),
        "GET",
        &uri("/api/chat/image", &chart_path),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(owner_chart.status(), StatusCode::OK);
    assert_eq!(bytes(owner_chart).await, b"png-artifact");

    // A stranger sees neither the artifact nor its files.
    for route in ["/api/chat/image", "/api/chat/file", "/api/chat/file/meta"] {
        let response = call(
            state.clone(),
            "GET",
            &uri(route, &chart_path),
            Some("bob"),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{route}");
    }

    // Sharing the artifact grants reading its published files; revoking takes that away.
    let bob_id = repo::find_or_create_user(&fixture.db, "bob", "bob")
        .await
        .unwrap()
        .id;
    let grant = call(
        state.clone(),
        "POST",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/access/grants"),
        Some("alice"),
        Some(json!({ "subjectKind": "user", "subjectId": bob_id.to_string(), "role": "viewer" })),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    let shared = call(
        state.clone(),
        "GET",
        &uri("/api/chat/image", &chart_path),
        Some("bob"),
        None,
    )
    .await;
    assert_eq!(shared.status(), StatusCode::OK);

    let revoked = call(
        state,
        "DELETE",
        &format!("/api/plugins/artifact/data/artifacts/{item_id}/access/grants/user/{bob_id}"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(revoked.status(), StatusCode::OK);
    let after = call(
        fixture.state.clone(),
        "GET",
        &uri("/api/chat/file", &index_path),
        Some("bob"),
        None,
    )
    .await;
    assert_eq!(after.status(), StatusCode::NOT_FOUND);
}
