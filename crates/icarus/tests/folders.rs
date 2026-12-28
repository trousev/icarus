//! Chat folders for the assistant: the plugin tools and the host `Objects` API follow the
//! panel's ownership rules and emit the same personal sidebar events.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use icarus::http::{AppState, router};
use icarus::panel_events::Subscription;
use icarus::{permissions, plugin_engine, repo};
use icarus_core::PanelEvent;
use icarus_plugin_api::{Access, ChatRef, ObjectRole, SubjectKind};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use common::Fixture;

async fn call_as(
    state: AppState,
    user: Option<&str>,
    method: &str,
    uri: &str,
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

async fn caller(fixture: &Fixture, login: &str) -> icarus_plugin_api::UserRef {
    let user = repo::find_or_create_user(&fixture.db, login, login)
        .await
        .unwrap();
    plugin_engine::caller(&user)
}

async fn new_chat(fixture: &Fixture, user: &str) -> (Uuid, ChatRef) {
    let response = call_as(
        fixture.state.clone(),
        Some(user),
        "POST",
        "/api/chats",
        Some(json!({"title": "Chat"})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id: Uuid = body(response).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let chat = repo::find_chat(&fixture.db, id).await.unwrap().unwrap();
    (
        id,
        ChatRef {
            id: chat.id,
            owner_id: chat.owner_id,
            title: chat.title.clone(),
            private: chat.private,
        },
    )
}

async fn folders(fixture: &Fixture, user: &str) -> Vec<Value> {
    let response = call_as(
        fixture.state.clone(),
        Some(user),
        "GET",
        "/api/folders",
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await.as_array().cloned().unwrap_or_default()
}

async fn item(fixture: &Fixture, user: &str, id: Uuid) -> Value {
    let response = call_as(
        fixture.state.clone(),
        Some(user),
        "GET",
        &format!("/api/panel/items/{id}"),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await
}

#[sqlx::test(migrations = false)]
async fn tools_list_create_and_move_the_current_chat_with_events(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("folders").await;
    let alice = signed_in(&fixture, "alice", "user").await;
    let bob = signed_in(&fixture, "bob", "user").await;
    let alice_caller = caller(&fixture, "alice").await;
    let bob_caller = caller(&fixture, "bob").await;
    let (chat_id, chat) = new_chat(&fixture, "alice").await;

    let list = fixture
        .state
        .plugins
        .call_tool(
            "list_folders",
            json!({}),
            Some(alice_caller.clone()),
            Access::User,
            Some(chat.clone()),
        )
        .await
        .unwrap();
    assert!(!list.is_error);
    assert!(list.text.contains("no chat folders"), "{}", list.text);

    let cursor = fixture.state.panel.cursor(fixture.state.panel.seq());
    let created = fixture
        .state
        .plugins
        .call_tool(
            "create_folder",
            json!({"name": "  Design  "}),
            Some(alice_caller.clone()),
            Access::User,
            Some(chat.clone()),
        )
        .await
        .unwrap();
    assert!(!created.is_error, "{}", created.text);
    assert!(created.text.contains("Design"), "{}", created.text);
    let alice_folders = folders(&fixture, "alice").await;
    assert_eq!(alice_folders.len(), 1);
    assert_eq!(alice_folders[0]["name"], "Design");
    assert_eq!(alice_folders[0]["itemCount"], 0);
    let folder_id = alice_folders[0]["id"].as_str().unwrap().to_owned();
    assert!(folders(&fixture, "bob").await.is_empty());

    let moved = fixture
        .state
        .plugins
        .call_tool(
            "move_to_folder",
            json!({"folder": "design"}),
            Some(alice_caller.clone()),
            Access::User,
            Some(chat.clone()),
        )
        .await
        .unwrap();
    assert!(!moved.is_error, "{}", moved.text);
    assert_eq!(folders(&fixture, "alice").await[0]["itemCount"], 1);
    assert_eq!(
        item(&fixture, "alice", chat_id).await["folderId"],
        folder_id
    );

    let events = match fixture.state.panel.subscribe(alice, Some(&cursor)) {
        Subscription::Replay { events, .. } => events,
        Subscription::Snapshot { .. } => panic!("the event tail was lost"),
    };
    assert!(
        events.iter().any(|event| matches!(
            event,
            PanelEvent::FolderCreated { folder, .. } if folder.name == "Design"
        )),
        "{events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            PanelEvent::Folder { item, .. } if item.id == chat_id.to_string()
        )),
        "{events:?}"
    );
    let bob_events = match fixture.state.panel.subscribe(bob, Some(&cursor)) {
        Subscription::Replay { events, .. } => events,
        Subscription::Snapshot { .. } => panic!("the event tail was lost"),
    };
    assert!(bob_events.is_empty(), "{bob_events:?}");

    // Alice's folder is invisible to Bob, so the tool reports it as missing without leaking it.
    let (bob_chat_id, bob_chat) = new_chat(&fixture, "bob").await;
    let foreign = fixture
        .state
        .plugins
        .call_tool(
            "move_to_folder",
            json!({"folder": folder_id, "chat_id": bob_chat_id}),
            Some(bob_caller.clone()),
            Access::User,
            Some(bob_chat),
        )
        .await
        .unwrap();
    assert!(foreign.is_error, "{}", foreign.text);
    assert!(foreign.text.contains("no folder named"), "{}", foreign.text);
    assert_eq!(
        item(&fixture, "bob", bob_chat_id).await["folderId"],
        Value::Null
    );
}

#[sqlx::test(migrations = false)]
async fn folder_names_are_validated_and_existing_names_are_not_duplicated(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("folders").await;
    let _alice = signed_in(&fixture, "alice", "user").await;
    let alice = caller(&fixture, "alice").await;
    let (chat_id, chat) = new_chat(&fixture, "alice").await;

    for bad in [json!({"name": "   "}), json!({"name": "x".repeat(65)})] {
        let out = fixture
            .state
            .plugins
            .call_tool(
                "create_folder",
                bad,
                Some(alice.clone()),
                Access::User,
                Some(chat.clone()),
            )
            .await
            .unwrap();
        assert!(out.is_error, "{}", out.text);
    }
    assert!(folders(&fixture, "alice").await.is_empty());

    let first = fixture
        .state
        .plugins
        .call_tool(
            "create_folder",
            json!({"name": "Work"}),
            Some(alice.clone()),
            Access::User,
            Some(chat.clone()),
        )
        .await
        .unwrap();
    assert!(!first.is_error, "{}", first.text);
    let icon = first.text.clone();
    let again = fixture
        .state
        .plugins
        .call_tool(
            "create_folder",
            json!({"name": "work"}),
            Some(alice.clone()),
            Access::User,
            Some(chat.clone()),
        )
        .await
        .unwrap();
    assert!(!again.is_error, "{}", again.text);
    assert!(again.text.contains("already exists"), "{}", again.text);
    assert_eq!(folders(&fixture, "alice").await.len(), 1);
    assert_eq!(
        item(&fixture, "alice", chat_id).await["folderId"],
        Value::Null
    );

    let missing = fixture
        .state
        .plugins
        .call_tool(
            "move_to_folder",
            json!({"folder": "Legal"}),
            Some(alice.clone()),
            Access::User,
            Some(chat.clone()),
        )
        .await
        .unwrap();
    assert!(missing.is_error, "{}", missing.text);
    assert!(missing.text.contains("no folder named"), "{}", missing.text);
    assert_eq!(folders(&fixture, "alice").await.len(), 1);
    assert_eq!(
        item(&fixture, "alice", chat_id).await["folderId"],
        Value::Null
    );
    assert!(icon.contains("Work"));
}

#[sqlx::test(migrations = false)]
async fn move_to_folder_accepts_a_non_chat_item_id(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("folders").await;
    let alice = signed_in(&fixture, "alice", "user").await;
    let _bob = signed_in(&fixture, "bob", "user").await;
    let alice_caller = caller(&fixture, "alice").await;
    let bob_caller = caller(&fixture, "bob").await;
    let (_, chat) = new_chat(&fixture, "alice").await;

    let created = fixture
        .state
        .plugins
        .call_tool(
            "create_folder",
            json!({"name": "Notes"}),
            Some(alice_caller.clone()),
            Access::User,
            Some(chat.clone()),
        )
        .await
        .unwrap();
    assert!(!created.is_error, "{}", created.text);
    let folder_id = folders(&fixture, "alice").await[0]["id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let engine = fixture.state.plugins.engine();
    let alice_objects = engine.objects("folders", Some(&alice_caller), Access::User);
    let item_ref = alice_objects
        .create_item("folders.note", "Shopping list", None, None)
        .await
        .unwrap();

    let cursor = fixture.state.panel.cursor(fixture.state.panel.seq());
    let moved = fixture
        .state
        .plugins
        .call_tool(
            "move_to_folder",
            json!({"folder": folder_id.to_string(), "item_id": item_ref.id.to_string()}),
            Some(alice_caller.clone()),
            Access::User,
            Some(chat),
        )
        .await
        .unwrap();
    assert!(!moved.is_error, "{}", moved.text);
    assert_eq!(
        item(&fixture, "alice", item_ref.id).await["folderId"],
        folder_id.to_string()
    );
    let events = match fixture.state.panel.subscribe(alice, Some(&cursor)) {
        Subscription::Replay { events, .. } => events,
        Subscription::Snapshot { .. } => panic!("the event tail was lost"),
    };
    assert!(
        events.iter().any(|event| matches!(
            event,
            PanelEvent::Folder { item, .. } if item.id == item_ref.id.to_string()
        )),
        "{events:?}"
    );

    // Bob cannot file Alice's item even into a folder he owns, and Alice cannot file her own
    // item into Bob's folder.
    let bob_objects = engine.objects("folders", Some(&bob_caller), Access::User);
    let bob_folder = bob_objects.create_folder("Bob notes").await.unwrap();
    let invisible = bob_objects
        .set_item_folder(item_ref.id, Some(bob_folder.id))
        .await
        .unwrap_err();
    assert!(
        invisible.to_string().contains("not visible")
            || invisible.to_string().contains("does not exist"),
        "{invisible:#}"
    );
    let alice_objects = engine.objects("folders", Some(&alice_caller), Access::User);
    let foreign = alice_objects
        .set_item_folder(item_ref.id, Some(bob_folder.id))
        .await
        .unwrap_err();
    assert!(foreign.to_string().contains("not yours"), "{foreign:#}");
    alice_objects
        .set_item_folder(item_ref.id, None)
        .await
        .unwrap();
    assert_eq!(
        item(&fixture, "alice", item_ref.id).await["folderId"],
        Value::Null
    );
}

#[sqlx::test(migrations = false)]
async fn host_folder_api_checks_access_and_keeps_board_events_personal(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let alice = signed_in(&fixture, "alice", "user").await;
    let bob = signed_in(&fixture, "bob", "user").await;
    let guest = signed_in(&fixture, "guest", "guest").await;
    let alice_caller = caller(&fixture, "alice").await;
    let bob_caller = caller(&fixture, "bob").await;
    let guest_caller = caller(&fixture, "guest").await;
    let (chat_id, _) = new_chat(&fixture, "alice").await;

    let engine = fixture.state.plugins.engine();
    let bob_objects = engine.objects("folders", Some(&bob_caller), Access::User);
    let bob_folder = bob_objects.create_folder("Bob folder").await.unwrap();

    // The guest is refused by every folder call at the Objects door, not only by the tool catalog.
    let guest_objects = engine.objects("folders", Some(&guest_caller), Access::Guest);
    assert!(guest_objects.folders().await.is_err());
    assert!(guest_objects.create_folder("Nope").await.is_err());
    assert!(guest_objects.set_folder(chat_id, None).await.is_err());
    assert!(guest_objects.set_item_folder(chat_id, None).await.is_err());
    assert_eq!(guest, guest_caller.id);

    let alice_objects = engine.objects("folders", Some(&alice_caller), Access::User);
    assert!(alice_objects.create_folder("").await.is_err());
    assert!(alice_objects.create_folder(&"x".repeat(65)).await.is_err());
    let alice_objects = engine.objects("folders", Some(&alice_caller), Access::User);
    let alice_folder = alice_objects.create_folder("Alice folder").await.unwrap();
    assert_eq!(
        alice_objects.folders().await.unwrap()[0].name,
        "Alice folder"
    );

    // A foreign folder is refused, and nothing moves.
    let error = alice_objects
        .set_folder(chat_id, Some(bob_folder.id))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not yours"), "{error:#}");
    assert_eq!(
        item(&fixture, "alice", chat_id).await["folderId"],
        Value::Null
    );

    // Bob gets a viewer grant on Alice's chat: he can organize it into his own folder and out
    // again, but Alice's sidebar and folder assignment stay untouched.
    permissions::grant(
        &fixture.db,
        permissions::CHAT,
        chat_id,
        SubjectKind::User,
        Some(bob),
        ObjectRole::Viewer,
        alice,
    )
    .await
    .unwrap();
    let archived = call_as(
        fixture.state.clone(),
        Some("bob"),
        "PATCH",
        &format!("/api/panel/items/{chat_id}"),
        Some(json!({"archived": true})),
    )
    .await;
    assert_eq!(archived.status(), StatusCode::OK);
    let cursor = fixture.state.panel.cursor(fixture.state.panel.seq());
    let bob_objects = engine.objects("folders", Some(&bob_caller), Access::User);
    bob_objects
        .set_item_folder(chat_id, Some(bob_folder.id))
        .await
        .unwrap();
    let bob_view = item(&fixture, "bob", chat_id).await;
    assert_eq!(bob_view["folderId"], bob_folder.id.to_string());
    assert_eq!(bob_view["archived"], true);
    assert_eq!(bob_view["pinned"], false);
    assert_eq!(
        item(&fixture, "alice", chat_id).await["folderId"],
        Value::Null
    );

    let bob_events = match fixture.state.panel.subscribe(bob, Some(&cursor)) {
        Subscription::Replay { events, .. } => events,
        Subscription::Snapshot { .. } => panic!("the event tail was lost"),
    };
    assert!(
        bob_events
            .iter()
            .any(|event| matches!(event, PanelEvent::Folder { .. })),
        "{bob_events:?}"
    );
    let alice_events = match fixture.state.panel.subscribe(alice, Some(&cursor)) {
        Subscription::Replay { events, .. } => events,
        Subscription::Snapshot { .. } => panic!("the event tail was lost"),
    };
    assert!(
        !alice_events
            .iter()
            .any(|event| matches!(event, PanelEvent::Folder { .. })),
        "{alice_events:?}"
    );

    // Moving out clears the folder and keeps archived; an item Bob cannot see is refused.
    let bob_objects = engine.objects("folders", Some(&bob_caller), Access::User);
    bob_objects.set_item_folder(chat_id, None).await.unwrap();
    let bob_view = item(&fixture, "bob", chat_id).await;
    assert_eq!(bob_view["folderId"], Value::Null);
    assert_eq!(bob_view["archived"], true);
    let invisible = engine
        .objects("folders", Some(&alice_caller), Access::User)
        .set_item_folder(Uuid::new_v4(), Some(alice_folder.id))
        .await
        .unwrap_err();
    assert!(
        invisible.to_string().contains("not visible")
            || invisible.to_string().contains("does not exist"),
        "{invisible:#}"
    );
}

#[sqlx::test(migrations = false)]
async fn tools_refuse_writes_in_a_private_chat(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    fixture.enable("folders").await;
    let _alice = signed_in(&fixture, "alice", "user").await;
    let alice = caller(&fixture, "alice").await;
    let (chat_id, mut chat) = new_chat(&fixture, "alice").await;
    chat.private = true;

    let created = fixture
        .state
        .plugins
        .call_tool(
            "create_folder",
            json!({"name": "Private work"}),
            Some(alice.clone()),
            Access::User,
            Some(chat.clone()),
        )
        .await
        .unwrap();
    assert!(created.is_error, "{}", created.text);
    assert!(created.text.contains("private"), "{}", created.text);
    let moved = fixture
        .state
        .plugins
        .call_tool(
            "move_to_folder",
            json!({"folder": "Work"}),
            Some(alice.clone()),
            Access::User,
            Some(chat),
        )
        .await
        .unwrap();
    assert!(moved.is_error, "{}", moved.text);
    assert!(folders(&fixture, "alice").await.is_empty());
    assert_eq!(
        item(&fixture, "alice", chat_id).await["folderId"],
        Value::Null
    );

    // Read-only listing still works, and the private refusal is server-side, not just hidden
    // from the tool catalog.
    let listed = fixture
        .state
        .plugins
        .call_tool("list_folders", json!({}), Some(alice), Access::User, None)
        .await
        .unwrap();
    assert!(!listed.is_error, "{}", listed.text);
}
