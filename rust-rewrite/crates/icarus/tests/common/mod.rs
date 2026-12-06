//! Общее для интеграционных тестов: временная база из `#[sqlx::test]` плюс миграции SeaORM.

use icarus::migration::Migrator;
use sea_orm::{DatabaseConnection, DbErr};
use sea_orm_migration::MigratorTrait;

pub async fn migrate(pool: sqlx::PgPool) -> Result<DatabaseConnection, DbErr> {
    let db = DatabaseConnection::from(pool);
    Migrator::up(&db, None).await?;
    Ok(db)
}
