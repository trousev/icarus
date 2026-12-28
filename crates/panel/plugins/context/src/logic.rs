//! The context page's data shapes and pure logic: report parsing, exact sums, percents,
//! localized number grouping, chat search and flat drill-down row order.
//!
//! Nothing here touches the DOM or the catalog, so every helper is tested natively.

use std::collections::HashSet;

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub chat: Option<ChatRef>,
    pub chats: Vec<ChatSummary>,
    pub hash: String,
    pub prompt: String,
    pub chars: usize,
    pub tokens_estimate: usize,
    pub parts: Vec<Part>,
    pub tool_schemas: ToolSchemas,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChatRef {
    pub id: String,
    pub title: Option<String>,
    pub owner_id: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ChatSummary {
    pub id: String,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub key: String,
    pub chars: usize,
    pub tokens_estimate: usize,
    pub sources: Vec<Source>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub chars: usize,
    pub tokens_estimate: usize,
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Block {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub text: String,
    pub chars: usize,
    pub tokens_estimate: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolSchemas {
    pub chars: usize,
    pub tokens_estimate: usize,
    pub tools: Vec<ToolSchema>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolSchema {
    pub name: String,
    pub source: String,
    pub schema: String,
    pub chars: usize,
    pub tokens_estimate: usize,
}

/// Group thousands the way the interface language writes numbers: a non-breaking space in
/// Russian, a comma in English. Matches the panel's `format_bytes` grouping.
pub fn format_count(value: usize, language: &str) -> String {
    let digits = value.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(if language == "ru" { '\u{a0}' } else { ',' });
        }
        grouped.push(ch);
    }
    grouped
}

/// Exact percentage by character count: one decimal, `<0.1%` for a tiny non-zero share,
/// `—` when the total is zero.
pub fn format_percent(chars: usize, total: usize) -> String {
    if total == 0 {
        return "—".to_owned();
    }
    if chars == 0 {
        return "0.0%".to_owned();
    }
    let chars = chars as u128;
    let total = total as u128;
    if chars * 1000 < total {
        return "<0.1%".to_owned();
    }
    let tenths = (chars * 1000 + total / 2) / total;
    format!("{}.{}%", tenths / 10, tenths % 10)
}

/// The parts that contribute pixels to the composition bar, in report order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BarSegment {
    pub part: usize,
    pub key: String,
    pub chars: usize,
}

pub fn bar_segments(report: &Report) -> Vec<BarSegment> {
    report
        .parts
        .iter()
        .enumerate()
        .filter(|(_, part)| part.chars > 0)
        .map(|(part, item)| BarSegment {
            part,
            key: item.key.clone(),
            chars: item.chars,
        })
        .collect()
}

/// One option in the chat selector. `None` is the pinned default prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatOption {
    pub chat_id: Option<String>,
    pub label: String,
    pub pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatOptions {
    pub options: Vec<ChatOption>,
    pub no_results: bool,
}

/// The pinned default prompt followed by chats whose title matches the query, case-insensitively.
pub fn chat_options(
    chats: &[ChatSummary],
    query: &str,
    default_label: &str,
    untitled_label: &str,
) -> ChatOptions {
    let needle = query.trim().to_lowercase();
    let matching: Vec<ChatOption> = chats
        .iter()
        .filter_map(|chat| {
            let label = display_title(chat.title.as_deref(), untitled_label);
            if !needle.is_empty() && !label.to_lowercase().contains(&needle) {
                return None;
            }
            Some(ChatOption {
                chat_id: Some(chat.id.clone()),
                label,
                pinned: false,
            })
        })
        .collect();
    let no_results = !needle.is_empty() && matching.is_empty();
    let mut options = Vec::with_capacity(matching.len() + 1);
    options.push(ChatOption {
        chat_id: None,
        label: default_label.to_owned(),
        pinned: true,
    });
    options.extend(matching);
    ChatOptions {
        options,
        no_results,
    }
}

/// A chat title with the localized fallback for a missing or blank title.
pub fn display_title(title: Option<&str>, untitled_label: &str) -> String {
    match title.map(str::trim) {
        Some(title) if !title.is_empty() => title.to_owned(),
        _ => untitled_label.to_owned(),
    }
}

/// A stable key for a source inside a part; the same plugin can appear in several parts.
pub fn source_key(part: &str, source: &str) -> String {
    format!("{part}:{source}")
}

/// A flat row of the prompt drill-down table. Only the expanded hierarchy is present, and at
/// most one detail row follows the selected block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlatRow {
    Part {
        part: usize,
    },
    Source {
        part: usize,
        source: usize,
    },
    Block {
        part: usize,
        source: usize,
        block: usize,
    },
    Detail {
        part: usize,
        source: usize,
        block: usize,
    },
}

pub fn flatten_rows(
    report: &Report,
    expanded_parts: &HashSet<String>,
    expanded_sources: &HashSet<String>,
    selected_block: Option<&str>,
) -> Vec<FlatRow> {
    let mut rows = Vec::new();
    for (part_index, part) in report.parts.iter().enumerate() {
        rows.push(FlatRow::Part { part: part_index });
        if !expanded_parts.contains(&part.key) {
            continue;
        }
        for (source_index, source) in part.sources.iter().enumerate() {
            rows.push(FlatRow::Source {
                part: part_index,
                source: source_index,
            });
            if !expanded_sources.contains(&source_key(&part.key, &source.id)) {
                continue;
            }
            for (block_index, block) in source.blocks.iter().enumerate() {
                rows.push(FlatRow::Block {
                    part: part_index,
                    source: source_index,
                    block: block_index,
                });
                if selected_block == Some(block.id.as_str()) {
                    rows.push(FlatRow::Detail {
                        part: part_index,
                        source: source_index,
                        block: block_index,
                    });
                }
            }
        }
    }
    rows
}

/// Pretty JSON for display only; measured chars stay the compact schema from the report.
pub fn pretty_schema(schema: &str) -> String {
    serde_json::from_str::<serde_json::Value>(schema)
        .ok()
        .and_then(|value| serde_json::to_string_pretty(&value).ok())
        .unwrap_or_else(|| schema.to_owned())
}

#[cfg(test)]
fn tokens_for(chars: usize) -> usize {
    chars.div_ceil(4)
}

/// Guard the report's exact partition: prompt text, parts, sources, blocks and schemas must sum
/// to their parents, every token estimate is `ceil(chars / 4)`, and a source appears once per
/// part.
#[cfg(test)]
pub fn validate_report(report: &Report) -> Result<(), String> {
    if report.chars != report.prompt.chars().count() {
        return Err(format!(
            "prompt chars: report says {}, text has {}",
            report.chars,
            report.prompt.chars().count()
        ));
    }
    if report.tokens_estimate != tokens_for(report.chars) {
        return Err(format!(
            "prompt tokens: expected {}, got {}",
            tokens_for(report.chars),
            report.tokens_estimate
        ));
    }
    let part_total: usize = report.parts.iter().map(|part| part.chars).sum();
    if part_total != report.chars {
        return Err(format!(
            "parts sum {part_total} does not match prompt chars {}",
            report.chars
        ));
    }
    for part in &report.parts {
        if part.tokens_estimate != tokens_for(part.chars) {
            return Err(format!(
                "part `{}` tokens: expected {}, got {}",
                part.key,
                tokens_for(part.chars),
                part.tokens_estimate
            ));
        }
        let source_total: usize = part.sources.iter().map(|source| source.chars).sum();
        if source_total != part.chars {
            return Err(format!(
                "part `{}`: sources sum {source_total} does not match {}",
                part.key, part.chars
            ));
        }
        let mut seen = HashSet::new();
        for source in &part.sources {
            if !seen.insert(source.id.as_str()) {
                return Err(format!(
                    "part `{}`: duplicate source `{}`",
                    part.key, source.id
                ));
            }
            if source.tokens_estimate != tokens_for(source.chars) {
                return Err(format!(
                    "source `{}`: tokens expected {}, got {}",
                    source.id,
                    tokens_for(source.chars),
                    source.tokens_estimate
                ));
            }
            let block_total: usize = source.blocks.iter().map(|block| block.chars).sum();
            if block_total != source.chars {
                return Err(format!(
                    "source `{}`: blocks sum {block_total} does not match {}",
                    source.id, source.chars
                ));
            }
            for block in &source.blocks {
                if block.chars != block.text.chars().count() {
                    return Err(format!(
                        "block `{}`: chars {} do not match text {}",
                        block.id,
                        block.chars,
                        block.text.chars().count()
                    ));
                }
                if block.tokens_estimate != tokens_for(block.chars) {
                    return Err(format!(
                        "block `{}`: tokens expected {}, got {}",
                        block.id,
                        tokens_for(block.chars),
                        block.tokens_estimate
                    ));
                }
            }
        }
    }
    let schema_total: usize = report
        .tool_schemas
        .tools
        .iter()
        .map(|tool| tool.chars)
        .sum();
    if schema_total != report.tool_schemas.chars {
        return Err(format!(
            "tool schemas sum {schema_total} does not match {}",
            report.tool_schemas.chars
        ));
    }
    if report.tool_schemas.tokens_estimate != tokens_for(report.tool_schemas.chars) {
        return Err(format!(
            "tool schema tokens expected {}, got {}",
            tokens_for(report.tool_schemas.chars),
            report.tool_schemas.tokens_estimate
        ));
    }
    for tool in &report.tool_schemas.tools {
        if tool.chars != tool.schema.chars().count() {
            return Err(format!(
                "schema `{}`: chars {} do not match compact JSON {}",
                tool.name,
                tool.chars,
                tool.schema.chars().count()
            ));
        }
        if tool.tokens_estimate != tokens_for(tool.chars) {
            return Err(format!(
                "schema `{}`: tokens expected {}, got {}",
                tool.name,
                tokens_for(tool.chars),
                tool.tokens_estimate
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r####"{
      "chat": { "id": "c1", "title": "Design chat", "ownerId": "u1" },
      "chats": [
        { "id": "c1", "title": "Design chat" },
        { "id": "c2", "title": null }
      ],
      "hash": "0123456789abcdef",
      "prompt": "## Soul\nBe calm.\n\n## Context\nA fact.\n## Tools\n- `memory_search` — Find\n## Rules\nAnswer briefly.",
      "chars": 95,
      "tokensEstimate": 24,
      "parts": [
        {
          "key": "soul",
          "chars": 18,
          "tokensEstimate": 5,
          "sources": [
            {
              "id": "personas",
              "name": "Personalities",
              "kind": "plugin",
              "chars": 18,
              "tokensEstimate": 5,
              "blocks": [
                { "id": "soul:personas:0", "kind": "section", "title": "Soul", "text": "## Soul\nBe calm.\n\n", "chars": 18, "tokensEstimate": 5 }
              ]
            }
          ]
        },
        {
          "key": "context",
          "chars": 19,
          "tokensEstimate": 5,
          "sources": [
            {
              "id": "memory",
              "name": "Memory",
              "kind": "plugin",
              "chars": 19,
              "tokensEstimate": 5,
              "blocks": [
                { "id": "context:memory:0", "kind": "section", "title": "Context", "text": "## Context\nA fact.\n", "chars": 19, "tokensEstimate": 5 }
              ]
            }
          ]
        },
        {
          "key": "tools",
          "chars": 34,
          "tokensEstimate": 9,
          "sources": [
            {
              "id": "memory",
              "name": "Memory",
              "kind": "plugin",
              "chars": 34,
              "tokensEstimate": 9,
              "blocks": [
                { "id": "tools:memory:0", "kind": "tool", "title": "memory_search", "text": "## Tools\n- `memory_search` — Find\n", "chars": 34, "tokensEstimate": 9 }
              ]
            }
          ]
        },
        {
          "key": "rules",
          "chars": 24,
          "tokensEstimate": 6,
          "sources": [
            {
              "id": "engine",
              "name": "System",
              "kind": "engine",
              "chars": 24,
              "tokensEstimate": 6,
              "blocks": [
                { "id": "rules:engine:0", "kind": "section", "title": "Language", "text": "## Rules\nAnswer briefly.", "chars": 24, "tokensEstimate": 6 }
              ]
            }
          ]
        }
      ],
      "toolSchemas": {
        "chars": 58,
        "tokensEstimate": 15,
        "tools": [
          { "name": "memory_search", "source": "memory", "schema": "{\"type\":\"object\",\"properties\":{\"query\":{\"type\":\"string\"}}}", "chars": 58, "tokensEstimate": 15 }
        ]
      }
    }"####;

    fn report() -> Report {
        serde_json::from_str(FIXTURE).expect("fixture is a report")
    }

    #[test]
    fn fixture_deserializes_and_keeps_null_titles() {
        let report = report();
        assert_eq!(
            report.chat.as_ref().unwrap().title.as_deref(),
            Some("Design chat")
        );
        assert_eq!(report.chats.len(), 2);
        assert_eq!(report.chats[1].title, None);
        assert_eq!(report.hash, "0123456789abcdef");
        assert_eq!(report.parts.len(), 4);
        assert_eq!(report.parts[0].sources[0].name, "Personalities");
        assert_eq!(report.tool_schemas.tools[0].name, "memory_search");
        assert!(validate_report(&report).is_ok());

        let empty: Report = serde_json::from_str(
            r#"{"chat":null,"chats":[],"hash":"","prompt":"","chars":0,"tokensEstimate":0,"parts":[],"toolSchemas":{"chars":0,"tokensEstimate":0,"tools":[]}}"#,
        )
        .expect("empty report is valid");
        assert!(empty.chat.is_none());
        assert!(empty.chats.is_empty());
        assert!(validate_report(&empty).is_ok());
    }

    #[test]
    fn percents_and_grouped_numbers_work() {
        assert_eq!(format_percent(1, 2), "50.0%");
        assert_eq!(format_percent(1, 3), "33.3%");
        assert_eq!(format_percent(0, 100), "0.0%");
        assert_eq!(format_percent(1, 10_000), "<0.1%");
        assert_eq!(format_percent(1, 1_000), "0.1%");
        assert_eq!(format_percent(0, 0), "—");
        assert_eq!(format_percent(5, 0), "—");

        assert_eq!(format_count(0, "en"), "0");
        assert_eq!(format_count(12480, "en"), "12,480");
        assert_eq!(format_count(12480, "ru"), "12\u{a0}480");
        assert_eq!(format_count(1234, "ru"), "1\u{a0}234");
    }

    #[test]
    fn zero_total_has_empty_bar_and_dash_percent() {
        let report = Report {
            chat: None,
            chats: Vec::new(),
            hash: String::new(),
            prompt: String::new(),
            chars: 0,
            tokens_estimate: 0,
            parts: Vec::new(),
            tool_schemas: ToolSchemas {
                chars: 0,
                tokens_estimate: 0,
                tools: Vec::new(),
            },
        };
        assert!(bar_segments(&report).is_empty());
        assert!(flatten_rows(&report, &HashSet::new(), &HashSet::new(), None).is_empty());
        assert_eq!(format_percent(0, report.chars), "—");
        assert_eq!(report.tokens_estimate, 0);
    }

    #[test]
    fn hierarchy_flattens_in_order_with_one_selected_detail() {
        let report = report();
        let parts: HashSet<String> = ["soul", "tools"].into_iter().map(str::to_owned).collect();
        let sources: HashSet<String> = [
            source_key("soul", "personas"),
            source_key("tools", "memory"),
        ]
        .into_iter()
        .collect();

        let rows = flatten_rows(&report, &parts, &sources, None);
        assert_eq!(
            rows,
            vec![
                FlatRow::Part { part: 0 },
                FlatRow::Source { part: 0, source: 0 },
                FlatRow::Block {
                    part: 0,
                    source: 0,
                    block: 0
                },
                FlatRow::Part { part: 1 },
                FlatRow::Part { part: 2 },
                FlatRow::Source { part: 2, source: 0 },
                FlatRow::Block {
                    part: 2,
                    source: 0,
                    block: 0
                },
                FlatRow::Part { part: 3 },
            ]
        );

        let selected = flatten_rows(&report, &parts, &sources, Some("soul:personas:0"));
        assert!(selected.contains(&FlatRow::Detail {
            part: 0,
            source: 0,
            block: 0
        }));
        assert_eq!(
            selected
                .iter()
                .filter(|row| matches!(row, FlatRow::Detail { .. }))
                .count(),
            1
        );

        // Selecting another block moves the single detail row there.
        let moved = flatten_rows(&report, &parts, &sources, Some("tools:memory:0"));
        assert!(!moved.contains(&FlatRow::Detail {
            part: 0,
            source: 0,
            block: 0
        }));
        assert!(moved.contains(&FlatRow::Detail {
            part: 2,
            source: 0,
            block: 0
        }));

        // Expansion persists when selection resets: blocks stay, the detail row disappears.
        let reset = flatten_rows(&report, &parts, &sources, None);
        assert!(reset.contains(&FlatRow::Block {
            part: 0,
            source: 0,
            block: 0
        }));
        assert!(!reset
            .iter()
            .any(|row| matches!(row, FlatRow::Detail { .. })));
    }

    #[test]
    fn composition_bar_skips_empty_parts_and_preserves_order() {
        let report = report();
        let segments = bar_segments(&report);
        let keys: Vec<&str> = segments
            .iter()
            .map(|segment| segment.key.as_str())
            .collect();
        assert_eq!(keys, ["soul", "context", "tools", "rules"]);
        assert_eq!(
            segments.iter().map(|segment| segment.chars).sum::<usize>(),
            report.chars
        );

        let mut with_zero = report.clone();
        with_zero.parts[1].chars = 0;
        let segments = bar_segments(&with_zero);
        assert_eq!(segments.len(), 3);
        assert!(!segments.iter().any(|segment| segment.key == "context"));
    }

    #[test]
    fn chat_search_pins_default_and_reports_no_results() {
        let report = report();
        let all = chat_options(&report.chats, "", "Default prompt", "Untitled chat");
        assert!(!all.no_results);
        assert_eq!(all.options.len(), 3);
        assert_eq!(all.options[0].chat_id, None);
        assert!(all.options[0].pinned);
        assert_eq!(all.options[0].label, "Default prompt");
        assert_eq!(all.options[1].label, "Design chat");
        assert_eq!(all.options[2].label, "Untitled chat");

        let found = chat_options(&report.chats, "design", "Default prompt", "Untitled chat");
        assert!(!found.no_results);
        assert_eq!(found.options.len(), 2);
        assert_eq!(found.options[0].chat_id, None);
        assert_eq!(found.options[1].chat_id.as_deref(), Some("c1"));

        let missing = chat_options(&report.chats, "absent", "Default prompt", "Untitled chat");
        assert!(missing.no_results);
        assert_eq!(missing.options.len(), 1);
        assert_eq!(missing.options[0].chat_id, None);
        assert!(missing.options[0].pinned);
    }

    #[test]
    fn schema_display_is_pretty_but_measurement_stays_compact() {
        let report = report();
        let tool = &report.tool_schemas.tools[0];
        let pretty = pretty_schema(&tool.schema);
        assert!(pretty.contains('\n'));
        assert_ne!(pretty, tool.schema);
        let compact_value: serde_json::Value = serde_json::from_str(&tool.schema).unwrap();
        let pretty_value: serde_json::Value = serde_json::from_str(&pretty).unwrap();
        assert_eq!(compact_value, pretty_value);
        assert_eq!(tool.chars, tool.schema.chars().count());
        assert_eq!(report.tool_schemas.chars, tool.chars);
        assert_ne!(report.tool_schemas.chars, pretty.chars().count());
        assert!(validate_report(&report).is_ok());
    }

    #[test]
    fn exact_sum_guard_rejects_mismatches() {
        let mut wrong_total = report();
        wrong_total.chars += 1;
        assert!(validate_report(&wrong_total).is_err());

        let mut wrong_block = report();
        wrong_block.parts[0].sources[0].blocks[0].text.push('!');
        assert!(validate_report(&wrong_block).is_err());

        let mut wrong_source = report();
        wrong_source.parts[1].sources[0].chars += 1;
        assert!(validate_report(&wrong_source).is_err());

        let mut wrong_tokens = report();
        wrong_tokens.parts[0].tokens_estimate += 1;
        assert!(validate_report(&wrong_tokens).is_err());

        let mut wrong_schema = report();
        wrong_schema.tool_schemas.chars += 1;
        assert!(validate_report(&wrong_schema).is_err());

        let mut duplicate = report();
        let copy = duplicate.parts[0].sources[0].clone();
        duplicate.parts[0].sources.push(copy);
        assert!(validate_report(&duplicate).is_err());
    }
}
