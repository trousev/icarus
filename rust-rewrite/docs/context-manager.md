# Context manager (`context`): design

> Status: implemented. A read-only visual debugger of the starting system prompt:
> parts, contributing plugin, characters / approximate tokens. No chats are sent, no model is
> called, and report assembly mutates neither the database nor the workspace.

## 1. Product and scope

- **Plugin id:** `context` (crate `icarus-plugin-context`); **name:** `Context manager`.
- **Description:** "Inspects the assembled system prompt: its parts, sources and approximate token cost."
- **Page:** `context`, page and heading title **`System prompt`** (navigation title may also be
  `System prompt`), `PageDef::user("context")` — minimum `Access::User`.
- **Capabilities:** `Ui`, `PromptInspect` (new, section 3), `Objects` (readable chat list). It declares
  **no** `Prompt`, `Tools`, `PiExtension`, `Session`, `Settings`, `Schema`, `Model` or `Events`, so it
  contributes nothing to the prompt it measures, has no migrations, and does not change
  `prompt_hash` when enabled.
- **Who sees what:** a signed-in person inspects the prompt they would get, optionally for a chat
  they can read (own or shared, any role). Administrators may read any chat by `chatId`, mirroring
  `/api/prompt/preview`; the UI does **not** surface other people's chats. There is no user picker:
  an administrator inspects another person's default prompt via impersonation, which the middleware
  already resolves into the caller. Guests get the panel refusal screen; the route returns 403.
- **Read-only invariant:** inspection never sends, opens, creates or mutates a chat, and never
  writes DB rows or workspace files. `Call.read_only` (section 3.1) makes prompt assembly honor this.

## 2. What is measured

Primary subject: exactly `Session.prompt` / `Prompt::render()` — the string pi receives, including
the `## Tools` section with its tool collections shown at their visibility level
(`brief` / `normal` / `described` / `full`). `hash` is
the same FNV-1a-64 hex value as `Session.prompt_hash`. `Session.context` (the per-turn `Now: …` tail),
attachments and other volatile turn text are outside the measurement.

Metrics on exact text slices: `chars` = Unicode scalar count (`text.chars().count()`), exact;
`tokensEstimate` = `ceil(chars / 4)` for any text, schema, part, source, total or prompt, **approximate
only** (UI always shows "~"; not a tokenizer, not used for exact accounting); `percent` = exact
`chars / totalPromptChars`, computed by the panel, never from tokens; `hash` = `Prompt::hash()`. No
`words` metric is emitted anywhere.

**Exact partition.** The host renderer is the single source of both string and blocks:
`Prompt::render_blocks()` is an exact byte-preserving refactor of `render()`, and concatenating its
leaf `text` values in order yields `render()` byte for byte. There are **no synthetic heading
blocks** and no `heading` kind. Structural group headings (`## Context`, `## Tools`, `## Rules`),
`### title` lines and inter-block separators belong to real section/tool blocks:

- Parts in rendered order: `soul`, `context`, `tools`, `rules`.
- Each surviving section is a `kind: "section"` block owned by its **source plugin**
  (`section.source`); the engine language rule is owned by `engine`. Each tool collection is a
  `kind: "collection"` block owned by its plugin (or `engine` for the built-in `Tools` collection).
- The `## …\n` heading of a part is a prefix on the first block of that part; the intra-part `\n`
  joining a following section/collection is a prefix on that following block (or equivalently a suffix on
  the preceding one, chosen once and tested); a section's `### title` and trimmed body stay together
  in its block. The `\n\n` separator between surviving top-level blocks is a trailing suffix on the
  previous block; the last block has no trailing separator. No character is unassigned.
- Empty/whitespace cases preserve current `render()` exactly: whitespace-only soul bodies produce no
  soul block and are filtered; an empty title omits `### …`; empty bodies still participate in the
  current newline join and may leave a trailing newline inside a part; a context/rules part with
  only empty sections keeps its structural heading text attached to the real section block; no
  sections means no part block. Tests cover empty body, empty title, empty soul, and only-empty
  context/rules.
- Tool order is never changed. Group the report's sources by `(part, source)` preserving first
  appearance order, **not adjacent-only** (a plugin's Rust tools and extension tools can be
  non-adjacent); collection blocks stay in their original render order and exact slices. The canonical
  concatenation invariant is defined on `render_blocks()` order; the report renders the blocks once,
  concatenates them for the prompt text and hash, and aggregates those same slices.

**Tool schemas are separate, non-prompt context cost.** Non-null schemas (`Session.tool_defs`) are
shown in a separate `toolSchemas` section and are **not** in the prompt total. Extension tools have
a null schema and appear in the Tools part but not in `toolSchemas`. Each schema is compact JSON
(`serde_json::to_string`) with its own `chars` / approximate tokens; the total is the sum of compact
schema chars and `ceil(total_chars / 4)` tokens.

## 3. Backend architecture and SDK extension

The context plugin is a thin HTTP shell; prompt assembly and rendering stay in the host.

### 3.1 `icarus-plugin-api` changes

1. `call.rs`: add `pub read_only: bool` to `Call`. Host `call_index` and the evals surface
   constructors default it to `false`; only inspection prompt assembly sets it `true`. `call_index`
   takes the flag and skips creating the plugin `Files` directory when `read_only` is true.
2. `prompt.rs`: add `pub source: &'static str` to `Section`; constructors initialize `""`, the host
   stamps the returning plugin's id after the capability check, and `language_rule` sets
   `"engine"`. `Prompt::hash` stays text-only, unaffected by `source`.
3. `manifest.rs`: add `Capability::PromptInspect` (host label `"promptInspect"`, add the panel
   capability tag and localization if needed); bump `ABI` to 2.
4. Add report types in `report.rs`, re-exported from the crate root (`Serialize`,
   `rename_all = "camelCase"`, no `words`, no heading kind):
```rust
pub struct RenderedBlock { pub id: String, pub part: &'static str, pub source: &'static str, pub kind: &'static str /* section|tool */, pub title: String, pub text: String }
pub struct PromptReport { pub hash: String, pub prompt: String, pub chars: usize, pub tokens_estimate: usize, pub parts: Vec<PartReport>, pub tool_schemas: ToolSchemaCost }
pub struct PartReport { pub key: &'static str /* soul|context|tools|rules */, pub chars: usize, pub tokens_estimate: usize, pub sources: Vec<SourceReport> }
pub struct SourceReport { pub id: &'static str, pub name: String /* manifest name or "System" */, pub kind: &'static str /* plugin|engine */, pub chars: usize, pub tokens_estimate: usize, pub blocks: Vec<BlockReport> }
pub struct BlockReport { pub id: String, pub kind: &'static str, pub title: String, pub text: String, pub chars: usize, pub tokens_estimate: usize }
pub struct ToolSchemaCost { pub chars: usize, pub tokens_estimate: usize, pub tools: Vec<ToolSchemaReport> }
pub struct ToolSchemaReport { pub name: String, pub source: &'static str, pub schema: String, pub chars: usize, pub tokens_estimate: usize }
```

All parent `chars` equal child sums; every `tokensEstimate` is `ceil(chars / 4)` on its own chars.
`Prompt::render_blocks()` returns ordered `RenderedBlock`s; `Prompt::render()` concatenates their
`text`, keeping the existing expected strings identical. `Prompt::render_blocks()` and the report
both use the same complete-prompt helper; `Host::prompt` keeps its existing signature and semantics
(no extension catalog added there) and existing tests unchanged.

### 3.2 Read-only prompt assembly

Extract a shared host complete-prompt helper used by both `session()` and `prompt_report()`,
parameterized by `read_only`: `session` passes `false`, report inspection passes `true`. The helper
assembles base sections with `call_index(..., read_only)`, stamps sources after capability checks,
adds extension tools with the same order/dedupe semantics as `session()`, and returns the complete
prompt. Plugin `prompt()` implementations that mutate state must respect `call.read_only`:

- **Artifact:** `prompt()` must not call `materialize()` when `call.read_only`; it predicts
  whether `materialize()` would succeed from the workspace and file entries (without reading,
  rewriting, removing or creating workspace files) and emits the same opening/fallback text.
- **Memory:** `recent()` skips `touch_ids` when `call.read_only` (this also covers recall, whose
  prompt calls `recent()`).

Secret settings and `Secrets::get` also use a non-auditing peek path during inspection: the same
values resolve, but `api_key` last-use columns and `key_use` rows stay untouched (a real session
still audits). No other prompt path writes; the integration test verifies no DB or workspace
mutation during a report.
### 3.3 `route.rs`

Add to `RouteEnv` (the plugin crate calls it with no identity bypass):
```rust
async fn prompt_report(&self, call: &Call, chat_id: Option<uuid::Uuid>) -> Result<PromptReport, RouteError>;
async fn prompt_chat(&self, call: &Call, chat_id: Option<uuid::Uuid>) -> Result<Option<ChatRef>, RouteError>;
```

The host implementation requires `call.plugin` to be enabled and to declare
`Capability::PromptInspect`; requires `call.user` to be `Some` and `call.access >= Access::User`;
resolves the optional chat via `engine.chat`; permits it when the caller is the owner, is
`Access::Admin`, or `call.objects.role("chat", id)` is `Some`; otherwise returns the same 404
`"chat not found"` for missing and forbidden (no existence leak). `prompt_chat` is the metadata
companion that performs the same check and returns the selected chat (or `None`). `prompt_report`
uses the shared complete-prompt helper once with `read_only: true`, so hash, prompt text and
extension tools match `session()` exactly. `objects.chats(200)` returns only the caller's own and
shared readable chats (not every chat for admins), and the context route further filters that list
to chats with a visible panel `chat` item so hidden artifact chats never appear in the selector.

**Why `RouteEnv` rather than `HostApi`:** `RouteEnv` already owns route identity and headers, and
this is a page read scoped to a caller and optional chat. `HostApi` would expose inspection to
plugins without the capability. Keep a `HostApi` counterpart only if a plugin later needs it.
### 3.4 Plugin crate and route JSON

`crates/plugins/context`: `Context` struct with the manifest above, `pages()` and `router()` with
`GET /report` mounted at `/api/plugins/context/data`. Handler: `env.call("context", &headers)` +
`require_page(Access::User)`; parse `chatId` manually (absent → `None`, malformed UUID → 400 JSON
`{"error": …}`, not axum's default rejection); `call.objects.chats(200)`; `env.prompt_report(&call,
chat_id)`. Errors: guest / plugin off → 403 / 404 from `env.call`; missing or forbidden chat → 404;
bad UUID → 400; other failures → 500 `{"error": …}`.
```json
{ "chat": { "id": "uuid", "title": "Title or null", "ownerId": "uuid" },
  "chats": [ { "id": "uuid", "title": "Title or null" } ],
  "hash": "0123456789abcdef", "prompt": "…exact rendered prompt…", "chars": 1234, "tokensEstimate": 309,
  "parts": [ { "key": "context", "chars": 420, "tokensEstimate": 105, "sources": [
    { "id": "memory", "name": "Memory", "kind": "plugin", "chars": 300, "tokensEstimate": 75,
      "blocks": [ { "id": "context:memory:0", "kind": "section", "title": "Memory", "text": "### Memory\n…", "chars": 300, "tokensEstimate": 75 } ] },
    { "id": "engine", "name": "System", "kind": "engine", "chars": 120, "tokensEstimate": 30, "blocks": [ /* real section blocks */ ] } ] } ],
  "toolSchemas": { "chars": 456, "tokensEstimate": 114,
    "tools": [ { "name": "search_memory", "source": "memory", "schema": "{\"type\":\"object\"}", "chars": 456, "tokensEstimate": 114 } ] } }
```

`chat` is null when no chat is selected. `chats` includes only own and shared readable chats with a
visible panel `chat` item (hidden artifact chats are filtered out); admins do not get other users'
chats in the selector. The report's `prompt` is exposed and used by the full
prompt copy action (no dead field).

## 4. Panel UI

Follow issue 359 and `~/src/icarus/design/index.html`: calm, 780 px content column, 24 px radius,
flat rows with 1 px dividers and rounded first/last row, no gray cards, no explanatory subtitles,
custom controls, one heading font, reserved heights so loading/chat switching do not jump. New
crate `crates/panel/plugins/context`; `.context-*` styles in `crates/panel/styles.css`; static text
via `tr()`/`trn()` with Russian in `crates/panel/locales/ru.json`. Use `trn` pluralization
(`1 character` / `N characters`), space-grouped thousands, one-decimal percents and `<0.1%` for
non-zero tiny shares; zero total shows `0` chars/tokens, `—` percent, and an empty bar track.

1. **Header.** Title `System prompt` left; normal 44 px custom chat combobox right (wraps on
   mobile). Beneath it a summary data line: `12 480 characters` · `~3 120 tokens`, a copy-full-prompt
   icon button (copies `report.prompt`), and a muted monospace hash copy-on-click (8-char prefix,
   full value in tooltip/`aria-label`, copies full hash). No extra toolbar. Copy feedback swaps
   `CopyIcon` → `CheckIcon` in place in a reserved slot with `aria-label`/tooltip, so nothing shifts.
2. **Chat selector.** Normal 44 px custom searchable combobox with chevron/menu, Up/Down/Enter/
   Escape, `aria-expanded`/`role=listbox`, pinned `Default prompt`, null-title fallback (e.g.
   `Untitled chat`), loading/disabled state while a request is in flight, and a localized no-results
   state. It lists only the route's filtered `chats` (visible panel chats among `objects.chats(200)`):
   own + shared for everyone; hidden artifact chats and other users' chats never appear. A chat selected by `chatId` may be inspected by an admin via the endpoint, but
   the UI never surfaces others. Selection is in-memory, not in the URL; reload returns to
   `Default prompt`. Request generation counters ignore stale responses.
3. **Composition bar.** Purely visual and non-interactive (segments are not clickable), one
   full-width 8 px rounded stacked bar, one segment per non-empty Part, width by exact `chars`,
   restrained palette with color-vision-safe differentiation (distinct luminance/tints and/or
   patterns/dots) and accessible segment descriptions. Each Part row carries a small matching color
   swatch/dot so bar ↔ row mapping is immediate; no legend.
4. **Drill-down table.** Flat rows, no heading rows, no `Section`/`Tool` kind text badge:
   - Part row: button semantics, chevron, localized part name, right-aligned chars and percent,
     `aria-expanded`, Enter/Space toggle; all parts default collapsed.
   - Source row (indent 20 px): localized manifest name or localized `System` for `engine`, chars,
     percent, chevron; expands blocks. No duplicate source rows.
   - Block row (indent 40 px): title and size. No synthetic heading rows. Click selects and shows one
     inline detail row directly below it; click again closes; selecting another moves the preview
     (single selection). Detail header: exact chars / approximate tokens and one copy icon (copies
     exact block text); below, full text in monospace `<pre>` (`white-space: pre-wrap`,
     `overflow-wrap: anywhere`, `max-height: 320px`, scroll). Text comes in the report; no lazy
     fetch. Part/source/schema expansion persists across chat switch; block selection resets on chat
     switch.
5. **Tool schemas.** Separate collapsible flat section below the prompt table, default collapsed;
   summary row title `Tool schemas` with a small muted inline cue `outside prompt`, plus chars and
   approximate tokens. Expanded rows show name, source, schema chars; selecting shows the schema
   pretty-printed for display (measured chars remain compact JSON) in the same `<pre>` with a copy
   action (copies the exact compact schema). Totals sum compact schema chars.

**States/responsive.** Initial load shows a height-stable skeleton (summary/bar/rows). On chat
switch keep the previous report visible, dimmed/pending, with no height jump and a request
generation counter; reset block selection. Empty prompt shows one flat row `The system prompt is
empty.` (hide the combobox if there are no chats). Errors are polite and localized; map HTTP 403/404
to localized copy and offer `Default prompt` reset + Retry, using a new status-aware panel-kit GET
helper (`http::get_with_status` or equivalent returning status + message) instead of string
matching. At **375 px**: 16 px padding, header/summary wrap vertically, combobox full width, 44 px
row touch targets, indents 12/24 px, titles truncate with ellipsis, detail `<pre>` max-height 240 px,
no horizontal page scroll.

## 5. Testing and verification

- **Service integration** (`crates/icarus/tests/context.rs` or `tests/plugins.rs`, via `Fixture`):
  enable `context` with memory/personas/clock/artifact fixtures and assert:
  1. **No mutation:** before/after report snapshots show no new/updated/deleted DB rows and no
     added/removed/rewritten workspace files (in particular artifact materialize and memory touch
     do not run under `read_only`); no model calls.
  2. **Exact fidelity:** `report.prompt == session.prompt`, `report.hash == session.prompt_hash`;
     concatenated leaf block texts in `render_blocks()` order equal `report.prompt` byte for byte;
     recursive chars sums equal parent/total; all token estimates follow `ceil(chars / 4)`; every
     block slice matches its chars; no `words` field.
  3. **Sources/grouping:** persona soul/rules → `personas`, memory → `memory`, language rule →
     `engine`, extension tool line → extension owner; a non-adjacent Rust + extension tool from one
     plugin merges into one source group without changing tool order; `context` never appears;
     `toolSchemas` excludes null-schema extension tools and totals compact schema chars.
  4. **Empty cases:** empty body, empty title, empty soul, and only-empty context/rules render and
     partition identically to current `render()`.
  5. **Chats/permissions:** chat-specific persona changes only that chat's report soul; `chats`
     returns own+shared only (admin does not get others); own/shared/admin-by-id allow; other's chat
     404, guest 403, plugin off 404, bad UUID 400 JSON; missing/forbidden chat share the same 404.
  6. **No perturbation:** enabling `context` leaves `session.prompt`/`prompt_hash`/tools unchanged.
- **Panel pure-logic tests:** fixture deserialization, percent/format/plural helpers, zero total,
  hierarchy flattening/order, expansion persistence and selection reset, chat search/pinned default/
  no-results, schema pretty display vs compact measurement, exact sum guards.
- **Evals policy exemption:** this plugin has no AI behaviour (no prompt, tools, extension, model,
  settings or AI surface), so the "no plugin without evals" rule has no model behaviour to judge
  and a conversational dataset would be fake. Record the explicit exemption in `docs/evals.md`, the
  `docs/writing-plugins.md` checklist, and the `AGENTS.md` line: non-AI read-only inspector plugins
  are exempt and verified by exact-fidelity integration tests instead. Do not create
  `evals/context/`.
- **Lint/build:** `./script/lint`; panel logic tests; service tests (`./script/test` or
  `DATABASE_URL=… cargo test -p icarus --test context`); `./script/panel --release`.
- **Browser check** (Chrome DevTools, `./script/server --port <port>`): initial skeleton/loading,
  dimmed chat switch, expand/collapse persistence, block selection reset/copy, chat search/selection,
  tool schemas, error/empty states, 375 px; save screenshots under `docs/screenshots/context-manager/`
  (desktop default, expanded + selected block, tool schemas, chat menu, 375 px).

## 6. Implementation plan

1. **SDK/host:** `Call.read_only`, `Section.source` + stamping, `PromptInspect` + capability label, `ABI` 2, `report.rs` types/re-exports; exact `render_blocks()`; read-only dispatch in artifact/memory; shared read-only complete-prompt helper for session/report while `Host::prompt` semantics/tests stay unchanged; `RouteEnv::prompt_report` permission/chat checks; readable-only `objects.chats(200)`.
2. **Context plugin:** `crates/plugins/context` (`Cargo.toml`, `src/lib.rs`) with manifest, page, router, manual query parsing; wire into root `Cargo.toml` members, `crates/pluginset/Cargo.toml` + `install()`. No schema/migrations.
3. **Panel:** new `crates/panel/plugins/context` crate; wire panel `Cargo.toml` members/deps and `crates/panel/plugins` `Cargo.toml`/`pages()`; add `http::get_with_status` in the panel kit, `.context-*` styles, English strings and `ru.json` entries, capability tag/localization.
4. **Tests/policy:** integration tests (including no-mutation/exact-fidelity), panel logic tests, evals exemption edits in `docs/evals.md`, `docs/writing-plugins.md` and `AGENTS.md`; run lint/tests/panel build.
5. **Verification:** run on a free port, browser-debug flow, save screenshots; update this doc if implementation details differ.
