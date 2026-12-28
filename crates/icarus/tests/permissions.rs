//! Object access: chats and artifacts shared with users, groups and registered people.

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

async fn create_chat(state: &AppState, user: &str) -> Uuid {
    let response = call(
        state.clone(),
        "POST",
        "/api/chats",
        Some(user),
        Some(json!({ "title": "Shared chat" })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    body(response).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

async fn grant(
    state: &AppState,
    kind: &str,
    id: Uuid,
    owner: &str,
    subject_kind: &str,
    subject_id: Option<Uuid>,
    role: &str,
) -> Response {
    call(
        state.clone(),
        "POST",
        &format!("/api/access/{kind}/{id}/grants"),
        Some(owner),
        Some(json!({
            "subjectKind": subject_kind,
            "subjectId": subject_id.map(|id| id.to_string()),
            "role": role,
        })),
    )
    .await
}

#[sqlx::test(migrations = false)]
async fn chats_have_owners_editors_viewers_and_general_access(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;
    let state = fixture.state.clone();
    signed_in(&fixture, "alice", "user").await;
    let bob = signed_in(&fixture, "bob", "user").await;
    let id = create_chat(&state, "alice").await;

    // The creator is the owner; a stranger cannot even see the chat.
    let access = call(
        state.clone(),
        "GET",
        &format!("/api/access/chat/{id}"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(access.status(), StatusCode::OK);
    let view = body(access).await;
    assert_eq!(view["scope"], "restricted");
    assert_eq!(view["generalRole"], "viewer");
    assert_eq!(view["entries"][0]["role"], "owner");
    assert_eq!(view["entries"][0]["isSelf"], true);
    assert_eq!(
        call(
            state.clone(),
            "GET",
            &format!("/api/chats/{id}"),
            Some("bob"),
            None
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        grant(&state, "chat", id, "bob", "user", Some(bob), "viewer")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    // A viewer reads and sees the chat in the list, but cannot write the object itself.
    // Sidebar layout (pin, archive, folders) is personal and allowed for any viewer.
    let response = grant(&state, "chat", id, "alice", "user", Some(bob), "viewer").await;
    assert_eq!(response.status(), StatusCode::OK);
    let view = body(response).await;
    assert_eq!(view["entries"].as_array().unwrap().len(), 2);
    assert_eq!(
        call(
            state.clone(),
            "GET",
            &format!("/api/chats/{id}"),
            Some("bob"),
            None
        )
        .await
        .status(),
        StatusCode::OK
    );
    let listed = call(state.clone(), "GET", "/api/chats", Some("bob"), None).await;
    assert_eq!(body(listed).await["items"].as_array().unwrap().len(), 1);
    let send = call(
        state.clone(),
        "POST",
        &format!("/api/chats/{id}/messages"),
        Some("bob"),
        Some(json!({ "text": "nope" })),
    )
    .await;
    assert_eq!(send.status(), StatusCode::FORBIDDEN);
    let rename = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        Some(json!({ "title": "Nope" })),
    )
    .await;
    assert_eq!(rename.status(), StatusCode::FORBIDDEN);
    let archive = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        Some(json!({ "archived": true })),
    )
    .await;
    assert_eq!(archive.status(), StatusCode::OK);
    let archived = body(archive).await;
    assert_eq!(archived["archived"], true);
    assert_eq!(archived["sharedWithMe"], true);
    // The owner's sidebar is untouched by Bob's archive.
    let alice_view = call(
        state.clone(),
        "GET",
        &format!("/api/panel/items/{id}"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(body(alice_view).await["archived"], false);
    call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        Some(json!({ "archived": false })),
    )
    .await;

    // An editor writes, including a message and a title change.
    assert_eq!(
        grant(&state, "chat", id, "alice", "user", Some(bob), "editor")
            .await
            .status(),
        StatusCode::OK
    );
    let rename = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        Some(json!({ "title": "Edited title" })),
    )
    .await;
    assert_eq!(rename.status(), StatusCode::OK);
    assert_eq!(body(rename).await["title"], "Edited title");
    let archive = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        Some(json!({ "archived": true })),
    )
    .await;
    assert_eq!(archive.status(), StatusCode::OK);
    let send = call(
        state.clone(),
        "POST",
        &format!("/api/chats/{id}/messages"),
        Some("bob"),
        Some(json!({ "text": "hello" })),
    )
    .await;
    assert_eq!(send.status(), StatusCode::OK);

    // Revoking removes access.
    let revoked = call(
        state.clone(),
        "DELETE",
        &format!("/api/access/chat/{id}/grants/user/{bob}"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(revoked.status(), StatusCode::OK);
    assert_eq!(
        call(
            state.clone(),
            "GET",
            &format!("/api/chats/{id}"),
            Some("bob"),
            None
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );

    // A group grant follows membership.
    let group = repo::create_group(&fixture.db, "Design").await.unwrap();
    repo::add_group_member(&fixture.db, group.id, bob)
        .await
        .unwrap();
    assert_eq!(
        grant(
            &state,
            "chat",
            id,
            "alice",
            "group",
            Some(group.id),
            "viewer"
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        call(
            state.clone(),
            "GET",
            &format!("/api/chats/{id}"),
            Some("bob"),
            None
        )
        .await
        .status(),
        StatusCode::OK
    );
    repo::remove_group_member(&fixture.db, group.id, bob)
        .await
        .unwrap();
    assert_eq!(
        call(
            state.clone(),
            "GET",
            &format!("/api/chats/{id}"),
            Some("bob"),
            None
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );

    // General access: registered people, then anonymous visitors.
    let members = call(
        state.clone(),
        "PUT",
        &format!("/api/access/chat/{id}/general"),
        Some("alice"),
        Some(json!({ "scope": "members", "role": "viewer" })),
    )
    .await;
    assert_eq!(members.status(), StatusCode::OK);
    assert_eq!(body(members).await["scope"], "members");
    assert_eq!(
        call(
            state.clone(),
            "GET",
            &format!("/api/chats/{id}"),
            Some("bob"),
            None
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_ne!(
        call(
            state.clone(),
            "GET",
            &format!("/api/chats/{id}"),
            None,
            None
        )
        .await
        .status(),
        StatusCode::OK
    );
    // Public links are disabled: neither a public scope nor an anonymous grant is accepted,
    // and an anonymous visitor never gets access.
    let public = call(
        state.clone(),
        "PUT",
        &format!("/api/access/chat/{id}/general"),
        Some("alice"),
        Some(json!({ "scope": "public", "role": "viewer" })),
    )
    .await;
    assert_eq!(public.status(), StatusCode::BAD_REQUEST);
    let anonymous_grant = grant(&state, "chat", id, "alice", "anonymous", None, "viewer").await;
    assert_eq!(anonymous_grant.status(), StatusCode::BAD_REQUEST);
    let anonymous = call(
        state.clone(),
        "GET",
        &format!("/api/chats/{id}"),
        None,
        None,
    )
    .await;
    assert_eq!(anonymous.status(), StatusCode::NOT_FOUND);

    // The owner cannot be removed or demoted through a grant.
    let remove_owner = call(
        state.clone(),
        "DELETE",
        &format!(
            "/api/access/chat/{id}/grants/user/{}",
            body(call(state.clone(), "GET", "/api/profile", Some("alice"), None).await).await["id"]
                .as_str()
                .unwrap()
        ),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(remove_owner.status(), StatusCode::BAD_REQUEST);
    let demote_owner = grant(&state, "chat", id, "alice", "user", Some(bob), "owner").await;
    assert_eq!(demote_owner.status(), StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = false)]
async fn archive_command_removes_own_access_to_shared_chat(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;
    let state = fixture.state.clone();
    signed_in(&fixture, "alice", "user").await;
    let bob = signed_in(&fixture, "bob", "user").await;
    repo::update_profile_fields(&fixture.db, bob, None, Some("en"), Some("en"), None)
        .await
        .unwrap();
    let id = create_chat(&state, "alice").await;
    assert_eq!(
        grant(&state, "chat", id, "alice", "user", Some(bob), "viewer")
            .await
            .status(),
        StatusCode::OK
    );
    let visible = call(
        state.clone(),
        "GET",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        None,
    )
    .await;
    assert_eq!(visible.status(), StatusCode::OK);

    let archived = call(
        state.clone(),
        "POST",
        "/api/commands",
        Some("bob"),
        Some(json!({ "chatId": id.to_string(), "text": "/archive" })),
    )
    .await;
    assert_eq!(archived.status(), StatusCode::OK);
    let archived = body(archived).await;
    assert_eq!(archived["handled"], true);
    assert_eq!(archived["failed"], false);
    assert_eq!(
        archived["text"],
        "Removed from your chats: your access to the shared conversation is gone."
    );
    assert_eq!(
        icarus::permissions::role_for(
            &fixture.db,
            "chat",
            id,
            icarus::permissions::Viewer::User(bob)
        )
        .await
        .unwrap(),
        None
    );
    let gone = call(
        state.clone(),
        "GET",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        None,
    )
    .await;
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);
    let owner_view = call(
        state.clone(),
        "GET",
        &format!("/api/panel/items/{id}"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(owner_view.status(), StatusCode::OK);

    // Re-sharing brings the chat back, even after the person left.
    assert_eq!(
        grant(&state, "chat", id, "alice", "user", Some(bob), "editor")
            .await
            .status(),
        StatusCode::OK
    );
    let back = call(
        state.clone(),
        "GET",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        None,
    )
    .await;
    assert_eq!(back.status(), StatusCode::OK);

    // Leaving also hides the chat from a general "all members" grant.
    assert_eq!(
        call(
            state.clone(),
            "PUT",
            &format!("/api/access/chat/{id}/general"),
            Some("alice"),
            Some(json!({ "scope": "members", "role": "viewer" })),
        )
        .await
        .status(),
        StatusCode::OK
    );
    let left = call(
        state.clone(),
        "POST",
        "/api/commands",
        Some("bob"),
        Some(json!({ "chatId": id.to_string(), "text": "/archive" })),
    )
    .await;
    assert_eq!(left.status(), StatusCode::OK);
    let gone = call(
        state.clone(),
        "GET",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        None,
    )
    .await;
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = false)]
async fn shared_sidebar_layout_is_per_user(pool: sqlx::PgPool) {
    let fixture = Fixture::with_config(pool, Vec::new(), |config| {
        config.panel_dev_user = None;
        config.panel_dev_role = None;
    })
    .await;
    let state = fixture.state.clone();
    signed_in(&fixture, "alice", "user").await;
    let bob = signed_in(&fixture, "bob", "user").await;
    let id = create_chat(&state, "alice").await;
    assert_eq!(
        grant(&state, "chat", id, "alice", "user", Some(bob), "viewer")
            .await
            .status(),
        StatusCode::OK
    );

    let alice_item = call(
        state.clone(),
        "GET",
        &format!("/api/panel/items/{id}"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(body(alice_item).await["sharedWithMe"], false);
    let bob_item = call(
        state.clone(),
        "GET",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        None,
    )
    .await;
    let bob_item = body(bob_item).await;
    assert_eq!(bob_item["sharedWithMe"], true);
    assert_eq!(bob_item["pinned"], false);
    assert_eq!(bob_item["archived"], false);
    assert_eq!(bob_item["folderId"], Value::Null);

    // Bob pins and archives the shared chat in his own sidebar.
    let pinned = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        Some(json!({ "pinned": true })),
    )
    .await;
    assert_eq!(pinned.status(), StatusCode::OK);
    let pinned = body(pinned).await;
    assert_eq!(pinned["pinned"], true);
    assert_eq!(pinned["sharedWithMe"], true);
    let alice_view = body(
        call(
            state.clone(),
            "GET",
            &format!("/api/panel/items/{id}"),
            Some("alice"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(alice_view["pinned"], false);

    let archived = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        Some(json!({ "archived": true })),
    )
    .await;
    assert_eq!(archived.status(), StatusCode::OK);
    let archived = body(archived).await;
    assert_eq!(archived["archived"], true);
    assert_eq!(archived["pinned"], true);
    let bob_live = call(state.clone(), "GET", "/api/chats", Some("bob"), None).await;
    let bob_live = body(bob_live).await;
    assert_eq!(bob_live["items"].as_array().unwrap().len(), 1);
    assert_eq!(bob_live["items"][0]["archived"], true);
    let bob_archived = call(
        state.clone(),
        "GET",
        "/api/chats?archived=true",
        Some("bob"),
        None,
    )
    .await;
    let bob_archived = body(bob_archived).await;
    assert_eq!(bob_archived["items"].as_array().unwrap().len(), 1);
    assert_eq!(bob_archived["items"][0]["archived"], true);
    let alice_active = call(state.clone(), "GET", "/api/chats", Some("alice"), None).await;
    let alice_active = body(alice_active).await;
    assert_eq!(alice_active["items"].as_array().unwrap().len(), 1);
    assert_eq!(alice_active["items"][0]["archived"], false);
    assert_eq!(alice_active["items"][0]["pinned"], false);

    // Bob restores it and puts it into his own folder; the folder unpins it.
    call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{id}"),
        Some("bob"),
        Some(json!({ "archived": false })),
    )
    .await;
    let folder = call(
        state.clone(),
        "POST",
        "/api/folders",
        Some("bob"),
        Some(json!({ "name": "Bob's folder", "itemId": id.to_string() })),
    )
    .await;
    assert_eq!(folder.status(), StatusCode::CREATED);
    let folder = body(folder).await;
    let folder_id = folder["id"].as_str().unwrap().to_owned();
    let bob_item = body(
        call(
            state.clone(),
            "GET",
            &format!("/api/panel/items/{id}"),
            Some("bob"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(bob_item["folderId"], folder_id);
    assert_eq!(bob_item["pinned"], false);
    let alice_view = body(
        call(
            state.clone(),
            "GET",
            &format!("/api/panel/items/{id}"),
            Some("alice"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(alice_view["folderId"], Value::Null);
    assert_eq!(alice_view["pinned"], false);
    let bob_folders = call(state.clone(), "GET", "/api/folders", Some("bob"), None).await;
    assert_eq!(body(bob_folders).await[0]["itemCount"], 1);

    // Revoking the grant hides the item, so the folder no longer counts it. Deleting the
    // folder clears the leftover state row without reporting a hidden item as moved.
    let revoked = call(
        state.clone(),
        "DELETE",
        &format!("/api/access/chat/{id}/grants/user/{bob}"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(revoked.status(), StatusCode::OK);
    let bob_folders = call(state.clone(), "GET", "/api/folders", Some("bob"), None).await;
    assert_eq!(body(bob_folders).await[0]["itemCount"], 0);
    let deleted = call(
        state.clone(),
        "DELETE",
        &format!("/api/folders/{folder_id}"),
        Some("bob"),
        None,
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);
    assert_eq!(body(deleted).await["movedChats"], 0);

    // Granting it again returns the item to "Shared With Me", clear of the deleted folder.
    assert_eq!(
        grant(&state, "chat", id, "alice", "user", Some(bob), "viewer")
            .await
            .status(),
        StatusCode::OK
    );
    let bob_item = body(
        call(
            state.clone(),
            "GET",
            &format!("/api/panel/items/{id}"),
            Some("bob"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(bob_item["folderId"], Value::Null);
    assert_eq!(bob_item["sharedWithMe"], true);
    assert_eq!(bob_item["pinned"], false);
}

#[sqlx::test(migrations = false)]
async fn artifacts_share_their_document_and_chat(pool: sqlx::PgPool) {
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
    let created = body(created).await;
    assert_eq!(created["role"], "owner");
    let item_id: Uuid = created["itemId"].as_str().unwrap().parse().unwrap();
    let chat_id: Uuid = created["chatId"].as_str().unwrap().parse().unwrap();
    let base = format!("/api/plugins/artifact/data/artifacts/{item_id}");

    // Bob sees neither the artifact nor its hidden chat until he is invited.
    let listed = call(
        state.clone(),
        "GET",
        "/api/plugins/artifact/data/artifacts",
        Some("bob"),
        None,
    )
    .await;
    assert_eq!(body(listed).await["artifacts"].as_array().unwrap().len(), 0);
    assert_eq!(
        call(state.clone(), "GET", &base, Some("bob"), None)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            state.clone(),
            "GET",
            &format!("/api/chats/{chat_id}"),
            Some("bob"),
            None
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );

    let access = call(
        state.clone(),
        "GET",
        &format!("{base}/access"),
        Some("alice"),
        None,
    )
    .await;
    assert_eq!(access.status(), StatusCode::OK);
    let view = body(access).await;
    assert_eq!(view["entries"][0]["role"], "owner");

    // A viewer reads the artifact and its chat but cannot edit either.
    let granted = call(
        state.clone(),
        "POST",
        &format!("{base}/access/grants"),
        Some("alice"),
        Some(json!({ "subjectKind": "user", "subjectId": repo::find_or_create_user(&fixture.db, "bob", "bob").await.unwrap().id, "role": "viewer" })),
    )
    .await;
    assert_eq!(granted.status(), StatusCode::OK);
    assert_eq!(body(granted).await["entries"].as_array().unwrap().len(), 2);
    let detail = call(state.clone(), "GET", &base, Some("bob"), None).await;
    assert_eq!(detail.status(), StatusCode::OK);
    assert_eq!(body(detail).await["role"], "viewer");
    let listed = call(
        state.clone(),
        "GET",
        "/api/plugins/artifact/data/artifacts",
        Some("bob"),
        None,
    )
    .await;
    assert_eq!(body(listed).await["artifacts"].as_array().unwrap().len(), 1);

    // Archiving is personal: Bob archives his card without hiding the artifact from Alice.
    let bob_archive = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{item_id}"),
        Some("bob"),
        Some(json!({ "archived": true })),
    )
    .await;
    assert_eq!(bob_archive.status(), StatusCode::OK);
    assert_eq!(body(bob_archive).await["archived"], true);
    let bob_detail = call(state.clone(), "GET", &base, Some("bob"), None).await;
    assert_eq!(body(bob_detail).await["archived"], true);
    let alice_detail = call(state.clone(), "GET", &base, Some("alice"), None).await;
    assert_eq!(body(alice_detail).await["archived"], false);
    let restored = call(
        state.clone(),
        "PATCH",
        &format!("/api/panel/items/{item_id}"),
        Some("bob"),
        Some(json!({ "archived": false })),
    )
    .await;
    assert_eq!(restored.status(), StatusCode::OK);
    assert_eq!(
        call(
            state.clone(),
            "GET",
            &format!("/api/chats/{chat_id}"),
            Some("bob"),
            None
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        call(
            state.clone(),
            "PATCH",
            &base,
            Some("bob"),
            Some(json!({ "html": "<p>nope</p>" })),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            state.clone(),
            "POST",
            &format!("/api/chats/{chat_id}/messages"),
            Some("bob"),
            Some(json!({ "text": "nope" })),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    // An editor edits the document and writes in the hidden chat.
    let bob_id = repo::find_or_create_user(&fixture.db, "bob", "bob")
        .await
        .unwrap()
        .id;
    assert_eq!(
        call(
            state.clone(),
            "POST",
            &format!("{base}/access/grants"),
            Some("alice"),
            Some(json!({ "subjectKind": "user", "subjectId": bob_id, "role": "editor" })),
        )
        .await
        .status(),
        StatusCode::OK
    );
    let edited = call(
        state.clone(),
        "PATCH",
        &base,
        Some("bob"),
        Some(json!({ "html": "<p>edited</p>" })),
    )
    .await;
    assert_eq!(edited.status(), StatusCode::OK);
    assert_eq!(body(edited).await["role"], "editor");
    assert_eq!(
        call(
            state.clone(),
            "POST",
            &format!("/api/chats/{chat_id}/messages"),
            Some("bob"),
            Some(json!({ "text": "hello" })),
        )
        .await
        .status(),
        StatusCode::OK
    );

    // Public links are disabled: only signed-in members can be let in, and even then the
    // published page is served only to a caller with a role.
    let page_url = format!("{base}/page");
    let public = call(
        state.clone(),
        "PUT",
        &format!("{base}/access/general"),
        Some("alice"),
        Some(json!({ "scope": "public", "role": "viewer" })),
    )
    .await;
    assert_eq!(public.status(), StatusCode::BAD_REQUEST);
    let anonymous_grant = call(
        state.clone(),
        "POST",
        &format!("{base}/access/grants"),
        Some("alice"),
        Some(json!({ "subjectKind": "anonymous", "role": "viewer" })),
    )
    .await;
    assert_eq!(anonymous_grant.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        call(state.clone(), "GET", &page_url, None, None)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    signed_in(&fixture, "carol", "user").await;
    let members = call(
        state.clone(),
        "PUT",
        &format!("{base}/access/general"),
        Some("alice"),
        Some(json!({ "scope": "members", "role": "viewer" })),
    )
    .await;
    assert_eq!(members.status(), StatusCode::OK);
    assert_eq!(
        call(state.clone(), "GET", &page_url, Some("carol"), None)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        call(state.clone(), "GET", &page_url, None, None)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            state.clone(),
            "PATCH",
            &base,
            Some("carol"),
            Some(json!({ "html": "<p>member edit</p>" }))
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let editor = call(
        state.clone(),
        "PUT",
        &format!("{base}/access/general"),
        Some("alice"),
        Some(json!({ "scope": "members", "role": "editor" })),
    )
    .await;
    assert_eq!(editor.status(), StatusCode::OK);
    assert_eq!(
        call(
            state.clone(),
            "PATCH",
            &base,
            Some("carol"),
            Some(json!({ "html": "<p>member edit</p>" }))
        )
        .await
        .status(),
        StatusCode::OK
    );

    // Revoking Bob also removes his access to the hidden chat.
    assert_eq!(
        call(
            state.clone(),
            "PUT",
            &format!("{base}/access/general"),
            Some("alice"),
            Some(json!({ "scope": "restricted", "role": "viewer" })),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        call(state.clone(), "GET", &page_url, None, None)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            state.clone(),
            "DELETE",
            &format!("{base}/access/grants/user/{bob_id}"),
            Some("alice"),
            None,
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        call(
            state.clone(),
            "GET",
            &format!("/api/chats/{chat_id}"),
            Some("bob"),
            None
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(state.clone(), "GET", &base, Some("bob"), None)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    // There is no hard delete: an artifact is removed from the list by archiving it.
    assert_eq!(
        call(state.clone(), "DELETE", &base, Some("alice"), None)
            .await
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
}
