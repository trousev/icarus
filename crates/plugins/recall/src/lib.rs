//! Recall: a context section built from another plugin's API.
//!
//! `requires = ["memory"]` (D9 closure): switching recall on switches memory on first, and
//! `host.api("memory")` hands over the typed API — a Rust call, not a wire protocol.

use std::sync::{Arc, OnceLock, Weak};

use icarus_plugin_api::{ABI, Call, Capability, HostApi, Manifest, Plugin, Result, Section};

pub struct Recall {
    /// The host, kept from `start`: the memory API is asked per call, so switching memory on or
    /// off takes effect without a restart. Weak, so the plugin does not keep the host alive.
    host: OnceLock<Weak<dyn HostApi>>,
}

impl Recall {
    pub fn new() -> Self {
        Self {
            host: OnceLock::new(),
        }
    }
}

impl Default for Recall {
    fn default() -> Self {
        Self::new()
    }
}

static MANIFEST: Manifest = Manifest {
    id: "recall",
    name: "Recall",
    version: "0.1.0",
    description: "Adds relevant memories to the prompt, through the memory plugin's API.",
    abi: ABI,
    requires: &["memory"],
    capabilities: &[Capability::Prompt(icarus_plugin_api::PromptPart::Context)],
};

#[icarus_plugin_api::async_trait]
impl Plugin for Recall {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    async fn start(&self, host: Arc<dyn HostApi>) -> Result<()> {
        let _ = self.host.set(Arc::downgrade(&host));
        Ok(())
    }

    async fn prompt(&self, call: &Call) -> Vec<Section> {
        let Some(host) = self.host.get().and_then(Weak::upgrade) else {
            return Vec::new();
        };
        let Some(memory) = host
            .api("memory")
            .and_then(|api| api.downcast_ref::<icarus_plugin_memory::Memory>())
        else {
            return Vec::new();
        };
        let Ok(notes) = memory.recent(call, 3).await else {
            return Vec::new();
        };
        if notes.is_empty() {
            return Vec::new();
        }
        let body = notes
            .iter()
            .map(|note| format!("- {note}"))
            .collect::<Vec<_>>()
            .join("\n");
        vec![Section::context("Earlier notes", body).order(20)]
    }
}
