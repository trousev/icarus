//! The WebSearch page: two provider rotations, their drag-and-drop order, their keys and their
//! health.
//!
//! The server owns the access check and the catalog. The page edits the rotation it is given and
//! never decides on its own what a provider may do.

use std::{collections::BTreeMap, time::Duration};

use icarus_panel_kit::{
    http::{get, request_json, send},
    i18n::{tr, trn, trp},
    js,
};
use leptos::leptos_dom::helpers::set_interval_with_handle;
use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;
use wasm_bindgen::JsCast;

const DATA: &str = "/api/plugins/websearch/data";

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Overview {
    tasks: Vec<Task>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Task {
    id: String,
    #[serde(default)]
    sticky: Option<String>,
    providers: Vec<ProviderRow>,
    available: Vec<Choice>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct ProviderRow {
    id: String,
    name: String,
    description: String,
    priority: String,
    fields: Vec<Field>,
    status: Status,
    usage: Usage,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Field {
    name: String,
    label: String,
    hint: Option<String>,
    required: bool,
    masked: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Status {
    kind: String,
    until: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct Usage {
    ok: i32,
    fail: i32,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Choice {
    id: String,
    name: String,
    description: String,
    keyless: bool,
    fields: Vec<FieldDef>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct FieldDef {
    name: String,
    label: String,
    required: bool,
    masked: bool,
    #[serde(default)]
    hint: Option<String>,
}

impl Choice {
    fn from_row(row: &ProviderRow) -> Self {
        Self {
            id: row.id.clone(),
            name: row.name.clone(),
            description: row.description.clone(),
            keyless: row.fields.is_empty(),
            fields: row
                .fields
                .iter()
                .map(|field| FieldDef {
                    name: field.name.clone(),
                    label: field.label.clone(),
                    required: field.required,
                    masked: field.masked,
                    hint: field.hint.clone(),
                })
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Draft {
    task: String,
    provider: String,
    existing: bool,
    priority: String,
}

#[derive(Clone, Debug, Deserialize)]
struct CheckResponse {
    ok: bool,
    ms: i64,
    results: Option<usize>,
    chars: Option<usize>,
    error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
struct OrderInput {
    task: String,
    providers: Vec<String>,
}

fn priority_label(value: &str) -> String {
    match value {
        "high" => tr("Maximum"),
        "low" => tr("Minimum"),
        _ => tr("Default"),
    }
}

fn priority_key(value: &str) -> &'static str {
    match value {
        "high" => "high",
        "low" => "low",
        _ => "default",
    }
}

fn task_title(task: &str) -> String {
    if task == "search" {
        tr("Search")
    } else {
        tr("Page reading")
    }
}

fn task_description(task: &str) -> String {
    if task == "search" {
        tr("Finds links and snippets for a query.")
    } else {
        tr("Loads a page and extracts its text for the answer.")
    }
}

fn add_label(task: &str) -> String {
    if task == "search" {
        tr("Add a search provider")
    } else {
        tr("Add a page-reading provider")
    }
}

fn format_clock(left_ms: f64) -> String {
    let total_minutes = (left_ms / 60_000.0).ceil().max(0.0) as u64;
    format!("{}:{:02}", total_minutes / 60, total_minutes % 60)
}

/// The sticky default: the one the router keeps until it is banned. Until a first success it is
/// the first default on the page. This is the only row that gets the "Selected" marker; a
/// quarantine or a broken key is a separate health badge.
fn selected_provider(providers: &[ProviderRow], sticky: Option<&str>) -> Option<String> {
    let defaults: Vec<&ProviderRow> = providers
        .iter()
        .filter(|row| row.priority == "default")
        .collect();
    sticky
        .and_then(|id| defaults.iter().find(|row| row.id == id))
        .or_else(|| defaults.first())
        .map(|row| row.id.clone())
}

/// The status the row shows right now. A quarantine that has run out is active again even before
/// the server is asked to refresh.
fn status_label(status: &Status, now: f64) -> (String, Option<String>) {
    if status.kind == "broken" {
        return ("broken".to_owned(), Some(tr("Key broken")));
    }
    if status.kind == "quarantine" {
        if let Some(until) = status.until.as_deref() {
            let at = js_sys::Date::parse(until);
            if !at.is_nan() && at > now {
                return (
                    "quarantine".to_owned(),
                    Some(trp(
                        "Quarantine ({time} left)",
                        &[("time", &format_clock(at - now))],
                    )),
                );
            }
        }
    }
    ("active".to_owned(), None)
}

/// A secret's label comes from the server catalog, so it is translated by its English source.
fn field_label(label: &str) -> String {
    match label {
        "API key" => tr("API key"),
        "API token" => tr("API token"),
        "Account ID" => tr("Account ID"),
        other => other.to_owned(),
    }
}

fn key_meta(row: &ProviderRow) -> String {
    if row.fields.is_empty() {
        return tr("No key needed");
    }
    if row
        .fields
        .iter()
        .any(|field| field.required && field.hint.is_none())
    {
        return tr("Key required");
    }
    let saved: Vec<String> = row
        .fields
        .iter()
        .filter_map(|field| {
            let hint = field.hint.as_ref()?;
            let masked = format!("•••• {hint}");
            Some(if row.fields.len() == 1 {
                trp("Key {hint}", &[("hint", &masked)])
            } else {
                format!("{} {masked}", field_label(&field.label))
            })
        })
        .collect();
    if saved.is_empty() {
        tr("Key required")
    } else {
        saved.join(" · ")
    }
}

fn usage_text(usage: &Usage) -> String {
    let ok = trn(
        "{count} success",
        "{count} successes",
        usage.ok.max(0) as usize,
    );
    let fail = trn(
        "{count} failure",
        "{count} failures",
        usage.fail.max(0) as usize,
    );
    trp("Last 7 days: {ok}, {fail}", &[("ok", &ok), ("fail", &fail)])
}

fn drop_after(event: &web_sys::DragEvent) -> bool {
    let Some(target) = event.current_target() else {
        return false;
    };
    let Ok(element) = target.dyn_into::<web_sys::Element>() else {
        return false;
    };
    let rect = element.get_bounding_client_rect();
    (f64::from(event.client_y()) - rect.top()) > rect.height() / 2.0
}

#[component]
fn GripIcon() -> impl IntoView {
    view! {
        <svg viewBox="0 0 24 24" fill="currentColor" stroke="none" aria-hidden="true">
            <circle cx="9" cy="6" r="1.7"></circle>
            <circle cx="15" cy="6" r="1.7"></circle>
            <circle cx="9" cy="12" r="1.7"></circle>
            <circle cx="15" cy="12" r="1.7"></circle>
            <circle cx="9" cy="18" r="1.7"></circle>
            <circle cx="15" cy="18" r="1.7"></circle>
        </svg>
    }
}

fn remove_icon() -> impl IntoView {
    view! {
        <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" aria-hidden="true">
            <path d="M5 5l10 10M15 5 5 15"></path>
        </svg>
    }
}

fn add_icon() -> impl IntoView {
    view! {
        <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" aria-hidden="true">
            <path d="M10 4.5v11M4.5 10h11"></path>
        </svg>
    }
}

pub fn page() -> impl IntoView {
    let data = RwSignal::new(None::<Overview>);
    let error = RwSignal::new(None::<String>);
    let editing = RwSignal::new(None::<Draft>);
    let version = RwSignal::new(0u32);
    let now = RwSignal::new(js_sys::Date::now());
    let dragged = RwSignal::new(None::<(String, String)>);
    let drop_target = RwSignal::new(None::<(String, String, bool)>);

    Effect::new(move |_| {
        let _ = version.get();
        leptos::task::spawn_local(async move {
            match get::<Overview>(&format!("{DATA}/overview")).await {
                Ok(overview) => {
                    data.set(Some(overview));
                    error.set(None);
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    let handle =
        set_interval_with_handle(move || now.set(js_sys::Date::now()), Duration::from_secs(1)).ok();
    on_cleanup(move || {
        if let Some(handle) = handle {
            handle.clear();
        }
    });

    let refresh = Callback::new(move |_| {
        editing.set(None);
        version.update(|value| *value += 1);
    });
    let cancel = Callback::new(move |_| {
        editing.set(None);
        version.update(|value| *value += 1);
    });

    view! {
        <div class="cap-head">
            <h2 class="cap-title">{move || tr("WebSearch")}</h2>
            <p class="cap-desc">
                {move || tr("A hub for web search and page-reading providers.")}
            </p>
        </div>
        {move || {
            error
                .get()
                .map(|message| view! { <p class="admin-error" role="alert">{message}</p> })
        }}
        {move || {
            data.get()
                .map(|overview| {
                    overview
                        .tasks
                        .into_iter()
                        .map(|task| {
                            view! {
                                <TaskBlock
                                    task=task
                                    editing=editing
                                    now=now
                                    dragged=dragged
                                    drop_target=drop_target
                                    error=error
                                    on_saved=refresh
                                    on_cancel=cancel
                                />
                            }
                        })
                        .collect_view()
                })
        }}
    }
}

#[component]
fn TaskBlock(
    task: Task,
    editing: RwSignal<Option<Draft>>,
    now: RwSignal<f64>,
    dragged: RwSignal<Option<(String, String)>>,
    drop_target: RwSignal<Option<(String, String, bool)>>,
    error: RwSignal<Option<String>>,
    on_saved: Callback<()>,
    on_cancel: Callback<()>,
) -> impl IntoView {
    let task_id = task.id.clone();
    let task_for_editor = task.id.clone();
    let providers = task.providers.clone();
    let sticky = task.sticky.clone();
    let available = task.available.clone();
    let has_rows = !providers.is_empty();
    let has_available = !available.is_empty();

    let remove = Callback::new(move |(task, provider): (String, String)| {
        leptos::task::spawn_local(async move {
            match send("DELETE", &format!("{DATA}/providers/{task}/{provider}")).await {
                Ok(()) => on_saved.run(()),
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    let reorder = Callback::new(move |input: OrderInput| {
        leptos::task::spawn_local(async move {
            match request_json::<serde_json::Value, _>("PUT", &format!("{DATA}/order"), &input)
                .await
            {
                Ok(_) => on_saved.run(()),
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    let open_new = {
        let task_id = task.id.clone();
        let available = task.available.clone();
        Callback::new(move |_| {
            if let Some(first) = available.first() {
                editing.set(Some(Draft {
                    task: task_id.clone(),
                    provider: first.id.clone(),
                    existing: false,
                    priority: "default".to_owned(),
                }));
            }
        })
    };

    let rows = providers
        .clone()
        .into_iter()
        .map(|row| {
            let row_id = row.id.clone();
            let row_priority = row.priority.clone();
            let providers = providers.clone();
            let task_id = task_id.clone();
            let open = {
                let draft = Draft {
                    task: task_id.clone(),
                    provider: row_id.clone(),
                    existing: true,
                    priority: row.priority.clone(),
                };
                Callback::new(move |_| editing.set(Some(draft.clone())))
            };
            let drag_start = {
                let task_id = task_id.clone();
                let row_id = row_id.clone();
                move |event: web_sys::DragEvent| {
                    if let Some(transfer) = event.data_transfer() {
                        transfer.set_effect_allowed("move");
                        let _ = transfer.set_data("text/plain", &row_id);
                    }
                    dragged.set(Some((task_id.clone(), row_id.clone())));
                }
            };
            let drag_end = move |_| {
                dragged.set(None);
                drop_target.set(None);
            };
            let drag_over = {
                let task_id = task_id.clone();
                let row_id = row_id.clone();
                let row_priority = row_priority.clone();
                let providers = providers.clone();
                move |event: web_sys::DragEvent| {
                    let Some((drag_task, drag_provider)) = dragged.get() else {
                        return;
                    };
                    if drag_task != task_id || drag_provider == row_id {
                        return;
                    }
                    let same_priority = providers
                        .iter()
                        .find(|row| row.id == drag_provider)
                        .is_some_and(|row| row.priority == row_priority);
                    if !same_priority {
                        return;
                    }
                    event.prevent_default();
                    if let Some(transfer) = event.data_transfer() {
                        transfer.set_drop_effect("move");
                    }
                    drop_target.set(Some((task_id.clone(), row_id.clone(), drop_after(&event))));
                }
            };
            let drag_leave = {
                let task_id = task_id.clone();
                let row_id = row_id.clone();
                move |event: web_sys::DragEvent| {
                    if js::related_target_inside(&event) {
                        return;
                    }
                    if drop_target
                        .get()
                        .is_some_and(|(task, provider, _)| task == task_id && provider == row_id)
                    {
                        drop_target.set(None);
                    }
                }
            };
            let drop = {
                let task_id = task_id.clone();
                let row_id = row_id.clone();
                let providers = providers.clone();
                move |event: web_sys::DragEvent| {
                    event.prevent_default();
                    let Some((drag_task, drag_provider)) = dragged.get() else {
                        return;
                    };
                    if drag_task != task_id {
                        return;
                    }
                    let after = drop_target
                        .get()
                        .filter(|(task, provider, _)| task == &task_id && provider == &row_id)
                        .map(|(_, _, after)| after)
                        .unwrap_or_else(|| drop_after(&event));
                    let mut ids: Vec<String> = providers.iter().map(|row| row.id.clone()).collect();
                    let Some(from) = ids.iter().position(|id| id == &drag_provider) else {
                        return;
                    };
                    ids.remove(from);
                    let Some(target) = ids.iter().position(|id| id == &row_id) else {
                        return;
                    };
                    ids.insert(if after { target + 1 } else { target }, drag_provider);
                    dragged.set(None);
                    drop_target.set(None);
                    reorder.run(OrderInput {
                        task: task_id.clone(),
                        providers: ids,
                    });
                }
            };
            let row_class = {
                let task_id = task_id.clone();
                let row_id = row_id.clone();
                move || {
                    let mut class = String::from("member-row provider-row is-editable");
                    if dragged
                        .get()
                        .is_some_and(|(_, provider)| provider == row_id)
                    {
                        class.push_str(" is-dragging");
                    }
                    if editing.get().is_some_and(|draft| {
                        draft.task == task_id && draft.existing && draft.provider == row_id
                    }) {
                        class.push_str(" is-editing");
                    }
                    if let Some((task, provider, after)) = drop_target.get() {
                        if task == task_id && provider == row_id {
                            class.push_str(if after { " drop-after" } else { " drop-before" });
                        }
                    }
                    class
                }
            };
            let remove_click = {
                let task_id = task_id.clone();
                let row_id = row_id.clone();
                move |event: web_sys::MouseEvent| {
                    event.stop_propagation();
                    remove.run((task_id.clone(), row_id.clone()));
                }
            };
            let providers_for_badges = providers.clone();
            let sticky_for_badges = sticky.clone();
            let row_id_for_badges = row_id.clone();
            let status = row.status.clone();
            let meta = key_meta(&row);
            let usage = usage_text(&row.usage);
            let priority_class =
                format!("ws-priority ws-priority--{}", priority_key(&row.priority));
            let priority_label = priority_label(&row.priority);
            let name = row.name.clone();
            let label = trp("Edit the key of {name}", &[("name", &row.name)]);
            let editor_for_row = {
                let row = row.clone();
                let task_id = task_id.clone();
                let row_id = row_id.clone();
                move || {
                    let draft = editing.get().filter(|draft| {
                        draft.task == task_id && draft.existing && draft.provider == row_id
                    })?;
                    let choices = vec![Choice::from_row(&row)];
                    Some(view! {
                        <div class="ws-row-editor">
                            <Editor
                                task=task_id.clone()
                                existing=Some(row.clone())
                                choices=choices
                                draft=draft
                                on_saved=on_saved
                                on_cancel=on_cancel
                            />
                        </div>
                    })
                }
            };
            view! {
                <div
                    class=row_class
                    role="button"
                    tabindex="0"
                    aria-label=label
                    title=row.description.clone()
                    on:click=move |_| open.run(())
                    on:keydown=move |event: web_sys::KeyboardEvent| {
                        if event.key() == "Enter" || event.key() == " " {
                            event.prevent_default();
                            open.run(());
                        }
                    }
                    on:dragover=drag_over
                    on:dragleave=drag_leave
                    on:drop=drop
                >
                    <div
                        class="ws-drag-handle"
                        draggable="true"
                        aria-hidden="true"
                        title=move || tr("Drag to change the order")
                        on:dragstart=drag_start
                        on:dragend=drag_end
                    >
                        <GripIcon />
                    </div>
                    <div class="provider-info">
                        <div class="ws-name-line">
                            <div class="provider-name">{name}</div>
                            <span class=priority_class>{priority_label}</span>
                        </div>
                        <div class="provider-meta">{meta}</div>
                        <div class="ws-stats">{usage}</div>
                    </div>
                    {move || {
                        let now_ms = now.get();
                        let selected = selected_provider(
                            &providers_for_badges,
                            sticky_for_badges.as_deref(),
                        ) == Some(row_id_for_badges.clone());
                        let (kind, health) = status_label(&status, now_ms);
                        view! {
                            <div class="ws-badges">
                                {selected
                                    .then(|| {
                                        view! {
                                            <span class="ws-status ws-status--selected">
                                                <span class="ws-status-dot"></span>
                                                <span class="ws-status-text">{tr("Selected")}</span>
                                            </span>
                                        }
                                    })}
                                {health
                                    .map(|label| {
                                        view! {
                                            <span class=format!("ws-status ws-status--{kind}")>
                                                <span class="ws-status-dot"></span>
                                                <span class="ws-status-text">{label}</span>
                                            </span>
                                        }
                                    })}
                            </div>
                        }
                    }}
                    <button
                        class="member-remove"
                        type="button"
                        aria-label=move || tr("Remove the provider")
                        on:click=remove_click
                    >
                        {remove_icon()}
                    </button>
                </div>
                {editor_for_row}
            }
        })
        .collect_view();

    let new_editor = {
        let choices = available.clone();
        let task_id = task_for_editor.clone();
        move || {
            let draft = editing
                .get()
                .filter(|draft| draft.task == task_id && !draft.existing)?;
            Some(view! {
                <Editor
                    task=task_id.clone()
                    existing=None
                    choices=choices.clone()
                    draft=draft
                    on_saved=on_saved
                    on_cancel=on_cancel
                />
            })
        }
    };

    let add_button = {
        let task = task_for_editor.clone();
        move || {
            let editing_here = editing.get().is_some_and(|draft| draft.task == task);
            (!editing_here).then(|| {
                let available = has_available;
                view! {
                    <button
                        class=if available { "provider-add" } else { "provider-add is-disabled" }
                        type="button"
                        disabled=!available
                        on:click=move |_| open_new.run(())
                    >
                        {add_icon()}
                        <span>{add_label(&task)}</span>
                    </button>
                }
            })
        }
    };

    let title = task_title(&task_id);
    let description = task_description(&task_id);
    view! {
        <div class="ws-block">
            <div class="ws-task-head">
                <div class="ws-task-title">{title}</div>
                <div class="ws-task-desc">{description}</div>
            </div>
            {if has_rows {
                view! { <div class="member-list ws-provider-list">{rows}</div> }.into_any()
            } else {
                view! { <div class="provider-empty">{move || tr("No providers yet.")}</div> }.into_any()
            }}
            {new_editor}
            {add_button}
        </div>
    }
}

#[component]
fn Editor(
    task: String,
    existing: Option<ProviderRow>,
    choices: Vec<Choice>,
    draft: Draft,
    on_saved: Callback<()>,
    on_cancel: Callback<()>,
) -> impl IntoView {
    let is_existing = existing.is_some();
    let provider = RwSignal::new(draft.provider.clone());
    let priority = RwSignal::new(draft.priority.clone());
    let values = RwSignal::new(BTreeMap::<String, String>::new());
    let error = RwSignal::new(None::<String>);
    let checking = RwSignal::new(false);
    let check_status = RwSignal::new(None::<(bool, String)>);
    let choices_for_select = choices.clone();
    let selected = Memo::new(move |_| {
        choices
            .iter()
            .find(|choice| choice.id == provider.get())
            .cloned()
    });
    let task_for_save = task.clone();
    let task_for_check = task.clone();
    let existing_for_save = existing.clone();
    let incomplete = Signal::derive(move || {
        if is_existing {
            return false;
        }
        let Some(choice) = selected.get() else {
            return true;
        };
        choice
            .fields
            .iter()
            .filter(|field| field.required)
            .any(|field| {
                field.hint.is_none()
                    && values
                        .get()
                        .get(&field.name)
                        .map(|value| value.trim().is_empty())
                        .unwrap_or(true)
            })
    });

    let can_check = Signal::derive(move || {
        let Some(choice) = selected.get() else {
            return false;
        };
        choice
            .fields
            .iter()
            .filter(|field| field.required)
            .all(|field| {
                field.hint.is_some()
                    || values
                        .get()
                        .get(&field.name)
                        .is_some_and(|value| !value.trim().is_empty())
            })
    });

    let save = move |_| {
        let Some(choice) = selected.get_untracked() else {
            return;
        };
        let task = task_for_save.clone();
        let provider_id = choice.id.clone();
        let existing = existing_for_save.is_some();
        let priority = priority.get_untracked();
        let values = values.get_untracked();
        leptos::task::spawn_local(async move {
            let result = if existing {
                request_json::<serde_json::Value, _>(
                    "PUT",
                    &format!("{DATA}/providers/{task}/{provider_id}"),
                    &json!({"priority": priority, "values": values}),
                )
                .await
                .map(|_| ())
            } else {
                request_json::<serde_json::Value, _>(
                    "POST",
                    &format!("{DATA}/providers"),
                    &json!({
                        "task": task,
                        "provider": provider_id,
                        "priority": priority,
                        "values": values,
                    }),
                )
                .await
                .map(|_| ())
            };
            match result {
                Ok(()) => on_saved.run(()),
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let check = move |_| {
        let Some(choice) = selected.get_untracked() else {
            return;
        };
        let task = task_for_check.clone();
        let provider_id = choice.id.clone();
        let values = values.get_untracked();
        let is_search = task == "search";
        checking.set(true);
        check_status.set(None);
        leptos::task::spawn_local(async move {
            let result = request_json::<CheckResponse, _>(
                "POST",
                &format!("{DATA}/providers/{task}/{provider_id}/check"),
                &json!({"values": values}),
            )
            .await;
            checking.set(false);
            match result {
                Ok(response) if response.ok => {
                    let message = if is_search {
                        let count = response.results.unwrap_or(0).to_string();
                        let ms = response.ms.to_string();
                        trp(
                            "Works: {count} results in {ms} ms",
                            &[("count", &count), ("ms", &ms)],
                        )
                    } else {
                        let chars = response.chars.unwrap_or(0).to_string();
                        let ms = response.ms.to_string();
                        trp(
                            "Works: {chars} characters in {ms} ms",
                            &[("chars", &chars), ("ms", &ms)],
                        )
                    };
                    check_status.set(Some((true, message)));
                }
                Ok(response) => {
                    let cause = response
                        .error
                        .unwrap_or_else(|| tr("the provider did not answer"));
                    check_status.set(Some((
                        false,
                        trp("Does not work: {error}", &[("error", &cause)]),
                    )));
                }
                Err(cause) => check_status.set(Some((false, cause))),
            }
        });
    };

    let title = if is_existing {
        tr("Provider key")
    } else {
        tr("New provider")
    };
    let subtitle = if task == "search" {
        tr("Choose a service for web search.")
    } else {
        tr("Choose a service for reading pages.")
    };

    view! {
        <div class="provider-editor ws-editor">
            <div class="ws-editor-head">
                <div class="settings-row-head">
                    <div class="settings-row-title">{title}</div>
                    <div class="settings-row-desc">{subtitle}</div>
                </div>
                <button
                    class="btn-ghost ws-check"
                    type="button"
                    disabled=move || checking.get() || !can_check.get()
                    on:click=check
                >
                    {move || if checking.get() { tr("Checking…") } else { tr("Check") }}
                </button>
            </div>
            {move || {
                check_status
                    .get()
                    .map(|(ok, message)| {
                        view! {
                            <div class=if ok {
                                "provider-status is-ok"
                            } else {
                                "provider-status is-error"
                            }>{message}</div>
                        }
                    })
            }}
            <div class="ws-inline-row">
                <div class="settings-row">
                    <div class="settings-row-head">
                        <div class="settings-row-title">{move || tr("Provider")}</div>
                    </div>
                    <div class="select-wrap">
                        <select
                            aria-label=move || tr("Provider")
                            disabled=is_existing
                            prop:value=move || provider.get()
                            on:change=move |event| {
                                provider.set(event_target_value(&event));
                                values.set(BTreeMap::new());
                                check_status.set(None);
                            }
                        >
                            {choices_for_select
                                .into_iter()
                                .map(|choice| {
                                    view! {
                                        <option value=choice.id.clone()>
                                            {if choice.keyless {
                                                format!("{} · {}", choice.name, tr("no key"))
                                            } else {
                                                choice.name
                                            }}
                                        </option>
                                    }
                                })
                                .collect_view()}
                        </select>
                    </div>
                </div>
                <div class="settings-row">
                    <div class="ws-key-fields">
                        {move || {
                            selected
                                .get()
                                .map(|choice| {
                                    if choice.fields.is_empty() {
                                        view! {
                                            <div class="provider-status">{tr("No key is needed.")}</div>
                                        }
                                            .into_any()
                                    } else {
                                        choice
                                            .fields
                                            .into_iter()
                                            .map(|field| {
                                                let name = field.name.clone();
                                                let label = field_label(&field.label);
                                                let masked = field.masked;
                                                let placeholder = match field.hint.as_deref() {
                                                    Some(hint) => {
                                                        trp(
                                                            "Saved: {hint} — leave empty to keep",
                                                            &[("hint", &format!("•••• {hint}"))],
                                                        )
                                                    }
                                                    None => tr("Enter the key"),
                                                };
                                                let value_key = name.clone();
                                                let input_value = move || {
                                                    values
                                                        .get()
                                                        .get(&value_key)
                                                        .cloned()
                                                        .unwrap_or_default()
                                                };
                                                let update = {
                                                    let name = name.clone();
                                                    move |event: web_sys::Event| {
                                                        let value = event_target_value(&event);
                                                        let name = name.clone();
                                                        values.update(|map| {
                                                            map.insert(name, value);
                                                        });
                                                    }
                                                };
                                                view! {
                                                    <div class="settings-row ws-key-row">
                                                        <div class="settings-row-head">
                                                            <div class="settings-row-title">{label}</div>
                                                        </div>
                                                        <label class="field">
                                                            <input
                                                                type=if masked { "password" } else { "text" }
                                                                autocomplete="off"
                                                                spellcheck="false"
                                                                placeholder=placeholder
                                                                prop:value=input_value
                                                                on:input=update
                                                            />
                                                        </label>
                                                    </div>
                                                }
                                            })
                                            .collect_view()
                                            .into_any()
                                    }
                                })
                        }}
                    </div>
                </div>
            </div>
            {move || {
                error
                    .get()
                    .map(|message| view! { <p class="admin-error" role="alert">{message}</p> })
            }}
            <div class="ws-actions-row">
                <div class="provider-actions">
                    <button
                        class="btn-primary"
                        type="button"
                        disabled=move || incomplete.get()
                        on:click=save
                    >
                        {if is_existing { tr("Save") } else { tr("Add") }}
                    </button>
                    <button
                        class="btn-ghost"
                        type="button"
                        on:click=move |_| on_cancel.run(())
                    >
                        {move || tr("Cancel")}
                    </button>
                </div>
                <div class="ws-priority-field">
                    <div
                        class="segmented ws-priority-seg"
                        role="group"
                        aria-label=move || tr("Provider priority")
                    >
                        {["low", "default", "high"]
                            .into_iter()
                            .map(|key| {
                                let label = priority_label(key);
                                view! {
                                    <button
                                        class=move || {
                                            if priority.get() == key {
                                                "segmented-btn is-on"
                                            } else {
                                                "segmented-btn"
                                            }
                                        }
                                        type="button"
                                        aria-pressed=move || (priority.get() == key).to_string()
                                        on:click=move |_| priority.set(key.to_owned())
                                    >
                                        {label}
                                    </button>
                                }
                            })
                            .collect_view()}
                    </div>
                </div>
            </div>
        </div>
    }
}
