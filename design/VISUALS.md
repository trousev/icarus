# Icarus visual taste

This guide is the distilled taste of the Icarus UI owner, extracted from the real prototype
iterations. Read it before any interface work and use it as a taste filter on top of
[`DESIGN_SYSTEM.md`](DESIGN_SYSTEM.md) (tokens, fonts, palette and layout remain mandatory).

Main formula: **fewer entities, more air and rounding, everything aligned, nothing jumps, text only
when it carries meaning.**

## What I love

- **Large rounding.** Base `--radius: 24px` (it went 8 -> 16 -> 24). Buttons, fields, menus,
  bubbles, panels — everything is soft. Round icon buttons 30x30 (for example edit/close).
- **Flat surfaces without cards inside cards.** Settings are plain rows on the page background.
  No gray backplates, borders or rounded containers around groups of settings unless they carry
  meaning.
- **Silence and minimalism.** The same entity is never shown in two places. If something is clear
  from context, do not write it again.
- **Exact, considered headings.** A heading is the action or the name itself, without bureaucratic
  wording, kickers or explanatory subtitles.
- **Neat list-tables.** Rows sit close together with a 1 px divider; only the first and last row
  are rounded (or only the top/bottom of the block). A row contains a checkbox, name, tags/badges,
  and "details" is an inline link at the end of the description, not a separate button on a new
  line.
- **Vertical compactness.** If an element can share a line with another, it must. Forms do not
  stretch over ten screens: name + purpose on one line, description on the next full-width line.
- **One content width.** The reference is the chat column (`--content-w: 780px`). Chats,
  settings, memory, admin — all use the same width. New screens are built in this column.
- **Custom Icarus controls.** No unstyled native `<select>` or ugly browser widgets. Dropdowns,
  comboboxes and multi-select are custom — or a native control with a heavy restyle that removes
  the default browser look and matches Icarus (same 44 px height, border, rounding and chevron;
  for example the share dialog's `.share-select` counts as a custom control). A long list gets
  search; multi-select uses checkboxes in the list.
- **Segmented controls for small choices.** Access level, status, language — a compact
  "filled selected" switch instead of a dropdown when there are 2–4 options.
- **Smoothness without showing off.** Appearance/disappearance, hover highlights, lightbox with
  dimming, arrows and keyboard. Animations are short, ease-out, and respect
  `prefers-reduced-motion`.
- **Drag & drop where order matters.** With a grip handle, insertion-point highlight, and no
  accidental click after dragging.
- **Hover actions.** Chat three-dots, delete cross, avatar pencil appear on hover; on touch devices
  they are always visible.
- **Clear statuses.** Chat dot: solid orange — selected/unread, pulsing — working. Tool status
  icon: spinner — running, cross — error, success is not marked. Status badges only replace
  meaningless tags (for example provider priority).
- **Polite, calm tone.** Errors sound human and never rude. UI copy is short, without bureaucratic
  wording or invented metrics; it is localized through the panel catalogs.
- **Meaningful semantics.**
  - An "Add" button at the end of a list creates the item at the end (not the beginning).
  - "Edit" replaces the section with a form in place, not renders a form below it.
  - Access level belongs to a concrete object (an MCP server), not to a global "for everything"
    switch.
  - A dangerous action (delete) is not a single cross button in a row, but a red button in the
    edit panel, to the right of the others.
- **Tooltips instead of captions.** If an icon action is clear on hover, no text label is needed.

## What I dislike (guaranteed nitpicks)

### Layout and composition

- **Extra panels and toolbars.** "The whole panel is unnecessary" when it duplicates navigation or
  status. A top toolbar with a section title and subtitle gets removed.
- **Divider lines ("cut-offs").** Above the profile, above the composer, between settings, under a
  panel header — remove them. If spacing separates a block, a line is not needed.
- **Subheadings and explanatory descriptions.** Lines such as "This is how the persona is called",
  "System instruction that sets...", "The key is kept only in this session's memory", "The key is
  already saved...", "Search API optimized...", "Design · 2 entries", "Memory", "Entries",
  "User settings" are unnecessary. The user understands from context. **Rule: do not put
  explanatory text under fields or headings unless it is part of the data.**
- **Gray cards around settings.** A flat list of rows, no background, border or rounded container.
- **Extra badges and tags.** "Required file" as text, "Search/Read" on a provider (replace with a
  priority), decorative right-side tags. If an icon with a tooltip can show it, use the icon. If no
  icon is needed, show nothing.
- **Double hierarchy.** A screen must not introduce its own left panel if it lives inside a
  section. Memory is a page inside "AI capabilities", not a separate root.
- **Hierarchical navigation where folders are expected.** Sections/folders are collapsible headers
  with an arrow, like the sidebar, not a list of radio rows.
- **Two-line breadcrumb headings.** Area and file stay on one line, shrink and truncate rather than
  wrap.
- **Different content widths across screens.** That is a bug, not "how it turned out".
- **Jumping layout.** A button appearing must not shift the table; underline/hover must not change
  text width (no `font-weight` on active — use `text-stroke`). Combobox text must not be clipped by
  invisible controls (the caret is absolute, text sits above it).
- **Crooked alignment.** A label to the left of a list aligns to the list's first row (top), not
  vertically centered; "purpose" sits to the right of the name, not on a separate line.
- **Extra button rows.** "Edit" can sit to the right of the "Transport" section heading, not in a
  separate footer. "Check" is the third button in the Add/Cancel row, not on its own line.
- **A delete cross right in the row** as the only way to delete is too easy. Deletion is deliberate:
  in the editor, with a red button on the right.

### Controls and text

- **Unstyled native selects and "ugly by default" widgets.** Native controls are allowed only
  after a heavy restyle to the Icarus look; default browser widgets are not.
- **A combobox without search for long lists.** If there can be many items (users, models, files),
  search is mandatory.
- **A combobox that barely fits and clips a word.** Text must be readable in full; do not add width
  as a crutch — use z-index/absolute for decorative elements.
- **Words that break composition.** "Streamable" -> "SSE"; word headings like "Memory"/"Entries" —
  remove them.
- **Inconsistent font weight.** If one script falls back to a different serif while the other
  uses the heading face and looks heavier, that is a bug, not "intentional". One heading family,
  one weight, consistent fallback across scripts.
- **A "wrong" dotted line.** For a dashed link underline on a combobox heading: a thin 1 px line
  lifted 4 px from the bottom, 2 px dashes with a 4 px gap, near-ink color
  (`rgba(22,19,15,.82)`), feeling like part of the word. Not dots, not long dashes, not gray.
- **An icon that is clipped or "does not fit".** The glyph must fit the slot completely, without
  old safety padding that gets in the way.
- **Ugly/noisy icons.** One family of thin-stroke icons, one thickness; reuse the existing panel
  kit icon set rather than mixing families. A terminal icon on a tool -> a status icon
  (spinner/cross). No emoji. Icons next to memory files are unnecessary.
- **An empty ring dot on an unread chat.** Ugly. A solid dot of the same size as the active one.

### Chat and tools

- **Thinking as a big card.** A light gray row without border, background or padding; without a
  dashed underline. Or part of the shared tools table.
- **Every tool as its own bubble.** Tools form a compact table with rounded first/last rows and one
  collapsible header in small gray text ("Thinking... N tools, M agents").
- **A row jumping when a tool finishes.** The status icon is smaller; successful rows get
  compensating padding so the difference is invisible.
- **Subagents as something separate.** A subagent is also a tool row, with nested tools underneath,
  collapsing independently.
- **An image preview that cannot be opened.** Clicking a preview opens a lightbox: dimming, paging
  through all chat images, keyboard support, close on Esc/backdrop.
- **Non-square attachments.** Previews are 1:1 square tiles in a wrapping row; images are the image
  only (`object-fit: cover`), files are icon + name + size. Nice corners.
- **A broken screen after edits.** After any render change, verify that screens and chats open
  without console errors (a `ReferenceError` on a missing icon means a broken UI).

### Copy and errors

- **Rude errors.** Never. Polite: "Could not verify the key — please check that it is correct and
  try again."
- **Invented metrics or pseudo-facts.** No.
- **Leaving "soon" prominently when the feature is being built**, and vice versa: do not ship
  unfinished work into the UI.

## Quick patterns (how to do it)

| Situation | How to do it |
|---|---|
| Screen heading | One line, no kicker or subtitle; on the right only a meaningful action (for example MCP access level) |
| Settings | Flat `.settings-row` rows: title + control, no card, no dividers |
| Long list selection | Custom searchable combobox/multi-checkbox, 44 px height, chevron |
| Small choice (2–4) | Segmented control with a filled selected item |
| Adding to a list | Button/form at the tail, new item appended to the tail (`push`) |
| Editing an entity | Form replaces the section in place; Cancel/Esc restores; delete is a red button on the right |
| Many form fields | Related fields share a line (name + purpose/access), the rest are full width |
| Record table | Flat, checkboxes first, delete in the header/panel, does not shift the table |
| Agent tools | Collapsed table group, header in small gray text, statuses as icons |
| Media | Square tiles, click opens a lightbox with paging |
| Dangerous action | Not one-click; confirmation in the editor, red button |

## Checklist before handing over

- [ ] No extra panels, toolbars, cut-off lines, gray cards or subtitles?
- [ ] All text carries meaning, no bureaucratic wording or duplication?
- [ ] Large rounding (24 px), buttons/fields/menus in one style?
- [ ] Content width matches the reference chat column (780 px)?
- [ ] Controls are custom or heavily restyled, with search where the list is long?
- [ ] Nothing jumps or clips: active states, icons, long words, appearing buttons?
- [ ] Semantics: addition at the tail, editing in place, access on a concrete entity?
- [ ] All icons from one family, meaningful, with tooltips where needed?
- [ ] Errors are polite, and the UI does not promise persistence or behaviour it does not implement?
- [ ] Every affected screen and chat opens without console errors?
- [ ] At 375 px there is no horizontal scroll and key content is not overlapped?

## Real nitpicks from practice

- "Remove the whole panel. It is simply not needed."
- "Remove the line above the profile", "Remove the line above the composer too."
- "The gray background and the separate card for user settings are an extra entity. Simplify."
- "Remove the lines between settings too — another extra entity."
- "Remove the subtitles" (many times, on different screens).
- "Remove it. It is already obvious that the key is saved."
- "No subtitles."
- "One more thing about MCP — the expanded view is missing an Edit button."
- "Semantics failure: editing must REPLACE the current section with a form, not render it below."
- "Do not add a new row for this button; it fits to the right of the Transport section."
- "The description belongs next to the name, not at the very bottom."
- "Add top spacing so the speaker caption aligns with the FIRST row of chat options on the right."
- "Almost perfect. But not dots — make the dashed line 2 px strokes."
- "Make it full page width."
- "Deletion should not be that easy. Put a red button in the edit panel, to the right of the rest."
- "Be more polite please!"
- "What is this unhealthy love for comboboxes? Make a proper, pleasant choice."
- "You did the wrong thing! Roll it back! Access level must be separate for each MCP server, no
  more and no less."

When in doubt, choose the more minimalist option and remove an entity rather than add one.
