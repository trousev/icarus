//! Cross-chat panel bulletin: snapshot, live event delivery, reconnect cursor and user isolation.

mod common;

use std::time::Duration;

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

async fn create_chat(state: &AppState, user: &str, title: &str) -> Uuid {
    let response = call(
        state.clone(),
        "POST",
        "/api/chats",
        Some(user),
        Some(json!({ "title": title })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    body(response).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

struct Sse {
    body: Body,
    buffer: String,
}

impl Sse {
    async fn connect(state: AppState, user: &str, cursor: Option<&str>) -> Sse {
        let mut request = Request::builder().method("GET").uri("/api/panel/events");
        request = request.header("Remote-User", user);
        if let Some(cursor) = cursor {
            request = request.header("Last-Event-ID", cursor);
        }
        let response = router(state)
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        Sse {
            body: response.into_body(),
            buffer: String::new(),
        }
    }

    async fn next(&mut self) -> Value {
        loop {
            if let Some(boundary) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..boundary + 2).collect();
                for line in block.lines() {
                    if let Some(data) = line.strip_prefix("data: ") {
                        return serde_json::from_str(data).unwrap();
                    }
                }
                continue;
            }
            let frame = tokio::time::timeout(Duration::from_secs(5), self.body.frame())
                .await
                .expect("the event did not arrive in time")
                .expect("the event stream ended")
                .expect("the event frame failed");
            if let Ok(data) = frame.into_data() {
                self.buffer.push_str(&String::from_utf8_lossy(&data));
            }
        }
    }

    async fn expect_quiet(&mut self, wait: Duration) {
        let frame = tokio::time::timeout(wait, self.body.frame()).await;
        assert!(frame.is_err(), "a foreign event leaked into this stream");
    }
}

fn kinds(value: &Value) -> String {
    value["type"].as_str().unwrap_or_default().to_owned()
}

#[sqlx::test(migrations = false)]
async fn guest_cannot_read_snapshot_or_bulletin(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;
    let state = fixture.state.clone();
    signed_in(&fixture, "newcomer", "guest").await;

    for uri in ["/api/panel/status", "/api/panel/events"] {
        let response = call(state.clone(), "GET", uri, Some("newcomer"), None).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "GET {uri}");
    }
    let anonymous = call(state, "GET", "/api/panel/status", None, None).await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = false)]
async fn snapshot_and_live_events_cover_sidebar_changes(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;
    let state = fixture.state.clone();
    signed_in(&fixture, "alice", "user").await;
    signed_in(&fixture, "bob", "user").await;

    let mut alice = Sse::connect(state.clone(), "alice", None).await;
    let snapshot = alice.next().await;
    assert_eq!(kinds(&snapshot), "snapshot");
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 0);
    let first_cursor = snapshot["cursor"].as_str().unwrap().to_owned();

    let mut bob = Sse::connect(state.clone(), "bob", None).await;
    assert_eq!(kinds(&bob.next().await), "snapshot");

    let id = create_chat(&state, "alice", "Original").await;
    let created = alice.next().await;
    assert_eq!(kinds(&created), "created");
    assert_eq!(created["item"]["id"], id.to_string());

    // A title edit is announced as its own event.
    let renamed = call(
        state.clone(),
        "PATCH",
        &format!("/api/chats/{id}"),
        Some("alice"),
        Some(json!({ "title": "Renamed" })),
    )
    .await;
    assert_eq!(renamed.status(), StatusCode::OK);
    let title = alice.next().await;
    assert_eq!(kinds(&title), "title");
    assert_eq!(title["item"]["title"], "Renamed");

    // A folder creation announces both the folder and the item's new placement.
    let folder = call(
        state.clone(),
        "POST",
        "/api/folders",
        Some("alice"),
        Some(json!({ "name": "Work", "itemId": id.to_string() })),
    )
    .await;
    assert_eq!(folder.status(), StatusCode::CREATED);
    let folder_id = body(folder).await["id"].as_str().unwrap().to_owned();
    let mut saw_folder = false;
    let mut saw_placement = false;
    for _ in 0..2 {
        let event = alice.next().await;
        match kinds(&event).as_str() {
            "folder_created" => {
                assert_eq!(event["folder"]["name"], "Work");
                saw_folder = true;
            }
            "folder" => {
                assert_eq!(event["item"]["folderId"], folder_id);
                saw_placement = true;
            }
            other => panic!("unexpected event {other}: {event}"),
        }
    }
    assert!(saw_folder && saw_placement);

    // Pin and archive are owner layout changes too.
    let pinned = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{id}"),
        Some("alice"),
        Some(json!({ "pinned": true })),
    )
    .await;
    assert_eq!(pinned.status(), StatusCode::OK);
    assert_eq!(kinds(&alice.next().await), "pinned");

    let archived = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{id}"),
        Some("alice"),
        Some(json!({ "archived": true })),
    )
    .await;
    assert_eq!(archived.status(), StatusCode::OK);
    assert_eq!(kinds(&alice.next().await), "archived");

    // Bob never saw any of Alice's events.
    bob.expect_quiet(Duration::from_millis(150)).await;

    // A reconnect with a valid cursor replays the missed tail instead of resending the snapshot.
    let mut resumed = Sse::connect(state.clone(), "alice", Some(&first_cursor)).await;
    let replayed = resumed.next().await;
    assert_eq!(
        kinds(&replayed),
        "created",
        "resume must replay from the cursor"
    );
    assert_eq!(replayed["item"]["id"], id.to_string());

    // An unknown cursor (for example after a restart) falls back to a fresh snapshot.
    let mut stale = Sse::connect(state.clone(), "alice", Some("old-epoch:1")).await;
    let fresh = stale.next().await;
    assert_eq!(kinds(&fresh), "snapshot");
    assert_eq!(fresh["items"].as_array().unwrap().len(), 1);
    assert_eq!(fresh["items"][0]["title"], "Renamed");
}

#[sqlx::test(migrations = false)]
async fn snapshot_event_is_paginated_like_the_sidebar(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;
    let state = fixture.state.clone();
    signed_in(&fixture, "alice", "user").await;
    let pinned = create_chat(&state, "alice", "Pinned").await;
    let pinned = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{pinned}"),
        Some("alice"),
        Some(json!({ "pinned": true })),
    )
    .await;
    assert_eq!(pinned.status(), StatusCode::OK);
    let archived = create_chat(&state, "alice", "Archived").await;
    let archived = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{archived}"),
        Some("alice"),
        Some(json!({ "archived": true })),
    )
    .await;
    assert_eq!(archived.status(), StatusCode::OK);
    for index in 0..31 {
        create_chat(&state, "alice", &format!("Chat {index}")).await;
    }

    let mut stream = Sse::connect(state, "alice", None).await;
    let snapshot = stream.next().await;
    assert_eq!(kinds(&snapshot), "snapshot");
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 30);
    assert!(snapshot["nextCursor"].is_string());
    assert_eq!(snapshot["pinnedCount"], 1);
    assert_eq!(snapshot["archivedCount"], 1);
}

#[sqlx::test(migrations = false)]
async fn a_turn_announces_working_and_unread(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let state = fixture.state.clone();
    let id = create_chat(&state, "local", "Busy chat").await;
    let mut stream = Sse::connect(state.clone(), "local", None).await;
    let snapshot = stream.next().await;
    assert_eq!(kinds(&snapshot), "snapshot");
    assert_eq!(snapshot["items"][0]["working"], false);

    let send_state = state.clone();
    let turn = tokio::spawn(async move {
        let response = call(
            send_state,
            "POST",
            &format!("/api/chats/{id}/messages"),
            Some("local"),
            Some(json!({ "text": "hello" })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let _ = response.into_body().collect().await;
    });

    let mut saw_working = false;
    let mut saw_unread = false;
    for _ in 0..2 {
        let event = stream.next().await;
        match kinds(&event).as_str() {
            "working" => {
                assert_eq!(event["item"]["working"], true);
                saw_working = true;
            }
            "unread" => {
                assert_eq!(event["item"]["working"], false);
                assert_eq!(event["item"]["unread"], true);
                saw_unread = true;
            }
            other => panic!("unexpected event {other}: {event}"),
        }
    }
    assert!(saw_working && saw_unread);
    turn.await.unwrap();

    let read = call(
        state.clone(),
        "POST",
        &format!("/api/chats/{id}/read"),
        Some("local"),
        None,
    )
    .await;
    assert_eq!(read.status(), StatusCode::NO_CONTENT);
    let cleared = stream.next().await;
    assert_eq!(kinds(&cleared), "unread");
    assert_eq!(cleared["item"]["unread"], false);

    let already_read = call(
        state.clone(),
        "POST",
        &format!("/api/chats/{id}/read"),
        Some("local"),
        None,
    )
    .await;
    assert_eq!(already_read.status(), StatusCode::NO_CONTENT);
    stream.expect_quiet(Duration::from_millis(200)).await;
}

#[sqlx::test(migrations = false)]
async fn shared_viewers_get_title_but_not_owner_layout(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;
    let state = fixture.state.clone();
    signed_in(&fixture, "alice", "user").await;
    let bob = signed_in(&fixture, "bob", "user").await;
    let id = create_chat(&state, "alice", "Shared").await;

    let grant = call(
        state.clone(),
        "POST",
        &format!("/api/access/chat/{id}/grants"),
        Some("alice"),
        Some(json!({
            "subjectKind": "user",
            "subjectId": bob.to_string(),
            "role": "viewer",
        })),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);

    let mut bob_stream = Sse::connect(state.clone(), "bob", None).await;
    let snapshot = bob_stream.next().await;
    assert_eq!(kinds(&snapshot), "snapshot");
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["items"][0]["pinned"], false);

    let pinned = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{id}"),
        Some("alice"),
        Some(json!({ "pinned": true, "title": "Shared again" })),
    )
    .await;
    assert_eq!(pinned.status(), StatusCode::OK);

    // Bob gets the title, with the owner's pin projection cleared, and no pin event.
    let title = bob_stream.next().await;
    assert_eq!(kinds(&title), "title");
    assert_eq!(title["item"]["title"], "Shared again");
    assert_eq!(title["item"]["pinned"], false);
    bob_stream.expect_quiet(Duration::from_millis(150)).await;
}

#[sqlx::test(migrations = false)]
async fn shared_viewer_layout_events_are_private(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;
    let state = fixture.state.clone();
    signed_in(&fixture, "alice", "user").await;
    let bob = signed_in(&fixture, "bob", "user").await;
    let id = create_chat(&state, "alice", "Shared").await;
    let grant = call(
        state.clone(),
        "POST",
        &format!("/api/access/chat/{id}/grants"),
        Some("alice"),
        Some(json!({
            "subjectKind": "user",
            "subjectId": bob.to_string(),
            "role": "viewer",
        })),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);

    let mut alice_stream = Sse::connect(state.clone(), "alice", None).await;
    let alice_snapshot = alice_stream.next().await;
    assert_eq!(kinds(&alice_snapshot), "snapshot");
    assert_eq!(alice_snapshot["items"][0]["sharedWithMe"], false);
    let mut bob_stream = Sse::connect(state.clone(), "bob", None).await;
    let bob_snapshot = bob_stream.next().await;
    assert_eq!(kinds(&bob_snapshot), "snapshot");
    assert_eq!(bob_snapshot["items"][0]["sharedWithMe"], true);

    let pinned = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        Some(json!({ "pinned": true })),
    )
    .await;
    assert_eq!(pinned.status(), StatusCode::OK);
    let event = bob_stream.next().await;
    assert_eq!(kinds(&event), "pinned");
    assert_eq!(event["item"]["pinned"], true);
    assert_eq!(event["item"]["sharedWithMe"], true);
    alice_stream.expect_quiet(Duration::from_millis(150)).await;

    let archived = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        Some(json!({ "archived": true })),
    )
    .await;
    assert_eq!(archived.status(), StatusCode::OK);
    let event = bob_stream.next().await;
    assert_eq!(kinds(&event), "archived");
    assert_eq!(event["item"]["archived"], true);
    assert_eq!(event["item"]["sharedWithMe"], true);
    alice_stream.expect_quiet(Duration::from_millis(150)).await;

    let alice_view = call(
        state.clone(),
        "GET",
        &format!("/api/panel/items/{id}"),
        Some("alice"),
        None,
    )
    .await;
    let alice_view = body(alice_view).await;
    assert_eq!(alice_view["pinned"], false);
    assert_eq!(alice_view["archived"], false);
}

#[sqlx::test(migrations = false)]
async fn access_changes_resync_connected_viewers(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;
    let state = fixture.state.clone();
    signed_in(&fixture, "alice", "user").await;
    let bob = signed_in(&fixture, "bob", "user").await;

    let mut bob_stream = Sse::connect(state.clone(), "bob", None).await;
    let snapshot = bob_stream.next().await;
    assert_eq!(kinds(&snapshot), "snapshot");
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 0);

    let id = create_chat(&state, "alice", "Private").await;
    let grant = call(
        state.clone(),
        "POST",
        &format!("/api/access/chat/{id}/grants"),
        Some("alice"),
        Some(json!({
            "subjectKind": "user",
            "subjectId": bob.to_string(),
            "role": "viewer",
        })),
    )
    .await;
    assert_eq!(grant.status(), StatusCode::OK);
    assert_eq!(kinds(&bob_stream.next().await), "resync");

    let revoke = call(
        state.clone(),
        "DELETE",
        &format!("/api/access/chat/{id}/grants/user/{bob}"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(revoke.status(), StatusCode::OK);
    assert_eq!(kinds(&bob_stream.next().await), "resync");
}
