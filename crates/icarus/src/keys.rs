//! The key vault: provider and tool keys in the database, sealed with the installation
//! master key from `data/.secrets`.
//!
//! Reading a key is a privilege: it takes an actor and a reason, and every read lands in the
//! journal (`key_use`) and in the key's own last-use fields. The journal is the recent detail
//! and lives 14 days; the key remembers its last use forever.

use std::{collections::HashMap, time::Duration};

use axum::http::StatusCode;
use chrono::{TimeDelta, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, Set, TransactionTrait, sea_query::Expr,
};
use uuid::Uuid;
use zeroize::Zeroize;

use crate::{
    access::{self, Access},
    api_error::ApiError,
    entity::{api_key, app_user, key_use},
    repo,
    secrets::Secrets,
};

/// How long the journal keeps a use. Older rows are deleted by `spawn_purge`.
pub const JOURNAL_TTL_DAYS: i64 = 14;

const PURGE_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The feature that needs a key: an engine door, or a plugin (`Plugin(id)`, the plugin's own
/// door — its id). The column is a string, so a plugin needs no migration to own a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    AiProvider,
    Search,
    Telegram,
    Mcp,
    Plugin(&'static str),
}

impl Feature {
    pub fn slug(self) -> &'static str {
        match self {
            Self::AiProvider => "ai_provider",
            Self::Search => "search",
            Self::Telegram => "telegram",
            Self::Mcp => "mcp",
            Self::Plugin(id) => id,
        }
    }

    pub fn plugin(id: &'static str) -> Self {
        Self::Plugin(id)
    }
}

/// The module that reads a key: it is what the journal names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Module {
    Chat,
    Pi,
    Search,
    Mcp,
    Plugin(&'static str),
}

impl Module {
    pub fn slug(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Pi => "pi",
            Self::Search => "search",
            Self::Mcp => "mcp",
            Self::Plugin(id) => id,
        }
    }

    pub fn plugin(id: &'static str) -> Self {
        Self::Plugin(id)
    }
}

/// Who owns a key. A system key is the installation's own: no id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    System,
    User(Uuid),
    Group(Uuid),
}

impl Owner {
    fn kind(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User(_) => "user",
            Self::Group(_) => "group",
        }
    }

    fn id(self) -> Option<Uuid> {
        match self {
            Self::System => None,
            Self::User(id) | Self::Group(id) => Some(id),
        }
    }
}

/// Who asks for a key. A person is bound by their access level; the service itself is not
/// a person at all and may only read the installation's own keys.
#[derive(Clone, Copy)]
pub enum Actor<'a> {
    Person(&'a app_user::Model),
    Service,
}

impl Actor<'_> {
    fn id(&self) -> Option<Uuid> {
        match self {
            Self::Person(user) => Some(user.id),
            Self::Service => None,
        }
    }
}

/// A plaintext key. `Debug` hides it, so no log line or error report leaks it.
pub struct Secret(String);

impl Secret {
    fn new(value: String) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Debug)]
pub enum Error {
    /// The actor may not use this key.
    Forbidden,
    /// There is no such key.
    NotFound,
    /// The ciphertext is not ours: another installation's master key, another door, tampering.
    Unreadable,
    Db(DbErr),
}

impl From<DbErr> for Error {
    fn from(error: DbErr) -> Self {
        Self::Db(error)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forbidden => f.write_str("this key is not for you"),
            Self::NotFound => f.write_str("no such key"),
            Self::Unreadable => f.write_str("the key cannot be decrypted"),
            Self::Db(error) => write!(f, "database error: {error}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            Error::Forbidden => Self::forbidden("this key is not for you"),
            Error::NotFound => Self::new(StatusCode::NOT_FOUND, "no such key"),
            Error::Unreadable => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the key cannot be decrypted: is the master key the one the database was written with?",
            ),
            Error::Db(error) => Self::db(error),
        }
    }
}

/// The vault itself: the database and the master key.
pub struct Vault {
    db: DatabaseConnection,
    secrets: Secrets,
}

impl Vault {
    pub fn new(db: DatabaseConnection, secrets: Secrets) -> Self {
        Self { db, secrets }
    }

    /// Write a key for a door, or replace the one that is already there.
    ///
    /// Replacing keeps the door but resets the last-use fields: that use belonged to the old
    /// secret. An administrator writes any key; a person writes only their own, except behind a
    /// plugin's door: installation-level plugin keys (a shared MCP bearer token) are written by
    /// the person who configured the server, and the plugin decides who may do that.
    pub async fn put(
        &self,
        actor: Actor<'_>,
        feature: Feature,
        object: &str,
        owner: Owner,
        secret: &str,
    ) -> Result<(), Error> {
        allow_write(actor, feature, owner)?;
        let door = door(feature, object);
        let sealed = self.secrets.seal(&door, secret);
        let hint = hint(secret);
        match find(&self.db, feature, object, owner).await? {
            Some(row) => {
                let mut model: api_key::ActiveModel = row.into();
                model.secret = Set(sealed);
                model.hint = Set(hint);
                model.rotated_at = Set(Some(Utc::now()));
                model.used_at = Set(None);
                model.used_by = Set(None);
                model.reason = Set(None);
                model.update(&self.db).await?;
            }
            None => {
                api_key::Entity::insert(api_key::ActiveModel {
                    id: Set(Uuid::new_v4()),
                    feature: Set(feature.slug().to_owned()),
                    object: Set(object.to_owned()),
                    owner_kind: Set(owner.kind().to_owned()),
                    owner_id: Set(owner.id()),
                    secret: Set(sealed),
                    hint: Set(hint),
                    ..Default::default()
                })
                .exec_without_returning(&self.db)
                .await?;
            }
        }
        Ok(())
    }

    /// Read a key for `used_by` and `reason`. The read and its journal entry commit together:
    /// a key cannot be handed out without a record of it.
    pub async fn read(
        &self,
        actor: Actor<'_>,
        feature: Feature,
        object: &str,
        owner: Owner,
        used_by: Module,
        reason: &str,
    ) -> Result<Secret, Error> {
        self.allow_read(actor, feature, owner).await?;

        let txn = self.db.begin().await?;
        let row = find(&txn, feature, object, owner)
            .await?
            .ok_or(Error::NotFound)?;
        let plain = self
            .secrets
            .open(&door(feature, object), &row.secret)
            .ok_or(Error::Unreadable)?;

        let now = Utc::now();
        // Only the last-use columns: a concurrent rotation must not be overwritten
        // with the secret this read decrypted.
        api_key::Entity::update_many()
            .col_expr(api_key::Column::UsedAt, Expr::value(Some(now)))
            .col_expr(api_key::Column::UsedBy, Expr::value(Some(used_by.slug())))
            .col_expr(api_key::Column::Reason, Expr::value(Some(reason)))
            .filter(api_key::Column::Id.eq(row.id))
            .exec(&txn)
            .await?;

        key_use::Entity::insert(key_use::ActiveModel {
            key_id: Set(row.id),
            user_id: Set(actor.id()),
            used_by: Set(used_by.slug().to_owned()),
            reason: Set(reason.to_owned()),
            ..Default::default()
        })
        .exec_without_returning(&txn)
        .await?;
        txn.commit().await?;

        Ok(Secret::new(plain))
    }

    /// Decrypt a key without updating its last-use columns or writing a journal row, for
    /// read-only inspection. The access check is the same as [`Vault::read`]: the service may
    /// peek the installation's own door, and a person may peek what they could read.
    pub async fn peek(
        &self,
        actor: Actor<'_>,
        feature: Feature,
        object: &str,
        owner: Owner,
    ) -> Result<Secret, Error> {
        self.allow_read(actor, feature, owner).await?;
        let row = find(&self.db, feature, object, owner)
            .await?
            .ok_or(Error::NotFound)?;
        let plain = self
            .secrets
            .open(&door(feature, object), &row.secret)
            .ok_or(Error::Unreadable)?;
        Ok(Secret::new(plain))
    }

    /// Delete a key. Its journal goes with it.
    pub async fn revoke(
        &self,
        actor: Actor<'_>,
        feature: Feature,
        object: &str,
        owner: Owner,
    ) -> Result<bool, Error> {
        allow_write(actor, feature, owner)?;
        let deleted = api_key::Entity::delete_many()
            .filter(api_key::Column::Feature.eq(feature.slug()))
            .filter(api_key::Column::Object.eq(object))
            .filter(api_key::Column::OwnerKind.eq(owner.kind()))
            .filter(api_key::Column::OwnerId.eq(owner.id()))
            .exec(&self.db)
            .await?
            .rows_affected;
        Ok(deleted > 0)
    }

    /// Forget every key of a door, whatever its owner: the door itself is gone.
    pub async fn forget(&self, feature: Feature, object: &str) -> Result<u64, Error> {
        Ok(api_key::Entity::delete_many()
            .filter(api_key::Column::Feature.eq(feature.slug()))
            .filter(api_key::Column::Object.eq(object))
            .exec(&self.db)
            .await?
            .rows_affected)
    }

    /// The last four characters of the keys of one owner, by object. Nothing is decrypted:
    /// the panel shows the hints and never the keys.
    pub async fn hints(
        &self,
        feature: Feature,
        owner: Owner,
    ) -> Result<HashMap<String, String>, Error> {
        let rows = api_key::Entity::find()
            .filter(api_key::Column::Feature.eq(feature.slug()))
            .filter(api_key::Column::OwnerKind.eq(owner.kind()))
            .filter(api_key::Column::OwnerId.eq(owner.id()))
            .all(&self.db)
            .await?;
        Ok(rows.into_iter().map(|row| (row.object, row.hint)).collect())
    }

    async fn allow_read(
        &self,
        actor: Actor<'_>,
        feature: Feature,
        owner: Owner,
    ) -> Result<(), Error> {
        let Actor::Person(user) = actor else {
            return match owner {
                Owner::System => Ok(()),
                _ => Err(Error::Forbidden),
            };
        };
        match access::level(user) {
            Access::Admin => Ok(()),
            Access::User => match owner {
                Owner::System if matches!(feature, Feature::Telegram) => Err(Error::Forbidden),
                Owner::System => Ok(()),
                Owner::User(id) if id == user.id => Ok(()),
                Owner::Group(id) if repo::is_group_member(&self.db, id, user.id).await? => Ok(()),
                _ => Err(Error::Forbidden),
            },
            Access::Guest => Err(Error::Forbidden),
        }
    }
}

fn allow_write(actor: Actor<'_>, feature: Feature, owner: Owner) -> Result<(), Error> {
    let Actor::Person(user) = actor else {
        return Err(Error::Forbidden);
    };
    if access::level(user) == Access::Admin {
        return Ok(());
    }
    match owner {
        // A plugin door is installation-wide on purpose: the plugin's own access rules decide
        // who may write the shared key, and the vault cannot see them.
        Owner::System if matches!(feature, Feature::Plugin(_)) => Ok(()),
        Owner::User(id) if id == user.id => Ok(()),
        _ => Err(Error::Forbidden),
    }
}

async fn find<C: ConnectionTrait>(
    db: &C,
    feature: Feature,
    object: &str,
    owner: Owner,
) -> Result<Option<api_key::Model>, DbErr> {
    api_key::Entity::find()
        .filter(api_key::Column::Feature.eq(feature.slug()))
        .filter(api_key::Column::Object.eq(object))
        .filter(api_key::Column::OwnerKind.eq(owner.kind()))
        .filter(api_key::Column::OwnerId.eq(owner.id()))
        .one(db)
        .await
}

/// What the ciphertext is authenticated with: the feature and the object. A blob moved to
/// another row does not open.
fn door(feature: Feature, object: &str) -> String {
    format!("{}:{object}", feature.slug())
}

/// The last four characters: enough for the panel, useless as a key.
fn hint(secret: &str) -> String {
    secret
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

/// Delete journal rows older than the TTL. The key keeps its own last use.
pub async fn purge_journal(db: &DatabaseConnection) -> Result<u64, DbErr> {
    let cutoff = Utc::now() - TimeDelta::days(JOURNAL_TTL_DAYS);
    Ok(key_use::Entity::delete_many()
        .filter(key_use::Column::CreatedAt.lt(cutoff))
        .exec(db)
        .await?
        .rows_affected)
}

/// The hourly journal cleanup. The first tick runs at start, so a restart also cleans up.
pub fn spawn_purge(db: DatabaseConnection) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(PURGE_INTERVAL);
        loop {
            tick.tick().await;
            if let Err(error) = purge_journal(&db).await {
                tracing::error!(error = %error, "key journal cleanup");
            }
        }
    });
}
