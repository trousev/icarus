//! The Plugins screen: one row per compiled plugin and its switch.
//!
//! The list is the whole screen: what a plugin contributes is read in its details, and its
//! settings are not here. It reads the same `GET /api/plugins` the navigation reads, so "what
//! exists" has one answer.

use icarus_panel_kit::i18n::{tr, trp};
use leptos::prelude::*;

use crate::api::{self, PluginSummary};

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
        <p class="admin-kicker">{move || tr("AI capabilities")}</p>
        <div class="cap-head">
            <h2 class="cap-title">{move || tr("Plugins")}</h2>
            <p class="cap-desc">
                {move || {
                    tr(
                        "Plugins give the agent new tools, objects, settings and model calls. Switching one on switches its dependencies on first; a plugin another enabled plugin needs cannot be switched off.",
                    )
                }}
            </p>
        </div>
        {move || error.get().map(|message| view! { <p class="admin-error" role="alert">{message}</p> })}
        {move || {
            let plugins = list.get();
            (!plugins.is_empty())
                .then(|| {
                    let enabled = plugins.iter().filter(|plugin| plugin.enabled).count();
                    let on = enabled.to_string();
                    let total = plugins.len().to_string();
                    view! {
                        <div class="ext-toolbar">
                            <div class="ext-counter">
                                {trp(
                                    "Enabled {on} of {total}",
                                    &[("on", &on), ("total", &total)],
                                )}
                            </div>
                            <div class="ext-hint">{tr("The checkbox turns a plugin on or off.")}</div>
                        </div>
                        <div class="ext-list">
                            {plugins
                                .iter()
                                .map(|plugin| {
                                    let requires = plugin
                                        .requires
                                        .iter()
                                        .filter_map(|id| {
                                            plugins
                                                .iter()
                                                .find(|other| &other.id == id)
                                                .map(|other| (other.name.clone(), other.enabled))
                                        })
                                        .collect::<Vec<_>>();
                                    let dependents = plugins
                                        .iter()
                                        .filter(|other| other.requires.contains(&plugin.id))
                                        .map(|other| (other.name.clone(), other.enabled))
                                        .collect::<Vec<_>>();
                                    view! {
                                        <PluginRow
                                            plugin=plugin.clone()
                                            requires=requires
                                            dependents=dependents
                                            error=error
                                            on_change=refresh
                                        />
                                    }
                                })
                                .collect_view()}
                        </div>
                    }
                })
        }}
    }
}

#[component]
fn PluginRow(
    plugin: PluginSummary,
    requires: Vec<(String, bool)>,
    dependents: Vec<(String, bool)>,
    error: RwSignal<Option<String>>,
    on_change: Callback<()>,
) -> impl IntoView {
    let id = plugin.id.clone();
    let name = plugin.name.clone();
    let description = plugin.description.clone();
    let enabled = plugin.enabled;
    let can_switch = plugin.blocked.is_none();
    let tools = plugin.tools.clone();
    let mut tags = Vec::new();
    for capability in &plugin.capabilities {
        if let Some(tag) = capability_tag(capability) {
            if !tags.iter().any(|(label, _)| label == &tag.0) {
                tags.push(tag);
            }
        }
    }
    let tools_tag = tr("Tools");
    if !tools.is_empty() && !tags.iter().any(|(label, _)| label == &tools_tag) {
        tags.push((tools_tag, "tools"));
    }
    let needed_by = dependents
        .iter()
        .filter(|(_, on)| *on)
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();

    let label = trp("Turn {name} on or off", &[("name", &name)]);
    let open = RwSignal::new(false);
    let pending = RwSignal::new(false);

    let toggle = {
        let id = id.clone();
        move |event| {
            let id = id.clone();
            let enabled = event_target_checked(&event);
            pending.set(true);
            leptos::task::spawn_local(async move {
                match api::toggle_plugin(&id, enabled).await {
                    Ok(()) => error.set(None),
                    Err(cause) => error.set(Some(cause)),
                }
                pending.set(false);
                on_change.run(());
            });
        }
    };

    view! {
        <div class=if enabled { "ext-row" } else { "ext-row is-disabled" }>
            <div class="ext-head">
                <input
                    class="memory-check ext-check"
                    type="checkbox"
                    prop:checked=enabled
                    disabled=move || !can_switch || pending.get()
                    aria-label=label
                    on:change=toggle
                />
                <div class="ext-title-line">
                    <div class="ext-name">{name.clone()}</div>
                    {(!tags.is_empty())
                        .then(|| {
                            view! {
                                <div class="ext-tags">
                                    {tags
                                        .iter()
                                        .map(|(label, class)| {
                                            view! {
                                                <span class=format!("ext-tag ext-tag--{class}")>
                                                    {label.clone()}
                                                </span>
                                            }
                                        })
                                        .collect_view()}
                                </div>
                            }
                        })}
                    {(!needed_by.is_empty())
                        .then(|| {
                            view! {
                                <span class="ext-note">
                                    {trp(
                                        "Still needed by {list}.",
                                        &[("list", &needed_by.join(", "))],
                                    )}
                                </span>
                            }
                        })}
                </div>
                <div class="ext-desc-line">
                    <span class="ext-desc">{description}</span>
                    <button
                        class="ext-more"
                        type="button"
                        aria-expanded=move || open.get().to_string()
                        on:click=move |_| open.update(|open| *open = !*open)
                    >
                        {move || if open.get() { tr("Collapse") } else { tr("Details") }}
                    </button>
                </div>
            </div>
            {move || {
                open.get()
                    .then(|| {
                        view! {
                            <div class="ext-details">
                                <div class="ext-section">
                                    <div class="ext-section-label">{tr("Tools")}</div>
                                    <div class="ext-tool-list">
                                        {if tools.is_empty() {
                                            view! {
                                                <span class="ext-note">
                                                    {tr("The agent gets no new tools.")}
                                                </span>
                                            }
                                                .into_any()
                                        } else {
                                            tools
                                                .iter()
                                                .map(|tool| view! { <span class="ext-tool">{tool.clone()}</span> })
                                                .collect_view()
                                                .into_any()
                                        }}
                                    </div>
                                </div>
                                <div class="ext-section">
                                    <div class="ext-section-label">{tr("Depends on")}</div>
                                    <div class="ext-dep-list">
                                        {if requires.is_empty() {
                                            view! { <span class="ext-note">{tr("No dependencies.")}</span> }
                                                .into_any()
                                        } else {
                                            requires
                                                .iter()
                                                .map(|(name, on)| {
                                                    view! {
                                                        <span class=if *on { "ext-dep" } else { "ext-dep is-off" }>
                                                            <span class="ext-dep-dot"></span>
                                                            <span>{name.clone()}</span>
                                                        </span>
                                                    }
                                                })
                                                .collect_view()
                                                .into_any()
                                        }}
                                    </div>
                                </div>
                                <div class="ext-section">
                                    <div class="ext-section-label">{tr("Needed for")}</div>
                                    <div class="ext-dep-list">
                                        {if dependents.is_empty() {
                                            view! {
                                                <span class="ext-note">
                                                    {tr("No other plugin depends on it.")}
                                                </span>
                                            }
                                                .into_any()
                                        } else {
                                            dependents
                                                .iter()
                                                .map(|(name, on)| {
                                                    view! {
                                                        <span class=if *on { "ext-dep" } else { "ext-dep is-off" }>
                                                            <span class="ext-dep-dot"></span>
                                                            <span>{name.clone()}</span>
                                                        </span>
                                                    }
                                                })
                                                .collect_view()
                                                .into_any()
                                        }}
                                    </div>
                                </div>
                            </div>
                        }
                    })
            }}
        </div>
    }
}

/// A capability as the list shows it: what the agent gains, not how the host grants it.
fn capability_tag(capability: &str) -> Option<(String, &'static str)> {
    Some(match capability {
        "tools" => (tr("Tools"), "tools"),
        "objects" => (tr("Objects"), "objects"),
        "settings" => (tr("Settings"), "settings"),
        "model" => (tr("Model"), "model"),
        "promptInspect" => (tr("Prompt inspection"), "settings"),
        _ if capability.starts_with("prompt:") => (tr("Prompt"), "settings"),
        _ => return None,
    })
}
