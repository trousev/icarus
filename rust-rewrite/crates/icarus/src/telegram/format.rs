//! Markdown between Telegram and the model: incoming entities become Markdown, outgoing
//! Markdown becomes the small HTML subset the Bot API understands. Parsing is total: an
//! unfinished marker (the model is still streaming) is ordinary text, never an error.

use super::api::MessageEntity;

pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn html_to_plain(html: &str) -> String {
    let mut plain = html.to_owned();
    loop {
        let next = strip_tags(&plain);
        if next == plain {
            break;
        }
        plain = next;
    }
    plain
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

fn strip_tags(text: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for ch in text.chars() {
        match ch {
            '<' => inside = true,
            '>' => inside = false,
            _ if !inside => out.push(ch),
            _ => {}
        }
    }
    out
}

/// Convert Telegram's UTF-16 entity offsets into Markdown. Entities can overlap: we insert
/// closing markers at the end and opening markers at the start, keeping the order stable.
pub fn entities_to_markdown(text: &str, entities: &[MessageEntity]) -> String {
    if entities.is_empty() {
        return text.to_owned();
    }
    let utf16: Vec<u16> = text.encode_utf16().collect();
    // Map UTF-16 offset -> byte offset.
    let mut unit_to_byte = vec![0usize; utf16.len() + 1];
    let mut byte_index = 0usize;
    let mut unit_index = 0usize;
    for ch in text.chars() {
        for _ in 0..ch.len_utf16() {
            unit_to_byte[unit_index] = byte_index;
            unit_index += 1;
        }
        byte_index += ch.len_utf8();
    }
    unit_to_byte[utf16.len()] = text.len();

    let mut events: Vec<(usize, i32, String)> = Vec::new();
    for entity in entities {
        let start = entity.offset.min(utf16.len());
        let end = (entity.offset + entity.length).min(utf16.len());
        if end <= start {
            continue;
        }
        let a = unit_to_byte[start];
        let b = unit_to_byte[end];
        let slice = &text[a..b];
        let (open, close) = match entity.kind.as_str() {
            "bold" => ("**".to_owned(), "**".to_owned()),
            "italic" => ("_".to_owned(), "_".to_owned()),
            "underline" => ("__".to_owned(), "__".to_owned()),
            "strikethrough" => ("~~".to_owned(), "~~".to_owned()),
            "spoiler" => ("||".to_owned(), "||".to_owned()),
            "code" | "custom_emoji" => ("`".to_owned(), "`".to_owned()),
            "pre" => (
                format!("```{}\n", entity.language.clone().unwrap_or_default()),
                "```".to_owned(),
            ),
            "blockquote" | "expandable_blockquote" => ("\n> ".to_owned(), "\n".to_owned()),
            "text_link" => {
                let url = entity.url.clone().unwrap_or_default();
                ("[".to_owned(), format!("]({url})"))
            }
            "text_mention" => ("@".to_owned(), String::new()),
            _ => continue,
        };
        events.push((a, 1, open));
        events.push((b, -1, close));
        let _ = slice;
    }
    events.sort_by(|left, right| left.0.cmp(&right.0).then(right.1.cmp(&left.1)));
    let mut out = String::with_capacity(text.len() + events.len() * 4);
    let mut at = 0usize;
    for (position, _, marker) in events {
        if position > at {
            out.push_str(&text[at..position]);
            at = position;
        }
        out.push_str(&marker);
    }
    if at < text.len() {
        out.push_str(&text[at..]);
    }
    out
}

/// Markdown -> Telegram HTML.
pub fn render_html(markdown: &str) -> String {
    let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < lines.len() {
        let line = lines[index];
        if let Some((marker, language)) = fence_open(line) {
            let (html, next) = take_code(&lines, index, marker, language);
            out.push(html);
            index = next;
            continue;
        }
        if is_table(&lines, index) {
            let (html, next) = take_table(&lines, index);
            out.push(html);
            index = next;
            continue;
        }
        if let Some(heading) = heading(line) {
            out.push(format!("<b>{}</b>", inline(heading)));
            index += 1;
            continue;
        }
        if is_divider(line) {
            out.push("──────────".to_owned());
            index += 1;
            continue;
        }
        if is_quote(line) {
            let (html, next) = take_quote(&lines, index);
            out.push(html);
            index = next;
            continue;
        }
        if list_item(line).is_some() {
            let (html, next) = take_list(&lines, index);
            out.push(html);
            index = next;
            continue;
        }
        if line.trim().is_empty() {
            out.push(String::new());
        } else {
            out.push(inline(line));
        }
        index += 1;
    }
    out.join("\n")
}

fn fence_open(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.chars().take_while(|c| *c == ' ').count() > 3 {
        return None;
    }
    for marker in ["```", "~~~"] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            let marker = if marker == "```" { "```" } else { "~~~" };
            return Some((marker, rest.trim()));
        }
    }
    None
}

fn take_code(lines: &[&str], start: usize, marker: &str, language: &str) -> (String, usize) {
    let mut body = Vec::new();
    let mut index = start + 1;
    while index < lines.len() {
        let line = lines[index];
        if let Some((close, tail)) = fence_open(line)
            && close == marker
            && tail.is_empty()
        {
            index += 1;
            break;
        }
        body.push(line);
        index += 1;
    }
    let code = escape_html(&body.join("\n"));
    let name = language.split_whitespace().next().unwrap_or("");
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "+#.-_".contains(ch));
    let html = if valid {
        format!("<pre><code class=\"language-{name}\">{code}</code></pre>")
    } else {
        format!("<pre>{code}</pre>")
    };
    (html, index)
}

fn heading(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches(' ');
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &trimmed[hashes..];
    rest.starts_with(' ').then(|| rest.trim_start())
}

fn is_divider(line: &str) -> bool {
    let trimmed = line.trim();
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3 && compact.chars().all(|c| c == '-' || c == '*' || c == '_')
}

fn is_quote(line: &str) -> bool {
    line.trim_start().starts_with('>')
}

fn take_quote(lines: &[&str], start: usize) -> (String, usize) {
    let mut body = Vec::new();
    let mut index = start;
    while index < lines.len() && is_quote(lines[index]) {
        let rest = lines[index].trim_start().trim_start_matches('>');
        let rest = rest.strip_prefix(' ').unwrap_or(rest);
        body.push(inline(rest));
        index += 1;
    }
    (
        format!("<blockquote>{}</blockquote>", body.join("\n")),
        index,
    )
}

fn list_item(line: &str) -> Option<(usize, String, &str)> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let indent = line.len() - trimmed.len();
    let mut chars = trimmed.chars();
    let first = chars.next()?;
    let marker: String;
    let rest: &str;
    if matches!(first, '-' | '*' | '+') {
        let after = trimmed[1..].strip_prefix(' ')?;
        marker = "•".to_owned();
        rest = after;
    } else if first.is_ascii_digit() {
        let digits = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
        let after_digits = &trimmed[digits..];
        let delimiter = after_digits.chars().next()?;
        if delimiter != '.' && delimiter != ')' {
            return None;
        }
        let after = after_digits[1..].strip_prefix(' ')?;
        marker = format!("{}.", &trimmed[..digits]);
        rest = after;
    } else {
        return None;
    }
    Some((indent, marker, rest))
}

fn take_list(lines: &[&str], start: usize) -> (String, usize) {
    let mut out = Vec::new();
    let mut index = start;
    while index < lines.len() {
        let Some((indent, marker, body)) = list_item(lines[index]) else {
            break;
        };
        let pad = "  ".repeat((indent / 2).min(4));
        let body = if let Some(rest) = body.strip_prefix("[ ] ") {
            format!("☐ {}", inline(rest))
        } else if let Some(rest) = body
            .strip_prefix("[x] ")
            .or_else(|| body.strip_prefix("[X] "))
        {
            format!("☑ {}", inline(rest))
        } else {
            inline(body)
        };
        out.push(format!("{pad}{marker} {body}"));
        index += 1;
    }
    (out.join("\n"), index)
}

fn split_row(line: &str) -> Vec<&str> {
    line.trim()
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect()
}

fn is_table(lines: &[&str], index: usize) -> bool {
    let Some(rule) = lines.get(index + 1) else {
        return false;
    };
    let head = lines[index];
    if !head.contains('|') || !rule.contains('|') {
        return false;
    }
    let cells = split_row(rule);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let cell = cell.trim();
            let cell = cell.trim_start_matches(':').trim_end_matches(':');
            !cell.is_empty() && cell.chars().all(|c| c == '-')
        })
}

fn take_table(lines: &[&str], start: usize) -> (String, usize) {
    let mut rows: Vec<Vec<String>> = vec![
        split_row(lines[start])
            .iter()
            .map(|cell| html_to_plain(&inline(cell)))
            .collect(),
    ];
    let mut index = start + 2;
    while index < lines.len() {
        let line = lines[index];
        if !line.contains('|') || line.trim().is_empty() {
            break;
        }
        rows.push(
            split_row(line)
                .iter()
                .map(|cell| html_to_plain(&inline(cell)))
                .collect(),
        );
        index += 1;
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(1);
    for row in &mut rows {
        row.resize(columns, String::new());
    }
    let mut widths = vec![3usize; columns];
    for row in &rows {
        for (column, cell) in row.iter().enumerate() {
            widths[column] = widths[column].max(cell.chars().count()).min(28);
        }
    }
    let total: usize = widths.iter().sum::<usize>() + 3 * (columns.saturating_sub(1));
    let text = if total <= 72 {
        rows.iter()
            .map(|row| {
                row.iter()
                    .enumerate()
                    .map(|(column, cell)| {
                        let width = widths[column];
                        let mut value: String = cell.chars().take(width).collect();
                        while value.chars().count() < width {
                            value.push(' ');
                        }
                        value
                    })
                    .collect::<Vec<_>>()
                    .join(" │ ")
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        rows.iter()
            .map(|row| row.join(" │ "))
            .collect::<Vec<_>>()
            .join("\n")
    };
    (format!("<pre>{}</pre>", escape_html(&text)), index)
}

fn inline(text: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] == '\\'
            && index + 1 < chars.len()
            && "\\`*_~|[]()#-+.!".contains(chars[index + 1])
        {
            out.push_str(&escape_html(&chars[index + 1].to_string()));
            index += 2;
            continue;
        }
        if chars[index] == '`'
            && let Some(end) = find_char(&chars, index + 1, '`')
        {
            let code: String = chars[index + 1..end].iter().collect();
            out.push_str("<code>");
            out.push_str(&escape_html(&code));
            out.push_str("</code>");
            index = end + 1;
            continue;
        }
        if chars[index] == '[' || (chars[index] == '!' && chars.get(index + 1) == Some(&'[')) {
            let start = if chars[index] == '!' {
                index + 1
            } else {
                index
            };
            if let Some((label, url, end)) = parse_link(&chars, start) {
                if is_safe_url(&url) {
                    out.push_str("<a href=\"");
                    out.push_str(&escape_html(&url.replace('"', "%22")));
                    out.push_str("\">");
                    out.push_str(&inline(&label));
                    out.push_str("</a>");
                } else {
                    out.push_str(&inline(&label));
                }
                index = end;
                continue;
            }
        }
        let mut matched = false;
        for (marker, open, close) in [
            ("**", "<b>", "</b>"),
            ("__", "<b>", "</b>"),
            ("~~", "<s>", "</s>"),
            ("||", "<span class=\"tg-spoiler\">", "</span>"),
            ("*", "<i>", "</i>"),
            ("_", "<i>", "</i>"),
        ] {
            if starts_with(&chars, index, marker)
                && let Some(end) = find_marker(&chars, index + marker.chars().count(), marker)
            {
                let body: String = chars[index + marker.chars().count()..end].iter().collect();
                if !body.is_empty() {
                    out.push_str(open);
                    out.push_str(&inline(&body));
                    out.push_str(close);
                    index = end + marker.chars().count();
                    matched = true;
                    break;
                }
            }
        }
        if matched {
            continue;
        }
        out.push_str(&escape_html(&chars[index].to_string()));
        index += 1;
    }
    out
}

fn is_safe_url(url: &str) -> bool {
    let lower = url.trim().to_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("tg://")
        || lower.starts_with("mailto:")
        || lower.starts_with('/')
}

fn starts_with(chars: &[char], index: usize, marker: &str) -> bool {
    let marker: Vec<char> = marker.chars().collect();
    chars.get(index..index + marker.len()) == Some(marker.as_slice())
}

fn find_char(chars: &[char], from: usize, wanted: char) -> Option<usize> {
    (from..chars.len()).find(|index| chars[*index] == wanted)
}

fn find_marker(chars: &[char], from: usize, marker: &str) -> Option<usize> {
    let marker: Vec<char> = marker.chars().collect();
    if marker.is_empty() || from >= chars.len() {
        return None;
    }
    let mut index = from;
    while index + marker.len() <= chars.len() {
        if chars[index..index + marker.len()] == marker[..] {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn parse_link(chars: &[char], start: usize) -> Option<(String, String, usize)> {
    if chars.get(start) != Some(&'[') {
        return None;
    }
    let mut index = start + 1;
    let mut depth = 0usize;
    let mut label = String::new();
    while index < chars.len() {
        match chars[index] {
            '[' => {
                depth += 1;
                label.push('[');
            }
            ']' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                label.push(']');
            }
            ch => label.push(ch),
        }
        index += 1;
    }
    if chars.get(index) != Some(&']') || chars.get(index + 1) != Some(&'(') {
        return None;
    }
    index += 2;
    let mut url = String::new();
    let mut depth = 0usize;
    while index < chars.len() {
        match chars[index] {
            '(' => {
                depth += 1;
                url.push('(');
            }
            ')' => {
                if depth == 0 {
                    index += 1;
                    return Some((label, url.trim().to_owned(), index));
                }
                depth -= 1;
                url.push(')');
            }
            ch => url.push(ch),
        }
        index += 1;
    }
    None
}

/// Split long text at a paragraph, line or space boundary in the second half of the window.
pub fn split_point(text: &str, limit: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return text.len();
    }
    let window: String = chars[..limit].iter().collect();
    for boundary in ["\n\n", "\n", " "] {
        if let Some(at) = window.rfind(boundary)
            && at > window.len() / 2
        {
            return at + boundary.len();
        }
    }
    chars[..limit].iter().collect::<String>().len()
}

/// Remove local file links from the final text: the files travel as attachments.
pub fn answer_files(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] == '[' || (chars[index] == '!' && chars.get(index + 1) == Some(&'[')) {
            let start = if chars[index] == '!' {
                index + 1
            } else {
                index
            };
            if let Some((label, target, _end)) = parse_link(&chars, start)
                && is_local_target(&target)
                && seen.insert(target.clone())
            {
                out.push((label.trim().to_owned(), target));
            }
            if start != index {
                index = start;
            }
        }
        index += 1;
    }
    out
}

pub fn is_local_target(target: &str) -> bool {
    let target = target.trim();
    [
        "file://",
        "/workspaces/",
        "/workspace/",
        "workspaces/",
        "workspace/",
        "/artifacts/",
        "artifacts/",
        "/sessions/uploads/",
        "sessions/uploads/",
    ]
    .iter()
    .any(|prefix| target.starts_with(prefix))
}

pub fn strip_local_refs(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] == '[' || (chars[index] == '!' && chars.get(index + 1) == Some(&'[')) {
            let start = if chars[index] == '!' {
                index + 1
            } else {
                index
            };
            if let Some((label, target, end)) = parse_link(&chars, start)
                && is_local_target(&target)
            {
                if start == index {
                    // A link inside a phrase keeps its label.
                    out.push_str(label.trim());
                }
                index = end;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out.replace(" \t\n", "\n")
        .split('\n')
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_becomes_telegram_html() {
        assert_eq!(
            render_html("**bold** and `code`"),
            "<b>bold</b> and <code>code</code>"
        );
        assert_eq!(render_html("# Title"), "<b>Title</b>");
        assert_eq!(
            render_html("```rust\nlet x = 1 < 2;\n```"),
            "<pre><code class=\"language-rust\">let x = 1 &lt; 2;</code></pre>"
        );
        assert_eq!(render_html("2 < 3 & 4 > 1"), "2 &lt; 3 &amp; 4 &gt; 1");
        assert_eq!(render_html("**unfinished"), "**unfinished");
    }

    #[test]
    fn entities_become_markdown() {
        let entities = vec![MessageEntity {
            kind: "bold".to_owned(),
            offset: 0,
            length: 5,
            url: None,
            language: None,
        }];
        assert_eq!(
            entities_to_markdown("hello world", &entities),
            "**hello** world"
        );
    }

    #[test]
    fn long_text_is_split_on_a_boundary() {
        let text = "one two three four five";
        let cut = split_point(text, 12);
        assert!(cut > 0 && cut < text.len());
        assert!(!text[cut..].is_empty());
    }

    #[test]
    fn local_links_are_files_and_removed() {
        let text = "Here: [report](/workspace/report.pdf)\n\n![chart](/workspace/chart.png)";
        let files = answer_files(text);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].1, "/workspace/report.pdf");
        let stripped = strip_local_refs(text);
        assert!(!stripped.contains("workspace"));
    }
}
