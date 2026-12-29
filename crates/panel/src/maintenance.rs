//! The Maintenance screen: one row per background job type registered by a plugin.
//!
//! A job's schedule is the plugin's declaration and read-only here. The screen can start an
//! on-demand job, watches a running one and shows the logs the host recorded.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use gloo_timers::future::TimeoutFuture;
use icarus_panel_kit::i18n::{tr, trp};
use leptos::prelude::*;
use wasm_bindgen::JsValue;

use crate::api::{self, MaintenanceJob, MaintenanceRun};

#[component]
pub fn Maintenance() -> impl IntoView {
    let jobs = RwSignal::new(Vec::<MaintenanceJob>::new());
    let error = RwSignal::new(None::<String>);
    let version = RwSignal::new(0u32);
    let busy = RwSignal::new(false);
    // The poll sleeps between requests: a page left behind must not touch its disposed signals.
    let alive = Arc::new(AtomicBool::new(true));
    on_cleanup({
        let alive = alive.clone();
        move || alive.store(false, Ordering::Relaxed)
    });

    let effect_alive = alive.clone();
    Effect::new(move |_| {
        let _ = version.get();
        let alive = effect_alive.clone();
        leptos::task::spawn_local(async move {
            match api::list_maintenance().await {
                Ok(list) => {
                    if !alive.load(Ordering::Relaxed) {
                        return;
                    }
                    let running = list.iter().any(is_running);
                    jobs.set(list);
                    error.set(None);
                    if running {
                        TimeoutFuture::new(1_500).await;
                        if alive.load(Ordering::Relaxed) {
                            version.update(|value| *value += 1);
                        }
                    }
                }
                Err(cause) => {
                    if alive.load(Ordering::Relaxed) {
                        error.set(Some(cause));
                    }
                }
            }
        });
    });

    let trigger = {
        let alive = alive.clone();
        Callback::new(move |(plugin, job): (String, String)| {
            busy.set(true);
            let alive = alive.clone();
            leptos::task::spawn_local(async move {
                match api::trigger_maintenance(&plugin, &job).await {
                    Ok(()) => {
                        if !alive.load(Ordering::Relaxed) {
                            return;
                        }
                        error.set(None);
                        version.update(|value| *value += 1);
                    }
                    Err(cause) => {
                        if alive.load(Ordering::Relaxed) {
                            error.set(Some(cause));
                        }
                    }
                }
                if alive.load(Ordering::Relaxed) {
                    busy.set(false);
                }
            });
        })
    };

    view! {
        <p class="admin-kicker">{move || tr("AI capabilities")}</p>
        <div class="cap-head">
            <h2 class="cap-title">{move || tr("Maintenance")}</h2>
            <p class="cap-desc">
                {move || {
                    tr(
                        "Long-running work that plugins register. The schedule belongs to the plugin; a run keeps its log here.",
                    )
                }}
            </p>
        </div>
        {move || error.get().map(|message| view! { <p class="admin-error" role="alert">{message}</p> })}
        {move || {
            jobs.get().is_empty().then(|| view! {
                <p class="admin-empty">{move || tr("No background jobs are registered.")}</p>
            })
        }}
        <div class="maintenance-list">
            {move || {
                jobs.get()
                    .into_iter()
                    .map(|job| {
                        let plugin = job.plugin.clone();
                        let id = job.id.clone();
                        let running = is_running(&job);
                        let latest = job.runs.first().cloned();
                        let status = status_label(latest.as_ref());
                        let status_class = latest
                            .as_ref()
                            .map(|run| format!("maintenance-status is-{}", run.status))
                            .unwrap_or_else(|| "maintenance-status".to_owned());
                        let schedule = schedule_label(&job);
                        let title = job.title.clone();
                        let description = job.description.clone();
                        let plugin_name = job.plugin.clone();
                        let disabled = running || busy.get();
                        let runs = job.runs.clone();
                        view! {
                            <article class="maintenance-item">
                                <header class="maintenance-item-head">
                                    <div class="maintenance-title-block">
                                        <h3 class="maintenance-title">{job_title(&plugin_name, &id, &title)}</h3>
                                        <p class="maintenance-desc">{job_description(&plugin_name, &id, &description)}</p>
                                        <span class="maintenance-plugin">{plugin_name}</span>
                                    </div>
                                    <div class="maintenance-meta">
                                        <span class="maintenance-schedule">{schedule}</span>
                                        <span class=status_class>{status}</span>
                                        <button
                                            class="maintenance-run-button"
                                            type="button"
                                            disabled=disabled
                                            on:click={
                                                let plugin = plugin.clone();
                                                let id = id.clone();
                                                move |_| trigger.run((plugin.clone(), id.clone()))
                                            }
                                        >
                                            {move || if running { tr("Running") } else { tr("Run now") }}
                                        </button>
                                    </div>
                                </header>
                                <details class="maintenance-log" open=latest.is_some()>
                                    <summary>{move || tr("Log")}</summary>
                                    {(!runs.is_empty())
                                        .then(|| {
                                            view! {
                                                <div class="maintenance-runs">
                                                    {runs.into_iter().map(|run| view! { <RunLine run=run /> }).collect_view()}
                                                </div>
                                            }
                                        })}
                                </details>
                            </article>
                        }
                    })
                    .collect_view()
            }}
        </div>
    }
}

#[component]
fn RunLine(run: MaintenanceRun) -> impl IntoView {
    let when = format_run_date(&run.started_at);
    let status = status_label(Some(&run));
    let log = if run.log.trim().is_empty() {
        tr("No output yet.").to_owned()
    } else {
        run.log
    };
    view! {
        <div class="maintenance-run">
            <div class="maintenance-run-head">
                <span>{status}</span>
                <span class="maintenance-when">{when}</span>
            </div>
            <pre class="maintenance-output">{log}</pre>
        </div>
    }
}

fn job_title(plugin: &str, id: &str, title: &str) -> String {
    match (plugin, id) {
        ("memory", "reindex") => tr("Reindex Knowledge"),
        _ => title.to_owned(),
    }
}

fn job_description(plugin: &str, id: &str, description: &str) -> String {
    match (plugin, id) {
        ("memory", "reindex") => tr("Re-embed every memory with the current embedding model."),
        _ => description.to_owned(),
    }
}

fn is_running(job: &MaintenanceJob) -> bool {
    job.runs
        .first()
        .map(|run| run.status == "running")
        .unwrap_or(false)
}

fn status_label(run: Option<&MaintenanceRun>) -> String {
    match run.map(|run| run.status.as_str()) {
        Some("running") => tr("Running"),
        Some("succeeded") => tr("Succeeded"),
        Some("failed") => tr("Failed"),
        _ => tr("Never run"),
    }
}

fn schedule_label(job: &MaintenanceJob) -> String {
    match job.schedule.as_str() {
        "every" => match job.interval_seconds {
            Some(seconds) => trp("Every {s} s", &[("s", &seconds.to_string())]),
            None => tr("Recurring"),
        },
        "scheduled" => tr("On schedule"),
        _ => tr("On demand"),
    }
}

fn format_run_date(raw: &str) -> String {
    let date = js_sys::Date::new(&JsValue::from_str(raw));
    if date.get_time().is_nan() {
        return raw.to_owned();
    }
    let locale = if icarus_panel_kit::i18n::current() == "en" {
        "en-US"
    } else {
        "ru-RU"
    };
    date.to_locale_string(locale, &JsValue::UNDEFINED)
        .as_string()
        .unwrap_or_else(|| raw.to_owned())
}
