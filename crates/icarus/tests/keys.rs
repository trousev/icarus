//! The key vault: sealing, the journal, and who may read what.

mod common;

use chrono::{TimeDelta, Utc};
use icarus::{
    entity::{api_key, app_user, key_use},
    keys::{self, Actor, Feature, Module, Owner},
    repo,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use uuid::Uuid;

async fn person(db: &DatabaseConnection, external_id: &str, role: &str) -> app_user::Model {
    let user = repo::find_or_create_user(db, external_id, external_id)
        .await
        .unwrap();
    let mut model: app_user::ActiveModel = user.into();
    model.role = Set(role.to_owned());
    model.update(db).await.unwrap()
}

#[sqlx::test(migrations = false)]
async fn a_system_key_is_sealed_and_journaled(pool: sqlx::PgPool) {
    let fixture = common::Fixture::bare(pool).await;
    let db = &fixture.db;
    let vault = fixture.state.keys.clone();
    let admin = person(db, "root", "admin").await;

    vault
        .put(
            Actor::Person(&admin),
            Feature::AiProvider,
            "openai",
            Owner::System,
            "sk-live-1234",
        )
        .await
        .unwrap();
    let secret = vault
        .read(
            Actor::Person(&admin),
            Feature::AiProvider,
            "openai",
            Owner::System,
            Module::Pi,
            "start pi for chat 42",
        )
        .await
        .unwrap();
    assert_eq!(secret.expose(), "sk-live-1234");

    let row = api_key::Entity::find().one(db).await.unwrap().unwrap();
    assert_eq!(row.hint, "1234");
    assert_ne!(row.secret, b"sk-live-1234".to_vec());
    assert_eq!(row.used_by.as_deref(), Some("pi"));
    assert_eq!(row.reason.as_deref(), Some("start pi for chat 42"));
    assert!(row.used_at.is_some());
    assert!(row.rotated_at.is_none());

    let uses = key_use::Entity::find().all(db).await.unwrap();
    assert_eq!(uses.len(), 1);
    assert_eq!(uses[0].key_id, row.id);
    assert_eq!(uses[0].user_id, Some(admin.id));
    assert_eq!(uses[0].used_by, "pi");
    assert_eq!(uses[0].reason, "start pi for chat 42");
}

#[sqlx::test(migrations = false)]
async fn a_second_put_rotates_and_forgets_the_last_use(pool: sqlx::PgPool) {
    let fixture = common::Fixture::bare(pool).await;
    let db = &fixture.db;
    let vault = fixture.state.keys.clone();
    let admin = person(db, "root", "admin").await;

    vault
        .put(
            Actor::Person(&admin),
            Feature::AiProvider,
            "openai",
            Owner::System,
            "sk-old-1",
        )
        .await
        .unwrap();
    vault
        .read(
            Actor::Person(&admin),
            Feature::AiProvider,
            "openai",
            Owner::System,
            Module::Pi,
            "the old secret",
        )
        .await
        .unwrap();

    vault
        .put(
            Actor::Person(&admin),
            Feature::AiProvider,
            "openai",
            Owner::System,
            "sk-new-2",
        )
        .await
        .unwrap();
    let rows = api_key::Entity::find().all(db).await.unwrap();
    assert_eq!(rows.len(), 1, "the door holds one key");
    assert_eq!(rows[0].hint, "ew-2");
    assert!(rows[0].rotated_at.is_some());
    assert!(
        rows[0].used_at.is_none(),
        "the old use belonged to the old secret"
    );

    let fresh = vault
        .read(
            Actor::Person(&admin),
            Feature::AiProvider,
            "openai",
            Owner::System,
            Module::Pi,
            "the new secret",
        )
        .await
        .unwrap();
    assert_eq!(fresh.expose(), "sk-new-2");
}

#[sqlx::test(migrations = false)]
async fn a_person_reads_only_their_own_key(pool: sqlx::PgPool) {
    let fixture = common::Fixture::bare(pool).await;
    let db = &fixture.db;
    let vault = fixture.state.keys.clone();
    let admin = person(db, "root", "admin").await;
    let alice = person(db, "alice", "user").await;
    let bob = person(db, "bob", "user").await;
    let guest = person(db, "guest", "guest").await;

    vault
        .put(
            Actor::Person(&admin),
            Feature::Mcp,
            "my_mcp_server",
            Owner::User(alice.id),
            "alice-token",
        )
        .await
        .unwrap();

    let own = vault
        .read(
            Actor::Person(&alice),
            Feature::Mcp,
            "my_mcp_server",
            Owner::User(alice.id),
            Module::Mcp,
            "alice opens her MCP",
        )
        .await
        .unwrap();
    assert_eq!(own.expose(), "alice-token");

    for actor in [Actor::Person(&bob), Actor::Person(&guest)] {
        let error = vault
            .read(
                actor,
                Feature::Mcp,
                "my_mcp_server",
                Owner::User(alice.id),
                Module::Mcp,
                "not mine",
            )
            .await
            .unwrap_err();
        assert!(matches!(error, keys::Error::Forbidden));
    }
    // An administrator may read any key, including someone else's.
    vault
        .read(
            Actor::Person(&admin),
            Feature::Mcp,
            "my_mcp_server",
            Owner::User(alice.id),
            Module::Mcp,
            "support",
        )
        .await
        .unwrap();
}

#[sqlx::test(migrations = false)]
async fn a_group_key_is_for_its_members_only(pool: sqlx::PgPool) {
    let fixture = common::Fixture::bare(pool).await;
    let db = &fixture.db;
    let vault = fixture.state.keys.clone();
    let admin = person(db, "root", "admin").await;
    let alice = person(db, "alice", "user").await;
    let bob = person(db, "bob", "user").await;

    let group = repo::create_group(db, "design").await.unwrap();
    repo::add_group_member(db, group.id, alice.id)
        .await
        .unwrap();
    vault
        .put(
            Actor::Person(&admin),
            Feature::Search,
            "tavily",
            Owner::Group(group.id),
            "tv-design-1",
        )
        .await
        .unwrap();

    vault
        .read(
            Actor::Person(&alice),
            Feature::Search,
            "tavily",
            Owner::Group(group.id),
            Module::Search,
            "alice searches",
        )
        .await
        .unwrap();

    let outsider = vault
        .read(
            Actor::Person(&bob),
            Feature::Search,
            "tavily",
            Owner::Group(group.id),
            Module::Search,
            "bob is not in design",
        )
        .await
        .unwrap_err();
    assert!(matches!(outsider, keys::Error::Forbidden));

    let service = vault
        .read(
            Actor::Service,
            Feature::Search,
            "tavily",
            Owner::Group(group.id),
            Module::Search,
            "a group key is not the service's",
        )
        .await
        .unwrap_err();
    assert!(matches!(service, keys::Error::Forbidden));
}

#[sqlx::test(migrations = false)]
async fn the_service_reads_the_installation_keys(pool: sqlx::PgPool) {
    let fixture = common::Fixture::bare(pool).await;
    let db = &fixture.db;
    let vault = fixture.state.keys.clone();
    let admin = person(db, "root", "admin").await;

    vault
        .put(
            Actor::Person(&admin),
            Feature::Search,
            "tavily",
            Owner::System,
            "tv-system-1",
        )
        .await
        .unwrap();
    let secret = vault
        .read(
            Actor::Service,
            Feature::Search,
            "tavily",
            Owner::System,
            Module::Search,
            "the search router",
        )
        .await
        .unwrap();
    assert_eq!(secret.expose(), "tv-system-1");

    let uses = key_use::Entity::find().all(db).await.unwrap();
    assert_eq!(uses.len(), 1);
    assert_eq!(uses[0].user_id, None);
}

#[sqlx::test(migrations = false)]
async fn a_person_writes_only_their_own_key(pool: sqlx::PgPool) {
    let fixture = common::Fixture::bare(pool).await;
    let db = &fixture.db;
    let vault = fixture.state.keys.clone();
    let alice = person(db, "alice", "user").await;
    let bob = person(db, "bob", "user").await;

    let own = vault
        .put(
            Actor::Person(&bob),
            Feature::Mcp,
            "my_mcp_server",
            Owner::User(bob.id),
            "bob-token",
        )
        .await;
    assert!(own.is_ok());

    let foreign = vault
        .put(
            Actor::Person(&bob),
            Feature::Mcp,
            "my_mcp_server",
            Owner::User(alice.id),
            "stolen",
        )
        .await
        .unwrap_err();
    assert!(matches!(foreign, keys::Error::Forbidden));

    let service = vault
        .put(
            Actor::Service,
            Feature::Search,
            "tavily",
            Owner::System,
            "minted",
        )
        .await
        .unwrap_err();
    assert!(matches!(service, keys::Error::Forbidden));
}

#[sqlx::test(migrations = false)]
async fn peek_decrypts_without_auditing_and_keeps_access(pool: sqlx::PgPool) {
    let fixture = common::Fixture::bare(pool).await;
    let db = &fixture.db;
    let vault = fixture.state.keys.clone();
    let alice = person(db, "alice", "user").await;
    let bob = person(db, "bob", "user").await;

    vault
        .put(
            Actor::Person(&alice),
            Feature::Mcp,
            "my_mcp_server",
            Owner::User(alice.id),
            "alice-token",
        )
        .await
        .unwrap();

    let peeked = vault
        .peek(
            Actor::Person(&alice),
            Feature::Mcp,
            "my_mcp_server",
            Owner::User(alice.id),
        )
        .await
        .unwrap();
    assert_eq!(peeked.expose(), "alice-token");

    let row = api_key::Entity::find().one(db).await.unwrap().unwrap();
    assert!(row.used_at.is_none());
    assert!(row.used_by.is_none());
    assert!(row.reason.is_none());
    assert!(key_use::Entity::find().all(db).await.unwrap().is_empty());

    let forbidden = vault
        .peek(
            Actor::Person(&bob),
            Feature::Mcp,
            "my_mcp_server",
            Owner::User(alice.id),
        )
        .await
        .unwrap_err();
    assert!(matches!(forbidden, keys::Error::Forbidden));

    vault
        .put(
            Actor::Person(&alice),
            Feature::Plugin("probe"),
            "token",
            Owner::System,
            "tv-system-1",
        )
        .await
        .unwrap();
    let service = vault
        .peek(
            Actor::Service,
            Feature::Plugin("probe"),
            "token",
            Owner::System,
        )
        .await
        .unwrap();
    assert_eq!(service.expose(), "tv-system-1");
    let priv_key = vault
        .peek(
            Actor::Service,
            Feature::Mcp,
            "my_mcp_server",
            Owner::User(alice.id),
        )
        .await
        .unwrap_err();
    assert!(matches!(priv_key, keys::Error::Forbidden));
    let uses = key_use::Entity::find().all(db).await.unwrap();
    assert!(uses.is_empty());
}

#[sqlx::test(migrations = false)]
async fn a_missing_key_is_not_found(pool: sqlx::PgPool) {
    let fixture = common::Fixture::bare(pool).await;
    let vault = fixture.state.keys.clone();
    let admin = person(&fixture.db, "root", "admin").await;

    let error = vault
        .read(
            Actor::Person(&admin),
            Feature::AiProvider,
            "anthropic",
            Owner::System,
            Module::Chat,
            "nobody wrote it",
        )
        .await
        .unwrap_err();
    assert!(matches!(error, keys::Error::NotFound));
}

#[sqlx::test(migrations = false)]
async fn revoking_a_key_takes_its_journal(pool: sqlx::PgPool) {
    let fixture = common::Fixture::bare(pool).await;
    let db = &fixture.db;
    let vault = fixture.state.keys.clone();
    let admin = person(db, "root", "admin").await;

    vault
        .put(
            Actor::Person(&admin),
            Feature::AiProvider,
            "openai",
            Owner::System,
            "sk-live-1234",
        )
        .await
        .unwrap();
    vault
        .read(
            Actor::Person(&admin),
            Feature::AiProvider,
            "openai",
            Owner::System,
            Module::Pi,
            "one read",
        )
        .await
        .unwrap();
    assert_eq!(key_use::Entity::find().all(db).await.unwrap().len(), 1);

    assert!(
        vault
            .revoke(
                Actor::Person(&admin),
                Feature::AiProvider,
                "openai",
                Owner::System
            )
            .await
            .unwrap()
    );
    assert!(api_key::Entity::find().all(db).await.unwrap().is_empty());
    assert!(key_use::Entity::find().all(db).await.unwrap().is_empty());

    assert!(
        !vault
            .revoke(
                Actor::Person(&admin),
                Feature::AiProvider,
                "openai",
                Owner::System
            )
            .await
            .unwrap()
    );
}

#[sqlx::test(migrations = false)]
async fn the_journal_is_purged_after_its_ttl(pool: sqlx::PgPool) {
    let fixture = common::Fixture::bare(pool).await;
    let db = &fixture.db;
    let vault = fixture.state.keys.clone();
    let admin = person(db, "root", "admin").await;

    vault
        .put(
            Actor::Person(&admin),
            Feature::AiProvider,
            "openai",
            Owner::System,
            "sk-live-1234",
        )
        .await
        .unwrap();
    let row = api_key::Entity::find().one(db).await.unwrap().unwrap();
    vault
        .read(
            Actor::Person(&admin),
            Feature::AiProvider,
            "openai",
            Owner::System,
            Module::Pi,
            "fresh",
        )
        .await
        .unwrap();
    key_use::Entity::insert(key_use::ActiveModel {
        key_id: Set(row.id),
        user_id: Set(None),
        used_by: Set("pi".to_owned()),
        reason: Set("old".to_owned()),
        created_at: Set(Utc::now() - TimeDelta::days(keys::JOURNAL_TTL_DAYS + 1)),
        ..Default::default()
    })
    .exec_without_returning(db)
    .await
    .unwrap();

    assert_eq!(keys::purge_journal(db).await.unwrap(), 1);
    let left = key_use::Entity::find().all(db).await.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].reason, "fresh");
}

#[sqlx::test(migrations = false)]
async fn one_door_holds_one_key_per_owner(pool: sqlx::PgPool) {
    let fixture = common::Fixture::bare(pool).await;
    let db = &fixture.db;
    let vault = fixture.state.keys.clone();
    let admin = person(db, "root", "admin").await;
    let alice = person(db, "alice", "user").await;

    for owner in [Owner::System, Owner::User(alice.id)] {
        vault
            .put(
                Actor::Person(&admin),
                Feature::AiProvider,
                "openai",
                owner,
                "sk-live-1234",
            )
            .await
            .unwrap();
    }
    let rows = api_key::Entity::find().all(db).await.unwrap();
    assert_eq!(rows.len(), 2, "system and alice each have their own door");

    let doors = api_key::Entity::find()
        .filter(api_key::Column::OwnerKind.eq("system"))
        .all(db)
        .await
        .unwrap();
    assert_eq!(doors.len(), 1);
}

#[sqlx::test(migrations = false)]
async fn the_database_guards_the_door(pool: sqlx::PgPool) {
    let fixture = common::Fixture::bare(pool).await;
    let db = &fixture.db;
    let vault = fixture.state.keys.clone();
    let admin = person(db, "root", "admin").await;

    vault
        .put(
            Actor::Person(&admin),
            Feature::AiProvider,
            "openai",
            Owner::System,
            "sk-live-1234",
        )
        .await
        .unwrap();
    let row = api_key::Entity::find().one(db).await.unwrap().unwrap();

    // A second system key for the same door: `(feature, object, owner_kind, NULL)` has to
    // collide, which holds only because the unique index is NULLS NOT DISTINCT.
    let duplicate = api_key::Entity::insert(api_key::ActiveModel {
        id: Set(Uuid::new_v4()),
        feature: Set(row.feature.clone()),
        object: Set(row.object.clone()),
        owner_kind: Set("system".to_owned()),
        owner_id: Set(None),
        secret: Set(row.secret.clone()),
        hint: Set("1234".to_owned()),
        ..Default::default()
    })
    .exec_without_returning(db)
    .await;
    assert!(duplicate.is_err());

    // The object is a slug: the display name does not belong here.
    let not_a_slug = api_key::Entity::insert(api_key::ActiveModel {
        id: Set(Uuid::new_v4()),
        feature: Set("ai_provider".to_owned()),
        object: Set("Open AI".to_owned()),
        owner_kind: Set("system".to_owned()),
        owner_id: Set(None),
        secret: Set(row.secret.clone()),
        hint: Set("1234".to_owned()),
        ..Default::default()
    })
    .exec_without_returning(db)
    .await;
    assert!(not_a_slug.is_err());
}
