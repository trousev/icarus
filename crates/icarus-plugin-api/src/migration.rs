//! Migrations: plain SQL, one statement per string, run once per installation.

/// One step of a plugin's schema. The host records it in `seaql_migrations` under
/// `<plugin id>__<name>`, so removing a plugin from `pluginset` leaves its schema and its rows:
/// the data outlives the code.
pub struct Migration {
    pub name: &'static str,
    pub sql: &'static str,
}

impl Migration {
    /// `name` is the file-like suffix (`0001_create_note`); the host adds the plugin prefix.
    pub const fn new(name: &'static str, sql: &'static str) -> Self {
        Self { name, sql }
    }
}
