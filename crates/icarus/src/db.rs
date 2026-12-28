//! PostgreSQL: connection through SeaORM and migrations. There is no separate install step —
//! the schema is deployed at start. The server is external (`DATABASE_URL`) or embedded: the same
//! PostgreSQL from the bundled binaries (`--embedded`), with its data in `data_dir/pg`.

use anyhow::Context;
use pglite::{MultiProcessOptions, PGlite};
use sea_orm::{ConnectOptions, Database, DatabaseConnection};
use sea_orm_migration::MigratorTrait;

use crate::config::{Config, DatabaseSource};
use crate::migration::Migrator;

const CONNECTIONS: u32 = 10;

/// The connection and, in the embedded mode, the server that owns it: dropping `PGlite` stops the
/// postmaster, so the caller has to keep it alive for as long as the connection is used.
pub struct Connected {
    pub db: DatabaseConnection,
    pub embedded: Option<PGlite>,
}

pub async fn connect(config: &Config) -> anyhow::Result<Connected> {
    match &config.database {
        DatabaseSource::External(url) => {
            let db = open(url).await?;
            Ok(Connected { db, embedded: None })
        }
        DatabaseSource::Embedded => {
            let dir = config.data_dir.join("pg");
            let embedded = PGlite::open_multi_process(&dir, MultiProcessOptions::default())
                .await
                .with_context(|| format!("starting embedded PostgreSQL in {}", dir.display()))?;
            let uri = embedded.unix_uri().await?;
            let db = open(&uri).await?;
            Ok(Connected {
                db,
                embedded: Some(embedded),
            })
        }
    }
}

async fn open(url: &str) -> anyhow::Result<DatabaseConnection> {
    let mut options = ConnectOptions::new(url);
    options.max_connections(CONNECTIONS);
    let db = Database::connect(options).await?;
    Migrator::up(&db, None).await?;
    Ok(db)
}
