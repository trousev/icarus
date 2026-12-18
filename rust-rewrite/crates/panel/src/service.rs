//! The administrator's "Service status" screen: what the service sees in itself, Docker and pi.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use gloo_timers::future::TimeoutFuture;
use icarus_core::{CheckStatus, Discrepancy, RunStatus, ServiceStatus, StartupStatus};
use leptos::prelude::*;
use wasm_bindgen::JsValue;

use crate::api;
use crate::format::role_label;
use crate::i18n::{tr, trn, trp};
use crate::icons::RefreshIcon;

#[component]
pub fn ServiceStatusView() -> impl IntoView {
    let status = RwSignal::new(None::<ServiceStatus>);
    let error = RwSignal::new(None::<String>);
    let version = RwSignal::new(0u32);
    let busy = RwSignal::new(false);
    let alive = Arc::new(AtomicBool::new(true));
    on_cleanup({
        let alive = alive.clone();
        move || alive.store(false, Ordering::Relaxed)
    });

    // One timer for the automatic refresh; manual refresh bumps the same version.
    let timer_alive = alive.clone();
    Effect::new(move |_| {
        let alive = timer_alive.clone();
        leptos::task::spawn_local(async move {
            loop {
                TimeoutFuture::new(10_000).await;
                if !alive.load(Ordering::Relaxed) {
                    break;
                }
                version.update(|value| *value += 1);
            }
        });
    });

    Effect::new(move |_| {
        let _ = version.get();
        let alive = alive.clone();
        leptos::task::spawn_local(async move {
            if alive.load(Ordering::Relaxed) {
                busy.set(true);
            }
            let result = api::service_status().await;
            if !alive.load(Ordering::Relaxed) {
                return;
            }
            match result {
                Ok(next) => {
                    status.set(Some(next));
                    error.set(None);
                }
                Err(cause) => error.set(Some(cause)),
            }
            busy.set(false);
        });
    });

    let refresh = move |_| {
        if !busy.get_untracked() {
            version.update(|value| *value += 1);
        }
    };

    view! {
        <header class="service-head">
            <h1 class="service-title">{move || tr("Service status")}</h1>
            <div class="service-head-actions">
                {move || {
                    status
                        .get()
                        .map(|current| {
                            let class = if current.ok {
                                "service-overall is-ok"
                            } else {
                                "service-overall is-bad"
                            };
                            let label = if current.ok {
                                tr("All good")
                            } else {
                                tr("Needs attention")
                            };
                            view! { <span class=class>{label}</span> }
                        })
                }}
                <button
                    class="service-refresh"
                    type="button"
                    aria-label=move || tr("Refresh")
                    title=move || tr("Refresh")
                    aria-busy=move || busy.get().to_string()
                    disabled=move || busy.get()
                    on:click=refresh
                >
                    <RefreshIcon />
                </button>
            </div>
        </header>
        {move || error.get().map(|message| view! { <p class="admin-error" role="alert">{message}</p> })}
        {move || {
            status
                .get()
                .map(|current| view! { <StatusBody status=current /> }.into_any())
                .or_else(|| {
                    error
                        .get()
                        .is_none()
                        .then(|| {
                            view! { <p class="service-empty">{move || tr("Loading…")}</p> }
                                .into_any()
                        })
                })
        }}
    }
}

#[component]
fn StatusBody(status: ServiceStatus) -> impl IntoView {
    let revision = status.revision.clone().unwrap_or_else(|| "—".to_owned());
    let startup = status.startup.clone();
    let watchdog = status.watchdog.clone();
    let image = status.image.clone();
    let db = status.db.clone();
    let docker = status.docker.clone();
    let discrepancies = status.discrepancies.clone();
    let users = status.users.clone();
    let limits = status.pi.limits.clone();

    view! {
        <section class="service-section">
            <h2 class="admin-label">{move || tr("Service")}</h2>
            <div class="service-list">
                <Row label=tr("Version").to_owned() value=status.version.clone() />
                <Row label=tr("Revision").to_owned() value=revision />
                <Row label=tr("Uptime").to_owned() value=format_uptime(status.uptime_seconds) />
                <Row label=tr("Started").to_owned() value=format_date(&status.started_at) />
            </div>
        </section>

        <section class="service-section">
            <h2 class="admin-label">{move || tr("Checks")}</h2>
            <div class="service-list">
                <CheckRow label=tr("Database").to_owned() check=db />
                <CheckRow label="Docker".to_owned() check=docker />
                <ImageRow
                    label=tr("pi image").to_owned()
                    name=image.name.clone()
                    available=image.available
                    error=image.error.clone()
                />
                <StartupRow startup=startup />
                <WatchdogRow watchdog=watchdog />
            </div>
        </section>

        <section class="service-section">
            <h2 class="admin-label">{move || tr("Containers and sessions")}</h2>
            <div class="service-list">
                <Row
                    label=tr("Running containers").to_owned()
                    value=status.pi.running_containers.to_string()
                />
                <Row
                    label=tr("Open instances").to_owned()
                    value=status.pi.open_instances.to_string()
                />
                <Row
                    label=tr("Active sessions").to_owned()
                    value=status.pi.active_sessions.to_string()
                />
                <Row
                    label=tr("Instance limit").to_owned()
                    value=trp(
                        "{total} total, {perUser} per user",
                        &[
                            ("total", &limits.max_instances.to_string()),
                            ("perUser", &limits.max_per_user.to_string()),
                        ],
                    )
                />
                <Row
                    label=tr("Idle timeout").to_owned()
                    value=format_seconds(limits.idle_timeout_seconds)
                />
                <Row
                    label=tr("Watchdog interval").to_owned()
                    value=format_seconds(limits.watchdog_interval_seconds)
                />
            </div>
        </section>

        <section class="service-section">
            <h2 class="admin-label">{move || tr("Discrepancies")}</h2>
            {if discrepancies.is_empty() {
                view! { <p class="service-empty">{move || tr("No discrepancies.")}</p> }.into_any()
            } else {
                view! {
                    <div class="service-list">
                        {discrepancies
                            .into_iter()
                            .map(|item| view! { <DiscrepancyRow item=item /> })
                            .collect_view()}
                    </div>
                }
                    .into_any()
            }}
        </section>

        <section class="service-section">
            <h2 class="admin-label">{move || tr("Users")}</h2>
            {if users.is_empty() {
                view! { <p class="service-empty">{move || tr("No users yet.")}</p> }.into_any()
            } else {
                view! {
                    <div class="service-list">
                        {users
                            .into_iter()
                            .map(|user| {
                                let active = user.active_instances;
                                view! {
                                    <div class="service-row service-user-row">
                                        <span class="service-user">
                                            <span class="service-label">{user.display_name.clone()}</span>
                                            <span class="service-meta">
                                                {format!("{} · {}", user.login, role_label(&user.role))}
                                            </span>
                                        </span>
                                        <span class="service-value">
                                            {trn("{count} instance", "{count} instances", active)}
                                        </span>
                                    </div>
                                }
                            })
                            .collect_view()}
                    </div>
                }
                    .into_any()
            }}
        </section>
    }
}

#[component]
fn Row(label: String, value: String) -> impl IntoView {
    view! {
        <div class="service-row">
            <span class="service-label">{label}</span>
            <span class="service-value">{value}</span>
        </div>
    }
}

#[component]
fn CheckRow(label: String, check: CheckStatus) -> impl IntoView {
    let value = if check.ok {
        tr("Working")
    } else {
        tr("Unavailable")
    };
    let class = if check.ok {
        "service-value is-ok"
    } else {
        "service-value is-bad"
    };
    view! {
        <div class="service-row">
            <span class="service-label">{label}</span>
            <span class=class>{value}</span>
        </div>
        {check.error.map(|message| view! { <p class="service-error">{message}</p> })}
    }
}

#[component]
fn ImageRow(label: String, name: String, available: bool, error: Option<String>) -> impl IntoView {
    let state = if available {
        tr("Available")
    } else {
        tr("Unavailable")
    };
    let class = if available {
        "service-value is-ok"
    } else {
        "service-value is-bad"
    };
    view! {
        <div class="service-row">
            <span class="service-label">{label}</span>
            <span class=class>{format!("{name} · {state}")}</span>
        </div>
        {error.map(|message| view! { <p class="service-error">{message}</p> })}
    }
}

#[component]
fn StartupRow(startup: StartupStatus) -> impl IntoView {
    let Some(at) = startup.at else {
        return view! {
            <div class="service-row">
                <span class="service-label">{move || tr("Startup check")}</span>
                <span class="service-value is-muted">{move || tr("Not run")}</span>
            </div>
        }
        .into_any();
    };
    let ok = startup.ok.unwrap_or(false);
    let state = if ok { tr("Working") } else { tr("Failed") };
    let class = if ok {
        "service-value is-ok"
    } else {
        "service-value is-bad"
    };
    let detail = trp(
        "Removed {removed}, stopped {stopped}",
        &[
            ("removed", &startup.orphans_removed.to_string()),
            ("stopped", &startup.instances_stopped.to_string()),
        ],
    );
    view! {
        <div class="service-row">
            <span class="service-label">{move || tr("Startup check")}</span>
            <span class=class>{format!("{state} · {}", format_date(&at))}</span>
        </div>
        <p class="service-meta service-meta-line">{detail}</p>
        {startup.error.map(|message| view! { <p class="service-error">{message}</p> })}
    }
    .into_any()
}

#[component]
fn WatchdogRow(watchdog: RunStatus) -> impl IntoView {
    let Some(at) = watchdog.last_run_at else {
        return view! {
            <div class="service-row">
                <span class="service-label">{move || tr("Watchdog")}</span>
                <span class="service-value is-muted">{move || tr("Not run yet")}</span>
            </div>
        }
        .into_any();
    };
    let ok = watchdog.last_ok.unwrap_or(false);
    let state = if ok { tr("Working") } else { tr("Failed") };
    let class = if ok {
        "service-value is-ok"
    } else {
        "service-value is-bad"
    };
    let duration = watchdog
        .last_duration_ms
        .map(|millis| format!("{millis} ms"))
        .unwrap_or_default();
    let when = format_date(&at);
    let value = if duration.is_empty() {
        format!("{state} · {when}")
    } else {
        format!("{state} · {when} · {duration}")
    };
    view! {
        <div class="service-row">
            <span class="service-label">{move || tr("Watchdog")}</span>
            <span class=class>{value}</span>
        </div>
        {watchdog.last_error.map(|message| view! { <p class="service-error">{message}</p> })}
    }
    .into_any()
}

#[component]
fn DiscrepancyRow(item: Discrepancy) -> impl IntoView {
    let (kind, class) = match item.kind.as_str() {
        "stale" => (tr("Stale session"), "service-tag is-warn"),
        "orphaned" => (tr("Orphaned container"), "service-tag is-warn"),
        "missing" => (tr("Missing container"), "service-tag is-bad"),
        _ => (item.kind.clone(), "service-tag"),
    };
    view! {
        <div class="service-row service-discrepancy-row">
            <span class=class>{kind}</span>
            <span class="service-value">{item.container}</span>
        </div>
    }
}

fn format_date(raw: &str) -> String {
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

fn format_seconds(seconds: u64) -> String {
    if seconds >= 3600 && seconds.is_multiple_of(3600) {
        let hours = seconds / 3600;
        trn("{count} hour", "{count} hours", hours as usize)
    } else if seconds >= 60 && seconds.is_multiple_of(60) {
        let minutes = seconds / 60;
        trn("{count} minute", "{count} minutes", minutes as usize)
    } else {
        let seconds = seconds as usize;
        trn("{count} second", "{count} seconds", seconds)
    }
}

fn format_uptime(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    if days > 0 {
        trp(
            "{days} d {hours} h",
            &[("days", &days.to_string()), ("hours", &hours.to_string())],
        )
    } else if hours > 0 {
        trp(
            "{hours} h {minutes} min",
            &[
                ("hours", &hours.to_string()),
                ("minutes", &minutes.to_string()),
            ],
        )
    } else if minutes > 0 {
        trp("{minutes} min", &[("minutes", &minutes.to_string())])
    } else {
        trp("{seconds} s", &[("seconds", &seconds.to_string())])
    }
}
