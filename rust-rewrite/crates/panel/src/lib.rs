mod admin;
mod api;
mod app;
mod chat;
mod format;
mod i18n;
mod logo;
mod maintenance;
mod markdown;
mod mcp_auth;
mod plugins;
mod providers;
mod route;
mod section_header;
mod settings;

pub use icarus_panel_kit::{icons, js, parts};

use leptos::prelude::*;

#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(|| view! { <app::App /> });
}
