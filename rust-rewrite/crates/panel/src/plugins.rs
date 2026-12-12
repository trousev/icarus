//! The Plugins screen: every compiled plugin, its switch, its capabilities and its settings.
//!
//! This is the one screen the engine adds to "AI capabilities" (D13). It reads the same
//! `GET /api/plugins` the navigation reads, so "what exists" has one answer.

use icarus_panel_kit::{
    i18n::{tr, trp},
    parts::{tr_signal, BlockTitle},
};
use leptos::prelude::*;
use serde_json::Value;

use crate::api::{self, PluginSetting, PluginSummary};

/// `on_change` tells the app that the plugin list changed, so the sidebar shows the new pages.
#[component]
pub fn Plugins(on_change: Callback<()>) -> impl IntoView {
    let list = RwSignal::new(Vec::<PluginSummary>::new());
    let error = RwSignal::new(None::<String>);
    let version = RwSignal::new(0u32);

    Effect::new(move |_| {
        let _ = version.get();
        leptos::task::spawn_local(async move {
            match api::list_plugins().await {
                Ok(plugins) => {
                    list.set(plugins);
                    error.set(None);
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    let refresh = Callback::new(move |()| {
        version.update(|value| *value += 1);
        on_change.run(());
    });

    view! {
        <div class="admin-head">
            <BlockTitle title=tr_signal("Plugins") />
            <p class="settings-row-desc">
                {move || {
                    tr(
                        "Every AI mechanic here is a plugin: switching one on adds its prompt sections, tools and pages. Group and personal choices are settings, not switches.",
                    )
                }}
            </p>
        </div>
        {move || error.get().map(|message| view! { <p class="admin-error" role="alert">{message}</p> })}
        <div class="settings-rows">
            {move || {
                list.get()
                    .into_iter()
                    .map(|plugin| {
                        view! { <PluginCard plugin=plugin on_change=refresh /> }
                    })
                    .collect_view()
            }}
        </div>
        <div class="settings-row">
            <div class="settings-row-head">
                <div class="settings-row-title">{tr("Adding a plugin")}</div>
                <div class="settings-row-desc">
                    {tr(
                        "A plugin is a crate in the installation's pluginset: compiled into the service, switched on here, and deployed by the same migration run.",
                    )}
                </div>
            </div>
        </div>
    }
}

#[component]
fn PluginCard(plugin: PluginSummary, on_change: Callback<()>) -> impl IntoView {
    let id = plugin.id.clone();
    let enabled = plugin.enabled;
    let can_switch = plugin.blocked.is_none();
    let blocked = plugin.blocked.clone().unwrap_or_default();
    let capabilities = plugin.capabilities.clone();
    let requires = plugin.requires.clone();
    let tools = plugin.tools.clone();
    let name = plugin.name.clone();
    let version = plugin.version.clone();
    let default_on = plugin.default_on;

    let toggle = {
        let id = id.clone();
        move |_| {
            let id = id.clone();
            leptos::task::spawn_local(async move {
                if api::toggle_plugin(&id, !enabled).await.is_ok() {
                    on_change.run(());
                }
            });
        }
    };

    view! {
        <div class="settings-row">
            <div class="settings-row-head">
                <div class="settings-row-title">
                    {name.clone()}
                    <span class="provider-badge">{format!("v{version}")}</span>
                </div>
                <div class="settings-row-desc">
                    {if requires.is_empty() {
                        tr("Standalone.")
                    } else {
                        trp("Needs {list}.", &[("list", &requires.join(", "))])
                    }}
                </div>
            </div>
            <div class="plugin-caps">
                {capabilities
                    .iter()
                    .map(|capability| view! { <span class="provider-badge">{capability.clone()}</span> })
                    .collect_view()}
            </div>
            {(!tools.is_empty())
                .then(|| {
                    view! {
                        <div class="settings-row-desc">
                            {trp("Tools: {list}", &[("list", &tools.join(", "))])}
                        </div>
                    }
                })}
            {(!blocked.is_empty())
                .then(|| view! { <div class="settings-row-desc">{blocked.clone()}</div> })}
            <div class="plugin-controls">
                <button
                    class=if enabled { "btn-primary" } else { "btn-ghost" }
                    type="button"
                    disabled=!can_switch
                    on:click=toggle
                >
                    {if enabled { tr("On") } else { tr("Off") }}
                </button>
                <span class="settings-row-desc">
                    {if enabled {
                        tr("Contributes to the prompt, the tools and the pages.")
                    } else if default_on {
                        tr("Off by the administrator's choice; a fresh installation starts with it on.")
                    } else {
                        tr("Off: nothing of it reaches a conversation.")
                    }}
                </span>
            </div>
            {enabled
                .then(|| view! { <SettingsForm plugin=id.clone() on_change=on_change /> })}
        </div>
    }
}

/// The declared settings of one plugin, edited at the scope the declaration allows: a person's
/// own scope when it is declared, otherwise the installation's.
#[component]
fn SettingsForm(plugin: String, on_change: Callback<()>) -> impl IntoView {
    let settings = RwSignal::new(Vec::<PluginSetting>::new());
    let error = RwSignal::new(None::<String>);
    let version = RwSignal::new(0u32);
    let id = plugin.clone();

    Effect::new(move |_| {
        let _ = version.get();
        let id = id.clone();
        leptos::task::spawn_local(async move {
            match api::plugin_settings(&id).await {
                Ok(list) => {
                    settings.set(list);
                    error.set(None);
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    let save = {
        let id = plugin.clone();
        Callback::new(move |(key, scope, value): (String, String, Value)| {
            let id = id.clone();
            leptos::task::spawn_local(async move {
                if api::write_plugin_setting(&id, &key, &scope, value)
                    .await
                    .is_ok()
                {
                    on_change.run(());
                }
            });
        })
    };

    view! {
        {move || error.get().map(|message| view! { <p class="admin-error" role="alert">{message}</p> })}
        {move || {
            settings
                .get()
                .into_iter()
                .map(|setting| {
                    let scope = if setting.scopes.iter().any(|scope| scope == "user") {
                        "user"
                    } else {
                        "install"
                    };
                    let key = setting.key.clone();
                    let scope = scope.to_owned();
                    let kind = setting.kind.clone();
                    let options = setting.options.clone();
                    let current = setting.value.clone();
                    let as_text = match &current {
                        Value::Null => String::new(),
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    };
                    let checked = current.as_bool().unwrap_or(false);
                    let label = setting.name.clone();
                    view! {
                        <div class="plugin-setting">
                            <div class="settings-row-desc">{label}</div>
                            {match kind.as_str() {
                                "bool" => {
                                    view! {
                                        <input
                                            type="checkbox"
                                            prop:checked=checked
                                            on:change=move |event| {
                                                let value = Value::Bool(event_target_checked(&event));
                                                save.run((key.clone(), scope.clone(), value));
                                            }
                                        />
                                    }
                                        .into_any()
                                }
                                "select" => {
                                    view! {
                                        <div class="select-wrap">
                                            <select
                                                class="select"
                                                on:change=move |event| {
                                                    let value = Value::String(event_target_value(&event));
                                                    save.run((key.clone(), scope.clone(), value));
                                                }
                                            >
                                                {options
                                                    .iter()
                                                    .map(|option| {
                                                        view! {
                                                            <option value=option.clone() selected=option == &as_text>
                                                                {if option.is_empty() {
                                                                    tr("No choice").to_owned()
                                                                } else {
                                                                    option.clone()
                                                                }}
                                                            </option>
                                                        }
                                                    })
                                                    .collect_view()}
                                            </select>
                                        </div>
                                    }
                                        .into_any()
                                }
                                _ => {
                                    view! {
                                        <label class="field">
                                            <span class="field-prefix">
                                                {if kind == "secret" { "*" } else { "=" }}
                                            </span>
                                            <input
                                                type=if kind == "secret" { "password" } else { "text" }
                                                prop:value=as_text
                                                on:change=move |event| {
                                                    let value = Value::String(event_target_value(&event));
                                                    save.run((key.clone(), scope.clone(), value));
                                                }
                                            />
                                        </label>
                                    }
                                        .into_any()
                                }
                            }}
                        </div>
                    }
                })
                .collect_view()
        }}
    }
}
