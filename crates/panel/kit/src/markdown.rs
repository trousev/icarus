//! Markdown of the assistant answer. HTML is off: the model cannot smuggle a tag in,
//! while links and tables stay clickable and do not break the feed.
//!
//! Local file links (`/workspace/...`, `/workspaces/...`, `/artifacts/...`,
//! `/sessions/uploads/...`) become file cards instead of raw paths, and local raster images
//! become clickable image blocks served by the safe local-file endpoint. The panel's effect
//! then validates every local target against `/api/chat/file/meta` and replaces broken or
//! forbidden images/files with an unavailable chip.

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
};

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// Rendered messages kept across chat switches so reopening a conversation does not parse and
/// rebuild the same markdown again. Bounded so a long session cannot grow without limit.
const RENDER_CACHE_ENTRIES: usize = 128;
const RENDER_CACHE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
struct RenderCache {
    entries: HashMap<(String, String), String>,
    order: VecDeque<(String, String)>,
    bytes: usize,
}

impl RenderCache {
    fn get(&mut self, key: &(String, String)) -> Option<String> {
        let html = self.entries.get(key)?.clone();
        let position = self.order.iter().position(|known| known == key);
        if let Some(found) = position.and_then(|index| self.order.remove(index)) {
            self.order.push_back(found);
        }
        Some(html)
    }

    fn insert(&mut self, key: (String, String), html: String) {
        if let Some(previous) = self.entries.remove(&key) {
            self.bytes = self
                .bytes
                .saturating_sub(key.0.len() + key.1.len() + previous.len());
            if let Some(index) = self.order.iter().position(|known| known == &key) {
                self.order.remove(index);
            }
        }
        let size = key.0.len() + key.1.len() + html.len();
        self.bytes += size;
        self.entries.insert(key.clone(), html);
        self.order.push_back(key);
        while self.order.len() > RENDER_CACHE_ENTRIES || self.bytes > RENDER_CACHE_BYTES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.bytes = self
                    .bytes
                    .saturating_sub(oldest.0.len() + oldest.1.len() + removed.len());
            }
        }
    }
}

thread_local! {
    static RENDER_CACHE: RefCell<RenderCache> = RefCell::new(RenderCache::default());
}

/// Localized strings the generated file cards need. The caller builds them with `tr()`.
#[derive(Clone, Debug)]
pub struct Labels {
    pub download: String,
    pub open_image: String,
    pub unavailable: String,
    pub active_file: String,
}

impl Labels {
    pub fn english() -> Self {
        Self {
            download: "Download {name}".to_owned(),
            open_image: "Open image: {name}".to_owned(),
            unavailable: "Unavailable".to_owned(),
            active_file: "Active file — download only".to_owned(),
        }
    }

    fn download_name(&self, name: &str) -> String {
        self.download.replace("{name}", name)
    }

    fn open_image_name(&self, name: &str) -> String {
        self.open_image.replace("{name}", name)
    }
}

const FILE_ICON: &str = r#"<svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5"/></svg>"#;
const DOWNLOAD_ICON: &str = r#"<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 4v10"/><path d="M8 11l4 4 4-4"/><path d="M5 19h14"/></svg>"#;

/// Renders one message with English labels (tests and plain callers).
pub fn render(text: &str) -> String {
    render_with(text, &Labels::english())
}

fn labels_key(labels: &Labels) -> String {
    format!(
        "{}\x1f{}\x1f{}\x1f{}",
        labels.download, labels.open_image, labels.unavailable, labels.active_file
    )
}

/// Renders one message with the labels of the active catalog, reusing the bounded cache.
pub fn render_with(text: &str, labels: &Labels) -> String {
    let key = (text.to_owned(), labels_key(labels));
    if let Some(html) = RENDER_CACHE.with(|cache| cache.borrow_mut().get(&key)) {
        return html;
    }
    let html = render_uncached(text, labels);
    RENDER_CACHE.with(|cache| cache.borrow_mut().insert(key, html.clone()));
    html
}

/// Renders a message without caching it, for streaming text that changes on every delta.
pub fn render_without_cache(text: &str, labels: &Labels) -> String {
    render_uncached(text, labels)
}

fn render_uncached(text: &str, labels: &Labels) -> String {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);

    let mut html = String::new();
    let mut in_link = 0usize;
    let mut skipped_link = 0usize;
    let mut in_image = false;
    let mut local_link: Option<(String, String)> = None;
    let mut local_image: Option<(String, String)> = None;
    let mut skipped_image: Option<String> = None;
    let mut table: Vec<pulldown_cmark::Alignment> = Vec::new();
    let mut cell = 0usize;
    let mut head = false;
    let mut body = false;

    for event in Parser::new_ext(text, options) {
        match event {
            Event::Start(tag) => {
                if local_image.is_some() || local_link.is_some() || skipped_image.is_some() {
                    continue;
                }
                match tag {
                    Tag::Paragraph => html.push_str("<p>"),
                    Tag::Heading { level, .. } => {
                        html.push_str(&format!("<{}>", heading(level)));
                    }
                    Tag::BlockQuote(_) => html.push_str("<blockquote>\n"),
                    Tag::CodeBlock(kind) => match kind {
                        CodeBlockKind::Fenced(language) if !language.is_empty() => {
                            html.push_str(&format!(
                                "<pre><code class=\"language-{}\">",
                                escape(&language)
                            ));
                        }
                        _ => html.push_str("<pre><code>"),
                    },
                    Tag::List(start) => match start {
                        Some(first) if first != 1 => {
                            html.push_str(&format!("<ol start=\"{first}\">\n"));
                        }
                        Some(_) => html.push_str("<ol>\n"),
                        None => html.push_str("<ul>\n"),
                    },
                    Tag::Item => html.push_str("<li>"),
                    Tag::Table(alignments) => {
                        table = alignments;
                        cell = 0;
                        html.push_str("<div class=\"md-table-wrap\"><table>\n");
                    }
                    Tag::TableHead => {
                        head = true;
                        cell = 0;
                        html.push_str("<thead>\n<tr>\n");
                    }
                    Tag::TableRow => html.push_str("<tr>\n"),
                    Tag::TableCell => {
                        let alignment = table
                            .get(cell)
                            .copied()
                            .unwrap_or(pulldown_cmark::Alignment::None);
                        let tag = if head { "th" } else { "td" };
                        match alignment {
                            pulldown_cmark::Alignment::None => html.push_str(&format!("<{tag}>")),
                            pulldown_cmark::Alignment::Left => {
                                html.push_str(&format!("<{tag} style=\"text-align:left\">"))
                            }
                            pulldown_cmark::Alignment::Center => {
                                html.push_str(&format!("<{tag} style=\"text-align:center\">"))
                            }
                            pulldown_cmark::Alignment::Right => {
                                html.push_str(&format!("<{tag} style=\"text-align:right\">"))
                            }
                        }
                        cell += 1;
                    }
                    Tag::Emphasis => html.push_str("<em>"),
                    Tag::Strong => html.push_str("<strong>"),
                    Tag::Strikethrough => html.push_str("<s>"),
                    Tag::Link { dest_url, .. } if is_local_target(&dest_url) => {
                        local_link = Some((dest_url.to_string(), String::new()));
                    }
                    Tag::Image { dest_url, .. } if is_local_target(&dest_url) => {
                        local_image = Some((dest_url.to_string(), String::new()));
                    }
                    Tag::Link { dest_url, .. } if !is_safe_url(&dest_url) => {
                        skipped_link += 1;
                    }
                    Tag::Image { dest_url, .. } if !is_safe_url(&dest_url) => {
                        skipped_image = Some(String::new());
                    }
                    Tag::Link { dest_url, .. } => {
                        in_link += 1;
                        html.push_str(&format!(
                            "<a href=\"{}\" target=\"_blank\" rel=\"noreferrer\">",
                            escape(&dest_url)
                        ));
                    }
                    Tag::Image { dest_url, .. } => {
                        in_image = true;
                        html.push_str(&format!("<img src=\"{}\" alt=\"", escape(&dest_url)));
                    }
                    _ => {}
                }
            }
            Event::End(tag) => {
                if let TagEnd::Link = tag {
                    if let Some((target, label)) = local_link.take() {
                        html.push_str(&local_link_html(&target, label.trim(), labels));
                        continue;
                    }
                    if skipped_link > 0 {
                        skipped_link -= 1;
                        continue;
                    }
                }
                if let TagEnd::Image = tag {
                    if let Some((target, alt)) = local_image.take() {
                        html.push_str(&local_image_html(&target, alt.trim(), labels));
                        continue;
                    }
                    if let Some(alt) = skipped_image.take() {
                        html.push_str(&escape(alt.trim()));
                        continue;
                    }
                }
                if local_image.is_some() || local_link.is_some() || skipped_image.is_some() {
                    continue;
                }
                match tag {
                    TagEnd::Paragraph => html.push_str("</p>\n"),
                    TagEnd::Heading(level) => {
                        html.push_str(&format!("</{}>\n", heading(level)));
                    }
                    TagEnd::BlockQuote(_) => html.push_str("</blockquote>\n"),
                    TagEnd::CodeBlock => html.push_str("</code></pre>\n"),
                    TagEnd::List(ordered) => {
                        html.push_str(if ordered { "</ol>\n" } else { "</ul>\n" });
                    }
                    TagEnd::Item => html.push_str("</li>\n"),
                    TagEnd::Table => {
                        if body {
                            html.push_str("</tbody>\n");
                            body = false;
                        }
                        html.push_str("</table></div>\n");
                    }
                    TagEnd::TableHead => {
                        head = false;
                        body = true;
                        html.push_str("</tr>\n</thead>\n<tbody>\n");
                    }
                    TagEnd::TableRow => html.push_str("</tr>\n"),
                    TagEnd::TableCell => {
                        let tag = if head { "th" } else { "td" };
                        html.push_str(&format!("</{tag}>\n"));
                    }
                    TagEnd::Emphasis => html.push_str("</em>"),
                    TagEnd::Strong => html.push_str("</strong>"),
                    TagEnd::Strikethrough => html.push_str("</s>"),
                    TagEnd::Link => {
                        in_link = in_link.saturating_sub(1);
                        html.push_str("</a>");
                    }
                    TagEnd::Image => {
                        in_image = false;
                        html.push_str("\">");
                    }
                    _ => {}
                }
            }
            Event::Text(text) => {
                if let Some((_, label)) = local_link.as_mut() {
                    label.push_str(&text);
                } else if let Some((_, alt)) = local_image.as_mut() {
                    alt.push_str(&text);
                } else if let Some(alt) = skipped_image.as_mut() {
                    alt.push_str(&text);
                } else if in_image || in_link > 0 || skipped_link > 0 {
                    html.push_str(&escape(&text));
                } else {
                    html.push_str(&linkify(&text));
                }
            }
            Event::Code(text) => {
                if let Some((_, label)) = local_link.as_mut() {
                    label.push_str(&text);
                } else if let Some((_, alt)) = local_image.as_mut() {
                    alt.push_str(&text);
                } else if let Some(alt) = skipped_image.as_mut() {
                    alt.push_str(&text);
                } else {
                    html.push_str("<code>");
                    html.push_str(&escape(&text));
                    html.push_str("</code>");
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if local_link.is_some() || local_image.is_some() {
                    if let Some((_, label)) = local_link.as_mut() {
                        label.push(' ');
                    }
                    if let Some((_, alt)) = local_image.as_mut() {
                        alt.push(' ');
                    }
                } else {
                    html.push_str("<br>\n");
                }
            }
            Event::Rule => html.push_str("<hr>\n"),
            // markdown-it runs with `html: false`: a raw block becomes escaped text in a
            // paragraph instead of markup.
            Event::Html(raw) => {
                html.push_str("<p>");
                html.push_str(&escape(raw.trim_end()));
                html.push_str("</p>\n");
            }
            Event::InlineHtml(raw) => html.push_str(&escape(&raw)),
            _ => {}
        }
    }

    html
}

/// Paths from an answer that count as local files. This mirrors the server's resolver.
pub fn is_local_target(target: &str) -> bool {
    let target = target.trim();
    [
        "file://",
        "/workspace/",
        "workspace/",
        "/workspaces/",
        "workspaces/",
        "/artifacts/",
        "artifacts/",
        "/sessions/uploads/",
        "sessions/uploads/",
    ]
    .iter()
    .any(|prefix| target.starts_with(prefix))
}

/// Only the schemes a user can safely open are allowed as links and images; a bare relative
/// path, fragment or query is safe too. Anything else (`javascript:`, `data:`, ...) is dropped.
fn is_safe_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some((scheme, _)) = trimmed.split_once(':') else {
        return true;
    };
    if scheme.contains(['/', '?', '#']) {
        return true;
    }
    let scheme: String = scheme
        .chars()
        .filter(|character| !character.is_ascii_control() && !character.is_whitespace())
        .map(|character| character.to_ascii_lowercase())
        .collect();
    matches!(scheme.as_str(), "http" | "https" | "mailto")
}

fn is_active_target(target: &str) -> bool {
    let path = target
        .trim()
        .trim_start_matches("file://")
        .split(['?', '#'])
        .next()
        .unwrap_or(target);
    let path = percent_decode(path);
    let extension = path
        .rsplit('.')
        .next()
        .filter(|extension| !extension.contains('/'))
        .map(str::to_ascii_lowercase);
    extension.is_some_and(|extension| {
        matches!(extension.as_str(), "html" | "htm" | "xhtml" | "svg" | "xml")
    })
}

/// The human name of a local file: a readable link label when it is not a path, otherwise the
/// file name from the target path.
pub fn display_name(target: &str, label: &str) -> String {
    let label = label.trim();
    if !label.is_empty() && !label.contains('/') && !label.contains('\\') && label != target.trim()
    {
        return label.chars().take(180).collect();
    }
    file_name_of(target)
}

pub fn file_name_of(target: &str) -> String {
    let clean = target
        .trim()
        .trim_start_matches("file://")
        .split(['?', '#'])
        .next()
        .unwrap_or(target);
    let clean = percent_decode(clean);
    let clean = clean.trim_end_matches('/');
    let name = clean.rsplit('/').next().unwrap_or(clean).trim();
    if name.is_empty() || name == "." || name == ".." {
        "file".to_owned()
    } else {
        name.chars().take(180).collect()
    }
}

fn local_link_html(target: &str, label: &str, labels: &Labels) -> String {
    let name = display_name(target, label);
    let active = is_active_target(target);
    format!(
        "<span class=\"msg-local-file\" data-local-file data-path=\"{}\" data-name=\"{}\">{}</span>",
        escape(target),
        escape(&name),
        file_card_inner(target, &name, None, active, labels)
    )
}

fn local_image_html(target: &str, alt: &str, labels: &Labels) -> String {
    let name = display_name(target, alt);
    let alt_text = if alt.trim().is_empty() {
        name.clone()
    } else {
        alt.trim().to_owned()
    };
    if is_active_target(target) {
        return format!(
            "<span class=\"msg-local-file\" data-local-file data-path=\"{}\" data-name=\"{}\">{}</span>",
            escape(target),
            escape(&name),
            file_card_inner(target, &name, None, true, labels)
        );
    }
    let url = format!("/api/chat/image?path={}", percent_encode(target.as_bytes()));
    format!(
        "<span class=\"msg-local-media\" data-local-media data-path=\"{}\" data-name=\"{}\"><button type=\"button\" class=\"msg-md-image\" data-path=\"{}\" data-name=\"{}\" aria-label=\"{}\"><img src=\"{}\" alt=\"{}\" loading=\"lazy\"></button><span class=\"msg-local-media-fallback\" hidden>{}</span></span>",
        escape(target),
        escape(&name),
        escape(target),
        escape(&name),
        escape(&labels.open_image_name(&name)),
        escape(&url),
        escape(&alt_text),
        file_card_inner(target, &name, None, false, labels)
    )
}

fn file_card_inner(
    target: &str,
    name: &str,
    size: Option<&str>,
    active: bool,
    labels: &Labels,
) -> String {
    let href = format!("/api/chat/file?path={}", percent_encode(target.as_bytes()));
    let class = if active {
        "msg-file-card is-active"
    } else {
        "msg-file-card"
    };
    let size = size.unwrap_or_default();
    let note = if active {
        format!(
            "<span class=\"msg-file-note\">{}</span>",
            escape(&labels.active_file)
        )
    } else {
        "<span class=\"msg-file-note\" hidden></span>".to_owned()
    };
    format!(
        "<a class=\"{class}\" href=\"{href}\" download=\"{download}\" aria-label=\"{label}\"><span class=\"msg-file-ic\" aria-hidden=\"true\">{FILE_ICON}</span><span class=\"msg-file-main\"><span class=\"msg-file-name\">{name}</span><span class=\"msg-file-meta\"><span class=\"msg-file-size\">{size}</span>{note}</span></span><span class=\"msg-file-action\" aria-hidden=\"true\">{DOWNLOAD_ICON}</span></a>",
        class = class,
        href = escape(&href),
        download = escape(name),
        label = escape(&labels.download_name(name)),
        name = escape(name),
        size = escape(size),
        note = note,
    )
}

/// All local images in an answer, in document order, for the chat lightbox.
pub fn local_images(text: &str) -> Vec<(String, String)> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    let mut out = Vec::new();
    let mut current: Option<(String, String)> = None;
    for event in Parser::new_ext(text, options) {
        match event {
            Event::Start(Tag::Image { dest_url, .. })
                if is_local_target(&dest_url) && !is_active_target(&dest_url) =>
            {
                current = Some((dest_url.to_string(), String::new()));
            }
            Event::End(TagEnd::Image) => {
                if let Some((target, alt)) = current.take() {
                    if !out.iter().any(|(known, _)| known == &target) {
                        out.push((target, alt.trim().to_owned()));
                    }
                }
            }
            Event::Text(text) => {
                if let Some((_, alt)) = current.as_mut() {
                    alt.push_str(&text);
                }
            }
            _ => {}
        }
    }
    out
}

pub fn percent_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = hex(bytes[index + 1]);
            let low = hex(bytes[index + 2]);
            if let (Some(high), Some(low)) = (high, low) {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn heading(level: pulldown_cmark::HeadingLevel) -> &'static str {
    match level {
        pulldown_cmark::HeadingLevel::H1 => "h1",
        pulldown_cmark::HeadingLevel::H2 => "h2",
        pulldown_cmark::HeadingLevel::H3 => "h3",
        pulldown_cmark::HeadingLevel::H4 => "h4",
        pulldown_cmark::HeadingLevel::H5 => "h5",
        pulldown_cmark::HeadingLevel::H6 => "h6",
    }
}

fn linkify(text: &str) -> String {
    let mut result = String::new();
    let mut last = 0;
    let finder = linkify::LinkFinder::new();
    for link in finder.links(text) {
        result.push_str(&escape(&text[last..link.start()]));
        let url = link.as_str();
        let href = if link.kind() == &linkify::LinkKind::Email {
            format!("mailto:{url}")
        } else {
            url.to_owned()
        };
        result.push_str(&format!(
            "<a href=\"{}\" target=\"_blank\" rel=\"noreferrer\">{}</a>",
            escape(&href),
            escape(url)
        ));
        last = link.end();
    }
    result.push_str(&escape(&text[last..]));
    result
}

fn escape(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => result.push_str("&amp;"),
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            '"' => result.push_str("&quot;"),
            other => result.push(other),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::render;

    #[test]
    fn a_paragraph_is_a_paragraph() {
        assert_eq!(render("hello"), "<p>hello</p>\n");
    }

    #[test]
    fn cached_render_keeps_labels_separate() {
        use super::{render_with, Labels};
        let en = Labels::english();
        let mut other = Labels::english();
        other.download = "Save {name}".to_owned();
        let text = "[report](/workspace/report.txt)";
        let first = render_with(text, &en);
        let second = render_with(text, &other);
        assert_ne!(first, second);
        assert_eq!(render_with(text, &en), first);
    }

    #[test]
    fn uncached_render_matches_cached_output_and_does_not_enter_cache() {
        use super::{labels_key, render_with, render_without_cache, Labels, RENDER_CACHE};
        let labels = Labels::english();
        let text = "streaming text that is not cached";
        let uncached = render_without_cache(text, &labels);
        let key = (text.to_owned(), labels_key(&labels));
        assert!(!RENDER_CACHE.with(|cache| cache.borrow().entries.contains_key(&key)));
        assert_eq!(uncached, render_with(text, &labels));
    }

    #[test]
    fn cache_replaces_duplicate_entries_and_evicts_by_count_and_bytes() {
        use super::{RenderCache, RENDER_CACHE_BYTES, RENDER_CACHE_ENTRIES};
        let mut cache = RenderCache::default();
        let key = ("key".to_owned(), "labels".to_owned());
        cache.insert(key.clone(), "short".to_owned());
        cache.insert(key.clone(), "longer".to_owned());
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.order.len(), 1);
        assert_eq!(cache.bytes, key.0.len() + key.1.len() + "longer".len());

        for index in 0..=RENDER_CACHE_ENTRIES {
            let key = (format!("k{index}"), "l".to_owned());
            cache.insert(key, "x".to_owned());
        }
        assert!(cache.entries.len() <= RENDER_CACHE_ENTRIES);
        assert_eq!(cache.entries.len(), cache.order.len());
        assert!(cache.bytes <= RENDER_CACHE_BYTES);

        let mut cache = RenderCache::default();
        let big = "x".repeat(RENDER_CACHE_BYTES);
        cache.insert(("big".to_owned(), "l".to_owned()), big);
        assert!(cache.entries.is_empty());
        assert_eq!(cache.bytes, 0);
        assert!(cache.order.is_empty());

        let mut cache = RenderCache::default();
        let half_size = RENDER_CACHE_BYTES / 2 + 1;
        let half = "x".repeat(half_size);
        cache.insert(("a".to_owned(), "l".to_owned()), half.clone());
        cache.insert(("b".to_owned(), "l".to_owned()), half);
        assert_eq!(cache.entries.len(), 1);
        assert!(cache.bytes <= RENDER_CACHE_BYTES);
    }

    #[test]
    fn soft_breaks_become_line_breaks() {
        assert_eq!(render("one\ntwo"), "<p>one<br>\ntwo</p>\n");
    }

    #[test]
    fn code_keeps_its_language_and_escapes() {
        assert_eq!(
            render("```rust\nfn a() {}\n```"),
            "<pre><code class=\"language-rust\">fn a() {}\n</code></pre>\n"
        );
        assert_eq!(render("`a < b`"), "<p><code>a &lt; b</code></p>\n");
    }

    #[test]
    fn tables_are_wrapped_for_scrolling() {
        let html = render("| a | b |\n|---|---|\n| 1 | 2 |");
        assert!(html.starts_with("<div class=\"md-table-wrap\"><table>\n"));
        assert!(html.ends_with("</table></div>\n"));
        assert!(html.contains("<thead>\n<tr>\n<th>a</th>\n<th>b</th>\n</tr>\n</thead>\n<tbody>"));
        assert!(html.contains("<tr>\n<td>1</td>\n<td>2</td>\n</tr>\n</tbody>"));
    }

    #[test]
    fn links_open_in_a_new_tab_and_plain_urls_become_links() {
        assert_eq!(
            render("[x](https://a.b)"),
            "<p><a href=\"https://a.b\" target=\"_blank\" rel=\"noreferrer\">x</a></p>\n"
        );
        assert_eq!(
            render("see https://example.com now"),
            "<p>see <a href=\"https://example.com\" target=\"_blank\" rel=\"noreferrer\">https://example.com</a> now</p>\n"
        );
    }

    #[test]
    fn raw_html_is_shown_as_text() {
        assert_eq!(
            render("<script>x</script>"),
            "<p>&lt;script&gt;x&lt;/script&gt;</p>\n"
        );
    }

    #[test]
    fn unsafe_link_and_image_schemes_are_dropped() {
        let link = render("[click](javascript:alert(1))");
        assert_eq!(link, "<p>click</p>\n");
        let spaced = render("[click](<java\tscript:alert(1)>)");
        assert_eq!(spaced, "<p>click</p>\n");
        let image = render("![alt](data:image/svg+xml,<svg/>)");
        assert_eq!(image, "<p>alt</p>\n");
        assert!(!render("[x](JAVASCRIPT:alert(1))").contains("href"));
        assert!(render("[mail](mailto:a@b.c)").contains("href=\"mailto:a@b.c\""));
        assert!(render("[local](/docs/readme)").contains("href=\"/docs/readme\""));
    }

    #[test]
    fn lists_keep_the_start_of_an_ordered_run() {
        assert_eq!(render("- a\n- b"), "<ul>\n<li>a</li>\n<li>b</li>\n</ul>\n");
        assert_eq!(
            render("3. a\n4. b"),
            "<ol start=\"3\">\n<li>a</li>\n<li>b</li>\n</ol>\n"
        );
    }

    #[test]
    fn local_files_become_cards_and_raster_images_a_lightbox_block() {
        let card = render("[Report](/workspace/report.pdf)");
        assert!(card.contains("msg-local-file"), "{card}");
        assert!(
            card.contains("/api/chat/file?path=%2Fworkspace%2Freport.pdf"),
            "{card}"
        );
        assert!(card.contains("msg-file-name\">Report"), "{card}");

        let image = render("![chart](/workspace/chart.png)");
        assert!(image.contains("msg-local-media"), "{image}");
        assert!(
            image.contains("/api/chat/image?path=%2Fworkspace%2Fchart.png"),
            "{image}"
        );
        assert!(image.contains("alt=\"chart\""), "{image}");
    }

    #[test]
    fn active_local_image_is_a_download_card_not_inline() {
        let html = render("![logo](/workspace/logo.svg)");
        assert!(!html.contains("<img"), "{html}");
        assert!(html.contains("msg-local-file"), "{html}");
        assert!(html.contains("Active file"), "{html}");
        assert!(html.contains("/api/chat/file?path="), "{html}");
    }

    #[test]
    fn local_images_are_collected_for_the_lightbox() {
        let images = super::local_images(
            "![one](/workspace/one.png)\n\n[report](/workspace/report.pdf)\n![two](/workspace/two.svg)",
        );
        assert_eq!(images.len(), 1, "{images:?}");
        assert_eq!(images[0].0, "/workspace/one.png");
        assert_eq!(images[0].1, "one");
    }
}
