//! The Schedule and Runs tabs of an artifact: prompt, repeat rule, and scheduled run chats.

use gloo_timers::future::TimeoutFuture;
use icarus_core::TaskSchedule;
use icarus_panel_kit::alive::Alive;
use icarus_panel_kit::chat::Conversation;
use icarus_panel_kit::http::{get, post_json, request_json};
use icarus_panel_kit::i18n::{current as current_language, tr};
use icarus_panel_kit::icons::{ChevronLeftIcon, SpinnerIcon};
use leptos::prelude::*;
use serde::Deserialize;
use wasm_bindgen::JsValue;

const DATA: &str = "/api/plugins/artifact/data";

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleView {
    pub configured: bool,
    pub prompt: String,
    pub schedule: TaskSchedule,
    pub timezone: String,
    pub enabled: bool,
    pub next_run_at: Option<i64>,
    pub last_run_at: Option<i64>,
    pub last_run_status: Option<String>,
    pub last_run_error: Option<String>,
    pub running: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewResponse {
    next_run_at: Option<i64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunView {
    chat_id: String,
    started_at: i64,
    status: String,
    error: Option<String>,
    title: Option<String>,
    description: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct RunsResponse {
    runs: Vec<RunView>,
}

fn browser_timezone() -> String {
    js_sys::eval("Intl.DateTimeFormat().resolvedOptions().timeZone")
        .ok()
        .and_then(|value| value.as_string())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "UTC".to_owned())
}

fn default_date() -> String {
    let date = js_sys::Date::new_0();
    let year = date.get_full_year();
    let month = date.get_month() + 1;
    let day = date.get_date();
    format!("{year:04}-{month:02}-{day:02}")
}

fn format_stamp(ts: i64) -> String {
    let date = js_sys::Date::new(&JsValue::from_f64(ts as f64));
    let locale = if current_language() == "en" {
        "en-US"
    } else {
        "ru-RU"
    };
    let options = js_sys::JSON::parse(
        r#"{"day":"numeric","month":"short","hour":"2-digit","minute":"2-digit"}"#,
    )
    .unwrap_or(JsValue::NULL);
    String::from(date.to_locale_string(locale, &options))
}

fn weekday_name(day: u8) -> String {
    match day {
        0 => tr("Sun"),
        1 => tr("Mon"),
        2 => tr("Tue"),
        3 => tr("Wed"),
        4 => tr("Thu"),
        5 => tr("Fri"),
        _ => tr("Sat"),
    }
}

fn schedule_kind(schedule: &TaskSchedule) -> &'static str {
    match schedule {
        TaskSchedule::Once { .. } => "once",
        TaskSchedule::Daily { .. } => "daily",
        TaskSchedule::Weekly { .. } => "weekly",
        TaskSchedule::Cron { .. } => "cron",
    }
}

fn build_schedule(kind: &str, date: &str, time: &str, weekdays: u32, cron: &str) -> TaskSchedule {
    match kind {
        "once" => TaskSchedule::Once {
            date: date.trim().to_owned(),
            time: time.trim().to_owned(),
        },
        "weekly" => TaskSchedule::Weekly {
            time: time.trim().to_owned(),
            weekdays: (0..7u8).filter(|day| weekdays & (1 << day) != 0).collect(),
        },
        "cron" => TaskSchedule::Cron {
            expr: cron.trim().to_owned(),
        },
        _ => TaskSchedule::Daily {
            time: time.trim().to_owned(),
        },
    }
}

#[component]
pub fn SchedulePanel(
    item_id: String,
    can_write: Signal<bool>,
    on_changed: Callback<()>,
) -> impl IntoView {
    let item_id = StoredValue::new(item_id);
    let configured = RwSignal::new(false);
    let prompt = RwSignal::new(String::new());
    let kind = RwSignal::new("daily".to_owned());
    let date = RwSignal::new(default_date());
    let time = RwSignal::new("09:00".to_owned());
    let weekdays = RwSignal::new(1u32 << 1);
    let cron = RwSignal::new("0 9 * * 1-5".to_owned());
    let timezone = RwSignal::new(browser_timezone());
    let enabled = RwSignal::new(true);
    let preview_next = RwSignal::new(None::<i64>);
    let last_run_at = RwSignal::new(None::<i64>);
    let last_run_status = RwSignal::new(None::<String>);
    let last_run_error = RwSignal::new(None::<String>);
    let running = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let preview_error = RwSignal::new(None::<String>);
    let saving = RwSignal::new(false);
    let preview_seq = StoredValue::new(0u32);
    let alive = Alive::new();
    {
        let alive = alive.clone();
        on_cleanup(move || alive.dispose());
    }
    let alive_save = alive.clone();
    let alive_run = alive.clone();

    let apply_view = move |view: ScheduleView, keep_form: bool| {
        configured.set(view.configured);
        if !keep_form {
            let mut shown_timezone = view.timezone.clone();
            if !view.configured {
                shown_timezone = browser_timezone();
            }
            prompt.set(view.prompt);
            timezone.set(shown_timezone);
            enabled.set(view.enabled);
            kind.set(schedule_kind(&view.schedule).to_owned());
            match &view.schedule {
                TaskSchedule::Once {
                    date: value,
                    time: clock,
                } => {
                    date.set(value.clone());
                    time.set(clock.clone());
                }
                TaskSchedule::Daily { time: clock } => {
                    time.set(clock.clone());
                }
                TaskSchedule::Weekly {
                    time: clock,
                    weekdays: days,
                } => {
                    time.set(clock.clone());
                    weekdays.set(days.iter().fold(0u32, |mask, day| mask | (1 << day)));
                }
                TaskSchedule::Cron { expr } => {
                    cron.set(expr.clone());
                }
            }
        }
        preview_next.set(view.next_run_at);
        last_run_at.set(view.last_run_at);
        last_run_status.set(view.last_run_status);
        last_run_error.set(view.last_run_error);
        running.set(view.running);
    };

    let alive_load = alive.clone();
    Effect::new(move |_| {
        let id = item_id.get_value();
        let alive = alive_load.clone();
        leptos::task::spawn_local(async move {
            let loaded = get::<ScheduleView>(&format!("{DATA}/artifacts/{id}/schedule")).await;
            if !alive.is_alive() {
                return;
            }
            match loaded {
                Ok(view) => {
                    error.set(None);
                    apply_view(view, false);
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    // The next-run preview follows the form; the server validates the rule and computes the run.
    let alive_preview = alive.clone();
    Effect::new(move |_| {
        let _ = kind.get();
        let _ = date.get();
        let _ = time.get();
        let _ = weekdays.get();
        let _ = cron.get();
        let _ = timezone.get();
        let _ = enabled.get();
        let can_edit = can_write.get();
        if !can_edit {
            preview_error.set(None);
            return;
        }
        let schedule = build_schedule(
            &kind.get_untracked(),
            &date.get_untracked(),
            &time.get_untracked(),
            weekdays.get_untracked(),
            &cron.get_untracked(),
        );
        let timezone_name = timezone.get_untracked();
        let is_enabled = enabled.get_untracked();
        let id = item_id.get_value();
        let seq = preview_seq.get_value() + 1;
        preview_seq.set_value(seq);
        let alive = alive_preview.clone();
        leptos::task::spawn_local(async move {
            TimeoutFuture::new(220).await;
            if !alive.is_alive() || preview_seq.get_value() != seq {
                return;
            }
            let result = post_json::<PreviewResponse, _>(
                &format!("{DATA}/artifacts/{id}/schedule/preview"),
                &serde_json::json!({
                    "schedule": schedule,
                    "timezone": timezone_name,
                    "enabled": is_enabled,
                }),
            )
            .await;
            if !alive.is_alive() || preview_seq.get_value() != seq {
                return;
            }
            match result {
                Ok(preview) => {
                    preview_error.set(None);
                    preview_next.set(preview.next_run_at);
                }
                Err(cause) => {
                    preview_next.set(None);
                    preview_error.set(Some(cause));
                }
            }
        });
    });

    let save = Callback::new(move |()| {
        if saving.get_untracked() || !can_write.get_untracked() {
            return;
        }
        let prompt_text = prompt.get_untracked().trim().to_owned();
        if prompt_text.is_empty() {
            error.set(Some(tr("Write what the agent should do on the schedule.")));
            return;
        }
        saving.set(true);
        error.set(None);
        let id = item_id.get_value();
        let schedule = build_schedule(
            &kind.get_untracked(),
            &date.get_untracked(),
            &time.get_untracked(),
            weekdays.get_untracked(),
            &cron.get_untracked(),
        );
        let timezone_name = timezone.get_untracked();
        let is_enabled = enabled.get_untracked();
        let alive = alive_save.clone();
        leptos::task::spawn_local(async move {
            let saved = request_json::<ScheduleView, _>(
                "PATCH",
                &format!("{DATA}/artifacts/{id}/schedule"),
                &serde_json::json!({
                    "prompt": prompt_text,
                    "schedule": schedule,
                    "timezone": timezone_name,
                    "enabled": is_enabled,
                }),
            )
            .await;
            if !alive.is_alive() {
                return;
            }
            saving.set(false);
            match saved {
                Ok(view) => {
                    error.set(None);
                    apply_view(view, true);
                    on_changed.run(());
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    let run_now = Callback::new(move |()| {
        if running.get_untracked() || !can_write.get_untracked() {
            return;
        }
        error.set(None);
        running.set(true);
        let id = item_id.get_value();
        let alive = alive_run.clone();
        leptos::task::spawn_local(async move {
            let started = post_json::<serde_json::Value, _>(
                &format!("{DATA}/artifacts/{id}/schedule/run"),
                &serde_json::json!({}),
            )
            .await;
            if !alive.is_alive() {
                return;
            }
            if let Err(cause) = started {
                running.set(false);
                error.set(Some(cause));
                return;
            }
            let mut seen_running = false;
            for _ in 0..120 {
                TimeoutFuture::new(1500).await;
                if !alive.is_alive() {
                    return;
                }
                match get::<ScheduleView>(&format!("{DATA}/artifacts/{id}/schedule")).await {
                    Ok(view) => {
                        last_run_at.set(view.last_run_at);
                        last_run_status.set(view.last_run_status);
                        last_run_error.set(view.last_run_error);
                        next_or_preview(preview_next, view.next_run_at);
                        running.set(view.running);
                        if view.running {
                            seen_running = true;
                        }
                        if !view.running && seen_running {
                            on_changed.run(());
                            return;
                        }
                    }
                    Err(cause) => {
                        error.set(Some(cause));
                        running.set(false);
                        return;
                    }
                }
            }
            running.set(false);
        });
    });

    let toggle_enabled = Callback::new(move |()| {
        if !can_write.get_untracked() {
            return;
        }
        let next = !enabled.get_untracked();
        enabled.set(next);
        if configured.get_untracked() && !prompt.get_untracked().trim().is_empty() {
            save.run(());
        }
    });

    let kind_button = Callback::new(move |value: &'static str| {
        if can_write.get_untracked() {
            kind.set(value.to_owned());
        }
    });

    view! {
        <form
            class="schedule-form"
            on:submit=move |event: web_sys::SubmitEvent| {
                event.prevent_default();
                save.run(());
            }
        >
            <label class="schedule-field">
                <span class="schedule-label">{move || tr("Prompt")}</span>
                <textarea
                    class="schedule-textarea"
                    prop:value=move || prompt.get()
                    placeholder=move || tr("What should the agent check and update?")
                    disabled=move || !can_write.get()
                    on:input=move |event| prompt.set(event_target_value(&event))
                ></textarea>
            </label>

            <div class="schedule-field">
                <span class="schedule-label">{move || tr("Repeat")}</span>
                <div class="segmented schedule-segments" role="group" aria-label=move || tr("Repeat")>
                    {[
                        ("once", tr("Once")),
                        ("daily", tr("Daily")),
                        ("weekly", tr("Weekly")),
                        ("cron", tr("Cron")),
                    ]
                        .into_iter()
                        .map(|(value, label)| {
                            view! {
                                <button
                                    class=move || {
                                        if kind.get() == value { "segmented-btn is-on" } else { "segmented-btn" }
                                    }
                                    type="button"
                                    disabled=move || !can_write.get()
                                    on:click=move |_| kind_button.run(value)
                                >
                                    {label}
                                </button>
                            }
                        })
                        .collect_view()}
                </div>
            </div>

            <div class="schedule-date-row">
                {move || {
                    (kind.get() == "once")
                        .then(|| {
                            view! {
                                <label class="schedule-field schedule-grow">
                                    <span class="schedule-label">{move || tr("Date")}</span>
                                    <span class="field">
                                        <input
                                            type="text"
                                            inputmode="numeric"
                                            maxlength="10"
                                            placeholder="YYYY-MM-DD"
                                            prop:value=move || date.get()
                                            disabled=move || !can_write.get()
                                            on:input=move |event| date.set(event_target_value(&event))
                                        />
                                    </span>
                                </label>
                            }
                        })
                }}
                {move || {
                    (kind.get() != "cron")
                        .then(|| {
                            view! {
                                <label class="schedule-field schedule-time">
                                    <span class="schedule-label">{move || tr("Time")}</span>
                                    <span class="field">
                                        <input
                                            type="text"
                                            inputmode="numeric"
                                            maxlength="5"
                                            placeholder="HH:MM"
                                            prop:value=move || time.get()
                                            disabled=move || !can_write.get()
                                            on:input=move |event| time.set(event_target_value(&event))
                                        />
                                    </span>
                                </label>
                            }
                        })
                }}
                {move || {
                    (kind.get() == "cron")
                        .then(|| {
                            view! {
                                <label class="schedule-field schedule-grow">
                                    <span class="schedule-label">{move || tr("Cron expression")}</span>
                                    <span class="field">
                                        <input
                                            type="text"
                                            placeholder="0 9 * * 1-5"
                                            prop:value=move || cron.get()
                                            disabled=move || !can_write.get()
                                            on:input=move |event| cron.set(event_target_value(&event))
                                        />
                                    </span>
                                </label>
                            }
                        })
                }}
            </div>

            <label class="schedule-field">
                <span class="schedule-label">{move || tr("Time zone")}</span>
                <span class="field">
                    <input
                        type="text"
                        placeholder="Europe/Dublin"
                        prop:value=move || timezone.get()
                        disabled=move || !can_write.get()
                        on:input=move |event| timezone.set(event_target_value(&event))
                    />
                </span>
            </label>

            {move || {
                (kind.get() == "weekly")
                    .then(|| {
                        view! {
                            <div class="schedule-weekdays" role="group" aria-label=move || tr("Weekdays")>
                                {[1u8, 2, 3, 4, 5, 6, 0]
                                    .into_iter()
                                    .map(|day| {
                                        view! {
                                            <button
                                                class=move || {
                                                    if weekdays.get() & (1 << day) != 0 {
                                                        "weekday-btn is-on"
                                                    } else {
                                                        "weekday-btn"
                                                    }
                                                }
                                                type="button"
                                                aria-pressed=move || {
                                                    (weekdays.get() & (1 << day) != 0).to_string()
                                                }
                                                disabled=move || !can_write.get()
                                                on:click=move |_| {
                                                    if can_write.get_untracked() {
                                                        weekdays.update(|mask| *mask ^= 1 << day);
                                                    }
                                                }
                                            >
                                                {weekday_name(day)}
                                            </button>
                                        }
                                    })
                                    .collect_view()}
                            </div>
                        }
                    })
            }}

            <div class="schedule-meta">
                <div class="schedule-meta-row">
                    <span class="schedule-meta-key">{move || tr("Next run")}</span>
                    <span class="schedule-meta-value">
                        {move || {
                            if !enabled.get() {
                                return tr("Paused");
                            }
                            preview_next
                                .get()
                                .map(format_stamp)
                                .unwrap_or_else(|| tr("Not scheduled"))
                        }}
                    </span>
                </div>
                <div class="schedule-meta-row">
                    <span class="schedule-meta-key">{move || tr("Last run")}</span>
                    <span class="schedule-meta-value">
                        {move || {
                            let Some(at) = last_run_at.get() else {
                                return tr("Never run");
                            };
                            let status = match last_run_status.get().as_deref() {
                                Some("running") => tr("Running"),
                                Some("succeeded") => tr("Done"),
                                Some("failed") => tr("Failed"),
                                _ => String::new(),
                            };
                            if status.is_empty() {
                                format_stamp(at)
                            } else {
                                format!("{} · {status}", format_stamp(at))
                            }
                        }}
                    </span>
                </div>
                {move || {
                    last_run_error
                        .get()
                        .map(|message| {
                            view! { <p class="schedule-run-error">{message}</p> }
                        })
                }}
            </div>

            {move || {
                error
                    .get()
                    .map(|message| {
                        view! { <p class="admin-error" role="alert">{message}</p> }
                    })
            }}
            {move || {
                preview_error
                    .get()
                    .map(|message| {
                        view! { <p class="schedule-preview-error" role="alert">{message}</p> }
                    })
            }}

            <div class="schedule-actions">
                {move || {
                    can_write
                        .get()
                        .then(|| {
                            view! {
                                <button
                                    class="schedule-primary"
                                    type="submit"
                                    disabled=move || saving.get()
                                >
                                    {move || if saving.get() { tr("Saving…") } else { tr("Save") }}
                                </button>
                                <button
                                    class="schedule-button"
                                    type="button"
                                    disabled=move || running.get() || !configured.get()
                                    on:click=move |_| run_now.run(())
                                >
                                    {move || if running.get() { tr("Running") } else { tr("Run now") }}
                                </button>
                            }
                        })
                }}
                <button
                    class=move || {
                        if enabled.get() { "schedule-switch is-on" } else { "schedule-switch" }
                    }
                    type="button"
                    role="switch"
                    aria-checked=move || enabled.get().to_string()
                    aria-label=move || tr("Enabled")
                    disabled=move || !can_write.get()
                    on:click=move |_| toggle_enabled.run(())
                >
                    <span class="schedule-switch-dot"></span>
                </button>
                <span class="schedule-switch-label">
                    {move || if enabled.get() { tr("On") } else { tr("Off") }}
                </span>
            </div>
        </form>
    }
}

fn next_or_preview(signal: RwSignal<Option<i64>>, value: Option<i64>) {
    signal.set(value);
}

/// The change-note title History gives the version this run published; a run that changed
/// nothing (or failed before publishing) still needs a plain-language title of its own.
fn run_title(run: &RunView) -> String {
    if let Some(title) = run
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
    {
        return title.to_owned();
    }
    match run.status.as_str() {
        "running" => tr("Run in progress"),
        "failed" => tr("Run failed"),
        _ => tr("No changes"),
    }
}

#[component]
pub fn RunsPanel(
    item_id: String,
    visible: Signal<bool>,
    reload: Signal<u32>,
    on_changed: Callback<()>,
) -> impl IntoView {
    let item_id = StoredValue::new(item_id);
    let runs = RwSignal::new(Vec::<RunView>::new());
    let error = RwSignal::new(None::<String>);
    let local_version = RwSignal::new(0u32);
    let selected = RwSignal::new(None::<String>);
    let alive = Alive::new();
    {
        let alive = alive.clone();
        on_cleanup(move || alive.dispose());
    }
    let alive_load = alive.clone();
    Effect::new(move |_| {
        if !visible.get() {
            return;
        }
        let _ = reload.get();
        let _ = local_version.get();
        let id = item_id.get_value();
        let alive = alive_load.clone();
        leptos::task::spawn_local(async move {
            match get::<RunsResponse>(&format!("{DATA}/artifacts/{id}/runs")).await {
                Ok(response) => {
                    if !alive.is_alive() {
                        return;
                    }
                    error.set(None);
                    runs.set(response.runs);
                }
                Err(cause) => {
                    if alive.is_alive() {
                        error.set(Some(cause));
                    }
                }
            }
        });
    });
    let alive_poll = alive.clone();
    Effect::new(move |_| {
        if !visible.get() {
            return;
        }
        let _ = local_version.get();
        let alive = alive_poll.clone();
        leptos::task::spawn_local(async move {
            TimeoutFuture::new(2500).await;
            if alive.is_alive() && visible.get_untracked() {
                local_version.update(|value| *value += 1);
            }
        });
    });

    let status_label = move |run: &RunView| match run.status.as_str() {
        "running" => tr("Running"),
        "succeeded" => tr("Done"),
        "failed" => tr("Failed"),
        _ => tr("Done"),
    };
    let run_changed = Callback::new(move |()| {
        local_version.update(|value| *value += 1);
        on_changed.run(());
    });

    view! {
        {move || {
            error
                .get()
                .map(|message| {
                    view! { <p class="admin-error" role="alert">{message}</p> }
                })
        }}
        {move || {
            let Some(chat_id) = selected.get() else {
                let list = runs.get();
                if list.is_empty() {
                    return view! {
                        <div class="history-empty runs-empty">
                            <span aria-hidden="true"><RunsTabIcon /></span>
                            <p class="history-empty-title">{move || tr("No runs yet")}</p>
                            <p class="history-empty-text">
                                {move || tr("Scheduled runs will appear here when the task fires.")}
                            </p>
                        </div>
                    }
                        .into_any();
                }
                return view! {
                    <div class="runs-pane">
                        <ol class="runs-list">
                            {list
                                .into_iter()
                                .map(|run| {
                                    let chat = run.chat_id.clone();
                                    let status_class = format!("run-status is-{}", run.status);
                                    let label = status_label(&run);
                                    let title = run_title(&run);
                                    let description = run
                                        .description
                                        .clone()
                                        .filter(|text| !text.trim().is_empty());
                                    let when = format_stamp(run.started_at);
                                    let error = run.error.clone();
                                    view! {
                                        <li>
                                            <button
                                                class="run-item"
                                                type="button"
                                                on:click=move |_| selected.set(Some(chat.clone()))
                                            >
                                                <span class=status_class aria-hidden="true">
                                                    {if run.status == "running" {
                                                        view! { <SpinnerIcon /> }.into_any()
                                                    } else if run.status == "failed" {
                                                        view! { <span class="run-mark">!</span> }.into_any()
                                                    } else {
                                                        view! { <span class="run-mark">{"✓"}</span> }.into_any()
                                                    }}
                                                </span>
                                                <span class="run-item-main">
                                                    <span class="run-item-top">
                                                        <span class="run-item-title">{title}</span>
                                                        <span class="run-item-state">{label}</span>
                                                    </span>
                                                    {description
                                                        .map(|text| {
                                                            view! {
                                                                <span class="run-item-desc">{text}</span>
                                                            }
                                                        })}
                                                    <span class="run-item-date">{when}</span>
                                                    {error
                                                        .map(|message| {
                                                            view! {
                                                                <span class="run-item-error">{message}</span>
                                                            }
                                                        })}
                                                </span>
                                            </button>
                                        </li>
                                    }
                                })
                                .collect_view()}
                        </ol>
                    </div>
                }
                    .into_any();
            };
            view! {
                <div class="runs-pane runs-detail">
                    <button
                        class="run-back"
                        type="button"
                        on:click=move |_| {
                            selected.set(None);
                            local_version.update(|value| *value += 1);
                        }
                    >
                        <ChevronLeftIcon />
                        <span>{move || tr("All runs")}</span>
                    </button>
                    <div class="run-chat-pane">
                        <Conversation
                            chat_id=Signal::derive(move || Some(chat_id.clone()))
                            on_changed=run_changed
                            side=true
                            read_only=Signal::derive(|| true)
                            visible=visible
                        />
                    </div>
                </div>
            }
                .into_any()
        }}
    }
}

#[component]
fn RunsTabIcon() -> impl IntoView {
    view! {
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M8 6h13"></path>
            <path d="M8 12h13"></path>
            <path d="M8 18h13"></path>
            <path d="M3 6h.01"></path>
            <path d="M3 12h.01"></path>
            <path d="M3 18h.01"></path>
        </svg>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_title_prefers_the_change_note_and_falls_back_by_status() {
        let mut run = RunView {
            chat_id: "chat".to_owned(),
            started_at: 0,
            status: "succeeded".to_owned(),
            error: None,
            title: Some("Parcels refreshed".to_owned()),
            description: Some("Two parcels are in transit.".to_owned()),
        };
        assert_eq!(run_title(&run), "Parcels refreshed");
        run.title = Some("  ".to_owned());
        run.status = "running".to_owned();
        assert_eq!(run_title(&run), "Run in progress");
        run.status = "failed".to_owned();
        assert_eq!(run_title(&run), "Run failed");
        run.status = "succeeded".to_owned();
        assert_eq!(run_title(&run), "No changes");
    }

    #[test]
    fn schedule_fields_build_the_wire_rule() {
        assert_eq!(
            build_schedule("daily", "2026-01-01", "09:30", 0, ""),
            TaskSchedule::Daily {
                time: "09:30".to_owned()
            }
        );
        assert_eq!(
            build_schedule("weekly", "", "08:00", (1 << 1) | (1 << 3) | (1 << 5), ""),
            TaskSchedule::Weekly {
                time: "08:00".to_owned(),
                weekdays: vec![1, 3, 5],
            }
        );
        assert_eq!(
            build_schedule("once", "2026-05-04", "07:15", 0, ""),
            TaskSchedule::Once {
                date: "2026-05-04".to_owned(),
                time: "07:15".to_owned(),
            }
        );
        assert_eq!(
            build_schedule("cron", "", "", 0, " 0 9 * * 1-5 "),
            TaskSchedule::Cron {
                expr: "0 9 * * 1-5".to_owned()
            }
        );
    }
}
