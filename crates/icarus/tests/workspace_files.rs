//! Workspace file tree and preview: own workspace only, safe paths, lazy folders and previews.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::http::{AppState, router};
use icarus::repo;
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

use common::Fixture;

async fn call(state: AppState, method: &str, uri: &str, user: Option<&str>) -> Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(user) = user {
        builder = builder.header("Remote-User", user);
    }
    router(state)
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn json_body(response: Response) -> Value {
    let bytes = response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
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

fn files_uri(path: &str) -> String {
    format!("/api/workspace/files?path={}", encode(path))
}

fn file_uri(path: &str) -> String {
    format!("/api/workspace/file?path={}", encode(path))
}

#[sqlx::test(migrations = false)]
async fn workspace_tree_is_lazy_safe_and_private(pool: sqlx::PgPool) {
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
    std::fs::create_dir_all(workspace.join("docs")).unwrap();
    std::fs::create_dir_all(workspace.join("artifacts")).unwrap();
    std::fs::create_dir_all(workspace.join(".git")).unwrap();
    std::fs::create_dir_all(workspace.join("node_modules/pkg")).unwrap();
    std::fs::write(workspace.join("AGENTS.md"), "# Guide\n").unwrap();
    std::fs::write(workspace.join("notes.md"), "# Notes\n\nHello.").unwrap();
    std::fs::write(workspace.join("data.json"), "{\"ok\":true}").unwrap();
    std::fs::write(workspace.join("image.png"), b"png-bytes").unwrap();
    std::fs::write(workspace.join("artifacts/pic.png"), b"artifacts-png").unwrap();
    std::fs::write(workspace.join("my notes.md"), "# Spaced").unwrap();
    std::fs::write(workspace.join("binary.bin"), b"abc\0def").unwrap();
    std::fs::write(workspace.join("page.html"), "<script>alert(1)</script>").unwrap();
    std::fs::write(workspace.join("docs/guide.md"), "# Inner").unwrap();
    std::fs::write(workspace.join(".git/config"), "secret").unwrap();
    std::fs::write(workspace.join("node_modules/pkg/index.js"), "module").unwrap();
    let big = "a".repeat(300 * 1024);
    std::fs::write(workspace.join("big.txt"), &big).unwrap();
    let secret = fixture.data_dir.join("outside-secret.txt");
    std::fs::write(&secret, "not yours").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, workspace.join("escape.txt")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&fixture.data_dir, workspace.join("escape-dir")).unwrap();

    // Root listing: files first, folders after; clutter and symlinks are hidden.
    let response = call(state.clone(), "GET", &files_uri(""), Some("alice")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    let entries = body["entries"].as_array().unwrap();
    let names: Vec<&str> = entries
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"AGENTS.md"));
    assert!(names.contains(&"docs"));
    assert!(!names.contains(&".git"));
    assert!(!names.contains(&"node_modules"));
    assert!(!names.contains(&"escape.txt"));
    let first_dir = entries
        .iter()
        .position(|entry| entry["dir"] == true)
        .unwrap();
    let last_file = entries
        .iter()
        .rposition(|entry| entry["dir"] == false)
        .unwrap();
    assert!(last_file < first_dir);
    let docs = entries
        .iter()
        .find(|entry| entry["name"] == "docs")
        .unwrap();
    assert_eq!(docs["path"], "docs");
    assert_eq!(docs["kind"], "dir");
    let image = entries
        .iter()
        .find(|entry| entry["name"] == "image.png")
        .unwrap();
    assert_eq!(image["kind"], "image");
    assert_eq!(image["size"], 9);

    // A folder loads only when asked for.
    let response = call(state.clone(), "GET", &files_uri("docs"), Some("alice")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert_eq!(body["path"], "docs");
    let entries = body["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["name"], "guide.md");
    assert_eq!(entries[0]["path"], "docs/guide.md");

    // A filename with a leading-or-trailing space and a symlinked directory stay consistent.
    let spaced = call(
        state.clone(),
        "GET",
        &file_uri("my notes.md"),
        Some("alice"),
    )
    .await;
    assert_eq!(spaced.status(), StatusCode::OK);
    assert_eq!(json_body(spaced).await["text"], "# Spaced");
    let nested_link = call(
        state.clone(),
        "GET",
        &file_uri("escape-dir/outside-secret.txt"),
        Some("alice"),
    )
    .await;
    assert_eq!(nested_link.status(), StatusCode::NOT_FOUND);
    let hidden = call(
        state.clone(),
        "GET",
        &file_uri(".git/config"),
        Some("alice"),
    )
    .await;
    assert_eq!(hidden.status(), StatusCode::NOT_FOUND);

    // Workspace images are served by the workspace endpoint, including artifacts/.
    let image = call(
        state.clone(),
        "GET",
        &format!("/api/workspace/image?path={}", encode("artifacts/pic.png")),
        Some("alice"),
    )
    .await;
    assert_eq!(image.status(), StatusCode::OK);
    assert_eq!(image.headers()["content-type"], "image/png");
    let bytes = image.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], b"artifacts-png");

    // Download returns the bytes as an attachment, including files under artifacts/.
    let download = call(
        state.clone(),
        "GET",
        &format!("/api/workspace/download?path={}", encode("my notes.md")),
        Some("alice"),
    )
    .await;
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(
        download.headers()["content-type"],
        "application/octet-stream"
    );
    assert_eq!(
        download.headers()["content-disposition"],
        "attachment; filename=\"my notes.md\"; filename*=UTF-8''my%20notes.md"
    );
    assert_eq!(download.headers()["x-content-type-options"], "nosniff");
    let bytes = download.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], b"# Spaced");
    let artifacts = call(
        state.clone(),
        "GET",
        &format!(
            "/api/workspace/download?path={}",
            encode("artifacts/pic.png")
        ),
        Some("alice"),
    )
    .await;
    assert_eq!(artifacts.status(), StatusCode::OK);
    let bytes = artifacts.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], b"artifacts-png");
    for path in [
        "",
        "docs",
        ".git/config",
        "escape.txt",
        "missing.txt",
        "../outside-secret.txt",
        "docs/../notes.md",
        "/etc/passwd",
    ] {
        let response = call(
            state.clone(),
            "GET",
            &format!("/api/workspace/download?path={}", encode(path)),
            Some("alice"),
        )
        .await;
        assert!(
            matches!(
                response.status(),
                StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND
            ),
            "{path}"
        );
    }
    let guest_download = call(
        state.clone(),
        "GET",
        &format!("/api/workspace/download?path={}", encode("my notes.md")),
        Some("guest"),
    )
    .await;
    assert_eq!(guest_download.status(), StatusCode::FORBIDDEN);
    let bob_download = call(
        state.clone(),
        "GET",
        &format!("/api/workspace/download?path={}", encode("my notes.md")),
        Some("bob"),
    )
    .await;
    assert_eq!(bob_download.status(), StatusCode::NOT_FOUND);

    // Access: guests get 403; another person has their own empty workspace.
    let response = call(state.clone(), "GET", &files_uri(""), Some("guest")).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = call(state.clone(), "GET", &files_uri(""), Some("bob")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert!(body["entries"].as_array().unwrap().is_empty());

    // Traversal and symlink escapes fail.
    for path in ["../alice", "docs/../notes.md", "/etc", "escape.txt"] {
        let response = call(state.clone(), "GET", &file_uri(path), Some("alice")).await;
        assert!(
            matches!(
                response.status(),
                StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND
            ),
            "{path}"
        );
    }
    let response = call(state.clone(), "GET", &files_uri(".."), Some("alice")).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = false)]
async fn previews_cover_text_markdown_image_binary_and_active_content(pool: sqlx::PgPool) {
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
    std::fs::create_dir_all(workspace.join("docs")).unwrap();
    std::fs::write(workspace.join("docs/guide.md"), "# Guide\n\nText.").unwrap();
    std::fs::write(workspace.join("data.json"), "{\"ok\":true}").unwrap();
    std::fs::write(workspace.join("image.png"), b"png-bytes").unwrap();
    std::fs::write(workspace.join("binary.bin"), b"abc\0def").unwrap();
    std::fs::write(workspace.join("page.html"), "<script>alert(1)</script>").unwrap();
    std::fs::write(workspace.join("big.txt"), "a".repeat(300 * 1024)).unwrap();
    let mut multibyte = "a".repeat(8191);
    multibyte.push('\u{0436}');
    multibyte.push_str("tail");
    std::fs::write(workspace.join("multibyte.txt"), multibyte).unwrap();

    let markdown = call(
        state.clone(),
        "GET",
        &file_uri("docs/guide.md"),
        Some("alice"),
    )
    .await;
    assert_eq!(markdown.status(), StatusCode::OK);
    let markdown = json_body(markdown).await;
    assert_eq!(markdown["kind"], "markdown");
    assert_eq!(markdown["name"], "guide.md");
    assert_eq!(markdown["path"], "docs/guide.md");
    assert_eq!(markdown["text"], "# Guide\n\nText.");
    assert_eq!(markdown["active"], false);
    assert_eq!(markdown["truncated"], false);

    let text =
        json_body(call(state.clone(), "GET", &file_uri("data.json"), Some("alice")).await).await;
    assert_eq!(text["kind"], "text");
    assert_eq!(text["text"], "{\"ok\":true}");

    let image =
        json_body(call(state.clone(), "GET", &file_uri("image.png"), Some("alice")).await).await;
    assert_eq!(image["kind"], "image");
    assert!(image["text"].is_null());
    assert_eq!(image["size"], 9);

    let binary =
        json_body(call(state.clone(), "GET", &file_uri("binary.bin"), Some("alice")).await).await;
    assert_eq!(binary["kind"], "binary");
    assert!(binary["text"].is_null());

    // Active content is never rendered: it comes back as source text with the active flag.
    let active =
        json_body(call(state.clone(), "GET", &file_uri("page.html"), Some("alice")).await).await;
    assert_eq!(active["kind"], "text");
    assert_eq!(active["active"], true);
    assert_eq!(active["text"], "<script>alert(1)</script>");

    let big =
        json_body(call(state.clone(), "GET", &file_uri("big.txt"), Some("alice")).await).await;
    assert_eq!(big["kind"], "text");
    assert_eq!(big["truncated"], true);
    assert_eq!(big["size"], 300 * 1024);
    assert_eq!(big["text"].as_str().unwrap().len(), 256 * 1024);

    // Folders cannot be previewed; guests and other people see nothing.
    let folder = call(state.clone(), "GET", &file_uri("docs"), Some("alice")).await;
    assert_eq!(folder.status(), StatusCode::NOT_FOUND);
    let guest = call(state.clone(), "GET", &file_uri("data.json"), Some("guest")).await;
    assert_eq!(guest.status(), StatusCode::FORBIDDEN);
    let bob = call(state.clone(), "GET", &file_uri("data.json"), Some("bob")).await;
    assert_eq!(bob.status(), StatusCode::NOT_FOUND);
}

async fn call_json(
    state: AppState,
    method: &str,
    uri: &str,
    user: Option<&str>,
    body: Value,
) -> Response {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("Content-Type", "application/json");
    if let Some(user) = user {
        builder = builder.header("Remote-User", user);
    }
    router(state)
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn files_and_folders_can_be_renamed_and_deleted_recursively(pool: sqlx::PgPool) {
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
    std::fs::create_dir_all(workspace.join("docs/deep")).unwrap();
    std::fs::write(workspace.join("notes.md"), "hello").unwrap();
    std::fs::write(workspace.join("other.md"), "other").unwrap();
    std::fs::write(workspace.join("docs/guide.md"), "guide").unwrap();
    std::fs::write(workspace.join("docs/deep/leaf.txt"), "leaf").unwrap();
    std::fs::create_dir_all(workspace.join(".git")).unwrap();
    std::fs::write(workspace.join(".git/config"), "secret").unwrap();
    let outside = fixture.data_dir.join("outside-dir");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep.txt"), "keep").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, workspace.join("escape-dir")).unwrap();

    // Rename a file: content follows the new name and the old path is gone.
    let response = call_json(
        state.clone(),
        "PATCH",
        &file_uri("notes.md"),
        Some("alice"),
        serde_json::json!({"name": "renamed.md"}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(!workspace.join("notes.md").exists());
    assert_eq!(
        std::fs::read_to_string(workspace.join("renamed.md")).unwrap(),
        "hello"
    );

    // Rename a folder: its descendants move with it.
    let response = call_json(
        state.clone(),
        "PATCH",
        &file_uri("docs"),
        Some("alice"),
        serde_json::json!({"name": "guides"}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(!workspace.join("docs").exists());
    assert_eq!(
        std::fs::read_to_string(workspace.join("guides/deep/leaf.txt")).unwrap(),
        "leaf"
    );

    // A rename onto an existing entry is refused and leaves both untouched.
    let response = call_json(
        state.clone(),
        "PATCH",
        &file_uri("renamed.md"),
        Some("alice"),
        serde_json::json!({"name": "other.md"}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        std::fs::read_to_string(workspace.join("renamed.md")).unwrap(),
        "hello"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("other.md")).unwrap(),
        "other"
    );

    // Invalid names, hidden paths, symlink escapes, guests and other people are refused.
    for name in [
        "",
        "..",
        "a/b",
        ".git",
        "node_modules",
        ".DS_Store",
        "bad\nname",
    ] {
        let response = call_json(
            state.clone(),
            "PATCH",
            &file_uri("renamed.md"),
            Some("alice"),
            serde_json::json!({"name": name}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{name:?}");
    }
    let response = call_json(
        state.clone(),
        "PATCH",
        &file_uri(".git/config"),
        Some("alice"),
        serde_json::json!({"name": "stolen"}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = call_json(
        state.clone(),
        "PATCH",
        &file_uri("escape-dir"),
        Some("alice"),
        serde_json::json!({"name": "escape2"}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = call_json(
        state.clone(),
        "PATCH",
        &file_uri("renamed.md"),
        Some("guest"),
        serde_json::json!({"name": "guest.md"}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = call_json(
        state.clone(),
        "PATCH",
        &file_uri("renamed.md"),
        Some("bob"),
        serde_json::json!({"name": "bob.md"}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // Delete a file and a whole folder; hidden paths, the root and symlinks stay protected.
    let response = call(
        state.clone(),
        "DELETE",
        &file_uri("other.md"),
        Some("alice"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(!workspace.join("other.md").exists());

    let response = call(state.clone(), "DELETE", &file_uri("guides"), Some("alice")).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(!workspace.join("guides").exists());

    for path in [".git/config", ".git", "", "escape-dir"] {
        let response = call(state.clone(), "DELETE", &file_uri(path), Some("alice")).await;
        assert!(
            matches!(
                response.status(),
                StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND
            ),
            "{path}"
        );
    }
    assert!(workspace.join(".git/config").exists());
    assert!(outside.join("keep.txt").exists());

    let response = call(
        state.clone(),
        "DELETE",
        &file_uri("renamed.md"),
        Some("guest"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = call(
        state.clone(),
        "DELETE",
        &file_uri("renamed.md"),
        Some("bob"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(workspace.join("renamed.md").exists());
}
