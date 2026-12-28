//! The screens around the conversation: no access yet, and the impersonation banner.

use icarus_core::Impersonation;
use icarus_panel_kit::i18n::{tr, trp};
use icarus_panel_kit::logo::IcarusMark;
use leptos::prelude::*;

#[component]
pub fn ImpersonationBanner(impersonating: Impersonation, on_stop: Callback<()>) -> impl IntoView {
    let login = impersonating.login;
    view! {
        <div class="impersonation-banner" role="status">
            <span>{move || trp("You're impersonating {name}", &[("name", &login)])}</span>
            <button type="button" on:click=move |_| on_stop.run(())>
                {move || tr("Stop impersonating")}
            </button>
        </div>
    }
}

#[component]
pub fn GuestScreen(with_banner: bool) -> impl IntoView {
    let class = if with_banner {
        "guest with-banner"
    } else {
        "guest"
    };
    view! {
        <div class=class>
            <div class="guest-inner">
                <span class="guest-mark" aria-hidden="true">
                    <IcarusMark />
                </span>
                <h1>{move || tr("No access yet")}</h1>
                <p>
                    {move || {
                        tr(
                            "Sorry, you have not been given access yet — but one day you certainly will be.",
                        )
                    }}
                </p>
            </div>
        </div>
    }
}
