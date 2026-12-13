//! The clock: a separate plugin precisely because it is small (D12).
//!
//! It owns no storage and no prompt section: one pi extension registers a TypeScript tool and
//! one setting decides the format. The service resolves the setting and writes it into the
//! container's environment at session start (D14).

use icarus_plugin_api::{ABI, Capability, Extension, Manifest, Plugin, SettingDef};

pub struct Clock;

static MANIFEST: Manifest = Manifest {
    id: "clock",
    name: "Clock",
    version: "0.1.0",
    description: "The current date and time, in the person's preferred format.",
    abi: ABI,
    requires: &[],
    capabilities: &[Capability::Settings, Capability::PiExtension],
};

const CLOCK_TS: &str = include_str!("clock.ts");

#[icarus_plugin_api::async_trait]
impl Plugin for Clock {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::select("format", "Time format", &["iso", "short"], "iso").per_user()]
    }

    fn extensions(&self) -> Vec<Extension> {
        vec![Extension::new("clock.ts", CLOCK_TS).tools(&[(
            "clock_now",
            "The exact current date and time; call it when the current time or date matters for the answer",
        )])]
    }
}
