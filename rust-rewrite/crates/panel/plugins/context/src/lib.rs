//! The Context manager page: a read-only view of the assembled system prompt, its parts,
//! sources, blocks and the separate tool-schema cost.

mod logic;

use std::collections::HashSet;

use icarus_panel_kit::{
    alive::Alive,
    http::{get_with_status, HttpError},
    i18n::{current, tr, trn, trp},
    icons::{CheckIcon, ChevronDownIcon, ChevronRightIcon, CopyIcon, SearchIcon},
    js,
};
use leptos::prelude::*;
use leptos::{ev, html};
use logic::{ChatSummary, FlatRow, Report, ToolSchemas};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

const REPORT: &str = "/api/plugins/context/data/report";
const CHAT_LISTBOX_ID: &str = "context-chat-listbox";

fn part_label(key: &str) -> String {
    match key {
        "soul" => tr("Soul"),
        "context" => tr("Context"),
        "tools" => tr("Tools"),
        "rules" => tr("Rules"),
        other => other.to_owned(),
    }
}

fn part_tone(key: &str) -> &'static str {
    match key {
        "soul" => "soul",
        "context" => "context",
        "tools" => "tools",
        "rules" => "rules",
        _ => "other",
    }
}

fn source_label(id: &str, name: Option<&str>) -> String {
    match id {
        "engine" => tr("System"),
        "artifact" => tr("Artifacts"),
        "clock" => tr("Clock"),
        "mcp" => tr("MCP"),
        "memory" => tr("Memory"),
        "personas" => tr("Personalities"),
        "recall" => tr("Recall"),
        "titles" => tr("AI titles"),
        "websearch" => tr("WebSearch"),
        _ => name
            .filter(|name| !name.is_empty())
            .unwrap_or(id)
            .to_owned(),
    }
}

fn char_text(count: usize) -> String {
    trn("{count} character", "{count} characters", count)
}

fn token_text(count: usize) -> String {
    format!("~{}", trn("{count} token", "{count} tokens", count))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CopyState {
    Idle,
    Copied,
    Failed,
}

fn copy_with_feedback(
    value: String,
    state: RwSignal<CopyState>,
    attempt: RwSignal<u32>,
    alive: Alive,
) {
    attempt.update(|value| *value += 1);
    let token = attempt.get_untracked();
    leptos::task::spawn_local(async move {
        let clipboard = js::window().navigator().clipboard();
        let ok = JsFuture::from(clipboard.write_text(&value)).await.is_ok();
        if !alive.is_alive() || attempt.get_untracked() != token {
            return;
        }
        state.set(if ok {
            CopyState::Copied
        } else {
            CopyState::Failed
        });
        let alive = alive.clone();
        leptos::task::spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(1600).await;
            if !alive.is_alive() || attempt.get_untracked() != token {
                return;
            }
            state.set(CopyState::Idle);
        });
    });
}

fn copy_class(base: &'static str, state: CopyState) -> String {
    match state {
        CopyState::Idle => base.to_owned(),
        CopyState::Copied => format!("{base} is-copied"),
        CopyState::Failed => format!("{base} is-failed"),
    }
}

#[component]
fn CopyButton(value: String, label: Signal<String>) -> impl IntoView {
    let state = RwSignal::new(CopyState::Idle);
    let attempt = RwSignal::new(0u32);
    let alive = Alive::new();
    {
        let alive = alive.clone();
        on_cleanup(move || alive.dispose());
    }
    let click = {
        let value = value.clone();
        let alive = alive.clone();
        move |_| copy_with_feedback(value.clone(), state, attempt, alive.clone())
    };
    let shown = move || match state.get() {
        CopyState::Copied => tr("Copied"),
        CopyState::Failed => tr("Failed"),
        CopyState::Idle => label.get(),
    };
    let status = move || match state.get() {
        CopyState::Copied => tr("Copied"),
        CopyState::Failed => tr("Failed"),
        CopyState::Idle => String::new(),
    };
    view! {
        <button
            class=move || copy_class("context-copy", state.get())
            type="button"
            aria-label=shown
            title=shown
            on:click=click
        >
            <span class="context-copy-slot" aria-hidden="true">
                {move || {
                    if state.get() == CopyState::Copied {
                        view! { <CheckIcon /> }.into_any()
                    } else {
                        view! { <CopyIcon /> }.into_any()
                    }
                }}
            </span>
            <span class="sr-only" role="status" aria-live="polite">{status}</span>
        </button>
    }
}

#[component]
fn HashCopyButton(value: String, display: String) -> impl IntoView {
    let state = RwSignal::new(CopyState::Idle);
    let attempt = RwSignal::new(0u32);
    let alive = Alive::new();
    {
        let alive = alive.clone();
        on_cleanup(move || alive.dispose());
    }
    let click = {
        let value = value.clone();
        let alive = alive.clone();
        move |_| copy_with_feedback(value.clone(), state, attempt, alive.clone())
    };
    let title_hash = value.clone();
    let aria_hash = value;
    let shown = move || match state.get() {
        CopyState::Copied => format!("{} — {}", tr("Copied"), title_hash),
        CopyState::Failed => format!("{} — {}", tr("Failed"), title_hash),
        CopyState::Idle => format!("{} — {}", tr("Copy hash"), title_hash),
    };
    let shown_aria = move || match state.get() {
        CopyState::Copied => format!("{} — {}", tr("Copied"), aria_hash),
        CopyState::Failed => format!("{} — {}", tr("Failed"), aria_hash),
        CopyState::Idle => format!("{} — {}", tr("Copy hash"), aria_hash),
    };
    let status = move || match state.get() {
        CopyState::Copied => tr("Copied"),
        CopyState::Failed => tr("Failed"),
        CopyState::Idle => String::new(),
    };
    view! {
        <button
            class=move || copy_class("context-hash", state.get())
            type="button"
            title=shown
            aria-label=shown_aria
            on:click=click
        >
            <span class="context-hash-value">{display}</span>
            <span class="context-copy-slot" aria-hidden="true">
                {move || {
                    if state.get() == CopyState::Copied {
                        view! { <CheckIcon /> }.into_any()
                    } else {
                        view! { <CopyIcon /> }.into_any()
                    }
                }}
            </span>
            <span class="sr-only" role="status" aria-live="polite">{status}</span>
        </button>
    }
}

#[component]
fn ChatCombo(
    chats: Signal<Vec<ChatSummary>>,
    selected: Signal<Option<String>>,
    pending: Signal<bool>,
    on_select: Callback<Option<String>>,
) -> impl IntoView {
    let open = RwSignal::new(false);
    let filter = RwSignal::new(String::new());
    let active = RwSignal::new(None::<usize>);
    let root = NodeRef::<html::Div>::new();
    let trigger = NodeRef::<html::Button>::new();
    let input = NodeRef::<html::Input>::new();

    let options = Memo::new(move |_| {
        let default_label = tr("Default prompt");
        let untitled = tr("Untitled chat");
        logic::chat_options(&chats.get(), &filter.get(), &default_label, &untitled)
    });
    let selected_label = Memo::new(move |_| {
        let untitled = tr("Untitled chat");
        match selected.get() {
            None => tr("Default prompt"),
            Some(id) => chats
                .get()
                .iter()
                .find(|chat| chat.id == id)
                .map(|chat| logic::display_title(chat.title.as_deref(), &untitled))
                .unwrap_or(untitled),
        }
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
        if pending.get_untracked() {
            return;
        }
        filter.set(String::new());
        active.set(None);
        open.set(true);
    });
    let choose = Callback::new(move |index: usize| {
        let options_now = options.get_untracked().options;
        if let Some(option) = options_now.get(index) {
            on_select.run(option.chat_id.clone());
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
                let mut class = String::from("context-combo");
                if open.get() {
                    class.push_str(" is-open");
                }
                if pending.get() {
                    class.push_str(" is-pending");
                }
                class
            }
        >
            <button
                node_ref=trigger
                class="context-combo-trigger"
                type="button"
                role="combobox"
                aria-haspopup="listbox"
                aria-controls=CHAT_LISTBOX_ID
                aria-expanded=move || open.get().to_string()
                aria-label=move || tr("Chat")
                disabled=move || pending.get()
                on:click=move |_| {
                    if open.get_untracked() {
                        close.run(false);
                    } else {
                        show.run(());
                    }
                }
                on:keydown=move |event: web_sys::KeyboardEvent| {
                    match event.key().as_str() {
                        "ArrowDown" | "Enter" | " " => {
                            event.prevent_default();
                            show.run(());
                        }
                        "Escape" => {
                            event.prevent_default();
                            close.run(true);
                        }
                        _ => {}
                    }
                }
            >
                <span class="context-combo-value">{move || selected_label.get()}</span>
                <span class="context-combo-caret" aria-hidden="true">
                    <ChevronDownIcon />
                </span>
            </button>
            {move || {
                open.get()
                    .then(|| {
                        let data = options.get();
                        let items = data.options;
                        let empty = items.is_empty();
                        let no_results = data.no_results;
                        view! {
                            <div class="combo-menu context-combo-menu">
                                <div class="context-combo-search">
                                    <span class="combo-search-icon" aria-hidden="true">
                                        <SearchIcon />
                                    </span>
                                    <input
                                        node_ref=input
                                        class="context-combo-input"
                                        type="text"
                                        role="searchbox"
                                        aria-controls=CHAT_LISTBOX_ID
                                        aria-autocomplete="list"
                                        aria-activedescendant=move || {
                                            let index = active.get();
                                            if open.get() {
                                                index.map(|index| format!("{CHAT_LISTBOX_ID}-{index}"))
                                            } else {
                                                None
                                            }
                                        }
                                        aria-label=move || tr("Search chats")
                                        placeholder=move || tr("Search chats")
                                        prop:value=move || filter.get()
                                        on:input=move |event| {
                                            filter.set(event_target_value(&event));
                                            active.set(None);
                                        }
                                        on:keydown=move |event: web_sys::KeyboardEvent| {
                                            match event.key().as_str() {
                                                "ArrowDown" => {
                                                    event.prevent_default();
                                                    let len = options
                                                        .get_untracked()
                                                        .options
                                                        .len();
                                                    active
                                                        .update(|index| {
                                                            *index = Some(
                                                                index
                                                                    .map(|i| (i + 1).min(len.saturating_sub(1)))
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
                                                    if !options.get_untracked().options.is_empty() {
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
                                <div
                                    class="context-combo-list"
                                    id=CHAT_LISTBOX_ID
                                    role="listbox"
                                    aria-label=move || tr("Chat")
                                >
                                    {(!empty)
                                        .then(|| {
                                            items
                                                .iter()
                                                .enumerate()
                                                .map(|(index, option)| {
                                                    let is_selected = match (&option.chat_id, selected.get()) {
                                                        (None, None) => true,
                                                        (Some(left), Some(right)) => *left == right,
                                                        _ => false,
                                                    };
                                                    let is_active = active.get() == Some(index);
                                                    let class = format!(
                                                        "combo-option context-combo-option{}{}",
                                                        if is_selected { " is-selected" } else { "" },
                                                        if is_active { " is-active" } else { "" },
                                                    );
                                                    view! {
                                                        <button
                                                            id=format!("{CHAT_LISTBOX_ID}-{index}")
                                                            class=class
                                                            type="button"
                                                            role="option"
                                                            aria-selected=is_selected.to_string()
                                                            on:mousedown=move |event| event.prevent_default()
                                                            on:click=move |_| choose.run(index)
                                                        >
                                                            <span class="combo-option-name">
                                                                {option.label.clone()}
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
                                {no_results
                                    .then(|| {
                                        view! {
                                            <div class="combo-empty">
                                                {move || tr("No chats found")}
                                            </div>
                                        }
                                    })}
                            </div>
                        }
                    })
            }}
        </div>
    }
}

#[component]
fn Summary(report: Report) -> impl IntoView {
    let chars = report.chars;
    let tokens = report.tokens_estimate;
    let prompt = report.prompt;
    let hash = report.hash;
    let hash_short: String = hash.chars().take(8).collect();
    let has_content = !prompt.is_empty() && chars > 0;
    view! {
        <div class="context-summary">
            <div class="context-summary-metrics">
                <span>{move || char_text(chars)}</span>
                <span class="context-summary-sep" aria-hidden="true">"·"</span>
                <span>{move || token_text(tokens)}</span>
            </div>
            {has_content
                .then(move || {
                    let prompt = prompt.clone();
                    let hash = hash.clone();
                    let hash_short = hash_short.clone();
                    view! {
                        <div class="context-summary-actions">
                            <CopyButton
                                value=prompt
                                label=Signal::derive(move || tr("Copy full prompt"))
                            />
                            <HashCopyButton value=hash display=hash_short />
                        </div>
                    }
                })}
        </div>
    }
}

#[component]
fn CompositionBar(report: Report) -> impl IntoView {
    let segments = logic::bar_segments(&report);
    let total = report.chars;
    let parts: Vec<(String, usize)> = report
        .parts
        .iter()
        .filter(|part| part.chars > 0)
        .map(|part| (part.key.clone(), part.chars))
        .collect();
    let aria = move || {
        let names = parts
            .iter()
            .map(|(key, chars)| {
                format!(
                    "{} {}",
                    part_label(key),
                    logic::format_percent(*chars, total)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        if names.is_empty() {
            tr("Prompt composition")
        } else {
            format!("{}: {names}", tr("Prompt composition"))
        }
    };
    view! {
        <div class="context-bar-track">
            <div class="context-bar" role="img" aria-label=aria>
                {segments
                    .into_iter()
                    .map(|segment| {
                        let tone = part_tone(&segment.key);
                        let width = if total > 0 {
                            segment.chars as f64 / total as f64 * 100.0
                        } else {
                            0.0
                        };
                        view! {
                            <span
                                class=format!("context-bar-seg context-bar-seg--{tone}")
                                style=format!("width: {width:.4}%")
                            ></span>
                        }
                    })
                    .collect_view()}
            </div>
        </div>
    }
}

#[component]
fn PromptTable(
    report: Report,
    expanded_parts: RwSignal<HashSet<String>>,
    expanded_sources: RwSignal<HashSet<String>>,
    selected_block: RwSignal<Option<String>>,
) -> impl IntoView {
    view! {
        <div class="context-list" role="list">
            {move || {
                let parts_open = expanded_parts.get();
                let sources_open = expanded_sources.get();
                let selected_now = selected_block.get();
                let rows = logic::flatten_rows(
                    &report,
                    &parts_open,
                    &sources_open,
                    selected_now.as_deref(),
                );
                if rows.is_empty() {
                    return view! {
                        <div class="context-row" role="listitem">
                            <div class="context-empty-row">
                                {move || tr("The system prompt is empty.")}
                            </div>
                        </div>
                    }
                        .into_any();
                }
                rows.into_iter()
                    .map(|row| match row {
                        FlatRow::Part { part } => {
                            let part_data = &report.parts[part];
                            let key = part_data.key.clone();
                            let label_key = key.clone();
                            let tone = part_tone(&key);
                            let chars = part_data.chars;
                            let total = report.chars;
                            let is_open = parts_open.contains(&key);
                            let toggle_key = key.clone();
                            view! {
                                <div class="context-row" role="listitem">
                                    <button
                                        class="context-row-btn"
                                        type="button"
                                        aria-expanded=is_open.to_string()
                                        on:click=move |_| {
                                            expanded_parts.update(|set| {
                                                if !set.remove(&toggle_key) {
                                                    set.insert(toggle_key.clone());
                                                }
                                            });
                                        }
                                    >
                                        <span
                                            class=if is_open {
                                                "context-chev is-open"
                                            } else {
                                                "context-chev"
                                            }
                                            aria-hidden="true"
                                        >
                                            <ChevronRightIcon />
                                        </span>
                                        <span
                                            class=format!(
                                                "context-swatch context-swatch--{tone}",
                                            )
                                            aria-hidden="true"
                                        ></span>
                                        <span class="context-row-title">
                                            {move || part_label(&label_key)}
                                        </span>
                                        <span class="context-row-metrics">
                                            <span
                                                class="context-metric"
                                                title=move || char_text(chars)
                                            >
                                                {move || logic::format_count(chars, &current())}
                                            </span>
                                            <span class="context-percent">
                                                {move || logic::format_percent(chars, total)}
                                            </span>
                                        </span>
                                    </button>
                                </div>
                            }
                                .into_any()
                        }
                        FlatRow::Source { part, source } => {
                            let part_data = &report.parts[part];
                            let source_data = &part_data.sources[source];
                            let source_id = source_data.id.clone();
                            let source_name = source_data.name.clone();
                            let source_name_label = source_name.clone();
                            let source_kind = source_data.kind.clone();
                            let key = logic::source_key(&part_data.key, &source_id);
                            let is_open = sources_open.contains(&key);
                            let toggle_key = key.clone();
                            let chars = source_data.chars;
                            let total = report.chars;
                            view! {
                                <div class="context-row context-row--source" role="listitem">
                                    <button
                                        class="context-row-btn"
                                        type="button"
                                        aria-expanded=is_open.to_string()
                                        on:click=move |_| {
                                            expanded_sources.update(|set| {
                                                if !set.remove(&toggle_key) {
                                                    set.insert(toggle_key.clone());
                                                }
                                            });
                                        }
                                    >
                                        <span
                                            class=if is_open {
                                                "context-chev is-open"
                                            } else {
                                                "context-chev"
                                            }
                                            aria-hidden="true"
                                        >
                                            <ChevronRightIcon />
                                        </span>
                                        <span class="context-row-title">
                                            {move || {
                                                if source_kind == "engine" {
                                                    tr("System")
                                                } else {
                                                    source_label(&source_id, Some(&source_name_label))
                                                }
                                            }}
                                        </span>
                                        <span class="context-row-metrics">
                                            <span
                                                class="context-metric"
                                                title=move || char_text(chars)
                                            >
                                                {move || logic::format_count(chars, &current())}
                                            </span>
                                            <span class="context-percent">
                                                {move || logic::format_percent(chars, total)}
                                            </span>
                                        </span>
                                    </button>
                                </div>
                            }
                                .into_any()
                        }
                        FlatRow::Block { part, source, block } => {
                            let part_data = &report.parts[part];
                            let source_data = &part_data.sources[source];
                            let block_data = &source_data.blocks[block];
                            let id = block_data.id.clone();
                            let toggle_id = id.clone();
                            let title = if block_data.title.is_empty() {
                                "—".to_owned()
                            } else {
                                block_data.title.clone()
                            };
                            let chars = block_data.chars;
                            let total = report.chars;
                            let is_selected = selected_now.as_deref() == Some(id.as_str());
                            let class = if is_selected {
                                "context-row-btn is-selected"
                            } else {
                                "context-row-btn"
                            };
                            view! {
                                <div class="context-row context-row--block" role="listitem">
                                    <button
                                        class=class
                                        type="button"
                                        aria-expanded=is_selected.to_string()
                                        on:click=move |_| {
                                            selected_block.update(|current| {
                                                if current.as_deref() == Some(toggle_id.as_str()) {
                                                    *current = None;
                                                } else {
                                                    *current = Some(toggle_id.clone());
                                                }
                                            });
                                        }
                                    >
                                        <span class="context-row-title">{title}</span>
                                        <span class="context-row-metrics">
                                            <span
                                                class="context-metric"
                                                title=move || char_text(chars)
                                            >
                                                {move || logic::format_count(chars, &current())}
                                            </span>
                                            <span class="context-percent">
                                                {move || logic::format_percent(chars, total)}
                                            </span>
                                        </span>
                                    </button>
                                </div>
                            }
                                .into_any()
                        }
                        FlatRow::Detail { part, source, block } => {
                            let part_data = &report.parts[part];
                            let source_data = &part_data.sources[source];
                            let block_data = &source_data.blocks[block];
                            let chars = block_data.chars;
                            let tokens = block_data.tokens_estimate;
                            let text_copy = block_data.text.clone();
                            let text_pre = block_data.text.clone();
                            view! {
                                <div class="context-row context-row--detail" role="listitem">
                                    <div class="context-detail">
                                        <div class="context-detail-head">
                                            <span class="context-detail-metrics">
                                                <span>{move || char_text(chars)}</span>
                                                <span class="context-summary-sep" aria-hidden="true">"·"</span>
                                                <span>{move || token_text(tokens)}</span>
                                            </span>
                                            <CopyButton
                                                value=text_copy
                                                label=Signal::derive(move || tr("Copy text"))
                                            />
                                        </div>
                                        <pre class="context-pre">{text_pre}</pre>
                                    </div>
                                </div>
                            }
                                .into_any()
                        }
                    })
                    .collect_view()
                    .into_any()
            }}
        </div>
    }
}

#[component]
fn ToolSchemasSection(
    schemas: ToolSchemas,
    open: RwSignal<bool>,
    selected: RwSignal<Option<String>>,
) -> impl IntoView {
    view! {
        <div class="context-section context-schemas">
            <div class="context-list" role="list">
                <div class="context-row" role="listitem">
                    {move || {
                        let is_open = open.get();
                        let chars = schemas.chars;
                        let tokens = schemas.tokens_estimate;
                        view! {
                            <button
                                class="context-row-btn"
                                type="button"
                                aria-expanded=is_open.to_string()
                                on:click=move |_| open.update(|value| *value = !*value)
                            >
                                <span
                                    class=if is_open {
                                        "context-chev is-open"
                                    } else {
                                        "context-chev"
                                    }
                                    aria-hidden="true"
                                >
                                    <ChevronRightIcon />
                                </span>
                                <span class="context-row-heading">
                                    <span class="context-row-title">
                                        {move || tr("Tool schemas")}
                                    </span>
                                    <span class="context-schema-cue">
                                        {move || tr("outside prompt")}
                                    </span>
                                </span>
                                <span class="context-row-metrics">
                                    <span
                                        class="context-metric"
                                        title=move || char_text(chars)
                                    >
                                        {move || logic::format_count(chars, &current())}
                                    </span>
                                    <span
                                        class="context-percent"
                                        title=move || token_text(tokens)
                                    >
                                        {move || format!("~{}", logic::format_count(tokens, &current()))}
                                    </span>
                                </span>
                            </button>
                        }
                    }}
                </div>
                {move || {
                    if !open.get() {
                        return ().into_any();
                    }
                    let selected_now = selected.get();
                    schemas
                        .tools
                        .iter()
                        .flat_map(|tool| {
                            let name = tool.name.clone();
                            let source = tool.source.clone();
                            let schema = tool.schema.clone();
                            let chars = tool.chars;
                            let tokens = tool.tokens_estimate;
                            let key = tool.name.clone();
                            let toggle_key = key.clone();
                            let is_selected = selected_now.as_deref() == Some(key.as_str());
                            let class = if is_selected {
                                "context-row-btn is-selected"
                            } else {
                                "context-row-btn"
                            };
                            let row = view! {
                                <div class="context-row context-row--schema" role="listitem">
                                    <button
                                        class=class
                                        type="button"
                                        aria-expanded=is_selected.to_string()
                                        on:click=move |_| {
                                            selected.update(|current| {
                                                if current.as_deref() == Some(toggle_key.as_str()) {
                                                    *current = None;
                                                } else {
                                                    *current = Some(toggle_key.clone());
                                                }
                                            });
                                        }
                                    >
                                        <span class="context-schema-name">{name.clone()}</span>
                                        <span class="context-schema-source">
                                            {move || source_label(&source, None)}
                                        </span>
                                        <span class="context-row-metrics">
                                            <span
                                                class="context-metric"
                                                title=move || char_text(chars)
                                            >
                                                {move || logic::format_count(chars, &current())}
                                            </span>
                                            <span class="context-percent" aria-hidden="true"></span>
                                        </span>
                                    </button>
                                </div>
                            }
                                .into_any();
                            if !is_selected {
                                return vec![row];
                            }
                            let detail = view! {
                                <div class="context-row context-row--detail context-row--schema-detail" role="listitem">
                                    <div class="context-detail">
                                        <div class="context-detail-head">
                                            <span class="context-detail-metrics">
                                                <span>{move || char_text(chars)}</span>
                                                <span class="context-summary-sep" aria-hidden="true">"·"</span>
                                                <span>{move || token_text(tokens)}</span>
                                            </span>
                                            <CopyButton
                                                value=schema.clone()
                                                label=Signal::derive(move || tr("Copy schema"))
                                            />
                                        </div>
                                        <pre class="context-pre">
                                            {logic::pretty_schema(&schema)}
                                        </pre>
                                    </div>
                                </div>
                            }
                                .into_any();
                            vec![row, detail]
                        })
                        .collect_view()
                        .into_any()
                }}
            </div>
        </div>
    }
}

#[component]
fn ErrorView(
    error: HttpError,
    on_retry: Callback<()>,
    on_reset: Callback<()>,
    can_reset: Signal<bool>,
) -> impl IntoView {
    let message = move || match error.status {
        403 => tr("You do not have access to the system prompt."),
        404 => tr("The selected chat or prompt was not found."),
        _ => {
            let message = error.message.clone();
            trp(
                "Could not load the system prompt: {message}",
                &[("message", &message)],
            )
        }
    };
    view! {
        <div class="context-error" role="alert">
            <p class="context-error-text">{message}</p>
            <div class="context-error-actions">
                {move || {
                    can_reset
                        .get()
                        .then(|| {
                            view! {
                                <button
                                    class="context-btn"
                                    type="button"
                                    on:click=move |_| on_reset.run(())
                                >
                                    {move || tr("Default prompt")}
                                </button>
                            }
                        })
                }}
                <button
                    class="context-btn context-btn--primary"
                    type="button"
                    on:click=move |_| on_retry.run(())
                >
                    {move || tr("Retry")}
                </button>
            </div>
        </div>
    }
}

#[component]
fn Skeleton() -> impl IntoView {
    view! {
        <div
            class="context-skeleton"
            role="status"
            aria-label=move || tr("Loading the system prompt…")
        >
            <div class="context-skeleton-summary">
                <span class="context-skeleton-line"></span>
                <span class="context-skeleton-line is-short"></span>
            </div>
            <div class="context-skeleton-bar"></div>
            <div class="context-list">
                {(0..5)
                    .map(|_| {
                        view! {
                            <div class="context-row context-skeleton-row">
                                <span class="context-skeleton-line"></span>
                            </div>
                        }
                    })
                    .collect_view()}
            </div>
        </div>
    }
}

pub fn page() -> impl IntoView {
    let data = RwSignal::new(None::<Report>);
    let error = RwSignal::new(None::<HttpError>);
    let pending = RwSignal::new(false);
    let selected_chat = RwSignal::new(None::<String>);
    let reload = RwSignal::new(0u32);
    let generation = RwSignal::new(0u64);
    let alive = Alive::new();
    {
        let alive = alive.clone();
        on_cleanup(move || alive.dispose());
    }
    let expanded_parts = RwSignal::new(HashSet::<String>::new());
    let expanded_sources = RwSignal::new(HashSet::<String>::new());
    let selected_block = RwSignal::new(None::<String>);
    let schemas_open = RwSignal::new(false);
    let selected_schema = RwSignal::new(None::<String>);

    let chats = Signal::derive(move || data.get().map(|report| report.chats).unwrap_or_default());
    let selected_signal = Signal::derive(move || selected_chat.get());
    let pending_signal = Signal::derive(move || pending.get());

    let on_select = Callback::new(move |choice: Option<String>| {
        if selected_chat.get_untracked() == choice {
            return;
        }
        generation.update(|value| *value += 1);
        pending.set(true);
        selected_chat.set(choice);
        selected_block.set(None);
        selected_schema.set(None);
    });
    let retry = Callback::new(move |()| {
        generation.update(|value| *value += 1);
        pending.set(true);
        reload.update(|value| *value += 1);
    });
    let reset = Callback::new(move |()| {
        generation.update(|value| *value += 1);
        selected_block.set(None);
        selected_schema.set(None);
        if selected_chat.get_untracked().is_some() {
            pending.set(true);
            selected_chat.set(None);
        } else {
            pending.set(true);
            reload.update(|value| *value += 1);
        }
    });

    let effect_alive = alive.clone();
    Effect::new(move |_| {
        let _ = reload.get();
        let chat = selected_chat.get();
        let token = generation.get_untracked() + 1;
        generation.set(token);
        pending.set(true);
        error.set(None);
        let url = match chat {
            Some(id) => format!("{REPORT}?chatId={id}"),
            None => REPORT.to_owned(),
        };
        let alive = effect_alive.clone();
        leptos::task::spawn_local(async move {
            let result = get_with_status::<Report>(&url).await;
            if !alive.is_alive() || generation.get_untracked() != token {
                return;
            }
            match result {
                Ok(report) => {
                    data.set(Some(report));
                    error.set(None);
                }
                Err(cause) => {
                    data.set(None);
                    error.set(Some(cause));
                }
            }
            pending.set(false);
        });
    });

    view! {
        <div class="context-page" role="region" aria-label=move || tr("System prompt")>
            <header class="context-head">
                <h2 class="context-title">{move || tr("System prompt")}</h2>
                {move || {
                    if let Some(report) = data.get() {
                        if !report.chats.is_empty() {
                            return view! {
                                <ChatCombo
                                    chats=chats
                                    selected=selected_signal
                                    pending=pending_signal
                                    on_select=on_select
                                />
                            }
                                .into_any();
                        }
                        return ().into_any();
                    }
                    if error.get().is_none() {
                        view! { <div class="context-combo-skeleton" aria-hidden="true"></div> }
                            .into_any()
                    } else {
                        ().into_any()
                    }
                }}
            </header>
            {move || {
                if let Some(cause) = error.get() {
                    return view! {
                        <ErrorView
                            error=cause
                            on_retry=retry
                            on_reset=reset
                            can_reset=Signal::derive(move || selected_chat.get().is_some())
                        />
                    }
                        .into_any();
                }
                let Some(report) = data.get() else {
                    return view! { <Skeleton /> }.into_any();
                };
                let schemas = report.tool_schemas.clone();
                let has_schemas = !schemas.tools.is_empty();
                view! {
                    <div
                        class=move || {
                            if pending.get() {
                                "context-body is-pending"
                            } else {
                                "context-body"
                            }
                        }
                        aria-busy=move || pending.get().to_string()
                    >
                        <Summary report=report.clone() />
                        <CompositionBar report=report.clone() />
                        <PromptTable
                            report=report.clone()
                            expanded_parts=expanded_parts
                            expanded_sources=expanded_sources
                            selected_block=selected_block
                        />
                        {has_schemas
                            .then(|| {
                                view! {
                                    <ToolSchemasSection
                                        schemas=schemas
                                        open=schemas_open
                                        selected=selected_schema
                                    />
                                }
                            })}
                    </div>
                }
                    .into_any()
            }}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::{char_text, token_text};

    #[test]
    fn real_catalog_pluralizes_and_groups_counts() {
        icarus_panel_kit::i18n::load(include_str!("../../../locales/ru.json"));
        assert_eq!(
            char_text(1),
            "1 \u{0441}\u{0438}\u{043c}\u{0432}\u{043e}\u{043b}"
        );
        assert_eq!(
            char_text(12_480),
            "12\u{a0}480 \u{0441}\u{0438}\u{043c}\u{0432}\u{043e}\u{043b}\u{043e}\u{0432}"
        );
        assert_eq!(token_text(1), "~1 \u{0442}\u{043e}\u{043a}\u{0435}\u{043d}");
        assert_eq!(
            token_text(12_480),
            "~12\u{a0}480 \u{0442}\u{043e}\u{043a}\u{0435}\u{043d}\u{043e}\u{0432}"
        );
    }
}
