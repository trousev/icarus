//! The panel's localization: the kit owns the machinery, the panel owns the catalog.

pub use icarus_panel_kit::i18n::*;

/// The one catalog: every screen, the panel's and the plugin pages', is translated from it.
const CATALOG: &str = include_str!("../locales/ru.json");

/// Installs the language for this load; called once, before the first render.
pub fn init() -> leptos::prelude::RwSignal<String> {
    icarus_panel_kit::i18n::load(CATALOG);
    icarus_panel_kit::i18n::init()
}
