//! The Memory page: scopes, files, entries, deletion and the file history.
//!
//! It is the manager the design draws: personal memory and every group the person belongs to,
//! one file per section, a table with created/used dates, a bulk delete, and a history panel.
//! The embedding model is chosen on the Providers screen; the "i" button explains the choices.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use icarus_panel_kit::{
    http::{get, post_json},
    i18n::{tr, trn, trp},
    icons::{CheckIcon, ChevronDownIcon, HistoryIcon, InfoIcon, SearchIcon, TrashIcon, XIcon},
    resize::{PanelResizer, PanelSide},
};
use leptos::prelude::*;
use leptos::{ev, html};
use serde::Deserialize;
use serde_json::{json, Value};
use wasm_bindgen::JsCast;

mod logic;

use logic::{encode_component, highlight};

const OVERVIEW: &str = "/api/plugins/memory/data/overview";
const SEARCH: &str = "/api/plugins/memory/data/search";
const DELETE: &str = "/api/plugins/memory/data/delete";
const HISTORY: &str = "/api/plugins/memory/data/history";
const RESTORE: &str = "/api/plugins/memory/data/history/restore";

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Overview {
    scopes: Vec<Scope>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Scope {
    key: String,
    kind: String,
    name: String,
    group_id: Option<String>,
    sections: Vec<File>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct File {
    key: String,
    name: String,
    description: String,
    #[serde(default)]
    archived: bool,
    entries: Vec<Entry>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    text: String,
    created_at: String,
    used_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct SearchResponse {
    results: Vec<SearchResult>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct SearchResult {
    id: String,
    text: String,
    created_at: String,
    used_at: Option<String>,
    scope: SearchScope,
    collection: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct SearchScope {
    key: String,
    kind: String,
    name: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct History {
    versions: Vec<Version>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Version {
    id: Option<String>,
    kind: String,
    date: Option<String>,
    author: Option<String>,
    items: Vec<String>,
}

struct Recommendation {
    model: &'static str,
    price: &'static str,
    dimensions: &'static str,
    why: fn() -> String,
}

fn why_bge() -> String {
    tr("The safe default: 100+ languages, long inputs, cheap, and available on DeepInfra.")
}

fn why_qwen() -> String {
    tr("The strongest multilingual quality for the same price; larger vectors cost more memory.")
}

fn why_openai() -> String {
    tr("The sensible pick when OpenAI is already the provider: reliable, small, inexpensive.")
}

const RECOMMENDATIONS: &[Recommendation] = &[
    Recommendation {
        model: "BAAI/bge-m3",
        price: "$0.01 / 1M tokens",
        dimensions: "1024 dims, 8K context",
        why: why_bge,
    },
    Recommendation {
        model: "Qwen/Qwen3-Embedding-8B",
        price: "$0.01 / 1M tokens",
        dimensions: "up to 4096 dims, 32K context",
        why: why_qwen,
    },
    Recommendation {
        model: "text-embedding-3-small",
        price: "$0.02 / 1M tokens",
        dimensions: "1536 dims, 8K context",
        why: why_openai,
    },
];

fn scope_label(scope: &Scope) -> String {
    if scope.kind == "personal" {
        tr("Personal")
    } else {
        scope.name.clone()
    }
}

fn version_label(kind: &str) -> String {
    match kind {
        "current" => tr("Current version"),
        "add" => tr("Fact added"),
        "update" => tr("Fact updated"),
        "remove" => tr("Fact removed"),
        "consolidate" | "sweep" => tr("Memory swept"),
        "restore" => tr("Version restored"),
        _ => kind.to_owned(),
    }
}

fn format_date(value: &str) -> String {
    let parts: Vec<&str> = value.split('-').collect();
    if parts.len() != 3 {
        return value.to_owned();
    }
    let month = parts[1]
        .parse::<usize>()
        .ok()
        .and_then(|month| month.checked_sub(1))
        .and_then(month_name);
    match month {
        Some(month) => format!("{} {} {}", parts[2], month, parts[0]),
        None => value.to_owned(),
    }
}

fn month_name(index: usize) -> Option<String> {
    Some(match index {
        0 => tr("Jan"),
        1 => tr("Feb"),
        2 => tr("Mar"),
        3 => tr("Apr"),
        4 => tr("May"),
        5 => tr("Jun"),
        6 => tr("Jul"),
        7 => tr("Aug"),
        8 => tr("Sep"),
        9 => tr("Oct"),
        10 => tr("Nov"),
        11 => tr("Dec"),
        _ => return None,
    })
}

#[derive(Clone, PartialEq)]
struct ComboOption {
    id: String,
    label: String,
    sub: String,
}

/// The design's heading combo: plain display text, a searchable menu with a second line per
/// option and a check on the selected one. The native `<select>` cannot show any of that.
#[component]
fn HeadCombo(
    options: Signal<Vec<ComboOption>>,
    selected: Signal<String>,
    aria_label: Signal<String>,
    placeholder: Signal<String>,
    empty_text: Signal<String>,
    on_select: Callback<String>,
) -> impl IntoView {
    let open = RwSignal::new(false);
    let filter = RwSignal::new(String::new());
    let active = RwSignal::new(None::<usize>);
    let root = NodeRef::<html::Div>::new();
    let trigger = NodeRef::<html::Button>::new();
    let input = NodeRef::<html::Input>::new();

    let selected_label = Memo::new(move |_| {
        let id = selected.get();
        options
            .get()
            .into_iter()
            .find(|option| option.id == id)
            .map(|option| option.label)
            .unwrap_or_else(|| "—".to_owned())
    });
    let filtered = Memo::new(move |_| {
        let query = filter.get().trim().to_lowercase();
        options
            .get()
            .into_iter()
            .filter(|option| {
                query.is_empty()
                    || option.label.to_lowercase().contains(&query)
                    || option.sub.to_lowercase().contains(&query)
            })
            .collect::<Vec<_>>()
    });

    let close = Callback::new(move |focus: bool| {
        open.set(false);
        if focus {
            if let Some(trigger) = trigger.get_untracked() {
                let _ = trigger.focus();
            }
        }
    });
    let show = Callback::new(move |_: ()| {
        filter.set(String::new());
        active.set(None);
        open.set(true);
    });
    let choose = Callback::new(move |index: usize| {
        if let Some(option) = filtered.get_untracked().get(index) {
            on_select.run(option.id.clone());
        }
        open.set(false);
        filter.set(String::new());
        active.set(None);
        if let Some(trigger) = trigger.get_untracked() {
            let _ = trigger.focus();
        }
    });

    Effect::new(move |_| {
        if open.get() {
            if let Some(input) = input.get() {
                let _ = input.focus();
            }
        }
    });
    let outside = window_event_listener(ev::mousedown, move |event| {
        if !open.get_untracked() {
            return;
        }
        let inside = event
            .target()
            .and_then(|target| target.dyn_into::<web_sys::Node>().ok())
            .zip(root.get_untracked())
            .map(|(target, root)| root.contains(Some(&target)))
            .unwrap_or(false);
        if !inside {
            open.set(false);
        }
    });
    on_cleanup(move || outside.remove());

    view! {
        <div
            node_ref=root
            class=move || {
                if open.get() { "head-combo combo is-open" } else { "head-combo combo" }
            }
        >
            <button
                node_ref=trigger
                class="head-combo-trigger"
                type="button"
                role="combobox"
                aria-haspopup="listbox"
                aria-expanded=move || open.get().to_string()
                aria-label=move || aria_label.get()
                on:click=move |_| {
                    if open.get_untracked() { close.run(false) } else { show.run(()) }
                }
                on:keydown=move |event: web_sys::KeyboardEvent| {
                    if matches!(event.key().as_str(), "ArrowDown" | "Enter" | " ") {
                        event.prevent_default();
                        show.run(());
                    }
                }
            >
                <span class="head-combo-value">{move || selected_label.get()}</span>
                <span class="head-combo-caret" aria-hidden="true">
                    <ChevronDownIcon />
                </span>
            </button>
            {move || {
                open.get()
                    .then(|| {
                        let items = filtered.get();
                        let empty = items.is_empty();
                        view! {
                            <div class="combo-menu head-combo-menu" role="listbox">
                                <div class="head-combo-search">
                                    <span class="combo-search-icon" aria-hidden="true">
                                        <SearchIcon />
                                    </span>
                                    <input
                                        node_ref=input
                                        class="head-combo-input"
                                        type="text"
                                        role="searchbox"
                                        placeholder=move || placeholder.get()
                                        prop:value=move || filter.get()
                                        on:input=move |event| {
                                            filter.set(event_target_value(&event));
                                            active.set(None);
                                        }
                                        on:keydown=move |event: web_sys::KeyboardEvent| {
                                            match event.key().as_str() {
                                                "ArrowDown" => {
                                                    event.prevent_default();
                                                    active
                                                        .update(|index| {
                                                            *index = Some(
                                                                index
                                                                    .map(|i| {
                                                                        (i + 1)
                                                                            .min(filtered.get_untracked().len().saturating_sub(1))
                                                                    })
                                                                    .unwrap_or(0),
                                                            );
                                                        });
                                                }
                                                "ArrowUp" => {
                                                    event.prevent_default();
                                                    active
                                                        .update(|index| {
                                                            *index = Some(
                                                                index.map(|i| i.saturating_sub(1)).unwrap_or(0),
                                                            );
                                                        });
                                                }
                                                "Enter" => {
                                                    event.prevent_default();
                                                    if !filtered.get_untracked().is_empty() {
                                                        choose.run(active.get_untracked().unwrap_or(0));
                                                    }
                                                }
                                                "Escape" => {
                                                    event.prevent_default();
                                                    event.stop_propagation();
                                                    close.run(true);
                                                }
                                                "Tab" => close.run(false),
                                                _ => {}
                                            }
                                        }
                                    />
                                </div>
                                <div class="head-combo-list">
                                    {empty
                                        .then(|| view! { <div class="combo-empty">{move || empty_text.get()}</div> })}
                                    {(!empty)
                                        .then(|| {
                                            items
                                                .iter()
                                                .enumerate()
                                                .map(|(index, option)| {
                                                    let id = option.id.clone();
                                                    let label = option.label.clone();
                                                    let sub = option.sub.clone();
                                                    let is_selected = selected.get() == id;
                                                    let is_active = active.get() == Some(index);
                                                    view! {
                                                        <button
                                                            class=format!(
                                                                "combo-option{}",
                                                                if is_selected {
                                                                    " is-selected"
                                                                } else if is_active {
                                                                    " is-active"
                                                                } else {
                                                                    ""
                                                                },
                                                            )
                                                            type="button"
                                                            role="option"
                                                            aria-selected=is_selected.to_string()
                                                            on:mousedown=move |event| event.prevent_default()
                                                            on:click=move |_| choose.run(index)
                                                        >
                                                            <span class="combo-option-text">
                                                                <span class="combo-option-name">{label}</span>
                                                                <span class="combo-option-sub">{sub}</span>
                                                            </span>
                                                            <span class="combo-check" aria-hidden="true">
                                                                <CheckIcon />
                                                            </span>
                                                        </button>
                                                    }
                                                })
                                                .collect_view()
                                        })}
                                </div>
                            </div>
                        }
                    })
            }}
        </div>
    }
}

pub fn page() -> impl IntoView {
    let data = RwSignal::new(None::<Overview>);
    let error = RwSignal::new(None::<String>);
    let reload = RwSignal::new(0u32);
    let scope = RwSignal::new(String::new());
    let section = RwSignal::new(String::new());
    let selected = RwSignal::new(Vec::<String>::new());
    let history_open = RwSignal::new(false);
    let history_data = RwSignal::new(None::<History>);
    let history_reload = RwSignal::new(0u32);
    let viewing = RwSignal::new(None::<usize>);
    let restore_pending = RwSignal::new(false);
    let query = RwSignal::new(String::new());
    let search_results = RwSignal::new(Vec::<SearchResult>::new());
    let search_loading = RwSignal::new(false);
    let search_seq = RwSignal::new(0u64);
    let search_input = NodeRef::<html::Input>::new();
    let alive = Arc::new(AtomicBool::new(true));
    on_cleanup({
        let alive = alive.clone();
        move || alive.store(false, Ordering::Relaxed)
    });

    let current_scope = Memo::new(move |_| {
        data.get().and_then(|overview| {
            overview
                .scopes
                .into_iter()
                .find(|item| item.key == scope.get())
        })
    });
    let current_file = Memo::new(move |_| {
        current_scope.get().and_then(|scope| {
            scope
                .sections
                .into_iter()
                .find(|file| file.key == section.get())
        })
    });
    let viewing_version = Memo::new(move |_| {
        viewing.get().and_then(|index| {
            history_data
                .get()
                .and_then(|history| history.versions.get(index).cloned())
        })
    });

    let alive_overview = alive.clone();
    Effect::new(move |_| {
        let _ = reload.get();
        let alive = alive_overview.clone();
        leptos::task::spawn_local(async move {
            match get::<Overview>(OVERVIEW).await {
                Ok(overview) => {
                    if !alive.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Some(scope_now) = overview
                        .scopes
                        .iter()
                        .find(|item| item.key == scope.get_untracked())
                        .or_else(|| overview.scopes.first())
                    {
                        scope.set(scope_now.key.clone());
                        let file = scope_now
                            .sections
                            .iter()
                            .find(|file| file.key == section.get_untracked())
                            .or_else(|| scope_now.sections.first());
                        section.set(file.map(|file| file.key.clone()).unwrap_or_default());
                    }
                    data.set(Some(overview));
                    error.set(None);
                }
                Err(cause) => {
                    if alive.load(Ordering::Relaxed) {
                        error.set(Some(cause));
                    }
                }
            }
        });
    });

    let alive_search = alive.clone();
    Effect::new(move |_| {
        let _ = reload.get();
        let needle = query.get().trim().to_owned();
        selected.set(Vec::new());
        let seq = search_seq.get_untracked() + 1;
        search_seq.set(seq);
        if needle.is_empty() {
            search_results.set(Vec::new());
            search_loading.set(false);
            return;
        }
        history_open.set(false);
        viewing.set(None);
        search_loading.set(true);
        let url = format!("{SEARCH}?q={}", encode_component(&needle));
        let alive = alive_search.clone();
        leptos::task::spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(160).await;
            if !alive.load(Ordering::Relaxed) || search_seq.get_untracked() != seq {
                return;
            }
            match get::<SearchResponse>(&url).await {
                Ok(response) => {
                    if !alive.load(Ordering::Relaxed) || search_seq.get_untracked() != seq {
                        return;
                    }
                    search_results.set(response.results);
                    error.set(None);
                }
                Err(cause) => {
                    if !alive.load(Ordering::Relaxed) || search_seq.get_untracked() != seq {
                        return;
                    }
                    error.set(Some(cause));
                }
            }
            if alive.load(Ordering::Relaxed) && search_seq.get_untracked() == seq {
                search_loading.set(false);
            }
        });
    });

    let alive_history = alive.clone();
    Effect::new(move |_| {
        let _ = history_reload.get();
        if !history_open.get_untracked() {
            return;
        }
        let Some(scope) = current_scope.get_untracked() else {
            return;
        };
        let section = section.get_untracked();
        if section.is_empty() {
            return;
        }
        let group = scope
            .group_id
            .as_ref()
            .map(|group| format!("&group={group}"))
            .unwrap_or_default();
        let url = format!(
            "{HISTORY}?scope={}&collection={}{group}",
            scope.kind,
            encode_component(&section)
        );
        let alive = alive_history.clone();
        leptos::task::spawn_local(async move {
            match get::<History>(&url).await {
                Ok(history) => {
                    if !alive.load(Ordering::Relaxed) {
                        return;
                    }
                    history_data.set(Some(history));
                    error.set(None);
                }
                Err(cause) => {
                    if alive.load(Ordering::Relaxed) {
                        error.set(Some(cause));
                    }
                }
            }
        });
    });

    let close_history = move || {
        history_open.set(false);
        viewing.set(None);
        history_data.set(None);
    };
    let open_history = move |_| {
        viewing.set(None);
        history_open.set(true);
        history_reload.update(|value| *value += 1);
    };
    let on_scope = Callback::new(move |key: String| {
        query.set(String::new());
        selected.set(Vec::new());
        close_history();
        let next = data
            .get_untracked()
            .and_then(|overview| overview.scopes.into_iter().find(|item| item.key == key));
        if let Some(next) = next {
            section.set(
                next.sections
                    .first()
                    .map(|file| file.key.clone())
                    .unwrap_or_default(),
            );
            scope.set(next.key);
        }
    });
    let on_section = Callback::new(move |key: String| {
        query.set(String::new());
        selected.set(Vec::new());
        close_history();
        section.set(key);
    });
    let on_open_result = Callback::new(move |(scope_key, section_key): (String, String)| {
        query.set(String::new());
        selected.set(Vec::new());
        close_history();
        section.set(section_key);
        scope.set(scope_key);
    });
    let scope_options = Memo::new(move |_| {
        data.get()
            .unwrap_or(Overview { scopes: Vec::new() })
            .scopes
            .into_iter()
            .map(|item| ComboOption {
                id: item.key.clone(),
                label: scope_label(&item),
                sub: trn(
                    "{count} collection",
                    "{count} collections",
                    item.sections.len(),
                ),
            })
            .collect::<Vec<_>>()
    });
    let file_options = Memo::new(move |_| {
        current_scope
            .get()
            .map(|scope| {
                scope
                    .sections
                    .into_iter()
                    .map(|file| ComboOption {
                        id: file.key.clone(),
                        label: if file.archived {
                            format!("{} ({})", file.name, tr("Archived"))
                        } else {
                            file.name.clone()
                        },
                        sub: trn("{count} record", "{count} records", file.entries.len()),
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    });
    let alive_delete = alive.clone();
    let delete = move |_| {
        let ids = selected.get();
        if ids.is_empty() {
            return;
        }
        let alive = alive_delete.clone();
        leptos::task::spawn_local(async move {
            match post_json::<Value, _>(DELETE, &json!({ "ids": ids })).await {
                Ok(_) => {
                    if !alive.load(Ordering::Relaxed) {
                        return;
                    }
                    selected.set(Vec::new());
                    reload.update(|value| *value += 1);
                    close_history();
                }
                Err(cause) => {
                    if alive.load(Ordering::Relaxed) {
                        error.set(Some(cause));
                    }
                }
            }
        });
    };
    let alive_restore = alive.clone();
    let restore = move |_| {
        let Some(id) = viewing_version.get().and_then(|version| version.id) else {
            return;
        };
        restore_pending.set(true);
        let alive = alive_restore.clone();
        leptos::task::spawn_local(async move {
            match post_json::<Value, _>(RESTORE, &json!({ "versionId": id })).await {
                Ok(_) => {
                    if !alive.load(Ordering::Relaxed) {
                        return;
                    }
                    viewing.set(None);
                    reload.update(|value| *value += 1);
                    history_reload.update(|value| *value += 1);
                }
                Err(cause) => {
                    if alive.load(Ordering::Relaxed) {
                        error.set(Some(cause));
                    }
                }
            }
            if alive.load(Ordering::Relaxed) {
                restore_pending.set(false);
            }
        });
    };

    view! {
        <div
            class="memory-page"
            role="region"
            aria-label=move || tr("Memory")
        >
            <div class="memory-main-wrap">
                <div class="memory-main">
        {move || {
            error
                .get()
                .map(|message| view! { <p class="admin-error" role="alert">{message}</p> })
        }}

                    <header class="admin-head memory-head">
                    <div class="memory-crumbs">
                        <HeadCombo
                            options=Signal::derive(move || scope_options.get())
                            selected=Signal::derive(move || scope.get())
                            aria_label=Signal::derive(move || tr("Memory scope"))
                            placeholder=Signal::derive(move || tr("Find a scope…"))
                            empty_text=Signal::derive(move || tr("No scopes"))
                            on_select=on_scope
                        />
                        <span class="memory-crumbs-sep" aria-hidden="true">"/"</span>
                        <HeadCombo
                            options=Signal::derive(move || file_options.get())
                            selected=Signal::derive(move || section.get())
                            aria_label=Signal::derive(move || tr("Memory collection"))
                            placeholder=Signal::derive(move || tr("Find a collection…"))
                            empty_text=Signal::derive(move || tr("No collections"))
                            on_select=on_section
                        />
                    </div>
                    <div class="memory-head-actions">
                        <button
                            class="memory-delete"
                            type="button"
                            hidden=move || selected.get().is_empty() || viewing_version.get().is_some()
                            on:click=delete
                        >
                            <TrashIcon />
                            <span>{move || tr("Delete")}</span>
                        </button>
                        <button
                            class="memory-restore"
                            type="button"
                            hidden=move || viewing_version.get().is_none() || restore_pending.get()
                            on:click=restore
                        >
                            <HistoryIcon />
                            <span>{move || tr("Restore version")}</span>
                        </button>
                        <button
                            class="memory-history-btn"
                            type="button"
                            hidden=move || !query.get().trim().is_empty()
                            on:click=open_history
                        >
                            <HistoryIcon />
                            <span>{move || tr("History")}</span>
                        </button>
                        <span class="memory-info">
                            <button
                                class="memory-history-btn memory-info-btn"
                                type="button"
                                aria-label=move || tr("Recommended embedding models")
                            >
                                <InfoIcon />
                            </button>
                            <div class="memory-info-panel" role="tooltip">
                                <div class="memory-info-title">
                                    {move || tr("Recommended embedding models")}
                                </div>
                                <p class="memory-info-desc">
                                    {move || {
                                        tr(
                                            "Memory embeds with the `embedding` role. Pick one in AI capabilities → Providers → Roles → Embedding; any OpenAI-compatible model works.",
                                        )
                                    }}
                                </p>
                                <p class="memory-info-note">
                                    {move || {
                                        tr(
                                            "Changing the model hides older memories from search until the Reindex Knowledge job finishes; it starts automatically from Maintenance.",
                                        )
                                    }}
                                </p>
                                {RECOMMENDATIONS
                                    .iter()
                                    .map(|recommendation| {
                                        view! {
                                            <div class="memory-info-row">
                                                <div class="memory-info-model">
                                                    <code>{recommendation.model}</code>
                                                    <span class="memory-info-price">
                                                        {recommendation.price}
                                                    </span>
                                                </div>
                                                <div class="memory-info-shape">
                                                    {recommendation.dimensions}
                                                </div>
                                                <div class="memory-info-why">
                                                    {move || (recommendation.why)()}
                                                </div>
                                            </div>
                                        }
                                    })
                                    .collect_view()}
                            </div>
                        </span>
                    </div>
                </header>

                <div class="memory-search-wrap" hidden=move || viewing_version.get().is_some()>
                    <div class="memory-search">
                        <span class="memory-search-icon" aria-hidden="true">
                            <SearchIcon />
                        </span>
                        <input
                            node_ref=search_input
                            class="memory-search-input"
                            type="search"
                            placeholder=move || tr("Search all memory")
                            aria-label=move || tr("Search all memory")
                            autocomplete="off"
                            spellcheck="false"
                            prop:value=move || query.get()
                            on:input=move |event| query.set(event_target_value(&event))
                            on:keydown=move |event: web_sys::KeyboardEvent| {
                                if event.key() == "Escape" {
                                    event.prevent_default();
                                    query.set(String::new());
                                }
                            }
                        />
                        <button
                            class="memory-search-clear"
                            type="button"
                            aria-label=move || tr("Clear search")
                            hidden=move || query.get().is_empty()
                            on:click=move |_| {
                                query.set(String::new());
                                if let Some(input) = search_input.get() {
                                    let _ = input.focus();
                                }
                            }
                        >
                            <XIcon />
                        </button>
                    </div>
                </div>

                <section class="admin-block">
                    {move || {
                        let needle = query.get().trim().to_owned();
                        if !needle.is_empty() {
                            let results = search_results.get();
                            if results.is_empty() {
                                if search_loading.get() {
                                    view! {
                                        <div class="memory-empty">{move || tr("Searching…")}</div>
                                    }
                                        .into_any()
                                } else {
                                    let message = trp(
                                        "No matches for “{query}”.",
                                        &[("query", &needle)],
                                    );
                                    view! { <div class="memory-empty">{message}</div> }
                                        .into_any()
                                }
                            } else {
                                view! {
                                    <SearchTable
                                        results=results
                                        query=needle
                                        selected=selected
                                        on_open=on_open_result
                                    />
                                }
                                    .into_any()
                            }
                        } else {
                            match viewing_version.get() {
                                Some(version) => {
                                    view! { <VersionTable version=version /> }.into_any()
                                }
                                None => {
                                    view! {
                                        <LiveTable file=current_file.get() selected=selected />
                                    }
                                        .into_any()
                                }
                            }
                        }
                    }}
                </section>
                </div>
            </div>

            <Show when=move || history_open.get()>
                <PanelResizer
                    apply_to="memoryHistoryPanel"
                    property="--panel-w"
                    side=PanelSide::Right
                    storage_key="memory-history"
                    min=240.0
                    max=520.0
                    default_width=340.0
                    label=Signal::derive(move || tr("Resize history"))
                    class="is-history"
                />
            </Show>
            <aside
                class="memory-history"
                id="memoryHistoryPanel"
                hidden=move || !history_open.get()
            >
                <header class="memory-history-head">
                    <h2 class="memory-history-title">{move || tr("History")}</h2>
                    <button
                        class="icon-btn discuss-close"
                        type="button"
                        aria-label=move || tr("Close history")
                        on:click=move |_| close_history()
                    >
                        <XIcon />
                    </button>
                </header>
                <div class="memory-history-body">
                    {move || {
                        history_data
                            .get()
                            .map(|history| {
                                view! {
                                    <div class="memory-history-list">
                                        {history
                                            .versions
                                            .iter()
                                            .enumerate()
                                            .map(|(index, version)| {
                                                let is_viewing = viewing.get()
                                                    == if index == 0 { None } else { Some(index) };
                                                let meta = [
                                                    trp(
                                                        "Version {n}",
                                                        &[("n", &(history.versions.len() - index).to_string())],
                                                    ),
                                                    version
                                                        .date
                                                        .as_deref()
                                                        .map(format_date)
                                                        .unwrap_or_default(),
                                                    version.author.clone().unwrap_or_default(),
                                                ]
                                                    .into_iter()
                                                    .filter(|part| !part.is_empty())
                                                    .collect::<Vec<_>>()
                                                    .join(" · ");
                                                view! {
                                                    <div class=if is_viewing {
                                                        "memory-version is-viewing"
                                                    } else {
                                                        "memory-version"
                                                    }>
                                                        <span class="memory-version-dot"></span>
                                                        <button
                                                            class="memory-version-head"
                                                            type="button"
                                                            aria-pressed=is_viewing.to_string()
                                                            on:click=move |_| {
                                                                viewing.set(
                                                                    if index == 0 { None } else { Some(index) },
                                                                );
                                                            }
                                                        >
                                                            <span class="memory-version-main">
                                                                <span class="memory-version-title-row">
                                                                    <span class="memory-version-title">
                                                                        {version_label(&version.kind)}
                                                                    </span>
                                                                    {(index == 0)
                                                                        .then(|| {
                                                                            view! {
                                                                                <span class="memory-version-current">
                                                                                    {move || tr("current")}
                                                                                </span>
                                                                            }
                                                                        })}
                                                                </span>
                                                                <span class="memory-version-meta">{meta}</span>
                                                            </span>
                                                        </button>
                                                    </div>
                                                }
                                            })
                                            .collect_view()}
                                    </div>
                                }
                                    .into_any()
                            })
                            .unwrap_or_else(|| {
                                view! {
                                    <div class="memory-empty">{move || tr("No versions yet.")}</div>
                                }
                                    .into_any()
                            })
                    }}
                </div>
            </aside>
        </div>
    }
}

#[component]
fn SearchTable(
    results: Vec<SearchResult>,
    query: String,
    selected: RwSignal<Vec<String>>,
    on_open: Callback<(String, String)>,
) -> impl IntoView {
    let all = results
        .iter()
        .map(|result| result.id.clone())
        .collect::<Vec<_>>();
    let header_ids = all.clone();
    let rows = results
        .into_iter()
        .map(|result| {
            let id = result.id.clone();
            let check_id = id.clone();
            let checked_id = id.clone();
            let scope_key = result.scope.key.clone();
            let section_key = result.collection.clone();
            let scope_label = if result.scope.kind == "personal" {
                tr("Personal")
            } else {
                result.scope.name.clone().unwrap_or_default()
            };
            let path = format!("{} / {}", scope_label, result.collection);
            let text_parts = highlight(&result.text, &query)
                .into_iter()
                .map(|part| {
                    if part.matched {
                        view! { <mark class="memory-mark">{part.text}</mark> }.into_any()
                    } else {
                        view! { <span>{part.text}</span> }.into_any()
                    }
                })
                .collect_view();
            view! {
                <tr class=move || {
                    if selected.get().contains(&id) { "is-selected" } else { "" }
                }>
                    <td class="memory-col-check">
                        <input
                            class="memory-check"
                            type="checkbox"
                            aria-label=move || tr("Select entry")
                            prop:checked=move || selected.get().contains(&checked_id)
                            on:change=move |event| {
                                let checked = event_target_checked(&event);
                                let id = check_id.clone();
                                selected.update(|ids| {
                                    if checked {
                                        if !ids.contains(&id) {
                                            ids.push(id);
                                        }
                                    } else {
                                        ids.retain(|known| known != &id);
                                    }
                                });
                            }
                        />
                    </td>
                    <td class="memory-cell-text">
                        <button
                            class="memory-result-open"
                            type="button"
                            on:click=move |_| {
                                on_open.run((scope_key.clone(), section_key.clone()));
                            }
                        >
                            {path}
                        </button>
                        <div class="memory-result-text">{text_parts}</div>
                    </td>
                    <td class="memory-col-date">{format_date(&result.created_at)}</td>
                    <td class="memory-col-date">
                        {result
                            .used_at
                            .as_deref()
                            .map(format_date)
                            .unwrap_or_else(|| "—".to_owned())}
                    </td>
                </tr>
            }
        })
        .collect_view();

    view! {
        <div class="memory-table-wrap">
            <table class="memory-table">
                <thead>
                    <tr>
                        <th class="memory-col-check">
                            <input
                                class="memory-check"
                                type="checkbox"
                                aria-label=move || tr("Select all entries")
                                prop:checked=move || {
                                    !all.is_empty()
                                        && all.iter().all(|id| selected.get().contains(id))
                                }
                                on:change=move |event| {
                                    if event_target_checked(&event) {
                                        selected.set(header_ids.clone());
                                    } else {
                                        selected.set(Vec::new());
                                    }
                                }
                            />
                        </th>
                        <th>{move || tr("Entry")}</th>
                        <th class="memory-col-date">{move || tr("Created")}</th>
                        <th class="memory-col-date">{move || tr("Used")}</th>
                    </tr>
                </thead>
                <tbody>{rows}</tbody>
            </table>
        </div>
    }
}

#[component]
fn LiveTable(file: Option<File>, selected: RwSignal<Vec<String>>) -> impl IntoView {
    let Some(file) = file else {
        return view! { <div class="memory-empty">{move || tr("No memory collections yet.")}</div> }
            .into_any();
    };
    let description = if file.archived {
        format!("{} · {}", tr("Archived"), file.description)
    } else {
        file.description.clone()
    };
    if file.entries.is_empty() {
        return view! {
            <div class="memory-empty">{description}</div>
            <div class="memory-empty">{move || tr("No records in this collection yet.")}</div>
        }
        .into_any();
    }
    let all = file
        .entries
        .iter()
        .map(|entry| entry.id.clone())
        .collect::<Vec<_>>();
    let header_ids = all.clone();
    let rows = file
        .entries
        .iter()
        .map(|entry| {
            let id = entry.id.clone();
            let check_id = id.clone();
            let checked_id = id.clone();
            view! {
                <tr class=move || {
                    if selected.get().contains(&id) { "is-selected" } else { "" }
                }>
                    <td class="memory-col-check">
                        <input
                            class="memory-check"
                            type="checkbox"
                            aria-label=move || tr("Select entry")
                            prop:checked=move || selected.get().contains(&checked_id)
                            on:change=move |event| {
                                let checked = event_target_checked(&event);
                                let id = check_id.clone();
                                selected.update(|ids| {
                                    if checked {
                                        if !ids.contains(&id) {
                                            ids.push(id);
                                        }
                                    } else {
                                        ids.retain(|known| known != &id);
                                    }
                                });
                            }
                        />
                    </td>
                    <td class="memory-cell-text">{entry.text.clone()}</td>
                    <td class="memory-col-date">{format_date(&entry.created_at)}</td>
                    <td class="memory-col-date">
                        {entry
                            .used_at
                            .as_deref()
                            .map(format_date)
                            .unwrap_or_else(|| "—".to_owned())}
                    </td>
                </tr>
            }
        })
        .collect_view();

    view! {
        <div class="memory-file-desc">{description}</div>
        <div class="memory-table-wrap">
            <table class="memory-table">
                <thead>
                    <tr>
                        <th class="memory-col-check">
                            <input
                                class="memory-check"
                                type="checkbox"
                                aria-label=move || tr("Select all entries")
                                prop:checked=move || {
                                    !all.is_empty()
                                        && all.iter().all(|id| selected.get().contains(id))
                                }
                                on:change=move |event| {
                                    if event_target_checked(&event) {
                                        selected.set(header_ids.clone());
                                    } else {
                                        selected.set(Vec::new());
                                    }
                                }
                            />
                        </th>
                        <th>{move || tr("Entry")}</th>
                        <th class="memory-col-date">{move || tr("Created")}</th>
                        <th class="memory-col-date">{move || tr("Used")}</th>
                    </tr>
                </thead>
                <tbody>{rows}</tbody>
            </table>
        </div>
    }
    .into_any()
}

#[component]
fn VersionTable(version: Version) -> impl IntoView {
    if version.items.is_empty() {
        return view! {
            <div class="memory-empty">{move || tr("This version was empty.")}</div>
        }
        .into_any();
    }
    let rows = version
        .items
        .iter()
        .map(|text| {
            view! {
                <tr>
                    <td class="memory-col-check">
                        <input class="memory-check" type="checkbox" disabled=true />
                    </td>
                    <td class="memory-cell-text">{text.clone()}</td>
                </tr>
            }
        })
        .collect_view();
    view! {
        <div class="memory-table-wrap">
            <table class="memory-table">
                <thead>
                    <tr>
                        <th class="memory-col-check"></th>
                        <th>{move || tr("Entry")}</th>
                    </tr>
                </thead>
                <tbody>{rows}</tbody>
            </table>
        </div>
    }
    .into_any()
}
