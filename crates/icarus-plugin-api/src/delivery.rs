//! Direct messages and files to people on a connected channel (Telegram).
//!
//! The engine owns Telegram transport, identity, local-file access and the privacy rule: the
//! caller may message themselves or a person who shares at least one group with them, and a file
//! must resolve through the same access-checked local-file resolver the panel and Telegram use.
//! A plugin only sees the recipients and outcomes the engine allows and gets an error when
//! delivery is refused.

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

/// One local file to send as a Telegram attachment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryFile {
    /// The local file target as the model references it: `/workspace/...`, a chat attachment or
    /// an artifact file. The engine resolves it as the caller.
    pub path: String,
    /// Optional short caption shown with the file; long or markup-heavy captions are bounded
    /// and escaped by the engine.
    pub caption: Option<String>,
}

/// One file that was uploaded to Telegram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SentDeliveryFile {
    /// The requested path, so the caller can match the outcome to its input.
    pub path: String,
    /// The uploaded file's display name.
    pub name: String,
}

/// One file that could not be uploaded after the send had already started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryFailure {
    /// The requested path.
    pub path: String,
    /// The reason Telegram or the upload refused it.
    pub reason: String,
}

/// What a delivery actually did. Validation errors (missing/forbidden/oversized files, bad
/// target, empty content) are `Err` and send nothing; an `Ok` outcome may still report per-file
/// upload failures after the text or earlier files were sent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeliveryOutcome {
    /// Whether any text message (or the first part of a split long message) was sent.
    pub text_sent: bool,
    /// Set when an earlier part of a split long text message was sent but a later part failed.
    pub text_error: Option<String>,
    /// Files uploaded successfully, in request order.
    pub files_sent: Vec<SentDeliveryFile>,
    /// Files that failed during upload, in request order.
    pub file_errors: Vec<DeliveryFailure>,
}

#[async_trait]
pub trait Delivery: Send + Sync {
    /// The caller themselves and the people in their groups who have at least `user` access.
    async fn recipients(&self) -> Result<Vec<Recipient>>;

    /// Send a direct Telegram message and/or local files to one of those recipients. The engine
    /// rechecks the caller's access, shared-group rule and the target's Telegram link at call
    /// time, requires text or files, validates every file and the total size before sending
    /// anything, renders message text as Telegram HTML with a plain-text fallback, splits long
    /// text at the Bot API limit, and uploads images as photos within the photo limit and other
    /// files as documents.
    async fn send(&self, to: Uuid, text: &str, files: &[DeliveryFile]) -> Result<DeliveryOutcome>;
}
