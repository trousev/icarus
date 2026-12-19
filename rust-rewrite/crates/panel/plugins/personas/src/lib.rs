//! The Personalities page: the personas the caller may see, and the form to write one.
//!
//! Permissions are the server's: the page shows what the overview says may be edited and never
//! decides access on its own.

use icarus_panel_kit::{
    chat::Markdown,
    http::{get, post_json, request_json, send},
    i18n::{tr, trp},
    icons::LockIcon,
};
use leptos::prelude::*;
use serde::{Deserialize, Serialize};

const DATA: &str = "/api/plugins/personas/data";

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Persona {
    id: String,
    name: String,
    instruction: String,
    target: Target,
    can_edit: bool,
    can_delete: bool,
    is_owner: bool,
    builtin: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Target {
    kind: String,
    id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Group {
    id: String,
    name: String,
}

#[derive(Clone, Debug, Deserialize)]
struct Overview {
    personas: Vec<Persona>,
    groups: Vec<Group>,
    admin: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Editing {
    New,
    Persona(String),
}

#[derive(Serialize)]
struct TargetWrite {
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}

#[derive(Serialize)]
struct PersonaWrite {
    name: String,
    instruction: String,
    target: TargetWrite,
}

/// The label of an audience on a card: "Personal", "Group “X”", "The whole service", "Draft".
fn scope_label(target: &Target, groups: &[Group], builtin: bool) -> String {
    if builtin {
        return tr("Built-in — the whole service");
    }
    match target.kind.as_str() {
        "draft" => tr("Draft — nobody"),
        "user" => tr("Personal"),
        "system" => tr("The whole service"),
        "group" => {
            let name = target
                .id
                .as_ref()
                .and_then(|id| groups.iter().find(|group| &group.id == id))
                .map(|group| group.name.clone());
            match name {
                Some(name) => trp("Group “{name}”", &[("name", &name)]),
                // The author may have left the group since; the audience is still the group.
                None => tr("Group"),
            }
        }
        other => other.to_owned(),
    }
}

fn read_only_note(target: &Target) -> String {
    match target.kind.as_str() {
        "system" => tr("Only the author and an administrator may edit this persona."),
        "group" => tr("Only the author and the members of the group may edit this persona."),
        _ => tr("Only the author may edit this persona."),
    }
}

pub fn page() -> impl IntoView {
    let data = RwSignal::new(None::<Overview>);
    let error = RwSignal::new(None::<String>);
    let editing = RwSignal::new(None::<Editing>);
    let version = RwSignal::new(0u32);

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

    let saved = Callback::new(move |_| {
        editing.set(None);
        version.update(|value| *value += 1);
    });
    let cancelled = Callback::new(move |_| editing.set(None));
    let remove = Callback::new(move |id: String| {
        leptos::task::spawn_local(async move {
            match send("DELETE", &format!("{DATA}/personas/{id}")).await {
                Ok(()) => version.update(|value| *value += 1),
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    view! {
        <div class="cap-head">
            <h2 class="cap-title">{move || tr("Personality")}</h2>
        </div>
        {move || {
            error
                .get()
                .map(|message| view! { <p class="admin-error" role="alert">{message}</p> })
        }}
        {move || {
            data.get()
                .map(|overview| {
                    let groups = overview.groups.clone();
                    let admin = overview.admin;
                    let editing_now = editing.get();
                    let cards = overview
                        .personas
                        .into_iter()
                        .map(|persona| {
                            let id = persona.id.clone();
                            let groups = groups.clone();
                            if editing_now.as_ref() == Some(&Editing::Persona(id.clone())) {
                                view! {
                                    <PersonaForm
                                        persona=Some(persona)
                                        groups=groups
                                        admin=admin
                                        on_saved=saved
                                        on_cancel=cancelled
                                    />
                                }
                                    .into_any()
                            } else {
                                let edit = Callback::new(move |_| {
                                    editing.set(Some(Editing::Persona(id.clone())))
                                });
                                let delete_id = persona.id.clone();
                                let delete = Callback::new(move |_| remove.run(delete_id.clone()));
                                view! {
                                    <PersonaCard
                                        persona=persona
                                        groups=groups
                                        on_edit=edit
                                        on_delete=delete
                                    />
                                }
                                    .into_any()
                            }
                        })
                        .collect_view();
                    let form = (editing_now == Some(Editing::New))
                        .then(|| {
                            view! {
                                <PersonaForm
                                    persona=None
                                    groups=groups.clone()
                                    admin=admin
                                    on_saved=saved
                                    on_cancel=cancelled
                                />
                            }
                        });
                    let add = editing_now
                        .is_none()
                        .then(|| {
                            view! {
                                <button
                                    class="provider-add"
                                    type="button"
                                    on:click=move |_| editing.set(Some(Editing::New))
                                >
                                    <svg
                                        viewBox="0 0 20 20"
                                        fill="none"
                                        stroke="currentColor"
                                        stroke-width="1.9"
                                        stroke-linecap="round"
                                        aria-hidden="true"
                                    >
                                        <path d="M10 4.5v11M4.5 10h11"></path>
                                    </svg>
                                    <span>{move || tr("Add a persona")}</span>
                                </button>
                            }
                        });
                    view! {
                        <div class="persona-list">{cards}{form}</div>
                        {add}
                    }
                        .into_any()
                })
        }}
    }
}

#[component]
fn PersonaCard(
    persona: Persona,
    groups: Vec<Group>,
    on_edit: Callback<()>,
    on_delete: Callback<()>,
) -> impl IntoView {
    let can_edit = persona.can_edit;
    let initial = persona
        .name
        .trim()
        .chars()
        .next()
        .map(|letter| letter.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_owned());
    let scope = scope_label(&persona.target, &groups, persona.builtin);
    let note = read_only_note(&persona.target);
    let instruction = persona.instruction.clone();
    let class = if can_edit {
        "persona-card"
    } else {
        "persona-card is-readonly"
    };
    view! {
        <div class=class>
            <div class="persona-top">
                <div class="persona-avatar">{initial}</div>
                <div class="persona-info">
                    <div class="persona-name-line">
                        <div class="persona-name">{persona.name.clone()}</div>
                    </div>
                    <div class="persona-scope">{scope}</div>
                </div>
                {can_edit
                    .then(|| {
                        view! {
                            <div class="persona-actions">
                                <button
                                    class="persona-action"
                                    type="button"
                                    on:click=move |_| on_edit.run(())
                                >
                                    {move || tr("Edit")}
                                </button>
                                {persona
                                    .can_delete
                                    .then(|| {
                                        view! {
                                            <button
                                                class="persona-action persona-action--danger"
                                                type="button"
                                                on:click=move |_| on_delete.run(())
                                            >
                                                {move || tr("Delete")}
                                            </button>
                                        }
                                    })}
                            </div>
                        }
                    })}
            </div>
            <div class="persona-card-instr">
                <span class="persona-card-instr-label">{move || tr("Instruction")}</span>
                <div class="persona-card-instr-text">
                    <Markdown text=Signal::derive(move || instruction.clone()) />
                </div>
            </div>
            {(!can_edit)
                .then(|| {
                    view! {
                        <div class="persona-readonly-note">
                            <span class="persona-lock-icon" aria-hidden="true">
                                <LockIcon />
                            </span>
                            <span>{note}</span>
                        </div>
                    }
                })}
        </div>
    }
}

#[component]
fn PersonaForm(
    persona: Option<Persona>,
    groups: Vec<Group>,
    admin: bool,
    on_saved: Callback<()>,
    on_cancel: Callback<()>,
) -> impl IntoView {
    let existing = persona.is_some();
    let name = RwSignal::new(
        persona
            .as_ref()
            .map(|persona| persona.name.clone())
            .unwrap_or_default(),
    );
    let instruction = RwSignal::new(
        persona
            .as_ref()
            .map(|persona| persona.instruction.clone())
            .unwrap_or_default(),
    );
    let target = persona
        .as_ref()
        .map(|persona| persona.target.clone())
        .unwrap_or(Target {
            kind: "user".to_owned(),
            id: None,
        });
    let kind = RwSignal::new(target.kind.clone());
    let target_id = RwSignal::new(target.id.clone());
    let scope_locked = persona
        .as_ref()
        .map(|persona| !persona.is_owner)
        .unwrap_or(false);
    let error = RwSignal::new(None::<String>);
    let id = persona.as_ref().map(|persona| persona.id.clone());

    let mut scopes: Vec<(String, String)> = vec![
        ("user:".to_owned(), tr("Me")),
        ("draft:".to_owned(), tr("Draft — nobody")),
    ];
    for group in &groups {
        scopes.push((
            format!("group:{}", group.id),
            trp("Group “{name}”", &[("name", &group.name)]),
        ));
    }
    if kind.get() == "group" {
        if let Some(current) = target_id.get() {
            if !groups.iter().any(|group| group.id == current) {
                scopes.push((format!("group:{current}"), tr("The author's group")));
            }
        }
    }
    if admin {
        scopes.push(("system:".to_owned(), tr("The whole service")));
    }
    let current_scope = Signal::derive(move || match kind.get().as_str() {
        "group" => format!("group:{}", target_id.get().unwrap_or_default()),
        other => format!("{other}:"),
    });

    let choose = move |value: String| {
        let (next_kind, next_id) = value
            .split_once(':')
            .map(|(kind, id)| (kind.to_owned(), (!id.is_empty()).then(|| id.to_owned())))
            .unwrap_or(("user".to_owned(), None));
        if next_kind == "group" && next_id.is_none() {
            return;
        }
        kind.set(next_kind);
        target_id.set(next_id);
    };

    let save = move |_| {
        let name_value = name.get().trim().to_owned();
        let instruction_value = instruction.get().trim().to_owned();
        if name_value.is_empty() || instruction_value.is_empty() {
            return;
        }
        let body = PersonaWrite {
            name: name_value,
            instruction: instruction_value,
            target: TargetWrite {
                kind: kind.get(),
                id: if kind.get() == "group" {
                    target_id.get()
                } else {
                    None
                },
            },
        };
        let id = id.clone();
        leptos::task::spawn_local(async move {
            let result = match id {
                Some(id) => request_json::<serde_json::Value, _>(
                    "PUT",
                    &format!("{DATA}/personas/{id}"),
                    &body,
                )
                .await
                .map(|_| ()),
                None => post_json::<serde_json::Value, _>(&format!("{DATA}/personas"), &body)
                    .await
                    .map(|_| ()),
            };
            match result {
                Ok(()) => on_saved.run(()),
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let incomplete =
        Signal::derive(move || name.get().trim().is_empty() || instruction.get().trim().is_empty());

    view! {
        <div class="provider-editor persona-form">
            <div class="settings-row-head">
                <div class="settings-row-title">
                    {if existing { tr("Edit the persona") } else { tr("New persona") }}
                </div>
            </div>
            <div class="persona-top-row">
                <div class="settings-row">
                    <div class="settings-row-head">
                        <div class="settings-row-title">{move || tr("Name")}</div>
                    </div>
                    <label class="field">
                        <input
                            type="text"
                            autocomplete="off"
                            placeholder=move || tr("For example, “Design critic”")
                            prop:value=move || name.get()
                            on:input=move |event| name.set(event_target_value(&event))
                        />
                    </label>
                </div>
                <div class="settings-row">
                    <div class="settings-row-head">
                        <div class="settings-row-title">{move || tr("Assigned to")}</div>
                    </div>
                    <div class="select-wrap">
                        <select
                            aria-label=move || tr("Assigned to")
                            disabled=scope_locked
                            prop:value=move || current_scope.get()
                            on:change=move |event| choose(event_target_value(&event))
                        >
                            {scopes
                                .into_iter()
                                .map(|(value, label)| {
                                    view! { <option value=value.clone()>{label}</option> }
                                })
                                .collect_view()}
                        </select>
                    </div>
                </div>
            </div>
            <div class="settings-row">
                <div class="settings-row-head">
                    <div class="settings-row-title">{move || tr("Instruction")}</div>
                </div>
                <textarea
                    class="persona-textarea"
                    placeholder=move || tr("Describe how the persona should answer…")
                    prop:value=move || instruction.get()
                    on:input=move |event| instruction.set(event_target_value(&event))
                ></textarea>
            </div>
            {move || {
                error
                    .get()
                    .map(|message| view! { <p class="admin-error" role="alert">{message}</p> })
            }}
            <div class="provider-actions">
                <button class="btn-primary" type="button" disabled=move || incomplete.get() on:click=save>
                    {move || tr("Save")}
                </button>
                <button class="btn-ghost" type="button" on:click=move |_| on_cancel.run(())>
                    {move || tr("Cancel")}
                </button>
            </div>
        </div>
    }
}
