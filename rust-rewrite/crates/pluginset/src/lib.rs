//! The installation's choice of plugins: one `Cargo.toml` and one list of lines.
//!
//! Adding a plugin is a dependency and a line here. Removing one is deleting the line: its
//! schema and its rows stay behind, because migrations ran for it (D9).

use icarus_plugin_api::Plugin;

/// Every compiled plugin. The administrator switches them; this list decides what exists in the
/// binary at all.
pub fn install() -> Vec<Box<dyn Plugin>> {
    vec![
        Box::new(icarus_plugin_clock::Clock),
        Box::new(icarus_plugin_titles::Titles),
        Box::new(icarus_plugin_personas::Personas),
        Box::new(icarus_plugin_websearch::WebSearch),
        Box::new(icarus_plugin_memory::Memory),
        Box::new(icarus_plugin_recall::Recall::new()),
    ]
}

/// [`icarus_plugin_host::Defaults`] from `config.yaml`'s `plugins.enabled`/`plugins.disabled`.
pub fn defaults(enabled: &[String], disabled: &[String]) -> icarus_plugin_host::Defaults {
    icarus_plugin_host::Defaults {
        enabled: enabled.to_vec(),
        disabled: disabled.to_vec(),
    }
}
