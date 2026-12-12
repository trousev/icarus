//! The system prompt as the host assembles it.

use crate::manifest::PromptPart;

/// One block of the prompt. `order` decides where a plugin's block goes among the blocks of the
/// same part: smaller first, ties in dependency order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub part: PromptPart,
    pub title: &'static str,
    pub body: String,
    pub order: i32,
}

impl Section {
    pub fn soul(title: &'static str, body: impl Into<String>) -> Self {
        Self {
            part: PromptPart::Soul,
            title,
            body: body.into(),
            order: 0,
        }
    }

    pub fn context(title: &'static str, body: impl Into<String>) -> Self {
        Self {
            part: PromptPart::Context,
            title,
            body: body.into(),
            order: 0,
        }
    }

    pub fn rules(title: &'static str, body: impl Into<String>) -> Self {
        Self {
            part: PromptPart::Rules,
            title,
            body: body.into(),
            order: 0,
        }
    }

    pub fn order(mut self, order: i32) -> Self {
        self.order = order;
        self
    }
}

/// A tool as the prompt's catalog names it. The JSON Schema travels separately: pi declares the
/// parameters, the prompt only says what the tool is for.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub schema: serde_json::Value,
    /// The plugin that declared it; the bridge uses the name, the admin page the source.
    pub plugin: &'static str,
}

/// The assembled prompt: everything the assistant is told before the chat starts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Prompt {
    pub soul: Vec<Section>,
    pub context: Vec<Section>,
    pub tools: Vec<ToolInfo>,
    pub rules: Vec<Section>,
}

impl Prompt {
    /// The text pi receives as its system prompt. Only stable text: the moment, attachments and
    /// other per-turn noise go into the tail of the last user message instead, so the provider
    /// cache sees the same prefix every turn.
    pub fn render(&self) -> String {
        let mut blocks: Vec<String> = Vec::new();
        for section in &self.soul {
            blocks.push(section.body.trim().to_owned());
        }
        let context = group(&self.context);
        if !context.is_empty() {
            blocks.push(context);
        }
        if !self.tools.is_empty() {
            let mut lines = vec!["## Tools".to_owned()];
            for tool in &self.tools {
                lines.push(format!("- `{}` — {}", tool.name, tool.description));
            }
            blocks.push(lines.join("\n"));
        }
        let rules = group(&self.rules);
        if !rules.is_empty() {
            blocks.push(rules);
        }
        blocks
            .into_iter()
            .filter(|block| !block.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// A short, stable fingerprint: the bridge refreshes the prompt only when this changes.
    pub fn hash(&self) -> String {
        fnv1a(self.render().as_bytes())
    }

    pub fn tool_names(&self) -> Vec<String> {
        self.tools.iter().map(|tool| tool.name.clone()).collect()
    }
}

/// `## Context` / `## Rules` with one `### title` block per section.
fn group(sections: &[Section]) -> String {
    if sections.is_empty() {
        return String::new();
    }
    let heading = match sections[0].part {
        PromptPart::Rules => "## Rules",
        _ => "## Context",
    };
    let mut blocks = vec![heading.to_owned()];
    for section in sections {
        if !section.title.is_empty() {
            blocks.push(format!("### {}", section.title));
        }
        blocks.push(section.body.trim().to_owned());
    }
    blocks.join("\n")
}

/// FNV-1a 64, hex. Not a security boundary: it only has to change when the text changes.
fn fnv1a(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_orders_soul_context_tools_rules() {
        let prompt = Prompt {
            soul: vec![Section::soul("Who you are", "You are Icarus.")],
            context: vec![Section::context("Memory", "Nothing yet.")],
            tools: vec![ToolInfo {
                name: "rename_chat".to_owned(),
                description: "Name the chat".to_owned(),
                schema: serde_json::json!({"type": "object"}),
                plugin: "titles",
            }],
            rules: vec![Section::rules("Language", "Answer in Russian.")],
        };
        assert_eq!(
            prompt.render(),
            "You are Icarus.\n\n## Context\n### Memory\nNothing yet.\n\n\
             ## Tools\n- `rename_chat` — Name the chat\n\n## Rules\n### Language\nAnswer in Russian."
        );
    }

    #[test]
    fn an_empty_prompt_renders_nothing() {
        let prompt = Prompt::default();
        assert_eq!(prompt.render(), "");
        assert_eq!(prompt.hash(), fnv1a(b""));
    }

    #[test]
    fn the_hash_changes_with_the_text() {
        let mut prompt = Prompt::default();
        let first = prompt.hash();
        prompt
            .rules
            .push(Section::rules("Language", "Answer in Russian."));
        assert_ne!(first, prompt.hash());
        let second = prompt.hash();
        prompt.rules[0].body = "Answer in English.".to_owned();
        assert_ne!(second, prompt.hash());
    }
}
