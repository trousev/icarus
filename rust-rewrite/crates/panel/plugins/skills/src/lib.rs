//! The Skills page: classic Agent Skills with a name, a trigger, instructions and an access level.
//!
//! Permissions are the server's: the page only offers what `canEdit` allows and never decides on
//! its own.

use icarus_panel_kit::{
    http::{get, post_json, request_json, send},
    i18n::{tr, trp},
    icons::ChevronDownIcon,
};
use leptos::prelude::*;
use serde::{Deserialize, Serialize};

const DATA: &str = "/api/plugins/skills/data";

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Access {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
    resume: Option<Resume>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Resume {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Skill {
    id: String,
    name: String,
    trigger: String,
    text: String,
    access: Access,
    enabled: bool,
    can_edit: bool,
    can_delete: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct Group {
    id: String,
    name: String,
}

#[derive(Clone, Debug, Deserialize)]
struct Overview {
    skills: Vec<Skill>,
    groups: Vec<Group>,
    admin: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Draft {
    name: String,
    trigger: String,
    text: String,
    target_kind: String,
    target_id: Option<String>,
    enabled: bool,
}

impl Draft {
    fn new() -> Self {
        Self {
            name: String::new(),
            trigger: String::new(),
            text: String::new(),
            target_kind: "user".to_owned(),
            target_id: None,
            enabled: true,
        }
    }

    fn from_skill(skill: &Skill) -> Self {
        if skill.access.kind == "off" {
            let resume = skill.access.resume.clone();
            Self {
                name: skill.name.clone(),
                trigger: skill.trigger.clone(),
                text: skill.text.clone(),
                target_kind: resume
                    .as_ref()
                    .map(|resume| resume.kind.clone())
                    .unwrap_or_else(|| "user".to_owned()),
                target_id: resume.and_then(|resume| resume.id),
                enabled: false,
            }
        } else {
            Self {
                name: skill.name.clone(),
                trigger: skill.trigger.clone(),
                text: skill.text.clone(),
                target_kind: skill.access.kind.clone(),
                target_id: skill.access.id.clone(),
                enabled: true,
            }
        }
    }

    fn valid(&self) -> bool {
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > 64 {
            return false;
        }
        if !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return false;
        }
        if name.starts_with('-') || name.ends_with('-') || name.contains("--") {
            return false;
        }
        if self.trigger.trim().is_empty() || self.trigger.chars().count() > 1024 {
            return false;
        }
        if self.text.trim().is_empty() {
            return false;
        }
        if self.enabled && self.target_kind == "group" && self.target_id.is_none() {
            return false;
        }
        true
    }
}

#[derive(Serialize)]
struct AccessWrite {
    #[serde(rename = "type")]
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resume: Option<ResumeWrite>,
}

#[derive(Serialize)]
struct ResumeWrite {
    #[serde(rename = "type")]
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}

#[derive(Serialize)]
struct SkillWrite {
    name: String,
    trigger: String,
    text: String,
    access: AccessWrite,
}

fn access_label(kind: &str, id: Option<&str>, groups: &[Group]) -> String {
    match kind {
        "off" => tr("Turned off"),
        "system" => tr("Global"),
        "group" => {
            let name = id
                .and_then(|id| groups.iter().find(|group| group.id == id))
                .map(|group| group.name.clone());
            match name {
                Some(name) => trp("Group “{name}”", &[("name", &name)]),
                None => tr("Group"),
            }
        }
        _ => tr("Personal skill"),
    }
}

fn access_tag_class(kind: &str) -> &'static str {
    match kind {
        "off" => "skill-tag--off",
        "system" => "skill-tag--system",
        "group" => "skill-tag--group",
        _ => "skill-tag--user",
    }
}

fn access_encode(kind: &str, id: Option<&str>) -> String {
    match kind {
        "group" => format!("group:{}", id.unwrap_or_default()),
        "system" => "system".to_owned(),
        "off" => "off:".to_owned(),
        _ => "user:".to_owned(),
    }
}

fn edit(draft: RwSignal<Option<Draft>>, change: impl FnOnce(&mut Draft)) {
    draft.update(|slot| {
        if let Some(draft) = slot {
            change(draft);
        }
    });
}

pub fn page() -> impl IntoView {
    let data = RwSignal::new(None::<Overview>);
    let error = RwSignal::new(None::<String>);
    let version = RwSignal::new(0u32);
    let editing = RwSignal::new(None::<String>);
    let creating = RwSignal::new(false);
    let draft = RwSignal::new(None::<Draft>);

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
        creating.set(false);
        draft.set(None);
        error.set(None);
        version.update(|value| *value += 1);
    });
    let cancelled = Callback::new(move |_| {
        editing.set(None);
        creating.set(false);
        draft.set(None);
    });
    let start_new = Callback::new(move |_| {
        creating.set(true);
        editing.set(None);
        draft.set(Some(Draft::new()));
    });
    let start_edit = Callback::new(move |skill: Skill| {
        creating.set(false);
        editing.set(Some(skill.id.clone()));
        draft.set(Some(Draft::from_skill(&skill)));
    });

    view! {
        <div class="cap-head">
            <h2 class="cap-title">{move || tr("Skills")}</h2>
            <p class="cap-desc">
                {move || {
                    tr(
                        "Skills teach the agent how to handle recurring tasks. Each skill has one access level: personal, group, global or off.",
                    )
                }}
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
                    let groups = overview.groups.clone();
                    let admin = overview.admin;
                    let total = overview.skills.len();
                    let active = overview.skills.iter().filter(|skill| skill.enabled).count();
                    let on = active.to_string();
                    let all = total.to_string();
                    let rows = overview
                        .skills
                        .into_iter()
                        .map(|skill| {
                            let is_editing = editing.get().as_deref() == Some(skill.id.as_str());
                            view! {
                                <SkillRow
                                    skill=skill
                                    groups=groups.clone()
                                    admin=admin
                                    editing=is_editing
                                    draft=draft
                                    on_edit=start_edit
                                    on_saved=saved
                                    on_cancel=cancelled
                                    error=error
                                    version=version
                                />
                            }
                        })
                        .collect_view();
                    let form = creating
                        .get()
                        .then(|| {
                            view! {
                                <SkillEditor
                                    draft=draft
                                    skill_id=None
                                    groups=groups.clone()
                                    admin=admin
                                    is_edit=false
                                    can_edit=true
                                    on_saved=saved
                                    on_cancel=cancelled
                                    error=error
                                />
                            }
                        });
                    let add = (!creating.get() && editing.get().is_none())
                        .then(|| {
                            view! {
                                <button
                                    class="provider-add"
                                    type="button"
                                    on:click=move |_| start_new.run(())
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
                                    <span>{move || tr("Add a skill")}</span>
                                </button>
                            }
                        });
                    let empty = total == 0 && !creating.get() && editing.get().is_none();
                    view! {
                        <div class="ext-toolbar">
                            <div class="ext-counter">
                                {trp("Active {on} of {total}", &[("on", &on), ("total", &all)])}
                            </div>
                            <div class="ext-hint">
                                {move || tr("The access level is chosen for each skill separately")}
                            </div>
                        </div>
                        {empty
                            .then(|| {
                                view! { <div class="provider-empty">{move || tr("No skills yet.")}</div> }
                            })}
                        {(total > 0)
                            .then(|| view! { <div class="ext-list">{rows}</div> })}
                        {form}
                        {add}
                    }
                })
        }}
    }
}

#[component]
fn SkillRow(
    skill: Skill,
    groups: Vec<Group>,
    admin: bool,
    editing: bool,
    draft: RwSignal<Option<Draft>>,
    on_edit: Callback<Skill>,
    on_saved: Callback<()>,
    on_cancel: Callback<()>,
    error: RwSignal<Option<String>>,
    version: RwSignal<u32>,
) -> impl IntoView {
    let id_for_toggle = skill.id.clone();
    let skill_for_edit = skill.clone();
    let name = skill.name.clone();
    let toggle_label = trp("Turn the skill “{name}” on or off", &[("name", &name)]);
    let enabled = skill.enabled;
    let can_edit = skill.can_edit;
    let kind = skill.access.kind.clone();
    let access_id = skill.access.id.clone();
    let tag_class = access_tag_class(&kind);
    let access_text = access_label(&kind, access_id.as_deref(), &groups);

    let toggle = move |event| {
        let id = id_for_toggle.clone();
        let enabled = event_target_checked(&event);
        leptos::task::spawn_local(async move {
            match post_json::<Skill, _>(
                &format!("{DATA}/skills/{id}/toggle"),
                &serde_json::json!({ "enabled": enabled }),
            )
            .await
            {
                Ok(_) => {
                    error.set(None);
                    version.update(|value| *value += 1);
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let toggle_edit = move |_| {
        if editing {
            on_cancel.run(());
        } else {
            on_edit.run(skill_for_edit.clone());
        }
    };

    view! {
        <div class=move || {
            let mut class = String::from("ext-row");
            if !skill.enabled {
                class.push_str(" is-disabled");
            }
            if editing {
                class.push_str(" is-open");
            }
            class
        }>
            <div class="ext-head">
                <input
                    class="memory-check ext-check"
                    type="checkbox"
                    prop:checked=enabled
                    disabled=!can_edit
                    aria-label=toggle_label
                    on:change=toggle
                />
                <div class="ext-title-line">
                    <div class="ext-name">{skill.name.clone()}</div>
                    <div class="ext-tags">
                        <span class=format!("ext-tag {tag_class}")>{access_text}</span>
                    </div>
                </div>
                <div class="ext-desc-line">
                    <span class="ext-desc">{skill.trigger.clone()}</span>
                    {can_edit
                        .then(|| {
                            view! {
                                <button
                                    class="ext-more"
                                    type="button"
                                    aria-expanded=editing.to_string()
                                    on:click=toggle_edit
                                >
                                    {move || if editing { tr("Collapse") } else { tr("Edit skill") }}
                                </button>
                            }
                        })}
                </div>
            </div>
            {editing
                .then(|| {
                    view! {
                        <div class="mcp-inline-editor skills-inline-editor">
                            <SkillEditor
                                draft=draft
                                skill_id=Some(skill.id.clone())
                                groups=groups.clone()
                                admin=admin
                                is_edit=true
                                can_edit=can_edit
                                on_saved=on_saved
                                on_cancel=on_cancel
                                error=error
                            />
                        </div>
                    }
                })}
        </div>
    }
}

#[component]
fn SkillEditor(
    draft: RwSignal<Option<Draft>>,
    skill_id: Option<String>,
    groups: Vec<Group>,
    admin: bool,
    is_edit: bool,
    can_edit: bool,
    on_saved: Callback<()>,
    on_cancel: Callback<()>,
    error: RwSignal<Option<String>>,
) -> impl IntoView {
    let skill_id = StoredValue::new(skill_id);
    let confirm = RwSignal::new(false);
    let valid = Memo::new(move |_| draft.get().map(|draft| draft.valid()).unwrap_or(false));

    let save = move |_| {
        let Some(current) = draft.get_untracked() else {
            return;
        };
        if !current.valid() {
            return;
        }
        let body = SkillWrite {
            name: current.name.trim().to_owned(),
            trigger: current.trigger.trim().to_owned(),
            text: current.text.trim().to_owned(),
            access: if current.enabled {
                AccessWrite {
                    kind: current.target_kind.clone(),
                    id: if current.target_kind == "group" {
                        current.target_id.clone()
                    } else {
                        None
                    },
                    resume: None,
                }
            } else {
                AccessWrite {
                    kind: "off".to_owned(),
                    id: None,
                    resume: Some(ResumeWrite {
                        kind: current.target_kind.clone(),
                        id: if current.target_kind == "group" {
                            current.target_id.clone()
                        } else {
                            None
                        },
                    }),
                }
            },
        };
        let id = skill_id.get_value();
        leptos::task::spawn_local(async move {
            let result = match &id {
                Some(id) => {
                    request_json::<Skill, _>("PUT", &format!("{DATA}/skills/{id}"), &body).await
                }
                None => post_json::<Skill, _>(&format!("{DATA}/skills"), &body).await,
            };
            match result {
                Ok(_) => on_saved.run(()),
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let cancel = move |_| on_cancel.run(());

    let remove = move |_| {
        let Some(id) = skill_id.get_value() else {
            return;
        };
        leptos::task::spawn_local(async move {
            match send("DELETE", &format!("{DATA}/skills/{id}")).await {
                Ok(()) => on_saved.run(()),
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    view! {
        <div class="provider-editor ws-editor skills-editor">
            {(!is_edit)
                .then(|| {
                    view! {
                        <div class="ext-section-head">
                            <div class="settings-row-title">{move || tr("New skill")}</div>
                            <button class="ext-more" type="button" on:click=cancel>
                                {move || tr("Collapse")}
                            </button>
                        </div>
                    }
                })}
            <div class="persona-top-row">
                <div class="settings-row">
                    <div class="settings-row-head">
                        <div class="settings-row-title">{move || tr("Skill name")}</div>
                    </div>
                    <label class="field">
                        <input
                            type="text"
                            placeholder="pirate-mode"
                            autocomplete="off"
                            spellcheck="false"
                            disabled=!can_edit
                            prop:value=move || {
                                draft.get().map(|draft| draft.name).unwrap_or_default()
                            }
                            on:input=move |event| edit(draft, |draft| {
                                draft.name = event_target_value(&event)
                            })
                        />
                    </label>
                    <div class="settings-row-desc">
                        {move || {
                            tr(
                                "Lowercase Latin letters, digits and single hyphens, up to 64 characters",
                            )
                        }}
                    </div>
                </div>
                <div class="settings-row">
                    <div class="settings-row-head">
                        <div class="settings-row-title">{move || tr("Access level")}</div>
                    </div>
                    <div class="select-wrap">
                        <select
                            aria-label=move || tr("Skill access level")
                            disabled=!can_edit
                            on:change=move |event| {
                                let value = event_target_value(&event);
                                if value == "off:" {
                                    edit(draft, |draft| draft.enabled = false);
                                    return;
                                }
                                let (kind, id) = if let Some(id) =
                                    value.strip_prefix("group:")
                                {
                                    ("group".to_owned(), Some(id.to_owned()))
                                } else if value == "system" {
                                    ("system".to_owned(), None)
                                } else {
                                    ("user".to_owned(), None)
                                };
                                edit(draft, |draft| {
                                    draft.target_kind = kind;
                                    draft.target_id = id;
                                    draft.enabled = true;
                                });
                            }
                        >
                            <option
                                value="user:"
                                selected=move || {
                                    draft
                                        .get()
                                        .map(|draft| {
                                            draft.enabled
                                                && draft.target_kind == "user"
                                        })
                                        .unwrap_or(true)
                                }
                            >
                                {move || tr("Just me")}
                            </option>
                            {groups
                                .iter()
                                .map(|group| {
                                    let value = format!("group:{}", group.id);
                                    let chosen = value.clone();
                                    let label = trp("Group “{name}”", &[("name", &group.name)]);
                                    view! {
                                        <option
                                            value=value
                                            selected=move || {
                                                draft
                                                    .get()
                                                    .map(|draft| {
                                                        draft.enabled
                                                            && access_encode(
                                                                &draft.target_kind,
                                                                draft.target_id.as_deref(),
                                                            ) == chosen
                                                    })
                                                    .unwrap_or(false)
                                            }
                                        >
                                            {label}
                                        </option>
                                    }
                                })
                                .collect_view()}
                            {admin
                                .then(|| {
                                    view! {
                                        <option
                                            value="system"
                                            selected=move || {
                                                draft
                                                    .get()
                                                    .map(|draft| {
                                                        draft.enabled
                                                            && draft.target_kind == "system"
                                                    })
                                                    .unwrap_or(false)
                                            }
                                        >
                                            {move || tr("Whole service")}
                                        </option>
                                    }
                                })}
                            <option
                                value="off:"
                                selected=move || {
                                    draft.get().map(|draft| !draft.enabled).unwrap_or(false)
                                }
                            >
                                {move || tr("Turned off")}
                            </option>
                        </select>
                        <span class="select-chevron" aria-hidden="true">
                            <ChevronDownIcon />
                        </span>
                    </div>
                </div>
            </div>
            <div class="settings-row">
                <div class="settings-row-head">
                    <div class="settings-row-title">{move || tr("Trigger")}</div>
                </div>
                <textarea
                    class="persona-textarea skill-textarea--trigger"
                    rows="2"
                    placeholder=move || {
                        tr(
                            "The situation or user phrase where the agent should apply the skill",
                        )
                    }
                    disabled=!can_edit
                    prop:value=move || {
                        draft.get().map(|draft| draft.trigger).unwrap_or_default()
                    }
                    on:input=move |event| edit(draft, |draft| {
                        draft.trigger = event_target_value(&event)
                    })
                />
            </div>
            <div class="settings-row">
                <div class="settings-row-head">
                    <div class="settings-row-title">{move || tr("Skill instructions")}</div>
                </div>
                <textarea
                    class="persona-textarea skill-textarea--text"
                    rows="9"
                    placeholder=move || {
                        tr("What the agent should do: steps, order, constraints and the result")
                    }
                    disabled=!can_edit
                    prop:value=move || {
                        draft.get().map(|draft| draft.text).unwrap_or_default()
                    }
                    on:input=move |event| edit(draft, |draft| {
                        draft.text = event_target_value(&event)
                    })
                />
            </div>
            {can_edit
                .then(|| {
                    view! {
                        <div class="provider-actions">
                            <button
                                class="btn-primary"
                                type="button"
                                disabled=move || !valid.get()
                                on:click=save
                            >
                                {move || if is_edit { tr("Save") } else { tr("Add") }}
                            </button>
                            {is_edit
                                .then(|| {
                                    view! {
                                        <button
                                            class="btn-danger mcp-delete-btn"
                                            type="button"
                                            aria-label=move || tr("Delete the skill")
                                            on:click=move |_| confirm.set(true)
                                        >
                                            {move || tr("Delete")}
                                        </button>
                                    }
                                })}
                        </div>
                        {is_edit
                            .then(|| {
                                view! {
                                    <div class="skill-delete-confirm" hidden=move || !confirm.get()>
                                        <div class="skill-delete-confirm-text">
                                            {move || {
                                                let name = draft
                                                    .get()
                                                    .map(|draft| draft.name.trim().to_owned())
                                                    .unwrap_or_default();
                                                trp(
                                                    "Delete the skill “{name}”? It cannot be brought back.",
                                                    &[("name", &name)],
                                                )
                                            }}
                                        </div>
                                        <button class="btn-danger" type="button" on:click=remove>
                                            {move || tr("Delete the skill")}
                                        </button>
                                        <button
                                            class="btn-ghost"
                                            type="button"
                                            on:click=move |_| confirm.set(false)
                                        >
                                            {move || tr("Keep it")}
                                        </button>
                                    </div>
                                }
                            })}
                    }
                })}
        </div>
    }
}
