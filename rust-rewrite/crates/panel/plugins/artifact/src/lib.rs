//! Artifacts: the page that lists them and the screen that renders one with its chat.

mod schedule;
mod share;

use gloo_timers::future::TimeoutFuture;
use icarus_core::{ObjectRole, PanelItem};
use icarus_panel_kit::alive::Alive;
use icarus_panel_kit::chat::Conversation;
use icarus_panel_kit::chat_api::{update_item, ItemChangesOwned};
use icarus_panel_kit::{
    http::{get, post_json, request_json},
    i18n::{current as current_language, format_time, tr, trn},
    icons::{ArchiveIcon, MaximizeIcon, PencilIcon, ShareIcon, XIcon},
    js,
};
use leptos::ev;
use leptos::prelude::*;
use serde::Deserialize;
use wasm_bindgen::JsValue;

const DATA: &str = "/api/plugins/artifact/data";

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactView {
    item_id: String,
    chat_id: String,
    title: String,
    role: ObjectRole,
    scheduled: bool,
    archived: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct ArtifactList {
    artifacts: Vec<ArtifactView>,
}

fn artifact_tabs(scheduled: bool) -> Vec<&'static str> {
    let mut tabs = vec!["chat", "history"];
    if scheduled {
        tabs.push("schedule");
        tabs.push("runs");
    }
    tabs
}

fn open_object(item_id: &str) {
    js::go(&format!("/objects/{item_id}"), false);
}

fn artifact_card(
    artifact: ArtifactView,
    error: RwSignal<Option<String>>,
    version: RwSignal<u32>,
    alive: Alive,
) -> AnyView {
    let open_id = artifact.item_id.clone();
    let action_id = artifact.item_id.clone();
    let archived = artifact.archived;
    let alive_action = alive.clone();
    let action_label = if archived {
        tr("Restore from archive")
    } else {
        tr("Move to archive")
    };
    view! {
        <div class="artifact-card-row">
            <button
                class="artifact-card"
                type="button"
                on:click=move |_| open_object(&open_id)
            >
                <span class="artifact-card-kicker">{move || tr("HTML artifact")}</span>
                <span class="artifact-card-title">{artifact.title.clone()}</span>
            </button>
            <button
                class="artifact-card-action"
                type="button"
                title=action_label.clone()
                aria-label=action_label.clone()
                on:click=move |_| {
                    let id = action_id.clone();
                    let alive = alive_action.clone();
                    leptos::task::spawn_local(async move {
                        let changes = ItemChangesOwned {
                            archived: Some(!archived),
                            ..Default::default()
                        };
                        let result = update_item(&id, &changes).await;
                        if !alive.is_alive() {
                            return;
                        }
                        match result {
                            Ok(_) => {
                                error.set(None);
                                version.update(|value| *value += 1);
                            }
                            Err(cause) => error.set(Some(cause)),
                        }
                    });
                }
            >
                {if archived {
                    view! { <RestoreIcon /> }.into_any()
                } else {
                    view! { <ArchiveIcon /> }.into_any()
                }}
                <span>{action_label.clone()}</span>
            </button>
        </div>
    }
    .into_any()
}

pub fn page() -> impl IntoView {
    let data = RwSignal::new(None::<ArtifactList>);
    let error = RwSignal::new(None::<String>);
    let version = RwSignal::new(0u32);
    let alive = Alive::new();
    {
        let alive = alive.clone();
        on_cleanup(move || alive.dispose());
    }

    let alive_list = alive.clone();
    Effect::new(move |_| {
        let _ = version.get();
        let alive = alive_list.clone();
        leptos::task::spawn_local(async move {
            let loaded = get::<ArtifactList>(&format!("{DATA}/artifacts")).await;
            if !alive.is_alive() {
                return;
            }
            match loaded {
                Ok(list) => {
                    error.set(None);
                    data.set(Some(list));
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    let alive_create = alive.clone();
    let create = move |_| {
        let alive = alive_create.clone();
        leptos::task::spawn_local(async move {
            let created =
                post_json::<ArtifactView, _>(&format!("{DATA}/artifacts"), &serde_json::json!({}))
                    .await;
            if !alive.is_alive() {
                return;
            }
            match created {
                Ok(created) => open_object(&created.item_id),
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let alive_cards = alive.clone();
    view! {
        <div class="cap-head">
            <h2 class="cap-title">{move || tr("Artifacts")}</h2>
            <button class="cap-action" type="button" on:click=create>
                {move || tr("New artifact")}
            </button>
        </div>
        <p class="cap-lede">
            {move || {
                tr(
                    "HTML reports that live in the left panel. A chat beside each one edits it on the fly.",
                )
            }}
        </p>
        {move || {
            error
                .get()
                .map(|message| view! { <p class="admin-error" role="alert">{message}</p> })
        }}
        {move || {
            data.get()
                .map(|list| {
                    let (archived, active): (Vec<_>, Vec<_>) = list
                        .artifacts
                        .into_iter()
                        .partition(|artifact| artifact.archived);
                    let active_view = if active.is_empty() {
                        view! {
                            <div class="empty-note">{move || tr("No artifacts yet.")}</div>
                        }
                            .into_any()
                    } else {
                        view! {
                            <div class="artifact-cards">
                                {active
                                    .into_iter()
                                    .map(|artifact| {
                                        artifact_card(
                                            artifact,
                                            error,
                                            version,
                                            alive_cards.clone(),
                                        )
                                    })
                                    .collect_view()}
                            </div>
                        }
                            .into_any()
                    };
                    let archive_view = (!archived.is_empty()).then(|| {
                        view! {
                            <section class="artifact-archive">
                                <h3 class="chat-group-label">{move || tr("Archive")}</h3>
                                <div class="artifact-cards">
                                    {archived
                                        .into_iter()
                                        .map(|artifact| {
                                            artifact_card(
                                                artifact,
                                                error,
                                                version,
                                                alive_cards.clone(),
                                            )
                                        })
                                        .collect_view()}
                                </div>
                            </section>
                        }
                    });
                    view! { {active_view} {archive_view} }.into_any()
                })
        }}
    }
}

#[derive(Clone, Debug, Deserialize)]
struct History {
    versions: Vec<HistoryVersion>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct HistoryVersion {
    id: String,
    version: i32,
    title: String,
    description: String,
    author: Option<String>,
    mine: bool,
    created_at: i64,
    current: bool,
}

#[component]
fn ChatTabIcon() -> impl IntoView {
    view! {
        <svg class="od-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"></path>
        </svg>
    }
}

#[component]
fn HistoryTabIcon() -> impl IntoView {
    view! {
        <svg class="od-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M3 12a9 9 0 1 0 3-6.7"></path>
            <path d="M3 4v5h5"></path>
            <path d="M12 8v4l3 2"></path>
        </svg>
    }
}

#[component]
fn ScheduleTabIcon() -> impl IntoView {
    view! {
        <svg class="od-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <circle cx="12" cy="12" r="9"></circle>
            <path d="M12 7v5l3 2"></path>
        </svg>
    }
}

#[component]
fn RunsTabIcon() -> impl IntoView {
    view! {
        <svg class="od-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M8 6h13"></path>
            <path d="M8 12h13"></path>
            <path d="M8 18h13"></path>
            <path d="M3 6h.01"></path>
            <path d="M3 12h.01"></path>
            <path d="M3 18h.01"></path>
        </svg>
    }
}

#[component]
fn RestoreIcon() -> impl IntoView {
    view! {
        <svg class="od-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M1 4v6h6"></path>
            <path d="M3.5 15a9 9 0 1 0 2.1-9.4L1 10"></path>
        </svg>
    }
}

fn same_day(date: &js_sys::Date, other: &js_sys::Date) -> bool {
    date.get_full_year() == other.get_full_year()
        && date.get_month() == other.get_month()
        && date.get_date() == other.get_date()
}

/// "today, 14:32" / "yesterday, 18:04" / "8 December, 11:05" in the panel language.
fn format_history_time(ts: i64) -> String {
    let date = js_sys::Date::new(&JsValue::from_f64(ts as f64));
    let now = js_sys::Date::new_0();
    let time = format_time(ts);
    if same_day(&date, &now) {
        return format!("{}, {time}", tr("today"));
    }
    let yesterday = js_sys::Date::new(&JsValue::from_f64(now.get_time()));
    let day = now.get_date();
    yesterday.set_date(day.saturating_sub(1));
    if same_day(&date, &yesterday) {
        return format!("{}, {time}", tr("yesterday"));
    }
    let locale = if current_language() == "en" {
        "en-US"
    } else {
        "ru-RU"
    };
    let options =
        js_sys::JSON::parse(r#"{"day":"numeric","month":"long"}"#).unwrap_or(JsValue::NULL);
    let day = String::from(date.to_locale_date_string(locale, &options));
    format!("{day}, {time}")
}

fn history_entry(
    entry: HistoryVersion,
    selected_id: Signal<Option<String>>,
    select: Callback<HistoryVersion>,
) -> AnyView {
    let id_class = entry.id.clone();
    let id_pressed = entry.id.clone();
    let entry_select = entry.clone();
    let is_current = entry.current;
    let version = format!("v{}", entry.version);
    let title = entry.title;
    let description = entry.description;
    let author = if entry.mine {
        tr("You")
    } else {
        entry.author.unwrap_or_else(|| "Icarus".to_owned())
    };
    let time = format_history_time(entry.created_at);
    view! {
        <li class=move || {
            let viewing = selected_id.get().as_deref() == Some(id_class.as_str());
            if is_current {
                if viewing {
                    "history-item is-current is-viewing"
                } else {
                    "history-item is-current"
                }
            } else if viewing {
                "history-item is-viewing"
            } else {
                "history-item"
            }
        }>
            <button
                class="history-item-select"
                type="button"
                data-history-action="view"
                aria-pressed=move || {
                    let viewing = selected_id.get().as_deref() == Some(id_pressed.as_str());
                    (viewing || (is_current && selected_id.get().is_none())).to_string()
                }
                on:click=move |_| select.run(entry_select.clone())
            >
                <span class="history-item-top">
                    <span class="history-version">{version}</span>
                    <span class="history-item-title">{title}</span>
                    {is_current
                        .then(|| {
                            view! {
                                <span class="history-badge">{move || tr("Current")}</span>
                            }
                        })}
                </span>
                <span class="history-desc">{description}</span>
                <span class="history-meta">
                    <span>{author}</span>
                    <span>{time}</span>
                </span>
            </button>
        </li>
    }
    .into_any()
}

/// The artifact screen: the rendered document on the left and the chat that edits it on the
/// right. The chat is the same [`Conversation`] the main screen mounts; it is hidden from the
/// sidebar because the artifact plugin created it that way.
pub fn object(item: PanelItem) -> AnyView {
    let id = item.id.clone();
    let panel_item_id = StoredValue::new(item.id.clone());
    let save_id = item.id.clone();
    let share_id = item.id.clone();
    let history_id = item.id.clone();
    let restore_id = item.id.clone();
    let view_id = item.id.clone();
    let page = format!("{DATA}/artifacts/{id}/page");
    let fullscreen_page = page.clone();
    let fullscreen_id = item.id.clone();
    let data = RwSignal::new(None::<ArtifactView>);
    let error = RwSignal::new(None::<String>);
    let version = RwSignal::new(0u32);
    let discuss = RwSignal::new(false);
    let tab = RwSignal::new("chat");
    let share_open = RwSignal::new(false);
    let can_write =
        Signal::derive(move || data.get().is_some_and(|artifact| artifact.role.can_write()));
    let can_share =
        Signal::derive(move || data.get().is_some_and(|artifact| artifact.role.can_share()));
    let read_only = Signal::derive(move || !can_write.get());
    let history_data = RwSignal::new(None::<History>);
    let history_error = RwSignal::new(None::<String>);
    let history_reload = RwSignal::new(0u32);
    let viewing = RwSignal::new(None::<HistoryVersion>);
    let selected_id = Signal::derive(move || viewing.get().map(|version| version.id));
    let confirm = RwSignal::new(None::<String>);
    let restore_pending = RwSignal::new(false);
    let toast = RwSignal::new(None::<String>);
    let toast_seq = RwSignal::new(0u32);
    let frame = NodeRef::<leptos::html::Iframe>::new();
    let history_ref = NodeRef::<leptos::html::Div>::new();
    let chat_tab_ref = NodeRef::<leptos::html::Button>::new();
    let history_tab_ref = NodeRef::<leptos::html::Button>::new();
    let schedule_tab_ref = NodeRef::<leptos::html::Button>::new();
    let runs_tab_ref = NodeRef::<leptos::html::Button>::new();
    // Memo, not Signal::derive: a data reload must not re-run the `then` view and rebuild
    // RunsPanel, which would drop the selected run chat back to the run list.
    let scheduled = Memo::new(move |_| data.get().is_some_and(|artifact| artifact.scheduled));
    let alive = Alive::new();
    {
        let alive = alive.clone();
        on_cleanup(move || alive.dispose());
    }
    let alive_detail = alive.clone();
    let alive_history = alive.clone();
    let alive_restore = alive.clone();
    let alive_toast = alive.clone();

    Effect::new(move |_| {
        let _ = version.get();
        let id = id.clone();
        let alive = alive_detail.clone();
        leptos::task::spawn_local(async move {
            let loaded = get::<ArtifactView>(&format!("{DATA}/artifacts/{id}")).await;
            if !alive.is_alive() {
                return;
            }
            match loaded {
                Ok(artifact) => {
                    error.set(None);
                    data.set(Some(artifact));
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    Effect::new(move |_| {
        if !discuss.get() || tab.get() != "history" {
            return;
        }
        let _ = history_reload.get();
        let id = history_id.clone();
        let alive = alive_history.clone();
        leptos::task::spawn_local(async move {
            let loaded = get::<History>(&format!("{DATA}/artifacts/{id}/history")).await;
            if !alive.is_alive() {
                return;
            }
            match loaded {
                Ok(loaded) => {
                    let stale = viewing.get_untracked().is_some_and(|version| {
                        !loaded.versions.iter().any(|entry| entry.id == version.id)
                    });
                    if stale {
                        viewing.set(None);
                        confirm.set(None);
                    }
                    history_error.set(None);
                    history_data.set(Some(loaded));
                }
                Err(cause) => history_error.set(Some(cause)),
            }
        });
    });

    let refresh = Callback::new(move |_| {
        version.update(|value| *value += 1);
        history_reload.update(|value| *value += 1);
    });

    let select_version = Callback::new(move |entry: HistoryVersion| {
        confirm.set(None);
        if entry.current {
            viewing.set(None);
        } else {
            viewing.set(Some(entry));
        }
    });

    let restore = Callback::new(move |version_id: String| {
        if restore_pending.get_untracked() {
            return;
        }
        restore_pending.set(true);
        let id = restore_id.clone();
        let alive = alive_restore.clone();
        let alive_toast = alive_toast.clone();
        leptos::task::spawn_local(async move {
            let restored = post_json::<ArtifactView, _>(
                &format!("{DATA}/artifacts/{id}/history/restore"),
                &serde_json::json!({ "versionId": version_id }),
            )
            .await;
            if !alive.is_alive() {
                return;
            }
            restore_pending.set(false);
            match restored {
                Ok(restored) => {
                    viewing.set(None);
                    confirm.set(None);
                    history_error.set(None);
                    error.set(None);
                    data.set(Some(restored));
                    version.update(|value| *value += 1);
                    history_reload.update(|value| *value += 1);
                    toast.set(Some(tr("Version restored")));
                    let seq = toast_seq.get_untracked() + 1;
                    toast_seq.set(seq);
                    let alive = alive_toast.clone();
                    leptos::task::spawn_local(async move {
                        TimeoutFuture::new(2400).await;
                        if alive.is_alive() && toast_seq.get_untracked() == seq {
                            toast.set(None);
                        }
                    });
                }
                Err(cause) => history_error.set(Some(cause)),
            }
        });
    });

    let set_tab = Callback::new(move |next: &'static str| {
        tab.set(next);
        confirm.set(None);
        if next == "chat" {
            viewing.set(None);
        }
        if next == "history" {
            history_reload.update(|value| *value += 1);
            if let Some(panel) = history_ref.get() {
                panel.set_scroll_top(0);
            }
        }
    });

    let on_tab_key = Callback::new(move |event: web_sys::KeyboardEvent| {
        let order = artifact_tabs(scheduled.get_untracked());
        let current = order
            .iter()
            .position(|value| *value == tab.get_untracked())
            .unwrap_or(0);
        let key = event.key();
        let next = match key.as_str() {
            "ArrowLeft" => Some(order[(current + order.len() - 1) % order.len()]),
            "ArrowRight" => Some(order[(current + 1) % order.len()]),
            "Home" => Some(order[0]),
            "End" => Some(order[order.len() - 1]),
            _ => None,
        };
        let Some(next) = next else {
            return;
        };
        event.prevent_default();
        set_tab.run(next);
        let target = match next {
            "history" => history_tab_ref.get(),
            "schedule" => schedule_tab_ref.get(),
            "runs" => runs_tab_ref.get(),
            _ => chat_tab_ref.get(),
        };
        if let Some(button) = target {
            let _ = button.focus();
        }
    });

    let notify_editing = Callback::new(move |enabled: bool| {
        let Some(iframe) = frame.get_untracked() else {
            return;
        };
        let Some(window) = iframe.content_window() else {
            return;
        };
        let message = js_sys::Object::new();
        let _ = js_sys::Reflect::set(
            &message,
            &JsValue::from_str("type"),
            &JsValue::from_str("icarus:artifact-editing"),
        );
        let _ = js_sys::Reflect::set(
            &message,
            &JsValue::from_str("enabled"),
            &JsValue::from_bool(enabled),
        );
        let _ = window.post_message(&message.into(), "*");
    });
    Effect::new(move |_| {
        notify_editing
            .run(discuss.get() && can_write.get() && tab.get() == "chat" && viewing.get().is_none())
    });

    let message = window_event_listener(ev::message, move |event: web_sys::MessageEvent| {
        if !can_write.get_untracked()
            || tab.get_untracked() != "chat"
            || viewing.get_untracked().is_some()
        {
            return;
        }
        let data = event.data();
        let kind = js_sys::Reflect::get(&data, &JsValue::from_str("type"))
            .ok()
            .and_then(|value| value.as_string());
        if kind.as_deref() != Some("icarus:artifact-html") {
            return;
        }
        let Some(html) = js_sys::Reflect::get(&data, &JsValue::from_str("html"))
            .ok()
            .and_then(|value| value.as_string())
        else {
            return;
        };
        let id = save_id.clone();
        leptos::task::spawn_local(async move {
            let saved = request_json::<ArtifactView, _>(
                "PATCH",
                &format!("{DATA}/artifacts/{id}"),
                &serde_json::json!({ "html": html }),
            )
            .await;
            match saved {
                Ok(_) => {
                    error.set(None);
                    history_reload.update(|value| *value += 1);
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });
    on_cleanup(move || message.remove());

    view! {
        <div class="artifact-workspace" id="artifactView">
            <div class="artifact-pane">
                {move || {
                    error
                        .get()
                        .map(|message| {
                            view! { <p class="admin-error" role="alert">{message}</p> }
                        })
                }}
                <div
                    class="artifact-preview-bar"
                    hidden=move || viewing.get().is_none()
                >
                    <div class="artifact-preview-row">
                        <div class="artifact-preview-info">
                            <span class="artifact-preview-version">
                                {move || {
                                    viewing
                                        .get()
                                        .map(|version| format!("v{}", version.version))
                                        .unwrap_or_default()
                                }}
                            </span>
                            <span class="artifact-preview-label">
                                {move || tr("Viewing an older version")}
                            </span>
                            <span class="artifact-preview-title">
                                {move || {
                                    viewing
                                        .get()
                                        .map(|version| version.title)
                                        .unwrap_or_default()
                                }}
                            </span>
                        </div>
                        <div class="artifact-preview-actions">
                            <button
                                class="history-restore-btn"
                                type="button"
                                data-history-action="back"
                                on:click=move |_| {
                                    confirm.set(None);
                                    viewing.set(None);
                                }
                            >
                                {move || tr("Back to current")}
                            </button>
                            {move || {
                                if !can_write.get() {
                                    return ().into_any();
                                }
                                let Some(selected) = viewing.get() else {
                                    return ().into_any();
                                };
                                if confirm.get().as_deref() == Some(selected.id.as_str()) {
                                    return ().into_any();
                                }
                                let id = selected.id.clone();
                                view! {
                                    <button
                                        class="history-restore-btn"
                                        type="button"
                                        data-history-action="restore"
                                        on:click=move |_| confirm.set(Some(id.clone()))
                                    >
                                        <RestoreIcon />
                                        <span>{move || tr("Restore version")}</span>
                                    </button>
                                }
                                    .into_any()
                            }}
                        </div>
                    </div>
                    {move || {
                        if !can_write.get() {
                            return ().into_any();
                        }
                        let Some(selected) = viewing.get() else {
                            return ().into_any();
                        };
                        if confirm.get().as_deref() != Some(selected.id.as_str()) {
                            return ().into_any();
                        }
                        let id = selected.id.clone();
                        view! {
                            <div class="history-confirm artifact-preview-confirm">
                                <p class="history-confirm-text">
                                    {move || {
                                        tr(
                                            "Restore this version? The current version will stay in history.",
                                        )
                                    }}
                                </p>
                                <div class="history-confirm-actions">
                                    <button
                                        class="history-confirm-btn is-primary"
                                        type="button"
                                        data-history-action="confirm"
                                        disabled=move || restore_pending.get()
                                        on:click=move |_| restore.run(id.clone())
                                    >
                                        {move || tr("Restore version")}
                                    </button>
                                    <button
                                        class="history-confirm-btn"
                                        type="button"
                                        data-history-action="cancel"
                                        disabled=move || restore_pending.get()
                                        on:click=move |_| confirm.set(None)
                                    >
                                        {move || tr("Cancel")}
                                    </button>
                                </div>
                            </div>
                        }
                            .into_any()
                    }}
                </div>
                <div class="artifact-scroll">
                    <iframe
                        node_ref=frame
                        class="artifact-frame"
                        title=move || {
                            data.get()
                                .map(|data| data.title)
                                .unwrap_or_else(|| tr("Artifact"))
                        }
                        sandbox="allow-scripts"
                        src=move || {
                            match viewing.get() {
                                Some(selected) => {
                                    let id = view_id.clone();
                                    format!(
                                        "{DATA}/artifacts/{id}/history/{}/page",
                                        selected.id
                                    )
                                }
                                None => format!("{page}?v={}", version.get()),
                            }
                        }
                        on:load=move |_| {
                            notify_editing
                                .run(
                                    discuss.get_untracked() && can_write.get_untracked()
                                        && tab.get_untracked() == "chat"
                                        && viewing.get_untracked().is_none(),
                                )
                        }
                    ></iframe>
                </div>
                <div class="artifact-fabs">
                    <a
                        class="edit-fab artifact-fullscreen"
                        href=move || {
                            match viewing.get() {
                                Some(selected) => {
                                    format!(
                                        "{DATA}/artifacts/{fullscreen_id}/history/{}/page",
                                        selected.id
                                    )
                                }
                                None => format!("{fullscreen_page}?v={}", version.get()),
                            }
                        }
                        target="_blank"
                        rel="noopener"
                        aria-label=move || tr("Open in full screen")
                        title=move || tr("Open in full screen")
                    >
                        <span class="edit-fab-icon" aria-hidden="true">
                            <MaximizeIcon />
                        </span>
                    </a>
                    <button
                        class="edit-fab"
                        type="button"
                        aria-label=move || tr("Edit with chat")
                        title=move || tr("Edit with chat")
                        hidden=move || discuss.get() || !can_write.get() || viewing.get().is_some()
                        on:click=move |_| {
                            viewing.set(None);
                            tab.set("chat");
                            discuss.set(true)
                        }
                    >
                        <span class="edit-fab-icon" aria-hidden="true">
                            <PencilIcon />
                        </span>
                    </button>
                </div>
            </div>
            {move || {
                discuss
                    .get()
                    .then(|| {
                        let chat = Signal::derive(move || data.get().map(|data| data.chat_id));
                        view! {
                            <aside class="discuss" aria-label=move || tr("Artifact chat")>
                                <div class="discuss-head">
                                    <div class="discuss-tools">
                                        <div
                                            class="discuss-tabs"
                                            role="tablist"
                                            aria-label=move || tr("Panel mode")
                                        >
                                            <button
                                                node_ref=chat_tab_ref
                                                class=move || {
                                                    if tab.get() == "chat" {
                                                        "discuss-tab is-active"
                                                    } else {
                                                        "discuss-tab"
                                                    }
                                                }
                                                type="button"
                                                id="discussTabChat"
                                                role="tab"
                                                aria-selected=move || {
                                                    (tab.get() == "chat").to_string()
                                                }
                                                aria-controls="discussThread"
                                                aria-label=move || tr("Chat")
                                                title=move || tr("Chat")
                                                tabindex=move || {
                                                    if tab.get() == "chat" { "0" } else { "-1" }
                                                }
                                                on:click=move |_| set_tab.run("chat")
                                                on:keydown=move |event| on_tab_key.run(event)
                                            >
                                                <ChatTabIcon />
                                            </button>
                                            <button
                                                node_ref=history_tab_ref
                                                class=move || {
                                                    if tab.get() == "history" {
                                                        "discuss-tab is-active"
                                                    } else {
                                                        "discuss-tab"
                                                    }
                                                }
                                                type="button"
                                                id="discussTabHistory"
                                                role="tab"
                                                aria-selected=move || {
                                                    (tab.get() == "history").to_string()
                                                }
                                                aria-controls="discussHistory"
                                                aria-label=move || tr("History")
                                                title=move || tr("History")
                                                tabindex=move || {
                                                    if tab.get() == "history" {
                                                        "0"
                                                    } else {
                                                        "-1"
                                                    }
                                                }
                                                on:click=move |_| set_tab.run("history")
                                                on:keydown=move |event| on_tab_key.run(event)
                                            >
                                                <HistoryTabIcon />
                                            </button>
                                            {move || {
                                                scheduled
                                                    .get()
                                                    .then(|| {
                                                        view! {
                                                            <button
                                                                node_ref=schedule_tab_ref
                                                                class=move || {
                                                                    if tab.get() == "schedule" {
                                                                        "discuss-tab is-active"
                                                                    } else {
                                                                        "discuss-tab"
                                                                    }
                                                                }
                                                                type="button"
                                                                id="discussTabSchedule"
                                                                role="tab"
                                                                aria-selected=move || {
                                                                    (tab.get() == "schedule").to_string()
                                                                }
                                                                aria-controls="discussSchedule"
                                                                aria-label=move || tr("Schedule")
                                                                title=move || tr("Schedule")
                                                                tabindex=move || {
                                                                    if tab.get() == "schedule" {
                                                                        "0"
                                                                    } else {
                                                                        "-1"
                                                                    }
                                                                }
                                                                on:click=move |_| set_tab.run("schedule")
                                                                on:keydown=move |event| on_tab_key.run(event)
                                                            >
                                                                <ScheduleTabIcon />
                                                            </button>
                                                        }
                                                    })
                                            }}
                                            {move || {
                                                scheduled
                                                    .get()
                                                    .then(|| {
                                                        view! {
                                                            <button
                                                                node_ref=runs_tab_ref
                                                                class=move || {
                                                                    if tab.get() == "runs" {
                                                                        "discuss-tab is-active"
                                                                    } else {
                                                                        "discuss-tab"
                                                                    }
                                                                }
                                                                type="button"
                                                                id="discussTabRuns"
                                                                role="tab"
                                                                aria-selected=move || {
                                                                    (tab.get() == "runs").to_string()
                                                                }
                                                                aria-controls="discussRuns"
                                                                aria-label=move || tr("Runs")
                                                                title=move || tr("Runs")
                                                                tabindex=move || {
                                                                    if tab.get() == "runs" {
                                                                        "0"
                                                                    } else {
                                                                        "-1"
                                                                    }
                                                                }
                                                                on:click=move |_| set_tab.run("runs")
                                                                on:keydown=move |event| on_tab_key.run(event)
                                                            >
                                                                <RunsTabIcon />
                                                            </button>
                                                        }
                                                    })
                                            }}
                                        </div>
                                        {move || {
                                            can_share
                                                .get()
                                                .then(|| {
                                                    view! {
                                                        <button
                                                            class="icon-btn discuss-share"
                                                            type="button"
                                                            aria-label=move || tr("Share artifact")
                                                            title=move || tr("Share")
                                                            aria-haspopup="dialog"
                                                            on:click=move |_| share_open.set(true)
                                                        >
                                                            <ShareIcon />
                                                        </button>
                                                    }
                                                })
                                        }}
                                        <button
                                            class="icon-btn discuss-close"
                                            type="button"
                                            aria-label=move || tr("Hide the chat")
                                            on:click=move |_| {
                                                tab.set("chat");
                                                confirm.set(None);
                                                viewing.set(None);
                                                discuss.set(false);
                                            }
                                        >
                                            <XIcon />
                                        </button>
                                    </div>
                                </div>
                                <div
                                    class="discuss-chat-pane"
                                    hidden=move || tab.get() != "chat"
                                >
                                    <Conversation
                                        chat_id=chat
                                        on_changed=refresh
                                        side=true
                                        read_only=read_only
                                        visible=Signal::derive(move || tab.get() == "chat")
                                    />
                                </div>
                                <div
                                    class="discuss-history"
                                    id="discussHistory"
                                    role="tabpanel"
                                    aria-labelledby="discussTabHistory"
                                    node_ref=history_ref
                                    hidden=move || tab.get() != "history"
                                >
                                    {move || {
                                        history_error
                                            .get()
                                            .map(|message| {
                                                view! {
                                                    <p class="admin-error" role="alert">
                                                        {message}
                                                    </p>
                                                }
                                            })
                                    }}
                                    <div class="history-head">
                                        <h2 class="history-title">
                                            {move || tr("Change history")}
                                        </h2>
                                        <p class="history-sub">
                                            {move || {
                                                let count = history_data
                                                    .get()
                                                    .map(|history| history.versions.len())
                                                    .unwrap_or(0);
                                                format!(
                                                    "{} · {}",
                                                    trn("{count} version", "{count} versions", count),
                                                    tr("current highlighted"),
                                                )
                                            }}
                                        </p>
                                    </div>
                                    {move || {
                                        let Some(history) = history_data.get() else {
                                            return ().into_any();
                                        };
                                        if history.versions.is_empty() {
                                            return view! {
                                                <div class="history-empty">
                                                    <span aria-hidden="true">
                                                        <HistoryTabIcon />
                                                    </span>
                                                    <p class="history-empty-title">
                                                        {move || tr("No versions yet")}
                                                    </p>
                                                    <p class="history-empty-text">
                                                        {move || {
                                                            tr(
                                                                "The first version will appear here as soon as you change the artifact.",
                                                            )
                                                        }}
                                                    </p>
                                                </div>
                                            }
                                                .into_any();
                                        }
                                        view! {
                                            <ol class="history-list">
                                                {history
                                                    .versions
                                                    .into_iter()
                                                    .map(|entry| {
                                                        history_entry(
                                                            entry,
                                                            selected_id,
                                                            select_version,
                                                        )
                                                    })
                                                    .collect_view()}
                                            </ol>
                                        }
                                            .into_any()
                                    }}
                                </div>
                                {move || {
                                    scheduled
                                        .get()
                                        .then(move || {
                                            view! {
                                                <div
                                                    class="discuss-history schedule-pane"
                                                    id="discussSchedule"
                                                    role="tabpanel"
                                                    aria-labelledby="discussTabSchedule"
                                                    hidden=move || tab.get() != "schedule"
                                                >
                                                    <schedule::SchedulePanel
                                                        item_id=panel_item_id.get_value()
                                                        can_write=can_write
                                                        on_changed=refresh
                                                    />
                                                </div>
                                            }
                                        })
                                }}
                                {move || {
                                    scheduled
                                        .get()
                                        .then(move || {
                                            let item_id = panel_item_id.get_value();
                                            view! {
                                                <div
                                                    class="discuss-runs-pane"
                                                    id="discussRuns"
                                                    role="tabpanel"
                                                    aria-labelledby="discussTabRuns"
                                                    hidden=move || tab.get() != "runs"
                                                >
                                                    <schedule::RunsPanel
                                                        item_id=item_id
                                                        visible=Signal::derive(move || tab.get() == "runs")
                                                        reload=Signal::derive(move || version.get())
                                                        on_changed=refresh
                                                    />
                                                </div>
                                            }
                                        })
                                }}
                            </aside>
                        }
                    })
            }}
            <share::ShareDialog item_id=share_id open=share_open />
        </div>
        <div
            class="od-toast"
            role="status"
            aria-live="polite"
            hidden=move || toast.get().is_none()
        >
            {move || toast.get().unwrap_or_default()}
        </div>
    }
    .into_any()
}

#[cfg(test)]
mod tests {
    use super::artifact_tabs;

    #[test]
    fn ordinary_artifacts_have_only_chat_and_history_tabs() {
        assert_eq!(artifact_tabs(false), vec!["chat", "history"]);
    }

    #[test]
    fn scheduled_artifacts_add_schedule_and_runs_tabs() {
        assert_eq!(
            artifact_tabs(true),
            vec!["chat", "history", "schedule", "runs"]
        );
    }
}
