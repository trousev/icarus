# AGENTS.md

## Scope

The project is being rewritten in Rust. Unless a request says otherwise, it is about the
Rust rewrite (`rust-rewrite/`), not the legacy TypeScript implementation.

## Access levels

Every panel endpoint and screen has an access level. The level is stored in `app_user.role` and
enforced in `rust-rewrite/crates/icarus/src/access.rs`:

- `guest` — no access: the panel shows the refusal screen, and chat and admin endpoints answer
  403. Only reading the profile (and `/api/health`) stays open, so the panel can read the level
  and render the screen.
- `user` — their own chats; may read the lists of people and groups.
- `admin` — everything, including groups, membership and other people's levels.

Before adding a feature, decide which level may use it and enforce it on the server with
`access::member` / `access::admin` (or an explicit `Access` comparison). If the answer is not
obvious, ask the user: "who should have which access level for this feature?" Hiding a control in
the panel is not a permission.

- `PATCH /api/users/{id}` is the only way to change a level, and it is administrator-only.
- Impersonation (`POST /api/impersonation/{id}`) is administrator-only. The middleware honors the
  cookie only when the real person is an administrator and makes every handler see the target,
  including `/api` and `/v1`, so the target's level and ownership apply; stopping needs no identity
  so a guest can leave the view.
- The development config pins the local profile: `panel.devUser` requires `panel.devRole`
  (`guest`, `user` or `admin`), and the service re-applies it on every request.
- The OpenAI-compatible `/v1` entry resolves identity as panel identity header, then
  `x-icarus-user-id`, then `panel.devUser`, and requires at least `user` access for a named
  person; only a request with no identity at all keeps the legacy `anonymous` fallback (own
  conversations only). Its separate bearer `api_key` check stays.

## Plugins and AI behaviour

AI behaviour is a plugin, not a special case in the service: a Rust crate with a manifest, a
`Plugin` implementation and declared capabilities, compiled into the installation through
`rust-rewrite/crates/pluginset`. The host owns the prompt, the tool bridge, model roles, events,
jobs, migrations and the panel routes. The engine keeps identity, transport, chats, people, groups,
providers and the panel shell.

- Writing one: `rust-rewrite/docs/writing-plugins.md` — crate skeleton, capabilities, each API,
  pages, pi extensions, testing, checklist.
- **No plugin without evals**: `rust-rewrite/docs/evals.md` — a labelled dataset in
  `rust-rewrite/evals/<id>/` (10–20 conversations) and a green
  `./script/evals --plugin <id>`. Evals are local, not CI; a plugin is not ready until they pass.
  Non-AI read-only inspector plugins (no prompt, tools, extension, model or settings; e.g.
  `context`) are exempt and verified by exact-fidelity integration tests instead.
- The design and its decisions (D1–D17): `rust-rewrite/docs/plugins.md`.
- The examples: `rust-rewrite/crates/plugins/*` (clock, titles, personas, websearch, memory, recall,
  artifact, context).

Tests that must stay green when the host or a plugin changes: `cargo test -p icarus --test plugins`
(needs `DATABASE_URL`, or `./script/test`), and `ICARUS_DOCKER_TESTS=1 cargo test -p icarus --test
pi_bridge` after `./script/pi-image` for the real pi container.

## Working on the panel

"The new design" always means `~/src/icarus/design/index.html`: the single static page that is the
reference for how the panel should look and read. It lives outside this repository and is edited by
hand, so read it before changing anything visual.

The panel is a wasm bundle (`rust-rewrite/crates/panel`), built into `crates/panel/dist` and
embedded into the service binary at compile time. There is no hot reload of its own, so pick the
build that matches the question:

- `./script/server` builds the release bundle (1.2 MB of WASM, 458 KB on the wire): looks, behavior
  and real timings — this is what people see.
- `./script/server --debug` serves the debug bundle (~62 MB, a second or two of a blank page per
  reload) with readable names, panic messages and Leptos warnings; use it when the console has to
  explain something. Those warnings exist only in debug builds (`debug_assertions`).
- In a worktree always run the service on its own port: `./script/server --port <port>`. Port 8080
  and `~/.icarus/data` belong to the main checkout; the first start on a port copies that data
  directory into `~/.icarus/data-<port>` (own database, shared master key). `trunk serve` proxies to
  `127.0.0.1:8080`, so its live loop is the main checkout's.
- Tight loop: keep the service running and start `cd crates/panel && trunk serve` — it rebuilds on
  save, listens on `:5173` and proxies `/api` and `/v1` to the service on `:8080`.
- The bundle is embedded into the service at compile time, so after a panel change the service
  needs `./script/panel --release` (or the next `./script/server`) before it serves the new one.
- `cd crates/panel && cargo test` covers the pure logic (routing, markdown, titles, the stream
  folding, the catalog); `./script/lint` adds formatting, clippy for the wasm target and the
  translation check.
- Text goes through `tr()`/`trp()`/`trn()` with string literals, in English; the Russian catalog is
  `crates/panel/locales/ru.json`. A signal read outside a `view!` closure or an effect has to be
  `get_untracked()` — `tr()` picks that itself — or Leptos warns about a read outside a tracking
  context.

## Builds

Every Rust build is capped: `jobs = 2` in `rust-rewrite/.cargo/config.toml` and the 3 GB cgroup
`./script/limit` adds, which `./script/lint`, `./script/test`, `./script/panel`, `./script/server`
and `./script/bundle` use. Parallel worktrees build at once, and an uncapped build takes the
machine down with it; the agent sandbox gives pi and all its children 4 GB, so the build cap
leaves 1 GB for pi. A bare `cargo build` keeps the jobs limit but not the cgroup — wrap it when
it is a full workspace build: `./script/limit cargo build --release`.

### Global build queue

All Rust builds on this machine share one queue. The `cargo`, `rustc` and `cargo-clippy` commands
on `PATH` are local wrappers around `/usr/bin/cargo`, `/usr/bin/rustc` and `/usr/bin/cargo-clippy`
that take one exclusive `flock` on `${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/agent-build.lock`.
Every build-like cargo subcommand (`build`, `test`, `check`, `clippy`, `bench`, `doc`, `install`,
`clean`, `rustc`, `package`, `publish`, `update`, `run`) and a direct `rustc` or `cargo-clippy`
waits for that lock, across every worktree and every agent. Quick read-only commands
(`--version`, `metadata`, `locate-project`, `fmt`, ...) are not locked.

`cargo run`, `cargo test` and `cargo bench` hold the lock only for the build step and release it
before running the binary or tests; doc tests (`--doc`) stay fully locked. The wrappers export
`AGENT_BUILD_LOCK_HELD=1` to their children so nested cargo/rustc calls do not deadlock — never
set that marker yourself. While the shared sccache server is running, the wrappers also set
`RUSTC_WRAPPER=sccache` so compiled crates are reused across worktrees.

Waiting is normal. A cold build or several agents ahead in the queue can keep a command blocked
for minutes without output; it is queued, not hung, and it sleeps in userspace without using CPU
or disk. Do not kill it, retry it, start a parallel build, or wrap it in a background job with
polling. Run the build as one foreground command with enough timeout and let it wait its turn.
Do not chain a build and a run in one shell invocation with a fixed timeout — startup time is
unpredictable and can hit the tool timeout while waiting for the build lock.

## Language

The project language is English: code, identifiers, comments, doc comments, test names,
documentation, and commit messages are written in English, even when the conversation with
the user is in Russian or another language.

Russian is allowed only in localization content and product text: locale files, the RU half
of the bilingual UI dictionary (`packages/service/src/control/strings.ts`), and the persona
with its embedded prompts (`icarus.md`).

Do not add Russian comments, identifiers, or test names anywhere else. If you edit a file
that still has Russian comments, translate the ones in the lines you touch; do not start a
repo-wide translation as part of an unrelated change.
