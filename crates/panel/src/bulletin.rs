//! The live sidebar: one snapshot on open, then item events from the cross-chat bulletin.
//!
//! The reducer is pure so it can be tested without a browser. The client opens an EventSource
//! with the last cursor; the browser reconnects on its own and sends `Last-Event-ID`, and the
//! server either replays the gap or answers with a fresh snapshot.

use std::{cell::RefCell, rc::Rc};

use icarus_core::{ChatFolder, ChatSummary, PanelEvent, PanelSnapshot};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::api;

/// What happened to a row so the app can react outside the pure state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BulletinEffect {
    None,
    Resync,
    Removed(String),
}

/// The sidebar state the event stream mutates in place.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SidebarState {
    pub items: Vec<ChatSummary>,
    pub folders: Vec<ChatFolder>,
    pub cursor: Option<String>,
    pub next_cursor: Option<String>,
    pub pinned_count: usize,
    pub archived_count: usize,
}

fn item_counts(item: &ChatSummary) -> (usize, usize) {
    (
        usize::from(item.pinned && !item.archived),
        usize::from(item.archived),
    )
}

impl SidebarState {
    pub fn replace(&mut self, snapshot: PanelSnapshot) {
        self.items = snapshot.items;
        self.folders = snapshot.folders;
        self.cursor = Some(snapshot.cursor);
        self.next_cursor = snapshot.next_cursor;
        self.pinned_count = snapshot.pinned_count;
        self.archived_count = snapshot.archived_count;
        sort_items(&mut self.items);
    }

    fn change_counts(&mut self, before: (usize, usize), after: (usize, usize)) {
        self.pinned_count =
            (self.pinned_count as isize + after.0 as isize - before.0 as isize).max(0) as usize;
        self.archived_count =
            (self.archived_count as isize + after.1 as isize - before.1 as isize).max(0) as usize;
    }

    fn apply_upsert(&mut self, item: ChatSummary) {
        let before = self
            .items
            .iter()
            .find(|current| current.id == item.id)
            .map(item_counts)
            .unwrap_or((0, 0));
        let after = item_counts(&item);
        upsert(&mut self.items, item);
        sort_items(&mut self.items);
        self.change_counts(before, after);
    }

    pub fn apply(&mut self, event: PanelEvent) -> BulletinEffect {
        match event {
            PanelEvent::Snapshot {
                seq: _,
                cursor,
                items,
                folders,
                next_cursor,
                pinned_count,
                archived_count,
            } => {
                self.replace(PanelSnapshot {
                    items,
                    folders,
                    cursor,
                    next_cursor,
                    pinned_count,
                    archived_count,
                });
                BulletinEffect::None
            }
            PanelEvent::Created { item, .. }
            | PanelEvent::Title { item, .. }
            | PanelEvent::Working { item, .. }
            | PanelEvent::Unread { item, .. }
            | PanelEvent::Archived { item, .. }
            | PanelEvent::Folder { item, .. }
            | PanelEvent::Pinned { item, .. }
            | PanelEvent::Object { item, .. } => {
                self.apply_upsert(item);
                BulletinEffect::None
            }
            PanelEvent::Removed { id, .. } => {
                if let Some(index) = self.items.iter().position(|item| item.id == id) {
                    let removed = self.items.remove(index);
                    self.change_counts(item_counts(&removed), (0, 0));
                }
                BulletinEffect::Removed(id)
            }
            PanelEvent::FolderCreated { folder, .. } | PanelEvent::FolderUpdated { folder, .. } => {
                if let Some(current) = self
                    .folders
                    .iter_mut()
                    .find(|current| current.id == folder.id)
                {
                    *current = folder;
                } else {
                    self.folders.push(folder);
                }
                self.folders
                    .sort_by(|left, right| left.name.cmp(&right.name));
                BulletinEffect::None
            }
            PanelEvent::FolderRemoved { id, .. } => {
                self.folders.retain(|folder| folder.id != id);
                BulletinEffect::None
            }
            PanelEvent::Resync { .. } => BulletinEffect::Resync,
        }
    }
}

fn upsert(items: &mut Vec<ChatSummary>, item: ChatSummary) {
    if let Some(current) = items.iter_mut().find(|current| current.id == item.id) {
        *current = item;
    } else {
        items.push(item);
    }
}

fn sort_items(items: &mut [ChatSummary]) {
    items.sort_by_key(|item| std::cmp::Reverse(item.updated_at));
}

/// The shared state the browser source callbacks mutate.
#[derive(Clone)]
pub struct BulletinSignals {
    pub items: RwSignal<Vec<ChatSummary>>,
    pub folders: RwSignal<Vec<ChatFolder>>,
    pub next_cursor: RwSignal<Option<String>>,
    pub pinned_count: RwSignal<usize>,
    pub archived_count: RwSignal<usize>,
    pub search: RwSignal<Option<Vec<ChatSummary>>>,
    pub search_query: RwSignal<String>,
    pub search_next_cursor: RwSignal<Option<String>>,
    pub error: RwSignal<Option<String>>,
    pub wake: RwSignal<Option<(u32, String)>>,
    pub generation: RwSignal<u32>,
    pub slot: Rc<RefCell<Option<web_sys::EventSource>>>,
}

impl BulletinSignals {
    fn apply(&self, event: PanelEvent) {
        let effect = {
            let mut state = SidebarState {
                items: self.items.get_untracked(),
                folders: self.folders.get_untracked(),
                cursor: None,
                next_cursor: self.next_cursor.get_untracked(),
                pinned_count: self.pinned_count.get_untracked(),
                archived_count: self.archived_count.get_untracked(),
            };
            let effect = state.apply(event.clone());
            self.items.set(state.items);
            self.folders.set(state.folders);
            self.next_cursor.set(state.next_cursor);
            self.pinned_count.set(state.pinned_count);
            self.archived_count.set(state.archived_count);
            effect
        };
        if !self.search_query.get_untracked().trim().is_empty() {
            self.refresh_search();
        }
        if let PanelEvent::Working { item, .. } = &event {
            if item.working {
                if let Some(chat_id) = item.chat_id.clone() {
                    self.bump_wake(chat_id);
                }
            }
        }
        if matches!(&event, PanelEvent::Snapshot { .. }) {
            let working = self
                .items
                .get_untracked()
                .iter()
                .find(|item| item.working)
                .and_then(|item| item.chat_id.clone());
            if let Some(chat_id) = working {
                self.bump_wake(chat_id);
            }
        }
        match effect {
            BulletinEffect::None => {}
            BulletinEffect::Resync => self.resync(),
            BulletinEffect::Removed(_) => {}
        }
    }

    fn bump_wake(&self, chat_id: String) {
        let tick = self.wake.get_untracked().map(|(tick, _)| tick).unwrap_or(0) + 1;
        self.wake.set(Some((tick, chat_id)));
    }

    fn refresh_search(&self) {
        let query = self.search_query.get_untracked().trim().to_owned();
        if query.is_empty() {
            return;
        }
        let signals = self.clone();
        leptos::task::spawn_local(async move {
            let generation = signals.generation.get_untracked();
            if let Ok(page) = api::search_items(&query, None).await {
                if signals.generation.get_untracked() == generation
                    && signals.search_query.get_untracked().trim() == query
                {
                    signals.search_next_cursor.set(page.next_cursor);
                    signals.search.set(Some(page.items));
                }
            }
        });
    }

    fn resync(&self) {
        let signals = self.clone();
        leptos::task::spawn_local(async move {
            let generation = signals.generation.get_untracked();
            // Close the old stream first: the fresh snapshot plus a new stream from its cursor
            // replays anything that happened while the snapshot was being read.
            close(&signals.slot);
            match api::panel_status().await {
                Ok(snapshot) => {
                    if signals.generation.get_untracked() != generation {
                        return;
                    }
                    let cursor = snapshot.cursor.clone();
                    let mut state = SidebarState {
                        items: signals.items.get_untracked(),
                        folders: signals.folders.get_untracked(),
                        cursor: None,
                        next_cursor: None,
                        pinned_count: 0,
                        archived_count: 0,
                    };
                    state.replace(snapshot);
                    signals.items.set(state.items);
                    signals.folders.set(state.folders);
                    signals.next_cursor.set(state.next_cursor);
                    signals.pinned_count.set(state.pinned_count);
                    signals.archived_count.set(state.archived_count);
                    signals.refresh_search();
                    open(signals, cursor);
                }
                Err(cause) => {
                    if signals.generation.get_untracked() == generation {
                        signals.error.set(Some(cause));
                    }
                }
            }
        });
    }
}

/// Open the bulletin after an initial snapshot. `slot` keeps the current source so an identity
/// change can close it before opening the next one.
pub fn open(signals: BulletinSignals, cursor: String) {
    let url = format!("/api/panel/events?since={}", encode(&cursor));
    let Ok(source) = web_sys::EventSource::new(&url) else {
        return;
    };
    let on_message = {
        let signals = signals.clone();
        Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |message: web_sys::MessageEvent| {
            let Some(data) = message.data().as_string() else {
                return;
            };
            let Ok(event) = serde_json::from_str::<PanelEvent>(&data) else {
                return;
            };
            signals.apply(event);
        })
    };
    source.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    on_message.forget();

    let on_error = {
        let error = signals.error;
        Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            // EventSource reconnects by itself; the server answers with a snapshot if the cursor
            // no longer resolves. Keep the last error quiet so a brief reconnect doesn't flash.
            let _ = error;
        })
    };
    source.set_onerror(Some(on_error.as_ref().unchecked_ref()));
    on_error.forget();

    if let Some(old) = signals.slot.borrow_mut().replace(source) {
        old.set_onmessage(None);
        old.set_onerror(None);
        old.close();
    }
}

pub fn close(slot: &Rc<RefCell<Option<web_sys::EventSource>>>) {
    if let Some(old) = slot.borrow_mut().take() {
        old.set_onmessage(None);
        old.set_onerror(None);
        old.close();
    }
}

fn encode(value: &str) -> String {
    js_sys::encode_uri_component(value)
        .as_string()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use icarus_core::PanelItem;

    fn item(id: &str, title: &str, updated_at: i64) -> PanelItem {
        PanelItem {
            id: id.to_owned(),
            kind: "chat".to_owned(),
            plugin: None,
            chat_id: Some(id.to_owned()),
            icon: None,
            title: title.to_owned(),
            unread: false,
            working: false,
            pinned: false,
            archived: false,
            scheduled: false,
            folder_id: None,
            shared_with_me: false,
            channel: Some("web".to_owned()),
            private: false,
            updated_at,
        }
    }

    fn snapshot() -> PanelSnapshot {
        PanelSnapshot {
            items: vec![item("a", "Older", 10), item("b", "Newer", 20)],
            folders: Vec::new(),
            cursor: "epoch:4".to_owned(),
            next_cursor: None,
            pinned_count: 0,
            archived_count: 0,
        }
    }

    #[test]
    fn snapshot_replaces_and_sorts_newest_first() {
        let mut state = SidebarState::default();
        state.replace(snapshot());
        assert_eq!(state.items[0].id, "b");
        assert_eq!(state.cursor.as_deref(), Some("epoch:4"));

        assert_eq!(
            state.apply(PanelEvent::Removed {
                seq: 5,
                id: "b".to_owned()
            }),
            BulletinEffect::Removed("b".to_owned())
        );
        assert_eq!(state.items.len(), 1);
        assert_eq!(state.items[0].id, "a");
    }

    #[test]
    fn item_events_upsert_and_keep_order() {
        let mut state = SidebarState::default();
        state.replace(snapshot());
        let mut changed = item("a", "Renamed", 30);
        changed.working = true;
        state.apply(PanelEvent::Working {
            seq: 6,
            item: changed,
        });
        assert_eq!(state.items[0].id, "a");
        assert_eq!(state.items[0].title, "Renamed");
        assert!(state.items[0].working);

        let mut fresh = item("c", "Fresh", 40);
        fresh.unread = true;
        state.apply(PanelEvent::Created {
            seq: 7,
            item: fresh,
        });
        assert_eq!(state.items.len(), 3);
        assert_eq!(state.items[0].id, "c");
    }

    #[test]
    fn folder_created_is_added_once_and_sorted() {
        let mut state = SidebarState::default();
        state.replace(snapshot());
        let folder = ChatFolder {
            id: "f1".to_owned(),
            name: "Work".to_owned(),
            collapsed: false,
            item_count: 0,
        };
        state.apply(PanelEvent::FolderCreated {
            seq: 8,
            folder: folder.clone(),
        });
        state.apply(PanelEvent::FolderCreated {
            seq: 9,
            folder: ChatFolder {
                id: "f2".to_owned(),
                name: "Alpha".to_owned(),
                collapsed: false,
                item_count: 0,
            },
        });
        assert_eq!(state.folders.len(), 2);
        assert_eq!(state.folders[0].name, "Alpha");
    }

    #[test]
    fn live_layout_events_update_counts_and_keep_the_page_cursor() {
        let mut state = SidebarState::default();
        state.replace(PanelSnapshot {
            items: vec![item("a", "One", 10), item("b", "Two", 20)],
            folders: Vec::new(),
            cursor: "epoch:4".to_owned(),
            next_cursor: Some("page:2".to_owned()),
            pinned_count: 0,
            archived_count: 0,
        });

        let mut pinned = item("a", "One", 10);
        pinned.pinned = true;
        state.apply(PanelEvent::Pinned {
            seq: 5,
            item: pinned.clone(),
        });
        assert_eq!(state.pinned_count, 1);
        assert_eq!(state.next_cursor.as_deref(), Some("page:2"));

        pinned.pinned = false;
        state.apply(PanelEvent::Folder {
            seq: 6,
            item: pinned.clone(),
        });
        assert_eq!(state.pinned_count, 0);

        let mut archived = item("a", "One", 10);
        archived.archived = true;
        state.apply(PanelEvent::Archived {
            seq: 7,
            item: archived,
        });
        assert_eq!(state.archived_count, 1);

        let mut restored = item("a", "One", 10);
        restored.archived = false;
        state.apply(PanelEvent::Archived {
            seq: 8,
            item: restored,
        });
        assert_eq!(state.archived_count, 0);

        let mut archived = item("b", "Two", 20);
        archived.archived = true;
        state.apply(PanelEvent::Archived {
            seq: 9,
            item: archived,
        });
        assert_eq!(state.archived_count, 1);
        state.apply(PanelEvent::Removed {
            seq: 10,
            id: "b".to_owned(),
        });
        assert_eq!(state.archived_count, 0);
        assert_eq!(state.next_cursor.as_deref(), Some("page:2"));
    }

    #[test]
    fn resync_is_reported_for_the_client_to_refetch() {
        let mut state = SidebarState::default();
        assert_eq!(
            state.apply(PanelEvent::Resync { seq: 10 }),
            BulletinEffect::Resync
        );
    }
}
