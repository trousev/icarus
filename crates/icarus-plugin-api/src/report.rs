//! The inspectable prompt report: exact text blocks, their owners and approximate token cost.
//!
//! Everything here is derived from [`Prompt`] and its [`Prompt::render_blocks`] partition. The
//! report renders the blocks once, concatenates them for the prompt text and hashes those same
//! bytes, so the character counts and the concatenated prompt agree byte for byte.

use serde::Serialize;

use crate::prompt::{Prompt, fnv1a};

/// One leaf block of a rendered prompt. Concatenating every `text` in render order yields
/// [`Prompt::render`] byte for byte.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedBlock {
    pub id: String,
    pub part: &'static str,
    pub source: &'static str,
    /// `section` or `collection`.
    pub kind: &'static str,
    pub title: String,
    pub text: String,
}

/// The full prompt as the inspector returns it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptReport {
    pub hash: String,
    pub prompt: String,
    pub chars: usize,
    pub tokens_estimate: usize,
    pub parts: Vec<PartReport>,
    pub tool_schemas: ToolSchemaCost,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartReport {
    /// `soul`, `context`, `tools` or `rules`.
    pub key: &'static str,
    pub chars: usize,
    pub tokens_estimate: usize,
    pub sources: Vec<SourceReport>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceReport {
    pub id: &'static str,
    /// The plugin's manifest name, or `System` for the engine.
    pub name: String,
    /// `plugin` or `engine`.
    pub kind: &'static str,
    pub chars: usize,
    pub tokens_estimate: usize,
    pub blocks: Vec<BlockReport>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockReport {
    pub id: String,
    pub kind: &'static str,
    pub title: String,
    pub text: String,
    pub chars: usize,
    pub tokens_estimate: usize,
}

/// The separate, non-prompt cost of the declared tool schemas.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSchemaCost {
    pub chars: usize,
    pub tokens_estimate: usize,
    pub tools: Vec<ToolSchemaReport>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSchemaReport {
    pub name: String,
    pub source: &'static str,
    /// Compact JSON of the schema.
    pub schema: String,
    pub chars: usize,
    pub tokens_estimate: usize,
}

/// Approximate token cost: one token per four characters, rounded up.
pub fn tokens_estimate(chars: usize) -> usize {
    chars.div_ceil(4)
}

impl PromptReport {
    /// Build a report from a complete prompt. `source_name` resolves a plugin id to its manifest
    /// name; an unknown source keeps its id as the name, and the engine is always `System`.
    pub fn from_prompt(prompt: &Prompt, source_name: impl Fn(&str) -> Option<String>) -> Self {
        let blocks = prompt.render_blocks();
        let rendered: String = blocks.iter().map(|block| block.text.as_str()).collect();
        let chars = rendered.chars().count();

        let mut parts = Vec::new();
        for key in ["soul", "context", "tools", "rules"] {
            let mut sources: Vec<SourceReport> = Vec::new();
            for block in blocks.iter().filter(|block| block.part == key) {
                let id = effective_source(block.source);
                let source_index = match sources.iter().position(|source| source.id == id) {
                    Some(index) => index,
                    None => {
                        let kind = if id == "engine" { "engine" } else { "plugin" };
                        let name = if id == "engine" {
                            "System".to_owned()
                        } else {
                            source_name(id)
                                .filter(|name| !name.is_empty())
                                .unwrap_or_else(|| id.to_owned())
                        };
                        sources.push(SourceReport {
                            id,
                            name,
                            kind,
                            chars: 0,
                            tokens_estimate: 0,
                            blocks: Vec::new(),
                        });
                        sources.len() - 1
                    }
                };
                let block_chars = block.text.chars().count();
                sources[source_index].blocks.push(BlockReport {
                    id: block.id.clone(),
                    kind: block.kind,
                    title: block.title.clone(),
                    text: block.text.clone(),
                    chars: block_chars,
                    tokens_estimate: tokens_estimate(block_chars),
                });
            }
            if sources.is_empty() {
                continue;
            }
            for source in &mut sources {
                source.chars = source.blocks.iter().map(|block| block.chars).sum();
                source.tokens_estimate = tokens_estimate(source.chars);
            }
            let part_chars: usize = sources.iter().map(|source| source.chars).sum();
            parts.push(PartReport {
                key,
                chars: part_chars,
                tokens_estimate: tokens_estimate(part_chars),
                sources,
            });
        }

        let mut schema_chars = 0usize;
        let mut tools = Vec::new();
        for tool in prompt.all_tools() {
            if tool.schema.is_null() {
                continue;
            }
            let schema = serde_json::to_string(&tool.schema).unwrap_or_default();
            let chars = schema.chars().count();
            schema_chars += chars;
            tools.push(ToolSchemaReport {
                name: tool.name.clone(),
                source: tool.plugin,
                schema,
                chars,
                tokens_estimate: tokens_estimate(chars),
            });
        }

        Self {
            hash: fnv1a(rendered.as_bytes()),
            prompt: rendered,
            chars,
            tokens_estimate: tokens_estimate(chars),
            parts,
            tool_schemas: ToolSchemaCost {
                chars: schema_chars,
                tokens_estimate: tokens_estimate(schema_chars),
                tools,
            },
        }
    }
}

fn effective_source(source: &'static str) -> &'static str {
    if source.is_empty() { "engine" } else { source }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collection::{ToolCollection, ToolVisibility};
    use crate::prompt::{Section, ToolInfo};

    fn names(id: &str) -> Option<String> {
        match id {
            "memory" => Some("Memory".to_owned()),
            "personas" => Some("Personalities".to_owned()),
            _ => None,
        }
    }

    fn tool(
        name: &str,
        description: &str,
        schema: serde_json::Value,
        plugin: &'static str,
    ) -> ToolInfo {
        ToolInfo {
            name: name.to_owned(),
            description: description.to_owned(),
            schema,
            plugin,
        }
    }

    #[test]
    fn report_sums_match_the_exact_blocks() {
        let mut soul = Section::soul("Persona", "You are Icarus.");
        soul.source = "personas";
        let mut memory = Section::context("Memory", "A fact.");
        memory.source = "memory";
        let mut rule = Section::rules("Language", "Answer in English.");
        rule.source = "engine";
        let prompt = Prompt {
            soul: vec![soul],
            context: vec![memory],
            collections: vec![ToolCollection::new(
                "Memory",
                "Facts.",
                ToolVisibility::Described,
                vec![
                    tool(
                        "add_memory",
                        "Remember a fact",
                        serde_json::json!({"type": "object", "properties": {"text": {"type": "string"}}}),
                        "memory",
                    ),
                    tool(
                        "clock_now",
                        "The current time",
                        serde_json::Value::Null,
                        "clock",
                    ),
                ],
                "memory",
            )],
            rules: vec![rule],
        };
        let report = PromptReport::from_prompt(&prompt, names);
        assert_eq!(report.prompt, prompt.render());
        assert_eq!(report.hash, prompt.hash());
        assert_eq!(report.chars, report.prompt.chars().count());
        assert_eq!(report.tokens_estimate, report.chars.div_ceil(4));
        assert_eq!(
            report.chars,
            report.parts.iter().map(|part| part.chars).sum::<usize>()
        );
        for part in &report.parts {
            assert_eq!(part.tokens_estimate, part.chars.div_ceil(4));
            assert_eq!(
                part.chars,
                part.sources
                    .iter()
                    .map(|source| source.chars)
                    .sum::<usize>()
            );
            for source in &part.sources {
                assert_eq!(source.tokens_estimate, source.chars.div_ceil(4));
                assert_eq!(
                    source.chars,
                    source.blocks.iter().map(|block| block.chars).sum::<usize>()
                );
                for block in &source.blocks {
                    assert_eq!(block.chars, block.text.chars().count());
                    assert_eq!(block.tokens_estimate, block.chars.div_ceil(4));
                }
            }
        }
        let part_keys: Vec<&str> = report.parts.iter().map(|part| part.key).collect();
        assert_eq!(part_keys, ["soul", "context", "tools", "rules"]);

        let soul_part = &report.parts[0];
        assert_eq!(soul_part.sources[0].id, "personas");
        assert_eq!(soul_part.sources[0].name, "Personalities");
        assert_eq!(soul_part.sources[0].kind, "plugin");
        let context = &report.parts[1];
        assert_eq!(context.sources[0].id, "memory");
        assert_eq!(context.sources[0].name, "Memory");
        let tools = &report.parts[2];
        let source_ids: Vec<&str> = tools.sources.iter().map(|source| source.id).collect();
        assert_eq!(source_ids, ["memory"]);
        let rules = &report.parts[3];
        assert_eq!(rules.sources[0].id, "engine");
        assert_eq!(rules.sources[0].name, "System");
        assert_eq!(rules.sources[0].kind, "engine");

        // Null schemas stay in the Tools part but never in the schema cost.
        assert_eq!(report.tool_schemas.tools.len(), 1);
        let schema = &report.tool_schemas.tools[0];
        assert_eq!(schema.name, "add_memory");
        assert_eq!(schema.source, "memory");
        assert_eq!(
            schema.schema,
            serde_json::to_string(&prompt.all_tools().next().unwrap().schema).unwrap()
        );
        assert_eq!(report.tool_schemas.chars, schema.chars);
        assert_eq!(
            report.tool_schemas.tokens_estimate,
            schema.chars.div_ceil(4)
        );
    }

    #[test]
    fn non_adjacent_blocks_of_one_source_merge_in_render_order() {
        let prompt = Prompt {
            collections: vec![
                ToolCollection::new(
                    "Memory",
                    "Facts.",
                    ToolVisibility::Normal,
                    vec![tool(
                        "memory_rust",
                        "A Rust tool",
                        serde_json::json!({"type": "object"}),
                        "memory",
                    )],
                    "memory",
                ),
                ToolCollection::new(
                    "Clock",
                    "Time.",
                    ToolVisibility::Normal,
                    vec![tool(
                        "clock_now",
                        "An extension tool",
                        serde_json::Value::Null,
                        "clock",
                    )],
                    "clock",
                ),
                ToolCollection::new(
                    "More memory",
                    "More.",
                    ToolVisibility::Normal,
                    vec![tool(
                        "memory_second",
                        "Another Rust tool",
                        serde_json::Value::Null,
                        "memory",
                    )],
                    "memory",
                ),
            ],
            ..Prompt::default()
        };
        let report = PromptReport::from_prompt(&prompt, names);
        let tools = &report.parts[0];
        let source_ids: Vec<&str> = tools.sources.iter().map(|source| source.id).collect();
        assert_eq!(source_ids, ["memory", "clock"]);
        let memory = &tools.sources[0];
        let titles: Vec<&str> = memory
            .blocks
            .iter()
            .map(|block| block.title.as_str())
            .collect();
        assert_eq!(titles, ["Memory", "More memory"]);
        let clock = &tools.sources[1];
        assert_eq!(clock.blocks[0].title, "Clock");
        assert_eq!(
            memory.blocks[0].text,
            "## Tools\n### Memory\nFacts.\nTools:\n- `memory_rust`"
        );
        assert_eq!(
            clock.blocks[0].text,
            "\n\n### Clock\nTime.\nTools:\n- `clock_now`"
        );
    }

    #[test]
    fn unknown_and_empty_sources_are_named_gracefully() {
        let mut section = Section::context("", "Body");
        section.source = "";
        let mut unknown = Section::context("Known", "Elsewhere");
        unknown.source = "mystery";
        let prompt = Prompt {
            context: vec![section, unknown],
            ..Prompt::default()
        };
        let report = PromptReport::from_prompt(&prompt, names);
        let sources = &report.parts[0].sources;
        assert_eq!(sources[0].id, "engine");
        assert_eq!(sources[0].name, "System");
        assert_eq!(sources[0].kind, "engine");
        assert_eq!(sources[1].id, "mystery");
        assert_eq!(sources[1].name, "mystery");
        assert_eq!(sources[1].kind, "plugin");
    }

    #[test]
    fn an_empty_prompt_has_no_parts_and_zero_schema_cost() {
        let report = PromptReport::from_prompt(&Prompt::default(), names);
        assert_eq!(report.prompt, "");
        assert_eq!(report.chars, 0);
        assert_eq!(report.tokens_estimate, 0);
        assert!(report.parts.is_empty());
        assert_eq!(report.tool_schemas.chars, 0);
        assert_eq!(report.tool_schemas.tokens_estimate, 0);
        assert!(report.tool_schemas.tools.is_empty());
    }
}
