//! The plugin's own schema.

use sea_orm::DatabaseConnection;

/// The database as a plugin sees it: the connection and the one schema the plugin owns.
///
/// Entities of a plugin carry `#[sea_orm(schema_name = "plugin_<id>")]`, so SeaORM already
/// addresses the right tables; [`Db::schema`] is for the rare raw statement. A linked crate can
/// always open a second connection — isolation here is about *shape* (one owner, one namespace,
/// one `DROP SCHEMA … CASCADE` to clean up), not about sandboxing trusted code.
#[derive(Clone)]
pub struct Db {
    conn: DatabaseConnection,
    schema: String,
}

impl Db {
    pub fn new(conn: DatabaseConnection, schema: impl Into<String>) -> Self {
        Self {
            conn,
            schema: schema.into(),
        }
    }

    pub fn conn(&self) -> &DatabaseConnection {
        &self.conn
    }

    pub fn schema(&self) -> &str {
        &self.schema
    }
}
