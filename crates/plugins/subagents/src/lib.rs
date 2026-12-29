//! Subagents: the model hands off self-contained tasks to child pi processes and gets only
//! their reports back. The runtime is a pi extension because a child must share the chat's
//! container, workspace, provider keys and bridged tools; the plugin owns the tool declaration,
//! the stable prompt rule and the installation settings the extension reads at session start.

use icarus_plugin_api::{
    ABI, Call, Capability, Extension, Manifest, Plugin, PromptPart, ScopeKind, Section, SettingDef,
    SettingKind, ToolMode,
};

const SUBAGENTS_TOOL: &str = "Delegates one or more self-contained tasks to child pi processes with isolated context. Each child works in its own conversation, may use its role's tools, and returns a compact report to the parent. Use it when a job splits into independent parts, when reading or searching would flood the conversation, or when a claim needs an independent check. The call blocks until every task finishes.";

const SUBAGENTS_TS: &str = include_str!("subagents.ts");
const SUBAGENTS_CHILD_TS: &str = include_str!("subagents-child.ts");

pub struct Subagents;

static MANIFEST: Manifest = Manifest {
    id: "subagents",
    name: "Subagents",
    version: "0.1.0",
    description: "Delegates self-contained tasks to child pi processes with isolated context.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::PiExtension,
        Capability::Prompt(PromptPart::Rules),
        Capability::Settings,
    ],
};

const fn setting(key: &'static str, name: &'static str, default: &'static str) -> SettingDef {
    SettingDef {
        key,
        name,
        kind: SettingKind::Text,
        scopes: &[ScopeKind::Install],
        options: &[],
        default,
    }
}

#[icarus_plugin_api::async_trait]
impl Plugin for Subagents {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            setting("concurrency", "Parallel tasks (1-8)", "4"),
            setting("max_tasks", "Tasks per call (1-40)", "40"),
            setting("task_timeout_seconds", "Task timeout, seconds", "300"),
            setting("budget_seconds", "Whole call budget, seconds", "900"),
            setting("model_fast", "Fast tier model (provider/id)", ""),
            setting("model_strong", "Strong tier model (provider/id)", ""),
            setting("model_check", "Check tier model (provider/id)", ""),
        ]
    }

    fn extensions(&self) -> Vec<Extension> {
        vec![
            Extension::new("subagents.ts", SUBAGENTS_TS).tools(&[(
                "subagent",
                SUBAGENTS_TOOL,
                ToolMode::Writes,
            )]),
            Extension::new("subagents-child.ts", SUBAGENTS_CHILD_TS),
        ]
    }

    async fn prompt(&self, call: &Call) -> Vec<Section> {
        if call.private {
            return Vec::new();
        }
        vec![Section::rules(
            "Subagents",
            "When a request naturally splits into independent investigations, long reading or searching, or a separate check of a claim, use the `subagent` tool instead of doing everything in one context. Keep simple conversations, translations, short explanations and aesthetic or creative tasks in the main conversation. Give each task all context it needs because the child cannot see this conversation, ask for a compact answer, and request the `checker` role when independence matters.",
        )]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_declares_the_capability_surface() {
        let plugin = Subagents;
        let manifest = plugin.manifest();
        assert_eq!(manifest.id, "subagents");
        assert!(manifest.has(Capability::PiExtension));
        assert!(manifest.has(Capability::Prompt(PromptPart::Rules)));
        assert!(manifest.has(Capability::Settings));
        let extensions = plugin.extensions();
        let tool_extension = extensions
            .iter()
            .find(|extension| extension.file == "subagents.ts")
            .expect("the tool extension");
        assert_eq!(tool_extension.tools.len(), 1);
        assert_eq!(tool_extension.tools[0].0, "subagent");
        assert!(
            extensions
                .iter()
                .any(|extension| extension.file == "subagents-child.ts")
        );
        assert!(tool_extension.source.contains("name: \"subagent\""));
        assert!(tool_extension.source.contains("--exclude-tools"));
    }

    #[test]
    fn settings_expose_limits_and_model_tiers() {
        let keys: Vec<&str> = Subagents
            .settings()
            .iter()
            .map(|setting| setting.key)
            .collect();
        for expected in [
            "concurrency",
            "max_tasks",
            "task_timeout_seconds",
            "budget_seconds",
            "model_fast",
            "model_strong",
            "model_check",
        ] {
            assert!(keys.contains(&expected), "{keys:?}");
        }
    }
}
