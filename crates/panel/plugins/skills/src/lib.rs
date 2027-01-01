//! The Skills page: classic Agent Skills with a name, a trigger, instructions, role-based sharing
//! and a personal switch.
//!
//! Permissions are the server's: the page only offers what `canEdit`/`canShare` allows and never
//! decides on its own.

use gloo_timers::future::TimeoutFuture;
use icarus_panel_kit::{
    http::{get, post_json, request_json, send},
    i18n::{current as current_language, format_time, tr, trn, trp},
    icons::{HistoryIcon, ShareIcon, XIcon},
    resize::{PanelResizer, PanelSide},
    ShareDialog,
};
use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use wasm_bindgen::JsValue;

const DATA: &str = "/api/plugins/skills/data";

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Skill {
    id: String,
    name: String,
    trigger: String,
    text: String,
    #[serde(default)]
    files: Vec<SkillFile>,
    role: String,
    enabled: bool,
    can_edit: bool,
    can_delete: bool,
    #[serde(default)]
    can_share: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct SkillFile {
    path: String,
    content: String,
}

#[derive(Clone, Debug, Deserialize)]
struct Overview {
    skills: Vec<Skill>,
    admin: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct History {
    versions: Vec<Version>,
    #[serde(default)]
    can_edit: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Version {
    id: String,
    version: i32,
    kind: String,
    name: String,
    trigger: String,
    text: String,
    #[serde(default)]
    files: Vec<SkillFile>,
    author: Option<String>,
    created_at: i64,
    current: bool,
}

fn version_label(kind: &str) -> String {
    match kind {
        "create" => tr("Skill created"),
        "update" => tr("Skill updated"),
        "enable" => tr("Skill switched on"),
        "disable" => tr("Skill switched off"),
        "restore" => tr("Version restored"),
        other => other.to_owned(),
    }
}

fn same_day(date: &js_sys::Date, other: &js_sys::Date) -> bool {
    date.get_full_year() == other.get_full_year()
        && date.get_month() == other.get_month()
        && date.get_date() == other.get_date()
}

/// "today, 14:32" / "yesterday, 18:04" / "8 December, 11:05" in the panel language.
fn format_history_time(ts: i64) -> String {
    let date = js_sys::Date::new(&JsValue::from_f64(ts as f64));
    let now = js_sys::Date::new_0();
    let time = format_time(ts);
    if same_day(&date, &now) {
        return format!("{}, {time}", tr("today"));
    }
    let yesterday = js_sys::Date::new(&JsValue::from_f64(now.get_time()));
    let day = now.get_date();
    yesterday.set_date(day.saturating_sub(1));
    if same_day(&date, &yesterday) {
        return format!("{}, {time}", tr("yesterday"));
    }
    let locale = if current_language() == "en" {
        "en-US"
    } else {
        "ru-RU"
    };
    let options =
        js_sys::JSON::parse(r#"{"day":"numeric","month":"long"}"#).unwrap_or(JsValue::NULL);
    let day = String::from(date.to_locale_date_string(locale, &options));
    format!("{day}, {time}")
}

fn body_excerpt(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = flat.chars();
    let excerpt: String = chars.by_ref().take(140).collect();
    if chars.next().is_some() {
        format!("{excerpt}…")
    } else {
        excerpt
    }
}

fn role_label(role: &str) -> String {
    match role {
        "owner" => tr("Owner"),
        "editor" => tr("Editor"),
        "viewer" => tr("Viewer"),
        other => other.to_owned(),
    }
}

fn role_tag_class(role: &str) -> &'static str {
    match role {
        "owner" => "skill-tag--owner",
        "editor" => "skill-tag--editor",
        _ => "skill-tag--viewer",
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Draft {
    name: String,
    trigger: String,
    text: String,
    files: Vec<SkillFile>,
}

const FILE_LIMIT: usize = 32;
const FILE_PATH_LIMIT: usize = 200;
const FILE_BYTES_LIMIT: usize = 256 * 1024;
const FILES_BYTES_LIMIT: usize = 1024 * 1024;

fn valid_file_path(raw: &str) -> bool {
    let value = raw.trim();
    if value.is_empty()
        || value.len() > FILE_PATH_LIMIT
        || value.starts_with('/')
        || value.ends_with('/')
        || value.contains('\\')
        || value.contains('\0')
    {
        return false;
    }
    value.split('/').all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && !segment.eq_ignore_ascii_case("SKILL.md")
            && segment != ".icarus-skill-base"
            && segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    })
}

fn valid_files(files: &[SkillFile]) -> bool {
    if files.len() > FILE_LIMIT {
        return false;
    }
    let mut total = 0usize;
    let paths: Vec<String> = files
        .iter()
        .map(|file| file.path.trim().to_owned())
        .collect();
    for (index, file) in files.iter().enumerate() {
        let path = &paths[index];
        if !valid_file_path(path) {
            return false;
        }
        let bytes = file.content.len();
        if bytes > FILE_BYTES_LIMIT {
            return false;
        }
        total += bytes;
        if total > FILES_BYTES_LIMIT {
            return false;
        }
        for other in paths.iter().skip(index + 1) {
            if other == path
                || other.starts_with(&format!("{path}/"))
                || path.starts_with(&format!("{other}/"))
            {
                return false;
            }
        }
    }
    true
}

impl Draft {
    fn new() -> Self {
        Self {
            name: String::new(),
            trigger: String::new(),
            text: String::new(),
            files: Vec::new(),
        }
    }

    fn from_skill(skill: &Skill) -> Self {
        Self {
            name: skill.name.clone(),
            trigger: skill.trigger.clone(),
            text: skill.text.clone(),
            files: skill.files.clone(),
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
        !self.text.trim().is_empty() && valid_files(&self.files)
    }
}

#[derive(Serialize)]
struct SkillWrite {
    name: String,
    trigger: String,
    text: String,
    files: Vec<SkillFile>,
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
    let history_open = RwSignal::new(false);
    let history_skill = RwSignal::new(String::new());
    let history_data = RwSignal::new(None::<History>);
    let history_reload = RwSignal::new(0u32);
    let viewing_id = RwSignal::new(None::<String>);
    let restore_confirm = RwSignal::new(None::<String>);
    let restore_pending = RwSignal::new(false);
    let toast = RwSignal::new(None::<String>);
    let toast_seq = RwSignal::new(0u32);

    let viewing_version = Memo::new(move |_| {
        let id = viewing_id.get()?;
        history_data
            .get()?
            .versions
            .into_iter()
            .find(|version| version.id == id)
    });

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

    Effect::new(move |_| {
        let _ = history_reload.get();
        let _ = version.get();
        if !history_open.get_untracked() {
            return;
        }
        let id = history_skill.get_untracked();
        if id.is_empty() {
            return;
        }
        leptos::task::spawn_local(async move {
            match get::<History>(&format!("{DATA}/skills/{id}/history")).await {
                Ok(history) => {
                    let stale = viewing_id.get_untracked().is_some_and(|viewing| {
                        !history.versions.iter().any(|entry| entry.id == viewing)
                    });
                    if stale {
                        viewing_id.set(None);
                        restore_confirm.set(None);
                    }
                    history_data.set(Some(history));
                    error.set(None);
                }
                Err(cause) => {
                    history_data.set(None);
                    error.set(Some(cause));
                }
            }
        });
    });

    let close_history = Callback::new(move |_| {
        history_open.set(false);
        history_skill.set(String::new());
        history_data.set(None);
        viewing_id.set(None);
        restore_confirm.set(None);
    });

    let saved = Callback::new(move |_| {
        editing.set(None);
        creating.set(false);
        draft.set(None);
        error.set(None);
        history_open.set(false);
        history_skill.set(String::new());
        history_data.set(None);
        viewing_id.set(None);
        restore_confirm.set(None);
        version.update(|value| *value += 1);
    });
    let cancelled = Callback::new(move |_| {
        editing.set(None);
        creating.set(false);
        draft.set(None);
        history_open.set(false);
        history_skill.set(String::new());
        history_data.set(None);
        viewing_id.set(None);
        restore_confirm.set(None);
    });
    let start_new = Callback::new(move |_| {
        creating.set(true);
        editing.set(None);
        draft.set(Some(Draft::new()));
        history_open.set(false);
        history_skill.set(String::new());
        history_data.set(None);
        viewing_id.set(None);
        restore_confirm.set(None);
    });
    let start_edit = Callback::new(move |skill: Skill| {
        creating.set(false);
        editing.set(Some(skill.id.clone()));
        draft.set(Some(Draft::from_skill(&skill)));
        history_open.set(false);
        history_skill.set(String::new());
        history_data.set(None);
        viewing_id.set(None);
        restore_confirm.set(None);
    });

    let open_history = Callback::new(move |id: String| {
        history_skill.set(id);
        history_data.set(None);
        viewing_id.set(None);
        restore_confirm.set(None);
        history_open.set(true);
        history_reload.update(|value| *value += 1);
    });

    let select_version = Callback::new(move |entry: Version| {
        restore_confirm.set(None);
        if entry.current {
            viewing_id.set(None);
        } else {
            viewing_id.set(Some(entry.id));
        }
    });

    let restore = Callback::new(move |version_id: String| {
        if restore_pending.get_untracked() {
            return;
        }
        restore_pending.set(true);
        let id = history_skill.get_untracked();
        leptos::task::spawn_local(async move {
            let restored = post_json::<Skill, _>(
                &format!("{DATA}/skills/{id}/history/restore"),
                &serde_json::json!({ "versionId": version_id }),
            )
            .await;
            restore_pending.set(false);
            match restored {
                Ok(skill) => {
                    if editing.get_untracked().as_deref() == Some(skill.id.as_str()) {
                        draft.set(Some(Draft::from_skill(&skill)));
                    }
                    viewing_id.set(None);
                    restore_confirm.set(None);
                    error.set(None);
                    version.update(|value| *value += 1);
                    history_reload.update(|value| *value += 1);
                    toast.set(Some(tr("Version restored")));
                    let seq = toast_seq.get_untracked() + 1;
                    toast_seq.set(seq);
                    leptos::task::spawn_local(async move {
                        TimeoutFuture::new(2400).await;
                        if toast_seq.get_untracked() == seq {
                            toast.set(None);
                        }
                    });
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    view! {
        <div class="skills-page">
            <div class="skills-main-wrap">
                <div class="skills-main">
                    <div class="cap-head">
                        <h2 class="cap-title">{move || tr("Skills")}</h2>
                        <p class="cap-desc">
                            {move || {
                                tr(
                                    "Skills teach the agent how to handle recurring tasks. Share a skill with people or groups, and turn it on or off for yourself.",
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
                        if let Some(version) = viewing_version.get() {
                            let can_edit = history_data
                                .get_untracked()
                                .map(|history| history.can_edit)
                                .unwrap_or(false);
                            return view! {
                                <VersionPreview
                                    version=version
                                    can_edit=can_edit
                                    restore_confirm=restore_confirm
                                    restore_pending=restore_pending
                                    on_back=Callback::new(move |_| {
                                        restore_confirm.set(None);
                                        viewing_id.set(None);
                                    })
                                    on_restore=restore
                                />
                            }
                                .into_any();
                        }
                        view! {
                            {move || {
                                data.get()
                                    .map(|overview| {
                                        let admin = overview.admin;
                                        let total = overview.skills.len();
                                        let active = overview
                                            .skills
                                            .iter()
                                            .filter(|skill| skill.enabled)
                                            .count();
                                        let on = active.to_string();
                                        let all = total.to_string();
                                        let rows = overview
                                            .skills
                                            .into_iter()
                                            .map(|skill| {
                                                let is_editing =
                                                    editing.get().as_deref() == Some(skill.id.as_str());
                                                view! {
                                                    <SkillRow
                                                        skill=skill
                                                        admin=admin
                                                        editing=is_editing
                                                        draft=draft
                                                        on_edit=start_edit
                                                        on_saved=saved
                                                        on_cancel=cancelled
                                                        on_history=open_history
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
                                                        is_edit=false
                                                        can_edit=true
                                                        on_saved=saved
                                                        on_cancel=cancelled
                                                        on_history=Callback::new(|_| {})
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
                                        let empty =
                                            total == 0 && !creating.get() && editing.get().is_none();
                                        view! {
                                            <div class="ext-toolbar">
                                                <div class="ext-counter">
                                                    {trp(
                                                        "Active {on} of {total}",
                                                        &[("on", &on), ("total", &all)],
                                                    )}
                                                </div>
                                                <div class="ext-hint">
                                                    {move || {
                                                        tr("The checkbox turns a skill on or off for you")
                                                    }}
                                                </div>
                                            </div>
                                            {empty
                                                .then(|| {
                                                    view! {
                                                        <div class="provider-empty">
                                                            {move || tr("No skills yet.")}
                                                        </div>
                                                    }
                                                })}
                                            {(total > 0)
                                                .then(|| view! { <div class="ext-list">{rows}</div> })}
                                            {form}
                                            {add}
                                        }
                                    })
                            }}
                        }
                            .into_any()
                    }}
                </div>
            </div>
            <Show when=move || history_open.get()>
                <PanelResizer
                    apply_to="skillsHistoryPanel"
                    property="--panel-w"
                    side=PanelSide::Right
                    storage_key="skills-history"
                    min=240.0
                    default_width=340.0
                    label=Signal::derive(move || tr("Resize history"))
                    class="is-history"
                />
            </Show>
            <aside
                class="memory-history"
                id="skillsHistoryPanel"
                hidden=move || !history_open.get()
                aria-label=move || tr("History")
            >
                <header class="memory-history-head">
                    <h2 class="memory-history-title">{move || tr("History")}</h2>
                    <button
                        class="icon-btn discuss-close"
                        type="button"
                        aria-label=move || tr("Close history")
                        on:click=move |_| close_history.run(())
                    >
                        <XIcon />
                    </button>
                </header>
                <div class="memory-history-body">
                    {move || {
                        let Some(history) = history_data.get() else {
                            return view! {
                                <div class="history-empty">
                                    <p class="history-empty-title">
                                        {move || tr("No versions yet")}
                                    </p>
                                </div>
                            }
                                .into_any();
                        };
                        let count = history.versions.len();
                        if count == 0 {
                            return view! {
                                <div class="history-empty">
                                    <span aria-hidden="true">
                                        <HistoryIcon />
                                    </span>
                                    <p class="history-empty-title">
                                        {move || tr("No versions yet")}
                                    </p>
                                    <p class="history-empty-text">
                                        {move || {
                                            tr(
                                                "The first version will appear here as soon as you change the skill.",
                                            )
                                        }}
                                    </p>
                                </div>
                            }
                                .into_any();
                        }
                        let sub = format!(
                            "{} · {}",
                            trn("{count} version", "{count} versions", count),
                            tr("current highlighted"),
                        );
                        view! {
                            <div class="history-head">
                                <h2 class="history-title">{move || tr("Change history")}</h2>
                                <p class="history-sub">{sub}</p>
                            </div>
                            <ol class="history-list">
                                {history
                                    .versions
                                    .into_iter()
                                    .map(|entry| {
                                        view! {
                                            <HistoryEntry
                                                entry=entry
                                                viewing_id=viewing_id
                                                on_select=select_version
                                            />
                                        }
                                    })
                                    .collect_view()}
                            </ol>
                        }
                            .into_any()
                    }}
                </div>
            </aside>
        </div>
        <div
            class="od-toast"
            role="status"
            aria-live="polite"
            hidden=move || toast.get().is_none()
        >
            {move || toast.get().unwrap_or_default()}
        </div>
    }
}

#[component]
fn RestoreIcon() -> impl IntoView {
    view! {
        <svg class="od-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M1 4v6h6"></path>
            <path d="M3.5 15a9 9 0 1 0 2.1-9.4L1 10"></path>
        </svg>
    }
}

#[component]
fn HistoryEntry(
    entry: Version,
    viewing_id: RwSignal<Option<String>>,
    on_select: Callback<Version>,
) -> impl IntoView {
    let class_id = entry.id.clone();
    let pressed_id = entry.id.clone();
    let select_entry = entry.clone();
    let current = entry.current;
    let version_number = format!("v{}", entry.version);
    let kind_label = version_label(&entry.kind);
    let description = body_excerpt(&entry.text);
    let author = entry.author.clone();
    let created = format_history_time(entry.created_at);
    let current_label = tr("Current");
    view! {
        <li class=move || {
            let viewing = viewing_id.get().as_deref() == Some(class_id.as_str());
            if current {
                "history-item is-current".to_owned()
            } else if viewing {
                "history-item is-viewing".to_owned()
            } else {
                "history-item".to_owned()
            }
        }>
            <button
                class="history-item-select"
                type="button"
                aria-pressed=move || {
                    let viewing = viewing_id.get().as_deref() == Some(pressed_id.as_str());
                    (viewing || (current && viewing_id.get().is_none())).to_string()
                }
                on:click=move |_| on_select.run(select_entry.clone())
            >
                <span class="history-item-top">
                    <span class="history-version">{version_number}</span>
                    <span class="history-item-title">{kind_label}</span>
                    {current
                        .then(|| {
                            view! { <span class="history-badge">{current_label.clone()}</span> }
                        })}
                </span>
                <span class="history-desc">{description}</span>
                <span class="history-meta">
                    {author
                        .map(|author| view! { <span>{author}</span> })}
                    <span>{created}</span>
                </span>
            </button>
        </li>
    }
}

#[component]
fn VersionPreview(
    version: Version,
    can_edit: bool,
    restore_confirm: RwSignal<Option<String>>,
    restore_pending: RwSignal<bool>,
    on_back: Callback<()>,
    on_restore: Callback<String>,
) -> impl IntoView {
    let version_number = format!("v{}", version.version);
    let title = format!("{} · {}", version_label(&version.kind), version.name);
    let entry_id = StoredValue::new(version.id.clone());
    let restore_id = version.id.clone();
    let confirm_id = version.id.clone();
    let files = version.files.clone();
    view! {
        <div class="artifact-preview-bar">
            <div class="artifact-preview-row">
                <div class="artifact-preview-info">
                    <span class="artifact-preview-version">{version_number}</span>
                    <span class="artifact-preview-label">
                        {move || tr("Viewing an older version")}
                    </span>
                    <span class="artifact-preview-title">{title}</span>
                </div>
                <div class="artifact-preview-actions">
                    <button
                        class="history-restore-btn"
                        type="button"
                        on:click=move |_| on_back.run(())
                    >
                        {move || tr("Back to current")}
                    </button>
                    {move || {
                        if !can_edit {
                            return ().into_any();
                        }
                        let id = restore_id.clone();
                        if restore_confirm.get().as_deref() == Some(id.as_str()) {
                            return ().into_any();
                        }
                        let open_id = id.clone();
                        view! {
                            <button
                                class="history-restore-btn"
                                type="button"
                                on:click=move |_| {
                                    restore_confirm.set(Some(open_id.clone()))
                                }
                            >
                                <RestoreIcon />
                                <span>{move || tr("Restore version")}</span>
                            </button>
                        }
                            .into_any()
                    }}
                </div>
            </div>
            {move || {
                if !can_edit
                    || restore_confirm.get().as_deref() != Some(confirm_id.as_str())
                {
                    return ().into_any();
                }
                let id = entry_id.get_value();
                view! {
                    <div class="history-confirm artifact-preview-confirm">
                        <p class="history-confirm-text">
                            {move || {
                                tr(
                                    "Restore this version? The current version will stay in history.",
                                )
                            }}
                        </p>
                        <div class="history-confirm-actions">
                            <button
                                class="history-confirm-btn is-primary"
                                type="button"
                                disabled=move || restore_pending.get()
                                on:click=move |_| on_restore.run(id.clone())
                            >
                                {move || tr("Restore version")}
                            </button>
                            <button
                                class="history-confirm-btn"
                                type="button"
                                disabled=move || restore_pending.get()
                                on:click=move |_| restore_confirm.set(None)
                            >
                                {move || tr("Cancel")}
                            </button>
                        </div>
                    </div>
                }
                    .into_any()
            }}
        </div>
        <div class="provider-editor ws-editor skills-editor skills-version-preview">
            <div class="persona-top-row">
                <div class="settings-row">
                    <div class="settings-row-head">
                        <div class="settings-row-title">{move || tr("Skill name")}</div>
                    </div>
                    <label class="field">
                        <input
                            type="text"
                            disabled=true
                            prop:value=version.name.clone()
                        />
                    </label>
                </div>
            </div>
            <div class="settings-row">
                <div class="settings-row-head">
                    <div class="settings-row-title">{move || tr("Trigger")}</div>
                </div>
                <textarea
                    class="persona-textarea skill-textarea--trigger"
                    rows="2"
                    disabled=true
                    prop:value=version.trigger.clone()
                />
            </div>
            <div class="settings-row">
                <div class="settings-row-head">
                    <div class="settings-row-title">{move || tr("Skill instructions")}</div>
                </div>
                <textarea
                    class="persona-textarea skill-textarea--text"
                    rows="9"
                    disabled=true
                    prop:value=version.text.clone()
                />
            </div>
            {(!files.is_empty())
                .then(|| {
                    view! {
                        <div class="settings-row">
                            <div class="settings-row-head">
                                <div class="settings-row-title">
                                    {move || tr("Attached files")}
                                </div>
                            </div>
                            <div class="skill-files-list">
                                {files
                                    .iter()
                                    .map(|file| {
                                        view! {
                                            <div class="skill-file-row">
                                                <label class="field">
                                                    <input
                                                        type="text"
                                                        disabled=true
                                                        prop:value=file.path.clone()
                                                    />
                                                </label>
                                                <textarea
                                                    class="persona-textarea skill-textarea--file"
                                                    rows="6"
                                                    disabled=true
                                                    prop:value=file.content.clone()
                                                />
                                            </div>
                                        }
                                    })
                                    .collect_view()}
                            </div>
                        </div>
                    }
                })}
        </div>
    }
}

#[component]
fn SkillRow(
    skill: Skill,
    admin: bool,
    editing: bool,
    draft: RwSignal<Option<Draft>>,
    on_edit: Callback<Skill>,
    on_saved: Callback<()>,
    on_cancel: Callback<()>,
    on_history: Callback<String>,
    error: RwSignal<Option<String>>,
    version: RwSignal<u32>,
) -> impl IntoView {
    let id_for_toggle = skill.id.clone();
    let skill_for_edit = skill.clone();
    let name = skill.name.clone();
    let toggle_label = trp("Turn the skill “{name}” on or off", &[("name", &name)]);
    let enabled = skill.enabled;
    let can_edit = skill.can_edit;
    let can_share = skill.can_share;
    let role = skill.role.clone();
    let tag_class = role_tag_class(&role);
    let access_text = role_label(&role);
    let share_open = RwSignal::new(false);
    let share_base = format!("/api/access/skill/{}", skill.id);
    let share_title = tr("Share skill");
    let share_subtitle = tr("Invite people or open access for everyone.");
    let share_noun = tr("skill");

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
                    {can_share
                        .then(|| {
                            view! {
                                <button
                                    class="ext-more"
                                    type="button"
                                    aria-haspopup="dialog"
                                    on:click=move |_| share_open.set(true)
                                >
                                    <ShareIcon />
                                    <span>{move || tr("Share")}</span>
                                </button>
                            }
                        })}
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
                                is_edit=true
                                can_edit=can_edit
                                on_saved=on_saved
                                on_cancel=on_cancel
                                on_history=on_history
                                error=error
                            />
                        </div>
                    }
                })}
            <ShareDialog
                base=share_base
                open=share_open
                title=share_title
                subtitle=share_subtitle
                noun=share_noun
                link=None
                allow_members=admin
            />
        </div>
    }
}

#[component]
fn SkillEditor(
    draft: RwSignal<Option<Draft>>,
    skill_id: Option<String>,
    is_edit: bool,
    can_edit: bool,
    on_saved: Callback<()>,
    on_cancel: Callback<()>,
    on_history: Callback<String>,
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
            files: current
                .files
                .into_iter()
                .map(|file| SkillFile {
                    path: file.path.trim().to_owned(),
                    content: file.content,
                })
                .collect(),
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

    let add_file = move |_| {
        edit(draft, |draft| {
            draft.files.push(SkillFile {
                path: String::new(),
                content: String::new(),
            });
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
            <div class="settings-row">
                <div class="settings-row-head">
                    <div class="settings-row-title">{move || tr("Attached files")}</div>
                </div>
                <div class="skill-files-list">
                    <For
                        each=move || {
                            (0..draft.get().map(|draft| draft.files.len()).unwrap_or(0))
                                .collect::<Vec<_>>()
                        }
                        key=|index| *index
                        children=move |index| {
                            let path_value = move || {
                                draft
                                    .get()
                                    .and_then(|draft| draft.files.get(index).map(|file| file.path.clone()))
                                    .unwrap_or_default()
                            };
                            let content_value = move || {
                                draft
                                    .get()
                                    .and_then(|draft| {
                                        draft.files.get(index).map(|file| file.content.clone())
                                    })
                                    .unwrap_or_default()
                            };
                            view! {
                                <div class="skill-file-row">
                                    <div class="skill-file-head">
                                        <label class="field">
                                            <input
                                                type="text"
                                                placeholder="scripts/helper.py"
                                                autocomplete="off"
                                                spellcheck="false"
                                                disabled=!can_edit
                                                prop:value=path_value
                                                on:input=move |event| edit(draft, |draft| {
                                                    if let Some(file) = draft.files.get_mut(index) {
                                                        file.path = event_target_value(&event);
                                                    }
                                                })
                                            />
                                        </label>
                                        {can_edit
                                            .then(|| {
                                                view! {
                                                    <button
                                                        class="btn-ghost skill-file-remove"
                                                        type="button"
                                                        aria-label=move || tr("Remove file")
                                                        on:click=move |_| edit(draft, |draft| {
                                                            if index < draft.files.len() {
                                                                draft.files.remove(index);
                                                            }
                                                        })
                                                    >
                                                        {move || tr("Remove")}
                                                    </button>
                                                }
                                            })}
                                    </div>
                                    <textarea
                                        class="persona-textarea skill-textarea--file"
                                        rows="6"
                                        placeholder=move || tr("File contents")
                                        disabled=!can_edit
                                        prop:value=content_value
                                        on:input=move |event| edit(draft, |draft| {
                                            if let Some(file) = draft.files.get_mut(index) {
                                                file.content = event_target_value(&event);
                                            }
                                        })
                                    />
                                </div>
                            }
                        }
                    />
                </div>
                {can_edit
                    .then(|| {
                        view! {
                            <button
                                class="btn-ghost skill-file-add"
                                type="button"
                                on:click=add_file
                            >
                                {move || tr("Add file")}
                            </button>
                        }
                    })}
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
                                    let id = skill_id.get_value().unwrap_or_default();
                                    view! {
                                        <button
                                            class="memory-history-btn"
                                            type="button"
                                            on:click=move |_| on_history.run(id.clone())
                                        >
                                            <HistoryIcon />
                                            <span>{move || tr("History")}</span>
                                        </button>
                                    }
                                })}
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

#[cfg(test)]
mod tests {
    use super::{role_label, version_label, Draft};

    fn draft() -> Draft {
        Draft {
            name: "standup-format".to_owned(),
            trigger: "Use when I ask for a daily standup summary.".to_owned(),
            text: "List yesterday, today and blockers.".to_owned(),
            files: Vec::new(),
        }
    }

    #[test]
    fn draft_validates_agent_skill_fields() {
        assert!(draft().valid());
        let mut invalid = draft();
        invalid.name = "Standup Format".to_owned();
        assert!(!invalid.valid());
        invalid.name = "standup--format".to_owned();
        assert!(!invalid.valid());
        let mut missing_trigger = draft();
        missing_trigger.trigger = "  ".to_owned();
        assert!(!missing_trigger.valid());
        let mut missing_text = draft();
        missing_text.text = "".to_owned();
        assert!(!missing_text.valid());
    }

    #[test]
    fn draft_validates_attached_file_paths_and_collisions() {
        let mut with_file = draft();
        with_file.files.push(super::SkillFile {
            path: "scripts/helper.py".to_owned(),
            content: "print('hi')".to_owned(),
        });
        assert!(with_file.valid());
        for bad in [
            "/abs.py",
            "../escape.py",
            "SKILL.md",
            ".icarus-skill-base",
            "a b.py",
            "a\\b.py",
        ] {
            let mut invalid = with_file.clone();
            invalid.files[0].path = bad.to_owned();
            assert!(!invalid.valid(), "{bad}");
        }
        let mut duplicate = with_file.clone();
        duplicate.files.push(super::SkillFile {
            path: "scripts/helper.py".to_owned(),
            content: "other".to_owned(),
        });
        assert!(!duplicate.valid());
        let mut collision = with_file.clone();
        collision.files.push(super::SkillFile {
            path: "scripts/helper.py/nested.js".to_owned(),
            content: "x".to_owned(),
        });
        assert!(!collision.valid());
    }

    #[test]
    fn roles_and_history_kinds_have_readable_labels() {
        assert_eq!(role_label("owner"), "Owner");
        assert_eq!(role_label("editor"), "Editor");
        assert_eq!(role_label("viewer"), "Viewer");
        assert_eq!(version_label("create"), "Skill created");
        assert_eq!(version_label("update"), "Skill updated");
        assert_eq!(version_label("enable"), "Skill switched on");
        assert_eq!(version_label("disable"), "Skill switched off");
        assert_eq!(version_label("restore"), "Version restored");
        assert_eq!(version_label("other"), "other");
    }
}
