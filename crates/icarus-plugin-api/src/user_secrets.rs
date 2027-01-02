//! A person's own named secrets in the vault: the browser plugin saves logins, passwords and
//! tokens here, scoped to the person, and reads them on the next visit without exposing them to
//! the model. Every read is audited like a plugin's installation key.

use async_trait::async_trait;

/// The caller's personal vault door. The engine binds the person and the plugin id.
#[async_trait]
pub trait UserSecrets: Send + Sync {
    /// The plaintext behind one of this person's names for this plugin, audited.
    async fn get(&self, name: &str) -> anyhow::Result<Option<String>>;

    /// Read without updating last-use fields or adding a journal row (inspection only).
    async fn peek(&self, name: &str) -> anyhow::Result<Option<String>>;

    async fn put(&self, name: &str, value: &str) -> anyhow::Result<()>;

    /// Remove a stored value. Removing a missing name is not an error.
    async fn remove(&self, name: &str) -> anyhow::Result<()>;

    /// Last four characters of the person's stored names, without decrypting anything.
    async fn hints(&self) -> anyhow::Result<std::collections::HashMap<String, String>>;
}
