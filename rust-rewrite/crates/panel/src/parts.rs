//! Markup that more than one screen shows: a settings row, a row's two lines, a person's header.

use leptos::prelude::*;

use crate::i18n::tr;

/// A translated text as a signal, so a language switch re-renders it.
pub fn tr_signal(source: &'static str) -> Signal<String> {
    Signal::derive(move || tr(source))
}

/// A settings row: a title with a description under it, and the control below both.
#[component]
pub fn SettingRow(
    title: Signal<String>,
    description: Signal<String>,
    children: Children,
) -> impl IntoView {
    view! {
        <div class="settings-row">
            <div class="settings-row-head">
                <div class="settings-row-title">{move || title.get()}</div>
                <div class="settings-row-desc">{move || description.get()}</div>
            </div>
            {children()}
        </div>
    }
}

/// The two lines of a row: the name and, when there is one, the line under it.
#[component]
pub fn RowText(
    #[prop(into)] name: Signal<String>,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    view! {
        <span class="row-text">
            <span class="row-name">{move || name.get()}</span>
            {children.map(|children| view! { <span class="row-sub">{children()}</span> })}
        </span>
    }
}

/// The circle before a row's text: initials, an icon for a group, or a photo.
#[component]
pub fn Avatar(
    /// "admin-avatar" in a row, "admin-avatar-lg" in a header.
    #[prop(into)]
    class: String,
    #[prop(optional)] group: bool,
    children: Children,
) -> impl IntoView {
    let class = if group {
        format!("{class} is-group")
    } else {
        class
    };
    view! {
        <span class=class aria-hidden="true">
            {children()}
        </span>
    }
}

/// A person's or a group's name above the line that describes it.
#[component]
pub fn HeadText(name: Signal<String>, meta: Signal<String>) -> impl IntoView {
    view! {
        <div class="admin-head-text">
            <h1>{move || name.get()}</h1>
            <p class="admin-head-meta">{move || meta.get()}</p>
        </div>
    }
}

/// A block's title in the settings vocabulary: "Connected providers", "New provider".
#[component]
pub fn BlockTitle(title: Signal<String>) -> impl IntoView {
    view! {
        <div class="settings-row-head">
            <div class="settings-row-title">{move || title.get()}</div>
        </div>
    }
}
