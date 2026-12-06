//! Запросы к базе, которыми пользуется сервис. Абстракций сверх этого нет.

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder,
    Set, TransactionTrait,
};
use serde_json::Value;
use uuid::Uuid;

use crate::entity::{app_user, chat, chat_message};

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
    chat.update(&txn).await?;
    txn.commit().await
}
