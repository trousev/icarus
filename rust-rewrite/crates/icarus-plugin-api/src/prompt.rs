//! The system prompt as the host assembles it.

use crate::manifest::PromptPart;
use crate::report::RenderedBlock;

/// One block of the prompt. `order` decides where a plugin's block goes among the blocks of the
/// same part: smaller first, ties in dependency order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub part: PromptPart,
    pub title: &'static str,
    pub body: String,
    pub order: i32,
    /// The plugin that contributed the section; the host stamps it after the capability check.
    /// The engine's own language rule uses `"engine"`.
    pub source: &'static str,
}

impl Section {
    pub fn soul(title: &'static str, body: impl Into<String>) -> Self {
        Self {
            part: PromptPart::Soul,
            title,
            body: body.into(),
            order: 0,
            source: "",
        }
    }

    pub fn context(title: &'static str, body: impl Into<String>) -> Self {
        Self {
            part: PromptPart::Context,
            title,
            body: body.into(),
            order: 0,
            source: "",
        }
    }

    pub fn rules(title: &'static str, body: impl Into<String>) -> Self {
        Self {
            part: PromptPart::Rules,
            title,
            body: body.into(),
            order: 0,
            source: "",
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

struct PendingBlock {
    part: &'static str,
    source: &'static str,
    kind: &'static str,
    title: String,
    text: String,
}

impl Prompt {
    /// The text pi receives as its system prompt. Only stable text: the moment, attachments and
    /// other per-turn noise go into the tail of the last user message instead, so the provider
    /// cache sees the same prefix every turn.
    pub fn render(&self) -> String {
        self.render_blocks()
            .into_iter()
            .map(|block| block.text)
            .collect::<Vec<_>>()
            .join("")
    }

    /// The exact partition behind [`Prompt::render`]. Every rendered character belongs to a real
    /// section or tool block: part headings, `### title` lines, intra-part newlines and the
    /// `\n\n` between top-level blocks are attached to the block they introduce or follow.
    /// Concatenating the `text` values in order reproduces [`Prompt::render`] byte for byte.
    pub fn render_blocks(&self) -> Vec<RenderedBlock> {
        let mut paragraphs: Vec<Vec<PendingBlock>> = Vec::new();

        // Soul sections are standalone top-level blocks; whitespace-only bodies disappear, and
        // the title is metadata only (the renderer has never printed it for the soul).
        for section in &self.soul {
            let body = section.body.trim();
            if body.is_empty() {
                continue;
            }
            paragraphs.push(vec![PendingBlock {
                part: "soul",
                source: section.source,
                kind: "section",
                title: section.title.to_owned(),
                text: body.to_owned(),
            }]);
        }

        if !self.context.is_empty() {
            paragraphs.push(group_blocks("context", &self.context));
        }

        if !self.tools.is_empty() {
            let mut blocks = Vec::with_capacity(self.tools.len());
            for (index, tool) in self.tools.iter().enumerate() {
                let line = format!("- `{}` — {}", tool.name, tool.description);
                let text = if index == 0 {
                    format!("## Tools\n{line}")
                } else {
                    format!("\n{line}")
                };
                blocks.push(PendingBlock {
                    part: "tools",
                    source: tool.plugin,
                    kind: "tool",
                    title: tool.name.clone(),
                    text,
                });
            }
            paragraphs.push(blocks);
        }

        if !self.rules.is_empty() {
            paragraphs.push(group_blocks("rules", &self.rules));
        }

        // The blank line between surviving top-level blocks is a trailing suffix on the previous
        // block, so the final block carries no trailing separator.
        for index in 0..paragraphs.len().saturating_sub(1) {
            if let Some(last) = paragraphs[index].last_mut() {
                last.text.push_str("\n\n");
            }
        }

        let mut counters: std::collections::HashMap<&'static str, usize> =
            std::collections::HashMap::new();
        let mut rendered = Vec::new();
        for paragraph in paragraphs {
            for block in paragraph {
                let counter = counters.entry(block.part).or_insert(0);
                let id = format!("{}:{}:{}", block.part, block.source, *counter);
                *counter += 1;
                rendered.push(RenderedBlock {
                    id,
                    part: block.part,
                    source: block.source,
                    kind: block.kind,
                    title: block.title,
                    text: block.text,
                });
            }
        }
        rendered
    }

    /// A short, stable fingerprint: the bridge refreshes the prompt only when this changes.
    pub fn hash(&self) -> String {
        fnv1a(self.render().as_bytes())
    }

    pub fn tool_names(&self) -> Vec<String> {
        self.tools.iter().map(|tool| tool.name.clone()).collect()
    }
}

/// `## Context` / `## Rules` with one `### title` section block per section. The part heading is
/// a prefix on the first block; the newline joining following sections is a prefix on them.
fn group_blocks(part: &'static str, sections: &[Section]) -> Vec<PendingBlock> {
    let heading = match sections[0].part {
        PromptPart::Rules => "## Rules",
        _ => "## Context",
    };
    let mut blocks = Vec::with_capacity(sections.len());
    for (index, section) in sections.iter().enumerate() {
        let body = section.body.trim();
        let segment = if section.title.is_empty() {
            body.to_owned()
        } else {
            format!("### {}\n{}", section.title, body)
        };
        let text = if index == 0 {
            format!("{heading}\n{segment}")
        } else {
            format!("\n{segment}")
        };
        blocks.push(PendingBlock {
            part,
            source: section.source,
            kind: "section",
            title: section.title.to_owned(),
            text,
        });
    }
    blocks
}

/// FNV-1a 64, hex. Not a security boundary: it only has to change when the text changes.
pub(crate) fn fnv1a(bytes: &[u8]) -> String {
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

    fn concat(prompt: &Prompt) -> String {
        prompt
            .render_blocks()
            .into_iter()
            .map(|block| block.text)
            .collect()
    }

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
        assert_eq!(concat(&prompt), prompt.render());
        let blocks = prompt.render_blocks();
        assert_eq!(blocks.len(), 4);
        assert_eq!(blocks[0].part, "soul");
        assert_eq!(blocks[0].kind, "section");
        assert_eq!(blocks[0].title, "Who you are");
        assert_eq!(blocks[0].text, "You are Icarus.\n\n");
        assert_eq!(blocks[1].part, "context");
        assert_eq!(blocks[1].text, "## Context\n### Memory\nNothing yet.\n\n");
        assert_eq!(blocks[2].part, "tools");
        assert_eq!(blocks[2].kind, "tool");
        assert_eq!(blocks[2].title, "rename_chat");
        assert_eq!(blocks[2].source, "titles");
        assert_eq!(
            blocks[2].text,
            "## Tools\n- `rename_chat` — Name the chat\n\n"
        );
        assert_eq!(blocks[3].part, "rules");
        assert_eq!(blocks[3].text, "## Rules\n### Language\nAnswer in Russian.");
        assert_eq!(blocks[3].id, "rules::0");
    }

    #[test]
    fn an_empty_prompt_renders_nothing() {
        let prompt = Prompt::default();
        assert_eq!(prompt.render(), "");
        assert_eq!(prompt.hash(), fnv1a(b""));
        assert!(prompt.render_blocks().is_empty());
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

    #[test]
    fn the_hash_ignores_the_section_source() {
        let mut prompt = Prompt {
            rules: vec![Section::rules("Language", "Answer in English.")],
            ..Prompt::default()
        };
        let first = prompt.hash();
        prompt.rules[0].source = "engine";
        assert_eq!(first, prompt.hash());
    }

    #[test]
    fn empty_and_whitespace_soul_sections_disappear() {
        let prompt = Prompt {
            soul: vec![
                Section::soul("Blank", "   "),
                Section::soul("Who", " You are Icarus. "),
                Section::soul("Empty", ""),
                Section::soul("Again", "Still here."),
            ],
            ..Prompt::default()
        };
        assert_eq!(prompt.render(), "You are Icarus.\n\nStill here.");
        assert_eq!(concat(&prompt), prompt.render());
        let blocks = prompt.render_blocks();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].title, "Who");
        assert_eq!(blocks[0].text, "You are Icarus.\n\n");
        assert_eq!(blocks[1].title, "Again");
        assert_eq!(blocks[1].text, "Still here.");
    }

    #[test]
    fn an_empty_title_omits_the_heading_line() {
        let prompt = Prompt {
            context: vec![Section::context("", "Only the body.")],
            rules: vec![Section::rules("", "Only the rule.")],
            ..Prompt::default()
        };
        assert_eq!(
            prompt.render(),
            "## Context\nOnly the body.\n\n## Rules\nOnly the rule."
        );
        assert_eq!(concat(&prompt), prompt.render());
        let blocks = prompt.render_blocks();
        assert_eq!(blocks[0].title, "");
        assert_eq!(blocks[0].text, "## Context\nOnly the body.\n\n");
        assert_eq!(blocks[1].title, "");
        assert_eq!(blocks[1].text, "## Rules\nOnly the rule.");
    }

    #[test]
    fn empty_bodies_keep_the_current_newline_join() {
        let prompt = Prompt {
            context: vec![
                Section::context("First", ""),
                Section::context("Second", "Body"),
            ],
            rules: vec![Section::rules("Language", "   ")],
            ..Prompt::default()
        };
        assert_eq!(
            prompt.render(),
            "## Context\n### First\n\n### Second\nBody\n\n## Rules\n### Language\n"
        );
        assert_eq!(concat(&prompt), prompt.render());
        let blocks = prompt.render_blocks();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].text, "## Context\n### First\n");
        assert_eq!(blocks[1].text, "\n### Second\nBody\n\n");
        assert_eq!(blocks[2].text, "## Rules\n### Language\n");
    }

    #[test]
    fn only_empty_context_and_rules_sections_keep_their_heading_text() {
        let prompt = Prompt {
            context: vec![Section::context("", "")],
            rules: vec![Section::rules("", "  ")],
            ..Prompt::default()
        };
        assert_eq!(prompt.render(), "## Context\n\n\n## Rules\n");
        assert_eq!(concat(&prompt), prompt.render());
        let blocks = prompt.render_blocks();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].part, "context");
        assert_eq!(blocks[0].text, "## Context\n\n\n");
        assert_eq!(blocks[1].part, "rules");
        assert_eq!(blocks[1].text, "## Rules\n");
    }

    #[test]
    fn multiple_tools_share_the_heading_and_keep_order() {
        let prompt = Prompt {
            tools: vec![
                ToolInfo {
                    name: "a".to_owned(),
                    description: "First".to_owned(),
                    schema: serde_json::json!({"type": "object"}),
                    plugin: "memory",
                },
                ToolInfo {
                    name: "b".to_owned(),
                    description: "Second".to_owned(),
                    schema: serde_json::Value::Null,
                    plugin: "clock",
                },
            ],
            ..Prompt::default()
        };
        assert_eq!(prompt.render(), "## Tools\n- `a` — First\n- `b` — Second");
        assert_eq!(concat(&prompt), prompt.render());
        let blocks = prompt.render_blocks();
        assert_eq!(blocks[0].text, "## Tools\n- `a` — First");
        assert_eq!(blocks[0].source, "memory");
        assert_eq!(blocks[1].text, "\n- `b` — Second");
        assert_eq!(blocks[1].source, "clock");
        assert_eq!(blocks[1].title, "b");
    }

    #[test]
    fn every_block_has_a_unique_id_and_exact_partition() {
        let prompt = Prompt {
            soul: vec![Section::soul("A", "Soul A"), Section::soul("B", "Soul B")],
            context: vec![
                Section::context("C1", "Context one"),
                Section::context("", "Context two"),
            ],
            tools: vec![ToolInfo {
                name: "t".to_owned(),
                description: "Tool".to_owned(),
                schema: serde_json::json!({"type": "object"}),
                plugin: "memory",
            }],
            rules: vec![Section::rules("R", "Rule")],
        };
        let blocks = prompt.render_blocks();
        let text = concat(&prompt);
        assert_eq!(text, prompt.render());
        let mut ids: Vec<&str> = blocks.iter().map(|block| block.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), blocks.len());
        assert_eq!(blocks[0].id, "soul::0");
        assert_eq!(blocks[1].id, "soul::1");
        assert_eq!(blocks[2].id, "context::0");
        assert_eq!(blocks[3].id, "context::1");
        assert_eq!(blocks[4].id, "tools:memory:0");
        assert_eq!(blocks[5].id, "rules::0");
    }
}
