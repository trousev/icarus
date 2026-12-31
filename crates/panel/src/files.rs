//! The workspace files panel in a chat: the lazy file tree on top and the file preview below.
//!
//! The only chrome is the open button over the chat and the close button in the panel header.
//! Each row has a hover menu to download, rename or delete it (a folder goes with all its
//! contents). The tree remembers expanded folders and the selected file while the panel is
//! closed; opening it or a finished turn refreshes the loaded folders.

use std::collections::{HashMap, HashSet};

use crate::i18n::{tr, trp};
use icarus_core::{WorkspaceEntry, WorkspaceListing, WorkspacePreview};
use icarus_panel_kit::alive::Alive;
use icarus_panel_kit::chat::Markdown;
use icarus_panel_kit::icons::{
    ChevronRightIcon, DotsIcon, DownloadIcon, FileIcon, FilesIcon, FolderIcon, PencilIcon,
    TrashIcon, XIcon,
};
use icarus_panel_kit::markdown::percent_encode;
use icarus_panel_kit::resize::{PanelResizer, PanelSide};
use leptos::prelude::*;
use wasm_bindgen::{JsCast, JsValue};

use crate::api;

/// One drawn row: a real entry, a folder being loaded, or the "more files" note.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    path: String,
    name: String,
    depth: usize,
    kind: String,
}

/// The entry whose action menu is open.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileTarget {
    path: String,
    name: String,
    dir: bool,
}

/// Coordinates for the fixed action menu: distance from the right edge and the anchor's edges.
fn menu_anchor(event: &web_sys::MouseEvent) -> (f64, f64, f64) {
    match event
        .current_target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
    {
        Some(target) => {
            let rect = target.get_bounding_client_rect();
            let width = crate::js::window()
                .inner_width()
                .ok()
                .and_then(|value| value.as_f64())
                .unwrap_or(0.0);
            let height = crate::js::window()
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

/// The attachment URL for a workspace file.
fn download_url(path: &str) -> String {
    format!(
        "/api/workspace/download?path={}",
        percent_encode(path.as_bytes())
    )
}

/// Map a path inside a renamed entry to its new prefix.
fn replace_prefix(path: &str, old: &str, new: &str) -> Option<String> {
    if path == old {
        return Some(new.to_owned());
    }
    let rest = path.strip_prefix(old)?.strip_prefix('/')?;
    Some(format!("{new}/{rest}"))
}

/// Whether a path is the entry itself or lies inside it.
fn path_under(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Flatten the expanded folders into rows, depth-first in listing order.
fn flatten_rows(
    listings: &HashMap<String, WorkspaceListing>,
    expanded: &HashSet<String>,
    loading: &HashSet<String>,
) -> Vec<Row> {
    fn walk(
        listings: &HashMap<String, WorkspaceListing>,
        expanded: &HashSet<String>,
        loading: &HashSet<String>,
        dir: &str,
        depth: usize,
        rows: &mut Vec<Row>,
    ) {
        let Some(listing) = listings.get(dir) else {
            return;
        };
        for entry in &listing.entries {
            let is_expanded = entry.dir && expanded.contains(&entry.path);
            rows.push(Row {
                path: entry.path.clone(),
                name: entry.name.clone(),
                depth,
                kind: entry.kind.clone(),
            });
            if !is_expanded {
                continue;
            }
            if listings.contains_key(&entry.path) {
                walk(listings, expanded, loading, &entry.path, depth + 1, rows);
            } else if loading.contains(&entry.path) {
                rows.push(Row {
                    path: format!("{}\u{0}loading", entry.path),
                    name: String::new(),
                    depth: depth + 1,
                    kind: "loading".to_owned(),
                });
            }
        }
        if listing.truncated {
            rows.push(Row {
                path: format!("{dir}\u{0}truncated"),
                name: String::new(),
                depth,
                kind: "truncated".to_owned(),
            });
        }
    }

    let mut rows = Vec::new();
    walk(listings, expanded, loading, "", 0, &mut rows);
    rows
}

/// Whether the selected path still exists in the freshly loaded tree.
fn entry_exists(listings: &HashMap<String, WorkspaceListing>, path: &str) -> bool {
    let parent = path
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or("");
    listings
        .get(parent)
        .is_some_and(|listing| listing.entries.iter().any(|entry| entry.path == path))
}

/// Keep folders that were expanded while a refresh was in flight; the refresh result is newer
/// for the paths it loaded, and the rest of the tree stays as the user just made it.
fn merge_listings(
    fresh: HashMap<String, WorkspaceListing>,
    current: &HashMap<String, WorkspaceListing>,
    expanded: &HashSet<String>,
) -> HashMap<String, WorkspaceListing> {
    let mut merged = fresh;
    for (path, listing) in current {
        if expanded.contains(path) && !merged.contains_key(path) {
            merged.insert(path.clone(), listing.clone());
        }
    }
    merged
}

#[component]
pub fn WorkspaceFiles(
    open: RwSignal<bool>,
    /// Changes when a chat turn settles or an item changes: the loaded tree refreshes.
    refresh: Signal<u32>,
    visible: Signal<bool>,
) -> impl IntoView {
    let listings = RwSignal::new(HashMap::<String, WorkspaceListing>::new());
    let expanded = RwSignal::new(HashSet::<String>::new());
    let loading = RwSignal::new(HashSet::<String>::new());
    let selected = RwSignal::new(None::<String>);
    let preview = RwSignal::new(None::<WorkspacePreview>);
    let preview_error = RwSignal::new(None::<String>);
    let preview_loading = RwSignal::new(false);
    let root_error = RwSignal::new(None::<String>);
    let loaded = RwSignal::new(false);
    let loading_root = RwSignal::new(false);
    let refresh_seq = StoredValue::new(0u64);
    let preview_seq = StoredValue::new(0u64);
    let tree_rev = RwSignal::new(0u32);
    let menu = RwSignal::new(None::<(FileTarget, f64, f64, f64)>);
    let menu_error = RwSignal::new(None::<String>);
    let menu_busy = RwSignal::new(false);
    let alive = Alive::new();
    {
        let alive = alive.clone();
        on_cleanup(move || alive.dispose());
    }

    let alive_preview = alive.clone();
    let load_preview = Callback::new(move |(path, force): (String, bool)| {
        if !force
            && selected.get_untracked().as_deref() == Some(path.as_str())
            && (preview.get_untracked().is_some() || preview_loading.get_untracked())
        {
            return;
        }
        selected.set(Some(path.clone()));
        if !force {
            preview.set(None);
        }
        preview_error.set(None);
        preview_loading.set(true);
        let token = preview_seq.get_value() + 1;
        preview_seq.set_value(token);
        let alive = alive_preview.clone();
        leptos::task::spawn_local(async move {
            let result = api::workspace_file(&path).await;
            if !alive.is_alive() || preview_seq.get_value() != token {
                return;
            }
            preview_loading.set(false);
            match result {
                Ok(file) => preview.set(Some(file)),
                Err(cause) => preview_error.set(Some(cause)),
            }
        });
    });

    let alive_refresh = alive.clone();
    Effect::new(move |_| {
        if !visible.get() || !open.get() {
            return;
        }
        let _ = refresh.get();
        let _ = tree_rev.get();
        let seq = refresh_seq.get_value() + 1;
        refresh_seq.set_value(seq);
        let alive = alive_refresh.clone();
        leptos::task::spawn_local(async move {
            loading_root.set(true);
            let mut paths: Vec<String> = expanded.get_untracked().into_iter().collect();
            let current = selected.get_untracked();
            if let Some(path) = &current {
                if let Some((parent, _)) = path.rsplit_once('/') {
                    if !parent.is_empty() && !paths.iter().any(|known| known == parent) {
                        paths.push(parent.to_owned());
                    }
                }
            }
            let root = api::workspace_files("").await;
            if !alive.is_alive() || refresh_seq.get_value() != seq {
                return;
            }
            loading_root.set(false);
            match root {
                Ok(root) => {
                    let mut fresh = HashMap::new();
                    fresh.insert(String::new(), root);
                    for path in paths {
                        match api::workspace_files(&path).await {
                            Ok(listing) => {
                                fresh.insert(path, listing);
                            }
                            Err(_) => {
                                expanded.update(|set| {
                                    set.remove(&path);
                                });
                            }
                        }
                        if !alive.is_alive() || refresh_seq.get_value() != seq {
                            return;
                        }
                    }
                    let current = selected.get_untracked();
                    listings.update(|current_listings| {
                        *current_listings =
                            merge_listings(fresh, current_listings, &expanded.get_untracked());
                    });
                    let pending = {
                        let known = listings.get_untracked();
                        let open_folders = expanded.get_untracked();
                        loading
                            .get_untracked()
                            .into_iter()
                            .filter(|path| open_folders.contains(path) && !known.contains_key(path))
                            .collect::<HashSet<_>>()
                    };
                    loading.set(pending);
                    loaded.set(true);
                    root_error.set(None);
                    if let Some(path) = current {
                        if entry_exists(&listings.get_untracked(), &path) {
                            load_preview.run((path, true));
                        } else {
                            preview_seq.set_value(preview_seq.get_value() + 1);
                            selected.set(None);
                            preview.set(None);
                            preview_error.set(None);
                            preview_loading.set(false);
                        }
                    }
                }
                Err(cause) => {
                    root_error.set(Some(cause));
                    loaded.set(false);
                }
            }
        });
    });

    let alive_toggle = alive.clone();
    let toggle_dir = Callback::new(move |path: String| {
        if expanded.get_untracked().contains(&path) {
            expanded.update(|set| {
                set.remove(&path);
            });
            return;
        }
        expanded.update(|set| {
            set.insert(path.clone());
        });
        if listings.get_untracked().contains_key(&path) {
            return;
        }
        loading.update(|set| {
            set.insert(path.clone());
        });
        let alive = alive_toggle.clone();
        let seq = refresh_seq.get_value();
        leptos::task::spawn_local(async move {
            let result = api::workspace_files(&path).await;
            if !alive.is_alive() || refresh_seq.get_value() != seq {
                return;
            }
            loading.update(|set| {
                set.remove(&path);
            });
            match result {
                Ok(listing) => {
                    listings.update(|map| {
                        map.insert(path, listing);
                    });
                    root_error.set(None);
                }
                Err(cause) => {
                    expanded.update(|set| {
                        set.remove(&path);
                    });
                    root_error.set(Some(cause));
                }
            }
        });
    });

    let select_file = Callback::new(move |entry: WorkspaceEntry| {
        load_preview.run((entry.path, false));
    });

    let alive_rename = alive.clone();
    let rename_entry = Callback::new(move |(target, new_name): (FileTarget, String)| {
        if menu_busy.get_untracked() {
            return;
        }
        menu_busy.set(true);
        menu_error.set(None);
        let alive = alive_rename.clone();
        leptos::task::spawn_local(async move {
            let result = api::rename_workspace_entry(&target.path, &new_name).await;
            if !alive.is_alive() {
                return;
            }
            menu_busy.set(false);
            match result {
                Ok(()) => {
                    let parent = target
                        .path
                        .rsplit_once('/')
                        .map(|(parent, _)| parent)
                        .unwrap_or("");
                    let new_path = if parent.is_empty() {
                        new_name.clone()
                    } else {
                        format!("{parent}/{new_name}")
                    };
                    if let Some(current) = selected.get_untracked() {
                        if let Some(remapped) = replace_prefix(&current, &target.path, &new_path) {
                            selected.set(Some(remapped.clone()));
                            load_preview.run((remapped, true));
                        }
                    }
                    expanded.update(|set| {
                        let remapped: HashSet<String> = set
                            .iter()
                            .map(|path| {
                                replace_prefix(path, &target.path, &new_path)
                                    .unwrap_or_else(|| path.clone())
                            })
                            .collect();
                        *set = remapped;
                    });
                    menu.set(None);
                    tree_rev.update(|value| *value += 1);
                }
                Err(cause) => menu_error.set(Some(cause)),
            }
        });
    });

    let alive_delete = alive.clone();
    let delete_entry = Callback::new(move |target: FileTarget| {
        if menu_busy.get_untracked() {
            return;
        }
        menu_busy.set(true);
        menu_error.set(None);
        let alive = alive_delete.clone();
        leptos::task::spawn_local(async move {
            let result = api::delete_workspace_entry(&target.path).await;
            if !alive.is_alive() {
                return;
            }
            menu_busy.set(false);
            match result {
                Ok(()) => {
                    if let Some(current) = selected.get_untracked() {
                        if path_under(&current, &target.path) {
                            preview_seq.set_value(preview_seq.get_value() + 1);
                            selected.set(None);
                            preview.set(None);
                            preview_error.set(None);
                            preview_loading.set(false);
                        }
                    }
                    expanded.update(|set| {
                        set.retain(|path| !path_under(path, &target.path));
                    });
                    menu.set(None);
                    tree_rev.update(|value| *value += 1);
                }
                Err(cause) => menu_error.set(Some(cause)),
            }
        });
    });

    let close_menu = Callback::new(move |_| {
        menu.set(None);
        menu_error.set(None);
    });

    let clear_menu_error = Callback::new(move |_| {
        menu_error.set(None);
    });

    let open_entry_menu =
        Callback::new(move |(target, event): (FileTarget, web_sys::MouseEvent)| {
            event.stop_propagation();
            if menu
                .get_untracked()
                .as_ref()
                .is_some_and(|(open, _, _, _)| *open == target)
            {
                menu.set(None);
                menu_error.set(None);
                return;
            }
            let (right, top, bottom) = menu_anchor(&event);
            menu_error.set(None);
            menu.set(Some((target, right, top, bottom)));
        });

    let rows = Memo::new(move |_| {
        let listings = listings.get();
        let expanded = expanded.get();
        let loading = loading.get();
        flatten_rows(&listings, &expanded, &loading)
    });

    view! {
        {move || {
            (visible.get() && !open.get())
                .then(|| {
                    view! {
                        <button
                            class="edit-fab files-open-btn"
                            type="button"
                            aria-label=move || tr("Workspace files")
                            title=move || tr("Workspace files")
                            aria-expanded="false"
                            aria-controls="filesPanel"
                            on:click=move |_| open.set(true)
                        >
                            <FilesIcon />
                        </button>
                    }
                })
        }}
        <Show when=move || open.get()>
            <PanelResizer
                apply_to="filesPanel"
                property="--panel-w"
                side=PanelSide::Right
                storage_key="files"
                min=260.0
                default_width=400.0
                label=Signal::derive(move || tr("Resize files panel"))
                class="is-files"
            />
            <aside class="files-panel" id="filesPanel" aria-label=move || tr("Workspace files")>
                <button
                    class="icon-btn files-close"
                    type="button"
                    aria-label=move || tr("Close files")
                    title=move || tr("Close files")
                    aria-controls="filesPanel"
                    on:click=move |_| {
                        open.set(false);
                        close_menu.run(());
                    }
                >
                    <XIcon />
                </button>
                <div class="files-tree" id="filesTree" aria-label=move || tr("Workspace files")>
                    {move || {
                        (loading_root.get() && !loaded.get())
                            .then(|| {
                                view! {
                                    <p class="files-note">{move || tr("Loading…")}</p>
                                }
                            })
                    }}
                    {move || {
                        root_error
                            .get()
                            .filter(|_| !loaded.get())
                            .map(|cause| {
                                view! {
                                    <p class="files-note files-error">
                                        {format!("{} {}", tr("Could not load the files."), cause)}
                                    </p>
                                }
                            })
                    }}
                    {move || {
                        (loaded.get() && rows.get().is_empty())
                            .then(|| {
                                view! {
                                    <p class="files-note">{move || tr("No files yet")}</p>
                                }
                            })
                    }}
                    <Show when=move || loaded.get()>
                        <div class="files-tree-list">
                            {move || {
                                root_error
                                    .get()
                                    .filter(|_| loaded.get())
                                    .map(|cause| {
                                        view! {
                                            <p class="files-note files-error">
                                                {format!("{} {}", tr("Could not load the folder."), cause)}
                                            </p>
                                        }
                                    })
                            }}
                            <For
                                each=move || rows.get()
                                key=|row| format!("{}\u{0}{}", row.path, row.kind)
                                let:row
                            >
                                {move || {
                                    let row = row.clone();
                                    let style = format!("--depth: {}", row.depth);
                                    if row.kind == "loading" {
                                        return view! {
                                            <p class="files-note" style=style>
                                                {move || tr("Loading…")}
                                            </p>
                                        }
                                            .into_any();
                                    }
                                    if row.kind == "truncated" {
                                        return view! {
                                            <p class="files-note" style=style>
                                                {move || tr("More files are not shown")}
                                            </p>
                                        }
                                            .into_any();
                                    }
                                    let is_dir = row.kind == "dir";
                                    let target = FileTarget {
                                        path: row.path.clone(),
                                        name: row.name.clone(),
                                        dir: is_dir,
                                    };
                                    let target_for_state = target.clone();
                                    let target_for_click = target.clone();
                                    let label_a = row.name.clone();
                                    let label_b = row.name.clone();
                                    let more_class = move || {
                                        let open = menu
                                            .get()
                                            .is_some_and(|(entry, _, _, _)| entry == target_for_state);
                                        if open {
                                            "files-row-more is-open"
                                        } else {
                                            "files-row-more"
                                        }
                                    };
                                    let more_button = view! {
                                        <button
                                            class=more_class
                                            type="button"
                                            aria-label=move || {
                                                if is_dir {
                                                    trp("Folder actions: {name}", &[("name", &label_a)])
                                                } else {
                                                    trp("File actions: {name}", &[("name", &label_a)])
                                                }
                                            }
                                            title=move || {
                                                if is_dir {
                                                    trp("Folder actions: {name}", &[("name", &label_b)])
                                                } else {
                                                    trp("File actions: {name}", &[("name", &label_b)])
                                                }
                                            }
                                            aria-haspopup="menu"
                                            on:click=move |event| {
                                                open_entry_menu.run((target_for_click.clone(), event))
                                            }
                                        >
                                            <DotsIcon />
                                        </button>
                                    };
                                    if is_dir {
                                        let path_class = row.path.clone();
                                        let path_expanded = row.path.clone();
                                        let path_click = row.path.clone();
                                        return view! {
                                            <div class="files-row-wrap" style=style>
                                                <button
                                                    class=move || {
                                                        if expanded.get().contains(&path_class) {
                                                            "files-row is-dir is-expanded"
                                                        } else {
                                                            "files-row is-dir"
                                                        }
                                                    }
                                                    type="button"
                                                    aria-expanded=move || {
                                                        expanded.get().contains(&path_expanded).to_string()
                                                    }
                                                    on:click=move |_| toggle_dir.run(path_click.clone())
                                                >
                                                    <span class="files-row-chevron" aria-hidden="true">
                                                        <ChevronRightIcon />
                                                    </span>
                                                    <span class="files-row-icon" aria-hidden="true">
                                                        <FolderIcon />
                                                    </span>
                                                    <span class="files-row-name">{row.name.clone()}</span>
                                                </button>
                                                {more_button}
                                            </div>
                                        }
                                            .into_any();
                                    }
                                    let selected_path = row.path.clone();
                                    let class = move || {
                                        if selected.get().as_deref() == Some(selected_path.as_str()) {
                                            "files-row is-file is-selected"
                                        } else {
                                            "files-row is-file"
                                        }
                                    };
                                    let entry = WorkspaceEntry {
                                        name: row.name.clone(),
                                        path: row.path.clone(),
                                        dir: false,
                                        size: 0,
                                        kind: row.kind.clone(),
                                        active: false,
                                    };
                                    let icon = if row.kind == "image" {
                                        view! { <ImageRowIcon /> }.into_any()
                                    } else {
                                        view! { <FileIcon /> }.into_any()
                                    };
                                    view! {
                                        <div class="files-row-wrap" style=style>
                                            <button
                                                class=class
                                                type="button"
                                                on:click=move |_| select_file.run(entry.clone())
                                            >
                                                <span class="files-row-chevron" aria-hidden="true"></span>
                                                <span class="files-row-icon" aria-hidden="true">
                                                    {icon}
                                                </span>
                                                <span class="files-row-name">{row.name.clone()}</span>
                                            </button>
                                            {more_button}
                                        </div>
                                    }
                                        .into_any()
                                }}
                            </For>
                        </div>
                    </Show>
                </div>
                <PanelResizer
                    apply_to="filesTree"
                    property="--files-tree-h"
                    side=PanelSide::Top
                    storage_key="files-split"
                    min=120.0
                    reserve=100.0
                    default_width=280.0
                    label=Signal::derive(move || tr("Resize files split"))
                    class="is-files-split"
                />
                <section class="files-preview" aria-live="polite">
                    {move || {
                        if let Some(cause) = preview_error.get() {
                            return view! {
                                <p class="files-preview-note files-error">
                                    {format!("{} {}", tr("Could not open the file."), cause)}
                                </p>
                            }
                                .into_any();
                        }
                        if preview_loading.get() && preview.get().is_none() {
                            return view! {
                                <p class="files-preview-note">{move || tr("Loading…")}</p>
                            }
                                .into_any();
                        }
                        let Some(file) = preview.get() else {
                            return view! {
                                <p class="files-preview-empty">
                                    {move || tr("Select a file to preview")}
                                </p>
                            }
                                .into_any();
                        };
                        let path = file.path.clone();
                        let kind = file.kind.clone();
                        let name = file.name.clone();
                        let text = file.text.clone().unwrap_or_default();
                        let active = file.active;
                        let truncated = file.truncated;
                        let image_url = format!(
                            "/api/workspace/image?path={}",
                            percent_encode(path.as_bytes())
                        );
                        view! {
                            <div class="files-preview-content">
                                {active
                                    .then(|| {
                                        view! {
                                            <p class="files-preview-note">
                                                {move || tr("Active file — previewed as text")}
                                            </p>
                                        }
                                    })}
                                {match kind.as_str() {
                                    "markdown" => {
                                        let md_text = Signal::derive(move || text.clone());
                                        let md_path = Signal::derive(move || path.clone());
                                        view! {
                                            <MarkdownPreview text=md_text path=md_path />
                                        }
                                            .into_any()
                                    }
                                    "text" => {
                                        view! { <pre class="files-code">{text.clone()}</pre> }.into_any()
                                    }
                                    "image" => {
                                        view! {
                                            <img class="files-image" src=image_url alt=name.clone() />
                                        }
                                            .into_any()
                                    }
                                    "large" => {
                                        view! {
                                            <p class="files-preview-note">
                                                {move || tr("The file is too large to preview.")}
                                            </p>
                                        }
                                            .into_any()
                                    }
                                    _ => {
                                        view! {
                                            <p class="files-preview-note">
                                                {move || tr("A binary file cannot be shown as text.")}
                                            </p>
                                        }
                                            .into_any()
                                    }
                                }}
                                {truncated
                                    .then(|| {
                                        view! {
                                            <p class="files-preview-note">
                                                {move || tr("The file is large — the first 256 KB are shown.")}
                                            </p>
                                        }
                                    })}
                            </div>
                        }
                            .into_any()
                    }}
                </section>
            </aside>
        </Show>
        {move || {
            if !open.get() {
                return None;
            }
            let (target, right, top, bottom) = menu.get()?;
            let rename_target = target.clone();
            let delete_target = target.clone();
            Some(view! {
                <div class="chat-menu-scrim" on:click=move |_| close_menu.run(())></div>
                <FileMenu
                    target=target
                    right=right
                    top=top
                    bottom=bottom
                    above=bottom < top
                    error=Signal::derive(move || menu_error.get())
                    busy=Signal::derive(move || menu_busy.get())
                    on_rename=Callback::new(move |name| {
                        rename_entry.run((rename_target.clone(), name))
                    })
                    on_delete=Callback::new(move |_| delete_entry.run(delete_target.clone()))
                    on_close=close_menu
                    on_clear_error=clear_menu_error
                />
            })
        }}
    }
}

/// The row action menu: rename in place or delete after a confirmation. A folder's delete
/// confirmation says that everything inside it goes too.
#[component]
fn FileMenu(
    target: FileTarget,
    right: f64,
    top: f64,
    bottom: f64,
    above: bool,
    error: Signal<Option<String>>,
    busy: Signal<bool>,
    on_rename: Callback<String>,
    on_delete: Callback<()>,
    on_close: Callback<()>,
    on_clear_error: Callback<()>,
) -> impl IntoView {
    let mode = RwSignal::new("menu");
    let name = RwSignal::new(target.name.clone());
    let target_name = target.name.clone();
    let is_dir = target.dir;
    let download_href = (!is_dir).then(|| download_url(&target.path));
    let download_name = target.name.clone();
    let rename_input = NodeRef::<leptos::html::Input>::new();
    let anchor = if above {
        format!("right: {right}px; bottom: {bottom}px;")
    } else {
        format!("right: {right}px; top: {top}px;")
    };
    let style = format!("{anchor} max-width: calc(100vw - {}px);", right + 8.0);

    Effect::new(move |_| {
        if mode.get() != "rename" {
            return;
        }
        let input = rename_input;
        crate::js::request_animation_frame(move || {
            if let Some(input) = input.get() {
                let _ = input.focus();
            }
        });
    });

    let submit = Callback::new(move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let clean = name.get_untracked().trim().to_owned();
        if clean.is_empty() {
            return;
        }
        on_rename.run(clean);
    });

    view! {
        <div
            class="chat-menu"
            role="menu"
            style=style
            on:keydown=move |event: web_sys::KeyboardEvent| {
                if event.key() == "Escape" {
                    event.prevent_default();
                    event.stop_propagation();
                    on_close.run(());
                }
            }
        >
            {move || match mode.get() {
                "rename" => view! {
                    <form class="chat-rename" on:submit=move |event| submit.run(event)>
                        <input
                            node_ref=rename_input
                            type="text"
                            prop:value=move || name.get()
                            maxlength="255"
                            aria-label=move || tr("New name")
                            on:input=move |event| name.set(event_target_value(&event))
                        />
                        {move || {
                            error
                                .get()
                                .map(|cause| {
                                    view! {
                                        <p class="folder-confirm-note files-error">{cause}</p>
                                    }
                                })
                        }}
                        <button type="submit" disabled=move || busy.get()>
                            {move || tr("Save")}
                        </button>
                    </form>
                }
                    .into_any(),
                "delete" => {
                    let label = target_name.clone();
                    view! {
                        <div class="folder-confirm">
                            <p class="folder-confirm-text">
                                {if is_dir {
                                    trp(
                                        "Delete the folder “{name}”?",
                                        &[("name", label.as_str())],
                                    )
                                } else {
                                    trp("Delete the file “{name}”?", &[("name", label.as_str())])
                                }}
                            </p>
                            {is_dir
                                .then(|| {
                                    view! {
                                        <p class="folder-confirm-note">
                                            {move || tr("The folder and everything inside it will be deleted.")}
                                        </p>
                                    }
                                })}
                            {move || {
                                error
                                    .get()
                                    .map(|cause| {
                                        view! {
                                            <p class="folder-confirm-note files-error">{cause}</p>
                                        }
                                    })
                            }}
                            <div class="folder-confirm-actions">
                                <button
                                    class="folder-confirm-btn"
                                    type="button"
                                    on:click=move |_| {
                                        on_clear_error.run(());
                                        mode.set("menu");
                                    }
                                >
                                    {move || tr("Cancel")}
                                </button>
                                <button
                                    class="folder-confirm-btn is-danger"
                                    type="button"
                                    disabled=move || busy.get()
                                    on:click=move |_| on_delete.run(())
                                >
                                    {move || tr("Delete")}
                                </button>
                            </div>
                        </div>
                    }
                        .into_any()
                }
                _ => view! {
                    {download_href
                        .clone()
                        .map(|href| {
                            view! {
                                <a
                                    class="chat-menu-item"
                                    href=href
                                    download=download_name.clone()
                                    role="menuitem"
                                    on:click=move |_| {
                                        crate::js::request_animation_frame(move || on_close.run(()))
                                    }
                                >
                                    <DownloadIcon />
                                    <span class="chat-menu-label">{move || tr("Download")}</span>
                                </a>
                            }
                        })}
                    <button
                        class="chat-menu-item"
                        type="button"
                        role="menuitem"
                        autofocus="true"
                        on:click=move |_| {
                            on_clear_error.run(());
                            mode.set("rename");
                        }
                    >
                        <PencilIcon />
                        <span class="chat-menu-label">{move || tr("Rename")}</span>
                    </button>
                    <button
                        class="chat-menu-item"
                        type="button"
                        role="menuitem"
                        on:click=move |_| {
                            on_clear_error.run(());
                            mode.set("delete");
                        }
                    >
                        <TrashIcon />
                        <span class="chat-menu-label">{move || tr("Delete")}</span>
                    </button>
                }
                    .into_any(),
            }}
        </div>
    }
}

/// Renders markdown with relative image and file links resolved against the file's folder.
#[component]
fn MarkdownPreview(text: Signal<String>, path: Signal<String>) -> impl IntoView {
    let root = NodeRef::<leptos::html::Div>::new();
    Effect::new(move |_| {
        let _ = text.get();
        let base = path.get();
        crate::js::request_animation_frame(move || {
            let Some(root) = root.get_untracked() else {
                return;
            };
            const SCRIPT: &str = r#"(function(root, base) {
                if (!root) return;
                const dir = base.includes('/') ? base.slice(0, base.lastIndexOf('/')) : '';
                const resolve = (raw) => {
                    const target = String(raw || '').trim();
                    if (!target) return null;
                    if (target.startsWith('/') || target.startsWith('#') || target.startsWith('?') || target.startsWith('//')) return null;
                    if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(target)) return null;
                    const cut = target.search(/[?#]/);
                    const path = cut === -1 ? target : target.slice(0, cut);
                    const parts = dir ? dir.split('/').filter(Boolean) : [];
                    for (const part of path.split('/')) {
                        if (!part || part === '.') continue;
                        if (part === '..') {
                            if (!parts.length) return null;
                            parts.pop();
                        } else {
                            parts.push(part);
                        }
                    }
                    return parts.length ? parts.join('/') : null;
                };
                root.querySelectorAll('img[src]').forEach((el) => {
                    const raw = String(el.getAttribute('src') || '');
                    const rel = resolve(raw);
                    if (rel) {
                        el.setAttribute('src', '/api/workspace/image?path=' + encodeURIComponent(rel));
                        return;
                    }
                    if (raw.startsWith('/workspace/') || raw.startsWith('/api/chat/image') || raw.startsWith('/api/workspace/image')) return;
                    el.removeAttribute('src');
                });
                root.querySelectorAll('a[href]').forEach((el) => {
                    const raw = String(el.getAttribute('href') || '');
                    const rel = resolve(raw);
                    if (rel) {
                        el.setAttribute('href', '/api/chat/file?path=' + encodeURIComponent('/workspace/' + rel));
                        el.setAttribute('download', '');
                        return;
                    }
                    if (raw.startsWith('/workspace/') || raw.startsWith('/api/chat/file') || raw.startsWith('/api/workspace/file') || raw.startsWith('#') || /^https?:\/\//i.test(raw) || /^mailto:/i.test(raw)) return;
                    el.removeAttribute('href');
                });
            })(root, base)"#;
            let base = JsValue::from_str(&base);
            let function = js_sys::Function::new_with_args("root, base", SCRIPT);
            let _ = function.call2(&JsValue::NULL, root.unchecked_ref(), &base);
        });
    });
    view! {
        <div class="files-markdown" node_ref=root>
            <Markdown text=text />
        </div>
    }
}

#[component]
fn ImageRowIcon() -> impl IntoView {
    view! {
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <rect x="3" y="4" width="18" height="16" rx="2"/>
            <circle cx="9" cy="10" r="1.6"/>
            <path d="m21 16-5-5-6 6-3-3-4 4"/>
        </svg>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use icarus_core::WorkspaceEntry;

    fn entry(name: &str, path: &str, dir: bool) -> WorkspaceEntry {
        WorkspaceEntry {
            name: name.to_owned(),
            path: path.to_owned(),
            dir,
            size: 0,
            kind: if dir { "dir" } else { "file" }.to_owned(),
            active: false,
        }
    }

    fn listing(path: &str, entries: Vec<WorkspaceEntry>) -> WorkspaceListing {
        WorkspaceListing {
            path: path.to_owned(),
            entries,
            truncated: false,
        }
    }

    #[test]
    fn download_url_encodes_the_workspace_path() {
        assert_eq!(
            download_url("docs/my notes.md"),
            "/api/workspace/download?path=docs%2Fmy%20notes.md"
        );
    }

    #[test]
    fn expanded_folders_are_flattened_depth_first() {
        let mut listings = HashMap::new();
        listings.insert(
            String::new(),
            listing(
                "",
                vec![
                    entry("notes.md", "notes.md", false),
                    entry("docs", "docs", true),
                ],
            ),
        );
        listings.insert(
            "docs".to_owned(),
            listing("docs", vec![entry("guide.md", "docs/guide.md", false)]),
        );
        let mut expanded = HashSet::new();
        expanded.insert("docs".to_owned());
        let rows = flatten_rows(&listings, &expanded, &HashSet::new());
        let paths: Vec<&str> = rows.iter().map(|row| row.path.as_str()).collect();
        assert_eq!(paths, vec!["notes.md", "docs", "docs/guide.md"]);
        assert_eq!(rows[2].depth, 1);
    }

    #[test]
    fn a_loading_folder_gets_a_placeholder_until_its_listing_arrives() {
        let mut listings = HashMap::new();
        listings.insert(
            String::new(),
            listing("", vec![entry("docs", "docs", true)]),
        );
        let mut expanded = HashSet::new();
        expanded.insert("docs".to_owned());
        let mut loading = HashSet::new();
        loading.insert("docs".to_owned());
        let rows = flatten_rows(&listings, &expanded, &loading);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].kind, "loading");
        assert_eq!(rows[1].depth, 1);
    }

    #[test]
    fn a_folder_expanded_during_refresh_survives_the_merge() {
        let mut fresh = HashMap::new();
        fresh.insert(String::new(), listing("", vec![]));
        let mut current = HashMap::new();
        current.insert(
            "docs".to_owned(),
            listing("docs", vec![entry("guide.md", "docs/guide.md", false)]),
        );
        let mut expanded = HashSet::new();
        expanded.insert("docs".to_owned());
        let merged = merge_listings(fresh, &current, &expanded);
        assert!(merged.contains_key("docs"));
        let mut collapsed = HashSet::new();
        collapsed.insert("other".to_owned());
        let merged = merge_listings(merged, &current, &collapsed);
        assert!(merged.contains_key("docs"));
        // A listing that was loaded by the refresh wins over an older cached one.
        let mut fresh = HashMap::new();
        fresh.insert(
            "docs".to_owned(),
            listing("docs", vec![entry("new.md", "docs/new.md", false)]),
        );
        let merged = merge_listings(fresh, &current, &expanded);
        assert_eq!(merged["docs"].entries[0].name, "new.md");
    }

    #[test]
    fn rename_prefix_maps_the_entry_and_its_descendants_only() {
        assert_eq!(
            replace_prefix("docs/guide.md", "docs", "guides"),
            Some("guides/guide.md".to_owned())
        );
        assert_eq!(
            replace_prefix("docs", "docs", "guides"),
            Some("guides".to_owned())
        );
        assert_eq!(replace_prefix("docs2/a.md", "docs", "guides"), None);
        assert_eq!(replace_prefix("notes.md", "docs", "guides"), None);

        assert!(path_under("docs", "docs"));
        assert!(path_under("docs/deep/leaf.txt", "docs"));
        assert!(!path_under("docs2", "docs"));
        assert!(!path_under("notes.md", "docs"));
    }

    #[test]
    fn a_selected_file_is_found_in_its_parent_listing() {
        let mut listings = HashMap::new();
        listings.insert(
            "docs".to_owned(),
            listing("docs", vec![entry("guide.md", "docs/guide.md", false)]),
        );
        assert!(entry_exists(&listings, "docs/guide.md"));
        assert!(!entry_exists(&listings, "docs/gone.md"));
    }
}
