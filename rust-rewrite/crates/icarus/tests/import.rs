//! Legacy export import: dry-run, mapping, idempotency and post-import verification.

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

use common::Fixture;
use icarus::import::{RunOptions, dry_run, run};
use icarus::repo;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde_json::{Value, json};

fn write(path: &Path, value: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, value).unwrap();
}

fn write_json(path: &Path, value: Value) {
    write(path, &serde_json::to_string_pretty(&value).unwrap());
}

fn temp_export(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("icarus-import-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn build_bundle(dir: &Path) {
    write_json(
        &dir.join("manifest.json"),
        json!({
            "format": "icarus-legacy-export",
            "version": 1,
            "exportedAt": "2026-12-19T10:00:00Z",
            "counts": {
                "users": 2,
                "folders": 1,
                "chats": 3,
                "messages": 4,
                "chatAttachments": 1,
                "incomingFiles": 1,
                "memoryFiles": 3,
                "sharedMemoryFiles": 1,
                "skills": 2,
                "artifacts": 1,
                "artifactsSkipped": 1,
                "scheduledTasks": 1,
                "providers": 1,
                "modelRoles": 2,
                "searchProviders": 1,
                "mcpServers": 1
            },
            "unsupported": [{
                "kind": "artifact",
                "source": "old-notes",
                "reason": "only HTML artifacts are supported in the new installation; this markdown artifact was skipped"
            }],
            "notes": [],
            "nonGoals": ["workspaces-content"],
            "secretsIncluded": true
        }),
    );
    write_json(
        &dir.join("installation.json"),
        json!({
            "defaultBotLanguage": "ru",
            "timezone": "Europe/Dublin",
            "users": [
                {
                    "externalId": "alice",
                    "displayName": "Alice",
                    "role": "admin",
                    "telegram": "alice_tg",
                    "botLanguage": "en",
                    "uiLanguage": "en",
                    "timezone": "Europe/Dublin"
                },
                {
                    "externalId": "bob",
                    "displayName": "Bob",
                    "role": "user",
                    "telegram": "bob_tg",
                    "botLanguage": "ru",
                    "uiLanguage": "ru",
                    "timezone": "Europe/Dublin"
                }
            ],
            "providers": [{
                "legacyId": "deepinfra",
                "kind": "deepinfra",
                "name": "DeepInfra",
                "baseUrl": "https://api.deepinfra.com/v1/openai",
                "models": [{
                    "id": "deepseek-ai/DeepSeek-V4.1-Flash",
                    "kind": "chat",
                    "reasoning": true,
                    "vision": true,
                    "contextWindow": 131072,
                    "maxTokens": 16384
                }]
            }],
            "modelRoles": {
                "main": {"legacyProvider": "deepinfra", "model": "deepseek-ai/DeepSeek-V4.1-Flash", "effort": "medium"},
                "cheap": {"legacyProvider": "deepinfra", "model": "deepseek-ai/DeepSeek-V4.1-Flash", "effort": "low"}
            },
            "search": {
                "providers": [{"task": "search", "provider": "tavily", "priority": "default"}],
                "sticky": {"search": "tavily"}
            },
            "mcp": {
                "servers": [{
                    "legacyId": "homeassistant",
                    "name": "Home Assistant",
                    "description": "Smart home",
                    "transport": "http",
                    "auth": "bearer",
                    "url": "http://10.0.0.16/api/mcp",
                    "command": "",
                    "args": [],
                    "headerName": "Authorization",
                    "prefix": "Bearer",
                    "targetKind": "system",
                    "enabled": true
                }]
            },
            "settings": {"idleTimeoutSeconds": 1800}
        }),
    );
    write_json(
        &dir.join("secrets.json"),
        json!({
            "providers": {"deepinfra": "sk-deepinfra-test"},
            "search": {"tavily": "tvly-test-key"},
            "telegramBotToken": "123456:telegram-test",
            "mcp": {"homeassistant": "ha-bearer-test"}
        }),
    );

    // Alice: folders, tasks, memory, skills, incoming, normal chat with attachment.
    write_json(
        &dir.join("users/alice/folders.json"),
        json!({"folders": [{"id": "f-work", "name": "Work", "createdAt": "2026-11-01T10:00:00Z", "collapsed": true}]}),
    );
    write_json(
        &dir.join("users/alice/tasks.json"),
        json!({"tasks": [{
            "id": "task-1",
            "name": "Morning digest",
            "prompt": "Check the news and summarize it.",
            "repeat": {"kind": "daily", "time": "08:30"},
            "enabled": true,
            "createdAt": "2026-11-02T10:00:00Z",
            "nextRunAt": "2026-12-20T08:30:00Z",
            "lastRunAt": "2026-11-05T08:30:00Z"
        }]}),
    );
    write(
        &dir.join("users/alice/memory/files/identity.md"),
        "---\ndescription: who Alice is\n---\n- [2026-03] Alice lives in Berlin.\n- Alice works as a librarian.\n",
    );
    write(
        &dir.join("users/alice/memory/files/people/vita.md"),
        "---\ndescription: profile of Vita\n---\n- Vita loves dinosaurs.\n",
    );
    write(
        &dir.join("users/alice/memory/files/people/maria.md"),
        "---\ndescription: profile of Maria\n---\n- Vita loves dinosaurs.\n",
    );
    write_json(
        &dir.join("users/alice/memory/index.json"),
        json!({"files": [
            {
                "path": "identity.md",
                "description": "who Alice is",
                "lineDates": {"3": "2026-03-04T10:00:00Z", "4": "2026-04-05T10:00:00Z"},
                "gitLog": []
            },
            {
                "path": "people/vita.md",
                "description": "profile of Vita",
                "lineDates": {"3": "2026-03-06T10:00:00Z"},
                "gitLog": []
            },
            {
                "path": "people/maria.md",
                "description": "profile of Maria",
                "lineDates": {"3": "2026-03-07T10:00:00Z"},
                "gitLog": []
            }
        ]}),
    );
    write(
        &dir.join("users/alice/skills.json"),
        &serde_json::to_string_pretty(&json!({"skills": [
            {
                "legacyId": "pirate-mode/SKILL.md",
                "name": "pirate-mode",
                "description": "Use when the person asks to speak like a pirate.",
                "body": "Always start every sentence with Arrr.",
                "enabled": true,
                "shared": true
            },
            {
                "legacyId": "quiet.md",
                "name": "quiet-mode",
                "description": "Use for quiet answers.",
                "body": "Answer in lowercase.",
                "enabled": false,
                "shared": false
            }
        ]}))
        .unwrap(),
    );
    write(
        &dir.join("users/alice/incoming/photo.jpg"),
        "fake-image-bytes",
    );
    write_json(
        &dir.join("users/alice/chats/web-1/chat.json"),
        json!({
            "legacyId": "web-1",
            "conversationId": "web-1",
            "title": "Berlin plans",
            "createdAt": "2026-11-10T10:00:00Z",
            "updatedAt": "2026-11-10T10:05:00Z",
            "channel": "web",
            "folder": "f-work",
            "workspace": "talk",
            "sessions": [{"sessionId": "sess-web-1", "startedAt": "2026-11-10T10:00:00Z"}],
            "messages": [
                {
                    "role": "user",
                    "content": "Look at this photo\n\n[\u{041f}\u{043e}\u{043b}\u{044c}\u{0437}\u{043e}\u{0432}\u{0430}\u{0442}\u{0435}\u{043b}\u{044c} \u{043f}\u{0440}\u{0438}\u{043b}\u{043e}\u{0436}\u{0438}\u{043b} \u{0444}\u{0430}\u{0439}\u{043b}\u{044b}, \u{043e}\u{043d}\u{0438} \u{0443}\u{0436}\u{0435} \u{043b}\u{0435}\u{0436}\u{0430}\u{0442} \u{043d}\u{0430} \u{0434}\u{0438}\u{0441}\u{043a}\u{0435}:\n- /workspaces/.icarus/incoming/photo.jpg]",
                    "timestamp": 1762768800000i64
                },
                {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "Nice photo."}],
                    "timestamp": 1762768860000i64
                }
            ],
            "attachments": [{
                "messageIndex": 0,
                "name": "photo.jpg",
                "file": "chats/web-1/attachments/0-photo.jpg",
                "mime": "image/jpeg",
                "legacyPath": "/workspaces/.icarus/incoming/photo.jpg"
            }]
        }),
    );
    write(
        &dir.join("users/alice/chats/web-1/attachments/0-photo.jpg"),
        "fake-image-bytes",
    );

    write_json(
        &dir.join("users/alice/chats/task-chat/chat.json"),
        json!({
            "legacyId": "task:task-1:run-1",
            "conversationId": "task:task-1:run-1",
            "title": "Morning digest",
            "createdAt": "2026-11-05T08:30:00Z",
            "updatedAt": "2026-11-05T08:31:00Z",
            "channel": "web",
            "workspace": "talk",
            "task": {"id": "task-1", "name": "Morning digest"},
            "runAt": "2026-11-05T08:30:00Z",
            "sessions": [{"sessionId": "sess-task-1", "startedAt": "2026-11-05T08:30:00Z"}],
            "messages": [
                {"role": "user", "content": "Check the news and summarize it.", "timestamp": 1762331400000i64},
                {"role": "assistant", "content": [{"type": "text", "text": "Nothing new."}], "timestamp": 1762331460000i64}
            ],
            "attachments": []
        }),
    );

    // Bob: no memory/skills, one Telegram chat (no messages, still a valid placeholder).
    write_json(
        &dir.join("users/bob/chats/telegram-1/chat.json"),
        json!({
            "legacyId": "telegram-1",
            "conversationId": "telegram-1",
            "title": "Telegram chat",
            "createdAt": "2026-11-12T12:00:00Z",
            "updatedAt": "2026-11-12T12:00:00Z",
            "channel": "telegram",
            "workspace": "talk",
            "telegram": {"chatId": 424242, "threadId": null},
            "sessions": [{"sessionId": "sess-tg-1", "startedAt": "2026-11-12T12:00:00Z"}],
            "messages": [],
            "attachments": []
        }),
    );

    // Shared memory.
    write(
        &dir.join("shared-memory/files/identity.md"),
        "# Family\n- The family lives in Dublin.\n",
    );
    write_json(
        &dir.join("shared-memory/index.json"),
        json!({"files": [{"path": "identity.md", "description": "family identity", "lineDates": {}, "gitLog": []}]}),
    );

    // One HTML artifact.
    write(
        &dir.join("artifacts/trip/index.html"),
        "<article><h1>Trips</h1><p>Packing list</p></article>",
    );
    write(
        &dir.join("artifacts/trip/files/style.css"),
        "h1 { color: #16130f; }",
    );
    write_json(
        &dir.join("artifacts/trip/artifact.json"),
        json!({
            "slug": "trip",
            "title": "Trip board",
            "summary": "Packing list",
            "owner": "alice",
            "createdAt": "2026-11-15T10:00:00Z",
            "updatedAt": "2026-11-16T10:00:00Z",
            "entry": "index.html",
            "type": "html",
            "files": [{"path": "style.css", "mime": "text/css"}],
            "ai": "Trip packing list",
            "acl": {"me": "admin", "family": "read"},
            "publicId": "abcdefghijklmnop"
        }),
    );
}

async fn count(db: &sea_orm::DatabaseConnection, sql: &str) -> i64 {
    let row = db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            sql.to_owned(),
        ))
        .await
        .unwrap()
        .unwrap();
    row.try_get::<i64>("", "value").unwrap()
}

#[sqlx::test(migrations = false)]
async fn dry_run_reports_counts_and_unsupported_without_writing(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let dir = temp_export("dry");
    build_bundle(&dir);
    let report = dry_run(&dir).unwrap();
    assert_eq!(report.mode, "dry-run");
    assert_eq!(report.format, "icarus-legacy-export");
    assert_eq!(report.version, 1);
    assert_eq!(report.source_counts["users"], 2);
    assert_eq!(report.unsupported.len(), 1);
    assert!(report.unsupported[0].reason.contains("markdown"));
    assert!(report.imported.is_empty());
    // No imported users were created by the dry run.
    let users = count(
        &fixture.db,
        "select count(*) as value from app_user where external_id in ('alice','bob')",
    )
    .await;
    assert_eq!(users, 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[sqlx::test(migrations = false)]
async fn import_clears_a_stale_telegram_chat_id_when_the_username_changes(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let dir = temp_export("telegram");
    build_bundle(&dir);
    let old_id = uuid::Uuid::new_v4();
    fixture
        .db
        .execute_unprepared(&format!(
            "insert into app_user (id, external_id, display_name, role, telegram, telegram_chat_id)
             values ('{old_id}', 'alice', 'Old Alice', 'admin', 'old_tg', 999)"
        ))
        .await
        .unwrap();

    let result = run(
        &fixture.db,
        &fixture.state.config,
        &fixture.state.keys,
        &fixture.state.plugins,
        &dir,
        RunOptions { backup: false },
    )
    .await
    .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from app_user where external_id='alice' and telegram='alice_tg' and telegram_chat_id is null"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from app_user where external_id='bob' and telegram='bob_tg' and telegram_chat_id=424242"
        )
        .await,
        1
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[sqlx::test(migrations = false)]
async fn import_maps_every_entity_and_is_idempotent(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let dir = temp_export("full");
    build_bundle(&dir);

    let first = run(
        &fixture.db,
        &fixture.state.config,
        &fixture.state.keys,
        &fixture.state.plugins,
        &dir,
        RunOptions { backup: true },
    )
    .await
    .unwrap();
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    let backup = first
        .backup
        .clone()
        .expect("the pre-import backup was created");
    assert!(Path::new(&backup).join("db.json").exists());
    assert!(
        first.verification.iter().all(|check| check.ok),
        "{:?}",
        first.verification
    );
    assert_eq!(first.unsupported.len(), 1);
    assert!(
        first
            .notes
            .iter()
            .any(|note| note.contains("Telegram bot token is not migrated")),
        "{:?}",
        first.notes
    );

    // Users, roles, profiles and Telegram links.
    let admin = count(
        &fixture.db,
        "select count(*) as value from app_user where external_id='alice' and role='admin' and telegram='alice_tg' and bot_language='en' and UI_language='en' and timezone='Europe/Dublin'",
    )
    .await;
    assert_eq!(admin, 1);
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from app_user where external_id='bob' and role='user'"
        )
        .await,
        1
    );

    // Provider, its key, model roles, and service settings.
    assert_eq!(count(&fixture.db, "select count(*) as value from ai_provider where slug='apideepinfracomv1openai' and kind='deepinfra'").await, 1);
    assert_eq!(count(&fixture.db, "select count(*) as value from api_key where feature='ai_provider' and object='apideepinfracomv1openai'").await, 1);
    assert_eq!(count(&fixture.db, "select count(*) as value from model_role where role in ('main','cheap') and provider_slug='apideepinfracomv1openai'").await, 2);
    assert_eq!(count(&fixture.db, "select count(*) as value from service_setting where key='pi.idle_timeout_seconds' and value='1800'::jsonb").await, 1);

    // Search plugin rows and secrets, MCP server + bearer token.
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_websearch.provider where task='search' and provider='tavily'").await, 1);
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from api_key where feature='websearch' and object='tavily'"
        )
        .await,
        1
    );
    // The old export may still carry telegramBotToken, but it must never reach the vault:
    // the old bot stays live while the two services run in parallel.
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from api_key where feature='telegram' and object='bot'"
        )
        .await,
        0
    );
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_mcp.server where name='Home Assistant' and auth='bearer'").await, 1);
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from api_key where feature='mcp' and object like 'bearer.%'"
        )
        .await,
        1
    );
    assert!(fixture.state.plugins.enabled("memory"));
    assert!(fixture.state.plugins.enabled("skills"));
    assert!(fixture.state.plugins.enabled("artifact"));

    // Folder and chats: normal, task artifact chat, task run chat, artifact hidden chat, Telegram chat.
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from chat_folder where name='Work' and collapsed"
        )
        .await,
        1
    );
    assert_eq!(
        count(&fixture.db, "select count(*) as value from chat").await,
        4
    );
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from panel_item where kind='chat'"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from panel_item where kind='artifact.html'"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from chat where title='Berlin plans' and last_channel='web'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from chat where title='Morning digest' and read_only"
        )
        .await,
        1
    );
    assert_eq!(count(&fixture.db, "select count(*) as value from channel_place where channel='telegram' and external_chat='424242' and external_user='424242'").await, 1);
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from app_user where external_id='bob' and telegram_chat_id=424242"
        )
        .await,
        1
    );

    // Messages and the imported attachment file.
    assert_eq!(
        count(&fixture.db, "select count(*) as value from chat_message").await,
        4
    );
    let attachment = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id, chat_id, message_seq from chat_attachment".to_owned(),
        ))
        .await
        .unwrap()
        .unwrap();
    let attachment_id: uuid::Uuid = attachment.try_get("", "id").unwrap();
    let chat_id: uuid::Uuid = attachment.try_get("", "chat_id").unwrap();
    assert_eq!(
        attachment
            .try_get::<Option<i32>>("", "message_seq")
            .unwrap(),
        Some(0)
    );
    let upload = fixture
        .data_dir
        .join("chats")
        .join(chat_id.to_string())
        .join("sessions/uploads")
        .join(attachment_id.to_string());
    assert!(
        upload.exists(),
        "attachment file missing at {}",
        upload.display()
    );
    let payload = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            format!("select payload::text as value from chat_message where chat_id='{chat_id}' and seq=0"),
        ))
        .await
        .unwrap()
        .unwrap();
    let payload: Value =
        serde_json::from_str(&payload.try_get::<String>("", "value").unwrap()).unwrap();
    assert!(
        payload["content"]
            .as_str()
            .unwrap()
            .contains("[icarus:attachments]")
    );
    assert!(
        payload["content"]
            .as_str()
            .unwrap()
            .contains("/sessions/uploads/")
    );

    // Memory: one collection per legacy file, named by its path and carrying the old
    // description; its lines become records. Personal + shared group, dates from git provenance.
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_memory.memory_record r join plugin_memory.memory_collection c on c.id=r.collection_id where c.scope='personal' and c.name='identity.md'").await, 2);
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_memory.memory_record r join plugin_memory.memory_collection c on c.id=r.collection_id where c.scope='personal' and c.name='people:vita.md' and r.text='Vita loves dinosaurs.'").await, 1);
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_memory.memory_record r join plugin_memory.memory_collection c on c.id=r.collection_id where c.scope='personal' and c.name='people:maria.md' and r.text='Vita loves dinosaurs.'").await, 1);
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_memory.memory_record r join plugin_memory.memory_collection c on c.id=r.collection_id where c.scope='group' and c.name='identity.md' and r.text='The family lives in Dublin.'").await, 1);
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_memory.memory_collection where scope='personal' and name='people:vita.md' and description='profile of Vita'").await, 1);
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_memory.memory_collection where scope='personal' and name='people:maria.md' and description='profile of Maria'").await, 1);
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_memory.memory_collection where scope='group' and name='identity.md' and description='family identity'").await, 1);
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from app_group where name='Family'"
        )
        .await,
        1
    );
    assert_eq!(
        count(&fixture.db, "select count(*) as value from group_member").await,
        2
    );
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_memory.memory_record where text='Alice lives in Berlin.' and created_at = '2026-03-04T10:00:00Z'::timestamptz").await, 1);
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from plugin_memory.memory_version"
        )
        .await,
        4
    );

    // Skills: shared becomes global viewer access, disabled stays off personally.
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from plugin_skills.skill where name='pirate-mode'"
        )
        .await,
        1
    );
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_skills.skill_preference sp join plugin_skills.skill s on s.id = sp.skill_id where s.name='quiet-mode' and not sp.enabled").await, 1);
    assert_eq!(count(&fixture.db, "select count(*) as value from object_access oa join plugin_skills.skill s on s.id = oa.object_id where oa.object_kind='skill' and oa.object_id=s.id and s.name='pirate-mode' and oa.subject_kind='registered' and oa.role='viewer'").await, 1);
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from plugin_skills.skill_version"
        )
        .await,
        2
    );

    // Artifact: html row, additional text file, version, hidden chat and family read grant.
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from plugin_artifact.artifact where title='Trip board'"
        )
        .await,
        1
    );
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_artifact.artifact_version where artifact_title='Trip board' and files ? 'style.css'").await, 1);
    assert_eq!(count(&fixture.db, "select count(*) as value from object_access where object_kind='artifact' and subject_kind='registered' and role='viewer'").await, 1);

    // Imported objects keep their own timestamps in the sidebar and on their hidden chats.
    assert_eq!(count(&fixture.db, "select count(*) as value from panel_item where title='Trip board' and updated_at='2026-11-16T10:00:00Z'::timestamptz").await, 1);
    assert_eq!(count(&fixture.db, "select count(*) as value from chat where title='Trip board' and updated_at='2026-11-16T10:00:00Z'::timestamptz").await, 1);
    assert_eq!(count(&fixture.db, "select count(*) as value from panel_item where title='Morning digest' and updated_at='2026-11-05T08:30:00Z'::timestamptz").await, 1);
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_artifact.artifact where title='Morning digest' and updated_at='2026-11-05T08:30:00Z'::timestamptz").await, 1);

    // Scheduled task became a scheduled artifact, linked to its legacy run chat.
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_artifact.artifact where title='Morning digest' and schedule_prompt='Check the news and summarize it.' and schedule_enabled").await, 1);
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from panel_item where scheduled"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from plugin_artifact.artifact_run where status='succeeded'"
        )
        .await,
        1
    );

    // Unreferenced incoming file is copied into the new workspace.
    let alice_id = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id::text as value from app_user where external_id='alice'".to_owned(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<String>("", "value")
        .unwrap();
    assert!(
        fixture
            .data_dir
            .join("users")
            .join(alice_id)
            .join("workspace/incoming/photo.jpg")
            .exists()
    );

    // Second run: source items are skipped via checkpoints and no rows are duplicated.
    let before = (
        count(&fixture.db, "select count(*) as value from app_user").await,
        count(&fixture.db, "select count(*) as value from chat").await,
        count(&fixture.db, "select count(*) as value from chat_message").await,
        count(
            &fixture.db,
            "select count(*) as value from plugin_memory.memory_record",
        )
        .await,
        count(
            &fixture.db,
            "select count(*) as value from plugin_skills.skill",
        )
        .await,
        count(
            &fixture.db,
            "select count(*) as value from plugin_artifact.artifact",
        )
        .await,
    );
    let second = run(
        &fixture.db,
        &fixture.state.config,
        &fixture.state.keys,
        &fixture.state.plugins,
        &dir,
        RunOptions { backup: false },
    )
    .await
    .unwrap();
    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert!(
        second.verification.iter().all(|check| check.ok),
        "{:?}",
        second.verification
    );
    assert!(second.skipped.get("users").copied().unwrap_or(0) >= 2);
    assert!(second.skipped.get("chats").copied().unwrap_or(0) >= 3);
    let after = (
        count(&fixture.db, "select count(*) as value from app_user").await,
        count(&fixture.db, "select count(*) as value from chat").await,
        count(&fixture.db, "select count(*) as value from chat_message").await,
        count(
            &fixture.db,
            "select count(*) as value from plugin_memory.memory_record",
        )
        .await,
        count(
            &fixture.db,
            "select count(*) as value from plugin_skills.skill",
        )
        .await,
        count(
            &fixture.db,
            "select count(*) as value from plugin_artifact.artifact",
        )
        .await,
    );
    assert_eq!(before, after);
    // Checkpoint rows exist for changed entities.
    assert!(count(&fixture.db, "select count(*) as value from import_checkpoint where entity in ('user','chat','memory','artifact')").await > 0);

    // Changing the exported chat re-imports its legacy snapshot without deleting a message added
    // in the new panel after the first import.
    let berlin_id = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id::text as value from chat where title='Berlin plans'".to_owned(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<String>("", "value")
        .unwrap();
    fixture
        .db
        .execute_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            format!(
                "insert into chat_message (chat_id, seq, role, payload, session_id)
                 values ('{berlin_id}', 100, 'user', '{{\"role\":\"user\",\"content\":\"new panel message\"}}'::jsonb, 'panel-session')"
            ),
        ))
        .await
        .unwrap();
    let chat_path = dir.join("users/alice/chats/web-1/chat.json");
    let mut chat_json: Value =
        serde_json::from_str(&std::fs::read_to_string(&chat_path).unwrap()).unwrap();
    chat_json["messages"].as_array_mut().unwrap().push(json!({
        "role": "assistant",
        "content": [{"type": "text", "text": "Extra legacy answer."}],
        "timestamp": 1762768920000i64
    }));
    write_json(&chat_path, chat_json);
    let third = run(
        &fixture.db,
        &fixture.state.config,
        &fixture.state.keys,
        &fixture.state.plugins,
        &dir,
        RunOptions { backup: false },
    )
    .await
    .unwrap();
    assert!(third.errors.is_empty(), "{:?}", third.errors);
    assert_eq!(
        count(&fixture.db, &format!("select count(*) as value from chat_message where chat_id='{berlin_id}' and payload->>'content'='new panel message'")).await,
        1
    );
    assert_eq!(
        count(&fixture.db, &format!("select count(*) as value from chat_message where chat_id='{berlin_id}' and payload->'content' @> '[{{\"text\":\"Extra legacy answer.\"}}]'::jsonb")).await,
        1
    );
    assert_eq!(
        count(
            &fixture.db,
            &format!("select count(*) as value from chat_message where chat_id='{berlin_id}'")
        )
        .await,
        4
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[sqlx::test(migrations = false)]
async fn reimport_upgrades_old_shelf_memory_and_drops_stale_files(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let dir = temp_export("upgrade");
    build_bundle(&dir);
    let first = run(
        &fixture.db,
        &fixture.state.config,
        &fixture.state.keys,
        &fixture.state.plugins,
        &dir,
        RunOptions { backup: false },
    )
    .await
    .unwrap();
    assert!(first.errors.is_empty(), "{:?}", first.errors);

    let alice = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id::text as value from app_user where external_id='alice'".to_owned(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<String>("", "value")
        .unwrap();

    // Simulate the old shelf-based import plus a stale imported collection, then force a
    // re-import.
    let shelf_collection = uuid::Uuid::new_v4();
    let gone_collection = uuid::Uuid::new_v4();
    for sql in [
        "delete from plugin_memory.memory_record where collection_id in (select id from plugin_memory.memory_collection where scope='personal')".to_owned(),
        "delete from plugin_memory.memory_collection where scope='personal'".to_owned(),
        "delete from plugin_memory.memory_version where scope='personal'".to_owned(),
        format!(
            "insert into plugin_memory.memory_collection
             (id, owner_id, group_id, scope, name, description)
             values ('{shelf_collection}', '{alice}', null, 'personal', 'people', 'old shelf')"
        ),
        format!(
            "insert into plugin_memory.memory_record (id, collection_id, text)
             values ('{}', '{shelf_collection}', 'vita: Old fact.')",
            uuid::Uuid::new_v4()
        ),
        format!(
            "insert into plugin_memory.memory_version
             (id, owner_id, group_id, scope, section, kind, items, collection_id)
             values ('{}', '{alice}', null, 'personal', 'people', 'import', jsonb_build_array('vita: Old fact.'), '{shelf_collection}')",
            uuid::Uuid::new_v4()
        ),
        format!(
            "insert into plugin_memory.memory_collection
             (id, owner_id, group_id, scope, name, description)
             values ('{gone_collection}', '{alice}', null, 'personal', 'people:gone.md', 'stale file')"
        ),
        format!(
            "insert into plugin_memory.memory_record (id, collection_id, text)
             values ('{}', '{gone_collection}', 'Stale fact.')",
            uuid::Uuid::new_v4()
        ),
        format!(
            "insert into plugin_memory.memory_version
             (id, owner_id, group_id, scope, section, kind, items, collection_id)
             values ('{}', '{alice}', null, 'personal', 'people:gone.md', 'import', jsonb_build_array('Stale fact.'), '{gone_collection}')",
            uuid::Uuid::new_v4()
        ),
        "delete from import_checkpoint where entity='memory'".to_owned(),
    ] {
        fixture
            .db
            .execute_raw(Statement::from_string(DatabaseBackend::Postgres, sql))
            .await
            .unwrap();
    }

    let second = run(
        &fixture.db,
        &fixture.state.config,
        &fixture.state.keys,
        &fixture.state.plugins,
        &dir,
        RunOptions { backup: false },
    )
    .await
    .unwrap();
    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert_eq!(count(&fixture.db, &format!("select count(*) as value from plugin_memory.memory_record where collection_id='{shelf_collection}'")).await, 0);
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_memory.memory_collection where scope='personal' and name='people:gone.md'").await, 0);
    assert_eq!(count(&fixture.db, &format!("select count(*) as value from plugin_memory.memory_record where collection_id='{gone_collection}'")).await, 0);
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_memory.memory_version where scope='personal' and section='people' and kind='import'").await, 0);
    assert_eq!(count(&fixture.db, "select count(*) as value from plugin_memory.memory_record r join plugin_memory.memory_collection c on c.id=r.collection_id where c.scope='personal' and c.name='people:vita.md' and r.text='Vita loves dinosaurs.'").await, 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[sqlx::test(migrations = false)]
async fn imported_chat_continues_after_restoring_the_missing_pi_session(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let dir = temp_export("continue");
    build_bundle(&dir);
    let report = run(
        &fixture.db,
        &fixture.state.config,
        &fixture.state.keys,
        &fixture.state.plugins,
        &dir,
        RunOptions { backup: false },
    )
    .await
    .unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    let chat_id: uuid::Uuid = fixture
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "select id::text as value from chat where title='Berlin plans'".to_owned(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<String>("", "value")
        .unwrap()
        .parse()
        .unwrap();
    let chat = repo::find_chat(&fixture.db, chat_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !fixture
            .chat_dir(chat_id)
            .join("sessions")
            .join(format!("{}.jsonl", chat.pi_session_id))
            .exists(),
        "the importer intentionally leaves pi files to be materialized from PostgreSQL"
    );

    let session = fixture
        .state
        .pi
        .session(&fixture.db, &chat)
        .await
        .expect("starting pi restores the imported session");
    session
        .run_turn(
            &fixture.db,
            "continue imported chat",
            &[],
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .await
        .expect("the imported chat continues");

    let feed = repo::chat_history(&fixture.db, chat_id).await.unwrap();
    let texts: Vec<String> = feed
        .iter()
        .map(|row| row.payload["content"].to_string())
        .collect();
    assert!(
        texts.iter().any(|text| text.contains("Nice photo.")),
        "the imported answer survived: {texts:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("Look at this photo")),
        "the imported question survived: {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|text| text.contains("echo: continue imported chat")),
        "pi continued from the restored history: {texts:?}"
    );
    let session_files: Vec<_> = std::fs::read_dir(fixture.chat_dir(chat_id).join("sessions"))
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(&format!("_{}.jsonl", chat.pi_session_id)))
        })
        .collect();
    assert_eq!(session_files.len(), 1, "{session_files:?}");
    let raw = std::fs::read_to_string(&session_files[0]).unwrap();
    assert!(raw.contains("Look at this photo"), "{raw}");
    assert!(raw.contains("\"version\":3"), "{raw}");
    let _ = std::fs::remove_dir_all(dir);
}

#[sqlx::test(migrations = false)]
async fn missing_session_chat_stays_hidden_from_the_panel(pool: sqlx::PgPool) {
    let fixture = Fixture::new(pool).await;
    let dir = temp_export("ghost");
    build_bundle(&dir);

    // A legacy registry entry whose session file was missing in the export: it has no messages
    // and the manifest records the missing file. Importing it as a visible chat gives only an
    // empty ghost in the sidebar.
    write_json(
        &dir.join("users/bob/chats/telegram-ghost/chat.json"),
        json!({
            "legacyId": "telegram-ghost",
            "conversationId": "telegram-ghost",
            "title": "Ghost chat",
            "createdAt": "2026-12-13T11:48:07Z",
            "updatedAt": "2026-12-13T11:48:07Z",
            "channel": "telegram",
            "workspace": "talk",
            "telegram": {"chatId": 424243, "threadId": 166802},
            "sessions": [{"sessionId": "sess-missing", "startedAt": "2026-12-13T11:48:07Z"}],
            "messages": [],
            "attachments": []
        }),
    );
    // A cleared chat whose session files are all missing exports only a /clear divider; it is
    // still an empty ghost and must be hidden too.
    write_json(
        &dir.join("users/bob/chats/telegram-ghost-clear/chat.json"),
        json!({
            "legacyId": "telegram-ghost-clear",
            "conversationId": "telegram-ghost-clear",
            "title": "Ghost clear chat",
            "createdAt": "2026-12-13T12:00:00Z",
            "updatedAt": "2026-12-13T12:00:00Z",
            "channel": "telegram",
            "workspace": "talk",
            "telegram": {"chatId": 424244, "threadId": 166803},
            "sessions": [
                {"sessionId": "sess-missing-a", "startedAt": "2026-12-13T12:00:00Z"},
                {"sessionId": "sess-missing-b", "startedAt": "2026-12-13T12:01:00Z"}
            ],
            "messages": [{"role": "divider", "divider": "clear", "timestamp": 1765627260000i64}],
            "attachments": []
        }),
    );
    let manifest_path = dir.join("manifest.json");
    let mut manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["counts"]["chats"] = json!(5);
    let unsupported = manifest["unsupported"].as_array_mut().unwrap();
    for source in [
        "bob/telegram-ghost/sess-missing",
        "bob/telegram-ghost-clear/sess-missing-a",
    ] {
        unsupported.push(json!({
            "kind": "session-file",
            "source": source,
            "reason": "the session file is missing; the conversation keeps its metadata without these messages"
        }));
    }
    write_json(&manifest_path, manifest);

    let first = run(
        &fixture.db,
        &fixture.state.config,
        &fixture.state.keys,
        &fixture.state.plugins,
        &dir,
        RunOptions { backup: false },
    )
    .await
    .unwrap();
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert!(
        first.verification.iter().all(|check| check.ok),
        "{:?}",
        first.verification
    );
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from chat where title in ('Ghost chat', 'Ghost clear chat')"
        )
        .await,
        2
    );
    // The normal Telegram placeholder and the web chat stay visible; neither ghost does.
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from panel_item where kind='chat'"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from panel_item where id in (select id from chat where title in ('Ghost chat', 'Ghost clear chat'))"
        )
        .await,
        0
    );
    // Hidden ghosts lose their Telegram bindings; the next message in that topic starts a
    // visible chat instead of reviving an invisible one.
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from channel_place where external_chat in ('424243', '424244')"
        )
        .await,
        0
    );
    assert!(
        first
            .notes
            .iter()
            .any(|note| note.contains("2 legacy chat(s) with no history")),
        "{:?}",
        first.notes
    );

    // A previous import already created panel items for the ghosts: a re-import removes stale
    // ones. A ghost that gained a real message in the new panel keeps its panel item.
    for sql in [
        "insert into panel_item (id, owner_id, kind, plugin, chat_id, title, icon, created_at, updated_at)
         select id, owner_id, 'chat', null, id, null, null, created_at, updated_at
         from chat where title in ('Ghost chat', 'Ghost clear chat')".to_owned(),
        "insert into chat_message (chat_id, seq, role, payload, session_id)
         select id, 0, 'user', '{\"role\":\"user\",\"content\":\"new panel message\"}'::jsonb, 'panel-session'
         from chat where title='Ghost chat'".to_owned(),
    ] {
        fixture
            .db
            .execute_raw(Statement::from_string(DatabaseBackend::Postgres, sql))
            .await
            .unwrap();
    }
    let second = run(
        &fixture.db,
        &fixture.state.config,
        &fixture.state.keys,
        &fixture.state.plugins,
        &dir,
        RunOptions { backup: false },
    )
    .await
    .unwrap();
    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from panel_item where id=(select id from chat where title='Ghost chat')"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from panel_item where id=(select id from chat where title='Ghost clear chat')"
        )
        .await,
        0
    );

    // The export is fixed and no longer marks the cleared chat's session file as missing:
    // even though chat.json is unchanged, the re-import restores its panel item.
    let mut manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["unsupported"]
        .as_array_mut()
        .unwrap()
        .retain(|item| item["source"].as_str() != Some("bob/telegram-ghost-clear/sess-missing-a"));
    write_json(&manifest_path, manifest);
    let third = run(
        &fixture.db,
        &fixture.state.config,
        &fixture.state.keys,
        &fixture.state.plugins,
        &dir,
        RunOptions { backup: false },
    )
    .await
    .unwrap();
    assert!(third.errors.is_empty(), "{:?}", third.errors);
    assert_eq!(
        count(
            &fixture.db,
            "select count(*) as value from panel_item where id=(select id from chat where title='Ghost clear chat')"
        )
        .await,
        1
    );
    let _ = std::fs::remove_dir_all(dir);
}
