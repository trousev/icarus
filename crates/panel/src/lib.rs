mod admin;
mod api;
mod app;
mod browser_live;
mod bulletin;
mod files;
mod folder_menu;
mod format;
mod i18n;
mod maintenance;
mod object;
mod plugins;
mod providers;
mod route;
mod section_header;
mod service;
mod settings;
mod shell;
mod theme;

pub use icarus_panel_kit::{icons, js, parts};

use leptos::prelude::*;

#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(|| view! { <app::App /> });
}
