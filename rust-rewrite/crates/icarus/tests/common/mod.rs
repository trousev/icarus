//! Общее для интеграционных тестов: временная база из `#[sqlx::test]`, миграции SeaORM
//! и временный каталог данных с фейковым pi.

// Каждый тестовый бинарник включает модуль целиком, а использует свою часть.
#![allow(dead_code)]

use std::{path::PathBuf, sync::Arc};

use icarus::{config::Config, http::AppState, migration::Migrator, pi::Pi};
use sea_orm::{DatabaseConnection, DbErr};
use sea_orm_migration::MigratorTrait;
use uuid::Uuid;

const FAKE_PI: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_pi");
const EXTENSION: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../extensions/icarus-history.ts"
);

pub async fn migrate(pool: sqlx::PgPool) -> Result<DatabaseConnection, DbErr> {
    let db = DatabaseConnection::from(pool);
    Migrator::up(&db, None).await?;
    Ok(db)
}

/// Тестовая инсталляция: база, `AppState` с фейковым pi и чистый каталог данных.
pub struct Fixture {
    pub db: DatabaseConnection,
    pub state: AppState,
    pub data_dir: PathBuf,
    pub log: PathBuf,
}

impl Fixture {
    pub async fn new(pool: sqlx::PgPool) -> Self {
        Self::with_env(pool, Vec::new()).await
    }

    /// `env` — переменные окружения фейкового pi поверх `FAKE_PI_LOG`.
    pub async fn with_env(pool: sqlx::PgPool, env: Vec<(String, String)>) -> Self {
        let db = migrate(pool).await.unwrap();
        let data_dir = std::env::temp_dir().join(format!("icarus-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&data_dir).unwrap();
        let log = data_dir.join("fake-pi.log");

        let mut pi_env = vec![("FAKE_PI_LOG".to_owned(), log.display().to_string())];
        pi_env.extend(env);
        let config = Config {
            database_url: String::new(),
            addr: String::new(),
            data_dir: data_dir.clone(),
            pi: FAKE_PI.into(),
            pi_extension: EXTENSION.into(),
            pi_provider: "deepseek".to_owned(),
            pi_model: "deepseek-flash".to_owned(),
            pi_thinking: "off".to_owned(),
            api_key: None,
            pi_env,
        };
        let pi = Arc::new(Pi::new(&config));
        Self {
            state: AppState {
                db: db.clone(),
                config,
                pi,
            },
            db,
            data_dir,
            log,
        }
    }

    /// Реплики, которые получил фейковый pi (по одной на ход).
    pub fn prompts(&self) -> Vec<String> {
        let Ok(raw) = std::fs::read_to_string(&self.log) else {
            return Vec::new();
        };
        raw.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    pub fn chat_dir(&self, chat_id: Uuid) -> PathBuf {
        self.data_dir.join("chats").join(chat_id.to_string())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}
