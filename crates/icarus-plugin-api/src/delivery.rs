//! Direct messages to people on a connected channel (Telegram).
//!
//! The engine owns Telegram transport, identity and the privacy rule: the caller may message
//! themselves or a person who shares at least one group with them. A plugin only sees the
//! recipients that rule allows and gets an error when delivery is refused.

use async_trait::async_trait;
use uuid::Uuid;

use crate::Result;

/// A person the caller is allowed to message on Telegram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recipient {
    pub id: Uuid,
    pub display_name: String,
    /// True for the caller themselves.
    pub is_self: bool,
    /// The person has a saved Telegram chat id and can receive a direct message right now.
    pub telegram_ready: bool,
}

#[async_trait]
pub trait Delivery: Send + Sync {
    /// The caller themselves and the people in their groups who have at least `user` access.
    async fn recipients(&self) -> Result<Vec<Recipient>>;

    /// Send a direct Telegram message to one of those recipients. The engine rechecks the
    /// caller's access, shared-group rule and the target's Telegram link at call time, rejects
    /// empty text, renders the Markdown as Telegram HTML with a plain-text fallback, and splits
    /// long text at the Bot API limit.
    async fn send(&self, to: Uuid, text: &str) -> Result<()>;
}
