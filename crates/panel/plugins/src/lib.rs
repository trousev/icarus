//! The panel's plugin pages: the `panel-plugins` set, exactly like `pluginset` on the service
//! side. The service says which pages exist and who may open them; this crate says what they
//! look like. It also maps an object kind to the plugin view that renders it.

use icarus_core::{Access, PanelItem};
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

/// One object kind a plugin crate renders. The service stores the type and the host plugin on
/// the panel item; the panel asks this set who draws it.
pub struct ObjectPage {
    pub plugin: &'static str,
    pub kind: &'static str,
    pub view: fn(PanelItem) -> AnyView,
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
        Page {
            plugin: "skills",
            id: "skills",
            title: "Skills",
            min_access: Access::User,
            view: || icarus_panel_plugin_skills::page().into_any(),
        },
        Page {
            plugin: "context",
            id: "context",
            title: "System prompt",
            min_access: Access::User,
            view: || icarus_panel_plugin_context::page().into_any(),
        },
        Page {
            plugin: "tailscale",
            id: "tailscale",
            title: "Tailscale",
            min_access: Access::Admin,
            view: || icarus_panel_plugin_tailscale::page().into_any(),
        },
    ]
}

pub fn objects() -> Vec<ObjectPage> {
    vec![ObjectPage {
        plugin: "artifact",
        kind: "artifact.html",
        view: icarus_panel_plugin_artifact::object,
    }]
}

/// The page a route asks for, if this build has it.
pub fn page(plugin: &str, id: &str) -> Option<Page> {
    pages()
        .into_iter()
        .find(|page| page.plugin == plugin && page.id == id)
}

/// The view for an object kind, if this build has one.
pub fn object(plugin: &str, kind: &str) -> Option<ObjectPage> {
    objects()
        .into_iter()
        .find(|object| object.plugin == plugin && object.kind == kind)
}
