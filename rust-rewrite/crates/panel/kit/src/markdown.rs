//! Markdown of the assistant answer. HTML is off: the model cannot smuggle a tag in,
//! while links and tables stay clickable and do not break the feed.

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// Renders one message the way the panel shows it.
pub fn render(text: &str) -> String {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);

    let mut html = String::new();
    let mut in_link = 0usize;
    let mut in_image = false;
    let mut table: Vec<pulldown_cmark::Alignment> = Vec::new();
    let mut cell = 0usize;
    let mut head = false;
    let mut body = false;

    for event in Parser::new_ext(text, options) {
        match event {
            Event::Start(tag) => match tag {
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
            },
            Event::End(tag) => match tag {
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
            },
            Event::Text(text) => {
                if in_image || in_link > 0 {
                    html.push_str(&escape(&text));
                } else {
                    html.push_str(&linkify(&text));
                }
            }
            Event::Code(text) => {
                html.push_str("<code>");
                html.push_str(&escape(&text));
                html.push_str("</code>");
            }
            Event::SoftBreak => html.push_str("<br>\n"),
            Event::HardBreak => html.push_str("<br>\n"),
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
    fn lists_keep_the_start_of_an_ordered_run() {
        assert_eq!(render("- a\n- b"), "<ul>\n<li>a</li>\n<li>b</li>\n</ul>\n");
        assert_eq!(
            render("3. a\n4. b"),
            "<ol start=\"3\">\n<li>a</li>\n<li>b</li>\n</ol>\n"
        );
    }
}
