//! Запросы к базе, которыми пользуется сервис. Абстракций сверх этого нет.

use std::time::Duration;

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set, TransactionTrait,
};
use serde_json::Value;
use uuid::Uuid;

use crate::entity::{
    app_user, chat, chat_attachment, chat_folder, chat_message, pi_instance, service_setting,
};

/// Ключи настроек. Те же дефолты засеяла миграция `000003`.
pub const MAX_INSTANCES_KEY: &str = "pi.max_instances";
pub const MAX_PER_USER_KEY: &str = "pi.max_per_user";
pub const IDLE_TIMEOUT_KEY: &str = "pi.idle_timeout_seconds";
pub const WATCHDOG_INTERVAL_KEY: &str = "pi.watchdog_interval_seconds";

/// Лимиты и таймауты сервиса. Читаются заново на каждом тике watchdog, поэтому
/// изменения в базе применяются без рестарта.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    pub max_instances: i64,
    pub max_per_user: i64,
    pub idle_timeout: Duration,
    pub watchdog_interval: Duration,
}

/// Найти человека по внешнему id, а если его ещё нет — завести.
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
    app_user::ActiveModel {
        id: Set(Uuid::new_v4()),
        external_id: Set(external_id.to_owned()),
        display_name: Set(display_name.to_owned()),
        ..Default::default()
    }
    .insert(db)
    .await
}

/// Завести разговор. Сообщения сюда не пишутся — только связь владельца и сессии pi.
pub async fn create_chat(
    db: &DatabaseConnection,
    owner_id: Uuid,
    conversation_id: &str,
    pi_session_id: &str,
    title: Option<&str>,
) -> Result<chat::Model, DbErr> {
    chat::ActiveModel {
        id: Set(Uuid::new_v4()),
        owner_id: Set(owner_id),
        conversation_id: Set(conversation_id.to_owned()),
        pi_session_id: Set(pi_session_id.to_owned()),
        title: Set(title.map(str::to_owned)),
        ..Default::default()
    }
    .insert(db)
    .await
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

/// Снапшот истории чата по порядку реплик.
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

/// Разговоры владельца, свежие первыми.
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

/// Ответ готов: чат становится непрочитанным, пока его не откроют.
pub async fn mark_chat_read(db: &DatabaseConnection, chat_id: Uuid) -> Result<(), DbErr> {
    chat::Entity::update_many()
        .set(chat::ActiveModel {
            unread: Set(false),
            ..Default::default()
        })
        .filter(chat::Column::Id.eq(chat_id))
        .exec(db)
        .await?;
    Ok(())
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

/// Pin or unpin a chat. This does not change the "Recent" order.
pub async fn set_chat_pinned(
    db: &DatabaseConnection,
    chat_id: Uuid,
    pinned: bool,
) -> Result<chat::Model, DbErr> {
    let mut chat: chat::ActiveModel = chat::Entity::find_by_id(chat_id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("chat".to_owned()))?
        .into();
    chat.pinned = Set(pinned);
    chat.update(db).await
}

/// Put a chat into a folder (or remove it from one). As in the mockup, moving a chat
/// into a folder unpins it: pinned chats are shown in a separate section.
pub async fn set_chat_folder(
    db: &DatabaseConnection,
    chat_id: Uuid,
    folder_id: Option<Uuid>,
) -> Result<chat::Model, DbErr> {
    let mut chat: chat::ActiveModel = chat::Entity::find_by_id(chat_id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("chat".to_owned()))?
        .into();
    chat.folder_id = Set(folder_id);
    if folder_id.is_some() {
        chat.pinned = Set(false);
    }
    chat.update(db).await
}

/// Заменить снапшот истории чата: удалить старые строки, вставить новые по порядку,
/// обновить `chat.updated_at` — одной транзакцией.
pub async fn save_history(
    db: &DatabaseConnection,
    chat_id: Uuid,
    messages: &[Value],
) -> Result<(), DbErr> {
    let txn = db.begin().await?;
    chat_message::Entity::delete_many()
        .filter(chat_message::Column::ChatId.eq(chat_id))
        .exec(&txn)
        .await?;

    let rows: Vec<chat_message::ActiveModel> = messages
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
    let mut chat: chat::ActiveModel = chat.into();
    chat.updated_at = Set(Utc::now());
    chat.unread = Set(true);
    chat.update(&txn).await?;
    txn.commit().await
}

/// Записать загруженный файл; к сообщению он привяжется после хода.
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

/// Привязать загруженные файлы к seq последней реплики пользователя.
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

/// Настройки сервиса. Нет строки — берём дефолт: база могла пережить миграцию,
/// а ключ добавлен позже.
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
        // Ноль означал бы busy-loop, поэтому минимум — секунда.
        watchdog_interval: Duration::from_secs(number(WATCHDOG_INTERVAL_KEY, 60).max(1) as u64),
    })
}

pub async fn set_setting(db: &DatabaseConnection, key: &str, value: Value) -> Result<(), DbErr> {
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

/// Записать запуск контейнера pi.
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

/// Отметить активность: новый prompt или завершённый ход.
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

/// Пометить инстанс остановленным. Уже остановленный не трогаем: причина первого
/// события важнее (`idle` не должен превратиться в `exited` при reconcile).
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

/// Все незакрытые инстансы, самые давно активные первыми (порядок LRU).
pub async fn running_instances(db: &DatabaseConnection) -> Result<Vec<pi_instance::Model>, DbErr> {
    pi_instance::Entity::find()
        .filter(pi_instance::Column::StoppedAt.is_null())
        .order_by_asc(pi_instance::Column::LastActiveAt)
        .all(db)
        .await
}

/// Пометить остановленными всё, что осталось от прошлого запуска сервиса.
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
