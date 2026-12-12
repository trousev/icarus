mod admin;
mod api;
mod app;
mod chat;
mod format;
mod i18n;
mod icons;
mod js;
mod logo;
mod markdown;
mod parts;
mod providers;
mod route;
mod section_header;
mod settings;

use leptos::prelude::*;

#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(|| view! { <app::App /> });
}
