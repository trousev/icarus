# Icarus architecture: the rules a request must respect

This is the short architecture brief for feasibility, design and review. The full sources are
`AGENTS.md`, `rust-rewrite/docs/plugins.md` (decisions D1–D19), `rust-rewrite/docs/writing-plugins.md`
and `rust-rewrite/docs/evals.md`. If a request contradicts this file, the request is changed, not
the architecture. This file states the target architecture: known implementation gaps are tracked
as GitHub issues and fixed, never rewritten into rules.

## Scope

- The project is the Rust rewrite under `rust-rewrite/`. Legacy TypeScript is not the default target
  unless the request explicitly says so.
- The product is a self-hosted assistant service (`icarus`): chats, people/groups, providers,
  plugins, panel, pi containers, Telegram and the OpenAI-compatible `/v1` entry.

## The plugin boundary (D10)

- **AI behaviour is a plugin. The engine is plumbing.** Plugin: persona, memory, titles, search,
  MCP, tool guards, subagents, channel rules, clock. Engine: authentication and access, router and
  panel shell, DB and core migrations, pi lifecycle/RPC, key vault, plugin host, providers, chats,
  folders, people, groups, keys, panel.
- Operational test: if disabling it breaks identity, transport or the session lifecycle, it is
  engine. Everything else AI-shaped is a plugin.
- One plugin = one Rust crate with a `Manifest` (`id`, name, description, version, `abi`,
  `requires`, `capabilities`) and a `Plugin` implementation. It is compiled in through
  `rust-rewrite/crates/pluginset`; there are no dynamic libraries, no hot reload of Rust plugins, no
  marketplace and no sandbox for trusted plugin code.
- **Capabilities are permissions.** Every returned item is checked against declared capabilities at
  startup; the host refuses a mismatch. Doors on `Call` exist only for declared capabilities.
- **Activation is global** (D8): one administrator page switches a plugin for the whole
  installation. Per-person/per-group choices are scoped *settings*, not activations. Requirements
  are a closure; a plugin cannot be switched off while an enabled plugin needs it.
- **Migrations run for every compiled plugin, on or off** (D9). Plugin data lives in its own
  `plugin_<id>` schema; foreign keys into the engine are allowed, writes into engine tables are
  not; the engine never reads plugin tables. Removing a plugin leaves its schema and data.
- Settings are declared (`text`, `bool`, `select`, `secret`), resolved user -> group -> install.
  Secrets go to the vault under the plugin's door, never into `jsonb`.

## Chat, objects and access

- A **chat** is a conversation; a **panel item** is a row in the sidebar (D19). A chat can be hidden
  from the sidebar and rendered by a plugin; an item can be a plugin object (`artifact.html`) with
  its own kind, icon and host plugin.
- Every panel endpoint and screen has an access level stored in `app_user.role` and enforced on the
  server in `rust-rewrite/crates/icarus/src/access.rs`: `guest` (no access; profile and
  `/api/health` only), `user` (own chats; lists of people/groups), `admin` (everything, including
  groups, membership and other people's levels).
- Enforce with `access::member` / `access::admin` (or an explicit `Access` comparison) in the
  handler. Hiding a control in the panel is not a permission.
- `PATCH /api/users/{id}` and impersonation are administrator-only. Impersonation makes every
  handler see the target, so the target's level and ownership apply across the panel API, `/v1`
  and channels; starting/stopping impersonation always sees the real person, and stopping needs no
  identity.
- Dev config pins the local profile: `panel.devUser` requires `panel.devRole` (`guest`, `user`,
  `admin`), re-applied on every request.
- Object sharing (chats, artifacts, future objects) uses the shared `object_access` model with
  roles `owner` / `editor` / `viewer`, subjects `user` / `group` / `registered` / `anonymous`,
  plus general access `restricted` / `members` / `public`. A user-specific `left` row excludes
  that person from every grant (including group and general access) until the owner shares the
  object with them again; `/archive` on someone else's chat records it. Owner grants are created with the
  object; the owner cannot be removed or demoted; anonymous access is explicit public sharing,
  never an implicit fallback.
- The OpenAI-compatible `/v1` entry is a separate API surface with its own authentication
  (configured bearer `api_key`, when present). It must resolve identity consistently with the
  rest of the service — including impersonation — and enforce the target's ownership and access
  on every call; never assume panel middleware automatically covers it.

## Prompt, models, tools, events and jobs

- **The host assembles the prompt in Rust** (D1): Soul (persona/empty), Context, Tools, Rules
  (engine language rule first). Only deterministic, stable text goes into the system prompt
  (`Prompt(Soul|Context|Rules)`); volatile things (moment, attachments, fresh recall) go into the
  per-turn block appended to the last user message, which requires the separate `Context`
  capability. Identical prefix across turns preserves provider cache.
- Prompt delivery is snapshotted into `session.json` at start and refreshed per run only when its
  hash changed (D5); the stock pi bridge returns `{systemPrompt}` every run and adds the host's
  tools next to pi's built-in ones.
- Plugins never talk to providers directly or see keys. They ask the engine for a **model role**:
  the installation has `main`, `cheap`, `embedding` and `transcription` roles (D6, D11), and the
  plugin `Model` capability exposes all of them (completion, embeddings and transcription). A
  role that is not configured fails clearly; it is never a reason to bypass the engine. One-shot
  requests are `Role::Cheap` when a short/background job; structured output uses `.schema(...)`,
  with a prompt-only/correction/deterministic fallback where the provider may reject it.
- Tools are Rust handlers (or pi extensions declared by a plugin) with `min_access`; names are
  globally unique. `ToolOut::error` is returned to the model, not a crash. Long work belongs in
  `Jobs` and `Events`, because pi's tool `execute` blocks the turn (D2, D18).
- Events run after the turn in a spawned task, in dependency order; failures are logged and never
  fail the turn. Jobs are periodic or on-demand, single-flight, logged to `job_run`, and shown on
  the engine-owned **Maintenance** screen.
- The bridge uses a unix socket with a per-chat token (D15). Plugin page data lives at
  `/api/plugins/<id>/data/...`, separate from the engine's `/api/plugins/<id>` routes (D16).
- A plugin page is a Leptos crate under `crates/panel/plugins/<name>` using the shared panel kit
  (D3). The service declares only `PageDef { id, min_access }`; the panel renders enabled pages the
  person may see, and the server enforces the same access independently.

## AI behaviour and evals

- **No plugin ships without evals** (a new plugin, or a change to an existing plugin's prompt,
  tools, extension, settings or other AI surface): a labelled dataset in
  `rust-rewrite/evals/<plugin>/dataset.json` (10–20 conversations, three bands: negative, implicit,
  explicit; multi-turn; behaviour-changing settings; checkable labels) and a green
  `rust-rewrite/script/evals --plugin <id>`.
- Evals are local, real-model and non-deterministic; they are not CI. The local agent runs them and
  records the result. Flaky failures must be rerun and reported honestly, not hidden.
- **Exemption:** non-AI, read-only inspector plugins with no prompt, tools, extension, model or
  settings (for example `context`) have no conversational behaviour to judge. They are verified by
  exact-fidelity integration tests instead; do not create a fake dataset for them.
- Unit/integration tests prove wiring; evals prove the model does the right thing with the AI
  surface. Both are required where applicable.
- Rules that must stay green when the host or a plugin changes: `cargo test -p icarus --test plugins`
  (with `DATABASE_URL` or `./script/test`), and Docker-backed `pi_bridge` when the bridge/pi path
  changes.

## Testing, builds and repository rules

- Every Rust build is capped: `jobs = 2` in `rust-rewrite/.cargo/config.toml` and the 3 GB cgroup
  from `rust-rewrite/script/limit`, used by `script/lint`, `script/test`, `script/panel`,
  `script/server` and `script/bundle`. The agent sandbox gives pi and all its children 4 GB, so
  the cap leaves 1 GB for pi. A bare workspace build belongs under `./script/limit`.
- Run Rust commands from `rust-rewrite/` unless a command explicitly names the root. Root `script/`
  is the legacy TypeScript tooling; `rust-rewrite/script/` is the rewrite.
- Panel logic is pure Rust tests (`cd rust-rewrite/crates/panel && cargo test`); panel bundle is
  embedded into the service at compile time, so a panel change needs
  `./script/panel --release` (or the next `./script/server`) before the service serves it.
- On a worktree, always run the service on its own port: `./script/server --port <port>`. Port 8080
  and `~/.icarus/data` belong to the main checkout; the first start on a port copies data into
  `~/.icarus/data-<port>`.
- Text goes through `tr()`/`trp()`/`trn()` with English string literals; the Russian catalog is
  `crates/panel/locales/ru.json`. The project language is English everywhere else: code, comments,
  docs, tests, commit messages, prompts. Russian is allowed only in localization content and the
  persona's embedded prompts.
- Design work follows `design/DESIGN_SYSTEM.md` and `design/VISUALS.md`; there is no runtime
  dependency on an external HTML mockup.

## Scope and feasibility heuristics

- Prefer narrowing to what is genuinely missing: audit existing code, plugins, settings, routes and
  design before accepting a request. "Already done", "reject" and "half of this exists" are valid
  outcomes.
- Prefer existing mechanisms: a declared plugin setting over a new config file; a plugin capability
  over a new host special case; an existing object/share/history mechanism over a parallel one; an
  existing panel component/token over a new visual entity.
- Do not add configuration for a product decision that has one reasonable default unless the user
  asks for it; do not add a new entity when an existing one can carry the behaviour.
- Decide and state the access level for every new endpoint/screen before implementing it. If the
  answer is a real product trade-off, ask; otherwise choose the least-privilege level that fits
  and enforce it on the server.
- Do not accept a proposed design that contradicts these rules just because it was requested:
  produce an adjusted request (scope, architecture, access, design) or reject it with reasons.
