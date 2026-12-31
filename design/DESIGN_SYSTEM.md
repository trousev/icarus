# Icarus design system

This is the Icarus design system. This file, [`VISUALS.md`](VISUALS.md),
[`ARCHITECTURE.md`](ARCHITECTURE.md) and the existing panel components are the working sources
of truth.
Where the current panel deviates from this system, that is a bug to fix (tracked as an issue),
not a new design rule. Reuse the tokens, patterns and components already present in
`crates/panel/`.

## 1. Visual identity

- Calm, warm, paper-like light theme and a dark variant sharing the same accent and geometry
  (`data-theme="light" | "dark"`, with a theme switch in the profile menu). The first visit
  follows `prefers-color-scheme` without storing it; an explicit switch choice is saved in
  `localStorage["icarus-theme"]`.
- Large rounding (`24px` base), flat surfaces, no nested cards, no decorative dividers, no
  explanatory microcopy.
- One content column: the chat column is `780px`; every screen (settings, memory, admin, plugin
  page) uses it.
- Typography mixes a serif reading face, a mono for metadata/code and a system UI face for
  controls.

### Tokens

Light (`:root`):

| Token | Value | Use |
|---|---|---|
| `--bg` | `#ffffff` | page/main background |
| `--surface` | `#fbf8f3` | sidebar, bubbles, fields, cards with a role |
| `--surface-strong` | `color-mix(in srgb, var(--ink) 5%, var(--surface))` | subtle emphasis |
| `--ink` | `#16130f` | primary text and borders on focus |
| `--muted` | `#6b645b` | secondary text, metadata, placeholders |
| `--border` | `#e7e0d6` | 1 px borders and row dividers |
| `--accent` | `#ff8a00` | primary action, marks, focus accents |
| `--accent-ink` | `#16130f` | text on accent |
| `--hover` | `color-mix(in srgb, var(--ink) 5%, var(--bg))` | hover/selected background |
| `--shadow-soft` | `0 1px 2px color-mix(in srgb, var(--ink) 7%, transparent), 0 18px 40px color-mix(in srgb, var(--ink) 7%, transparent)` | menus, dialogs, drawer |
| `--radius` | `24px` | base rounding for buttons, fields, menus, bubbles, panels |
| `--content-w` | `780px` | shared content column |
| `--sidebar-w` | `288px` | desktop sidebar |
| `--ease` | `cubic-bezier(.2, .7, .3, 1)` | transitions |

Dark (`[data-theme="dark"]`):

| Token | Value |
|---|---|
| `--bg` | `#16130f` |
| `--surface` | `color-mix(in srgb, #fbf8f3 7%, #16130f)` |
| `--surface-strong` | `color-mix(in srgb, #fbf8f3 13%, #16130f)` |
| `--ink` | `#fbf8f3` |
| `--muted` | `color-mix(in srgb, #fbf8f3 62%, #16130f)` |
| `--border` | `color-mix(in srgb, #fbf8f3 16%, #16130f)` |
| `--accent` | `#ff8a00` |
| `--accent-ink` | `#16130f` |
| `--hover` | `color-mix(in srgb, #fbf8f3 8%, #16130f)` |
| `--shadow-soft` | `0 1px 2px color-mix(in srgb, #16130f 40%, transparent), 0 22px 50px color-mix(in srgb, #16130f 55%, transparent)` |

`color-scheme` follows the active theme (`light` / `dark`). Theme choice defaults to
`prefers-color-scheme` and persists across reloads. Every component must use the tokens so both
themes remain legible, including plugin pages, dialogs, menus, lightbox and toasts.

Both themes also define semantic tokens (`--danger`, `--ok`, `--warn`, `--info`), context chart
colors (`--chart-*`), `--scrim` and `--shadow-modal`, so every screen stays legible without
hardcoded light-only colors. Use the tokens above instead of raw colors.

Other base rules: `::selection` uses 30% accent over background; `:focus-visible` is a 2 px ink
outline with 2 px offset and 4 px radius; scrollbars are thin 6 px pills in 32% ink (50% on hover),
no arrow buttons, transparent track; `.sr-only` is the standard visually-hidden utility.

### Typography

| Token | Value | Use |
|---|---|---|
| `--font-display` | `"Fraunces", ui-serif, Georgia, "Times New Roman", serif` | screen titles, hero headings |
| `--font-body` | `"Source Serif 4", ui-serif, Georgia, "Times New Roman", serif` | chat answers, descriptions |
| `--font-mono` | `"JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, monospace` | kickers, metadata, hashes, code |
| `--font-ui` | `system-ui, -apple-system, "Segoe UI", "Helvetica Neue", Arial, sans-serif` | buttons, rows, fields, labels |

Rules:
- One heading family (`--font-display`, currently Fraunces with Georgia fallback) and one weight;
  do not mix serif faces for Cyrillic/Latin.
- Kickers are mono 10.5 px, uppercase, `letter-spacing: .09em`, muted, no explanatory subtitle
  under them unless it is data.
- Screen titles are display 500 with tight tracking (`letter-spacing: -.02em`), one line where
  possible; long titles truncate instead of wrapping.
- Chat body: 16.5 px / 1.7, max-width 66 ch, `overflow-wrap: anywhere`; user messages sit in a
  surface bubble with 12 px 16 px padding and 24 px radius, max `min(82%, 580px)`.
- Markdown: headings 28/22/18.5/16.5 px; code in mono with a subtle surface; tables scroll
  horizontally inside their own wrapper, never the page.

## 2. Layout and shell

- Desktop shell: CSS grid `var(--sidebar-w) minmax(0, 1fr)`, full viewport height (`100dvh`).
- Sidebar: surface background, 1 px right border, flex column. Header has the brand mark + name and
  a 34x34 round icon button. "New chat" is a full-width accent pill (radius 24). Chat/resource list
  scrolls in the middle; account/profile is anchored at the bottom.
- Resizable side panels: the sidebar, workspace files panel, artifact chat/history panel and
  history panels have a thin invisible drag handle on their edge (visible on hover/focus/drag,
  keyboard arrows, double-click/Home resets) and remember their width per panel in
  `localStorage`. Side panels have no fixed maximum width: they grow until the webchat keeps at
  least 400 px. The workspace files panel also has a horizontal split handle between the file tree
  and the preview (remembered in `localStorage`, keyboard Up/Down, double-click/Home resets).
  Side-panel handles are hidden where a panel becomes a mobile drawer or stacked column.
- Main: flex column, `--bg`; the thread scrolls, composer is fixed at the bottom. Thread and
  composer inner containers are `max-width: var(--content-w); margin: 0 auto`.
- Thread padding: `clamp(20px, 4vw, 40px) 20px 28px`; composer padding `14px 20px 18px`.
- Welcome/empty chat: centered mark, display heading, hero composer, 3-column suggestion cards
  (`repeat(3, minmax(0, 1fr))`, 12 px gap) that stack to one column at 720 px.
- Collapsing: on desktop (`min-width: 861px`) the sidebar collapses to a `0` grid column, the
  sidebar slides out and a floating 38x38 menu button appears (top 12, left 12, z-index 20). On
  mobile (`max-width: 860px`) the sidebar is a fixed drawer `min(86vw, 320px)` with a scrim
  (`ink 42%`), the menu button is fixed/visible, and main is full width.
- Admin/settings/plugin pages use `.admin` padding
  `clamp(24px, 5vw, 56px) clamp(20px, 5vw, 48px) 64px` with `.admin-inner` at `--content-w`.
- Avoid horizontal page scroll at 375 px: at narrow widths reduce padding to 16 px, stack
  header/summary rows, make controls full width, truncate long titles, keep tables inside their own
  scroll container.

### Breakpoints

- `<= 860px`: mobile drawer, single-column main, reduced thread/composer padding.
- `<= 720px`: suggestions become one column; admin padding 24/16/48; user bubble max-width 88%.
- `<= 640px`, `<= 560px`, `<= 520px`, `<= 400px`: screen-specific compactions (persona rows,
  context/memory layouts, welcome heading 30 px). Prefer the shared 860/720 rules and only add a
  narrower rule when a real overlap requires it.
- `@media (hover: none)`: hover-only actions (delete, three dots, avatar clear) become visible.
- `@media (prefers-reduced-motion: reduce)`: transitions/animations reduced to near-zero, no hover
  transforms.

## 3. Components and states

### Buttons and icon actions

- Primary accent button: radius 24, UI font 600, 14 px, dark accent-ink text, hover mixes 88%
  accent with ink, active translates 1 px down.
- Secondary/ghost row actions: transparent background, 1 px transparent border, hover uses `--bg`
  or `--border`; icon buttons 34x34 (or 30x30 in dense rows) with radius 24 and 17 px icon.
- Hover-only actions appear on hover; visible always on touch.
- Destructive actions are red text/button (`#b23a1f`) placed on the right of the edit panel/row,
  never a bare cross in the list as the only way to delete.

### Fields and custom controls

- Inputs/selects/comboboxes: 44 px height, 1 px border, `--border`, radius 24, background `--bg` or
  `--surface`, 14 px UI text. Focus/open border becomes `--ink`; focus ring is a soft 3 px ink mix
  or the global focus-visible outline.
- Custom combobox: search icon at left, input text, rotating chevron at right; menu is absolute
  below with 6 px gap, radius 24, `--bg`, soft shadow, max-height `min(264px, 60vh)`, scrollable,
  options 8 px 10 px with 12 px radius, hover `--hover`, selected check in accent. Long lists
  (users, models, timezones, chats) always have search; the search field can be sticky at the top
  of the menu. No unstyled native `<select>` controls: a native control counts as a custom
  control only after a heavy restyle that removes its default appearance and matches the Icarus
  height/border/rounding/chevron (the share dialog's `.share-select` is such a heavily restyled
  native select).
- Small choices (2–4 options: access level, language, status) use a segmented control with the
  selected segment filled, not a dropdown.
- Checkbox/multi-select lists use the same row rhythm as member lists; checkboxes start the row.
- Text areas grow with content up to a max height and scroll; the composer box is 8 px 8 px 8 px
  16 px, 1 px border, radius 24, surface background, with the 40x40 send button on the right.

### Lists, rows and tables

- Flat row lists are the default. A settings row is `padding: 18px 0`, grid gap 10, title in UI
  600 13.5 px, optional description in body 13 px muted; no card, no border, no divider unless the
  row is part of a bordered table.
- Bordered list/table block: 1 px border, radius 24, surface background, `overflow: hidden`; rows
  are 12 px 16 px with 1 px dividers; only the outer block is rounded.
- Admin navigation rows: full-width button, radius 24, transparent border, active/hover uses `--bg`
  + `--border`; nested items are collapsible headers with a chevron, not radio rows.
- Record tables: flat, header muted mono/UI text, row hover/selected background, checkbox at the
  start, bulk actions in a fixed header/panel that never shifts row layout. Long cell text
  truncates with ellipsis; inline detail opens below the row when needed.
- Member/user rows: 30 px round avatar (groups use rounded-square 24 radius), name in UI 600,
  secondary detail muted, hover actions at the right.

### Chat and AI surfaces

- Message feed: column gap 26 px; assistant messages start left with a 26 px round avatar, name
  and mono timestamp; user messages align right with a surface bubble. Message action errors
  replace the answer in place with a polite error box (`#b23a1f` border/text mix, surface tint).
- Thinking and tools: one compact table/group, collapsible header in small muted text; a tool row
  has a status icon (spinner running, cross error, no mark for success). A subagent is also a tool
  row with indented nested tool rows, independently collapsible. Avoid separate bubbles per tool
  and jumping rows when status changes.
- Attachments: square 1:1 tiles in a wrapping row; images use `object-fit: cover` and open a
  lightbox (dimmed backdrop, prev/next, keyboard, Esc/backdrop close); files show icon + name +
  size. The composer has an attach button and a drop overlay.
- Artifact/document views: same 780 px column, display title, actions as round icon buttons in a
  right-side toolbar; discussion panel is a side column with a resizer, chat/history tabs as a
  segmented/pill control.
- Memory/skills/context/plugins pages: flat list/table with a searchable header, a segmented or
  combobox scope selector, inline expandable detail/preview, copy icon buttons, and history in a
  side panel/tab with restore confirmation. No separate nested navigation panel; use the shared
  section navigation.
- Statuses: chat dot solid orange for selected/unread, pulsing for working; provider/priority tags
  only when they carry meaning; status pill for health/overall state; loading uses height-stable
  skeletons rather than jumping spinners.

### Overlays, menus, dialogs

- Menus/comboboxes use `--bg` or `--surface`, 1 px border, radius 24 and `--shadow-soft`;
  modal dialogs use the same border/radius with a deeper shadow (for example the share dialog's
  `0 24px 80px` ink mix).
- Modal overlay: fixed inset, centered panel, backdrop `ink 42%`; dialogs are not nested cards.
- Share dialog: header with title and round close button; owner/member rows; role/scope controls
  are compact custom selects/segmented controls; a heavily restyled native select such as
  `.share-select` counts as custom; "general access" block with icon, copy and scope/role
  controls; link row with copy button and toast; permissions for owner/editor/viewer are
  reflected in available controls.
- Toasts are short and polite; errors are human-readable without blame or invented facts.

## 4. Copy and localization

- UI strings are English in code via `tr()` / `trp()` / `trn()`; Russian lives in
  `crates/panel/locales/ru.json`. Never hardcode a Russian string in a component or a test outside
  the locale catalog.
- Headings are the entity/action name; no kicker + subtitle unless the subtitle is data.
- No explanatory text under fields/headings; no "soon" placeholder unless the product explicitly
  wants an empty state (and then make it honest).
- Errors are polite, specific and actionable. Never invent metrics or fake status text.
- Respect plural forms via `trn` and the catalog groups; formatting of counts/sizes/units uses the
  existing helpers in the panel kit.

## 5. Panel implementation map

- Tokens/styles live in `crates/panel/styles.css`; the panel kit is
  `crates/panel/kit` (`tr/trp/trn`, parts, icons, transport, chat conversation).
- Plugin pages are crates in `crates/panel/plugins/<name>` and use only the kit and
  existing styles; add a page style block next to similar plugin styles rather than a new design
  language.
- Shared controls/patterns already exist for: settings rows, comboboxes, member/admin rows,
  dialogs/share, history side panels, chat/tool rows, memory tables, context/memory/skills
  pages, service status. Search the panel first and reuse the class names/tokens.
- Before calling a screen done, verify it against `VISUALS.md` and the checklist below, in the
  browser at desktop and 375 px.

## 6. Handover checklist

- [ ] Uses the shared tokens, fonts and 24 px radius; no new palette or rounded-card hierarchy.
- [ ] Content sits in the 780 px column; screen padding follows admin/thread rules.
- [ ] No extra panels, toolbars, divider lines, gray setting cards, badges or subtitles.
- [ ] Forms: 44 px custom or heavily restyled controls, searchable combobox for long lists,
      segmented for 2–4 choices, edit in place, add at the tail, dangerous action confirmed in
      the editor.
- [ ] Nothing jumps or clips: hover/active states, long words, icons, appearing buttons, table
      columns; all icons from one family with tooltips where needed.
- [ ] Loading, empty, error and disabled states exist and are polite/localized.
- [ ] At 375 px: no horizontal page scroll, header clears the floating menu button, touch targets
      usable, tables scroll internally.
- [ ] `prefers-reduced-motion` and hover-less touch devices are handled.
- [ ] Both light and dark themes remain legible using tokens only; no hardcoded light/dark
      colors that bypass the token set.
