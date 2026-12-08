//! Типы, которые делят сервер и панель.
//!
//! `cargo test -p icarus-core` перегенерирует `web/src/bindings` (путь задан в `.cargo/config.toml`).
//! В CI после тестов проверяется, что сгенерированное не разъехалось с исходниками.

use serde::Serialize;
use ts_rs::TS;

/// Ответ `GET /api/health`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Health {
    pub ok: bool,
    pub version: String,
    pub db: bool,
}

/// Строка «Недавних» в панели.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ChatSummary {
    pub id: String,
    pub title: String,
}

/// Разговор с лентой, как её показывает панель.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ChatDetail {
    pub id: String,
    pub title: String,
    pub messages: Vec<ChatMessage>,
}

/// Одна реплика в ленте. `ts` — миллисекунды Unix.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ChatMessage {
    pub role: String,
    pub text: String,
    #[ts(type = "number")]
    pub ts: i64,
}
