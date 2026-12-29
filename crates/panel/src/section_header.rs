// A collapsible section heading in the sidebar: "Pinned", a folder, "Users", "Groups".

use leptos::prelude::*;

use crate::i18n::trp;
use crate::icons::{ChevronRightIcon, DotsIcon};

#[component]
pub fn SectionHeader(
    #[prop(into)] label: String,
    collapsed: bool,
    on_toggle: Callback<()>,
    #[prop(optional, into)] drop_active: bool,
    #[prop(optional)] on_menu: Option<Callback<web_sys::MouseEvent>>,
    #[prop(optional)] menu_open: bool,
) -> impl IntoView {
    let class = format!(
        "chat-group-label section-toggle{}{}",
        if collapsed { " collapsed" } else { "" },
        if drop_active { " drop-target" } else { "" }
    );
    let label_for_aria = label.clone();
    let toggle = view! {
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
    };
    match on_menu {
        Some(on_menu) => {
            let row_class = if menu_open {
                "section-head-row menu-open"
            } else {
                "section-head-row"
            };
            view! {
            <div class=row_class>
                {toggle}
                <button
                    class="section-more"
                    type="button"
                    aria-label=move || trp("Folder actions: {name}", &[("name", label_for_aria.as_str())])
                    aria-haspopup="menu"
                    aria-expanded=menu_open.to_string()
                    on:click=move |event: web_sys::MouseEvent| {
                        event.stop_propagation();
                        on_menu.run(event);
                    }
                >
                    <DotsIcon />
                </button>
            </div>
        }
            .into_any()
        }
        None => toggle.into_any(),
    }
}
