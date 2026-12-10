// A collapsible section heading in the sidebar: "Pinned", a folder, "Users", "Groups".

use leptos::prelude::*;

use crate::icons::ChevronRightIcon;

#[component]
pub fn SectionHeader(
    #[prop(into)] label: String,
    collapsed: bool,
    on_toggle: Callback<()>,
    #[prop(optional, into)] drop_active: bool,
) -> impl IntoView {
    let class = format!(
        "chat-group-label section-toggle{}{}",
        if collapsed { " collapsed" } else { "" },
        if drop_active { " drop-target" } else { "" }
    );
    view! {
        <button
            class=class
            type="button"
            aria-expanded=(!collapsed).to_string()
            on:click=move |_| on_toggle.run(())
        >
            <span class="section-chevron" aria-hidden="true">
                <ChevronRightIcon />
            </span>
            <span class="section-name">{label}</span>
        </button>
    }
}
