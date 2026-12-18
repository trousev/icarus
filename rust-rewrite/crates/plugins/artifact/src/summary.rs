//! The one-shot change note for an artifact version: title and description from a diff.
//!
//! The cheap model receives a unified diff between the previous and the next published document,
//! with a strict JSON Schema when the provider supports structured output. A provider that does
//! not speak `response_format` gets a prompt-only retry, and an invalid answer gets one corrected
//! retry; when the model is unavailable a short deterministic note keeps the history usable.

use std::collections::BTreeSet;

use icarus_plugin_api::{Call, JsonSchema, ModelRequest, Role, schema_of};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What one version remembers about the document it snapshotted.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub title: String,
    pub html: String,
    pub files: Value,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            title: String::new(),
            html: String::new(),
            files: Value::Object(Default::default()),
        }
    }
}

/// The JSON shape every change note has.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
pub struct ChangeSummary {
    /// A short title of the change in two to five words, in the artifact's language.
    pub title: String,
    /// One sentence saying what changed, in the artifact's language.
    pub description: String,
}

const ATTEMPTS: usize = 3;
const DIFF_LIMIT: usize = 12_000;
const TITLE_LIMIT: usize = 80;
const DESCRIPTION_LIMIT: usize = 240;

fn system_prompt(language: &str) -> String {
    let language = match language {
        "ru" => "Russian",
        _ => "English",
    };
    format!(
        "You label one change to an HTML artifact for its version history. You receive a diff \
         between the previous published version and the new one. Write in the language of the \
         artifact's text; when the diff has no prose, write in {language}. \
         Return only a JSON object with exactly two fields: \
         \"title\" is 2 to 5 words naming the change, no quotes and no trailing punctuation, at \
         most {TITLE_LIMIT} characters; \
         \"description\" is one sentence saying what changed, no quotes, at most \
         {DESCRIPTION_LIMIT} characters. \
         Describe only what the diff actually shows: name the section, text or file that changed \
         and its new state. Do not repeat the user's request, do not mention HTML tags, line \
         numbers or the diff itself, and do not invent changes that are not in the diff. For an \
         initial version, describe what the new artifact contains."
    )
}

/// Ask the cheap model for a change note. Never fails: a missing or broken model falls back to a
/// plain note so the document update itself is never lost.
pub async fn summarize_change(
    call: &Call,
    previous: Option<&Snapshot>,
    next: &Snapshot,
) -> ChangeSummary {
    let initial = previous.is_none();
    let Ok(model) = call.model() else {
        return fallback_summary(initial);
    };
    let language = call
        .user
        .as_ref()
        .map(|user| user.language.as_str())
        .unwrap_or("en");
    let system = system_prompt(language);
    let base_prompt = format!(
        "Diff of the artifact change:\n\n{}",
        diff_snapshots(previous, next)
    );
    let schema = schema_of::<ChangeSummary>();
    let mut prompt = base_prompt.clone();
    let mut with_schema = true;

    for _ in 0..ATTEMPTS {
        let mut request = ModelRequest::new(prompt.clone())
            .system(system.clone())
            .max_tokens(220);
        if with_schema {
            request = request.schema(schema.clone());
        }
        match model.complete(Role::Cheap, request).await {
            Ok(answer) => match parse_summary(&answer) {
                Some(summary) => return summary,
                None => {
                    prompt = format!(
                        "{base_prompt}\n\nYour previous answer was not a JSON object with \
                         non-empty \"title\" and \"description\":\n{answer}\n\nReturn only the \
                         JSON object."
                    );
                }
            },
            Err(error) => {
                if with_schema && schema_unsupported(&error) {
                    with_schema = false;
                    continue;
                }
                break;
            }
        }
    }
    fallback_summary(initial)
}

fn schema_unsupported(error: &anyhow::Error) -> bool {
    let text = error.to_string().to_lowercase();
    text.contains("400")
        || [
            "response_format",
            "json_schema",
            "json schema",
            "structured",
            "schema",
        ]
        .iter()
        .any(|needle| text.contains(needle))
}

fn fallback_summary(initial: bool) -> ChangeSummary {
    if initial {
        ChangeSummary {
            title: "Initial version".to_owned(),
            description: "The artifact was created.".to_owned(),
        }
    } else {
        ChangeSummary {
            title: "Artifact updated".to_owned(),
            description: "The artifact content was updated.".to_owned(),
        }
    }
}

fn parse_summary(raw: &str) -> Option<ChangeSummary> {
    let trimmed = raw.trim();
    let parsed = serde_json::from_str::<ChangeSummary>(trimmed)
        .ok()
        .or_else(|| {
            let start = trimmed.find('{')?;
            let end = trimmed.rfind('}')?;
            (end > start)
                .then(|| serde_json::from_str::<ChangeSummary>(&trimmed[start..=end]).ok())
                .flatten()
        })?;
    let title = clean_title(&parsed.title);
    let description = clean_description(&parsed.description);
    if title.is_empty() || description.is_empty() {
        return None;
    }
    Some(ChangeSummary {
        title: truncate_chars(&title, TITLE_LIMIT),
        description: truncate_chars(&description, DESCRIPTION_LIMIT),
    })
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clean_title(text: &str) -> String {
    let collapsed = collapse(text);
    let trimmed = collapsed
        .trim_matches(|c: char| c == '"' || c == '\'' || c == '`' || c == '«' || c == '»')
        .trim_end_matches(|c: char| c == '.' || c == '!' || c == '?' || c.is_whitespace());
    trimmed.to_owned()
}

fn clean_description(text: &str) -> String {
    let collapsed = collapse(text);
    collapsed
        .trim_matches(|c: char| c == '"' || c == '`' || c == '«' || c == '»')
        .to_owned()
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(limit - 1).collect();
    if let Some(space) = cut.rfind(' ') {
        cut.truncate(space);
    }
    format!("{}…", cut.trim_end())
}

fn diff_snapshots(previous: Option<&Snapshot>, next: &Snapshot) -> String {
    let empty = Snapshot::default();
    let old = previous.unwrap_or(&empty);
    let mut parts = Vec::new();
    if old.title != next.title {
        if previous.is_none() || old.title.is_empty() {
            parts.push(format!("--- title\n+++ title\n+{}", next.title));
        } else {
            parts.push(format!(
                "--- title\n+++ title\n-{}\n+{}",
                old.title, next.title
            ));
        }
    }
    if old.html != next.html {
        parts.push(format!(
            "--- a/index.html\n+++ b/index.html\n{}",
            line_diff(&old.html, &next.html)
        ));
    }
    let old_files = old.files.as_object().cloned().unwrap_or_default();
    let new_files = next.files.as_object().cloned().unwrap_or_default();
    let names: BTreeSet<&String> = old_files.keys().chain(new_files.keys()).collect();
    for name in names {
        let before = old_files.get(name).and_then(Value::as_str).unwrap_or("");
        let after = new_files.get(name).and_then(Value::as_str).unwrap_or("");
        if before == after {
            continue;
        }
        if new_files.contains_key(name) {
            parts.push(format!(
                "--- a/{name}\n+++ b/{name}\n{}",
                line_diff(before, after)
            ));
        } else {
            let removed = before
                .lines()
                .map(|line| format!("-{line}"))
                .collect::<Vec<_>>()
                .join("\n");
            parts.push(format!("--- a/{name}\n+++ /dev/null\n{removed}"));
        }
    }
    truncate_chars(&parts.join("\n"), DIFF_LIMIT)
}

fn line_diff(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    const MAX_CELLS: usize = 250_000;
    if a.len().saturating_mul(b.len()) > MAX_CELLS {
        let mut out = String::new();
        for line in &a {
            out.push('-');
            out.push_str(line);
            out.push('\n');
        }
        for line in &b {
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
        return out;
    }
    let mut table = vec![vec![0u32; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            table[i][j] = if a[i] == b[j] {
                table[i + 1][j + 1] + 1
            } else {
                table[i + 1][j].max(table[i][j + 1])
            };
        }
    }
    let mut ops: Vec<(char, &str)> = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            ops.push((' ', a[i]));
            i += 1;
            j += 1;
        } else if table[i + 1][j] >= table[i][j + 1] {
            ops.push(('-', a[i]));
            i += 1;
        } else {
            ops.push(('+', b[j]));
            j += 1;
        }
    }
    while i < a.len() {
        ops.push(('-', a[i]));
        i += 1;
    }
    while j < b.len() {
        ops.push(('+', b[j]));
        j += 1;
    }
    let mut keep = vec![false; ops.len()];
    for (index, (tag, _)) in ops.iter().enumerate() {
        if *tag != ' ' {
            let from = index.saturating_sub(1);
            let to = (index + 1).min(ops.len().saturating_sub(1));
            for slot in keep.iter_mut().take(to + 1).skip(from) {
                *slot = true;
            }
        }
    }
    let mut out = String::new();
    let mut last: Option<usize> = None;
    for (index, (tag, line)) in ops.iter().enumerate() {
        if !keep[index] {
            continue;
        }
        if let Some(previous) = last
            && index > previous + 1
        {
            out.push_str("...\n");
        }
        out.push(*tag);
        out.push_str(line);
        out.push('\n');
        last = Some(index);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(title: &str, html: &str) -> Snapshot {
        Snapshot {
            title: title.to_owned(),
            html: html.to_owned(),
            files: serde_json::json!({}),
        }
    }

    #[test]
    fn a_summary_comes_back_from_plain_or_fenced_json() {
        let plain = parse_summary(
            "{\"title\":\"Q3 heading\",\"description\":\"The heading became Q3 review.\"}",
        )
        .unwrap();
        assert_eq!(plain.title, "Q3 heading");
        assert_eq!(plain.description, "The heading became Q3 review.");
        let fenced = parse_summary(
            "```json\n{\"title\": \"  Q3 heading. \", \"description\": \"  The heading\\nbecame Q3 review. \"}\n```",
        )
        .unwrap();
        assert_eq!(fenced.title, "Q3 heading");
        assert_eq!(fenced.description, "The heading became Q3 review.");
        assert!(parse_summary("{\"title\":\"\",\"description\":\"x\"}").is_none());
        assert!(parse_summary("not json").is_none());
    }

    #[test]
    fn the_diff_names_the_changed_file_and_lines() {
        let before = snapshot("Report", "<h1>Report</h1>\n<p>Revenue grew.</p>");
        let after = snapshot("Report", "<h1>Q3 review</h1>\n<p>Revenue grew.</p>");
        let diff = diff_snapshots(Some(&before), &after);
        assert!(diff.contains("--- a/index.html"), "{diff}");
        assert!(diff.contains("-<h1>Report</h1>"), "{diff}");
        assert!(diff.contains("+<h1>Q3 review</h1>"), "{diff}");
        assert!(diff.contains(" <p>Revenue grew.</p>"), "{diff}");
        assert!(!diff.contains("--- title"), "{diff}");
    }

    #[test]
    fn an_added_file_is_in_the_diff_and_a_removed_one_is_marked() {
        let before = Snapshot::default();
        let after = snapshot("Report", "<h1>Report</h1>");
        assert!(diff_snapshots(Some(&before), &after).contains("+<h1>Report</h1>"));
        let mut with_file = after.clone();
        with_file.files = serde_json::json!({"style.css": "body { color: red; }"});
        let added = diff_snapshots(Some(&after), &with_file);
        assert!(added.contains("--- a/style.css"), "{added}");
        assert!(added.contains("+body { color: red; }"), "{added}");
        let removed = diff_snapshots(Some(&with_file), &after);
        assert!(removed.contains("--- a/style.css"), "{removed}");
        assert!(removed.contains("+ /dev/null"), "{removed}");
        assert!(removed.contains("-body { color: red; }"), "{removed}");
    }

    #[test]
    fn a_huge_diff_is_truncated() {
        let before = snapshot("Report", "");
        let after = snapshot("Report", &"<p>line</p>\n".repeat(4000));
        assert!(diff_snapshots(Some(&before), &after).chars().count() <= DIFF_LIMIT);
    }
}
