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
    /// Есть ответ, который ещё не открыли.
    pub unread: bool,
    /// pi сейчас работает над этим чатом.
    pub working: bool,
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
#[ts(export, rename_all = "camelCase")]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub role: String,
    pub text: String,
    #[ts(type = "number")]
    pub ts: i64,
    /// Размышления модели за ход; показываются свёрнутой группой.
    pub thinking: Option<String>,
    /// Сколько длился ход до последнего токена; только для подписи у thinking.
    pub thinking_seconds: Option<u32>,
    /// Вызовы инструментов за ход: имя, аргумент, результат.
    pub tools: Vec<ChatTool>,
    /// Картинки и файлы, приложенные к реплике.
    pub attachments: Vec<ChatAttachment>,
}

/// Приложенный к реплике файл. `url` — адрес, по которому его отдаёт сервис.
#[derive(Debug, Serialize, TS)]
#[ts(export, rename_all = "camelCase")]
#[serde(rename_all = "camelCase")]
pub struct ChatAttachment {
    pub id: String,
    /// `image` или `file`.
    pub kind: String,
    pub name: String,
    #[ts(type = "number")]
    pub size: i64,
    pub mime: String,
    pub url: String,
}

/// Вызов инструмента внутри хода.
#[derive(Debug, Serialize, TS)]
#[ts(export, rename_all = "camelCase")]
#[serde(rename_all = "camelCase")]
pub struct ChatTool {
    pub id: String,
    pub name: String,
    pub arg: String,
    /// `running`, `ok` или `error`.
    pub status: String,
    pub result: Option<String>,
    pub error: Option<String>,
}
