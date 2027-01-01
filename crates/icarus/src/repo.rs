//! Database queries the service uses. No abstractions beyond these.

use std::{collections::HashMap, time::Duration};

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseConnection,
    DatabaseTransaction, DbErr, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect,
    Set, Statement, TransactionTrait, sea_query::OnConflict,
};
use serde_json::Value;
use uuid::Uuid;

use crate::entity::{
    ai_provider, ai_provider_model, app_group, app_user, channel_place, chat, chat_attachment,
    chat_folder, chat_message, group_member, model_role, panel_item, panel_item_state, pi_instance,
    service_setting,
};
use crate::providers::CatalogModel;
use crate::{permissions, permissions::CHAT};

/// Setting keys. The same defaults were seeded by migration `000003`.
pub const MAX_INSTANCES_KEY: &str = "pi.max_instances";
pub const MAX_PER_USER_KEY: &str = "pi.max_per_user";
pub const IDLE_TIMEOUT_KEY: &str = "pi.idle_timeout_seconds";
pub const WATCHDOG_INTERVAL_KEY: &str = "pi.watchdog_interval_seconds";
pub const PI_MEMORY_MB_KEY: &str = "pi.memory_limit_mb";
pub const MOUNTS_KEY: &str = "pi.mounts";

/// Service limits and timeouts. They are read again on every watchdog tick, so
/// changes in the database apply without a restart.
#[derive(Debug, Clone)]
pub struct Settings {
    pub max_instances: i64,
    pub max_per_user: i64,
    pub idle_timeout: Duration,
    pub watchdog_interval: Duration,
    pub memory_limit_mb: i64,
    pub mounts: Vec<icarus_core::BindMount>,
}

/// Find a person by external id, or create one if it does not exist yet.
pub async fn find_or_create_user(
    db: &DatabaseConnection,
    external_id: &str,
    display_name: &str,
) -> Result<app_user::Model, DbErr> {
    if let Some(user) = app_user::Entity::find()
        .filter(app_user::Column::ExternalId.eq(external_id))
        .one(db)
        .await?
    {
        return Ok(user);
    }
    // Chats and the profile load at the same time: the loser of the insert race must
    // find the row the winner created instead of failing the whole request.
    app_user::Entity::insert(app_user::ActiveModel {
        id: Set(Uuid::new_v4()),
        external_id: Set(external_id.to_owned()),
        display_name: Set(display_name.to_owned()),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::column(app_user::Column::ExternalId)
            .do_nothing()
            .to_owned(),
    )
    .exec_without_returning(db)
    .await?;

    app_user::Entity::find()
        .filter(app_user::Column::ExternalId.eq(external_id))
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("app_user".to_owned()))
}

/// Store the avatar MIME (and the moment it changed), or clear both.
/// The image itself lives on disk: `<data>/avatars/<user_id>`.
pub async fn set_user_avatar(
    db: &DatabaseConnection,
    user_id: Uuid,
    mime: Option<&str>,
) -> Result<app_user::Model, DbErr> {
    let mut user: app_user::ActiveModel = app_user::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("app_user".to_owned()))?
        .into();
    user.avatar_mime = Set(mime.map(str::to_owned));
    user.avatar_updated_at = Set(mime.map(|_| Utc::now()));
    user.update(db).await
}

/// Save the interface language chosen in the settings.
pub async fn set_user_ui_language(
    db: &DatabaseConnection,
    user_id: Uuid,
    language: &str,
) -> Result<app_user::Model, DbErr> {
    let mut user: app_user::ActiveModel = app_user::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("app_user".to_owned()))?
        .into();
    user.ui_language = Set(language.to_owned());
    user.update(db).await
}

/// Save the time zone chosen in the settings, or clear it back to auto/UTC.
pub async fn set_user_timezone(
    db: &DatabaseConnection,
    user_id: Uuid,
    timezone: Option<&str>,
) -> Result<app_user::Model, DbErr> {
    let mut user: app_user::ActiveModel = app_user::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("app_user".to_owned()))?
        .into();
    user.timezone = Set(timezone.map(str::to_owned));
    user.update(db).await
}

/// Save the Telegram username, bot language, interface language and/or time zone in one
/// update. The Telegram username is stored without `@` and in lower case: Telegram usernames are
/// case-insensitive, and a database unique index keeps one username to one person.
pub async fn update_profile_fields(
    db: &DatabaseConnection,
    user_id: Uuid,
    telegram: Option<Option<&str>>,
    bot_language: Option<&str>,
    ui_language: Option<&str>,
    timezone: Option<Option<&str>>,
) -> Result<app_user::Model, DbErr> {
    let existing = app_user::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("app_user".to_owned()))?;
    let previous_telegram = existing.telegram.clone();
    let mut user: app_user::ActiveModel = existing.into();
    if let Some(telegram) = telegram {
        let cleaned = telegram
            .map(|value| value.trim().trim_start_matches('@').to_lowercase())
            .filter(|value| !value.is_empty());
        if previous_telegram.as_deref() != cleaned.as_deref() {
            // A different Telegram account must prove itself by messaging the bot again.
            user.telegram_chat_id = Set(None);
        }
        user.telegram = Set(cleaned);
    }
    if let Some(language) = bot_language {
        user.bot_language = Set(language.to_owned());
    }
    if let Some(language) = ui_language {
        user.ui_language = Set(language.to_owned());
    }
    if let Some(timezone) = timezone {
        user.timezone = Set(timezone.map(str::to_owned));
    }
    user.update(db).await.map_err(|error| {
        if error.to_string().contains("app_user_telegram_unique") {
            DbErr::Custom("this Telegram username is already linked to another person".into())
        } else {
            error
        }
    })
}

/// Remember the numeric Telegram chat id of a private conversation with the person.
pub async fn set_user_telegram_chat_id(
    db: &DatabaseConnection,
    user_id: Uuid,
    chat_id: i64,
) -> Result<app_user::Model, DbErr> {
    let current = app_user::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("app_user".to_owned()))?;
    if current.telegram_chat_id == Some(chat_id) {
        return Ok(current);
    }
    let mut user: app_user::ActiveModel = current.into();
    user.telegram_chat_id = Set(Some(chat_id));
    user.update(db).await
}

/// Capture the numeric Telegram chat id only while the profile still links the same username.
/// `None` means the username changed between lookup and capture; the caller must not attach the
/// message to the old identity.
pub async fn capture_user_telegram_chat_id(
    db: &DatabaseConnection,
    user_id: Uuid,
    chat_id: i64,
    expected_telegram: &str,
) -> Result<Option<app_user::Model>, DbErr> {
    let updated = db
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "update app_user set telegram_chat_id = $1
             where id = $2 and telegram = $3 and telegram_chat_id is distinct from $1",
            [
                chat_id.into(),
                user_id.into(),
                expected_telegram.to_owned().into(),
            ],
        ))
        .await?;
    let user = app_user::Entity::find_by_id(user_id).one(db).await?;
    if updated.rows_affected() == 0 {
        // Either the value was already current, or the username no longer matches. The caller
        // checks the returned row's telegram against `expected_telegram` to tell the two apart.
        return Ok(user.filter(|row| row.telegram.as_deref() == Some(expected_telegram)));
    }
    Ok(user)
}

/// Compatibility wrapper for callers that only touch Telegram/bot language.
pub async fn update_user_profile(
    db: &DatabaseConnection,
    user_id: Uuid,
    telegram: Option<Option<&str>>,
    bot_language: Option<&str>,
) -> Result<app_user::Model, DbErr> {
    update_profile_fields(db, user_id, telegram, bot_language, None, None).await
}

/// Find the person who linked this Telegram username. Case-insensitive, `@` ignored.
pub async fn find_user_by_telegram(
    db: &DatabaseConnection,
    username: &str,
) -> Result<Option<app_user::Model>, DbErr> {
    let wanted = username.trim().trim_start_matches('@').to_lowercase();
    if wanted.is_empty() {
        return Ok(None);
    }
    let matches: Vec<app_user::Model> = app_user::Entity::find()
        .filter(app_user::Column::Telegram.is_not_null())
        .all(db)
        .await?
        .into_iter()
        .filter(|user| {
            user.telegram
                .as_deref()
                .is_some_and(|value| value.trim().trim_start_matches('@').to_lowercase() == wanted)
        })
        .collect();
    if matches.len() > 1 {
        tracing::warn!(username = %wanted, count = matches.len(), "ambiguous Telegram username mapping");
        return Ok(None);
    }
    Ok(matches.into_iter().next())
}

/// Create a conversation. Messages are not written here — only the link between the owner and the pi session.
pub async fn create_chat(
    db: &DatabaseConnection,
    owner_id: Uuid,
    conversation_id: &str,
    pi_session_id: &str,
    title: Option<&str>,
) -> Result<chat::Model, DbErr> {
    create_chat_marked(
        db,
        owner_id,
        conversation_id,
        pi_session_id,
        title,
        false,
        false,
    )
    .await
}

/// A hidden chat the owner may read but not write: a scheduled task's run conversation.
pub async fn create_read_only_chat(
    db: &DatabaseConnection,
    owner_id: Uuid,
    conversation_id: &str,
    pi_session_id: &str,
    title: Option<&str>,
) -> Result<chat::Model, DbErr> {
    create_chat_marked(
        db,
        owner_id,
        conversation_id,
        pi_session_id,
        title,
        true,
        false,
    )
    .await
}

/// A private conversation: a normal chat whose workspace and memory are read-only.
pub async fn create_private_chat(
    db: &DatabaseConnection,
    owner_id: Uuid,
    conversation_id: &str,
    pi_session_id: &str,
    title: Option<&str>,
) -> Result<chat::Model, DbErr> {
    create_chat_marked(
        db,
        owner_id,
        conversation_id,
        pi_session_id,
        title,
        false,
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn create_chat_marked(
    db: &DatabaseConnection,
    owner_id: Uuid,
    conversation_id: &str,
    pi_session_id: &str,
    title: Option<&str>,
    read_only: bool,
    private: bool,
) -> Result<chat::Model, DbErr> {
    let chat = chat::ActiveModel {
        id: Set(Uuid::new_v4()),
        owner_id: Set(owner_id),
        conversation_id: Set(conversation_id.to_owned()),
        pi_session_id: Set(pi_session_id.to_owned()),
        title: Set(title.map(str::to_owned)),
        last_channel: Set(String::new()),
        read_only: Set(read_only),
        private: Set(private),
        ..Default::default()
    }
    .insert(db)
    .await?;
    permissions::own(db, CHAT, chat.id, owner_id).await?;
    Ok(chat)
}

/// Mirror the grants of one object onto a new chat: a scheduled-run chat is readable by exactly
/// the people who can read the artifact it belongs to.
pub async fn copy_object_access(
    db: &DatabaseConnection,
    from_kind: &str,
    from_id: Uuid,
    to_kind: &str,
    to_id: Uuid,
) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "insert into object_access
            (object_kind, object_id, subject_kind, subject_id, role, created_at, updated_at)
         select $3, $4, subject_kind, subject_id, role, now(), now()
         from object_access
         where object_kind = $1 and object_id = $2
         on conflict (object_kind, object_id, subject_kind, subject_id)
         do update set role = excluded.role, updated_at = now()",
        [
            from_kind.to_owned().into(),
            from_id.into(),
            to_kind.to_owned().into(),
            to_id.into(),
        ],
    ))
    .await?;
    Ok(())
}

pub async fn find_chat_by_conversation_id(
    db: &DatabaseConnection,
    conversation_id: &str,
) -> Result<Option<chat::Model>, DbErr> {
    chat::Entity::find()
        .filter(chat::Column::ConversationId.eq(conversation_id))
        .one(db)
        .await
}

pub async fn find_chat(db: &DatabaseConnection, id: Uuid) -> Result<Option<chat::Model>, DbErr> {
    chat::Entity::find_by_id(id).one(db).await
}

/// The conversations behind a set of panel items, in one query instead of one per row.
pub async fn find_chats(
    db: &DatabaseConnection,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, chat::Model>, DbErr> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = chat::Entity::find()
        .filter(chat::Column::Id.is_in(ids.to_vec()))
        .all(db)
        .await?;
    Ok(rows.into_iter().map(|chat| (chat.id, chat)).collect())
}

pub async fn set_chat_last_channel(
    db: &DatabaseConnection,
    chat_id: Uuid,
    channel: &str,
) -> Result<(), DbErr> {
    chat::Entity::update_many()
        .set(chat::ActiveModel {
            last_channel: Set(channel.to_owned()),
            ..Default::default()
        })
        .filter(chat::Column::Id.eq(chat_id))
        .exec(db)
        .await?;
    Ok(())
}

/// The chat bound to an external channel place, if any.
pub async fn find_channel_place(
    db: &DatabaseConnection,
    channel: &str,
    external_chat: &str,
    external_thread: &str,
    external_user: &str,
) -> Result<Option<channel_place::Model>, DbErr> {
    channel_place::Entity::find()
        .filter(channel_place::Column::Channel.eq(channel))
        .filter(channel_place::Column::ExternalChat.eq(external_chat))
        .filter(channel_place::Column::ExternalThread.eq(external_thread))
        .filter(channel_place::Column::ExternalUser.eq(external_user))
        .one(db)
        .await
}

pub async fn create_channel_place(
    db: &DatabaseConnection,
    channel: &str,
    external_chat: &str,
    external_thread: &str,
    external_user: &str,
    chat_id: Uuid,
    metadata: Value,
) -> Result<channel_place::Model, DbErr> {
    channel_place::Entity::insert(channel_place::ActiveModel {
        id: Set(Uuid::new_v4()),
        channel: Set(channel.to_owned()),
        external_chat: Set(external_chat.to_owned()),
        external_thread: Set(external_thread.to_owned()),
        external_user: Set(external_user.to_owned()),
        chat_id: Set(chat_id),
        metadata: Set(metadata),
        ..Default::default()
    })
    .exec_with_returning(db)
    .await
}

pub async fn channel_places_for_chat(
    db: &DatabaseConnection,
    chat_id: Uuid,
) -> Result<Vec<channel_place::Model>, DbErr> {
    channel_place::Entity::find()
        .filter(channel_place::Column::ChatId.eq(chat_id))
        .all(db)
        .await
}

pub async fn update_channel_place_metadata(
    db: &DatabaseConnection,
    place_id: Uuid,
    metadata: Value,
) -> Result<channel_place::Model, DbErr> {
    let mut place: channel_place::ActiveModel = channel_place::Entity::find_by_id(place_id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("channel_place".to_owned()))?
        .into();
    place.metadata = Set(metadata);
    place.updated_at = Set(Utc::now());
    place.update(db).await
}

pub async fn delete_channel_place(db: &DatabaseConnection, place_id: Uuid) -> Result<(), DbErr> {
    channel_place::Entity::delete_by_id(place_id)
        .exec(db)
        .await?;
    Ok(())
}

/// The one validation shared by the panel and plugin APIs for a folder name.
pub fn clean_folder_name(raw: &str) -> Result<String, &'static str> {
    icarus_core::clean_folder_name(raw)
}

/// Create a chat folder.
pub async fn create_folder(
    db: &DatabaseConnection,
    owner_id: Uuid,
    name: &str,
) -> Result<chat_folder::Model, DbErr> {
    chat_folder::ActiveModel {
        id: Set(Uuid::new_v4()),
        owner_id: Set(owner_id),
        name: Set(name.to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
}

/// The owner's folders in alphabetical order, as the panel shows them.
pub async fn list_folders(
    db: &DatabaseConnection,
    owner_id: Uuid,
) -> Result<Vec<chat_folder::Model>, DbErr> {
    chat_folder::Entity::find()
        .filter(chat_folder::Column::OwnerId.eq(owner_id))
        .order_by_asc(chat_folder::Column::Name)
        .all(db)
        .await
}

pub async fn find_folder(
    db: &DatabaseConnection,
    id: Uuid,
) -> Result<Option<chat_folder::Model>, DbErr> {
    chat_folder::Entity::find_by_id(id).one(db).await
}

/// Rename a folder or store its collapsed state. Only the folder's owner can change it.
pub async fn update_folder(
    db: &DatabaseConnection,
    id: Uuid,
    owner_id: Uuid,
    name: Option<&str>,
    collapsed: Option<bool>,
) -> Result<chat_folder::Model, DbErr> {
    let mut folder: chat_folder::ActiveModel = chat_folder::Entity::find_by_id(id)
        .one(db)
        .await?
        .filter(|folder| folder.owner_id == owner_id)
        .ok_or_else(|| DbErr::RecordNotFound("chat_folder".to_owned()))?
        .into();
    if let Some(name) = name {
        folder.name = Set(name.to_owned());
    }
    if let Some(collapsed) = collapsed {
        folder.collapsed = Set(collapsed);
    }
    folder.update(db).await
}

/// Delete an owner's folder and return its items to the inbox. Returns how many moved.
pub async fn delete_folder(
    db: &DatabaseConnection,
    id: Uuid,
    owner_id: Uuid,
) -> Result<u64, DbErr> {
    let txn = db.begin().await?;
    let moved = panel_item_state::Entity::update_many()
        .set(panel_item_state::ActiveModel {
            folder_id: Set(None),
            ..Default::default()
        })
        .filter(panel_item_state::Column::FolderId.eq(id))
        .filter(panel_item_state::Column::UserId.eq(owner_id))
        .exec(&txn)
        .await?
        .rows_affected;
    let deleted = chat_folder::Entity::delete_many()
        .filter(chat_folder::Column::Id.eq(id))
        .filter(chat_folder::Column::OwnerId.eq(owner_id))
        .exec(&txn)
        .await?
        .rows_affected;
    if deleted == 0 {
        txn.rollback().await?;
        return Err(DbErr::RecordNotFound("chat_folder".to_owned()));
    }
    txn.commit().await?;
    Ok(moved)
}

/// The groups a person belongs to: group-scoped plugin settings resolve through them.
pub async fn user_groups(db: &DatabaseConnection, user_id: Uuid) -> Result<Vec<Uuid>, DbErr> {
    Ok(group_member::Entity::find()
        .filter(group_member::Column::UserId.eq(user_id))
        .all(db)
        .await?
        .into_iter()
        .map(|row| row.group_id)
        .collect())
}

/// Everyone the service has seen, in display-name order. A person appears here when the
/// SSO proxy signs them in.
pub async fn list_users(db: &DatabaseConnection) -> Result<Vec<app_user::Model>, DbErr> {
    app_user::Entity::find()
        .order_by_asc(app_user::Column::DisplayName)
        .all(db)
        .await
}

pub async fn find_user(
    db: &DatabaseConnection,
    id: Uuid,
) -> Result<Option<app_user::Model>, DbErr> {
    app_user::Entity::find_by_id(id).one(db).await
}

/// Change a person's access level: `guest`, `user` or `admin`.
pub async fn set_user_role(
    db: &DatabaseConnection,
    user_id: Uuid,
    role: &str,
) -> Result<app_user::Model, DbErr> {
    let mut user: app_user::ActiveModel = app_user::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("app_user".to_owned()))?
        .into();
    user.role = Set(role.to_owned());
    user.update(db).await
}

pub async fn create_group(db: &DatabaseConnection, name: &str) -> Result<app_group::Model, DbErr> {
    app_group::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set(name.to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
}

/// The groups with their members, in name order.
pub async fn list_groups(
    db: &DatabaseConnection,
) -> Result<Vec<(app_group::Model, Vec<app_user::Model>)>, DbErr> {
    app_group::Entity::find()
        .find_with_related(app_user::Entity)
        .order_by_asc(app_group::Column::Name)
        .all(db)
        .await
}

pub async fn find_group(
    db: &DatabaseConnection,
    id: Uuid,
) -> Result<Option<app_group::Model>, DbErr> {
    app_group::Entity::find_by_id(id).one(db).await
}

/// The people in a group.
pub async fn group_members(
    db: &DatabaseConnection,
    group_id: Uuid,
) -> Result<Vec<app_user::Model>, DbErr> {
    Ok(app_group::Entity::find_by_id(group_id)
        .find_with_related(app_user::Entity)
        .all(db)
        .await?
        .pop()
        .map(|(_, members)| members)
        .unwrap_or_default())
}

pub async fn rename_group(
    db: &DatabaseConnection,
    id: Uuid,
    name: &str,
) -> Result<app_group::Model, DbErr> {
    let mut group: app_group::ActiveModel = find_group(db, id)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("app_group".to_owned()))?
        .into();
    group.name = Set(name.to_owned());
    group.update(db).await
}

pub async fn delete_group(db: &DatabaseConnection, id: Uuid) -> Result<(), DbErr> {
    permissions::forget_group(db, id).await?;
    app_group::Entity::delete_by_id(id).exec(db).await?;
    Ok(())
}

/// Add a person to a group. Already a member — nothing to do.
pub async fn add_group_member(
    db: &DatabaseConnection,
    group_id: Uuid,
    user_id: Uuid,
) -> Result<(), DbErr> {
    group_member::Entity::insert(group_member::ActiveModel {
        group_id: Set(group_id),
        user_id: Set(user_id),
    })
    .on_conflict(
        OnConflict::columns([group_member::Column::GroupId, group_member::Column::UserId])
            .do_nothing()
            .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    Ok(())
}

pub async fn remove_group_member(
    db: &DatabaseConnection,
    group_id: Uuid,
    user_id: Uuid,
) -> Result<(), DbErr> {
    group_member::Entity::delete_many()
        .filter(group_member::Column::GroupId.eq(group_id))
        .filter(group_member::Column::UserId.eq(user_id))
        .exec(db)
        .await?;
    Ok(())
}

/// Whether the person is in the group. A group key is readable by its members.
pub async fn is_group_member(
    db: &DatabaseConnection,
    group_id: Uuid,
    user_id: Uuid,
) -> Result<bool, DbErr> {
    let found = group_member::Entity::find()
        .filter(group_member::Column::GroupId.eq(group_id))
        .filter(group_member::Column::UserId.eq(user_id))
        .count(db)
        .await?;
    Ok(found > 0)
}

/// The owner's conversations: the most recently touched first. The panel groups
/// them into "Pinned", folders and "Recent".
pub async fn list_chats(
    db: &DatabaseConnection,
    owner_id: Uuid,
) -> Result<Vec<chat::Model>, DbErr> {
    chat::Entity::find()
        .filter(chat::Column::OwnerId.eq(owner_id))
        .order_by_desc(chat::Column::UpdatedAt)
        .limit(100)
        .all(db)
        .await
}

/// Chat statistics for `/stats`: stored message counts and last activity, plus the persistent
/// token/model/cost totals accumulated across snapshots, compaction and `/clear`.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatStatistics {
    pub user_messages: i64,
    pub assistant_messages: i64,
    pub last_activity: Option<DateTime<Utc>>,
    pub usage_messages: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub total_tokens: i64,
    pub cost_usd: Option<f64>,
    pub cost_messages: i64,
    pub models: Vec<String>,
}

impl ChatStatistics {
    pub fn message_count(&self) -> i64 {
        self.user_messages + self.assistant_messages
    }
}

pub async fn chat_statistics(
    db: &DatabaseConnection,
    chat_id: Uuid,
) -> Result<ChatStatistics, DbErr> {
    let activity = db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            r#"
            SELECT
                count(*) FILTER (WHERE role = 'user')::bigint AS user_messages,
                count(*) FILTER (WHERE role = 'assistant')::bigint AS assistant_messages,
                max(CASE
                    WHEN role <> 'clear' THEN COALESCE(
                        CASE
                            WHEN jsonb_typeof(payload->'timestamp') = 'number'
                                 AND (payload->>'timestamp') ~ '^-?[0-9]+$'
                            THEN CASE
                                WHEN (payload->>'timestamp')::bigint < 1000000000000
                                THEN (payload->>'timestamp')::bigint * 1000
                                ELSE (payload->>'timestamp')::bigint
                            END
                        END,
                        (extract(epoch FROM created_at) * 1000)::bigint
                    )
                END) AS last_activity_ms
            FROM chat_message
            WHERE chat_id = $1
            "#,
            [chat_id.into()],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("chat_message".to_owned()))?;
    let user_messages: i64 = activity.try_get("", "user_messages")?;
    let assistant_messages: i64 = activity.try_get("", "assistant_messages")?;
    let last_activity_ms: Option<i64> = activity.try_get("", "last_activity_ms")?;
    let last_activity = last_activity_ms.and_then(DateTime::<Utc>::from_timestamp_millis);

    let usage = db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            r#"
            SELECT
                count(*)::bigint AS usage_messages,
                COALESCE(SUM(input_tokens), 0)::bigint AS input_tokens,
                COALESCE(SUM(output_tokens), 0)::bigint AS output_tokens,
                COALESCE(SUM(cache_read_tokens), 0)::bigint AS cache_read_tokens,
                COALESCE(SUM(cache_write_tokens), 0)::bigint AS cache_write_tokens,
                COALESCE(SUM(total_tokens), 0)::bigint AS total_tokens,
                SUM(cost_usd) AS cost_usd,
                count(cost_usd)::bigint AS cost_messages
            FROM chat_usage
            WHERE chat_id = $1
            "#,
            [chat_id.into()],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("chat_usage".to_owned()))?;
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            r#"
            SELECT DISTINCT provider, model
            FROM chat_usage
            WHERE chat_id = $1
              AND (provider <> '' OR model <> '')
            ORDER BY provider, model
            "#,
            [chat_id.into()],
        ))
        .await?;
    let mut models = Vec::with_capacity(rows.len());
    for row in rows {
        let provider: String = row.try_get("", "provider")?;
        let model: String = row.try_get("", "model")?;
        let label = match (provider.trim().is_empty(), model.trim().is_empty()) {
            (false, false) => format!("{}/{}", provider.trim(), model.trim()),
            (false, true) => provider.trim().to_owned(),
            (true, false) => model.trim().to_owned(),
            (true, true) => continue,
        };
        models.push(label);
    }
    Ok(ChatStatistics {
        user_messages,
        assistant_messages,
        last_activity,
        usage_messages: usage.try_get("", "usage_messages")?,
        input_tokens: usage.try_get("", "input_tokens")?,
        output_tokens: usage.try_get("", "output_tokens")?,
        cache_read_tokens: usage.try_get("", "cache_read_tokens")?,
        cache_write_tokens: usage.try_get("", "cache_write_tokens")?,
        total_tokens: usage.try_get("", "total_tokens")?,
        cost_usd: usage.try_get("", "cost_usd")?,
        cost_messages: usage.try_get("", "cost_messages")?,
        models,
    })
}

/// The chat's history snapshot in message order.
pub async fn chat_history(
    db: &DatabaseConnection,
    chat_id: Uuid,
) -> Result<Vec<chat_message::Model>, DbErr> {
    chat_message::Entity::find()
        .filter(chat_message::Column::ChatId.eq(chat_id))
        .order_by_asc(chat_message::Column::Seq)
        .all(db)
        .await
}

/// The history the panel renders, without the image blobs tool results and attachments carry.
///
/// The feed only shows text, tool names and the first 4000 characters of a tool result, so
/// sending multi-megabyte base64 screenshots out of PostgreSQL and parsing them in Rust is pure
/// waste. The projection keeps every field `history` reads and keeps the same truncation result.
pub async fn chat_history_for_display(
    db: &DatabaseConnection,
    chat_id: Uuid,
) -> Result<Vec<chat_message::Model>, DbErr> {
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            r#"
            SELECT
                id, chat_id, seq, role, session_id, created_at,
                CASE role
                    WHEN 'toolResult' THEN jsonb_build_object(
                        'role', payload->'role',
                        'timestamp', payload->'timestamp',
                        'toolCallId', payload->'toolCallId',
                        'isError', payload->'isError',
                        'details', payload->'details',
                        'content', CASE jsonb_typeof(payload->'content')
                            WHEN 'string' THEN to_jsonb(left(payload->>'content', 8000))
                            WHEN 'array' THEN COALESCE((
                                SELECT jsonb_agg(jsonb_build_object(
                                    'type', 'text',
                                    'text', left(part->>'text', 8000)
                                ) ORDER BY ord)
                                FROM jsonb_array_elements(payload->'content')
                                    WITH ORDINALITY AS t(part, ord)
                                WHERE jsonb_typeof(part) = 'object'
                                  AND jsonb_typeof(part->'text') = 'string'
                            ), '[]'::jsonb)
                            ELSE payload->'content'
                        END
                    )
                    WHEN 'assistant' THEN jsonb_build_object(
                        'role', payload->'role',
                        'timestamp', payload->'timestamp',
                        'stopReason', payload->'stopReason',
                        'errorMessage', payload->'errorMessage',
                        'content', CASE jsonb_typeof(payload->'content')
                            WHEN 'array' THEN COALESCE((
                                SELECT jsonb_agg(
                                    CASE part->>'type'
                                        WHEN 'text' THEN jsonb_build_object(
                                            'type', 'text', 'text', part->'text')
                                        WHEN 'thinking' THEN jsonb_build_object(
                                            'type', 'thinking', 'thinking', part->'thinking')
                                        WHEN 'toolCall' THEN jsonb_build_object(
                                            'type', 'toolCall', 'id', part->'id',
                                            'name', part->'name', 'arguments', part->'arguments')
                                    END ORDER BY ord)
                                FROM jsonb_array_elements(payload->'content')
                                    WITH ORDINALITY AS t(part, ord)
                                WHERE part->>'type' IN ('text', 'thinking', 'toolCall')
                            ), '[]'::jsonb)
                            ELSE payload->'content'
                        END
                    )
                    WHEN 'user' THEN jsonb_build_object(
                        'role', payload->'role',
                        'timestamp', payload->'timestamp',
                        'content', CASE jsonb_typeof(payload->'content')
                            WHEN 'string' THEN payload->'content'
                            WHEN 'array' THEN COALESCE((
                                SELECT jsonb_agg(jsonb_build_object(
                                    'type', 'text', 'text', part->'text'
                                ) ORDER BY ord)
                                FROM jsonb_array_elements(payload->'content')
                                    WITH ORDINALITY AS t(part, ord)
                                WHERE jsonb_typeof(part) = 'object'
                                  AND jsonb_typeof(part->'text') = 'string'
                            ), '[]'::jsonb)
                            ELSE payload->'content'
                        END
                    )
                    ELSE payload
                END AS payload
            FROM chat_message
            WHERE chat_id = $1
              AND role IN ('user', 'assistant', 'toolResult', 'clear')
            ORDER BY seq
            "#,
            [chat_id.into()],
        ))
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok(chat_message::Model {
                id: row.try_get("", "id")?,
                chat_id: row.try_get("", "chat_id")?,
                seq: row.try_get("", "seq")?,
                role: row.try_get("", "role")?,
                payload: row.try_get("", "payload")?,
                session_id: row.try_get("", "session_id")?,
                created_at: row.try_get("", "created_at")?,
            })
        })
        .collect()
}

/// Search normalization shared by titles and message text: trim, lowercase ASCII `A-Z` and
/// Russian Cyrillic uppercase `U+0410..=U+042F` plus `U+0401`, mapping `U+0401` to `U+0451`
/// and then `U+0451` to `U+0435`; all other Unicode characters stay unchanged. The SQL
/// translation in [`chat_ids_matching_search`] maps exactly the same set.
pub(crate) fn normalize_search(text: &str) -> String {
    text.trim()
        .chars()
        .map(|c| match c {
            'A'..='Z' => char::from(c as u8 + 32),
            '\u{0410}'..='\u{042F}' => char::from_u32(c as u32 + 32).expect("Cyrillic lowercase"),
            '\u{0401}' => '\u{0451}',
            _ => c,
        })
        .collect::<String>()
        .replace('\u{0451}', "\u{0435}")
}

/// The given chats with a user or assistant message containing `needle`: case-insensitive,
/// `yo` treated as `ye`, `%` and `_` literal. `needle` is normalized here, so callers may pass
/// raw user input. User text stops before the attachment note; array content uses its text
/// parts, as [`crate::pi::content_text`] does. The message text is normalized once on write into
/// `chat_message.search_text` by a database trigger.
pub async fn chat_ids_matching_search(
    db: &DatabaseConnection,
    chat_ids: &[Uuid],
    needle: &str,
) -> Result<Vec<Uuid>, DbErr> {
    let needle = normalize_search(needle);
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            r#"
            SELECT DISTINCT chat_id
            FROM chat_message
            WHERE chat_id = ANY($2)
              AND role IN ('user', 'assistant')
              AND strpos(search_text, $1) > 0
            "#,
            [needle.into(), chat_ids.to_vec().into()],
        ))
        .await?;
    rows.iter().map(|row| row.try_get("", "chat_id")).collect()
}

/// The owner's conversations, newest first.
pub async fn list_chats_by_owner(
    db: &DatabaseConnection,
    owner_id: Uuid,
) -> Result<Vec<chat::Model>, DbErr> {
    chat::Entity::find()
        .filter(chat::Column::OwnerId.eq(owner_id))
        .order_by_desc(chat::Column::CreatedAt)
        .all(db)
        .await
}

/// The reply is ready: the chat becomes unread until it is opened. Returns whether the row
/// changed, so opening an already-read chat does not emit another sidebar event.
pub async fn mark_chat_read(db: &DatabaseConnection, chat_id: Uuid) -> Result<bool, DbErr> {
    let result = chat::Entity::update_many()
        .set(chat::ActiveModel {
            unread: Set(false),
            ..Default::default()
        })
        .filter(chat::Column::Id.eq(chat_id))
        .filter(chat::Column::Unread.eq(true))
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

pub async fn update_chat_title(
    db: &DatabaseConnection,
    chat_id: Uuid,
    title: Option<&str>,
) -> Result<chat::Model, DbErr> {
    let mut chat: chat::ActiveModel = chat::Entity::find_by_id(chat_id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("chat".to_owned()))?
        .into();
    chat.title = Set(title.map(str::to_owned));
    chat.updated_at = Set(Utc::now());
    chat.update(db).await
}

/// The chat's row in the left panel, when it has one: a chat without an item is hidden.
pub async fn panel_item_for_chat(
    db: &DatabaseConnection,
    chat_id: Uuid,
) -> Result<Option<panel_item::Model>, DbErr> {
    panel_item::Entity::find()
        .filter(panel_item::Column::ChatId.eq(chat_id))
        .one(db)
        .await
}

/// Make a chat visible in the panel. Its id doubles as the item id: a route or a tool that
/// names a chat names the row the sidebar shows.
pub async fn create_chat_item(
    db: &DatabaseConnection,
    chat: &chat::Model,
) -> Result<panel_item::Model, DbErr> {
    panel_item::ActiveModel {
        id: Set(chat.id),
        owner_id: Set(chat.owner_id),
        kind: Set("chat".to_owned()),
        chat_id: Set(Some(chat.id)),
        ..Default::default()
    }
    .insert(db)
    .await
}

/// Create an item the panel shows. A chat item points at its conversation; anything else
/// belongs to a plugin and carries its own type, title and icon.
#[allow(clippy::too_many_arguments)]
pub async fn create_panel_item(
    db: &DatabaseConnection,
    owner_id: Uuid,
    id: Uuid,
    kind: &str,
    plugin: Option<&str>,
    chat_id: Option<Uuid>,
    title: Option<&str>,
    icon: Option<&str>,
) -> Result<panel_item::Model, DbErr> {
    panel_item::ActiveModel {
        id: Set(id),
        owner_id: Set(owner_id),
        kind: Set(kind.to_owned()),
        plugin: Set(plugin.map(str::to_owned)),
        chat_id: Set(chat_id),
        title: Set(title.map(str::to_owned)),
        icon: Set(icon.map(str::to_owned)),
        ..Default::default()
    }
    .insert(db)
    .await
}

/// The moment the sidebar sorts an item by. A chat row follows its conversation; any other
/// object follows its own row, not the hidden chat behind it.
pub fn item_touched(item: &panel_item::Model, chat: Option<&chat::Model>) -> DateTime<Utc> {
    if item.kind == "chat" {
        chat.map(|chat| chat.updated_at).unwrap_or(item.updated_at)
    } else {
        item.updated_at
    }
}

/// Every item the owner sees in the panel, most recently touched first.
pub async fn list_panel_items(
    db: &DatabaseConnection,
    owner_id: Uuid,
) -> Result<Vec<panel_item::Model>, DbErr> {
    panel_item::Entity::find()
        .filter(panel_item::Column::OwnerId.eq(owner_id))
        .order_by_desc(panel_item::Column::UpdatedAt)
        .limit(200)
        .all(db)
        .await
}

/// Every panel item, before the per-viewer access filter.
pub async fn list_all_panel_items(
    db: &DatabaseConnection,
) -> Result<Vec<panel_item::Model>, DbErr> {
    panel_item::Entity::find()
        .order_by_desc(panel_item::Column::UpdatedAt)
        .all(db)
        .await
}

pub async fn find_panel_item(
    db: &DatabaseConnection,
    id: Uuid,
) -> Result<Option<panel_item::Model>, DbErr> {
    panel_item::Entity::find_by_id(id).one(db).await
}

pub async fn delete_panel_item(db: &DatabaseConnection, id: Uuid) -> Result<(), DbErr> {
    panel_item::Entity::delete_by_id(id).exec(db).await?;
    Ok(())
}

/// Rename a non-chat item. A chat item takes its title from the chat.
pub async fn update_panel_item_title(
    db: &DatabaseConnection,
    id: Uuid,
    title: &str,
) -> Result<panel_item::Model, DbErr> {
    let mut item: panel_item::ActiveModel = panel_item::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("panel_item".to_owned()))?
        .into();
    item.title = Set(Some(title.to_owned()));
    item.updated_at = Set(Utc::now());
    item.update(db).await
}

/// One person's layout for one item, absent when they have never arranged it.
pub async fn panel_item_state(
    db: &DatabaseConnection,
    item_id: Uuid,
    user_id: Uuid,
) -> Result<Option<panel_item_state::Model>, DbErr> {
    panel_item_state::Entity::find()
        .filter(panel_item_state::Column::ItemId.eq(item_id))
        .filter(panel_item_state::Column::UserId.eq(user_id))
        .one(db)
        .await
}

/// One person's layout for every item they have arranged, keyed by item id.
pub async fn panel_item_states_for_user(
    db: &DatabaseConnection,
    user_id: Uuid,
) -> Result<HashMap<Uuid, panel_item_state::Model>, DbErr> {
    Ok(panel_item_state::Entity::find()
        .filter(panel_item_state::Column::UserId.eq(user_id))
        .all(db)
        .await?
        .into_iter()
        .map(|state| (state.item_id, state))
        .collect())
}

/// Every viewer's layout for one item, keyed by user id.
pub async fn panel_item_states_for_item(
    db: &DatabaseConnection,
    item_id: Uuid,
) -> Result<HashMap<Uuid, panel_item_state::Model>, DbErr> {
    Ok(panel_item_state::Entity::find()
        .filter(panel_item_state::Column::ItemId.eq(item_id))
        .all(db)
        .await?
        .into_iter()
        .map(|state| (state.user_id, state))
        .collect())
}

/// Pin or unpin an item in one person's sidebar. This does not change the "Recent" order.
/// Mark a plugin object as changed without renaming it: it moves to the top of the sidebar.
pub async fn touch_panel_item(
    db: &DatabaseConnection,
    id: Uuid,
) -> Result<panel_item::Model, DbErr> {
    let mut item: panel_item::ActiveModel = panel_item::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("panel_item".to_owned()))?
        .into();
    item.updated_at = Set(Utc::now());
    item.update(db).await
}

/// Mark a plugin item as a recurring task or back to a plain one.
pub async fn set_panel_item_scheduled(
    db: &DatabaseConnection,
    id: Uuid,
    scheduled: bool,
) -> Result<panel_item::Model, DbErr> {
    let mut item: panel_item::ActiveModel = panel_item::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("panel_item".to_owned()))?
        .into();
    item.scheduled = Set(scheduled);
    item.update(db).await
}

pub async fn set_panel_item_pinned(
    db: &DatabaseConnection,
    user_id: Uuid,
    item_id: Uuid,
    pinned: bool,
) -> Result<panel_item_state::Model, DbErr> {
    panel_item_state::Entity::insert(panel_item_state::ActiveModel {
        item_id: Set(item_id),
        user_id: Set(user_id),
        pinned: Set(pinned),
        archived: Set(false),
        folder_id: Set(None),
        updated_at: Set(Utc::now()),
    })
    .on_conflict(
        OnConflict::columns([
            panel_item_state::Column::ItemId,
            panel_item_state::Column::UserId,
        ])
        .update_columns([
            panel_item_state::Column::Pinned,
            panel_item_state::Column::UpdatedAt,
        ])
        .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    panel_item_state(db, item_id, user_id)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("panel_item_state".to_owned()))
}

/// Move an item into or out of one person's archive. This does not change the "Recent" order.
pub async fn set_panel_item_archived(
    db: &DatabaseConnection,
    user_id: Uuid,
    item_id: Uuid,
    archived: bool,
) -> Result<panel_item_state::Model, DbErr> {
    panel_item_state::Entity::insert(panel_item_state::ActiveModel {
        item_id: Set(item_id),
        user_id: Set(user_id),
        pinned: Set(false),
        archived: Set(archived),
        folder_id: Set(None),
        updated_at: Set(Utc::now()),
    })
    .on_conflict(
        OnConflict::columns([
            panel_item_state::Column::ItemId,
            panel_item_state::Column::UserId,
        ])
        .update_columns([
            panel_item_state::Column::Archived,
            panel_item_state::Column::UpdatedAt,
        ])
        .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    panel_item_state(db, item_id, user_id)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("panel_item_state".to_owned()))
}

/// Put an item into one person's folder (or remove it). As in the mockup, moving an item
/// into a folder unpins it: pinned items are shown in a separate section.
pub async fn set_panel_item_folder(
    db: &DatabaseConnection,
    user_id: Uuid,
    item_id: Uuid,
    folder_id: Option<Uuid>,
) -> Result<panel_item_state::Model, DbErr> {
    let mut conflict = vec![
        panel_item_state::Column::FolderId,
        panel_item_state::Column::UpdatedAt,
    ];
    if folder_id.is_some() {
        conflict.push(panel_item_state::Column::Pinned);
    }
    panel_item_state::Entity::insert(panel_item_state::ActiveModel {
        item_id: Set(item_id),
        user_id: Set(user_id),
        pinned: Set(false),
        archived: Set(false),
        folder_id: Set(folder_id),
        updated_at: Set(Utc::now()),
    })
    .on_conflict(
        OnConflict::columns([
            panel_item_state::Column::ItemId,
            panel_item_state::Column::UserId,
        ])
        .update_columns(conflict)
        .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    panel_item_state(db, item_id, user_id)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("panel_item_state".to_owned()))
}

/// PostgreSQL `jsonb` cannot store NUL (`\u0000`) in strings: a tool result that echoed binary
/// data would make the whole history transaction fail. Replace NUL bytes with U+FFFD everywhere
/// in the payload before it reaches the database.
pub(crate) fn sanitize_pg_json(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace('\0', "\u{FFFD}")),
        Value::Array(items) => Value::Array(items.into_iter().map(sanitize_pg_json).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| (key.replace('\0', "\u{FFFD}"), sanitize_pg_json(value)))
                .collect(),
        ),
        other => other,
    }
}

/// Record the user message before pi answers. A panel that reloads mid-turn still sees what it
/// asked; the finished turn replaces the whole snapshot in [`save_history`].
pub async fn append_user_message(
    db: &DatabaseConnection,
    chat_id: Uuid,
    text: &str,
) -> Result<(), DbErr> {
    let session_id = chat::Entity::find_by_id(chat_id)
        .one(db)
        .await?
        .map(|chat| chat.pi_session_id)
        .ok_or_else(|| DbErr::RecordNotFound("chat".to_owned()))?;
    let seq = chat_message::Entity::find()
        .filter(chat_message::Column::ChatId.eq(chat_id))
        .order_by_desc(chat_message::Column::Seq)
        .one(db)
        .await?
        .map(|row| row.seq + 1)
        .unwrap_or(0);
    chat_message::ActiveModel {
        chat_id: Set(chat_id),
        seq: Set(seq),
        role: Set("user".to_owned()),
        payload: Set(sanitize_pg_json(serde_json::json!({
            "role": "user",
            "content": text,
            "timestamp": Utc::now().timestamp_millis(),
        }))),
        session_id: Set(Some(session_id)),
        ..Default::default()
    }
    .insert(db)
    .await?;
    Ok(())
}

/// Roll back the user message appended by a turn that was cancelled before pi accepted it.
pub async fn remove_last_message(db: &DatabaseConnection, chat_id: Uuid) -> Result<(), DbErr> {
    let Some(row) = chat_message::Entity::find()
        .filter(chat_message::Column::ChatId.eq(chat_id))
        .order_by_desc(chat_message::Column::Seq)
        .one(db)
        .await?
    else {
        return Ok(());
    };
    chat_message::Entity::delete_by_id(row.id).exec(db).await?;
    Ok(())
}

/// Record a turn that could not start (for example a queued message whose attachment vanished)
/// as a visible user message and error, so it is not dropped silently.
pub async fn append_failed_turn(
    db: &DatabaseConnection,
    chat_id: Uuid,
    user_text: &str,
    error: &str,
) -> Result<(), DbErr> {
    let seq = chat_message::Entity::find()
        .filter(chat_message::Column::ChatId.eq(chat_id))
        .order_by_desc(chat_message::Column::Seq)
        .one(db)
        .await?
        .map(|row| row.seq + 1)
        .unwrap_or(0);
    let now = Utc::now().timestamp_millis();
    let rows = vec![
        chat_message::ActiveModel {
            chat_id: Set(chat_id),
            seq: Set(seq),
            role: Set("user".to_owned()),
            payload: Set(sanitize_pg_json(serde_json::json!({
                "role": "user",
                "content": user_text,
                "timestamp": now,
            }))),
            ..Default::default()
        },
        chat_message::ActiveModel {
            chat_id: Set(chat_id),
            seq: Set(seq + 1),
            role: Set("assistant".to_owned()),
            payload: Set(sanitize_pg_json(serde_json::json!({
                "role": "assistant",
                "content": [],
                "errorMessage": error,
                "timestamp": now,
            }))),
            ..Default::default()
        },
    ];
    chat_message::Entity::insert_many(rows).exec(db).await?;
    Ok(())
}

/// Replace the chat history snapshot: delete the old rows, insert the new ones in order,
/// update `chat.updated_at` — in one transaction.
pub async fn save_history(
    db: &DatabaseConnection,
    chat_id: Uuid,
    messages: &[Value],
) -> Result<(), DbErr> {
    let payloads: Vec<Value> = messages.iter().cloned().map(sanitize_pg_json).collect();
    let txn = db.begin().await?;
    chat_message::Entity::delete_many()
        .filter(chat_message::Column::ChatId.eq(chat_id))
        .exec(&txn)
        .await?;

    let rows: Vec<chat_message::ActiveModel> = payloads
        .iter()
        .enumerate()
        .map(|(seq, payload)| chat_message::ActiveModel {
            chat_id: Set(chat_id),
            seq: Set(seq as i32),
            role: Set(payload["role"].as_str().unwrap_or_default().to_owned()),
            payload: Set(payload.clone()),
            ..Default::default()
        })
        .collect();
    if !rows.is_empty() {
        chat_message::Entity::insert_many(rows).exec(&txn).await?;
    }

    let chat = chat::Entity::find_by_id(chat_id)
        .one(&txn)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("chat".to_owned()))?;
    record_usage(&txn, chat_id, &chat.pi_session_id, &payloads).await?;
    let mut chat: chat::ActiveModel = chat.into();
    chat.updated_at = Set(Utc::now());
    chat.unread = Set(true);
    chat.update(&txn).await?;
    txn.commit().await
}

fn normalize_timestamp(timestamp: i64) -> i64 {
    if timestamp < 1_000_000_000_000 {
        timestamp * 1000
    } else {
        timestamp
    }
}

fn message_timestamp(message: &Value) -> Option<i64> {
    message["timestamp"].as_i64().map(normalize_timestamp)
}

fn token_count(value: Option<&Value>) -> i64 {
    value
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_u64().and_then(|v| i64::try_from(v).ok()))
                .or_else(|| {
                    value
                        .as_f64()
                        .filter(|v| v.is_finite())
                        .map(|v| v.max(0.0).round() as i64)
                })
        })
        .unwrap_or_default()
        .max(0)
}

fn usage_cost(usage: &Value) -> Option<f64> {
    let cost = usage.get("cost")?;
    if let Some(total) = cost.as_f64() {
        return Some(total);
    }
    if let Some(total) = cost.get("total").and_then(Value::as_f64) {
        return Some(total);
    }
    let mut found = false;
    let mut sum = 0.0;
    for key in ["input", "output", "cacheRead", "cacheWrite"] {
        if let Some(part) = cost.get(key).and_then(Value::as_f64) {
            found = true;
            sum += part;
        }
    }
    found.then_some(sum)
}

/// Persist the usage-bearing assistant messages of a saved snapshot. The uniqueness key makes
/// this idempotent when a later snapshot still contains earlier turns.
async fn record_usage(
    txn: &DatabaseTransaction,
    chat_id: Uuid,
    session_id: &str,
    messages: &[Value],
) -> Result<(), DbErr> {
    for payload in messages {
        if payload["role"] != "assistant" {
            continue;
        }
        let Some(usage) = payload.get("usage").filter(|value| value.is_object()) else {
            continue;
        };
        let input_tokens = token_count(usage.get("input"));
        let output_tokens = token_count(usage.get("output"));
        let cache_read_tokens = token_count(usage.get("cacheRead"));
        let cache_write_tokens = token_count(usage.get("cacheWrite"));
        let total_tokens = usage
            .get("totalTokens")
            .or_else(|| usage.get("total"))
            .filter(|value| value.is_number())
            .map(|value| token_count(Some(value)))
            .unwrap_or(input_tokens + output_tokens + cache_read_tokens + cache_write_tokens);
        let model = payload["model"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned();
        let provider = payload["provider"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned();
        let timestamp = message_timestamp(payload).unwrap_or_default();
        let cost = usage_cost(usage);
        txn.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            r#"
            INSERT INTO chat_usage (
                chat_id, session_id, message_timestamp, message_key, model, provider,
                input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                total_tokens, cost_usd
            )
            VALUES (
                $1, $2, $3, md5(($4::jsonb)::text), $5, $6,
                $7, $8, $9, $10, $11, $12
            )
            ON CONFLICT (chat_id, session_id, message_key) DO NOTHING
            "#,
            [
                chat_id.into(),
                session_id.into(),
                timestamp.into(),
                payload.to_string().into(),
                model.into(),
                provider.into(),
                input_tokens.into(),
                output_tokens.into(),
                cache_read_tokens.into(),
                cache_write_tokens.into(),
                total_tokens.into(),
                sea_orm::Value::Double(cost),
            ],
        ))
        .await?;
    }
    Ok(())
}

/// Replace the history snapshot of one pi session, keeping earlier sessions and clear dividers.
/// With `preserve_errors`, a failed turn's synthetic rows survive a snapshot that pi does not
/// know about: the error note is reattached to the matching assistant message, and salvaged
/// user/error rows that the snapshot dropped are reinserted in timestamp order.
pub async fn save_history_session(
    db: &DatabaseConnection,
    chat_id: Uuid,
    session_id: &str,
    messages: &[Value],
    unread: bool,
    preserve_errors: bool,
) -> Result<(), DbErr> {
    let txn = db.begin().await?;
    let existing = chat_message::Entity::find()
        .filter(chat_message::Column::ChatId.eq(chat_id))
        .order_by_asc(chat_message::Column::Seq)
        .all(&txn)
        .await?;
    // A turn that died after pi accepted it carries synthetic rows pi's snapshot does not
    // know about. Carry their error note over to the matching assistant message, or keep the
    // whole salvaged row in timestamp order when the snapshot dropped it.
    let mut preserve: Vec<(i64, i32, Value)> = Vec::new();
    if preserve_errors {
        for row in existing
            .iter()
            .filter(|row| row.session_id.as_deref() == Some(session_id))
        {
            let error_note = row.role == "assistant" && row.payload["icarusError"] == true;
            let salvaged_user = row.payload["icarusSalvaged"] == true;
            if !error_note && !salvaged_user {
                continue;
            }
            let timestamp = row.payload["timestamp"]
                .as_i64()
                .map(normalize_timestamp)
                .unwrap_or_else(|| row.created_at.timestamp_millis());
            preserve.push((timestamp, row.seq, row.payload.clone()));
        }
    }
    let mut retained: Vec<chat_message::Model> = Vec::new();
    for row in existing {
        let belongs_to_session =
            row.role != "clear" && row.session_id.as_deref() == Some(session_id);
        if !belongs_to_session {
            retained.push(row);
        }
    }
    chat_message::Entity::delete_many()
        .filter(chat_message::Column::ChatId.eq(chat_id))
        .filter(chat_message::Column::Role.ne("clear"))
        .filter(chat_message::Column::SessionId.eq(session_id))
        .exec(&txn)
        .await?;

    let mut payloads = messages.to_vec();
    let mut unmatched: Vec<(i64, i32, Value)> = Vec::new();
    for (timestamp, seq, mut payload) in preserve {
        if payload["role"] == "assistant" && payload["icarusError"] == true {
            let error = payload["errorMessage"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if let Some(message) = payloads.iter_mut().find(|message| {
                message["role"] == "assistant" && message_timestamp(message) == Some(timestamp)
            }) {
                if let Some(object) = message.as_object_mut() {
                    object.insert("stopReason".to_owned(), serde_json::json!("error"));
                    object.insert("errorMessage".to_owned(), serde_json::json!(error));
                    object.insert("icarusError".to_owned(), serde_json::json!(true));
                }
                continue;
            }
        }
        if let Some(object) = payload.as_object_mut() {
            object.insert("timestamp".to_owned(), serde_json::json!(timestamp));
        }
        unmatched.push((timestamp, seq, payload));
    }
    unmatched.sort_by_key(|(timestamp, seq, _)| (*timestamp, *seq));
    for (timestamp, _, payload) in unmatched {
        let position = payloads
            .iter()
            .rposition(|message| message_timestamp(message).is_some_and(|value| value <= timestamp))
            .map(|index| index + 1)
            .unwrap_or(0);
        payloads.insert(position, payload);
    }

    let payloads: Vec<Value> = payloads.into_iter().map(sanitize_pg_json).collect();
    let start_seq = retained.last().map(|row| row.seq + 1).unwrap_or(0);
    let rows: Vec<chat_message::ActiveModel> = payloads
        .iter()
        .enumerate()
        .map(|(offset, payload)| chat_message::ActiveModel {
            chat_id: Set(chat_id),
            seq: Set(start_seq + offset as i32),
            role: Set(payload["role"].as_str().unwrap_or_default().to_owned()),
            payload: Set(payload.clone()),
            session_id: Set(Some(session_id.to_owned())),
            ..Default::default()
        })
        .collect();
    if !rows.is_empty() {
        chat_message::Entity::insert_many(rows).exec(&txn).await?;
    }
    record_usage(&txn, chat_id, session_id, &payloads).await?;

    let chat = chat::Entity::find_by_id(chat_id)
        .one(&txn)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("chat".to_owned()))?;
    let mut chat: chat::ActiveModel = chat.into();
    chat.updated_at = Set(Utc::now());
    if unread {
        chat.unread = Set(true);
    }
    chat.update(&txn).await?;
    txn.commit().await
}

/// Move a chat to a fresh pi session and persist its clear divider atomically.
pub async fn clear_chat_session(
    db: &DatabaseConnection,
    chat_id: Uuid,
    session_id: &str,
    divider: bool,
) -> Result<chat::Model, DbErr> {
    let txn = db.begin().await?;
    let mut chat: chat::ActiveModel = chat::Entity::find_by_id(chat_id)
        .one(&txn)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("chat".to_owned()))?
        .into();
    chat.pi_session_id = Set(session_id.to_owned());
    chat.updated_at = Set(Utc::now());
    let chat = chat.update(&txn).await?;
    if divider {
        let seq = chat_message::Entity::find()
            .filter(chat_message::Column::ChatId.eq(chat_id))
            .order_by_desc(chat_message::Column::Seq)
            .one(&txn)
            .await?
            .map(|row| row.seq + 1)
            .unwrap_or(0);
        chat_message::ActiveModel {
            chat_id: Set(chat_id),
            seq: Set(seq),
            role: Set("clear".to_owned()),
            payload: Set(serde_json::json!({
                "role": "divider",
                "divider": "clear",
                "timestamp": Utc::now().timestamp_millis(),
            })),
            session_id: Set(None),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    txn.commit().await?;
    Ok(chat)
}

/// Write an uploaded file; it gets attached to the message after the turn.
pub async fn create_attachment(
    db: &DatabaseConnection,
    id: Uuid,
    chat_id: Uuid,
    kind: &str,
    name: &str,
    mime: &str,
    size: i64,
) -> Result<chat_attachment::Model, DbErr> {
    chat_attachment::ActiveModel {
        id: Set(id),
        chat_id: Set(chat_id),
        kind: Set(kind.to_owned()),
        name: Set(name.to_owned()),
        mime: Set(mime.to_owned()),
        size: Set(size),
        ..Default::default()
    }
    .insert(db)
    .await
}

pub async fn attachments_for_chat(
    db: &DatabaseConnection,
    chat_id: Uuid,
) -> Result<Vec<chat_attachment::Model>, DbErr> {
    chat_attachment::Entity::find()
        .filter(chat_attachment::Column::ChatId.eq(chat_id))
        .order_by_asc(chat_attachment::Column::CreatedAt)
        .all(db)
        .await
}

pub async fn attachments_by_ids(
    db: &DatabaseConnection,
    chat_id: Uuid,
    ids: &[Uuid],
) -> Result<Vec<chat_attachment::Model>, DbErr> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    chat_attachment::Entity::find()
        .filter(chat_attachment::Column::ChatId.eq(chat_id))
        .filter(chat_attachment::Column::Id.is_in(ids.to_vec()))
        .all(db)
        .await
}

pub async fn find_attachment(
    db: &DatabaseConnection,
    id: Uuid,
) -> Result<Option<chat_attachment::Model>, DbErr> {
    chat_attachment::Entity::find_by_id(id).one(db).await
}

/// Attach uploaded files to the seq of the last user message.
pub async fn bind_attachments(
    db: &DatabaseConnection,
    chat_id: Uuid,
    ids: &[Uuid],
    message_seq: i32,
) -> Result<(), DbErr> {
    if ids.is_empty() {
        return Ok(());
    }
    chat_attachment::Entity::update_many()
        .set(chat_attachment::ActiveModel {
            message_seq: Set(Some(message_seq)),
            ..Default::default()
        })
        .filter(chat_attachment::Column::ChatId.eq(chat_id))
        .filter(chat_attachment::Column::Id.is_in(ids.to_vec()))
        .exec(db)
        .await?;
    Ok(())
}

pub async fn last_user_seq(db: &DatabaseConnection, chat_id: Uuid) -> Result<Option<i32>, DbErr> {
    Ok(chat_message::Entity::find()
        .filter(chat_message::Column::ChatId.eq(chat_id))
        .filter(chat_message::Column::Role.eq("user"))
        .order_by_desc(chat_message::Column::Seq)
        .one(db)
        .await?
        .map(|row| row.seq))
}

/// Service settings. No row means the default: the database may have survived a migration
/// that added the key later.
pub async fn settings(db: &DatabaseConnection) -> Result<Settings, DbErr> {
    let rows = service_setting::Entity::find().all(db).await?;
    let number = |key: &str, default: i64| {
        rows.iter()
            .find(|row| row.key == key)
            .and_then(|row| row.value.as_i64())
            .unwrap_or(default)
    };
    Ok(Settings {
        max_instances: number(MAX_INSTANCES_KEY, 20),
        max_per_user: number(MAX_PER_USER_KEY, 10),
        idle_timeout: Duration::from_secs(number(IDLE_TIMEOUT_KEY, 3600).max(0) as u64),
        // Zero would mean a busy loop, so the minimum is one second.
        watchdog_interval: Duration::from_secs(number(WATCHDOG_INTERVAL_KEY, 60).max(1) as u64),
        memory_limit_mb: number(PI_MEMORY_MB_KEY, icarus_core::DEFAULT_PI_MEMORY_MB as i64),
        mounts: rows
            .iter()
            .find(|row| row.key == MOUNTS_KEY)
            .and_then(|row| serde_json::from_value(row.value.clone()).ok())
            .unwrap_or_default(),
    })
}

async fn write_setting<C: ConnectionTrait>(db: &C, key: &str, value: Value) -> Result<(), DbErr> {
    let existing = service_setting::Entity::find_by_id(key.to_owned())
        .one(db)
        .await?;
    match existing {
        Some(row) => {
            let mut row: service_setting::ActiveModel = row.into();
            row.value = Set(value);
            row.updated_at = Set(Utc::now());
            row.update(db).await?;
        }
        None => {
            service_setting::ActiveModel {
                key: Set(key.to_owned()),
                value: Set(value),
                ..Default::default()
            }
            .insert(db)
            .await?;
        }
    }
    Ok(())
}

pub async fn set_setting(db: &DatabaseConnection, key: &str, value: Value) -> Result<(), DbErr> {
    write_setting(db, key, value).await
}

/// Write several settings in one transaction, so a failure leaves none of them changed.
pub async fn set_settings(
    db: &DatabaseConnection,
    values: Vec<(&'static str, Value)>,
) -> Result<(), DbErr> {
    let transaction = db.begin().await?;
    for (key, value) in values {
        write_setting(&transaction, key, value).await?;
    }
    transaction.commit().await?;
    Ok(())
}

/// A configured role: the provider row, one of its models and the thinking effort.
#[derive(Debug, Clone)]
pub struct ModelRole {
    pub provider: ai_provider::Model,
    pub model: String,
    pub effort: String,
}

pub async fn list_providers(db: &DatabaseConnection) -> Result<Vec<ai_provider::Model>, DbErr> {
    ai_provider::Entity::find()
        .order_by_asc(ai_provider::Column::CreatedAt)
        .all(db)
        .await
}

pub async fn find_provider(
    db: &DatabaseConnection,
    slug: &str,
) -> Result<Option<ai_provider::Model>, DbErr> {
    ai_provider::Entity::find_by_id(slug.to_owned())
        .one(db)
        .await
}

/// The role pi talks to.
pub const MAIN_ROLE: &str = "main";
/// The role one-shot calls use (titles, extractions): short and inexpensive.
pub const CHEAP_ROLE: &str = "cheap";
/// The role that turns text into vectors for memory and search.
pub const EMBEDDING_ROLE: &str = "embedding";
/// The role that turns voice messages into text: whisper and the like.
pub const TRANSCRIPTION_ROLE: &str = "transcription";

/// A role: the provider, the model and the effort it names. A model that is no longer on the
/// provider's list falls back to its first one, so removing a model does not break the role
/// silently.
pub async fn model_role(db: &DatabaseConnection, role: &str) -> Result<Option<ModelRole>, DbErr> {
    let Some(row) = model_role::Entity::find_by_id(role.to_owned())
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let Some(provider) = find_provider(db, &row.provider_slug).await? else {
        return Ok(None);
    };
    let models = provider_models(db, &row.provider_slug).await?;
    let model = Some(row.model)
        .filter(|model| models.iter().any(|offered| &offered.model_id == model))
        .or_else(|| models.first().map(|offered| offered.model_id.clone()));
    Ok(model.map(|model| ModelRole {
        provider,
        model,
        effort: row.effort,
    }))
}

pub async fn set_model_role(
    db: &DatabaseConnection,
    role: &str,
    provider_slug: &str,
    model: &str,
    effort: &str,
) -> Result<(), DbErr> {
    model_role::Entity::insert(model_role::ActiveModel {
        role: Set(role.to_owned()),
        provider_slug: Set(provider_slug.to_owned()),
        model: Set(model.to_owned()),
        effort: Set(effort.to_owned()),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::column(model_role::Column::Role)
            .update_columns([
                model_role::Column::ProviderSlug,
                model_role::Column::Model,
                model_role::Column::Effort,
            ])
            .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    Ok(())
}

/// Every role of the installation, for the providers screen.
pub async fn model_roles(db: &DatabaseConnection) -> Result<Vec<model_role::Model>, DbErr> {
    model_role::Entity::find().all(db).await
}

pub async fn clear_model_role(db: &DatabaseConnection, role: &str) -> Result<(), DbErr> {
    model_role::Entity::delete_by_id(role.to_owned())
        .exec(db)
        .await?;
    Ok(())
}

/// The models of one provider in the order the administrator chose them.
pub async fn provider_models(
    db: &DatabaseConnection,
    slug: &str,
) -> Result<Vec<ai_provider_model::Model>, DbErr> {
    ai_provider_model::Entity::find()
        .filter(ai_provider_model::Column::ProviderSlug.eq(slug))
        .order_by_asc(ai_provider_model::Column::Position)
        .all(db)
        .await
}

/// Every model of every provider: `models.json` and the OpenAI-compatible `/v1` list.
pub async fn all_provider_models(
    db: &DatabaseConnection,
) -> Result<Vec<ai_provider_model::Model>, DbErr> {
    ai_provider_model::Entity::find()
        .order_by_asc(ai_provider_model::Column::ProviderSlug)
        .order_by_asc(ai_provider_model::Column::Position)
        .all(db)
        .await
}

pub async fn create_provider(
    db: &DatabaseConnection,
    slug: &str,
    name: &str,
    kind: &str,
    base_url: &str,
    models: &[CatalogModel],
) -> Result<ai_provider::Model, DbErr> {
    let txn = db.begin().await?;
    let provider = ai_provider::Entity::insert(ai_provider::ActiveModel {
        slug: Set(slug.to_owned()),
        name: Set(name.to_owned()),
        kind: Set(kind.to_owned()),
        base_url: Set(base_url.to_owned()),
        ..Default::default()
    })
    .exec_with_returning(&txn)
    .await?;
    insert_models(&txn, slug, models).await?;
    txn.commit().await?;
    Ok(provider)
}

pub async fn save_provider(
    db: &DatabaseConnection,
    provider: ai_provider::Model,
    name: &str,
    kind: &str,
    base_url: &str,
    models: &[CatalogModel],
) -> Result<ai_provider::Model, DbErr> {
    let txn = db.begin().await?;
    let slug = provider.slug.clone();
    let mut row: ai_provider::ActiveModel = provider.into();
    row.name = Set(name.to_owned());
    row.kind = Set(kind.to_owned());
    row.base_url = Set(base_url.to_owned());
    let provider = row.update(&txn).await?;
    ai_provider_model::Entity::delete_many()
        .filter(ai_provider_model::Column::ProviderSlug.eq(&slug))
        .exec(&txn)
        .await?;
    insert_models(&txn, &slug, models).await?;
    txn.commit().await?;
    Ok(provider)
}

async fn insert_models(
    txn: &DatabaseTransaction,
    slug: &str,
    models: &[CatalogModel],
) -> Result<(), DbErr> {
    for (position, model) in models.iter().enumerate() {
        let (input, output, cache_read, cache_write) = match &model.cost {
            Some(cost) => (
                Some(cost.input),
                Some(cost.output),
                Some(cost.cache_read),
                Some(cost.cache_write),
            ),
            None => (None, None, None, None),
        };
        ai_provider_model::Entity::insert(ai_provider_model::ActiveModel {
            provider_slug: Set(slug.to_owned()),
            model_id: Set(model.id.clone()),
            position: Set(position as i32),
            model_type: Set(model.kind.as_str().to_owned()),
            reasoning: Set(model.reasoning),
            vision: Set(model.vision),
            context_window: Set(model.context_window as i32),
            max_tokens: Set(model.max_tokens as i32),
            cost_input: Set(input),
            cost_output: Set(output),
            cost_cache_read: Set(cache_read),
            cost_cache_write: Set(cache_write),
        })
        .exec_without_returning(txn)
        .await?;
    }
    Ok(())
}

pub async fn delete_provider(db: &DatabaseConnection, slug: &str) -> Result<(), DbErr> {
    ai_provider::Entity::delete_by_id(slug.to_owned())
        .exec(db)
        .await?;
    Ok(())
}

/// Record a pi container start.
pub async fn start_instance(
    db: &DatabaseConnection,
    chat_id: Uuid,
    user_id: Uuid,
    container_name: &str,
    session_id: &str,
) -> Result<pi_instance::Model, DbErr> {
    pi_instance::ActiveModel {
        id: Set(Uuid::new_v4()),
        chat_id: Set(chat_id),
        user_id: Set(user_id),
        container_name: Set(container_name.to_owned()),
        session_id: Set(session_id.to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
}

/// Mark activity: a new prompt or a finished turn.
pub async fn touch_instance(db: &DatabaseConnection, id: Uuid) -> Result<(), DbErr> {
    let mut row: pi_instance::ActiveModel = pi_instance::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("pi_instance".to_owned()))?
        .into();
    row.last_active_at = Set(Utc::now());
    row.update(db).await?;
    Ok(())
}

/// Mark an instance as stopped. An already stopped one is left alone: the reason of the first
/// event matters more (`idle` must not become `exited` on reconcile).
pub async fn stop_instance(db: &DatabaseConnection, id: Uuid, reason: &str) -> Result<(), DbErr> {
    pi_instance::Entity::update_many()
        .set(pi_instance::ActiveModel {
            stopped_at: Set(Some(Utc::now())),
            stop_reason: Set(Some(reason.to_owned())),
            ..Default::default()
        })
        .filter(pi_instance::Column::Id.eq(id))
        .filter(pi_instance::Column::StoppedAt.is_null())
        .exec(db)
        .await?;
    Ok(())
}

/// All open instances, longest idle first (LRU order).
pub async fn running_instances(db: &DatabaseConnection) -> Result<Vec<pi_instance::Model>, DbErr> {
    pi_instance::Entity::find()
        .filter(pi_instance::Column::StoppedAt.is_null())
        .order_by_asc(pi_instance::Column::LastActiveAt)
        .all(db)
        .await
}

/// Mark everything left over from the previous service run as stopped.
pub async fn stop_running(db: &DatabaseConnection, reason: &str) -> Result<u64, DbErr> {
    let result = pi_instance::Entity::update_many()
        .set(pi_instance::ActiveModel {
            stopped_at: Set(Some(Utc::now())),
            stop_reason: Set(Some(reason.to_owned())),
            ..Default::default()
        })
        .filter(pi_instance::Column::StoppedAt.is_null())
        .exec(db)
        .await?;
    Ok(result.rows_affected)
}

#[cfg(test)]
mod tests {
    use super::{normalize_search, sanitize_pg_json};

    #[test]
    fn search_normalization_folds_only_ascii_and_russian_cyrillic() {
        assert_eq!(
            normalize_search("  AZ az \u{0410}\u{042F}\u{0401}\u{0451} \u{0406}\u{00C9}  "),
            "az az \u{0430}\u{044F}\u{0435}\u{0435} \u{0406}\u{00C9}"
        );
    }

    #[test]
    fn postgres_json_replaces_nul_in_strings_arrays_and_object_keys() {
        let value = serde_json::json!({
            "content": [{"type": "text", "text": "PK\u{0000}\u{0004}data"}],
            "nul\u{0000}key": "a\u{0000}b"
        });
        let clean = sanitize_pg_json(value);
        assert_eq!(clean["content"][0]["text"], "PK\u{FFFD}\u{0004}data");
        assert_eq!(clean["nul\u{FFFD}key"], "a\u{FFFD}b");
        assert!(!clean.to_string().contains("\0"));
    }
}
