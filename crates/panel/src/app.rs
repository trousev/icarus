//! The panel: the sidebar of objects, the screens and the conversation.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use crate::browser_live::BrowserLive;
use gloo_timers::future::TimeoutFuture;
use icarus_core::{Access, ChatFolder, ChatSummary, Profile};
use icarus_panel_kit::chat::{ChatMenu, ChatRow, Conversation};
use icarus_panel_kit::resize::{PanelResizer, PanelSide};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::admin::{AdminController, AdminDetail, AdminNav};
use crate::api::{self, PluginPageLink};
use crate::files::WorkspaceFiles;
use crate::folder_menu::FolderMenu;
use crate::i18n::{has_locale_override, is_locale, set_locale, tr};
use crate::icons::{
    ArrowLeftIcon, ChevronDownIcon, ChevronLeftIcon, ChevronUpIcon, LockIcon, MenuIcon, PlusIcon,
    SearchIcon, XIcon,
};
use crate::js;
use crate::maintenance::Maintenance;
use crate::object::ObjectView;
use crate::parts::{tr_signal, RowText};
use crate::plugins::Plugins as PluginsScreen;
use crate::providers::Providers;
use crate::route::{
    self, plugin_page_path, Route, SettingsSection, ADMIN_PATH, MAINTENANCE_PATH, NEW_CHAT_PATH,
    NEW_PRIVATE_CHAT_PATH, PLUGINS_PATH, PROVIDERS_PATH,
};
use crate::section_header::SectionHeader;
use crate::settings::Settings;
use crate::shell::{GuestScreen, ImpersonationBanner};
use icarus_panel_kit::logo::{IcarusDefs, IcarusMark};

type SettingsEntry = (SettingsSection, fn() -> String, bool);

fn personal_settings_label() -> String {
    tr("Personal settings")
}

fn security_label() -> String {
    tr("Security")
}

fn service_status_label() -> String {
    tr("Service status")
}

fn service_settings_label() -> String {
    tr("Service settings")
}

/// Whether a person's role reaches the minimum level a screen or page declares.
fn role_allows(role: &str, min: Access) -> bool {
    Access::parse(role).unwrap_or(Access::Guest) >= min
}

/// Where "AI capabilities" opens: providers for an administrator, otherwise the first plugin page
/// the server lists for this person.
fn capabilities_path(role: &str, pages: &[PluginPageLink]) -> Option<String> {
    if role_allows(role, Access::Admin) {
        return Some(PROVIDERS_PATH.to_owned());
    }
    if !role_allows(role, Access::User) {
        return None;
    }
    pages
        .first()
        .map(|page| plugin_page_path(&page.plugin, &page.id))
}

/// The pages the service lists that this panel bundle does not know how to render. A non-empty
/// result means the open tab still runs an older bundle than the service, usually because a new
/// plugin page was deployed while the tab stayed open. The signature is stable for one set of
/// pages, so a tab reloads at most once per new page and never loops when the page stays unknown.
fn unknown_page_signature(pages: &[PluginPageLink]) -> Option<String> {
    let mut unknown: Vec<String> = pages
        .iter()
        .filter(|page| icarus_panel_plugins::page(&page.plugin, &page.id).is_none())
        .map(|page| format!("{}/{}", page.plugin, page.id))
        .collect();
    if unknown.is_empty() {
        return None;
    }
    unknown.sort();
    Some(unknown.join(","))
}

const STALE_PANEL_KEY: &str = "icarus-panel-stale";

/// Reload the panel once for a set of unknown server pages so the browser fetches the current
/// bundle. Session storage remembers the attempt across the reload; without storage there is no
/// safe way to stop a reload loop, so the caller keeps the old page and filters dead nav entries.
fn reload_stale_panel(signature: &str) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Some(storage) = window.session_storage().ok().flatten() else {
        return;
    };
    if storage.get_item(STALE_PANEL_KEY).ok().flatten().as_deref() == Some(signature) {
        return;
    }
    if storage.set_item(STALE_PANEL_KEY, signature).is_ok() {
        let _ = window.location().reload();
    }
}

fn clear_stale_panel_mark() {
    if let Some(storage) =
        web_sys::window().and_then(|window| window.session_storage().ok().flatten())
    {
        let _ = storage.remove_item(STALE_PANEL_KEY);
    }
}

/// The signed-in person's username for the account button and menu. While the profile is
/// still loading, or if the server gave no name, fall back to the generic label.
fn account_label(profile: Option<&Profile>) -> String {
    profile
        .map(|profile| {
            let login = profile.login.trim();
            if login.is_empty() {
                profile.display_name.trim().to_owned()
            } else {
                login.to_owned()
            }
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| tr("You"))
}

fn settings_sections(admin: bool) -> Vec<SettingsEntry> {
    let mut sections: Vec<SettingsEntry> = vec![
        (
            SettingsSection::Personal,
            personal_settings_label as fn() -> String,
            false,
        ),
        (
            SettingsSection::Security,
            security_label as fn() -> String,
            true,
        ),
    ];
    if admin {
        sections.push((
            SettingsSection::Service,
            service_status_label as fn() -> String,
            false,
        ));
        sections.push((
            SettingsSection::ServiceSettings,
            service_settings_label as fn() -> String,
            false,
        ));
    }
    sections
}

#[derive(Clone, PartialEq, Eq)]
enum MenuTarget {
    Item(String),
    Folder(String),
}

#[derive(Clone)]
struct MenuState {
    target: MenuTarget,
    right: f64,
    top: f64,
    bottom: f64,
}

/// A recurring task with no pin or user folder lives in the virtual "Tasks" section.
fn is_task_item(item: &ChatSummary) -> bool {
    item.scheduled
        && !item.shared_with_me
        && !item.pinned
        && item.folder_id.is_none()
        && !item.archived
}

/// Shared objects without their own layout live in the virtual "Shared With Me" section.
fn is_shared_item(item: &ChatSummary) -> bool {
    item.shared_with_me && !item.pinned && item.folder_id.is_none() && !item.archived
}

/// "Recent" holds ordinary unfiled owned items; tasks and shared objects never land there.
fn is_recent_item(item: &ChatSummary) -> bool {
    !item.shared_with_me
        && !item.scheduled
        && !item.pinned
        && item.folder_id.is_none()
        && !item.archived
}

/// Each virtual section only accepts the kind of item that belongs in it.
fn drop_allowed(item: &ChatSummary, target: &str) -> bool {
    match target {
        "tasks" => item.scheduled && !item.shared_with_me,
        "recent" => !item.scheduled && !item.shared_with_me,
        "shared" => item.shared_with_me,
        _ => true,
    }
}

/// A counted sidebar section with rows outside the loaded page(s).
#[derive(Clone, Debug, PartialEq, Eq)]
enum SidebarSection {
    Pinned,
    Archived,
    Folder(String),
}

impl SidebarSection {
    fn key(&self, generation: u32, count: usize) -> String {
        match self {
            Self::Pinned => format!("{generation}:pinned:{count}"),
            Self::Archived => format!("{generation}:archived:{count}"),
            Self::Folder(id) => format!("{generation}:folder:{id}:{count}"),
        }
    }
}

/// A search response belongs to the current query, not to an older request in flight.
fn search_request_current(
    current_seq: u64,
    expected_seq: u64,
    current_query: &str,
    query: &str,
) -> bool {
    current_seq == expected_seq && current_query.trim() == query
}

/// Open sections that still have more items than the loaded list contains.
fn pending_sections(
    items: &[ChatSummary],
    folders: &[ChatFolder],
    pinned_count: usize,
    archived_count: usize,
    pinned_collapsed: bool,
    archived_collapsed: bool,
) -> Vec<(SidebarSection, usize)> {
    let mut sections = Vec::new();
    if !pinned_collapsed {
        let loaded = items
            .iter()
            .filter(|item| item.pinned && !item.archived)
            .count();
        if pinned_count > loaded {
            sections.push((SidebarSection::Pinned, pinned_count));
        }
    }
    if !archived_collapsed {
        let loaded = items.iter().filter(|item| item.archived).count();
        if archived_count > loaded {
            sections.push((SidebarSection::Archived, archived_count));
        }
    }
    for folder in folders {
        if folder.collapsed {
            continue;
        }
        let loaded = items
            .iter()
            .filter(|item| {
                !item.pinned
                    && !item.archived
                    && item.folder_id.as_deref() == Some(folder.id.as_str())
            })
            .count();
        let total = folder.item_count.max(0) as usize;
        if total > loaded {
            sections.push((SidebarSection::Folder(folder.id.clone()), total));
        }
    }
    sections
}

async fn fetch_section(section: SidebarSection) -> Result<Vec<ChatSummary>, String> {
    let mut cursor = None;
    let mut found = Vec::new();
    loop {
        let page = match &section {
            SidebarSection::Pinned => api::list_pinned_items(cursor.as_deref()).await?,
            SidebarSection::Archived => api::list_archived_items(cursor.as_deref()).await?,
            SidebarSection::Folder(id) => api::list_folder_items(id, cursor.as_deref()).await?,
        };
        found.extend(page.items);
        if page.next_cursor.is_none() {
            return Ok(found);
        }
        cursor = page.next_cursor;
    }
}

/// Resolves the item a menu was opened for, whether it came from the sidebar or search results.
fn find_menu_item(
    items: &[ChatSummary],
    search_results: Option<&[ChatSummary]>,
    id: &str,
) -> Option<ChatSummary> {
    items
        .iter()
        .find(|item| item.id == id)
        .or_else(|| search_results?.iter().find(|item| item.id == id))
        .cloned()
}

fn menu_anchor(event: &web_sys::MouseEvent) -> (f64, f64, f64) {
    match event
        .current_target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
    {
        Some(target) => {
            let rect = target.get_bounding_client_rect();
            let width = js::window()
                .inner_width()
                .ok()
                .and_then(|value| value.as_f64())
                .unwrap_or(0.0);
            let height = js::window()
                .inner_height()
                .ok()
                .and_then(|value| value.as_f64())
                .unwrap_or(0.0);
            (
                (width - rect.right()).max(8.0),
                rect.bottom() + 6.0,
                height - rect.top() + 6.0,
            )
        }
        None => (8.0, 0.0, 0.0),
    }
}

#[component]
pub fn App() -> impl IntoView {
    let _language = crate::i18n::init();
    let dark = RwSignal::new(crate::theme::init());

    let items = RwSignal::new(Vec::<ChatSummary>::new());
    let folders = RwSignal::new(Vec::<ChatFolder>::new());
    let collapsed = RwSignal::new(false);
    let drawer = RwSignal::new(false);
    let mobile = RwSignal::new(js::is_mobile());
    let menu = RwSignal::new(None::<MenuState>);
    let new_chat_menu = RwSignal::new(false);
    let pinned_collapsed = RwSignal::new(false);
    let tasks_collapsed = RwSignal::new(false);
    let shared_collapsed = RwSignal::new(false);
    let archived_collapsed = RwSignal::new(false);
    let dragged_item_id = RwSignal::new(None::<String>);
    let drop_target = RwSignal::new(None::<String>);
    let profile_menu = RwSignal::new(false);
    let profile = RwSignal::new(None::<Profile>);
    let plugin_pages = RwSignal::new(Vec::<PluginPageLink>::new());
    let plugins_version = RwSignal::new(0u32);
    let identity_version = RwSignal::new(0u32);
    let chat_query = RwSignal::new(String::new());
    let files_open = RwSignal::new(false);
    let files_refresh = RwSignal::new(0u32);
    let search_results = RwSignal::new(None::<Vec<ChatSummary>>);
    let next_cursor = RwSignal::new(None::<String>);
    let pinned_count = RwSignal::new(0usize);
    let archived_count = RwSignal::new(0usize);
    let search_next_cursor = RwSignal::new(None::<String>);
    let search_loading = RwSignal::new(false);
    let search_seq = RwSignal::new(0u64);
    let loading_more = RwSignal::new(false);
    let search_loading_more = RwSignal::new(false);
    let chat_wake = RwSignal::new(None::<(u32, String)>);
    let bulletin_generation = RwSignal::new(0u32);
    let search_input = NodeRef::<leptos::html::Input>::new();
    let path = RwSignal::new(js::pathname());
    let error = RwSignal::new(None::<String>);

    let route = Memo::new(move |_| route::parse(&path.get()));
    let active_id = Memo::new(move |_| match route.get() {
        Route::Chat { chat_id, .. } => chat_id,
        _ => None,
    });
    let new_private = Memo::new(move |_| {
        matches!(
            route.get(),
            Route::Chat {
                chat_id: None,
                private: true
            }
        )
    });
    let object_id = Memo::new(move |_| match route.get() {
        Route::Object { id } => Some(id),
        _ => None,
    });
    let settings_section = Memo::new(move |_| match route.get() {
        Route::Settings { section } => section,
        _ => SettingsSection::Personal,
    });
    let is_chat = Memo::new(move |_| matches!(route.get(), Route::Chat { .. }));
    let is_object = Memo::new(move |_| matches!(route.get(), Route::Object { .. }));
    // Chats and objects share the chats chrome in the sidebar; settings, admin and plugin pages
    // are the only screens that need a way back to chats.
    let in_chats = Memo::new(move |_| is_chat.get() || is_object.get());
    let chat_search = Memo::new(move |_| chat_query.get().trim().to_owned());
    let searching = Memo::new(move |_| !chat_search.get().is_empty());
    let is_admin = Memo::new(move |_| matches!(route.get(), Route::Admin));
    let is_administrator = Memo::new(move |_| {
        profile
            .get()
            .map(|profile| role_allows(&profile.role, Access::Admin))
            .unwrap_or(false)
    });
    let is_settings = Memo::new(move |_| matches!(route.get(), Route::Settings { .. }));
    let is_providers = Memo::new(move |_| matches!(route.get(), Route::Providers));
    let is_plugins = Memo::new(move |_| matches!(route.get(), Route::Plugins));
    let is_maintenance = Memo::new(move |_| matches!(route.get(), Route::Maintenance));
    let plugin_page = Memo::new(move |_| match route.get() {
        Route::PluginPage { plugin, page } => Some((plugin, page)),
        _ => None,
    });
    // "AI capabilities" is one drawer: providers, the switches, maintenance and every plugin page.
    let capabilities_open = Memo::new(move |_| {
        is_providers.get()
            || is_plugins.get()
            || is_maintenance.get()
            || plugin_page.get().is_some()
    });

    let signed_in = Memo::new(move |_| {
        profile
            .get()
            .map(|profile| role_allows(&profile.role, Access::User))
            .unwrap_or(false)
    });
    let capabilities_target = Memo::new(move |_| {
        let role = profile.get()?.role;
        capabilities_path(&role, &plugin_pages.get())
    });

    let pinned_items = Memo::new(move |_| {
        items
            .get()
            .into_iter()
            .filter(|item| item.pinned && !item.archived)
            .collect::<Vec<_>>()
    });
    let task_items = Memo::new(move |_| {
        items
            .get()
            .into_iter()
            .filter(is_task_item)
            .collect::<Vec<_>>()
    });
    let shared_items = Memo::new(move |_| {
        items
            .get()
            .into_iter()
            .filter(is_shared_item)
            .collect::<Vec<_>>()
    });
    let recent_items = Memo::new(move |_| {
        items
            .get()
            .into_iter()
            .filter(is_recent_item)
            .collect::<Vec<_>>()
    });
    let archived_items = Memo::new(move |_| {
        items
            .get()
            .into_iter()
            .filter(|item| item.archived)
            .collect::<Vec<_>>()
    });
    let sorted_folders = Memo::new(move |_| {
        let mut list = folders.get();
        list.sort_by(|left, right| js::locale_compare(&left.name, &right.name, "ru"));
        list
    });

    let navigate = move |to: &str| {
        js::go(to, false);
        path.set(to.to_owned());
    };

    // The browser's Back button and manual address edits.
    {
        let handler = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            path.set(js::pathname());
        });
        let _ = js::window()
            .add_event_listener_with_callback("popstate", handler.as_ref().unchecked_ref());
        handler.forget();
    }

    // The sidebar loads one snapshot, then follows the cross-chat bulletin. A reconnect either
    // replays the missed events or replaces the state with a fresh snapshot from the server.
    let bulletin_slot: Rc<RefCell<Option<web_sys::EventSource>>> = Rc::new(RefCell::new(None));
    Effect::new(move |_| {
        let signed = signed_in.get();
        let _ = identity_version.get();
        let slot = bulletin_slot.clone();
        let generation = bulletin_generation.get_untracked() + 1;
        bulletin_generation.set(generation);
        crate::bulletin::close(&slot);
        if !signed {
            items.set(Vec::new());
            folders.set(Vec::new());
            return;
        }
        let signals = crate::bulletin::BulletinSignals {
            items,
            folders,
            next_cursor,
            pinned_count,
            archived_count,
            search: search_results,
            search_query: chat_query,
            search_next_cursor,
            error,
            wake: chat_wake,
            generation: bulletin_generation,
            slot: slot.clone(),
        };
        leptos::task::spawn_local(async move {
            match api::panel_status().await {
                Ok(snapshot) => {
                    if signals.generation.get_untracked() != generation {
                        return;
                    }
                    let cursor = snapshot.cursor.clone();
                    let mut state = crate::bulletin::SidebarState {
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
                    crate::bulletin::open(signals, cursor);
                }
                Err(cause) => {
                    if signals.generation.get_untracked() == generation {
                        signals.error.set(Some(cause));
                    }
                }
            }
        });
    });

    // The sidebar search narrows items by title and by chat message text; the debounce keeps
    // one keystroke from hitting the database twice.
    Effect::new(move |_| {
        let query = chat_search.get();
        let seq = search_seq.get_untracked() + 1;
        search_seq.set(seq);
        search_loading_more.set(false);
        if query.is_empty() {
            search_results.set(None);
            search_next_cursor.set(None);
            search_loading.set(false);
            return;
        }
        search_results.set(None);
        search_next_cursor.set(None);
        search_loading.set(true);
        leptos::task::spawn_local(async move {
            TimeoutFuture::new(150).await;
            if !search_request_current(
                search_seq.get_untracked(),
                seq,
                &chat_search.get_untracked(),
                &query,
            ) {
                return;
            }
            match api::search_items(&query, None).await {
                Ok(page)
                    if search_request_current(
                        search_seq.get_untracked(),
                        seq,
                        &chat_search.get_untracked(),
                        &query,
                    ) =>
                {
                    search_next_cursor.set(page.next_cursor);
                    search_results.set(Some(page.items));
                    search_loading.set(false);
                }
                Ok(_) => {}
                Err(cause) => {
                    if search_request_current(
                        search_seq.get_untracked(),
                        seq,
                        &chat_search.get_untracked(),
                        &query,
                    ) {
                        search_loading.set(false);
                        error.set(Some(cause));
                    }
                }
            }
        });
    });

    let load_more_items = move || {
        if loading_more.get_untracked() {
            return;
        }
        let Some(cursor) = next_cursor.get_untracked() else {
            return;
        };
        loading_more.set(true);
        leptos::task::spawn_local(async move {
            match api::list_items(Some(&cursor)).await {
                Ok(page) => {
                    let active = active_id.get_untracked();
                    next_cursor.set(page.next_cursor);
                    pinned_count.set(page.pinned_count);
                    archived_count.set(page.archived_count);
                    items.update(|list| {
                        for mut item in page.items {
                            if item.chat_id.as_deref() == active.as_deref() {
                                item.unread = false;
                            }
                            if !list.iter().any(|current| current.id == item.id) {
                                list.push(item);
                            }
                        }
                    });
                }
                Err(cause) => error.set(Some(cause)),
            }
            loading_more.set(false);
        });
    };

    let load_more_search = move || {
        if search_loading_more.get_untracked() {
            return;
        }
        let Some(cursor) = search_next_cursor.get_untracked() else {
            return;
        };
        let query = chat_search.get_untracked();
        if query.is_empty() {
            return;
        }
        let seq = search_seq.get_untracked();
        search_loading_more.set(true);
        leptos::task::spawn_local(async move {
            let result = api::search_items(&query, Some(&cursor)).await;
            if !search_request_current(
                search_seq.get_untracked(),
                seq,
                &chat_search.get_untracked(),
                &query,
            ) {
                return;
            }
            match result {
                Ok(page) => {
                    search_next_cursor.set(page.next_cursor);
                    search_results.update(|current| {
                        if let Some(list) = current {
                            for item in page.items {
                                if !list.iter().any(|current| current.id == item.id) {
                                    list.push(item);
                                }
                            }
                        }
                    });
                }
                Err(cause) => error.set(Some(cause)),
            }
            search_loading_more.set(false);
        });
    };

    // A counted section can contain an old item past the first sidebar page. Fetch that section
    // directly instead of walking all sidebar pages until the item shows up. Requests are keyed
    // by identity and count, with bounded retries, so failures neither loop every frame nor leak
    // across an identity switch.
    let section_requests = RwSignal::new(HashSet::<String>::new());
    let section_attempts = StoredValue::new(HashMap::<String, u32>::new());
    Effect::new(move |_| {
        let generation = bulletin_generation.get();
        if !chat_query.get().trim().is_empty() {
            let mut requests = section_requests.get_untracked();
            if !requests.is_empty() {
                requests.clear();
                section_requests.set(requests);
            }
            return;
        }
        let current_items = items.get();
        let current_folders = folders.get();
        let pending = pending_sections(
            &current_items,
            &current_folders,
            pinned_count.get(),
            archived_count.get(),
            pinned_collapsed.get(),
            archived_collapsed.get(),
        );
        let pending_keys: HashSet<String> = pending
            .iter()
            .map(|(section, count)| section.key(generation, *count))
            .collect();
        section_attempts.update_value(|map| map.retain(|key, _| pending_keys.contains(key)));
        let mut requests = section_requests.get();
        let before = requests.clone();
        requests.retain(|key| pending_keys.contains(key));
        let mut to_fetch = Vec::new();
        for (section, count) in pending {
            let key = section.key(generation, count);
            if requests.contains(&key) {
                continue;
            }
            requests.insert(key.clone());
            to_fetch.push((section, key));
        }
        if requests != before {
            section_requests.set(requests);
        }
        for (section, key) in to_fetch {
            let attempt =
                section_attempts.with_value(|map| map.get(&key).copied().unwrap_or(0) + 1);
            section_attempts.update_value(|map| {
                map.insert(key.clone(), attempt);
            });
            let retry_key = key.clone();
            leptos::task::spawn_local(async move {
                let result = fetch_section(section).await;
                if bulletin_generation.get_untracked() != generation {
                    return;
                }
                match result {
                    Ok(found) => {
                        let active = active_id.get_untracked();
                        items.update(|list| {
                            for mut item in found {
                                if item.chat_id.as_deref() == active.as_deref() {
                                    item.unread = false;
                                }
                                if !list.iter().any(|current| current.id == item.id) {
                                    list.push(item);
                                }
                            }
                        });
                    }
                    Err(cause) => {
                        error.set(Some(cause));
                        if attempt < 3 {
                            leptos::task::spawn_local(async move {
                                TimeoutFuture::new(1_500 * attempt).await;
                                if bulletin_generation.get_untracked() != generation {
                                    return;
                                }
                                section_requests.update(|requests| {
                                    requests.remove(&retry_key);
                                });
                            });
                        }
                    }
                }
            });
        }
    });

    // If the first page does not fill the sidebar there is nothing to scroll yet: top it up
    // until the list scrolls or there are no more pages.
    Effect::new(move |_| {
        let _ = items.get().len();
        let _ = search_results.get().map(|results| results.len());
        let _ = next_cursor.get();
        let _ = search_next_cursor.get();
        crate::js::request_animation_frame(move || {
            let Some(nav) = web_sys::window()
                .and_then(|window| window.document())
                .and_then(|document| document.get_element_by_id("chatNav"))
            else {
                return;
            };
            if nav.client_height() == 0 || nav.scroll_height() > nav.client_height() + 24 {
                return;
            }
            if chat_query.get_untracked().trim().is_empty() {
                load_more_items();
            } else {
                load_more_search();
            }
        });
    });

    // The pages the server allows decide what "AI capabilities" shows; reloaded when the
    // identity changes or a plugin is switched on the Plugins screen.
    Effect::new(move |_| {
        let _ = identity_version.get();
        let _ = plugins_version.get();
        if !signed_in.get() {
            return;
        }
        leptos::task::spawn_local(async move {
            if let Ok(list) = api::list_plugin_pages().await {
                match unknown_page_signature(&list) {
                    Some(signature) => reload_stale_panel(&signature),
                    None => clear_stale_panel_mark(),
                }
                plugin_pages.set(list);
            }
        });
    });

    Effect::new(move |_| {
        let _ = path.get();
        new_chat_menu.set(false);
    });

    // A path the panel does not know is not worth keeping in the address bar.
    Effect::new(move |_| {
        if matches!(route.get(), Route::Unknown) {
            js::go(NEW_CHAT_PATH, true);
            path.set(NEW_CHAT_PATH.to_owned());
        }
    });

    // Administrator-only screens and plugin pages are not rendered for a regular user; a stale
    // link or a changed level goes back to the new-chat screen.
    Effect::new(move |_| {
        let Some(person) = profile.get() else {
            return;
        };
        let forbidden = match route.get() {
            Route::Providers | Route::Plugins | Route::Maintenance => {
                !role_allows(&person.role, Access::Admin)
            }
            Route::PluginPage { plugin, page } => icarus_panel_plugins::page(&plugin, &page)
                .map(|page| !role_allows(&person.role, page.min_access))
                .unwrap_or(true),
            _ => false,
        };
        if forbidden {
            js::go(NEW_CHAT_PATH, true);
            path.set(NEW_CHAT_PATH.to_owned());
        }
    });

    Effect::new(move |_| {
        leptos::task::spawn_local(async move {
            match api::get_profile().await {
                Ok(next) => {
                    if !has_locale_override() && is_locale(&next.ui_language) {
                        set_locale(&next.ui_language);
                    }
                    profile.set(Some(next));
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    // The narrow layout: the sidebar becomes a drawer.
    {
        let handler = Closure::<dyn FnMut(web_sys::MediaQueryListEvent)>::new(move |_| {
            let narrow = js::is_mobile();
            mobile.set(narrow);
            if !narrow {
                drawer.set(false);
            }
        });
        if let Ok(Some(query)) = js::window().match_media("(max-width: 860px)") {
            let _ =
                query.add_event_listener_with_callback("change", handler.as_ref().unchecked_ref());
        }
        handler.forget();
    }

    // A dropped file must not navigate away from the panel.
    {
        let handler =
            Closure::<dyn FnMut(web_sys::DragEvent)>::new(move |event: web_sys::DragEvent| {
                if let Some(transfer) = event.data_transfer() {
                    if js::types_include(&transfer, "Files") {
                        event.prevent_default();
                    }
                }
            });
        let document = js::document();
        let _ =
            document.add_event_listener_with_callback("dragover", handler.as_ref().unchecked_ref());
        let _ = document.add_event_listener_with_callback("drop", handler.as_ref().unchecked_ref());
        handler.forget();
    }

    // The item menu and the new-chat menu close on Escape and on a viewport resize.
    Effect::new(move |_| {
        if menu.get().is_none() && !new_chat_menu.get() {
            return;
        }
        let key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(
            move |event: web_sys::KeyboardEvent| {
                if event.key() == "Escape" {
                    menu.set(None);
                    new_chat_menu.set(false);
                }
            },
        );
        let resize = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            menu.set(None);
            new_chat_menu.set(false);
        });
        let document = js::document();
        let _ = document.add_event_listener_with_callback("keydown", key.as_ref().unchecked_ref());
        let _ = js::window()
            .add_event_listener_with_callback("resize", resize.as_ref().unchecked_ref());
        key.forget();
        resize.forget();
    });

    // The profile menu closes on Escape and on an outside click.
    Effect::new(move |_| {
        if !profile_menu.get() {
            return;
        }
        let key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(
            move |event: web_sys::KeyboardEvent| {
                if event.key() == "Escape" {
                    profile_menu.set(false);
                }
            },
        );
        let click = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| profile_menu.set(false));
        let document = js::document();
        let _ = document.add_event_listener_with_callback("keydown", key.as_ref().unchecked_ref());
        let _ = document.add_event_listener_with_callback("click", click.as_ref().unchecked_ref());
        key.forget();
        click.forget();
    });

    // Uploads and identity changes go through actions so the screens can show their own progress.
    let avatar_change = Action::new_local(|file: &web_sys::File| {
        let file = file.clone();
        async move { api::upload_avatar(&file).await }
    });
    let avatar_clear = Action::new_local(|_: &()| async move { api::clear_avatar().await });
    let profile_change = Action::new_local(|changes: &api::ProfileChanges| {
        let changes = changes.clone();
        async move { api::update_profile(&changes).await }
    });
    let timezone = Action::new_local(|zone: &String| {
        let zone = zone.clone();
        async move { api::update_timezone(&zone).await }
    });
    Effect::new(move |_| {
        if let Some(Ok(next)) = avatar_change.value().get() {
            profile.set(Some(next));
        }
    });
    Effect::new(move |_| {
        if let Some(Ok(next)) = avatar_clear.value().get() {
            profile.set(Some(next));
        }
    });
    Effect::new(move |_| {
        if let Some(Ok(next)) = profile_change.value().get() {
            if is_locale(&next.ui_language) {
                set_locale(&next.ui_language);
            }
            profile.set(Some(next));
        }
    });
    Effect::new(move |_| {
        if let Some(Ok(next)) = timezone.value().get() {
            profile.set(Some(next));
        }
    });

    // The first visit from a browser fills the missing time zone from the browser itself. The
    // profile remembers that it was saved, so later visits keep the person's choice.
    let timezone_synced = RwSignal::new(None::<String>);
    Effect::new(move |_| {
        let Some(person) = profile.get() else {
            return;
        };
        if person.timezone_set || person.role == "guest" {
            return;
        }
        if timezone_synced.get_untracked().as_deref() == Some(person.id.as_str()) {
            return;
        }
        let Some(zone) = js::browser_timezone() else {
            return;
        };
        if !js::timezone_valid(&zone) {
            return;
        }
        timezone_synced.set(Some(person.id.clone()));
        leptos::task::spawn_local(async move {
            if let Ok(next) = api::update_timezone(&zone).await {
                profile.set(Some(next));
            }
        });
    });

    let adopt_identity = move || {
        navigate(NEW_CHAT_PATH);
        profile_menu.set(false);
        menu.set(None);
        items.set(Vec::new());
        leptos::task::spawn_local(async move {
            if let Ok(next) = api::get_profile().await {
                if is_locale(&next.ui_language) {
                    set_locale(&next.ui_language);
                }
                profile.set(Some(next));
            }
            identity_version.update(|version| *version += 1);
        });
    };

    let admin = AdminController::new(
        Signal::derive(move || is_admin.get()),
        Callback::new(move |_| adopt_identity()),
    );

    let leave_impersonation = move || {
        leptos::task::spawn_local(async move {
            if let Err(cause) = api::stop_impersonation().await {
                error.set(Some(cause));
            }
            if let Ok(next) = api::get_profile().await {
                if is_locale(&next.ui_language) {
                    set_locale(&next.ui_language);
                }
                profile.set(Some(next));
            }
            identity_version.update(|version| *version += 1);
        });
    };

    let enter_admin = move || {
        profile_menu.set(false);
        navigate(ADMIN_PATH);
        drawer.set(false);
        menu.set(None);
    };
    let enter_settings = move || {
        profile_menu.set(false);
        navigate(route::settings_path(SettingsSection::Personal));
        drawer.set(false);
        menu.set(None);
    };
    let enter_capabilities = move || {
        profile_menu.set(false);
        let role = profile
            .get_untracked()
            .map(|profile| profile.role)
            .unwrap_or_default();
        let pages = plugin_pages.get_untracked();
        if let Some(target) = capabilities_path(&role, &pages) {
            navigate(&target);
        }
        drawer.set(false);
        menu.set(None);
    };
    let back_to_chats = move || {
        match active_id.get_untracked() {
            Some(id) => navigate(&route::chat_path(&id)),
            None => navigate(NEW_CHAT_PATH),
        }
        drawer.set(false);
    };
    let open_item = move |item: ChatSummary| {
        match (item.kind == "chat", item.chat_id) {
            (true, Some(id)) => navigate(&route::chat_path(&id)),
            _ => navigate(&route::object_path(&item.id)),
        }
        drawer.set(false);
    };
    let new_chat = move || {
        navigate(NEW_CHAT_PATH);
        error.set(None);
        drawer.set(false);
    };
    let new_private_chat = move || {
        navigate(NEW_PRIVATE_CHAT_PATH);
        error.set(None);
        new_chat_menu.set(false);
        drawer.set(false);
    };

    let replace_item = move |updated: ChatSummary| {
        items.update(|list| {
            if let Some(current) = list.iter_mut().find(|current| current.id == updated.id) {
                *current = updated.clone();
            }
        });
        search_results.update(|current| {
            if let Some(list) = current {
                if let Some(item) = list.iter_mut().find(|current| current.id == updated.id) {
                    *item = updated;
                }
            }
        });
    };

    let patch_item = move |item: ChatSummary, changes: api::ItemChangesOwned| {
        leptos::task::spawn_local(async move {
            match api::update_item(&item.id, &changes).await {
                Ok(updated) => {
                    replace_item(updated);
                    if let Ok(list) = api::list_folders().await {
                        folders.set(list);
                    }
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let toggle_pin = move |item: ChatSummary| {
        menu.set(None);
        let changes = api::ItemChangesOwned {
            pinned: Some(!item.pinned),
            ..Default::default()
        };
        patch_item(item, changes);
    };
    let toggle_archive = move |item: ChatSummary| {
        menu.set(None);
        let changes = api::ItemChangesOwned {
            archived: Some(!item.archived),
            ..Default::default()
        };
        patch_item(item, changes);
    };
    let move_to_folder = move |item: ChatSummary, folder: ChatFolder| {
        menu.set(None);
        if folder.collapsed {
            let id = folder.id.clone();
            folders.update(|list| {
                if let Some(current) = list.iter_mut().find(|current| current.id == id) {
                    current.collapsed = false;
                }
            });
            let id = folder.id.clone();
            leptos::task::spawn_local(async move {
                let changes = api::FolderChanges {
                    collapsed: Some(false),
                    ..Default::default()
                };
                if let Err(cause) = api::update_folder(&id, &changes).await {
                    error.set(Some(cause));
                }
            });
        }
        patch_item(
            item,
            api::ItemChangesOwned {
                folder_id: Some(Some(folder.id.clone())),
                ..Default::default()
            },
        );
    };
    let remove_from_folder = move |item: ChatSummary| {
        menu.set(None);
        patch_item(
            item,
            api::ItemChangesOwned {
                folder_id: Some(None),
                ..Default::default()
            },
        );
    };
    let rename_item = move |item: ChatSummary, title: String| {
        menu.set(None);
        let title = title.trim().to_owned();
        if title.is_empty() || title == item.title {
            return;
        }
        patch_item(
            item,
            api::ItemChangesOwned {
                title: Some(title),
                ..Default::default()
            },
        );
    };
    let create_item_folder = move |item: ChatSummary, name: String| {
        menu.set(None);
        let name = name.trim().to_owned();
        leptos::task::spawn_local(async move {
            match api::create_folder(&name, Some(&item.id)).await {
                Ok(folder) => {
                    folders.update(|list| {
                        if let Some(current) =
                            list.iter_mut().find(|current| current.id == folder.id)
                        {
                            *current = folder.clone();
                        } else {
                            list.push(folder.clone());
                        }
                    });
                    items.update(|list| {
                        if let Some(current) = list.iter_mut().find(|current| current.id == item.id)
                        {
                            current.folder_id = Some(folder.id.clone());
                            current.pinned = false;
                        }
                    });
                    search_results.update(|current| {
                        if let Some(list) = current {
                            if let Some(current) =
                                list.iter_mut().find(|current| current.id == item.id)
                            {
                                current.folder_id = Some(folder.id.clone());
                                current.pinned = false;
                            }
                        }
                    });
                    if let Ok(list) = api::list_folders().await {
                        folders.set(list);
                    }
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    };
    let toggle_folder = move |folder: ChatFolder| {
        let id = folder.id.clone();
        let next = !folder.collapsed;
        folders.update(|list| {
            if let Some(current) = list.iter_mut().find(|current| current.id == id) {
                current.collapsed = next;
            }
        });
        let id = folder.id.clone();
        let previous = folder.collapsed;
        leptos::task::spawn_local(async move {
            let changes = api::FolderChanges {
                collapsed: Some(next),
                ..Default::default()
            };
            if let Err(cause) = api::update_folder(&id, &changes).await {
                folders.update(|list| {
                    if let Some(current) = list.iter_mut().find(|current| current.id == id) {
                        current.collapsed = previous;
                    }
                });
                error.set(Some(cause));
            }
        });
    };
    let rename_folder = move |folder: ChatFolder, name: String| {
        menu.set(None);
        let name = name.trim().to_owned();
        if name.is_empty() || name == folder.name {
            return;
        }
        leptos::task::spawn_local(async move {
            let changes = api::FolderChanges {
                name: Some(name),
                ..Default::default()
            };
            match api::update_folder(&folder.id, &changes).await {
                Ok(updated) => folders.update(|list| {
                    if let Some(current) = list.iter_mut().find(|current| current.id == updated.id)
                    {
                        *current = updated;
                    }
                }),
                Err(cause) => error.set(Some(cause)),
            }
        });
    };
    let delete_folder = move |folder: ChatFolder| {
        menu.set(None);
        let id = folder.id.clone();
        leptos::task::spawn_local(async move {
            match api::delete_folder(&id).await {
                Ok(()) => {
                    folders.update(|list| list.retain(|folder| folder.id != id));
                    let clear_folder = |list: &mut Vec<ChatSummary>| {
                        for item in list {
                            if item.folder_id.as_deref() == Some(id.as_str()) {
                                item.folder_id = None;
                            }
                        }
                    };
                    items.update(|list| clear_folder(list));
                    search_results.update(|current| {
                        if let Some(list) = current {
                            clear_folder(list);
                        }
                    });
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let start_item_drag = move |event: web_sys::DragEvent, item: ChatSummary| {
        if let Some(transfer) = event.data_transfer() {
            transfer.set_effect_allowed("move");
            let _ = transfer.set_data("text/plain", &item.id);
        }
        dragged_item_id.set(Some(item.id));
    };
    let end_item_drag = move || {
        dragged_item_id.set(None);
        drop_target.set(None);
    };
    let allow_item_drop = move |event: web_sys::DragEvent, target: String| {
        let allowed = match event.data_transfer() {
            Some(transfer) => {
                dragged_item_id.get().is_some() || js::types_include(&transfer, "text/plain")
            }
            None => false,
        };
        if !allowed {
            return;
        }
        if let Some(id) = dragged_item_id.get() {
            if let Some(item) = items.get_untracked().into_iter().find(|item| item.id == id) {
                if !drop_allowed(&item, &target) {
                    return;
                }
            }
        }
        event.prevent_default();
        if let Some(transfer) = event.data_transfer() {
            transfer.set_drop_effect("move");
        }
        drop_target.set(Some(target));
    };
    let leave_item_drop = move |target: String| {
        if drop_target.get().as_deref() == Some(target.as_str()) {
            drop_target.set(None);
        }
    };
    let drop_item = move |event: web_sys::DragEvent, target: String| {
        event.prevent_default();
        let id = event
            .data_transfer()
            .and_then(|transfer| transfer.get_data("text/plain").ok())
            .filter(|id| !id.is_empty())
            .or_else(|| dragged_item_id.get());
        dragged_item_id.set(None);
        drop_target.set(None);
        let Some(id) = id else {
            return;
        };
        let Some(item) = items.get().into_iter().find(|item| item.id == id) else {
            return;
        };
        if !drop_allowed(&item, &target) {
            return;
        }
        if target == "pinned" {
            if !item.pinned {
                patch_item(
                    item,
                    api::ItemChangesOwned {
                        pinned: Some(true),
                        ..Default::default()
                    },
                );
            }
            return;
        }
        if target == "tasks" {
            if item.scheduled && (item.pinned || item.folder_id.is_some()) {
                patch_item(
                    item,
                    api::ItemChangesOwned {
                        pinned: Some(false),
                        folder_id: Some(None),
                        ..Default::default()
                    },
                );
            }
            return;
        }
        if target == "recent" {
            if item.pinned || item.folder_id.is_some() {
                patch_item(
                    item,
                    api::ItemChangesOwned {
                        pinned: Some(false),
                        folder_id: Some(None),
                        ..Default::default()
                    },
                );
            }
            return;
        }
        if target == "shared" {
            if item.shared_with_me && (item.pinned || item.folder_id.is_some()) {
                patch_item(
                    item,
                    api::ItemChangesOwned {
                        pinned: Some(false),
                        folder_id: Some(None),
                        ..Default::default()
                    },
                );
            }
            return;
        }
        if let Some(folder) = folders.get().into_iter().find(|folder| folder.id == target) {
            if item.folder_id.as_ref() != Some(&folder.id) || item.pinned {
                move_to_folder(item, folder);
            }
        }
    };

    let open_menu = move |target: MenuTarget, event: web_sys::MouseEvent| {
        event.stop_propagation();
        if menu.get().is_some_and(|state| state.target == target) {
            menu.set(None);
            return;
        }
        let (right, top, bottom) = menu_anchor(&event);
        menu.set(Some(MenuState {
            target,
            right,
            top,
            bottom,
        }));
    };

    let row = move |item: ChatSummary| -> AnyView {
        let id = item.id.clone();
        let active_id_kind = item.kind.clone();
        let active_item_id = item.id.clone();
        let active_chat_id = item.chat_id.clone();
        let active = Signal::derive(move || {
            if active_id_kind == "chat" {
                match (&active_chat_id, active_id.get()) {
                    (Some(chat_id), Some(open)) => chat_id == &open,
                    _ => false,
                }
            } else {
                object_id.get().as_deref() == Some(active_item_id.as_str())
            }
        });
        let menu_open = menu
            .get()
            .is_some_and(|state| state.target == MenuTarget::Item(id.clone()));
        let is_dragging = dragged_item_id.get().as_deref() == Some(id.as_str());
        let for_open = item.clone();
        let for_menu = item.clone();
        let for_drag = item.clone();
        view! {
            <ChatRow
                chat=item
                active=active
                menu_open=menu_open
                dragging=is_dragging
                on_open=Callback::new(move |_| open_item(for_open.clone()))
                on_menu=Callback::new(move |event| {
                    open_menu(MenuTarget::Item(for_menu.id.clone()), event)
                })
                on_drag_start=Callback::new(move |event| start_item_drag(event, for_drag.clone()))
                on_drag_end=Callback::new(move |_| end_item_drag())
            />
        }
        .into_any()
    };

    let account_avatar = move || {
        let person = profile.get();
        let initial = account_label(person.as_ref())
            .chars()
            .next()
            .unwrap_or(' ')
            .to_string();
        match person.and_then(|profile| profile.avatar_url) {
            Some(url) => view! { <img src=url alt="" /> }.into_any(),
            None => view! { {initial} }.into_any(),
        }
    };

    view! {
        <IcarusDefs />
        {move || {
            profile
                .get()
                .and_then(|profile| profile.impersonating)
                .map(|impersonating| {
                    view! {
                        <ImpersonationBanner
                            impersonating=impersonating
                            on_stop=Callback::new(move |_| leave_impersonation())
                        />
                    }
                })
        }}
        {move || {
            match profile.get() {
                Some(profile) if profile.role == "guest" => {
                    view! { <GuestScreen with_banner=profile.impersonating.is_some() /> }.into_any()
                }
                _ => {
                    view! {
                        <div
                            class=move || {
                                let mut class = String::from("app");
                                if collapsed.get() {
                                    class.push_str(" nav-collapsed");
                                }
                                if drawer.get() {
                                    class.push_str(" drawer-open");
                                }
                                if profile.get().map(|profile| profile.impersonating.is_some()).unwrap_or(false)
                                {
                                    class.push_str(" with-banner");
                                }
                                class
                            }
                            id="app"
                        >
                            {move || {
                                drawer
                                    .get()
                                    .then(|| {
                                        view! {
                                            <div class="scrim" on:click=move |_| drawer.set(false)></div>
                                        }
                                    })
                            }}
                            <aside class="sidebar" id="sidebar" aria-label=move || tr("Sidebar")>
                                <div class="sidebar-head">
                                    <button
                                        class="brand"
                                        type="button"
                                        id="brandBtn"
                                        aria-label=move || tr("Icarus — new chat")
                                        on:click=move |_| {
                                            if in_chats.get() { new_chat() } else { back_to_chats() }
                                        }
                                    >
                                        <IcarusMark />
                                        <span class="brand-name">"Icarus"</span>
                                    </button>
                                    <button
                                        class="icon-btn"
                                        type="button"
                                        id="collapseBtn"
                                        aria-label=move || tr("Collapse sidebar")
                                        on:click=move |_| {
                                            if mobile.get() { drawer.set(false) } else { collapsed.set(true) }
                                        }
                                    >
                                        <ChevronLeftIcon />
                                    </button>
                                </div>

                                <div class="new-chat-wrap" hidden=move || !in_chats.get()>
                                    <button
                                        class="new-chat"
                                        type="button"
                                        id="newChatBtn"
                                        on:click=move |_| new_chat()
                                    >
                                        <PlusIcon />
                                        {move || tr("New chat")}
                                    </button>
                                    <button
                                        class="new-chat-more"
                                        type="button"
                                        aria-label=move || tr("New chat options")
                                        aria-haspopup="menu"
                                        aria-expanded=move || new_chat_menu.get().to_string()
                                        on:click=move |_| new_chat_menu.update(|open| *open = !*open)
                                    >
                                        <ChevronDownIcon />
                                    </button>
                                    {move || {
                                        new_chat_menu
                                            .get()
                                            .then(|| {
                                                view! {
                                                    <button
                                                        class="new-chat-option"
                                                        type="button"
                                                        role="menuitem"
                                                        on:click=move |_| new_private_chat()
                                                    >
                                                        <span class="new-chat-option-ic" aria-hidden="true">
                                                            <LockIcon />
                                                        </span>
                                                        <span class="new-chat-option-text">
                                                            <span class="new-chat-option-title">
                                                                {move || tr("Private chat")}
                                                            </span>
                                                            <span class="new-chat-option-note">
                                                                {move || tr("Files and memory stay read-only")}
                                                            </span>
                                                        </span>
                                                    </button>
                                                }
                                            })
                                    }}
                                </div>

                                <button
                                    class="new-chat admin-back"
                                    type="button"
                                    hidden=move || in_chats.get()
                                    on:click=move |_| back_to_chats()
                                >
                                    <ArrowLeftIcon />
                                    <span>{move || tr("Back to chats")}</span>
                                </button>

                                {move || {
                                    is_admin
                                        .get()
                                        .then(|| {
                                            view! {
                                                <AdminNav
                                                    admin=admin
                                                    role=profile.get().map(|profile| profile.role).unwrap_or_else(|| "guest".to_owned())
                                                    on_navigate=Callback::new(move |_| drawer.set(false))
                                                />
                                            }
                                        })
                                }}

                                <nav
                                    class="chat-nav admin-nav"
                                    id="settingsNav"
                                    aria-label=move || tr("Settings")
                                    hidden=move || !is_settings.get()
                                >
                                    {move || {
                                        let admin = profile
                                            .get()
                                            .is_some_and(|profile| profile.role == "admin");
                                        settings_sections(admin)
                                            .into_iter()
                                            .map(|(key, label, soon)| {
                                                view! {
                                                    <button
                                                        class=move || {
                                                            if settings_section.get() == key {
                                                                "admin-row active"
                                                            } else {
                                                                "admin-row"
                                                            }
                                                        }
                                                        type="button"
                                                        aria-current=move || {
                                                            (settings_section.get() == key).then_some("true")
                                                        }
                                                        on:click=move |_| {
                                                            navigate(route::settings_path(key));
                                                            if mobile.get() {
                                                                drawer.set(false);
                                                            }
                                                        }
                                                    >
                                                        <RowText name=Signal::derive(label)/>
                                                        {soon
                                                            .then(|| {
                                                                view! {
                                                                    <span class="menu-soon">{move || tr("soon")}</span>
                                                                }
                                                            })}
                                                    </button>
                                                }
                                            })
                                            .collect_view()
                                    }}
                                </nav>

                                <nav
                                    class="chat-nav admin-nav"
                                    id="providersNav"
                                    aria-label=move || tr("AI capabilities")
                                    hidden=move || !capabilities_open.get()
                                >
                                    {move || {
                                        is_administrator
                                            .get()
                                            .then(|| {
                                                view! {
                                                    <div class="chat-group-label">{move || tr("General")}</div>
                                                    <button
                                                        class=move || {
                                                            if is_providers.get() { "admin-row active" } else { "admin-row" }
                                                        }
                                                        type="button"
                                                        on:click=move |_| {
                                                            navigate(PROVIDERS_PATH);
                                                            if mobile.get() {
                                                                drawer.set(false);
                                                            }
                                                        }
                                                    >
                                                        <RowText name=tr_signal("Providers")/>
                                                    </button>
                                                    <button
                                                        class=move || {
                                                            if is_plugins.get() { "admin-row active" } else { "admin-row" }
                                                        }
                                                        type="button"
                                                        on:click=move |_| {
                                                            navigate(PLUGINS_PATH);
                                                            if mobile.get() {
                                                                drawer.set(false);
                                                            }
                                                        }
                                                    >
                                                        <RowText name=tr_signal("Plugins")/>
                                                    </button>
                                                }
                                            })
                                    }}
                                    {move || {
                                        let pages: Vec<PluginPageLink> = plugin_pages
                                            .get()
                                            .into_iter()
                                            .filter(|page| {
                                                icarus_panel_plugins::page(&page.plugin, &page.id)
                                                    .is_some()
                                            })
                                            .collect();
                                        (!pages.is_empty())
                                            .then(|| {
                                                view! {
                                                    <div class="chat-group-label">{move || tr("Plugins")}</div>
                                                    {pages
                                                        .into_iter()
                                                        .map(|page| {
                                                            let active = plugin_page
                                                                .get()
                                                                .map(|(current_plugin, current_page)| {
                                                                    current_plugin == page.plugin
                                                                        && current_page == page.id
                                                                })
                                                                .unwrap_or(false);
                                                            let to = plugin_page_path(&page.plugin, &page.id);
                                                            let title = icarus_panel_plugins::page(&page.plugin, &page.id)
                                                                .map(|page| page.title.to_owned())
                                                                .unwrap_or_else(|| page.id.clone());
                                                            view! {
                                                                <button
                                                                    class=if active { "admin-row active" } else { "admin-row" }
                                                                    type="button"
                                                                    on:click=move |_| {
                                                                        navigate(&to);
                                                                        if mobile.get() {
                                                                            drawer.set(false);
                                                                        }
                                                                    }
                                                                >
                                                                    <RowText name=Signal::derive(move || tr(&title))/>
                                                                </button>
                                                            }
                                                        })
                                                        .collect_view()}
                                                }
                                            })
                                    }}
                                    {move || {
                                        (profile.get().map(|profile| profile.role == "admin")
                                            .unwrap_or(false))
                                            .then(|| {
                                                view! {
                                                    <div class="chat-group-label">{move || tr("Maintenance")}</div>
                                                    <button
                                                        class=move || {
                                                            if is_maintenance.get() { "admin-row active" } else { "admin-row" }
                                                        }
                                                        type="button"
                                                        on:click=move |_| {
                                                            navigate(MAINTENANCE_PATH);
                                                            if mobile.get() {
                                                                drawer.set(false);
                                                            }
                                                        }
                                                    >
                                                        <RowText name=tr_signal("Background jobs")/>
                                                    </button>
                                                }
                                            })
                                    }}
                                </nav>

                                <div class="admin-search" hidden=move || !(is_chat.get() || is_object.get())>
                                    <span class="admin-search-icon" aria-hidden="true">
                                        <SearchIcon />
                                    </span>
                                    <input
                                        node_ref=search_input
                                        type="search"
                                        prop:value=move || chat_query.get()
                                        placeholder=move || tr("Search chats")
                                        aria-label=move || tr("Search chats")
                                        autocomplete="off"
                                        spellcheck="false"
                                        on:input=move |event| chat_query.set(event_target_value(&event))
                                        on:keydown=move |event: web_sys::KeyboardEvent| {
                                            if event.key() == "Escape" && !chat_query.get_untracked().is_empty() {
                                                event.stop_propagation();
                                                chat_query.set(String::new());
                                            }
                                        }
                                    />
                                    {move || (!chat_query.get().is_empty()).then(|| view! {
                                        <button
                                            class="admin-search-clear"
                                            type="button"
                                            aria-label=move || tr("Clear search")
                                            on:click=move |_| {
                                                chat_query.set(String::new());
                                                if let Some(input) = search_input.get() {
                                                    let _ = input.focus();
                                                }
                                            }
                                        >
                                            <XIcon />
                                        </button>
                                    })}
                                </div>

                                <nav
                                    class="chat-nav"
                                    id="chatNav"
                                    aria-label=move || tr("Chat history")
                                    hidden=move || !(is_chat.get() || is_object.get())
                                    on:scroll=move |event: web_sys::Event| {
                                        let Some(target) = event
                                            .current_target()
                                            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                                        else {
                                            return;
                                        };
                                        let remaining = target.scroll_height()
                                            - target.scroll_top()
                                            - target.client_height();
                                        if remaining > 160 {
                                            return;
                                        }
                                        if searching.get_untracked() {
                                            load_more_search();
                                        } else {
                                            load_more_items();
                                        }
                                    }
                                >
                                    {move || {
                                        if searching.get() {
                                            return None;
                                        }
                                        let _ = menu.get();
                                        let _ = dragged_item_id.get();
                                        let show_pinned = !pinned_items.get().is_empty()
                                            || pinned_count.get() > 0
                                            || dragged_item_id.get().is_some();
                                        show_pinned
                                            .then(|| {
                                                let active = drop_target.get().as_deref() == Some("pinned");
                                                let pinned = pinned_items.get();
                                                let unloaded = pinned.is_empty()
                                                    && pinned_count.get() > 0
                                                    && next_cursor.get().is_some();
                                                view! {
                                                    <section
                                                        class=if active { "chat-section drop-active" } else { "chat-section" }
                                                        on:dragover=move |event: web_sys::DragEvent| {
                                                            allow_item_drop(event, "pinned".to_owned())
                                                        }
                                                        on:dragleave=move |event: web_sys::DragEvent| {
                                                            if !js::related_target_inside(&event) {
                                                                leave_item_drop("pinned".to_owned())
                                                            }
                                                        }
                                                        on:drop=move |event: web_sys::DragEvent| {
                                                            drop_item(event, "pinned".to_owned())
                                                        }
                                                    >
                                                        <SectionHeader
                                                            label=tr("Pinned")
                                                            collapsed=pinned_collapsed.get()
                                                            on_toggle=Callback::new(move |_| {
                                                                pinned_collapsed.update(|value| *value = !*value)
                                                            })
                                                            drop_active=active
                                                        />
                                                        {(!pinned_collapsed.get())
                                                            .then(|| {
                                                                if unloaded {
                                                                    view! {
                                                                        <div class="folder-empty">
                                                                            {move || tr("Loading…")}
                                                                        </div>
                                                                    }
                                                                        .into_any()
                                                                } else {
                                                                    pinned
                                                                        .into_iter()
                                                                        .map(row)
                                                                        .collect_view()
                                                                        .into_any()
                                                                }
                                                            })}
                                                    </section>
                                                }
                                            })
                                    }}
                                    {move || {
                                        if searching.get() {
                                            return None;
                                        }
                                        let _ = menu.get();
                                        let _ = dragged_item_id.get();
                                        let _ = folders.get();
                                        let _ = items.get();
                                        Some(sorted_folders
                                            .get()
                                            .into_iter()
                                            .map(|folder| {
                                                let folder_items: Vec<ChatSummary> = items
                                                    .get()
                                                    .into_iter()
                                                    .filter(|item| {
                                                        !item.pinned
                                                            && !item.archived
                                                            && item.folder_id.as_ref() == Some(&folder.id)
                                                    })
                                                    .collect();
                                                let is_collapsed = folder.collapsed;
                                                let active = drop_target.get().as_deref() == Some(folder.id.as_str());
                                                let folder_menu_open = menu
                                                    .get()
                                                    .is_some_and(|state| {
                                                        state.target == MenuTarget::Folder(folder.id.clone())
                                                    });
                                                let folder_for_drop = folder.id.clone();
                                                let folder_for_drag = folder.id.clone();
                                                let folder_for_leave = folder.id.clone();
                                                let folder_for_collapse = folder.clone();
                                                let folder_for_menu = folder.id.clone();
                                                view! {
                                                    <section
                                                        class=if active { "chat-section drop-active" } else { "chat-section" }
                                                        on:dragover=move |event: web_sys::DragEvent| {
                                                            allow_item_drop(event, folder_for_drag.clone())
                                                        }
                                                        on:dragleave=move |event: web_sys::DragEvent| {
                                                            if !js::related_target_inside(&event) {
                                                                leave_item_drop(folder_for_leave.clone())
                                                            }
                                                        }
                                                        on:drop=move |event: web_sys::DragEvent| {
                                                            drop_item(event, folder_for_drop.clone())
                                                        }
                                                    >
                                                        <SectionHeader
                                                            label=folder.name.clone()
                                                            collapsed=is_collapsed
                                                            on_toggle=Callback::new(move |_| {
                                                                toggle_folder(folder_for_collapse.clone())
                                                            })
                                                            on_menu=Callback::new(move |event| {
                                                                open_menu(
                                                                    MenuTarget::Folder(folder_for_menu.clone()),
                                                                    event,
                                                                )
                                                            })
                                                            menu_open=folder_menu_open
                                                            drop_active=active
                                                        />
                                                        {(!is_collapsed)
                                                            .then(|| {
                                                                let loaded = folder_items.len();
                                                                let total = folder.item_count.max(0) as usize;
                                                                let more = total > loaded
                                                                    && next_cursor.get().is_some();
                                                                if loaded == 0 {
                                                                    if more {
                                                                        view! {
                                                                            <div class="folder-empty">
                                                                                {move || tr("Loading…")}
                                                                            </div>
                                                                        }
                                                                            .into_any()
                                                                    } else {
                                                                        view! {
                                                                            <div class="folder-empty">
                                                                                {move || tr("The folder is empty")}
                                                                            </div>
                                                                        }
                                                                            .into_any()
                                                                    }
                                                                } else {
                                                                    folder_items
                                                                        .into_iter()
                                                                        .map(row)
                                                                        .collect_view()
                                                                        .into_any()
                                                                }
                                                            })}
                                                    </section>
                                                }
                                            })
                                            .collect_view()
                                            .into_any())
                                    }}
                                    {move || {
                                        if searching.get() {
                                            return None;
                                        }
                                        let _ = menu.get();
                                        let _ = dragged_item_id.get();
                                        let tasks = task_items.get();
                                        let dragging_task = dragged_item_id
                                            .get()
                                            .and_then(|id| {
                                                items
                                                    .get()
                                                    .into_iter()
                                                    .find(|item| item.id == id)
                                            })
                                            .is_some_and(|item| item.scheduled && !item.shared_with_me);
                                        if tasks.is_empty() && !dragging_task {
                                            return None;
                                        }
                                        let active = drop_target.get().as_deref() == Some("tasks");
                                        Some(view! {
                                            <section
                                                class=if active { "chat-section drop-active" } else { "chat-section" }
                                                on:dragover=move |event: web_sys::DragEvent| {
                                                    allow_item_drop(event, "tasks".to_owned())
                                                }
                                                on:dragleave=move |event: web_sys::DragEvent| {
                                                    if !js::related_target_inside(&event) {
                                                        leave_item_drop("tasks".to_owned())
                                                    }
                                                }
                                                on:drop=move |event: web_sys::DragEvent| {
                                                    drop_item(event, "tasks".to_owned())
                                                }
                                            >
                                                <SectionHeader
                                                    label=tr("Tasks")
                                                    collapsed=tasks_collapsed.get()
                                                    on_toggle=Callback::new(move |_| {
                                                        tasks_collapsed.update(|value| *value = !*value)
                                                    })
                                                    drop_active=active
                                                />
                                                {(!tasks_collapsed.get())
                                                    .then(|| tasks.into_iter().map(row).collect_view())}
                                            </section>
                                        })
                                    }}
                                    {move || {
                                        if searching.get() {
                                            return None;
                                        }
                                        let _ = menu.get();
                                        let _ = dragged_item_id.get();
                                        let shared = shared_items.get();
                                        let dragging_shared = dragged_item_id
                                            .get()
                                            .and_then(|id| {
                                                items
                                                    .get()
                                                    .into_iter()
                                                    .find(|item| item.id == id)
                                            })
                                            .is_some_and(|item| item.shared_with_me);
                                        if shared.is_empty() && !dragging_shared {
                                            return None;
                                        }
                                        let active = drop_target.get().as_deref() == Some("shared");
                                        let collapsed = shared_collapsed.get();
                                        Some(view! {
                                            <section
                                                class=if active { "chat-section drop-active" } else { "chat-section" }
                                                on:dragover=move |event: web_sys::DragEvent| {
                                                    allow_item_drop(event, "shared".to_owned())
                                                }
                                                on:dragleave=move |event: web_sys::DragEvent| {
                                                    if !js::related_target_inside(&event) {
                                                        leave_item_drop("shared".to_owned())
                                                    }
                                                }
                                                on:drop=move |event: web_sys::DragEvent| {
                                                    drop_item(event, "shared".to_owned())
                                                }
                                            >
                                                <SectionHeader
                                                    label=tr("Shared With Me")
                                                    collapsed=collapsed
                                                    on_toggle=Callback::new(move |_| {
                                                        shared_collapsed.update(|value| *value = !*value)
                                                    })
                                                    drop_active=active
                                                />
                                                {(!collapsed)
                                                    .then(|| {
                                                        if shared.is_empty() {
                                                            view! {
                                                                <div class="folder-empty">
                                                                    {move || tr("The folder is empty")}
                                                                </div>
                                                            }
                                                                .into_any()
                                                        } else {
                                                            shared
                                                                .into_iter()
                                                                .map(row)
                                                                .collect_view()
                                                                .into_any()
                                                        }
                                                    })}
                                            </section>
                                        })
                                    }}
                                    {move || {
                                        if searching.get() {
                                            return None;
                                        }
                                        let _ = menu.get();
                                        let _ = dragged_item_id.get();
                                        let show_recent = !recent_items.get().is_empty()
                                            || dragged_item_id.get().is_some();
                                        show_recent
                                            .then(|| {
                                                let active = drop_target.get().as_deref() == Some("recent");
                                                view! {
                                                    <section
                                                        class=if active { "chat-section drop-active" } else { "chat-section" }
                                                        on:dragover=move |event: web_sys::DragEvent| {
                                                            allow_item_drop(event, "recent".to_owned())
                                                        }
                                                        on:dragleave=move |event: web_sys::DragEvent| {
                                                            if !js::related_target_inside(&event) {
                                                                leave_item_drop("recent".to_owned())
                                                            }
                                                        }
                                                        on:drop=move |event: web_sys::DragEvent| {
                                                            drop_item(event, "recent".to_owned())
                                                        }
                                                    >
                                                        <div
                                                            class=if active {
                                                                "chat-group-label drop-target"
                                                            } else {
                                                                "chat-group-label"
                                                            }
                                                        >
                                                            {move || tr("Recent")}
                                                        </div>
                                                        {recent_items
                                                            .get()
                                                            .into_iter()
                                                            .map(row)
                                                            .collect_view()}
                                                    </section>
                                                }
                                            })
                                    }}
                                    {move || {
                                        if searching.get() {
                                            return None;
                                        }
                                        let archived = archived_items.get();
                                        let total = archived_count.get().max(archived.len());
                                        if total == 0 {
                                            return None;
                                        }
                                        let _ = menu.get();
                                        let collapsed = archived_collapsed.get();
                                        let label = format!("{} ({})", tr("Archive"), total);
                                        let unloaded = archived.is_empty()
                                            && total > 0
                                            && next_cursor.get().is_some();
                                        Some(view! {
                                            <section class="chat-section">
                                                <SectionHeader
                                                    label=label
                                                    collapsed=collapsed
                                                    on_toggle=Callback::new(move |_| {
                                                        archived_collapsed.update(|value| *value = !*value)
                                                    })
                                                />
                                                {(!collapsed)
                                                    .then(|| {
                                                        if unloaded {
                                                            view! {
                                                                <div class="folder-empty">
                                                                    {move || tr("Loading…")}
                                                                </div>
                                                            }
                                                                .into_any()
                                                        } else {
                                                            archived.into_iter().map(row).collect_view().into_any()
                                                        }
                                                    })}
                                            </section>
                                        })
                                    }}
                                    {move || {
                                        if !searching.get() {
                                            return None;
                                        }
                                        let _ = menu.get();
                                        Some(view! {
                                            <div class="chat-group-label">{move || tr("Search results")}</div>
                                            {move || match (search_results.get(), search_loading.get()) {
                                                (Some(results), _) if results.is_empty() => {
                                                    Some(view! {
                                                        <div class="folder-empty">{move || tr("Nothing found")}</div>
                                                    }.into_any())
                                                }
                                                (Some(results), _) => {
                                                    Some(results.into_iter().map(row).collect_view().into_any())
                                                }
                                                (None, true) => {
                                                    Some(view! {
                                                        <div class="chat-loading" role="status">
                                                            {move || tr("Searching…")}
                                                        </div>
                                                    }.into_any())
                                                }
                                                (None, false) => None,
                                            }}
                                        })
                                    }}
                                    {move || {
                                        let loading = if searching.get() {
                                            search_loading_more.get()
                                        } else {
                                            loading_more.get()
                                        };
                                        loading.then(|| {
                                            view! {
                                                <div class="chat-loading" role="status">
                                                    {move || tr("Loading…")}
                                                </div>
                                            }
                                        })
                                    }}
                                </nav>

                                <div class="sidebar-foot">
                                    <button
                                        class="account"
                                        type="button"
                                        id="profileBtn"
                                        aria-haspopup="menu"
                                        aria-expanded=move || profile_menu.get().to_string()
                                        aria-controls="profileMenu"
                                        on:click=move |event: web_sys::MouseEvent| {
                                            event.stop_propagation();
                                            profile_menu.update(|open| *open = !*open);
                                        }
                                    >
                                        <span class="avatar" aria-hidden="true">
                                            {move || account_avatar()}
                                        </span>
                                        <span class="account-text">
                                            <span class="account-name">
                                                {move || account_label(profile.get().as_ref())}
                                            </span>
                                        </span>
                                        <ChevronUpIcon />
                                    </button>

                                    {move || {
                                        profile_menu
                                            .get()
                                            .then(|| {
                                                view! {
                                                    <div
                                                        class="profile-menu"
                                                        id="profileMenu"
                                                        role="menu"
                                                        aria-label=move || tr("Profile menu")
                                                    >
                                                        <div class="menu-head">
                                                            <span class="avatar" aria-hidden="true">
                                                                {move || account_avatar()}
                                                            </span>
                                                            <span class="menu-identity">
                                                                <span class="account-name">
                                                                    {move || account_label(profile.get().as_ref())}
                                                                </span>
                                                            </span>
                                                        </div>
                                                        <div class="menu-sep" role="separator"></div>
                                                        {move || {
                                                            (signed_in.get()
                                                                && capabilities_target.get().is_some())
                                                                .then(|| {
                                                                    view! {
                                                                        <button
                                                                            class="menu-item"
                                                                            type="button"
                                                                            role="menuitem"
                                                                            on:click=move |_| enter_capabilities()
                                                                        >
                                                                            {move || tr("AI capabilities")}
                                                                        </button>
                                                                    }
                                                                })
                                                        }}
                                                        <button
                                                            class="menu-item"
                                                            type="button"
                                                            role="menuitem"
                                                            on:click=move |_| enter_admin()
                                                        >
                                                            {move || tr("Users and groups")}
                                                        </button>
                                                        <button
                                                            class="menu-item"
                                                            type="button"
                                                            role="menuitem"
                                                            on:click=move |_| enter_settings()
                                                        >
                                                            {move || tr("Settings")}
                                                        </button>
                                                        <div class="menu-sep" role="separator"></div>
                                                        <button
                                                            class="menu-item menu-theme"
                                                            type="button"
                                                            role="menuitemcheckbox"
                                                            aria-checked=move || dark.get().to_string()
                                                            on:click=move |_| {
                                                                dark.update(|value| {
                                                                    *value = !*value;
                                                                    crate::theme::set_dark(*value);
                                                                });
                                                            }
                                                        >
                                                            <span class="menu-label">
                                                                {move || tr("Dark theme")}
                                                            </span>
                                                            <span class="switch" aria-hidden="true"></span>
                                                        </button>
                                                    </div>
                                                }
                                            })
                                    }}
                                </div>
                            </aside>
                            <PanelResizer
                                apply_to="app"
                                measure="sidebar"
                                property="--sidebar-w"
                                side=PanelSide::Left
                                storage_key="sidebar"
                                min=200.0
                                default_width=288.0
                                label=Signal::derive(move || tr("Resize sidebar"))
                                class="is-sidebar"
                            />

                            <main class="main" id="main">
                                <button
                                    class="menu-btn"
                                    type="button"
                                    id="menuBtn"
                                    aria-label=move || tr("Open the chat list")
                                    aria-controls="sidebar"
                                    aria-expanded=move || {
                                        if mobile.get() {
                                            drawer.get().to_string()
                                        } else {
                                            (!collapsed.get()).to_string()
                                        }
                                    }
                                    on:click=move |_| {
                                        if mobile.get() {
                                            drawer.update(|open| *open = !*open);
                                        } else {
                                            collapsed.set(false);
                                        }
                                    }
                                >
                                    <MenuIcon />
                                </button>

                                {move || {
                                    is_admin
                                        .get()
                                        .then(|| {
                                            view! {
                                                <AdminDetail
                                                    admin=admin
                                                    role=profile
                                                        .get()
                                                        .map(|profile| profile.role)
                                                        .unwrap_or_else(|| "guest".to_owned())
                                                />
                                            }
                                        })
                                }}

                                {move || {
                                    (is_providers.get() && is_administrator.get())
                                        .then(|| {
                                            view! {
                                                <div class="admin" id="providersView">
                                                    <div class="admin-inner">
                                                        <Providers />
                                                    </div>
                                                </div>
                                            }
                                        })
                                }}

                                {move || {
                                    (is_plugins.get() && is_administrator.get())
                                        .then(|| {
                                            view! {
                                                <div class="admin" id="pluginsView">
                                                    <div class="admin-inner">
                                                        <PluginsScreen on_change=Callback::new(move |()| {
                                                            plugins_version.update(|value| *value += 1)
                                                        }) />
                                                    </div>
                                                </div>
                                            }
                                        })
                                }}

                                {move || {
                                    (is_maintenance.get() && is_administrator.get())
                                        .then(|| {
                                            view! {
                                                <div class="admin" id="maintenanceView">
                                                    <div class="admin-inner">
                                                        <Maintenance />
                                                    </div>
                                                </div>
                                            }
                                        })
                                }}

                                {move || {
                                    let role = profile
                                        .get()
                                        .map(|profile| profile.role)
                                        .unwrap_or_default();
                                    plugin_page
                                        .get()
                                        .and_then(|(plugin, page)| {
                                            let page = icarus_panel_plugins::page(&plugin, &page)?;
                                            role_allows(&role, page.min_access)
                                                .then(|| (page.view)())
                                        })
                                        .map(|view| {
                                            view! {
                                                <div class="admin" id="pluginPageView">
                                                    <div class="admin-inner">{view}</div>
                                                </div>
                                            }
                                        })
                                }}

                                {move || {
                                    is_object
                                        .get()
                                        .then(|| {
                                            view! {
                                                <ObjectView item_id=Signal::derive(move || object_id.get())/>
                                            }
                                        })
                                }}

                                <div
                                    class="admin"
                                    id="settingsView"
                                    hidden=move || !is_settings.get()
                                >
                                    <div class="admin-inner">
                                        {move || {
                                            let section = settings_section.get();
                                            view! {
                                                <Settings
                                                    profile=Signal::derive(move || profile.get())
                                                    section=section
                                                    on_avatar_change=avatar_change
                                                    on_avatar_clear=avatar_clear
                                                    on_profile_change=profile_change
                                                    on_timezone_change=timezone
                                                />
                                            }
                                        }}
                                    </div>
                                </div>

                                <div
                                    class="workspace"
                                    id="workspace"
                                    hidden=move || !is_chat.get()
                                >
                                    <Conversation
                                        chat_id=Signal::derive(move || active_id.get())
                                        private_new=Signal::derive(move || new_private.get())
                                        visible=Signal::derive(move || is_chat.get())
                                        wake=Signal::from(chat_wake)
                                        on_changed=Callback::new(move |_| {
                                            files_refresh.update(|value| *value += 1);
                                        })
                                        on_created=Callback::new(move |id: String| {
                                            navigate(&route::chat_path(&id))
                                        })
                                    />
                                    <BrowserLive
                                        chat=Signal::derive(move || active_id.get().unwrap_or_default())
                                        visible=Signal::derive(move || is_chat.get())
                                    />
                                    <WorkspaceFiles
                                        open=files_open
                                        refresh=Signal::derive(move || files_refresh.get())
                                        visible=Signal::derive(move || is_chat.get())
                                    />
                                </div>
                            </main>
                        </div>
                    }
                        .into_any()
                }
            }
        }}
        {move || {
            new_chat_menu
                .get()
                .then(|| {
                    view! {
                        <div
                            class="chat-menu-scrim"
                            on:click=move |_| new_chat_menu.set(false)
                        ></div>
                    }
                })
        }}
        {move || {
            let state = menu.get()?;
            match state.target.clone() {
                MenuTarget::Item(id) => {
                    let item = find_menu_item(
                        &items.get(),
                        search_results.get().as_deref(),
                        &id,
                    )?;
                    let item_for_pin = item.clone();
                    let item_for_rename = item.clone();
                    let item_for_move = item.clone();
                    let item_for_create = item.clone();
                    let item_for_remove = item.clone();
                    let item_for_archive = item.clone();
                    Some(view! {
                        <div class="chat-menu-scrim" on:click=move |_| menu.set(None)></div>
                        <ChatMenu
                            chat=item
                            folders=sorted_folders.get()
                            right=state.right
                            top=state.top
                            bottom=state.bottom
                            above=state.bottom < state.top
                            on_pin=Callback::new(move |_| toggle_pin(item_for_pin.clone()))
                            on_rename=Callback::new(move |title| rename_item(item_for_rename.clone(), title))
                            on_move=Callback::new(move |folder| move_to_folder(item_for_move.clone(), folder))
                            on_create_folder=Callback::new(move |name| {
                                create_item_folder(item_for_create.clone(), name)
                            })
                            on_remove_from_folder=Callback::new(move |_| remove_from_folder(item_for_remove.clone()))
                            on_archive=Callback::new(move |_| toggle_archive(item_for_archive.clone()))
                        />
                    }
                        .into_any())
                }
                MenuTarget::Folder(id) => {
                    let folder = folders.get().into_iter().find(|folder| folder.id == id)?;
                    let folder_for_rename = folder.clone();
                    let folder_for_delete = folder.clone();
                    Some(view! {
                        <div class="chat-menu-scrim" on:click=move |_| menu.set(None)></div>
                        <FolderMenu
                            folder=folder
                            right=state.right
                            top=state.top
                            bottom=state.bottom
                            above=state.bottom < state.top
                            on_rename=Callback::new(move |name| {
                                rename_folder(folder_for_rename.clone(), name)
                            })
                            on_delete=Callback::new(move |_| delete_folder(folder_for_delete.clone()))
                        />
                    }
                        .into_any())
                }
            }
        }}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(plugin: &str, id: &str) -> PluginPageLink {
        PluginPageLink {
            plugin: plugin.to_owned(),
            id: id.to_owned(),
            min_access: "user".to_owned(),
        }
    }

    fn person(login: &str, display_name: &str) -> Profile {
        Profile {
            id: "person".to_owned(),
            login: login.to_owned(),
            display_name: display_name.to_owned(),
            role: "user".to_owned(),
            telegram: None,
            bot_language: "en".to_owned(),
            ui_language: "en".to_owned(),
            timezone: "UTC".to_owned(),
            timezone_set: false,
            avatar_url: None,
            impersonating: None,
        }
    }

    #[test]
    fn account_label_prefers_the_username_and_falls_back_gracefully() {
        assert_eq!(
            account_label(Some(&person("alice", "Alice Smith"))),
            "alice"
        );
        assert_eq!(
            account_label(Some(&person("", "Alice Smith"))),
            "Alice Smith"
        );
        assert_eq!(account_label(Some(&person(" ", " "))), "You");
        assert_eq!(account_label(None), "You");
    }

    #[test]
    fn capabilities_open_providers_for_admin_and_the_first_page_for_a_user() {
        let pages = vec![page("personas", "personas"), page("skills", "skills")];
        assert_eq!(
            capabilities_path("admin", &pages).as_deref(),
            Some(PROVIDERS_PATH)
        );
        assert_eq!(
            capabilities_path("user", &pages).as_deref(),
            Some("/plugins/personas/personas")
        );
    }

    #[test]
    fn unknown_plugin_pages_mark_an_older_panel_bundle() {
        let known = vec![page("personas", "personas"), page("tailscale", "tailscale")];
        assert_eq!(unknown_page_signature(&known), None);
        let stale = vec![
            page("tailscale", "tailscale"),
            page("future", "future"),
            page("alpha", "first"),
        ];
        assert_eq!(
            unknown_page_signature(&stale).as_deref(),
            Some("alpha/first,future/future")
        );
    }

    #[test]
    fn capabilities_have_no_target_for_a_guest_or_without_pages() {
        assert_eq!(
            capabilities_path("guest", &[page("personas", "personas")]),
            None
        );
        assert_eq!(capabilities_path("user", &[]), None);
        assert_eq!(
            capabilities_path("unknown", &[page("personas", "personas")]),
            None
        );
    }

    fn panel_item(
        pinned: bool,
        scheduled: bool,
        shared_with_me: bool,
        folder: Option<&str>,
        archived: bool,
    ) -> ChatSummary {
        ChatSummary {
            id: "item".to_owned(),
            kind: "artifact.html".to_owned(),
            plugin: Some("artifact".to_owned()),
            chat_id: None,
            icon: None,
            title: "Item".to_owned(),
            unread: false,
            working: false,
            pinned,
            archived,
            scheduled,
            folder_id: folder.map(str::to_owned),
            shared_with_me,
            channel: None,
            private: false,
            updated_at: 0,
        }
    }

    #[test]
    fn scheduled_task_is_only_in_tasks_pin_folder_or_archive() {
        let free = panel_item(false, true, false, None, false);
        assert!(is_task_item(&free));
        assert!(!is_recent_item(&free));
        assert!(!is_shared_item(&free));

        let pinned_task = panel_item(true, true, false, None, false);
        assert!(!is_task_item(&pinned_task));
        assert!(!is_recent_item(&pinned_task));

        let folded = panel_item(false, true, false, Some("folder"), false);
        assert!(!is_task_item(&folded));
        assert!(!is_recent_item(&folded));

        let archived = panel_item(false, true, false, None, true);
        assert!(!is_task_item(&archived));
        assert!(!is_recent_item(&archived));
    }

    #[test]
    fn ordinary_unfiled_item_stays_in_recent_and_shared_stays_shared() {
        let ordinary = panel_item(false, false, false, None, false);
        assert!(!is_task_item(&ordinary));
        assert!(is_recent_item(&ordinary));
        assert!(!is_shared_item(&ordinary));

        let shared = panel_item(false, true, true, None, false);
        assert!(!is_task_item(&shared));
        assert!(!is_recent_item(&shared));
        assert!(is_shared_item(&shared));
    }

    #[test]
    fn drop_targets_accept_only_matching_items() {
        let task = panel_item(false, true, false, None, false);
        let shared_task = panel_item(false, true, true, None, false);
        let ordinary = panel_item(false, false, false, None, false);
        assert!(drop_allowed(&task, "tasks"));
        assert!(!drop_allowed(&ordinary, "tasks"));
        assert!(!drop_allowed(&shared_task, "tasks"));
        assert!(!drop_allowed(&task, "recent"));
        assert!(!drop_allowed(&shared_task, "recent"));
        assert!(drop_allowed(&ordinary, "recent"));
        assert!(drop_allowed(&task, "pinned"));
        assert!(drop_allowed(&task, "folder-id"));
        assert!(drop_allowed(&shared_task, "shared"));
        assert!(!drop_allowed(&ordinary, "shared"));
    }

    fn folder(id: &str, item_count: i64, collapsed: bool) -> ChatFolder {
        ChatFolder {
            id: id.to_owned(),
            name: id.to_owned(),
            collapsed,
            item_count,
        }
    }

    #[test]
    fn old_items_in_open_sections_are_loaded_directly() {
        let mut folded = panel_item(false, false, false, Some("f1"), false);
        folded.id = "folded".to_owned();
        let mut pinned = panel_item(true, false, false, None, false);
        pinned.id = "pinned".to_owned();
        let mut archived = panel_item(false, false, false, None, true);
        archived.id = "archived".to_owned();

        let open = vec![folder("f1", 1, false)];
        let closed = vec![folder("f1", 1, true)];
        assert_eq!(
            pending_sections(&[], &open, 0, 0, false, false),
            vec![(SidebarSection::Folder("f1".to_owned()), 1)]
        );
        assert!(pending_sections(&[], &closed, 0, 0, false, false).is_empty());
        assert!(
            pending_sections(std::slice::from_ref(&folded), &open, 0, 0, false, false).is_empty()
        );
        let pinned_in_folder = panel_item(true, false, false, Some("f1"), false);
        assert!(
            pending_sections(&[pinned_in_folder], &open, 0, 0, false, false)
                .iter()
                .any(|(section, _)| *section == SidebarSection::Folder("f1".to_owned()))
        );

        assert_eq!(
            pending_sections(&[], &[], 1, 0, false, false),
            vec![(SidebarSection::Pinned, 1)]
        );
        assert!(pending_sections(&[], &[], 1, 0, true, false).is_empty());
        assert!(
            pending_sections(std::slice::from_ref(&pinned), &[], 1, 0, false, false).is_empty()
        );

        assert_eq!(
            pending_sections(&[], &[], 0, 1, false, false),
            vec![(SidebarSection::Archived, 1)]
        );
        assert!(pending_sections(&[], &[], 0, 1, false, true).is_empty());
        assert!(
            pending_sections(std::slice::from_ref(&archived), &[], 0, 1, false, false).is_empty()
        );

        assert!(
            pending_sections(&[folded, pinned, archived], &open, 1, 1, false, false).is_empty()
        );
    }

    #[test]
    fn menu_item_resolution_falls_back_to_search_results() {
        let sidebar = vec![panel_item(false, false, false, None, false)];
        let mut found = panel_item(false, false, false, Some("folder"), false);
        found.id = "found-in-search".to_owned();
        let search = vec![found];
        assert!(find_menu_item(&sidebar, Some(&search), "found-in-search").is_some());
        assert!(find_menu_item(&sidebar, None, "found-in-search").is_none());
        assert!(find_menu_item(&sidebar, Some(&search), "item").is_some());
    }

    #[test]
    fn stale_search_responses_are_ignored() {
        assert!(search_request_current(2, 2, "abc", "abc"));
        assert!(!search_request_current(3, 2, "abc", "abc"));
        assert!(!search_request_current(2, 2, "abcd", "abc"));
        assert!(!search_request_current(2, 2, "", "abc"));
    }
}
