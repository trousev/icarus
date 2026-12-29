// The profile screen: the person, their avatar and the settings that become functional later.

use std::sync::atomic::{AtomicUsize, Ordering};

use icarus_core::{
    Profile, ServiceSettings, ServiceSettingsUpdate, MAX_PI_IDLE_TIMEOUT_SECONDS,
    MAX_PI_MAX_INSTANCES, MAX_PI_MAX_PER_USER, MAX_PI_MEMORY_MB, MAX_PI_WATCHDOG_INTERVAL_SECONDS,
    MIN_PI_IDLE_TIMEOUT_SECONDS, MIN_PI_MAX_INSTANCES, MIN_PI_MAX_PER_USER, MIN_PI_MEMORY_MB,
    MIN_PI_WATCHDOG_INTERVAL_SECONDS,
};
use leptos::prelude::*;
use leptos::{ev, html};
use wasm_bindgen::{JsCast, JsValue};

use crate::api::ProfileChanges;
use crate::format::{initials, role_label};
use crate::i18n::{current, tr, trp, LANGUAGES};
use crate::icons::{CheckIcon, ChevronDownIcon, PencilIcon, SearchIcon, ShieldIcon, XIcon};
use crate::js;
use crate::parts::{tr_signal, HeadText, RowText, SettingRow};
use crate::route::SettingsSection;
use crate::service::ServiceStatusView;
use gloo_timers::future::TimeoutFuture;
use icarus_panel_kit::alive::Alive;

#[component]
pub fn Settings(
    profile: Signal<Option<Profile>>,
    section: SettingsSection,
    on_avatar_change: Action<web_sys::File, Result<Profile, String>>,
    on_avatar_clear: Action<(), Result<Profile, String>>,
    on_profile_change: Action<ProfileChanges, Result<Profile, String>>,
    on_timezone_change: Action<String, Result<Profile, String>>,
) -> impl IntoView {
    if section == SettingsSection::Service {
        return view! {
            {move || {
                if profile
                    .get()
                    .map(|profile| profile.role == "admin")
                    .unwrap_or(false)
                {
                    view! { <ServiceStatusView /> }.into_any()
                } else {
                    view! {
                        <p class="admin-error" role="alert">
                            {move || tr("Only an administrator can open the service status.")}
                        </p>
                    }
                        .into_any()
                }
            }}
        }
        .into_any();
    }

    if section == SettingsSection::ServiceSettings {
        return view! {
            {move || {
                if profile
                    .get()
                    .map(|profile| profile.role == "admin")
                    .unwrap_or(false)
                {
                    view! { <ServiceSettingsPanel /> }.into_any()
                } else {
                    view! {
                        <p class="admin-error" role="alert">
                            {move || tr("Only an administrator can open the service settings.")}
                        </p>
                    }
                        .into_any()
                }
            }}
        }
        .into_any();
    }

    if section == SettingsSection::Security {
        return view! {
            <p class="admin-kicker">{move || tr("Security")}</p>
            <div class="settings-empty">
                <div class="settings-empty-icon" aria-hidden="true">
                    <ShieldIcon />
                </div>
                <h2 class="settings-empty-title">{move || tr("Coming soon")}</h2>
                <p class="settings-empty-text">
                    {move || tr("Security settings will appear here: sign-in, sessions and access control.")}
                </p>
            </div>
        }
        .into_any();
    }

    view! {
        <p class="admin-kicker">{move || tr("Personal settings")}</p>
        // The panel mounts once the profile is known; the local fields start from that
        // snapshot, like the `useState` initialisers of the React screen.
        <Show when=move || profile.get().is_some()>
            {move || {
                profile
                    .get_untracked()
                    .map(|initial| {
                        view! {
                            <UserPanel
                                initial=initial
                                profile=profile
                                on_avatar_change=on_avatar_change
                                on_avatar_clear=on_avatar_clear
                                on_profile_change=on_profile_change
                                on_timezone_change=on_timezone_change
                            />
                        }
                    })
            }}
        </Show>
    }
    .into_any()
}

// The person, their avatar and the settings rows. `initial` seeds the local fields once and the
// live signal keeps the parts the App replaces (avatar, name) current.
#[component]
fn UserPanel(
    initial: Profile,
    profile: Signal<Option<Profile>>,
    on_avatar_change: Action<web_sys::File, Result<Profile, String>>,
    on_avatar_clear: Action<(), Result<Profile, String>>,
    on_profile_change: Action<ProfileChanges, Result<Profile, String>>,
    on_timezone_change: Action<String, Result<Profile, String>>,
) -> impl IntoView {
    let telegram = RwSignal::new(initial.telegram.clone().unwrap_or_default());
    let bot_language = RwSignal::new(initial.bot_language.clone());
    let ui_language = RwSignal::new(initial.ui_language.clone());
    let timezone = RwSignal::new(initial.timezone.clone());
    let error = RwSignal::new(None::<String>);
    let saved_timezone = RwSignal::new(false);
    let file_input = NodeRef::<html::Input>::new();

    // The App replaces the profile when a change lands; keeping the last value means the panel
    // does not flicker while the signal is briefly empty.
    let person = Memo::new(move |previous: Option<&Profile>| {
        profile
            .get()
            .or_else(|| previous.cloned())
            .unwrap_or_else(|| initial.clone())
    });

    let avatar_change_pending = on_avatar_change.pending();
    let avatar_change_value = on_avatar_change.value();
    let avatar_clear_pending = on_avatar_clear.pending();
    let avatar_clear_value = on_avatar_clear.value();
    let profile_pending = on_profile_change.pending();
    let profile_value = on_profile_change.value();
    let timezone_pending = on_timezone_change.pending();
    let timezone_value = on_timezone_change.value();

    let change_avatar = move |file: web_sys::File| {
        error.set(None);
        on_avatar_change.dispatch(file);
    };

    let clear_avatar = move || {
        error.set(None);
        on_avatar_clear.dispatch(());
    };

    let change_language = move |language: String| {
        ui_language.set(language.clone());
        error.set(None);
        on_profile_change.dispatch(ProfileChanges {
            ui_language: Some(language),
            ..Default::default()
        });
    };
    let change_bot_language = move |language: String| {
        bot_language.set(language.clone());
        error.set(None);
        on_profile_change.dispatch(ProfileChanges {
            bot_language: Some(language),
            ..Default::default()
        });
    };
    let save_telegram = move |value: String| {
        let cleaned = clean_telegram(&value);
        error.set(None);
        on_profile_change.dispatch(ProfileChanges {
            telegram: Some(cleaned),
            ..Default::default()
        });
    };

    let change_timezone = move |zone: String| {
        timezone.set(zone.clone());
        error.set(None);
        saved_timezone.set(false);
        on_timezone_change.dispatch(zone);
    };

    // A finished request lands in the action's value: a failure becomes the hint the React
    // screen shows, and the optimistic language choice goes back to the saved one.
    Effect::new(move |_| {
        if avatar_change_pending.get() {
            error.set(None);
        } else if let Some(Err(message)) = avatar_change_value.get() {
            error.set(Some(trp(
                "Could not change the avatar: {message}",
                &[("message", message.as_str())],
            )));
        }
    });

    Effect::new(move |_| {
        if avatar_clear_pending.get() {
            error.set(None);
        } else if let Some(Err(message)) = avatar_clear_value.get() {
            error.set(Some(trp(
                "Could not change the avatar: {message}",
                &[("message", message.as_str())],
            )));
        }
    });

    Effect::new(move |_| {
        if profile_pending.get() {
            error.set(None);
            saved_timezone.set(false);
        } else if let Some(Err(message)) = profile_value.get() {
            if let Some(person) = profile.get_untracked() {
                ui_language.set(person.ui_language);
                bot_language.set(person.bot_language.clone());
                telegram.set(person.telegram.clone().unwrap_or_default());
                timezone.set(person.timezone);
            }
            error.set(Some(trp(
                "Could not save settings: {message}",
                &[("message", message.as_str())],
            )));
        }
    });

    Effect::new(move |_| {
        if timezone_pending.get() {
            error.set(None);
            saved_timezone.set(false);
        } else if let Some(result) = timezone_value.get() {
            match result {
                Ok(_) => {
                    error.set(None);
                    saved_timezone.set(true);
                }
                Err(message) => {
                    if let Some(person) = profile.get_untracked() {
                        timezone.set(person.timezone);
                    }
                    saved_timezone.set(false);
                    error.set(Some(trp(
                        "Could not change the time zone: {message}",
                        &[("message", message.as_str())],
                    )));
                }
            }
        }
    });

    view! {
        <header class="admin-head">
            <div class="avatar-editor">
                <input
                    node_ref=file_input
                    type="file"
                    accept="image/*"
                    hidden=true
                    on:change=move |event| {
                        let input = event_target::<web_sys::HtmlInputElement>(&event);
                        let file = input.files().and_then(|files| files.get(0));
                        input.set_value("");
                        if let Some(file) = file {
                            change_avatar(file);
                        }
                    }
                />
                <button
                    class="admin-avatar-lg avatar-editable"
                    type="button"
                    aria-label=move || tr("Change avatar")
                    title=move || tr("Change avatar")
                    aria-busy=move || {
                        (avatar_change_pending.get() || avatar_clear_pending.get()).to_string()
                    }
                    on:click=move |_| {
                        if let Some(input) = file_input.get() {
                            input.click();
                        }
                    }
                >
                    {move || {
                        let person = person.get();
                        match person.avatar_url {
                            None => initials(&person.display_name).into_any(),
                            Some(url) => view! { <img src=url alt="" /> }.into_any(),
                        }
                    }}
                    <span class="avatar-edit-overlay" aria-hidden="true">
                        <PencilIcon />
                    </span>
                </button>
                {move || {
                    person
                        .get()
                        .avatar_url
                        .is_some()
                        .then(|| {
                            view! {
                                <button
                                    class="avatar-clear"
                                    type="button"
                                    aria-label=move || tr("Remove avatar")
                                    title=move || tr("Remove avatar")
                                    on:click=move |_| clear_avatar()
                                >
                                    <XIcon />
                                </button>
                            }
                        })
                }}
            </div>
            <HeadText
                name=Signal::derive(move || person.get().display_name)
                meta=Signal::derive(move || meta_line(&person.get(), &telegram.get()))
            />
        </header>

        {move || {
            error
                .get()
                .map(|message| view! { <p class="settings-hint" role="alert">{message}</p> })
        }}
        {move || {
            saved_timezone
                .get()
                .then(|| view! { <p class="settings-hint" role="status">{tr("Time zone saved")}</p> })
        }}

        <section class="admin-block">
            <h2 class="admin-label">{move || tr("User settings")}</h2>
            <div class="settings-list">
                <SettingRow
                    title=tr_signal("System login")
                    description=tr_signal("Provided by the system and cannot be changed.")
                >
                    <div class="field is-readonly">
                        <input
                            type="text"
                            prop:value=move || person.get().login
                            readonly=true
                            tabindex="-1"
                            aria-label=move || tr("System login")
                        />
                    </div>
                </SettingRow>

                <SettingRow
                    title=tr_signal("Telegram")
                    description=tr_signal("The account the bot access is linked to.")
                >
                    <div class="field">
                        <span class="field-prefix">@</span>
                        <input
                            type="text"
                            prop:value=move || telegram.get()
                            placeholder="username"
                            autocomplete="off"
                            spellcheck="false"
                            aria-label=move || tr("Telegram username")
                            on:input=move |event| {
                                telegram.set(clean_telegram(&event_target_value(&event)));
                            }
                            on:change=move |event| save_telegram(event_target_value(&event))
                        />
                    </div>
                </SettingRow>

                <SettingRow
                    title=tr_signal("Bot reply language")
                    description=tr_signal("The language the bot answers this person in.")
                >
                    <LanguageCombo
                        value=bot_language
                        label="Bot reply language"
                        on_change=Callback::new(move |language: String| change_bot_language(language))
                    />
                </SettingRow>

                <SettingRow
                    title=tr_signal("Interface language")
                    description=tr_signal("The Icarus interface language for this person.")
                >
                    <LanguageCombo
                        value=ui_language
                        label="Interface language"
                        on_change=Callback::new(move |language: String| change_language(language))
                    />
                </SettingRow>

                <SettingRow
                    title=tr_signal("Time zone")
                    description=tr_signal("Used by the clock in chats and tasks.")
                >
                    <TimezoneCombo
                        value=timezone
                        label="Time zone"
                        on_change=Callback::new(move |zone: String| change_timezone(zone))
                    />
                    <Show when=move || !person.get().timezone_set>
                        <p class="timezone-fallback" role="status">
                            {move || tr("No time zone saved — using UTC.")}
                        </p>
                    </Show>
                </SettingRow>
            </div>
        </section>
    }
}

// The service settings screen: the installation-wide limits and Telegram bot an administrator
// edits.
#[component]
fn ServiceSettingsPanel() -> impl IntoView {
    let saved = RwSignal::new(None::<ServiceSettings>);
    let pi_memory_mb = RwSignal::new(String::new());
    let max_instances = RwSignal::new(String::new());
    let max_per_user = RwSignal::new(String::new());
    let idle_timeout_seconds = RwSignal::new(String::new());
    let watchdog_interval_seconds = RwSignal::new(String::new());
    let telegram_input = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let saving = RwSignal::new(false);
    let saving_telegram = RwSignal::new(false);

    Effect::new(move |_| {
        leptos::task::spawn_local(async move {
            match crate::api::get_service_settings().await {
                Ok(settings) => {
                    fill_limit_fields(
                        &settings,
                        pi_memory_mb,
                        max_instances,
                        max_per_user,
                        idle_timeout_seconds,
                        watchdog_interval_seconds,
                    );
                    saved.set(Some(settings));
                    error.set(None);
                }
                Err(message) => error.set(Some(message)),
            }
        });
    });

    let save = move || {
        if saving.get_untracked() || saving_telegram.get_untracked() {
            return;
        }
        let Some(current) = saved.get_untracked() else {
            return;
        };
        let mut changes = ServiceSettingsUpdate::default();
        let take = |result: Result<Option<u64>, String>, slot: &mut Option<u64>| -> bool {
            match result {
                Ok(value) => {
                    *slot = value;
                    true
                }
                Err(message) => {
                    error.set(Some(message));
                    false
                }
            }
        };
        let mut valid = true;
        valid &= take(
            limit_change(
                &tr("Memory per pi"),
                &tr("MB"),
                &pi_memory_mb.get_untracked(),
                current.pi_memory_mb,
                MIN_PI_MEMORY_MB,
                MAX_PI_MEMORY_MB,
            ),
            &mut changes.pi_memory_mb,
        );
        valid &= take(
            limit_change(
                &tr("Maximum instances"),
                &tr("pcs"),
                &max_instances.get_untracked(),
                current.max_instances,
                MIN_PI_MAX_INSTANCES,
                MAX_PI_MAX_INSTANCES,
            ),
            &mut changes.max_instances,
        );
        valid &= take(
            limit_change(
                &tr("Maximum per user"),
                &tr("pcs"),
                &max_per_user.get_untracked(),
                current.max_per_user,
                MIN_PI_MAX_PER_USER,
                MAX_PI_MAX_PER_USER,
            ),
            &mut changes.max_per_user,
        );
        valid &= take(
            limit_change(
                &tr("Idle timeout"),
                &tr("s"),
                &idle_timeout_seconds.get_untracked(),
                current.idle_timeout_seconds,
                MIN_PI_IDLE_TIMEOUT_SECONDS,
                MAX_PI_IDLE_TIMEOUT_SECONDS,
            ),
            &mut changes.idle_timeout_seconds,
        );
        valid &= take(
            limit_change(
                &tr("Watchdog interval"),
                &tr("s"),
                &watchdog_interval_seconds.get_untracked(),
                current.watchdog_interval_seconds,
                MIN_PI_WATCHDOG_INTERVAL_SECONDS,
                MAX_PI_WATCHDOG_INTERVAL_SECONDS,
            ),
            &mut changes.watchdog_interval_seconds,
        );
        if !valid {
            return;
        }
        if changes == ServiceSettingsUpdate::default() {
            error.set(None);
            return;
        }
        saving.set(true);
        leptos::task::spawn_local(async move {
            match crate::api::update_service_settings(&changes).await {
                Ok(updated) => {
                    fill_limit_fields(
                        &updated,
                        pi_memory_mb,
                        max_instances,
                        max_per_user,
                        idle_timeout_seconds,
                        watchdog_interval_seconds,
                    );
                    saved.set(Some(updated));
                    error.set(None);
                }
                Err(message) => error.set(Some(message)),
            }
            saving.set(false);
        });
    };

    let on_change = Callback::new(move |()| save());
    let disabled =
        Signal::derive(move || saving.get() || saving_telegram.get() || saved.get().is_none());

    view! {
        <p class="admin-kicker">{move || tr("Service settings")}</p>
        {move || {
            error
                .get()
                .map(|message| view! { <p class="admin-error" role="alert">{message}</p> })
        }}
        <div class="settings-list">
            <LimitRow
                id="service-memory"
                name="piMemoryMb"
                title=tr_signal("Memory per pi")
                suffix=tr_signal("MB")
                value=pi_memory_mb
                disabled=disabled
                on_change=on_change
            />
            <LimitRow
                id="service-max-instances"
                name="maxInstances"
                title=tr_signal("Maximum instances")
                suffix=tr_signal("pcs")
                value=max_instances
                disabled=disabled
                on_change=on_change
            />
            <LimitRow
                id="service-max-per-user"
                name="maxPerUser"
                title=tr_signal("Maximum per user")
                suffix=tr_signal("pcs")
                value=max_per_user
                disabled=disabled
                on_change=on_change
            />
            <LimitRow
                id="service-idle-timeout"
                name="idleTimeoutSeconds"
                title=tr_signal("Idle timeout")
                suffix=tr_signal("s")
                value=idle_timeout_seconds
                disabled=disabled
                on_change=on_change
            />
            <LimitRow
                id="service-watchdog-interval"
                name="watchdogIntervalSeconds"
                title=tr_signal("Watchdog interval")
                suffix=tr_signal("s")
                value=watchdog_interval_seconds
                disabled=disabled
                on_change=on_change
            />
            <div class="settings-row">
                <div class="settings-row-head">
                    <div class="settings-row-title">{move || tr("Telegram bot")}</div>
                </div>
                {move || {
                    let Some(settings) = saved.get() else {
                        return ().into_any();
                    };
                    let telegram = settings.telegram;
                    if !telegram.configured {
                        return ().into_any();
                    }
                    if let Some(message) = telegram.error {
                        return view! {
                            <p class="telegram-status is-error" role="alert">{message}</p>
                        }
                            .into_any();
                    }
                    match telegram.bot_username {
                        Some(username) => {
                            let label = match telegram.bot_id {
                                Some(id) => format!("@{username} · {id}"),
                                None => format!("@{username}"),
                            };
                            view! { <p class="telegram-status">{label}</p> }.into_any()
                        }
                        None => view! {
                            <p class="telegram-status">{move || tr("Saved")}</p>
                        }
                            .into_any(),
                    }
                }}
                <div class="telegram-token-row">
                    <div class="field telegram-token-field">
                        <input
                            id="service-telegram-token"
                            name="telegramToken"
                            type="password"
                            autocomplete="off"
                            spellcheck="false"
                            prop:value=move || telegram_input.get()
                            placeholder=move || {
                                match saved
                                    .get()
                                    .and_then(|settings| settings.telegram.token_hint)
                                {
                                    Some(hint) => format!("••••{hint}"),
                                    None => tr("BotFather token"),
                                }
                            }
                            disabled=move || {
                                saving.get() || saving_telegram.get() || saved.get().is_none()
                            }
                            aria-label=move || tr("Telegram bot token")
                            on:input=move |event| {
                                telegram_input.set(event_target_value(&event));
                            }
                            on:keydown=move |event| {
                                if event.key() == "Enter" {
                                    event.prevent_default();
                                    save_telegram_token(
                                        telegram_input,
                                        saved,
                                        error,
                                        saving_telegram,
                                    );
                                }
                            }
                        />
                    </div>
                    <button
                        class="btn-primary"
                        type="button"
                        disabled=move || {
                            saving.get()
                                || saving_telegram.get()
                                || telegram_input.get().trim().is_empty()
                                || saved.get().is_none()
                        }
                        on:click=move |_| {
                            save_telegram_token(
                                telegram_input,
                                saved,
                                error,
                                saving_telegram,
                            );
                        }
                    >
                        {move || tr("Save")}
                    </button>
                    <Show when=move || {
                        saved.get().is_some_and(|settings| settings.telegram.configured)
                    }>
                        <button
                            class="btn-danger"
                            type="button"
                            disabled=move || saving.get() || saving_telegram.get()
                            on:click=move |_| {
                                remove_telegram_token(saved, error, saving_telegram);
                            }
                        >
                            {move || tr("Remove")}
                        </button>
                    </Show>
                </div>
            </div>
        </div>
    }
}

#[component]
fn LimitRow(
    id: &'static str,
    name: &'static str,
    title: Signal<String>,
    suffix: Signal<String>,
    value: RwSignal<String>,
    disabled: Signal<bool>,
    on_change: Callback<()>,
) -> impl IntoView {
    view! {
        <div class="settings-row">
            <div class="settings-row-head">
                <div class="settings-row-title">{move || title.get()}</div>
            </div>
            <div class="field service-limit-field">
                <input
                    id=id
                    name=name
                    type="text"
                    inputmode="numeric"
                    pattern="[0-9]*"
                    autocomplete="off"
                    spellcheck="false"
                    prop:value=move || value.get()
                    disabled=move || disabled.get()
                    aria-label=move || title.get()
                    on:input=move |event| value.set(event_target_value(&event))
                    on:change=move |_| on_change.run(())
                />
                <span class="field-suffix">{move || suffix.get()}</span>
            </div>
        </div>
    }
}

#[derive(Debug, PartialEq, Eq)]
enum LimitError {
    NotWholeNumber,
    OutOfRange,
}

/// Parse an edited limit, skipping fields whose text still matches the stored value.
/// A legacy out-of-range value in an untouched field must not block editing another one.
fn limit_value(raw: &str, current: u64, min: u64, max: u64) -> Result<Option<u64>, LimitError> {
    let raw = raw.trim();
    if raw == current.to_string() {
        return Ok(None);
    }
    let value: u64 = raw.parse().map_err(|_| LimitError::NotWholeNumber)?;
    if !(min..=max).contains(&value) {
        return Err(LimitError::OutOfRange);
    }
    Ok(Some(value))
}

fn limit_change(
    label: &str,
    unit: &str,
    raw: &str,
    current: u64,
    min: u64,
    max: u64,
) -> Result<Option<u64>, String> {
    limit_value(raw, current, min, max).map_err(|error| match error {
        LimitError::NotWholeNumber => tr("Enter a whole number."),
        LimitError::OutOfRange => trp(
            "{field} must be between {min} and {max} {unit}.",
            &[
                ("field", label),
                ("min", &min.to_string()),
                ("max", &max.to_string()),
                ("unit", unit),
            ],
        ),
    })
}

fn fill_limit_fields(
    settings: &ServiceSettings,
    pi_memory_mb: RwSignal<String>,
    max_instances: RwSignal<String>,
    max_per_user: RwSignal<String>,
    idle_timeout_seconds: RwSignal<String>,
    watchdog_interval_seconds: RwSignal<String>,
) {
    pi_memory_mb.set(settings.pi_memory_mb.to_string());
    max_instances.set(settings.max_instances.to_string());
    max_per_user.set(settings.max_per_user.to_string());
    idle_timeout_seconds.set(settings.idle_timeout_seconds.to_string());
    watchdog_interval_seconds.set(settings.watchdog_interval_seconds.to_string());
}

fn save_telegram_token(
    input: RwSignal<String>,
    saved: RwSignal<Option<ServiceSettings>>,
    error: RwSignal<Option<String>>,
    saving: RwSignal<bool>,
) {
    if saving.get_untracked() {
        return;
    }
    let token = input.get_untracked().trim().to_owned();
    if token.is_empty() {
        error.set(Some(tr("Paste the bot token first.")));
        return;
    }
    saving.set(true);
    leptos::task::spawn_local(async move {
        let changes = ServiceSettingsUpdate {
            telegram_token: Some(token),
            ..Default::default()
        };
        match crate::api::update_service_settings(&changes).await {
            Ok(updated) => {
                input.set(String::new());
                saved.update(|slot| {
                    if let Some(settings) = slot {
                        settings.telegram = updated.telegram;
                    }
                });
                error.set(None);
            }
            Err(message) => error.set(Some(message)),
        }
        saving.set(false);
    });
}

fn remove_telegram_token(
    saved: RwSignal<Option<ServiceSettings>>,
    error: RwSignal<Option<String>>,
    saving: RwSignal<bool>,
) {
    if saving.get_untracked() {
        return;
    }
    saving.set(true);
    leptos::task::spawn_local(async move {
        let changes = ServiceSettingsUpdate {
            clear_telegram_token: true,
            ..Default::default()
        };
        match crate::api::update_service_settings(&changes).await {
            Ok(updated) => {
                saved.update(|slot| {
                    if let Some(settings) = slot {
                        settings.telegram = updated.telegram;
                    }
                });
                error.set(None);
            }
            Err(message) => error.set(Some(message)),
        }
        saving.set(false);
    });
}

// The language picker: a trigger button with a listbox of the panel's languages.
#[component]
fn LanguageCombo(
    #[prop(into)] value: Signal<String>,
    /// The English source of the `aria-label`, translated in the view so a language switch
    /// re-renders it.
    label: &'static str,
    on_change: Callback<String>,
) -> impl IntoView {
    let open = RwSignal::new(false);
    let active = RwSignal::new(-1i32);
    let root = NodeRef::<html::Div>::new();
    let trigger = NodeRef::<html::Button>::new();

    // `useId` in React: the trigger, the menu and its options share one id.
    let list_id = next_combo_id();
    let controls_id = list_id.clone();
    let active_id = list_id.clone();
    let menu_id = list_id.clone();

    let show = move || {
        active.set(
            LANGUAGES
                .iter()
                .position(|language| *language == value.get())
                .map_or(-1, |index| index as i32),
        );
        open.set(true);
    };

    let close = move |focus: bool| {
        open.set(false);
        if focus {
            if let Some(trigger) = trigger.get_untracked() {
                let _ = trigger.focus();
            }
        }
    };

    let choose = move |index: usize| {
        if let Some(language) = LANGUAGES.get(index) {
            on_change.run((*language).to_owned());
            close(true);
        }
    };

    // A click anywhere else closes the menu, like the React `document` listener.
    let on_mouse_down = window_event_listener(ev::mousedown, move |event| {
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
    on_cleanup(move || on_mouse_down.remove());

    let on_key_down = move |event: web_sys::KeyboardEvent| match event.key().as_str() {
        "ArrowDown" | "ArrowUp" => {
            event.prevent_default();
            if !open.get_untracked() {
                show();
                return;
            }
            let down = event.key() == "ArrowDown";
            active.update(|index| {
                *index = if down {
                    (*index + 1).min(LANGUAGES.len() as i32 - 1)
                } else {
                    (*index - 1).max(0)
                };
            });
        }
        "Enter" | " " => {
            event.prevent_default();
            if !open.get_untracked() {
                show();
                return;
            }
            let index = active.get_untracked();
            choose(if index < 0 { 0 } else { index as usize });
        }
        "Escape" => {
            if !open.get_untracked() {
                return;
            }
            event.prevent_default();
            event.stop_propagation();
            close(true);
        }
        "Tab" if open.get_untracked() => close(false),
        _ => {}
    };

    view! {
        <div
            class=move || format!("combo lang-combo{}", if open.get() { " is-open" } else { "" })
            node_ref=root
        >
            <button
                node_ref=trigger
                class="combo-control combo-trigger"
                type="button"
                aria-haspopup="listbox"
                aria-expanded=move || open.get().to_string()
                aria-controls=controls_id
                aria-label=move || tr(label)
                aria-activedescendant=move || {
                    let index = active.get();
                    if open.get() && index >= 0 {
                        Some(format!("{active_id}-{index}"))
                    } else {
                        None
                    }
                }
                on:click=move |_| {
                    if open.get() { close(true) } else { show() }
                }
                on:keydown=on_key_down
            >
                <span class="combo-value">{move || label_for(&value.get())}</span>
                <span class="combo-chevron" aria-hidden="true">
                    <ChevronDownIcon />
                </span>
            </button>
            <Show when=move || open.get()>
                <div class="combo-menu" id=menu_id.clone() role="listbox">
                    {LANGUAGES
                        .iter()
                        .enumerate()
                        .map(|(index, language)| {
                            let language = *language;
                            view! {
                                <button
                                    id=format!("{list_id}-{index}")
                                    class=move || format!(
                                        "combo-option{}{}",
                                        if language == value.get() { " is-selected" } else { "" },
                                        if index as i32 == active.get() { " is-active" } else { "" },
                                    )
                                    type="button"
                                    role="option"
                                    aria-selected=move || (language == value.get()).to_string()
                                    on:mousedown=move |event| event.prevent_default()
                                    on:click=move |_| choose(index)
                                >
                                    <RowText name=Signal::derive(move || language_name(language))>
                                        {move || language.to_uppercase()}
                                    </RowText>
                                    <span class="combo-check" aria-hidden="true">
                                        <CheckIcon />
                                    </span>
                                </button>
                            }
                        })
                        .collect_view()}
                </div>
            </Show>
        </div>
    }
}

/// The time-zone picker: a searchable list of IANA zones with a live local-time preview.
#[component]
fn TimezoneCombo(
    #[prop(into)] value: Signal<String>,
    /// The English source of the `aria-label`, translated in the view so a language switch
    /// re-renders it.
    label: &'static str,
    on_change: Callback<String>,
) -> impl IntoView {
    let open = RwSignal::new(false);
    let query = RwSignal::new(String::new());
    let active = RwSignal::new(0i32);
    let now = RwSignal::new(js::now_millis());
    let root = NodeRef::<html::Div>::new();
    let trigger = NodeRef::<html::Button>::new();
    let search = NodeRef::<html::Input>::new();
    let detected = js::browser_timezone();

    let zones = {
        let mut list = js::timezone_choices();
        if list.is_empty() {
            list.extend(
                [
                    "UTC",
                    "Europe/London",
                    "Europe/Dublin",
                    "Europe/Berlin",
                    "Europe/Paris",
                    "Europe/Moscow",
                    "America/New_York",
                    "America/Chicago",
                    "America/Denver",
                    "America/Los_Angeles",
                    "Asia/Tokyo",
                    "Asia/Singapore",
                    "Asia/Shanghai",
                    "Asia/Kolkata",
                    "Asia/Dubai",
                    "Australia/Sydney",
                    "Pacific/Auckland",
                ]
                .into_iter()
                .map(str::to_owned),
            );
        }
        if !list.iter().any(|zone| zone == "UTC") {
            list.push("UTC".to_owned());
        }
        if let Some(zone) = detected.as_ref() {
            if js::timezone_valid(zone) && !list.iter().any(|item| item == zone) {
                list.push(zone.clone());
            }
        }
        let selected = value.get_untracked();
        if js::timezone_valid(&selected) && !list.iter().any(|item| item == &selected) {
            list.push(selected);
        }
        list.sort();
        list
    };

    let filtered = Memo::new(move |_| {
        let needle = query.get().trim().to_lowercase().replace('_', " ");
        let mut out: Vec<String> = zones
            .iter()
            .filter(|zone| {
                needle.is_empty() || zone.to_lowercase().replace('_', " ").contains(&needle)
            })
            .cloned()
            .collect();
        if needle.is_empty() {
            // The browser's own zone and UTC are the two suggestions worth seeing first.
            out.sort_by_key(|zone| {
                if detected.as_deref() == Some(zone.as_str()) {
                    0
                } else if zone == "UTC" {
                    1
                } else {
                    2
                }
            });
        }
        out
    });

    let combo_id = RwSignal::new(next_combo_id());

    let show = move || {
        query.set(String::new());
        let selected = filtered.get_untracked();
        active.set(
            selected
                .iter()
                .position(|zone| zone == &value.get_untracked())
                .map_or(0, |index| index as i32),
        );
        open.set(true);
        js::request_animation_frame(move || {
            if let Some(input) = search.get_untracked() {
                let _ = input.focus();
            }
        });
    };

    let close = move |focus: bool| {
        open.set(false);
        if focus {
            if let Some(trigger) = trigger.get_untracked() {
                let _ = trigger.focus();
            }
        }
    };

    let choose = move |index: usize| {
        if let Some(zone) = filtered.get_untracked().get(index).cloned() {
            on_change.run(zone);
            close(true);
        }
    };

    let on_mouse_down = window_event_listener(ev::mousedown, move |event| {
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
    on_cleanup(move || on_mouse_down.remove());

    // The preview is live: it ticks every second while the screen is mounted.
    let alive = Alive::new();
    on_cleanup({
        let alive = alive.clone();
        move || alive.dispose()
    });
    leptos::task::spawn_local(async move {
        loop {
            TimeoutFuture::new(1000).await;
            if !alive.is_alive() {
                break;
            }
            now.set(js::now_millis());
        }
    });

    let on_trigger_key = move |event: web_sys::KeyboardEvent| match event.key().as_str() {
        "ArrowDown" | "ArrowUp" | "Enter" | " " => {
            event.prevent_default();
            show();
        }
        "Escape" if open.get_untracked() => {
            event.prevent_default();
            event.stop_propagation();
            close(true);
        }
        _ => {}
    };

    let on_search_key = move |event: web_sys::KeyboardEvent| match event.key().as_str() {
        "ArrowDown" | "ArrowUp" => {
            event.prevent_default();
            let down = event.key() == "ArrowDown";
            let len = filtered.get_untracked().len() as i32;
            active.update(|index| {
                *index = if down {
                    (*index + 1).min(len - 1)
                } else {
                    (*index - 1).max(0)
                };
            });
        }
        "Enter" => {
            event.prevent_default();
            let index = active.get_untracked();
            choose(if index < 0 { 0 } else { index as usize });
        }
        "Escape" => {
            event.prevent_default();
            event.stop_propagation();
            close(true);
        }
        "Tab" => close(false),
        _ => {}
    };

    view! {
        <div class="timezone-field">
            <div
                class=move || format!("combo timezone-combo{}", if open.get() { " is-open" } else { "" })
                node_ref=root
            >
                <button
                    node_ref=trigger
                    class="combo-control combo-trigger"
                    type="button"
                    role="combobox"
                    aria-haspopup="listbox"
                    aria-expanded=move || open.get().to_string()
                    aria-controls=move || combo_id.get()
                    aria-label=move || tr(label)
                    on:click=move |_| {
                        if open.get() { close(true) } else { show() }
                    }
                    on:keydown=on_trigger_key
                >
                    <span class="combo-value">{move || value.get()}</span>
                    <span class="combo-chevron" aria-hidden="true">
                        <ChevronDownIcon />
                    </span>
                </button>
                <Show when=move || open.get()>
                    {move || {
                        view! {
                            <div class="combo-menu timezone-menu">
                                <div class="timezone-search">
                                    <span class="combo-search-icon" aria-hidden="true">
                                        <SearchIcon />
                                    </span>
                                    <input
                                        node_ref=search
                                        id=move || format!("{}-search", combo_id.get())
                                        name="timezone-search"
                                        class="timezone-search-input"
                                        type="text"
                                        role="searchbox"
                                        autocomplete="off"
                                        spellcheck="false"
                                        placeholder=move || tr("Search time zones…")
                                        aria-label=move || tr("Search time zones")
                                        aria-controls=move || combo_id.get()
                                        aria-activedescendant=move || {
                                            let index = active.get();
                                            if open.get() && index >= 0 {
                                                Some(format!("{}-{index}", combo_id.get_untracked()))
                                            } else {
                                                None
                                            }
                                        }
                                        on:input=move |event| {
                                            query.set(event_target_value(&event));
                                            active.set(0);
                                        }
                                        on:keydown=on_search_key
                                    />
                                </div>
                                <div class="timezone-list" id=move || combo_id.get() role="listbox">
                                    {move || {
                                        let prefix = combo_id.get_untracked();
                                        let options = filtered.get();
                                        if options.is_empty() {
                                            return view! {
                                                <div class="combo-empty">{tr("No time zones found")}</div>
                                            }
                                                .into_any();
                                        }
                                        options
                                            .into_iter()
                                            .enumerate()
                                            .map(|(index, zone)| {
                                                let option_id = format!("{prefix}-{index}");
                                                let zone_for_label = zone.clone();
                                                let zone_for_class = zone.clone();
                                                let zone_for_aria = zone.clone();
                                                view! {
                                                    <button
                                                        id=option_id
                                                        class=move || format!(
                                                            "combo-option timezone-option{}{}",
                                                            if zone_for_class == value.get() { " is-selected" } else { "" },
                                                            if index as i32 == active.get() { " is-active" } else { "" },
                                                        )
                                                        type="button"
                                                        role="option"
                                                        aria-selected=move || (zone_for_aria == value.get()).to_string()
                                                        on:mousedown=move |event| event.prevent_default()
                                                        on:click=move |_| choose(index)
                                                    >
                                                        <span class="timezone-zone">{zone_for_label}</span>
                                                        <span class="combo-check" aria-hidden="true">
                                                            <CheckIcon />
                                                        </span>
                                                    </button>
                                                }
                                            })
                                            .collect_view()
                                            .into_any()
                                    }}
                                </div>
                            </div>
                        }
                    }}
                </Show>
            </div>
            <div class="timezone-preview" role="status" aria-live="polite">
                <span class="timezone-offset">{move || js::timezone_offset(&value.get())}</span>
                <span class="timezone-sep" aria-hidden="true">"·"</span>
                <span class="timezone-local">
                    {move || {
                        let _ = current();
                        js::timezone_preview(&value.get(), &current(), now.get() as f64)
                    }}
                </span>
            </div>
        </div>
    }
}

/// React's `useId`: a unique id shared by the trigger, the menu and its options.
fn next_combo_id() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("lang-combo-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

fn label_for(value: &str) -> String {
    if LANGUAGES.contains(&value) {
        language_name(value)
    } else {
        value.to_uppercase()
    }
}

/// The language's own name: `ru` is shown in Russian, not as the English word.
fn language_name(value: &str) -> String {
    let locales = js_sys::Array::of1(&JsValue::from_str(value));
    let options = js_sys::Object::new();
    let _ = js_sys::Reflect::set(
        &options,
        &JsValue::from_str("type"),
        &JsValue::from_str("language"),
    );
    let names = js_sys::Intl::DisplayNames::new(&locales, &options);
    let Some(name) = names.of(value).and_then(|name| name.as_string()) else {
        return value.to_owned();
    };
    let mut characters = name.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().collect::<String>() + characters.as_str(),
        None => value.to_owned(),
    }
}

fn meta_line(person: &Profile, telegram: &str) -> String {
    let telegram = if telegram.is_empty() {
        String::new()
    } else {
        format!("@{telegram}")
    };
    [person.login.clone(), role_label(&person.role), telegram]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The `@` and any whitespace are dropped as they are typed, as the React input does.
fn clean_telegram(value: &str) -> String {
    value
        .trim_start_matches('@')
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{limit_value, LimitError};

    #[test]
    fn an_unchanged_limit_skips_range_checks() {
        assert_eq!(limit_value("5000", 5000, 1, 1000), Ok(None));
        assert_eq!(limit_value(" 0 ", 0, 1, 1000), Ok(None));
    }

    #[test]
    fn an_edited_limit_must_be_a_whole_number_in_range() {
        assert_eq!(limit_value("1", 20, 1, 1000), Ok(Some(1)));
        assert_eq!(limit_value("1000", 20, 1, 1000), Ok(Some(1000)));
        assert_eq!(limit_value("0", 20, 1, 1000), Err(LimitError::OutOfRange));
        assert_eq!(
            limit_value("1001", 20, 1, 1000),
            Err(LimitError::OutOfRange)
        );
        assert_eq!(
            limit_value("-1", 20, 1, 1000),
            Err(LimitError::NotWholeNumber)
        );
        assert_eq!(
            limit_value("abc", 20, 1, 1000),
            Err(LimitError::NotWholeNumber)
        );
    }
}
