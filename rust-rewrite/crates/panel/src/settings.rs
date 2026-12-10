// The profile screen: the person, their avatar and the settings that become functional later.

use std::sync::atomic::{AtomicUsize, Ordering};

use icarus_core::Profile;
use leptos::prelude::*;
use leptos::{ev, html};
use wasm_bindgen::{JsCast, JsValue};

use crate::i18n::{tr, trp, LANGUAGES};
use crate::icons::{CheckIcon, ChevronDownIcon, PencilIcon, ShieldIcon, XIcon};
use crate::route::SettingsSection;

#[component]
pub fn Settings(
    profile: Signal<Option<Profile>>,
    section: SettingsSection,
    on_avatar_change: Action<web_sys::File, Result<Profile, String>>,
    on_avatar_clear: Action<(), Result<Profile, String>>,
    on_ui_language_change: Action<String, Result<Profile, String>>,
) -> impl IntoView {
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
                                on_ui_language_change=on_ui_language_change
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
    on_ui_language_change: Action<String, Result<Profile, String>>,
) -> impl IntoView {
    let telegram = RwSignal::new(initial.telegram.clone().unwrap_or_default());
    let bot_language = RwSignal::new(initial.bot_language.clone());
    let ui_language = RwSignal::new(initial.ui_language.clone());
    let error = RwSignal::new(None::<String>);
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
    let language_pending = on_ui_language_change.pending();
    let language_value = on_ui_language_change.value();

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
        on_ui_language_change.dispatch(language);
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
        if language_pending.get() {
            error.set(None);
        } else if let Some(Err(message)) = language_value.get() {
            if let Some(person) = profile.get_untracked() {
                ui_language.set(person.ui_language);
            }
            error.set(Some(trp(
                "Could not change the language: {message}",
                &[("message", message.as_str())],
            )));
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
            <div class="admin-head-text">
                <h1>{move || person.get().display_name}</h1>
                <p class="admin-head-meta">
                    {move || meta_line(&person.get(), &telegram.get())}
                </p>
            </div>
        </header>

        {move || {
            error
                .get()
                .map(|message| view! { <p class="settings-hint" role="status">{message}</p> })
        }}

        <section class="admin-block">
            <h2 class="admin-label">{move || tr("User settings")}</h2>
            <div class="settings-list">
                <div class="settings-row">
                    <div class="settings-row-head">
                        <div class="settings-row-title">{move || tr("System login")}</div>
                        <div class="settings-row-desc">
                            {move || tr("Provided by the system and cannot be changed.")}
                        </div>
                    </div>
                    <div class="field is-readonly">
                        <input
                            type="text"
                            prop:value=move || person.get().login
                            readonly=true
                            tabindex="-1"
                            aria-label=move || tr("System login")
                        />
                    </div>
                </div>

                <div class="settings-row">
                    <div class="settings-row-head">
                        <div class="settings-row-title">{move || tr("Telegram")}</div>
                        <div class="settings-row-desc">
                            {move || tr("The account the bot access is linked to.")}
                        </div>
                    </div>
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
                        />
                    </div>
                </div>

                <div class="settings-row">
                    <div class="settings-row-head">
                        <div class="settings-row-title">{move || tr("Bot reply language")}</div>
                        <div class="settings-row-desc">
                            {move || tr("The language the bot answers this person in.")}
                        </div>
                    </div>
                    <LanguageCombo
                        value=bot_language
                        label="Bot reply language"
                        on_change=Callback::new(move |language: String| bot_language.set(language))
                    />
                </div>

                <div class="settings-row">
                    <div class="settings-row-head">
                        <div class="settings-row-title">{move || tr("Interface language")}</div>
                        <div class="settings-row-desc">
                            {move || tr("The Icarus interface language for this person.")}
                        </div>
                    </div>
                    <LanguageCombo
                        value=ui_language
                        label="Interface language"
                        on_change=Callback::new(move |language: String| change_language(language))
                    />
                </div>
            </div>
        </section>
    }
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
                                    <span class="combo-option-text">
                                        <span class="combo-option-name">
                                            {language_name(language)}
                                        </span>
                                        <span class="combo-option-sub">
                                            {language.to_uppercase()}
                                        </span>
                                    </span>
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

fn role_label(role: &str) -> String {
    match role {
        "admin" => tr("Administrator"),
        "user" => tr("User"),
        _ => tr("Guest"),
    }
}

fn initials(name: &str) -> String {
    let letters: String = name
        .split_whitespace()
        .take(2)
        .filter_map(|part| part.chars().next())
        .collect();
    let letters = letters.to_uppercase();
    if letters.is_empty() {
        "?".to_owned()
    } else {
        letters
    }
}

/// The `@` and any whitespace are dropped as they are typed, as the React input does.
fn clean_telegram(value: &str) -> String {
    value
        .trim_start_matches('@')
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect()
}
