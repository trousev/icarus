//! The cross-chat panel bulletin: an in-process, user-scoped event stream and its snapshot.
//!
//! Events are short-lived: a bounded log keeps the last few so a reconnecting browser can replay
//! what it missed, and when the cursor is gone (or the service restarted) the handler sends a
//! fresh snapshot. The database is still the source of truth; the bus only announces changes
//! after they are committed and never sends an event to a person who may not read the object.

use std::{
    collections::{HashSet, VecDeque},
    sync::Mutex,
};

use icarus_core::{ChatFolder, PanelEvent, PanelItem};
use sea_orm::DatabaseConnection;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::{
    chat_api::item_view,
    entity::panel_item,
    http::AppState,
    permissions,
    pi::{BusyChecker, Pi},
    repo,
};

/// How many recent events a reconnecting client can replay from the resident log.
const LOG_LIMIT: usize = 512;
/// Capacity of each live subscriber's queue. A slow reader that falls behind is disconnected and
/// gets a fresh snapshot on its next connect.
const LIVE_LIMIT: usize = 512;

/// What changed on an item; the event variant tells the reducer why the row arrived.
#[derive(Clone, Copy, Debug)]
pub enum ItemChange {
    Created,
    Title,
    Working,
    Unread,
    Archived,
    Folder,
    Pinned,
    Object,
}

impl ItemChange {
    fn event(self, item: PanelItem) -> PanelEvent {
        match self {
            Self::Created => PanelEvent::Created { seq: 0, item },
            Self::Title => PanelEvent::Title { seq: 0, item },
            Self::Working => PanelEvent::Working { seq: 0, item },
            Self::Unread => PanelEvent::Unread { seq: 0, item },
            Self::Archived => PanelEvent::Archived { seq: 0, item },
            Self::Folder => PanelEvent::Folder { seq: 0, item },
            Self::Pinned => PanelEvent::Pinned { seq: 0, item },
            Self::Object => PanelEvent::Object { seq: 0, item },
        }
    }
}

struct Entry {
    seq: u64,
    audience: HashSet<Uuid>,
    event: PanelEvent,
}

#[derive(Clone)]
pub struct Envelope {
    pub seq: u64,
    pub audience: HashSet<Uuid>,
    pub event: PanelEvent,
}

struct Inner {
    seq: u64,
    log: VecDeque<Entry>,
}

/// The resident event stream and its replay log.
pub struct PanelBus {
    epoch: String,
    inner: Mutex<Inner>,
    tx: broadcast::Sender<Envelope>,
    /// Serialises item-state reads and publishes so a later state can never be overtaken by an
    /// earlier one (for example a turn ending while the next one starts).
    emit_order: tokio::sync::Mutex<()>,
}

/// The result of subscribing: either replay the resident tail or start from a snapshot.
pub enum Subscription {
    Replay {
        events: Vec<PanelEvent>,
        live: broadcast::Receiver<Envelope>,
    },
    Snapshot {
        mark: u64,
        live: broadcast::Receiver<Envelope>,
    },
}

impl Default for PanelBus {
    fn default() -> Self {
        Self::new()
    }
}

impl PanelBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(LIVE_LIMIT);
        Self {
            epoch: Uuid::new_v4().to_string(),
            inner: Mutex::new(Inner {
                seq: 0,
                log: VecDeque::new(),
            }),
            tx,
            emit_order: tokio::sync::Mutex::new(()),
        }
    }

    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    pub fn seq(&self) -> u64 {
        self.inner.lock().expect("panel bus").seq
    }

    /// The cursor naming a stream position; pass it back as `since` to resume after it.
    pub fn cursor(&self, seq: u64) -> String {
        format!("{}:{}", self.epoch, seq)
    }

    fn parse_cursor(&self, cursor: &str) -> Option<u64> {
        let (epoch, seq) = cursor.rsplit_once(':')?;
        if epoch != self.epoch {
            return None;
        }
        seq.parse().ok()
    }

    /// Append one event for a concrete audience. Returns its sequence number, or `0` when there
    /// is nobody to tell.
    pub fn publish(&self, audience: HashSet<Uuid>, mut event: PanelEvent) -> u64 {
        if audience.is_empty() {
            return 0;
        }
        let mut inner = self.inner.lock().expect("panel bus");
        inner.seq += 1;
        let seq = inner.seq;
        event.with_seq(seq);
        let entry = Entry {
            seq,
            audience: audience.clone(),
            event: event.clone(),
        };
        inner.log.push_back(entry);
        while inner.log.len() > LOG_LIMIT {
            inner.log.pop_front();
        }
        // Sending while holding the lock preserves sequence order for every receiver.
        let _ = self.tx.send(Envelope {
            seq,
            audience,
            event,
        });
        seq
    }

    pub fn publish_one(&self, user: Uuid, event: PanelEvent) -> u64 {
        self.publish(HashSet::from([user]), event)
    }

    /// Subscribe to one person's stream, atomically with the handover from the resident log.
    pub fn subscribe(&self, user: Uuid, cursor: Option<&str>) -> Subscription {
        let inner = self.inner.lock().expect("panel bus");
        let live = self.tx.subscribe();
        let Some(cursor) = cursor.and_then(|cursor| self.parse_cursor(cursor)) else {
            return Subscription::Snapshot {
                mark: inner.seq,
                live,
            };
        };
        if cursor > inner.seq {
            return Subscription::Snapshot {
                mark: inner.seq,
                live,
            };
        }
        if cursor == inner.seq {
            return Subscription::Replay {
                events: Vec::new(),
                live,
            };
        }
        let oldest = inner.log.front().map(|entry| entry.seq);
        if oldest.is_none_or(|oldest| cursor + 1 < oldest) {
            return Subscription::Snapshot {
                mark: inner.seq,
                live,
            };
        }
        let events = inner
            .log
            .iter()
            .filter(|entry| entry.seq > cursor && entry.audience.contains(&user))
            .map(|entry| entry.event.clone())
            .collect();
        Subscription::Replay { events, live }
    }
}

/// Emit the current row of one item to everyone allowed to see it.
pub async fn emit_item(
    state: &AppState,
    item_id: Uuid,
    change: ItemChange,
) -> Result<(), sea_orm::DbErr> {
    emit_item_with(&state.db, Some(&state.pi), &state.panel, item_id, change).await
}

pub async fn emit_item_with(
    db: &DatabaseConnection,
    pi: Option<&Pi>,
    bus: &PanelBus,
    item_id: Uuid,
    change: ItemChange,
) -> Result<(), sea_orm::DbErr> {
    let busy = pi.map(Pi::busy_checker);
    emit_item_with_busy(db, busy.as_ref(), bus, item_id, change).await
}

pub async fn emit_item_with_busy(
    db: &DatabaseConnection,
    busy: Option<&BusyChecker>,
    bus: &PanelBus,
    item_id: Uuid,
    change: ItemChange,
) -> Result<(), sea_orm::DbErr> {
    let _order = bus.emit_order.lock().await;
    let Some(item) = repo::find_panel_item(db, item_id).await? else {
        return Ok(());
    };
    let chat = match item.chat_id {
        Some(id) => repo::find_chat(db, id).await?,
        None => None,
    };
    let working = match (chat.as_ref(), busy) {
        (Some(chat), Some(busy)) => busy.is_busy(chat.id),
        _ => false,
    };
    let touched = chat
        .as_ref()
        .map(|chat| chat.updated_at)
        .unwrap_or(item.updated_at)
        .timestamp_millis();
    let states = repo::panel_item_states_for_item(db, item_id).await?;
    let (kind, object_id) = permissions::item_object(&item);
    let audience = permissions::audience(db, &kind, object_id, item.owner_id).await?;
    for user in audience {
        let view = item_view(
            &item,
            states.get(&user),
            item.owner_id != user,
            chat.as_ref(),
            working,
            touched,
        );
        bus.publish_one(user, change.event(view));
    }
    Ok(())
}

/// Emit an item's current row to one person only: sidebar layout (pin, archive, folder) is
/// personal, so changing it must not reach other viewers of a shared object.
pub async fn emit_item_for_user(
    state: &AppState,
    user: Uuid,
    item_id: Uuid,
    change: ItemChange,
) -> Result<(), sea_orm::DbErr> {
    emit_item_for_user_with(
        db_of(state),
        Some(&state.pi),
        &state.panel,
        user,
        item_id,
        change,
    )
    .await
}

fn db_of(state: &AppState) -> &DatabaseConnection {
    &state.db
}

pub async fn emit_item_for_user_with(
    db: &DatabaseConnection,
    pi: Option<&Pi>,
    bus: &PanelBus,
    user: Uuid,
    item_id: Uuid,
    change: ItemChange,
) -> Result<(), sea_orm::DbErr> {
    let busy = pi.map(Pi::busy_checker);
    emit_item_for_user_with_busy(db, busy.as_ref(), bus, user, item_id, change).await
}

pub async fn emit_item_for_user_with_busy(
    db: &DatabaseConnection,
    busy: Option<&BusyChecker>,
    bus: &PanelBus,
    user: Uuid,
    item_id: Uuid,
    change: ItemChange,
) -> Result<(), sea_orm::DbErr> {
    let _order = bus.emit_order.lock().await;
    let Some(item) = repo::find_panel_item(db, item_id).await? else {
        return Ok(());
    };
    let chat = match item.chat_id {
        Some(id) => repo::find_chat(db, id).await?,
        None => None,
    };
    let working = match (chat.as_ref(), busy) {
        (Some(chat), Some(busy)) => busy.is_busy(chat.id),
        _ => false,
    };
    let touched = chat
        .as_ref()
        .map(|chat| chat.updated_at)
        .unwrap_or(item.updated_at)
        .timestamp_millis();
    let layout = repo::panel_item_state(db, item_id, user).await?;
    let view = item_view(
        &item,
        layout.as_ref(),
        item.owner_id != user,
        chat.as_ref(),
        working,
        touched,
    );
    bus.publish_one(user, change.event(view));
    Ok(())
}

/// Emit a chat's visible panel item; hidden chats have no row and produce nothing.
pub async fn emit_chat(
    state: &AppState,
    chat_id: Uuid,
    change: ItemChange,
) -> Result<(), sea_orm::DbErr> {
    let Some(item) = repo::panel_item_for_chat(&state.db, chat_id).await? else {
        return Ok(());
    };
    if item.kind != "chat" {
        return Ok(());
    }
    emit_item(state, item.id, change).await
}

/// Emit a chat row using lightweight handles (no `AppState`, so a finished turn does not keep
/// the pi registry alive while the bulletin reads the database).
pub async fn emit_chat_with(
    db: &DatabaseConnection,
    busy: Option<&BusyChecker>,
    bus: &PanelBus,
    chat_id: Uuid,
    change: ItemChange,
) -> Result<(), sea_orm::DbErr> {
    let Some(item) = repo::panel_item_for_chat(db, chat_id).await? else {
        return Ok(());
    };
    if item.kind != "chat" {
        return Ok(());
    }
    emit_item_with_busy(db, busy, bus, item.id, change).await
}

/// Emit a fresh snapshot for one person, used when access/groups change which rows they see.
pub fn emit_resync(bus: &PanelBus, user: Uuid) {
    bus.publish_one(user, PanelEvent::Resync { seq: 0 });
}

/// Emit a removed row to the people who could see it before the delete.
pub fn emit_removed_to(bus: &PanelBus, audience: HashSet<Uuid>, id: Uuid) {
    let id = id.to_string();
    for user in audience {
        bus.publish_one(
            user,
            PanelEvent::Removed {
                seq: 0,
                id: id.clone(),
            },
        );
    }
}

/// Emit a newly created folder to its owner.
pub fn emit_folder_created(bus: &PanelBus, owner_id: Uuid, folder: &ChatFolder) {
    bus.publish_one(
        owner_id,
        PanelEvent::FolderCreated {
            seq: 0,
            folder: folder.clone(),
        },
    );
}

/// Emit a renamed or collapsed folder to its owner.
pub fn emit_folder_updated(bus: &PanelBus, owner_id: Uuid, folder: &ChatFolder) {
    bus.publish_one(
        owner_id,
        PanelEvent::FolderUpdated {
            seq: 0,
            folder: folder.clone(),
        },
    );
}

/// Emit a deleted folder to its owner.
pub fn emit_folder_removed(bus: &PanelBus, owner_id: Uuid, id: Uuid) {
    bus.publish_one(
        owner_id,
        PanelEvent::FolderRemoved {
            seq: 0,
            id: id.to_string(),
        },
    );
}

/// The audience of an object's panel row, when it has one.
pub async fn current_audience(
    db: &DatabaseConnection,
    kind: &str,
    id: Uuid,
) -> Result<Option<HashSet<Uuid>>, sea_orm::DbErr> {
    let Some(item) = item_for_object(db, kind, id).await? else {
        return Ok(None);
    };
    Ok(Some(item_audience(db, &item).await?))
}

/// Tell people whose sidebar visibility changed before/after an ACL edit to re-read the snapshot.
/// Best effort: an ACL edit must not fail just because the announcement could not be built.
pub async fn announce_audience_change(
    db: &DatabaseConnection,
    bus: &PanelBus,
    kind: &str,
    id: Uuid,
    before: Option<HashSet<Uuid>>,
) {
    let result = async {
        let Some(item) = item_for_object(db, kind, id).await? else {
            return Ok::<(), sea_orm::DbErr>(());
        };
        let after = item_audience(db, &item).await?;
        if let Some(before) = before {
            for user in before.symmetric_difference(&after) {
                emit_resync(bus, *user);
            }
        }
        Ok(())
    }
    .await;
    if let Err(error) = result {
        tracing::error!(error = %error, "panel audience change");
    }
}

/// The visible panel row behind an object `(kind, id)`, when it has one.
pub async fn item_for_object(
    db: &DatabaseConnection,
    kind: &str,
    id: Uuid,
) -> Result<Option<panel_item::Model>, sea_orm::DbErr> {
    if kind == permissions::CHAT {
        return repo::panel_item_for_chat(db, id).await;
    }
    let item = repo::find_panel_item(db, id).await?;
    Ok(item.filter(|item| permissions::item_object(item).0 == kind))
}

/// Audience of an item before it changes or disappears, for `Removed` and access events.
pub async fn item_audience(
    db: &DatabaseConnection,
    item: &panel_item::Model,
) -> Result<HashSet<Uuid>, sea_orm::DbErr> {
    let (kind, object_id) = permissions::item_object(item);
    permissions::audience(db, &kind, object_id, item.owner_id).await
}
