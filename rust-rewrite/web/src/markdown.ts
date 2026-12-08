// Markdown of the assistant answer. HTML is off: the model cannot smuggle a tag in,
// while links and tables stay clickable and do not break the feed.

import MarkdownIt from 'markdown-it';

const md = new MarkdownIt({
  html: false,
  linkify: true,
  breaks: true,
});

/// A wide table scrolls by itself instead of stretching the message.
md.renderer.rules.table_open = () => '<div class="md-table-wrap"><table>\n';
md.renderer.rules.table_close = () => '</table></div>\n';

/// A link must not lead out of the chat in the same tab.
const defaultLinkOpen =
  md.renderer.rules.link_open ??
  ((tokens, index, options, _env, self) => self.renderToken(tokens, index, options));

md.renderer.rules.link_open = (tokens, index, options, env, self) => {
  const token = tokens[index];
  if (token !== undefined) {
    token.attrSet('target', '_blank');
    token.attrSet('rel', 'noreferrer');
  }
  return defaultLinkOpen(tokens, index, options, env, self);
};

export function renderMarkdown(text: string): string {
  return md.render(text);
}
