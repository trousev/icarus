//! The panel's plugin pages: the `panel-plugins` set, exactly like `pluginset` on the service
//! side. The service says which pages exist and who may open them; this crate says what they
//! look like.

use icarus_core::Access;
use leptos::prelude::*;

/// One page a plugin crate renders. `plugin` and `id` are what the service declares in
/// `PageDef`, so the panel and the server name the same page.
pub struct Page {
    pub plugin: &'static str,
    pub id: &'static str,
    pub title: &'static str,
    pub min_access: Access,
    pub view: fn() -> AnyView,
}

pub fn pages() -> Vec<Page> {
    vec![
        Page {
            plugin: "personas",
            id: "personas",
            title: "Personality",
            min_access: Access::User,
            view: || icarus_panel_plugin_personas::page().into_any(),
        },
        Page {
            plugin: "websearch",
            id: "websearch",
            title: "WebSearch",
            min_access: Access::Admin,
            view: || icarus_panel_plugin_websearch::page().into_any(),
        },
        Page {
            plugin: "memory",
            id: "memory",
            title: "Memory",
            min_access: Access::User,
            view: || icarus_panel_plugin_memory::page().into_any(),
        },
        Page {
            plugin: "mcp",
            id: "mcp",
            title: "MCP",
            min_access: Access::User,
            view: || icarus_panel_plugin_mcp::page().into_any(),
        },
    ]
}

/// The page a route asks for, if this build has it.
pub fn page(plugin: &str, id: &str) -> Option<Page> {
    pages()
        .into_iter()
        .find(|page| page.plugin == plugin && page.id == id)
}
