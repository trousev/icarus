//! The "user and their chat" models: schema, relations and repository queries.

mod common;

use std::time::Duration;

use icarus::entity::{app_user, chat, chat_folder};
use icarus::repo;
use sea_orm::{ActiveModelTrait, ConnectionTrait, DatabaseBackend, EntityTrait, Set, Statement};
use sea_orm_migration::{MigratorTrait, SchemaManager};
use uuid::Uuid;

async fn user(db: &sea_orm::DatabaseConnection, external_id: &str) -> app_user::Model {
    repo::find_or_create_user(db, external_id, "Person")
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn migration_creates_tables(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let manager = SchemaManager::new(&db);
    assert!(manager.has_table("app_user").await.unwrap());
    assert!(manager.has_table("chat").await.unwrap());
    assert!(manager.has_table("chat_folder").await.unwrap());
    assert!(manager.has_table("chat_message").await.unwrap());
    assert!(manager.has_table("chat_usage").await.unwrap());
    assert!(manager.has_table("app_group").await.unwrap());
    assert!(manager.has_table("group_member").await.unwrap());
    assert!(manager.has_table("api_key").await.unwrap());
    assert!(manager.has_table("key_use").await.unwrap());
    assert!(manager.has_table("ai_provider").await.unwrap());
    assert!(manager.has_table("ai_provider_model").await.unwrap());
}

#[sqlx::test(migrations = false)]
async fn an_old_models_array_becomes_rows(pool: sqlx::PgPool) {
    let db = sea_orm::DatabaseConnection::from(pool);
    // Up to the migration before the table existed (the 11th): a provider of that era.
    icarus::migration::Migrator::up(&db, Some(11))
        .await
        .unwrap();
    db.execute_unprepared(
        r#"INSERT INTO ai_provider (slug, name, kind, base_url, models) VALUES
           ('old', 'Old', 'deepinfra', 'https://api.deepinfra.com/v1/openai', '[
               "plain",
               {"id": "described", "reasoning": true, "input": ["text", "image"],
                "contextWindow": 1048576, "maxTokens": 1048576,
                "cost": {"input": 0.2, "output": 0.6, "cacheRead": 0.006, "cacheWrite": 0.2}}
           ]'::jsonb)"#,
    )
    .await
    .unwrap();

    icarus::migration::Migrator::up(&db, None).await.unwrap();

    let models = repo::provider_models(&db, "old").await.unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].model_id, "plain");
    assert_eq!(models[0].position, 0);
    assert!(!models[0].reasoning);
    assert_eq!(models[1].model_id, "described");
    assert_eq!(models[1].position, 1);
    assert!(models[1].reasoning);
    assert!(models[1].vision);
    assert_eq!(models[1].context_window, 1_048_576);
    assert_eq!(models[1].max_tokens, 1_048_576);
    assert_eq!(models[1].cost_output, Some(0.6));
}

#[sqlx::test(migrations = false)]
async fn chat_usage_backfills_existing_assistant_messages(pool: sqlx::PgPool) {
    let db = sea_orm::DatabaseConnection::from(pool);
    // Everything before chat usage, including the other 000024 migrations.
    icarus::migration::Migrator::up(&db, Some(30))
        .await
        .unwrap();
    let alice = user(&db, "alice").await;
    let chat = repo::create_chat(&db, alice.id, "conv-1", "pi-1", None)
        .await
        .unwrap();
    let payload = r#"{"role":"assistant","model":"fake-model","provider":"fake","timestamp":1700000000000,"usage":{"input":11,"output":7,"cacheRead":2,"cacheWrite":1,"totalTokens":21,"cost":{"total":0.0033}}}"#;
    db.execute_unprepared(&format!(
        "INSERT INTO chat_message (chat_id, seq, role, payload, session_id)
         VALUES ('{}', 0, 'assistant', '{}'::jsonb, 'pi-1'),
                ('{}', 1, 'assistant', '{{\"role\":\"assistant\",\"content\":[],\"timestamp\":1000}}'::jsonb, 'pi-1')",
        chat.id, payload, chat.id
    ))
    .await
    .unwrap();

    icarus::migration::Migrator::up(&db, None).await.unwrap();
    let stats = repo::chat_statistics(&db, chat.id).await.unwrap();
    assert_eq!(stats.usage_messages, 1);
    assert_eq!(stats.input_tokens, 11);
    assert_eq!(stats.output_tokens, 7);
    assert_eq!(stats.total_tokens, 21);
    assert!((stats.cost_usd.unwrap() - 0.0033).abs() < 1e-9);
    assert_eq!(stats.models, vec!["fake/fake-model"]);
    assert_eq!(stats.assistant_messages, 2);
}

#[sqlx::test(migrations = false)]
async fn timestamp_less_usage_messages_keep_stable_identity_across_saves(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let alice = user(&db, "alice").await;
    let chat = repo::create_chat(&db, alice.id, "conv-1", "pi-1", None)
        .await
        .unwrap();
    let message = serde_json::json!({
        "role": "assistant",
        "content": [{"type": "text", "text": "answer"}],
        "model": "fake-model",
        "provider": "fake",
        "usage": {
            "input": 11, "output": 7, "cacheRead": 2, "cacheWrite": 1,
            "totalTokens": 21, "cost": {"total": 0.0033}
        }
    });
    repo::save_history_session(
        &db,
        chat.id,
        "pi-1",
        std::slice::from_ref(&message),
        false,
        false,
    )
    .await
    .unwrap();
    repo::save_history_session(
        &db,
        chat.id,
        "pi-1",
        std::slice::from_ref(&message),
        false,
        false,
    )
    .await
    .unwrap();
    let stats = repo::chat_statistics(&db, chat.id).await.unwrap();
    assert_eq!(stats.usage_messages, 1);
    assert_eq!(stats.total_tokens, 21);

    let mut second = message;
    second["content"] = serde_json::json!([{"type": "text", "text": "another answer"}]);
    repo::save_history_session(
        &db,
        chat.id,
        "pi-1",
        std::slice::from_ref(&second),
        false,
        false,
    )
    .await
    .unwrap();
    repo::save_history_session(
        &db,
        chat.id,
        "pi-1",
        std::slice::from_ref(&second),
        false,
        false,
    )
    .await
    .unwrap();
    let stats = repo::chat_statistics(&db, chat.id).await.unwrap();
    assert_eq!(stats.usage_messages, 2);
    assert_eq!(stats.total_tokens, 42);
}

#[sqlx::test(migrations = false)]
async fn saving_history_replaces_nul_bytes_before_inserting_jsonb(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let alice = user(&db, "alice").await;
    let chat = repo::create_chat(&db, alice.id, "conv-1", "pi-1", None)
        .await
        .unwrap();
    let messages = vec![
        serde_json::json!({
            "role": "user",
            "content": "show the binary dump",
            "timestamp": 1000
        }),
        serde_json::json!({
            "role": "toolResult",
            "toolCallId": "call-1",
            "content": [{"type": "text", "text": "PK\u{0000}\u{0004}data"}],
            "timestamp": 2000
        }),
    ];
    repo::save_history_session(&db, chat.id, "pi-1", &messages, false, false)
        .await
        .unwrap();
    let rows = repo::chat_history(&db, chat.id).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[1].payload["content"][0]["text"],
        "PK\u{FFFD}\u{0004}data"
    );
}

#[sqlx::test(migrations = false)]
async fn user_is_created_and_found_by_external_id(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();

    let created = repo::find_or_create_user(&db, "alice", "Alice")
        .await
        .unwrap();
    assert_eq!(created.external_id, "alice");
    assert_eq!(created.display_name, "Alice");
    assert_eq!(created.role, "guest");

    let found = repo::find_or_create_user(&db, "alice", "Another name")
        .await
        .unwrap();
    assert_eq!(found.id, created.id);
    assert_eq!(found.display_name, "Alice");
}

#[sqlx::test(migrations = false)]
async fn chat_is_linked_to_its_owner(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let alice = user(&db, "alice").await;

    let created = repo::create_chat(&db, alice.id, "conv-1", "pi-1", Some("First"))
        .await
        .unwrap();
    assert_eq!(created.owner_id, alice.id);
    assert_eq!(created.title.as_deref(), Some("First"));

    let found = repo::find_chat_by_conversation_id(&db, "conv-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.id, created.id);

    let (_, owner) = chat::Entity::find_by_id(created.id)
        .find_also_related(app_user::Entity)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(owner.unwrap().id, alice.id);
}

#[sqlx::test(migrations = false)]
async fn external_and_chat_ids_are_unique(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let alice = user(&db, "alice").await;
    repo::create_chat(&db, alice.id, "conv-1", "pi-1", None)
        .await
        .unwrap();

    let duplicate_user = app_user::ActiveModel {
        id: Set(Uuid::new_v4()),
        external_id: Set("alice".to_owned()),
        display_name: Set("Twin".to_owned()),
        ..Default::default()
    }
    .insert(&db)
    .await;
    assert!(duplicate_user.is_err());

    assert!(
        repo::create_chat(&db, alice.id, "conv-1", "pi-2", None)
            .await
            .is_err()
    );
    assert!(
        repo::create_chat(&db, alice.id, "conv-2", "pi-1", None)
            .await
            .is_err()
    );
}

#[sqlx::test(migrations = false)]
async fn chats_are_listed_by_owner_newest_first(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let alice = user(&db, "alice").await;
    let bob = user(&db, "bob").await;

    repo::create_chat(&db, alice.id, "a-old", "pi-a-old", None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2)).await;
    repo::create_chat(&db, alice.id, "a-new", "pi-a-new", None)
        .await
        .unwrap();
    repo::create_chat(&db, bob.id, "b-1", "pi-b-1", None)
        .await
        .unwrap();

    let chats = repo::list_chats_by_owner(&db, alice.id).await.unwrap();
    assert_eq!(chats.len(), 2);
    assert_eq!(chats[0].conversation_id, "a-new");
    assert_eq!(chats[1].conversation_id, "a-old");
}

#[sqlx::test(migrations = false)]
async fn deleting_user_cascades_to_chats(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let alice = user(&db, "alice").await;
    repo::create_chat(&db, alice.id, "conv-1", "pi-1", None)
        .await
        .unwrap();

    app_user::Entity::delete_by_id(alice.id)
        .exec(&db)
        .await
        .unwrap();

    assert!(
        repo::find_chat_by_conversation_id(&db, "conv-1")
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test(migrations = false)]
async fn message_search_reads_user_and_assistant_text(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let alice = user(&db, "alice").await;
    let chat = repo::create_chat(&db, alice.id, "conv-1", "pi-1", None)
        .await
        .unwrap();
    let other = repo::create_chat(&db, alice.id, "conv-2", "pi-2", None)
        .await
        .unwrap();
    repo::save_history(
        &db,
        chat.id,
        &[
            serde_json::json!({
                "role": "user",
                "content": "look 100% done\n\n[icarus:attachments]\n- /sessions/secret.txt",
            }),
            serde_json::json!({
                "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": "hidden"},
                    {"type": "text", "text": "Found_under"},
                    {"type": "text", "text": " \u{0401}\u{0416} \u{00C9}\u{0404}"},
                ],
            }),
            serde_json::json!({"role": "toolResult", "content": "ignore me"}),
        ],
    )
    .await
    .unwrap();
    repo::append_user_message(&db, other.id, "plain")
        .await
        .unwrap();

    let ids = [chat.id, other.id];
    let matching = |needle: &'static str| {
        let db = db.clone();
        async move {
            let mut found = repo::chat_ids_matching_search(&db, &ids, needle)
                .await
                .unwrap();
            found.sort();
            found
        }
    };
    assert_eq!(matching("100%").await, vec![chat.id]);
    assert_eq!(matching("%").await, vec![chat.id]);
    assert_eq!(matching("_").await, vec![chat.id]);
    assert_eq!(
        matching("found_under \u{0435}\u{0436}").await,
        vec![chat.id]
    );
    assert_eq!(
        matching("  FOUND_UNDER \u{0401}\u{0416} \n").await,
        vec![chat.id]
    );
    assert_eq!(matching(" \u{0415}\u{0416} ").await, vec![chat.id]);
    assert!(matching("  ").await.is_empty());
    assert!(matching("secret").await.is_empty());
    assert!(matching("ignore").await.is_empty());
    // Outside ASCII and Russian Cyrillic, case is left untouched on both sides.
    assert_eq!(matching("\u{00C9}\u{0404}").await, vec![chat.id]);
    assert!(matching("\u{00E9}").await.is_empty());
    assert!(matching("\u{0454}").await.is_empty());
    assert!(
        repo::chat_ids_matching_search(&db, &[other.id], "100%")
            .await
            .unwrap()
            .is_empty()
    );
}

#[sqlx::test(migrations = false)]
async fn message_search_text_is_written_and_updated_by_trigger(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let alice = user(&db, "alice").await;
    let chat = repo::create_chat(&db, alice.id, "conv-1", "pi-1", None)
        .await
        .unwrap();
    repo::append_user_message(&db, chat.id, "First \u{0401}")
        .await
        .unwrap();

    let search_text = |db: sea_orm::DatabaseConnection, chat_id: Uuid| async move {
        db.query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select search_text from chat_message where chat_id = $1 and seq = 0",
            [chat_id.into()],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<String>("", "search_text")
        .unwrap()
    };
    assert_eq!(search_text(db.clone(), chat.id).await, "first \u{0435}");

    db.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        r#"update chat_message
           set payload = '{"role":"user","content":"Updated MESSAGE [icarus:attachments]\n- secret"}'::jsonb
           where chat_id = $1 and seq = 0"#,
        [chat.id.into()],
    ))
    .await
    .unwrap();
    assert_eq!(search_text(db.clone(), chat.id).await, "updated message");
    assert_eq!(
        repo::chat_ids_matching_search(&db, &[chat.id], "MESSAGE")
            .await
            .unwrap(),
        vec![chat.id]
    );
}

#[sqlx::test(migrations = false)]
async fn message_search_text_backfills_existing_rows(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let alice = user(&db, "alice").await;
    let chat = repo::create_chat(&db, alice.id, "conv-1", "pi-1", None)
        .await
        .unwrap();

    icarus::migration::Migrator::down(&db, Some(1))
        .await
        .unwrap();
    let insert_db = db.clone();
    let insert = move |seq: i32, role: &'static str, payload: serde_json::Value| {
        let db = insert_db.clone();
        let payload = payload.to_string();
        async move {
            db.execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "insert into chat_message (chat_id, seq, role, payload) values ($1, $2, $3, $4::jsonb)",
                [
                    chat.id.into(),
                    seq.into(),
                    role.to_owned().into(),
                    payload.into(),
                ],
            ))
            .await
            .unwrap();
        }
    };
    insert(
        0,
        "user",
        serde_json::json!({
            "role": "user",
            "content": "First \u{0401} [icarus:attachments]\n- secret",
        }),
    )
    .await;
    insert(
        1,
        "assistant",
        serde_json::json!({
            "role": "assistant",
            "content": [
                {"type": "thinking", "thinking": "hidden"},
                {"type": "text", "text": "Found_Under \u{0401}\u{0416}"},
            ],
        }),
    )
    .await;
    icarus::migration::Migrator::up(&db, None).await.unwrap();

    let stored = db
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select search_text from chat_message where chat_id = $1 order by seq",
            [chat.id.into()],
        ))
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.try_get::<String>("", "search_text").unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        stored,
        vec!["first \u{0435}", "found_under \u{0435}\u{0436}"]
    );
    assert_eq!(
        repo::chat_ids_matching_search(&db, &[chat.id], " \u{0415}\u{0416} ")
            .await
            .unwrap(),
        vec![chat.id]
    );
    assert!(
        repo::chat_ids_matching_search(&db, &[chat.id], "secret")
            .await
            .unwrap()
            .is_empty()
    );
}

#[sqlx::test(migrations = false)]
async fn chat_title_and_updated_at_are_updated(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let alice = user(&db, "alice").await;
    let created = repo::create_chat(&db, alice.id, "conv-1", "pi-1", Some("Old"))
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(2)).await;
    let updated = repo::update_chat_title(&db, created.id, Some("New"))
        .await
        .unwrap();

    assert_eq!(updated.title.as_deref(), Some("New"));
    assert!(updated.updated_at > created.updated_at);
    assert_eq!(updated.created_at, created.created_at);
}

#[sqlx::test(migrations = false)]
async fn owner_layout_migrates_to_personal_state(pool: sqlx::PgPool) {
    let db = sea_orm::DatabaseConnection::from(pool);
    // Up to the migration before per-person layout: the panel item still has the old columns.
    icarus::migration::Migrator::up(&db, Some(24))
        .await
        .unwrap();
    // The entity model already has the later profile columns, so insert the legacy person
    // directly while this schema is intentionally partial.
    let alice = Uuid::new_v4();
    db.execute_unprepared(&format!(
        "insert into app_user (id, external_id, display_name) values ('{alice}', 'alice', 'Person')"
    ))
    .await
    .unwrap();
    let folder = repo::create_folder(&db, alice, "Design").await.unwrap();
    let chat = repo::create_chat(&db, alice, "conv-1", "pi-1", Some("Pinned"))
        .await
        .unwrap();
    // The old schema has no `scheduled` column yet, so insert the legacy row directly.
    db.execute_unprepared(&format!(
        "insert into panel_item (id, owner_id, kind, chat_id)
         values ('{}', '{}', 'chat', '{}')",
        chat.id, alice, chat.id
    ))
    .await
    .unwrap();
    db.execute_unprepared(&format!(
        "update panel_item set pinned = true, archived = true, folder_id = '{}' where id = '{}'",
        folder.id, chat.id
    ))
    .await
    .unwrap();
    let item = chat;

    icarus::migration::Migrator::up(&db, None).await.unwrap();
    assert!(
        SchemaManager::new(&db)
            .has_table("panel_item_state")
            .await
            .unwrap()
    );
    let state = repo::panel_item_state(&db, item.id, alice)
        .await
        .unwrap()
        .unwrap();
    assert!(state.pinned);
    assert!(state.archived);
    assert_eq!(state.folder_id, Some(folder.id));

    // Seven latest migrations: chat usage, Telegram chat id, message search text, leaving
    // shared access, the skill/MCP access migration, scheduled items, then layout.
    icarus::migration::Migrator::down(&db, Some(7))
        .await
        .unwrap();
    assert!(
        !SchemaManager::new(&db)
            .has_table("panel_item_state")
            .await
            .unwrap()
    );
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select pinned, archived, folder_id from panel_item where id = $1",
            [item.id.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    assert!(row.try_get::<bool>("", "pinned").unwrap());
    assert!(row.try_get::<bool>("", "archived").unwrap());
    assert_eq!(
        row.try_get::<Option<Uuid>>("", "folder_id").unwrap(),
        Some(folder.id)
    );
}

#[sqlx::test(migrations = false)]
async fn telegram_chat_id_backfill_uses_the_latest_private_place(pool: sqlx::PgPool) {
    let db = sea_orm::DatabaseConnection::from(pool);
    // Up to the migration just before the Telegram chat id column.
    icarus::migration::Migrator::up(&db, Some(29))
        .await
        .unwrap();
    let alice = Uuid::new_v4();
    let bob = Uuid::new_v4();
    db.execute_unprepared(&format!(
        "insert into app_user (id, external_id, display_name, telegram) values
           ('{alice}', 'alice', 'Alice', 'alice_tg'),
           ('{bob}', 'bob', 'Bob', null)"
    ))
    .await
    .unwrap();
    let alice_chat = repo::create_chat(&db, alice, "a-1", "p-1", None)
        .await
        .unwrap();
    let bob_chat = repo::create_chat(&db, bob, "b-1", "p-2", None)
        .await
        .unwrap();
    for (id, external_chat, external_user, chat_id, updated) in [
        (
            Uuid::new_v4(),
            "900",
            "900",
            alice_chat.id,
            "2020-01-01T00:00:00Z",
        ),
        (
            Uuid::new_v4(),
            "901",
            "901",
            alice_chat.id,
            "2021-01-01T00:00:00Z",
        ),
        (
            Uuid::new_v4(),
            "-1001",
            "900",
            alice_chat.id,
            "2025-01-01T00:00:00Z",
        ),
        (
            Uuid::new_v4(),
            "abc",
            "abc",
            alice_chat.id,
            "2025-01-01T00:00:00Z",
        ),
        (
            Uuid::new_v4(),
            "4242",
            "4242",
            bob_chat.id,
            "2025-01-01T00:00:00Z",
        ),
    ] {
        db.execute_unprepared(&format!(
            "insert into channel_place
               (id, channel, external_chat, external_thread, external_user, chat_id, metadata, updated_at)
             values ('{id}', 'telegram', '{external_chat}', '', '{external_user}', '{}', '{{}}', '{updated}'::timestamptz)",
            chat_id
        ))
        .await
        .unwrap();
    }

    icarus::migration::Migrator::up(&db, None).await.unwrap();

    let rows = db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select external_id, telegram_chat_id from app_user order by external_id".to_owned(),
        ))
        .await
        .unwrap();
    let values: Vec<(String, Option<i64>)> = rows
        .into_iter()
        .map(|row| {
            (
                row.try_get("", "external_id").unwrap(),
                row.try_get("", "telegram_chat_id").unwrap(),
            )
        })
        .collect();
    assert_eq!(
        values,
        vec![("alice".to_owned(), Some(901)), ("bob".to_owned(), None),]
    );
}

#[sqlx::test(migrations = false)]
async fn folder_deletion_keeps_the_chat(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let alice = user(&db, "alice").await;
    let folder = repo::create_folder(&db, alice.id, "Design").await.unwrap();
    let chat = repo::create_chat(&db, alice.id, "conv-1", "pi-1", None)
        .await
        .unwrap();

    let item = repo::create_chat_item(&db, &chat).await.unwrap();
    let moved = repo::set_panel_item_folder(&db, alice.id, item.id, Some(folder.id))
        .await
        .unwrap();
    assert_eq!(moved.folder_id, Some(folder.id));

    let pinned = repo::set_panel_item_pinned(&db, alice.id, item.id, true)
        .await
        .unwrap();
    assert!(pinned.pinned);

    let archived = repo::set_panel_item_archived(&db, alice.id, item.id, true)
        .await
        .unwrap();
    assert!(archived.archived);

    chat_folder::Entity::delete_by_id(folder.id)
        .exec(&db)
        .await
        .unwrap();

    let found = repo::panel_item_state(&db, item.id, alice.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.folder_id, None);
    assert!(found.pinned);
    assert!(found.archived);
    assert!(repo::find_chat(&db, chat.id).await.unwrap().is_some());
}

#[sqlx::test(migrations = false)]
async fn group_members_are_added_and_removed(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let alice = user(&db, "alice").await;
    let bob = user(&db, "bob").await;
    let group = repo::create_group(&db, "Design").await.unwrap();

    repo::add_group_member(&db, group.id, alice.id)
        .await
        .unwrap();
    // Adding the same person twice is not an error: the pair is already a member.
    repo::add_group_member(&db, group.id, bob.id).await.unwrap();
    repo::add_group_member(&db, group.id, bob.id).await.unwrap();

    let groups = repo::list_groups(&db).await.unwrap();
    assert_eq!(groups.len(), 1);
    let (listed, members) = &groups[0];
    assert_eq!(listed.id, group.id);
    let mut names: Vec<&str> = members
        .iter()
        .map(|user| user.external_id.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["alice", "bob"]);

    repo::remove_group_member(&db, group.id, bob.id)
        .await
        .unwrap();
    let members = repo::group_members(&db, group.id).await.unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].id, alice.id);
}

#[sqlx::test(migrations = false)]
async fn deleting_a_group_removes_its_members(pool: sqlx::PgPool) {
    let db = common::migrate(pool).await.unwrap();
    let alice = user(&db, "alice").await;
    let group = repo::create_group(&db, "Design").await.unwrap();
    repo::add_group_member(&db, group.id, alice.id)
        .await
        .unwrap();

    repo::delete_group(&db, group.id).await.unwrap();

    assert!(repo::list_groups(&db).await.unwrap().is_empty());
    assert!(repo::find_group(&db, group.id).await.unwrap().is_none());
}
