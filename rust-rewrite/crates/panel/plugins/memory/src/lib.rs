//! The Memory page: scopes, files, entries, deletion and the file history.
//!
//! It is the manager the design draws: personal memory and every group the person belongs to,
//! one file per section, a table with created/used dates, a bulk delete, and a history panel.
//! The embedding model is chosen on the Providers screen; the "i" button explains the choices.

use icarus_panel_kit::{
    http::{get, post_json},
    i18n::{tr, trp},
    icons::{HistoryIcon, InfoIcon, TrashIcon, XIcon},
};
use leptos::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

const OVERVIEW: &str = "/api/plugins/memory/data/overview";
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
struct File {
    key: String,
    name: String,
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

fn section_label(key: &str) -> String {
    match key {
        "identity" => tr("Identity"),
        "preferences" => tr("Preferences"),
        "people" => tr("People"),
        "projects" => tr("Projects"),
        "general" => tr("General facts"),
        _ => key.to_owned(),
    }
}

fn scope_label(scope: &Scope) -> String {
    if scope.kind == "personal" {
        tr("Personal memory")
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
        "restore" => tr("Version restored"),
        _ => kind.to_owned(),
    }
}

fn format_date(value: &str) -> String {
    let parts: Vec<&str> = value.split('-').collect();
    if parts.len() == 3 {
        format!("{}.{}.{}", parts[2], parts[1], parts[0])
    } else {
        value.to_owned()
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

    Effect::new(move |_| {
        let _ = reload.get();
        leptos::task::spawn_local(async move {
            match get::<Overview>(OVERVIEW).await {
                Ok(overview) => {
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
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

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
        let url = format!("{HISTORY}?scope={}&section={section}{group}", scope.kind);
        leptos::task::spawn_local(async move {
            match get::<History>(&url).await {
                Ok(history) => {
                    history_data.set(Some(history));
                    error.set(None);
                }
                Err(cause) => error.set(Some(cause)),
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
    let change_scope = move |event| {
        let key = event_target_value(&event);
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
    };
    let change_section = move |event| {
        selected.set(Vec::new());
        close_history();
        section.set(event_target_value(&event));
    };
    let delete = move |_| {
        let ids = selected.get();
        if ids.is_empty() {
            return;
        }
        leptos::task::spawn_local(async move {
            match post_json::<Value, _>(DELETE, &json!({ "ids": ids })).await {
                Ok(_) => {
                    selected.set(Vec::new());
                    reload.update(|value| *value += 1);
                    close_history();
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    };
    let restore = move |_| {
        let Some(id) = viewing_version.get().and_then(|version| version.id) else {
            return;
        };
        restore_pending.set(true);
        leptos::task::spawn_local(async move {
            match post_json::<Value, _>(RESTORE, &json!({ "versionId": id })).await {
                Ok(_) => {
                    viewing.set(None);
                    reload.update(|value| *value += 1);
                    history_reload.update(|value| *value += 1);
                }
                Err(cause) => error.set(Some(cause)),
            }
            restore_pending.set(false);
        });
    };

    view! {
        <div class="memory-page">
        <div class="cap-head">
            <h2 class="cap-title">{move || tr("Memory")}</h2>
            <p class="cap-desc">
                {move || {
                    tr(
                        "Files and entries of what the assistant remembers. Select entries to delete them; History keeps a snapshot of every change.",
                    )
                }}
            </p>
        </div>

        {move || {
            error
                .get()
                .map(|message| view! { <p class="admin-error" role="alert">{message}</p> })
        }}

        <div class="memory-body">
            <div class="memory-main">
                <header class="admin-head">
                    <div class="memory-crumbs">
                        <div class="select-wrap memory-scope">
                            <select
                                aria-label=move || tr("Memory scope")
                                prop:value=move || scope.get()
                                on:change=change_scope
                            >
                                {move || {
                                    data.get()
                                        .unwrap_or(Overview { scopes: Vec::new() })
                                        .scopes
                                        .iter()
                                        .map(|item| {
                                            view! {
                                                <option value=item.key.clone()>
                                                    {scope_label(item)}
                                                </option>
                                            }
                                        })
                                        .collect_view()
                                }}
                            </select>
                        </div>
                        <span class="memory-crumbs-sep" aria-hidden="true">"/"</span>
                        <div class="select-wrap memory-file">
                            <select
                                aria-label=move || tr("Memory file")
                                prop:value=move || section.get()
                                on:change=change_section
                            >
                                {move || {
                                    current_scope
                                        .get()
                                        .map(|scope| {
                                            scope
                                                .sections
                                                .iter()
                                                .map(|file| {
                                                    view! {
                                                        <option value=file.key.clone()>
                                                            {section_label(&file.key)}
                                                        </option>
                                                    }
                                                })
                                                .collect_view()
                                                .into_any()
                                        })
                                        .unwrap_or_else(|| view! { <option value="">"—"</option> }.into_any())
                                }}
                            </select>
                        </div>
                    </div>
                    <div class="memory-head-actions">
                        <button
                            class="memory-delete"
                            type="button"
                            hidden=move || selected.get().is_empty() || viewing_version.get().is_some()
                            on:click=delete
                        >
                            <TrashIcon />
                            <span>
                                {move || {
                                    let count = selected.get().len();
                                    trp("Delete · {count}", &[("count", &count.to_string())])
                                }}
                            </span>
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
                        <button class="memory-history-btn" type="button" on:click=open_history>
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
                                            "Changing the model hides older memories from search until they are edited again: a vector only matches a vector from the same model.",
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

                <section class="admin-block">
                    {move || match viewing_version.get() {
                        Some(version) => view! { <VersionTable version=version /> }.into_any(),
                        None => {
                            view! { <LiveTable file=current_file.get() selected=selected /> }
                                .into_any()
                        }
                    }}
                </section>
            </div>

            <aside class="memory-history" hidden=move || !history_open.get()>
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
        </div>
    }
}

#[component]
fn LiveTable(file: Option<File>, selected: RwSignal<Vec<String>>) -> impl IntoView {
    let Some(file) = file else {
        return view! { <div class="memory-empty">{move || tr("No memory files yet.")}</div> }
            .into_any();
    };
    if file.entries.is_empty() {
        return view! {
            <div class="memory-empty">{move || tr("No entries in this file yet.")}</div>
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
