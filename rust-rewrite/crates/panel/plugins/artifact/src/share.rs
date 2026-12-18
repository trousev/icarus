//! The artifact sharing dialog: per-person and per-group grants, general access and the link.

use icarus_core::{
    AccessGrantInput, GeneralAccessInput, GeneralScope, GroupSummary, ObjectAccess, ObjectRole,
    SubjectKind, UserSummary,
};
use icarus_panel_kit::{
    http::{get, post_json, request_json},
    i18n::{tr, trn, trp},
    icons::{ChevronDownIcon, CopyIcon, GlobeIcon, TrashIcon, UsersIcon, XIcon},
    js,
};
use leptos::prelude::*;
use wasm_bindgen_futures::JsFuture;

const DATA: &str = "/api/plugins/artifact/data";

#[derive(Clone, PartialEq)]
struct Candidate {
    kind: SubjectKind,
    id: String,
    name: String,
    detail: String,
}

fn initials(name: &str) -> String {
    let parts: Vec<&str> = name
        .split_whitespace()
        .filter(|part| !part.is_empty())
        .collect();
    match parts.as_slice() {
        [] => "?".to_owned(),
        [only] => only.chars().take(2).collect::<String>().to_uppercase(),
        [first, second, ..] => format!(
            "{}{}",
            first.chars().next().unwrap_or('?'),
            second.chars().next().unwrap_or('?')
        )
        .to_uppercase(),
    }
}

fn candidates(
    users: &[UserSummary],
    groups: &[GroupSummary],
    access: Option<&ObjectAccess>,
) -> Vec<Candidate> {
    let taken: Vec<(SubjectKind, &str)> = access
        .map(|view| {
            view.entries
                .iter()
                .filter_map(|entry| {
                    entry
                        .subject_id
                        .as_deref()
                        .map(|id| (entry.subject_kind, id))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut out = Vec::new();
    for user in users {
        if taken
            .iter()
            .any(|(kind, id)| *kind == SubjectKind::User && *id == user.id)
        {
            continue;
        }
        out.push(Candidate {
            kind: SubjectKind::User,
            id: user.id.clone(),
            name: user.display_name.clone(),
            detail: user.external_id.clone(),
        });
    }
    for group in groups {
        if taken
            .iter()
            .any(|(kind, id)| *kind == SubjectKind::Group && *id == group.id)
        {
            continue;
        }
        out.push(Candidate {
            kind: SubjectKind::Group,
            id: group.id.clone(),
            name: group.name.clone(),
            detail: trn("{count} member", "{count} members", group.member_ids.len()),
        });
    }
    out
}

fn matching(candidates: Vec<Candidate>, query: &str) -> Vec<Candidate> {
    let needle = query.trim().to_lowercase();
    candidates
        .into_iter()
        .filter(|candidate| {
            if needle.is_empty() {
                return true;
            }
            candidate.name.to_lowercase().contains(&needle)
                || candidate.detail.to_lowercase().contains(&needle)
        })
        .take(6)
        .collect()
}

fn scope_description(scope: GeneralScope) -> String {
    match scope {
        GeneralScope::Restricted => tr("Only invited people can open the artifact."),
        GeneralScope::Members => tr("All members of the service can open the artifact."),
        GeneralScope::Public => tr("Anyone with the link can open the artifact."),
    }
}

fn link_note(scope: GeneralScope) -> String {
    match scope {
        GeneralScope::Restricted => {
            tr("The link is available only to invited people. Changes save immediately.")
        }
        GeneralScope::Members => tr("The link is available to members of your service."),
        GeneralScope::Public => tr("The link is available to anyone who has it."),
    }
}

async fn set_grant(
    item_id: &str,
    kind: SubjectKind,
    subject_id: Option<String>,
    role: ObjectRole,
) -> Result<ObjectAccess, String> {
    post_json(
        &format!("{DATA}/artifacts/{item_id}/access/grants"),
        &AccessGrantInput {
            subject_kind: kind,
            subject_id,
            role,
        },
    )
    .await
}

async fn remove_grant(
    item_id: &str,
    kind: SubjectKind,
    subject_id: &str,
) -> Result<ObjectAccess, String> {
    request_json(
        "DELETE",
        &format!(
            "{DATA}/artifacts/{item_id}/access/grants/{}/{subject_id}",
            kind.slug()
        ),
        &serde_json::json!({}),
    )
    .await
}

async fn set_general(
    item_id: &str,
    scope: GeneralScope,
    role: ObjectRole,
) -> Result<ObjectAccess, String> {
    request_json(
        "PUT",
        &format!("{DATA}/artifacts/{item_id}/access/general"),
        &GeneralAccessInput { scope, role },
    )
    .await
}

#[component]
pub fn ShareDialog(item_id: String, open: RwSignal<bool>) -> impl IntoView {
    let item_id = StoredValue::new(item_id);
    let access = RwSignal::new(None::<ObjectAccess>);
    let users = RwSignal::new(Vec::<UserSummary>::new());
    let groups = RwSignal::new(Vec::<GroupSummary>::new());
    let query = RwSignal::new(String::new());
    let focused = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let toast = RwSignal::new(None::<String>);
    let copied = RwSignal::new(false);
    let invite_input = NodeRef::<leptos::html::Input>::new();
    let link_input = NodeRef::<leptos::html::Input>::new();

    let show_toast = Callback::new(move |message: String| {
        toast.set(Some(message));
        leptos::task::spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(1800).await;
            toast.set(None);
        });
    });

    Effect::new(move |_| {
        if !open.get() {
            query.set(String::new());
            focused.set(false);
            error.set(None);
            return;
        }
        let id = item_id.get_value();
        leptos::task::spawn_local(async move {
            let loaded = get::<ObjectAccess>(&format!("{DATA}/artifacts/{id}/access")).await;
            let loaded_users = get::<Vec<UserSummary>>("/api/users").await;
            let loaded_groups = get::<Vec<GroupSummary>>("/api/groups").await;
            match loaded {
                Ok(view) => {
                    error.set(None);
                    access.set(Some(view));
                }
                Err(cause) => error.set(Some(cause)),
            }
            if let Ok(list) = loaded_users {
                users.set(list);
            }
            if let Ok(list) = loaded_groups {
                groups.set(list);
            }
        });
        js::request_animation_frame(move || {
            if let Some(input) = invite_input.get() {
                let _ = input.focus();
            }
        });
    });

    let add_candidate = move |candidate: Candidate| {
        let id = item_id.get_value();
        let kind = candidate.kind;
        let subject_id = candidate.id;
        let name = candidate.name;
        leptos::task::spawn_local(async move {
            match set_grant(&id, kind, Some(subject_id), ObjectRole::Viewer).await {
                Ok(view) => {
                    access.set(Some(view));
                    query.set(String::new());
                    focused.set(false);
                    error.set(None);
                    show_toast.run(trp("Access granted: {name}", &[("name", &name)]));
                    if let Some(input) = invite_input.get() {
                        let _ = input.focus();
                    }
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let submit_invite = move || {
        let raw = query.get_untracked().trim().to_owned();
        if raw.is_empty() {
            error.set(Some(tr("Enter a name, group or email.")));
            return;
        }
        let lower = raw.to_lowercase();
        let available = candidates(
            &users.get_untracked(),
            &groups.get_untracked(),
            access.get_untracked().as_ref(),
        );
        let found = available.into_iter().find(|candidate| {
            candidate.name.to_lowercase() == lower || candidate.detail.to_lowercase() == lower
        });
        match found {
            Some(candidate) => add_candidate(candidate),
            None => error.set(Some(tr("Choose a user or group from the suggestions."))),
        }
    };

    let link = move || {
        let id = item_id.get_value();
        let origin = js::window().location().origin().unwrap_or_default();
        let public = access
            .get()
            .is_some_and(|view| view.scope == GeneralScope::Public);
        if public {
            format!("{origin}{DATA}/artifacts/{id}/page")
        } else {
            format!("{origin}/objects/{id}")
        }
    };

    let copy_link = move |_| {
        let value = link();
        let link_input = link_input;
        leptos::task::spawn_local(async move {
            let clipboard = js::window().navigator().clipboard();
            let copied_now = JsFuture::from(clipboard.write_text(&value)).await.is_ok();
            if copied_now {
                copied.set(true);
                leptos::task::spawn_local(async move {
                    gloo_timers::future::TimeoutFuture::new(1800).await;
                    copied.set(false);
                });
            } else if let Some(input) = link_input.get() {
                let _ = input.focus();
                input.select();
            }
        });
    };

    view! {
        {move || {
            open.get()
                .then(|| {
                    view! {
                        <div
                            class="share-overlay"
                            role="dialog"
                            aria-modal="true"
                            aria-labelledby="shareTitle"
                            aria-describedby="shareSubtitle"
                            on:click=move |event: web_sys::MouseEvent| {
                                let same = match (event.target(), event.current_target()) {
                                    (Some(target), Some(current)) => {
                                        wasm_bindgen::JsValue::from(target)
                                            == wasm_bindgen::JsValue::from(current)
                                    }
                                    _ => false,
                                };
                                if same {
                                    open.set(false);
                                }
                            }
                            on:keydown=move |event: web_sys::KeyboardEvent| {
                                if event.key() == "Escape" {
                                    open.set(false);
                                }
                            }
                        >
                            <div class="share-dialog">
                                <div class="share-panel">
                                    <header class="share-head">
                                        <div class="share-head-text">
                                            <h2 class="share-title" id="shareTitle">
                                                {move || tr("Share artifact")}
                                            </h2>
                                            <p class="share-sub" id="shareSubtitle">
                                                {move || tr("Invite people or open access by link.")}
                                            </p>
                                        </div>
                                        <button
                                            class="icon-btn share-close"
                                            type="button"
                                            aria-label=move || tr("Close the sharing dialog")
                                            on:click=move |_| open.set(false)
                                        >
                                            <XIcon />
                                        </button>
                                    </header>
                                    <form
                                        class="share-invite"
                                        on:submit=move |event: web_sys::SubmitEvent| {
                                            event.prevent_default();
                                            submit_invite();
                                        }
                                    >
                                        <label class="sr-only" for="shareInviteInput">
                                            {move || tr("Name, group or email")}
                                        </label>
                                        <div class="share-invite-row">
                                            <div class="share-invite-field">
                                                <input
                                                    class="share-input"
                                                    id="shareInviteInput"
                                                    node_ref=invite_input
                                                    type="text"
                                                    placeholder=move || tr("Name, group or email")
                                                    autocomplete="off"
                                                    prop:value=move || query.get()
                                                    on:input=move |event| {
                                                        query.set(event_target_value(&event));
                                                        error.set(None);
                                                    }
                                                    on:focus=move |_| focused.set(true)
                                                    on:blur=move |_| {
                                                        leptos::task::spawn_local(async move {
                                                            gloo_timers::future::TimeoutFuture::new(150).await;
                                                            focused.set(false);
                                                        });
                                                    }
                                                    aria-controls="shareSuggest"
                                                    aria-expanded=move || focused.get().to_string()
                                                />
                                                {move || {
                                                    if !focused.get() && query.get().trim().is_empty() {
                                                        return None;
                                                    }
                                                    let list = matching(
                                                        candidates(
                                                            &users.get(),
                                                            &groups.get(),
                                                            access.get().as_ref(),
                                                        ),
                                                        &query.get(),
                                                    );
                                                    (!list.is_empty())
                                                        .then(|| {
                                                            view! {
                                                                <div
                                                                    class="share-suggest"
                                                                    id="shareSuggest"
                                                                    role="listbox"
                                                                    aria-label=move || tr("Suggestions")
                                                                >
                                                                    {list
                                                                        .into_iter()
                                                                        .map(|candidate| {
                                                                            let is_group = candidate.kind == SubjectKind::Group;
                                                                            let avatar_class = if is_group {
                                                                                "share-avatar is-group"
                                                                            } else {
                                                                                "share-avatar"
                                                                            };
                                                                            let name = candidate.name.clone();
                                                                            let initials = initials(&candidate.name);
                                                                            let candidate_click = candidate.clone();
                                                                            view! {
                                                                                <button
                                                                                    class="share-suggest-btn"
                                                                                    type="button"
                                                                                    role="option"
                                                                                    aria-selected="false"
                                                                                    on:click=move |_| {
                                                                                        add_candidate(candidate_click.clone())
                                                                                    }
                                                                                >
                                                                                    <span class=avatar_class aria-hidden="true">
                                                                                        {if is_group {
                                                                                            view! { <UsersIcon /> }.into_any()
                                                                                        } else {
                                                                                            initials.into_any()
                                                                                        }}
                                                                                    </span>
                                                                                    <span class="share-suggest-copy">
                                                                                        <span class="share-suggest-name">{name}</span>
                                                                                        <span class="share-suggest-detail">{candidate.detail}</span>
                                                                                    </span>
                                                                                </button>
                                                                            }
                                                                        })
                                                                        .collect_view()}
                                                                </div>
                                                            }
                                                        })
                                                }}
                                            </div>
                                            <button
                                                class="share-primary"
                                                type="submit"
                                                disabled=move || query.get().trim().is_empty()
                                            >
                                                {move || tr("Invite")}
                                            </button>
                                        </div>
                                        {move || {
                                            error
                                                .get()
                                                .map(|message| {
                                                    view! {
                                                        <p class="share-error" role="alert">{message}</p>
                                                    }
                                                })
                                        }}
                                    </form>
                                    <section
                                        class="share-section"
                                        aria-labelledby="sharePeopleTitle"
                                    >
                                        <h3 class="share-section-title" id="sharePeopleTitle">
                                            {move || tr("Has access")}
                                        </h3>
                                        <ul class="share-list">
                                            {move || {
                                                access
                                                    .get()
                                                    .map(|view| {
                                                        let owner = view
                                                            .entries
                                                            .iter()
                                                            .find(|entry| entry.role == ObjectRole::Owner)
                                                            .cloned();
                                                        owner
                                                            .map(|owner| {
                                                                let detail = match owner.detail.as_deref() {
                                                                    Some(detail) if owner.is_self => {
                                                                        format!("{detail} · {}", tr("this is you"))
                                                                    }
                                                                    Some(detail) => detail.to_owned(),
                                                                    None if owner.is_self => tr("this is you"),
                                                                    None => String::new(),
                                                                };
                                                                view! {
                                                                    <li class="share-row is-owner">
                                                                        <span
                                                                            class="share-avatar is-owner"
                                                                            aria-hidden="true"
                                                                        >
                                                                            {initials(&owner.name)}
                                                                        </span>
                                                                        <span class="share-person">
                                                                            <span class="share-person-name">
                                                                                {owner.name.clone()}
                                                                            </span>
                                                                            <span class="share-person-detail">
                                                                                {detail}
                                                                            </span>
                                                                        </span>
                                                                        <span class="share-owner-role">
                                                                            {move || tr("Owner")}
                                                                        </span>
                                                                    </li>
                                                                }
                                                            })
                                                    })
                                            }}
                                            {move || {
                                                access
                                                    .get()
                                                    .map(|view| {
                                                        view
                                                            .entries
                                                            .into_iter()
                                                            .filter(|entry| entry.role != ObjectRole::Owner)
                                                            .map(|entry| {
                                                                let is_group = entry.subject_kind == SubjectKind::Group;
                                                                let avatar_class = if is_group {
                                                                    "share-avatar is-group"
                                                                } else {
                                                                    "share-avatar"
                                                                };
                                                                let name = entry.name.clone();
                                                                let detail = entry.detail.clone().unwrap_or_default();
                                                                let initials = initials(&entry.name);
                                                                let kind = entry.subject_kind;
                                                                let subject_id = entry.subject_id.clone().unwrap_or_default();
                                                                let role = entry.role;
                                                                let name_role = name.clone();
                                                                let kind_change = kind;
                                                                let id_change = subject_id.clone();
                                                                let name_change = name.clone();
                                                                let kind_remove = kind;
                                                                let id_remove = subject_id.clone();
                                                                let name_remove = name.clone();
                                                                let id_value = item_id;
                                                                view! {
                                                                    <li class="share-row">
                                                                        <span class=avatar_class aria-hidden="true">
                                                                            {if is_group {
                                                                                view! { <UsersIcon /> }.into_any()
                                                                            } else {
                                                                                initials.into_any()
                                                                            }}
                                                                        </span>
                                                                        <span class="share-person">
                                                                            <span class="share-person-name" title=name.clone()>
                                                                                {name.clone()}
                                                                            </span>
                                                                            <span class="share-person-detail" title=detail.clone()>
                                                                                {detail.clone()}
                                                                            </span>
                                                                        </span>
                                                                        <span class="share-role-wrap">
                                                                            <select
                                                                                class="share-select"
                                                                                aria-label=trp(
                                                                                    "Access for {name}",
                                                                                    &[("name", &name_role)],
                                                                                )
                                                                                prop:value=role.slug()
                                                                                on:change=move |event| {
                                                                                    let Some(role) = ObjectRole::parse(
                                                                                        &event_target_value(&event),
                                                                                    ) else {
                                                                                        return;
                                                                                    };
                                                                                    let id = id_value.get_value();
                                                                                    let name = name_change.clone();
                                                                                    let subject_id = id_change.clone();
                                                                                    leptos::task::spawn_local(async move {
                                                                                        match set_grant(
                                                                                            &id,
                                                                                            kind_change,
                                                                                            Some(subject_id),
                                                                                            role,
                                                                                        )
                                                                                        .await
                                                                                        {
                                                                                            Ok(view) => {
                                                                                                access.set(Some(view));
                                                                                                error.set(None);
                                                                                                show_toast.run(
                                                                                                    trp(
                                                                                                        "Access updated: {name}",
                                                                                                        &[("name", &name)],
                                                                                                    ),
                                                                                                );
                                                                                            }
                                                                                            Err(cause) => error.set(Some(cause)),
                                                                                        }
                                                                                    });
                                                                                }
                                                                            >
                                                                                <option value="viewer">
                                                                                    {move || tr("Viewer")}
                                                                                </option>
                                                                                <option value="editor">
                                                                                    {move || tr("Editor")}
                                                                                </option>
                                                                            </select>
                                                                            <ChevronDownIcon />
                                                                        </span>
                                                                        <button
                                                                            class="icon-btn share-remove"
                                                                            type="button"
                                                                            aria-label=trp(
                                                                                "Remove access: {name}",
                                                                                &[("name", &name_remove)],
                                                                            )
                                                                            title=move || tr("Remove access")
                                                                            on:click=move |_| {
                                                                                let id = id_value.get_value();
                                                                                let name = name_remove.clone();
                                                                                let subject_id = id_remove.clone();
                                                                                leptos::task::spawn_local(async move {
                                                                                    match remove_grant(&id, kind_remove, &subject_id).await {
                                                                                        Ok(view) => {
                                                                                            access.set(Some(view));
                                                                                            error.set(None);
                                                                                            show_toast.run(
                                                                                                trp(
                                                                                                    "Access revoked: {name}",
                                                                                                    &[("name", &name)],
                                                                                                ),
                                                                                            );
                                                                                        }
                                                                                        Err(cause) => error.set(Some(cause)),
                                                                                    }
                                                                                });
                                                                            }
                                                                        >
                                                                            <TrashIcon />
                                                                        </button>
                                                                    </li>
                                                                }
                                                            })
                                                            .collect_view()
                                                    })
                                            }}
                                        </ul>
                                    </section>
                                    <section
                                        class="share-general"
                                        aria-labelledby="shareGeneralTitle"
                                    >
                                        <span class="share-general-icon" aria-hidden="true">
                                            <GlobeIcon />
                                        </span>
                                        <div class="share-general-copy">
                                            <h3 class="share-general-title" id="shareGeneralTitle">
                                                {move || tr("General access")}
                                            </h3>
                                            <p class="share-general-desc">
                                                {move || {
                                                    access
                                                        .get()
                                                        .map(|view| scope_description(view.scope))
                                                        .unwrap_or_default()
                                                }}
                                            </p>
                                        </div>
                                        <div class="share-general-controls">
                                            <span class="share-role-wrap">
                                                <select
                                                    class="share-select is-wide"
                                                    aria-label=move || tr("Who can open the artifact")
                                                    prop:value=move || {
                                                        access
                                                            .get()
                                                            .map(|view| view.scope.slug())
                                                            .unwrap_or("restricted")
                                                    }
                                                    on:change=move |event| {
                                                        let Some(scope) = GeneralScope::parse(
                                                            &event_target_value(&event),
                                                        ) else {
                                                            return;
                                                        };
                                                        let id = item_id.get_value();
                                                        let role = access
                                                            .get_untracked()
                                                            .map(|view| view.general_role)
                                                            .unwrap_or(ObjectRole::Viewer);
                                                        leptos::task::spawn_local(async move {
                                                            match set_general(&id, scope, role).await {
                                                                Ok(view) => {
                                                                    access.set(Some(view));
                                                                    error.set(None);
                                                                }
                                                                Err(cause) => error.set(Some(cause)),
                                                            }
                                                        });
                                                    }
                                                >
                                                    <option value="restricted">
                                                        {move || tr("Only invited")}
                                                    </option>
                                                    <option value="members">
                                                        {move || tr("All members")}
                                                    </option>
                                                    <option value="public">
                                                        {move || tr("Anyone with the link")}
                                                    </option>
                                                </select>
                                                <ChevronDownIcon />
                                            </span>
                                            <span class="share-role-wrap">
                                                <select
                                                    class="share-select is-wide"
                                                    aria-label=move || tr("General access rights")
                                                    prop:value=move || {
                                                        access
                                                            .get()
                                                            .map(|view| view.general_role.slug())
                                                            .unwrap_or("viewer")
                                                    }
                                                    disabled=move || {
                                                        access
                                                            .get()
                                                            .map(|view| view.scope == GeneralScope::Restricted)
                                                            .unwrap_or(true)
                                                    }
                                                    on:change=move |event| {
                                                        let Some(role) = ObjectRole::parse(
                                                            &event_target_value(&event),
                                                        ) else {
                                                            return;
                                                        };
                                                        let id = item_id.get_value();
                                                        let scope = access
                                                            .get_untracked()
                                                            .map(|view| view.scope)
                                                            .unwrap_or(GeneralScope::Restricted);
                                                        leptos::task::spawn_local(async move {
                                                            match set_general(&id, scope, role).await {
                                                                Ok(view) => {
                                                                    access.set(Some(view));
                                                                    error.set(None);
                                                                }
                                                                Err(cause) => error.set(Some(cause)),
                                                            }
                                                        });
                                                    }
                                                >
                                                    <option value="viewer">
                                                        {move || tr("Viewer")}
                                                    </option>
                                                    <option value="editor">
                                                        {move || tr("Editor")}
                                                    </option>
                                                </select>
                                                <ChevronDownIcon />
                                            </span>
                                        </div>
                                    </section>
                                    <section
                                        class="share-link-section"
                                        aria-labelledby="shareLinkLabel"
                                    >
                                        <label
                                            class="share-link-label"
                                            id="shareLinkLabel"
                                            for="shareLinkInput"
                                        >
                                            {move || tr("Link")}
                                        </label>
                                        <div class="share-link-row">
                                            <input
                                                class="share-link-input"
                                                id="shareLinkInput"
                                                node_ref=link_input
                                                type="text"
                                                readonly=""
                                                prop:value=link
                                            />
                                            <button
                                                class="share-copy"
                                                type="button"
                                                on:click=copy_link
                                            >
                                                <CopyIcon />
                                                <span>
                                                    {move || {
                                                        if copied.get() {
                                                            tr("Copied")
                                                        } else {
                                                            tr("Copy link")
                                                        }
                                                    }}
                                                </span>
                                            </button>
                                        </div>
                                        <p class="share-note">
                                            {move || {
                                                access
                                                    .get()
                                                    .map(|view| link_note(view.scope))
                                                    .unwrap_or_default()
                                            }}
                                        </p>
                                    </section>
                                </div>
                            </div>
                            {move || {
                                toast
                                    .get()
                                    .map(|message| {
                                        view! {
                                            <div class="od-toast" role="status" aria-live="polite">
                                                {message}
                                            </div>
                                        }
                                    })
                            }}
                        </div>
                    }
                })
        }}
    }
}
