//! The Personalities page: the plugin's own screen, rendered from its own route.

use icarus_panel_kit::{
    http::{get, request_json},
    i18n::{tr, trp},
    parts::{tr_signal, BlockTitle},
};
use leptos::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize)]
struct Persona {
    id: String,
    name: String,
    description: String,
}

#[derive(Clone, Debug, Deserialize)]
struct Group {
    id: String,
    name: String,
    persona: String,
}

#[derive(Clone, Debug, Deserialize)]
struct Overview {
    personas: Vec<Persona>,
    groups: Vec<Group>,
    effective: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingWrite<'a> {
    key: &'a str,
    scope: &'a str,
    scope_id: Option<&'a str>,
    value: &'a str,
}

pub fn page() -> impl IntoView {
    let data = RwSignal::new(None::<Overview>);
    let error = RwSignal::new(None::<String>);
    let version = RwSignal::new(0u32);

    Effect::new(move |_| {
        let _ = version.get();
        leptos::task::spawn_local(async move {
            match get::<Overview>("/api/plugins/personas/data/overview").await {
                Ok(overview) => {
                    data.set(Some(overview));
                    error.set(None);
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    let save = move |group: Option<String>, persona: String| {
        leptos::task::spawn_local(async move {
            let request = SettingWrite {
                key: "persona",
                scope: if group.is_some() { "group" } else { "install" },
                scope_id: group.as_deref(),
                value: &persona,
            };
            let result: Result<serde_json::Value, String> =
                request_json("PUT", "/api/plugins/personas/settings", &request).await;
            match result {
                Ok(_) => version.update(|value| *value += 1),
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    view! {
        <div class="admin-head">
            <BlockTitle title=tr_signal("Personalities") />
            <p class="settings-row-desc">
                {move || tr("A personality is assigned to everyone, to a group or to one person: a plugin setting, not a switch.")}
            </p>
        </div>
        {move || error.get().map(|message| view! { <p class="admin-error" role="alert">{message}</p> })}
        {move || {
            data.get()
                .map(|overview| {
                    let effective = overview.effective.clone();
                    let personas = overview.personas.clone();
                    let groups = overview.groups.clone();
                    let choices = {
                        let mut choices = vec![("".to_owned(), tr("No personality"))];
                        choices
                            .extend(
                                personas
                                    .iter()
                                    .map(|persona| (persona.id.clone(), persona.name.clone())),
                            );
                        choices
                    };
                    view! {
                        <div class="settings-row">
                            <div class="settings-row-head">
                                <div class="settings-row-title">{tr("In this conversation")}</div>
                                <div class="settings-row-desc">
                                    {if effective.is_empty() {
                                        tr("No personality: the soul of the prompt is empty.")
                                    } else {
                                        let name = personas
                                            .iter()
                                            .find(|persona| persona.id == effective)
                                            .map(|persona| persona.name.clone())
                                            .unwrap_or_else(|| effective.clone());
                                        trp("Speaking as {name}.", &[("name", &name)])
                                    }}
                                </div>
                            </div>
                        </div>
                        <div class="settings-row">
                            <div class="settings-row-head">
                                <div class="settings-row-title">{tr("Default for everyone")}</div>
                                <div class="settings-row-desc">
                                    {tr("Used when no group and no person chooses another one.")}
                                </div>
                            </div>
                            <select
                                class="select"
                                on:change=move |event| {
                                    let persona = event_target_value(&event);
                                    save(None, persona);
                                }
                            >
                                {choices
                                    .iter()
                                    .map(|(id, name)| {
                                        view! {
                                            <option value=id.clone() selected=id == &effective>
                                                {name.clone()}
                                            </option>
                                        }
                                    })
                                    .collect_view()}
                            </select>
                        </div>
                        {(!groups.is_empty())
                            .then(|| {
                                view! {
                                    <div class="settings-row">
                                        <div class="settings-row-head">
                                            <div class="settings-row-title">{tr("Groups")}</div>
                                            <div class="settings-row-desc">
                                                {tr("A personality for a group: everyone in it speaks the same way.")}
                                            </div>
                                        </div>
                                    </div>
                                }
                            })}
                        {groups
                            .iter()
                            .map(|group| {
                                let group_id = group.id.clone();
                                let chosen = group.persona.clone();
                                let choices = choices.clone();
                                view! {
                                    <div class="settings-row">
                                        <div class="settings-row-head">
                                            <div class="settings-row-title">{group.name.clone()}</div>
                                        </div>
                                        <select
                                            class="select"
                                            on:change=move |event| {
                                                let persona = event_target_value(&event);
                                                save(Some(group_id.clone()), persona);
                                            }
                                        >
                                            {choices
                                                .iter()
                                                .map(|(id, name)| {
                                                    view! {
                                                        <option value=id.clone() selected=id == &chosen>
                                                            {name.clone()}
                                                        </option>
                                                    }
                                                })
                                                .collect_view()}
                                        </select>
                                    </div>
                                }
                            })
                            .collect_view()}
                        <div class="settings-row">
                            <div class="settings-row-head">
                                <div class="settings-row-title">{tr("Voices")}</div>
                            </div>
                            {personas
                                .iter()
                                .map(|persona| {
                                    view! {
                                        <div class="provider-card">
                                            <div class="provider-name">{persona.name.clone()}</div>
                                            <div class="provider-url">{persona.description.clone()}</div>
                                        </div>
                                    }
                                })
                                .collect_view()}
                        </div>
                    }
                })
        }}
    }
}
