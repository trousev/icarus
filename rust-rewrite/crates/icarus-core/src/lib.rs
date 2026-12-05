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
