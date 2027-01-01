# Plugins: the design, and what was built

> Status: **implemented**. Seven example plugins are compiled into this installation and every
> capability below is exercised end to end — including one run of a real pi 1.8.0 container with
> the stock bridge calling a plugin's tool. How to run the evidence: [Running it](#running-it).
> Decisions taken in the interview are marked **D1–D19**; the log is at the end.
> Writing a plugin: [`writing-plugins.md`](writing-plugins.md) is the developer guide
> (crate skeleton, each capability, pages, pi extensions, testing). The artifact system, with
> screenshots: [`artifacts/README.md`](artifacts/README.md).

## In one page

- A plugin is a Rust crate with a manifest (`id`, `name`, `description`, version, `requires`,
  `capabilities`) and a small trait; the host owns everything cross-cutting.
- A **chat** is a conversation; a **panel item** is a row in the left panel. They are different
  entities: a chat may be hidden from the sidebar and rendered by a plugin wherever it likes, and
  an item may be a plugin object (`artifact.html`) that is not a chat at all.
- The installation picks its plugins in `pluginset`; the administrator switches them globally in
  the panel. That page is the only switch: the config file knows nothing about plugins.
- By declared capability a plugin gets its own PostgreSQL schema, a typed API to engine objects,
  prompt sections, tools whose handlers run in the service, one-shot model calls by role, events,
  jobs, settings, panel pages and pi extensions. The host refuses anything a plugin did not declare.
- The service assembles the prompt in Rust; one stock pi extension snapshots it per session,
  refreshes it when its hash changes, and bridges tool calls back over a unix socket.
- Migrations run for every compiled plugin, on (or off) alike: switching one off stops its
  behaviour, never takes its tables away. There are no per-person plugin switches: group and
  person choices are scoped *settings*.

## Why now

In the legacy TypeScript every AI mechanic is a different kind of thing: a pi extension copied
into the container by glob (`workspace.ts:477-481`) with no manifest, toggle or ordering; a panel
section hardcoded in `SECTIONS` plus a route regex plus two string dictionaries
(`control/index.ts:125-158,590-595`); a service-side special case (`http/title.ts`, `mcp/*`);
whole-prompt replacement by whichever extension loads first (`persona.ts:4-6`). This rewrite made
the plugin the only unit of AI behaviour: one crate, a manifest, a small trait, and a host that
owns everything cross-cutting.

## The boundary

**A plugin is AI behaviour. The engine is plumbing (D10).** Engine: authentication and access, the
router and panel shell, the DB connection and core migrations, the pi lifecycle and RPC, the key
vault, the plugin host, and — this round's line — providers, chats, folders, people, groups,
keys and the panel itself. Plugin: persona, memory, titles, personalities, MCP, search, tool
guards, channel rules.

The test is operational: if disabling it breaks identity, transport or the session lifecycle, it
is engine. Existing features move only when a plugin replaces them.

## Shape

One dependency direction, and the same layout on both sides of the wire:

```
crates/icarus-core             wire contract: access levels, panel types, setting descriptors
crates/icarus-plugin-api       the SDK: Manifest, Plugin, Call, Tool, Section, PageDef, Db, Objects, Model
crates/icarus-plugin-host      the host: registry, activation, migrations, prompt, tools, sessions
crates/plugins/<name>          one crate per plugin (service side)
crates/pluginset               the installation's choice: Cargo.toml + one install() function
crates/icarus                  the service: builds the host, mounts its routes
crates/panel/kit               what every panel screen needs: tr/trp/trn, parts, icons, transport
crates/panel/plugins/<name>    one crate per plugin page (Leptos)
crates/panel/plugins           the panel's set of pages, exactly like pluginset
crates/panel                   the panel itself: re-exports the kit, renders the sets
```

`pluginset` is what "an installation chooses its plugins" means in a compile-time world: the
administrator edits one `Cargo.toml` and one list of lines. No `dylib`, no ABI drift, and
cross-plugin calls stay Rust calls.

```rust
// crates/pluginset/src/lib.rs
pub fn install() -> Vec<Box<dyn Plugin>> {
    vec![
        Box::new(icarus_plugin_clock::Clock),
        Box::new(icarus_plugin_titles::Titles),
        Box::new(icarus_plugin_personas::Personas),
        Box::new(icarus_plugin_websearch::WebSearch),
        Box::new(icarus_plugin_memory::Memory),
        Box::new(icarus_plugin_recall::Recall::new()), // requires = ["memory"]
    ]
}
```

Compiled-in but switched off is still migrated and still in the binary: the admin switches
behaviour, not code. Toggling stays a database write.

## The contract

```rust
pub struct Manifest {
    pub id: &'static str,            // "memory": schema, routes, settings, vault door
    pub name: &'static str,
    pub description: &'static str,   // one sentence for the panel's plugin list
    pub version: &'static str,
    pub abi: u32,                    // icarus_plugin_api::ABI
    pub requires: &'static [&'static str],
    pub capabilities: &'static [Capability],
}

#[async_trait]
pub trait Plugin: Send + Sync + 'static {
    fn manifest(&self) -> &'static Manifest;
    fn migrations(&self) -> Vec<Migration> { vec![] }
    fn api(&self) -> Option<&dyn Any> { None }        // typed API for dependents
    async fn start(&self, _: Arc<dyn HostApi>) -> Result<()> { Ok(()) }
    async fn prompt(&self, _: &Call) -> Vec<Section> { vec![] }
    fn tools(&self) -> Vec<Tool> { vec![] }
    fn pages(&self) -> Vec<PageDef> { vec![] }
    fn router(&self) -> Option<Router<RouteHost>> { None }
    fn jobs(&self) -> Vec<Job> { vec![] }
    fn extensions(&self) -> Vec<Extension> { vec![] }
    fn settings(&self) -> Vec<SettingDef> { vec![] }
    async fn event(&self, _: &Event, _: &Call) -> Result<()> { Ok(()) }
}
```

Everything is defaulted, so a trivial plugin is a struct and a manifest. Every returned item is
checked against the declared capabilities at startup — `Registry::build` refuses the installation
with "plugin `sneaky` returns tools without the Tools capability". Tool names are global and
unique across plugins; page and job names are too.

`Call` is the only way a plugin touches the world. It is **owned**, not borrowed: events and jobs
run after the request that caused them, in a spawned task, so it has to outlive the handler.

```rust
#[derive(Clone)]
pub struct Call {
    pub plugin: &'static str,
    pub user: Option<UserRef>,      // None for install-wide jobs
    pub access: Access,
    pub chat: Option<ChatRef>,
    pub db: Db,                     // the connection and this plugin's schema
    pub objects: Arc<dyn Objects>,  // chats, folders, people, groups — access-filtered
    pub settings: Arc<Settings>,    // already resolved
    pub files: Option<PathBuf>,     // data_dir/plugins/<id>, if declared
    pub secrets: Option<Arc<dyn Secrets>>, // this plugin's vault door
    pub model: Option<Arc<dyn Model>>,     // one-shot completions, if declared
}
```

The doors are `Option` and are filled only for declared capabilities, so asking for a door that
was never declared is a bug the plugin author sees immediately.

### Capabilities

| Capability | Grants | First user here |
|---|---|---|
| `Schema` | a schema of its own, with migrations | memory |
| `Objects` | the engine API: chats, folders, people, groups | titles, personas |
| `Turns` | schedule run chats: create a hidden read-only chat as an owner and run a turn in it | artifact |
| `Delivery` | direct Telegram messages and local files to the caller or people who share a group with them | messaging |
| `Files` | `data_dir/plugins/<id>` and nothing else | — |
| `Secrets` | named doors in the vault, audited as today | websearch |
| `Settings` | declared settings, install/group/user scoped | titles, websearch, personas |
| `Prompt(Soul)` | the identity part of the system prompt | personas |
| `Prompt(Context)` | stable context: memory rules, channel notes | memory, recall |
| `Prompt(Rules)` | trailing rules: output format, character | personas |
| `Tools` | tools and their handlers | titles, memory, websearch |
| `Commands` | slash commands in the palette and Telegram, handled by the plugin | — |
| `Model` | one-shot completions by role (`main`, `cheap`), embeddings by `embedding` and speech-to-text by `transcription` | titles, memory |
| `Events` | `turn.settled`, `chat.created`, `chat.titled`, `person.created`, `model_role.changed` | titles, memory |
| `Jobs` | periodic or on-demand work, single-flight, a run log on Maintenance | memory |
| `Ui` | pages in "AI capabilities", and their routes | personas, memory |
| `PluginApi` | a typed API other plugins may call | memory (`recall` uses it) |
| `PiExtension` | a TypeScript extension shipped into the container | generic API (no bundled plugin needs it today) |
| `Interactions` | link prompts with a cancel action in the conversation's channel | MCP (sign-in in Telegram) |

`Prompt(Soul)` and `Tools` are deliberately separate: a tool-only plugin and a voice-only plugin
are different products and should not ask for each other's privileges. `Model` is separate too:
titles need a cheap completion and memory needs embeddings, which is not the same right as
speaking to the user's chat.

### Data (D4)

Each plugin owns one PostgreSQL schema, `plugin_<id>`. Its entities live in its own crate with
`#[sea_orm(schema_name = "plugin_memory")]`; foreign keys into the engine are allowed, writes into
engine tables are not, and the engine never reads plugin tables:

```sql
-- crates/plugins/memory/src/lib.rs, a Migration
create extension if not exists vector with schema public;
create table memory_entry (
    id uuid primary key,
    owner_id uuid not null references app_user(id) on delete cascade,
    group_id uuid references app_group(id) on delete cascade,
    scope text not null,
    section text not null,
    text text not null,
    embedding vector,
    embedding_dim integer,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    last_used_at timestamptz
)
```

Migrations are SQL strings (`Migration::new("0003_create_memory_entry", sql)`) applied by the host inside
one transaction with `search_path` set to the plugin's schema, so `public.chat` still resolves and
unqualified names mean the plugin's own tables. Records are namespaced (`memory__0003_create_memory_entry`) and live in the host's own
`plugin_migrations` table: the engine's `seaql_migrations` stays the engine's, because sea-orm
refuses to start when it finds a version there that its own list does not know. Removing a plugin
from `pluginset` leaves its schema and its rows: the data outlives the code. The host's own two
tables (`plugin_state`, `plugin_setting`) are deployed the same way, under `host__…` names.

Honesty: a linked crate can always open a second connection. Isolation is about *shape* — one
owner, one namespace, one `DROP SCHEMA … CASCADE` to clean up — not about sandboxing hostile code.
Plugins are trusted code, as migrations are today.

`Objects` is a typed layer over what `repo.rs` already does, in plugin terms rather than SeaORM
models: `create_chat`, `chat`, `chats(filter)`, `history`, `rename_chat`, `set_folder`, `set_item_folder`,
`set_pinned`, `folders`, `create_folder`, `create_item`, `item`, `rename_item`, `touch_item`, `users`, `groups`, `members`,
`own`, `role`, `roles`, `access`, `grant`, `revoke`, `set_general`. The implementation reuses the
caller's `Access`: a person's plugin renames their own chat and gets `None` for someone else's,
exactly like `chat_api` today. Acting as the service is only possible
for install-scoped jobs, and that path is explicit (`user: None`).

`create_chat(title, visible)` is how a plugin owns a conversation. `visible: false` creates a
chat that never enters the sidebar; its `ChatRef` is the whole handle, and the panel's
`Conversation` component renders it anywhere (the artifact plugin renders it beside the
artifact). `create_item(kind, title, icon, chat)` is the other half: a row in the panel whose
`kind` is namespaced by the plugin (`artifact.html`), whose `icon` is the SVG the sidebar shows,
and whose `chat` is an optional hidden conversation. The host stores the plugin id on the item, so
the panel asks exactly that plugin to render the object.

### Settings and secrets

Most plugins need a switch, not a table. One engine table
`plugin_setting(plugin_id, scope_kind, scope_id, key, value jsonb)` with a
`UNIQUE NULLS NOT DISTINCT` key; the plugin declares keys, scopes and kinds (`text`, `bool`,
`select`, `secret`). Precedence is user → group → install, resolved on every `Call`. So
"tone X for group Y" is one declared setting when there is one choice per scope:

```rust
SettingDef::select("tone", "Tone", &TONES, "").per_group()
```

`secret` values never land in `jsonb`: they go to the vault under the plugin's feature
(`Feature::Plugin(id)`; `api_key.feature` was already a string), already audited. The websearch
example reads each provider's key through `Call::secrets`; the journal shows `used_by = websearch`,
and its page shows the last four characters without decrypting anything.
Writing is scope-checked: an administrator writes anything, a person writes their own scope only;
`GET/PUT /api/plugins/{id}/settings` is the panel's door.

## The prompt manager (D1, D5, D7)

The prompt is the product and it had no owner. The host assembles it in Rust:

1. **Soul** — empty until a persona applies (D7): pi's default prompt is a coding-assistant
   prompt and Icarus must not inherit it, so the soul is replaced rather than appended to.
   `personas` contributes through `Prompt(Soul)` and replaces the soul whole.
2. **Context** — memory rules, channel, workspace: sorted by plugin dependency order, then by a
   declared `order`.
3. **Tools** — generated from the enabled tool set (name + description), so a tool cannot be
   missing from the prompt or described twice. This is what keeps the agent working while the soul
   is empty.
4. **Rules** — output, channel and safety rules. The language rule is the engine's and comes first:
   the language is already a profile setting (D12).

**Delivery (D5).** Before `docker run` the service writes the assembled prompt, its hash, the tool
set, the volatile context and the tool declarations into `/agent/session.json`; the bridge reads
that at load, so the first turn needs no call and a dead service still gets a working prompt. From
`before_agent_start`, once per run, the bridge calls `POST /internal/turn` with the hash it has and
gets `{promptHash, prompt?, tools, context, toolDefs}`: the prompt is present only when the hash
changed. The bridge returns `{systemPrompt}` every run regardless, because otherwise pi falls back
to its own default prompt (`types.d.ts:1125-1129`); it adds `tools` to pi's active set with
`pi.setActiveTools` (`types.d.ts:1291`) — the host's tools join pi's builtin ones (`bash`, `read`,
`write`, `edit`, `grep`…), and only a name the host itself declared on an earlier run can leave
the set, so switching a plugin off still withdraws its tool. It registers newly declared tools, and
its `context` hook appends the volatile block to the last user message (`types.d.ts:679-691`).

**Why this keeps the cache.** Only deterministic, stable text goes into the system prompt;
volatile things (the moment, attachments) go into the tail of the last user message, which changes
anyway. Identical text across turns means an identical prefix, so the provider cache is untouched.
The legacy reached the same conclusion from a measurement: `ICARUS_LANGUAGE` as a separate message,
`TIME_INSTRUCTION` without a date, date and time in the clock's per-turn `context`. The hash is what
lets the prompt change only when it genuinely changed: a persona switch takes effect on the
next turn, not on a container restart.

`GET /api/prompt/preview?chatId=…` renders it for the administrator, and every assembled prompt is
logged at `debug` with a content hash.

The extension API was verified against pi **1.8.0** — the tag the image is built from — before
anything was written: `before_agent_start` returning `{systemPrompt}`, `context`, `setActiveTools`,
`registerTool`, and `Type.Unsafe`-style plain JSON Schema for parameters all behave as used here.

## Model roles (D6)

Plugins that need a short model call (AI titles, memory search) do not talk to a provider
themselves. The installation has *roles*: `main` is what pi talks to, `cheap` is the model for
one-shot calls, `embedding` names the model that turns text into vectors and `transcription` the one
that turns voice into text. A role is a provider, one
of its models and a thinking effort, chosen independently of the provider list, in
`model_role(role, provider_slug → ai_provider, model, effort)`. `pi.rs` starts containers from the
`main` role with its provider, model and effort; `GET /api/providers/roles` reads the roles and `PUT
/api/providers/roles/{role}` sets one (`providerSlug`, `model`, `effort`).

`Model` in the `Call` is then `complete(role, request) -> String`,
`embed(texts) -> Vec<Vec<f32>>` and `transcribe(TranscriptionRequest) -> String` — the plugin asks
the engine for a one-shot, vectors or a transcript and never sees a provider, a URL or a key (D11),
audited like a key read with the plugin as the module. Transport: a direct OpenAI-compatible HTTP
client for the OpenAI-shaped kinds (openai, deepseek, mistral, openrouter, deepinfra, custom); the
role's effort is sent as `reasoning_effort` unless it is `off`. Transcription uses the same
OpenAI-compatible `/audio/transcriptions` multipart request as the Telegram voice path, returns a
clear error when the `transcription` role is unset, and refuses dialects the service does not
speak. For a dialect the service does not speak (anthropic, google) the answer is a
clear "the service does not speak the `anthropic` dialect yet" error instead of a half-implemented
translation. A missing `cheap` role falls back to `main`, so an installation that never chose a
cheap model still gets titles.

## Tools and the bridge (D2)

A tool is a Rust function in the service with typed arguments and the same `Call`:

```rust
Tool::write("rename_chat", "Name the current chat from what it is about")
    .min_access(Access::User)
    .schema(schema_of::<RenameArgs>())          // schemars → plain JSON Schema
    .handle(|args: RenameArgs, call| async move {
        call.objects.rename_chat(call.chat_id()?, &args.title).await?;
        Ok(ToolOut::text(format!("The chat is now called “{}”.", args.title)))
    })
```

The bridge registers the tools declared in `session.json` at load, and any newly declared one on
each turn — so switching a plugin on takes effect on the next turn without a container restart. A
pi extension's own tools (registered in TypeScript) are declared in the plugin's `Extension::tools`
and join the same active set, next to pi's builtin tools. Every tool declaration says whether it
is `ReadOnly` or `Writes` (`Tool::read`/`Tool::write`); a private conversation gets only read-only
tools, and the host also refuses write tools server-side.

**Tool collections.** Tools are grouped into collections, one per plugin with tools and one per
MCP server. A collection carries a name, a description and a visibility level (`brief`, `normal`,
`described`, `full`). The prompt renders every collection once in the Tools section; `Context`
never repeats tool descriptions. The Tools section starts with the built-in **Tools** collection
(`get_tools` and `get_tool_schema`), which replaces the old MCP `mcp_tools`/`mcp_call` pair:
`get_tools(collection_name)` returns the collection at `described` level, and
`get_tool_schema(tool_name)` reveals one tool's schema. MCP servers are `brief` collections with
their tools exposed under `mcp__<server>__<tool>` names, so they are ordinary callable tools in
the same framework as plugin tools. Plugins choose their level with `Plugin::tool_visibility`
(default `normal`).

**Reachability, and why a unix socket.** The bridge talks to the service over its own unix socket,
`data/bridge.sock`, mounted at `/tmp/icarus-bridge.sock` in the container. Every call carries a
per-chat token, issued when the container starts and revoked when it stops. This is deliberately
not a TCP port: the service listens on loopback by default, a container cannot reach loopback, and
publishing a bridge port would expose it to the network. The socket is one file with the container's
own mount, `--read-only` still holds, and the token — not the file mode — is the permission.

**Long tools.** pi's `execute` is blocking. A tool that has to wait (a subagent, a sweep) gets a
timeout and returns a partial result; background work belongs to `Jobs` and `Events`, not to a tool
call.

pi extensions a plugin ships are handled differently: the plugin declares TS files, the service
writes them into `/agent/extensions/` and passes `-e` explicitly, in dependency order. No host
directory, no glob, no image rebuild — and the "persona overwrites an appender" class of bug
disappears because the host orders the hooks, not the filesystem. Their configuration is the
plugin's declared settings, resolved by the service and written as environment variables at session
start (D14): `ICARUS_PLUGIN_CLOCK_FORMAT=short` and one JSON object per plugin,
`ICARUS_PLUGIN_CLOCK_SETTINGS`. A pi extension reads `process.env` once at load, so a change takes
effect on the next session and needs no hot path.

## Events, jobs, UI (D3)

Events run after the turn, in a spawned task, in dependency order; a failure is logged, never fails
the turn. This is where auto-titles live. The service emits `turn.settled`
after a finished turn and `chat.created` when the panel creates a chat; `chat.titled` and
`person.created` are part of the same contract and are dispatched the same way. `model_role.changed`
is emitted by the providers endpoint when the chosen provider or model really changes; memory
listens for the `embedding` role and starts its reindex job.

Jobs are the long work. A plugin declares a period (`Job::new`/`Job::every`), an on-demand type
(`Job::on_demand`) or a schedule-driven job (`Job::scheduled`) whose `next_due` callback reads the
next instant it should run; the host sleeps until that instant, re-reads it at startup and after
every run, and wakes early on `HostApi::reschedule_job` when a plugin changes its own schedule
state. The host runs one instance of each job at a time, records every run in `job_run` (status,
start, finish, log) and exposes them on the universal **Maintenance** screen inside "AI
capabilities". That screen is engine-owned: one row per job type, the schedule is read-only, and a
job has a run button and a live log. A plugin starts a job through `HostApi::trigger_job`; memory
does that when its embedding model changes, and the job re-embeds every row whose vector came from
another model. A switched-off plugin's jobs are not listed and cannot be started, so switching it
on needs no restart.

The UI decision is Leptos components in a plugin's own UI crate. The mechanics:

- `crates/panel/kit` holds what every screen needs: `tr/trp/trn` with the catalog, `parts`, `icons`
  and the transport (`get`, `post_json`, `request_json`, `send`). The panel re-exports them; a
  plugin page imports the kit. The catalog stays the panel's one `locales/ru.json`, and the
  translation check scans the kit and the page crates too.
- `crates/panel/plugins/<name>` is a panel-workspace member with `page() -> impl IntoView`; the
  panel has a `panel-plugins` set crate listing them, exactly like `pluginset`. The service side
  declares only `PageDef { id, min_access }`, so the server stays authoritative for who may see
  what; the title and the markup live in the panel crate.
- A page fetches its own data through the kit transport from `/api/plugins/<id>/data/…`. Plugin
  routers live under `/data` because the engine owns `/api/plugins/{id}` itself (the switch and the
  settings form), and a nested service at the same prefix would swallow them. The router's state is
  `RouteHost`: a handler asks for its own `Call` (`env.call("personas", &headers)`) and the host
  refuses a guest, a disabled plugin and an unknown id in one place.
- The panel asks `GET /api/plugin-pages` for the enabled pages the signed-in person may see; the
  full `GET /api/plugins` list and its switches stay the administrator's. The server enforces the
  same access independently.
- Nav: the "AI capabilities" group (`app.rs`) has Providers, the administrator's **Plugins** row and
  one row per plugin page. The "MCP"/"Modules soon" placeholders are gone.

The cost is explicit: a plugin with a page rebuilds the panel wasm and therefore the service binary
(`./script/panel --release`), and its strings go into the one `locales/ru.json`. A plugin without a
page needs none of that. The service side stays generic only in what it *knows* (which plugins are
enabled, who may open which page), never in markup.

The Plugins admin page (D13) is the one screen the engine adds: a row per compiled plugin with its
description, the capabilities it grants, its on/off switch and, behind "Details", the tools it
contributes and its dependencies. Settings are not in the list: the switch is the only control.
Through the nav the row reaches the plugin's own page. It lives in "AI capabilities", because
"which of these exist" belongs next to "what each of them shows". The providers screen stays
native: it is engine-shaped and is where plugin pages sit beside.

## Activation (D8)

Enablement is **global**: the administrator switches a plugin for the whole installation (D8), and
`plugin_state` (`plugin_id`, `enabled`, `changed_at`, `changed_by`) is the live and only answer.
Every plugin starts off except the built-in `personas` plugin (the product's base Icarus voice is
active on a fresh installation); switching one on in the panel (D13) is a deliberate administrative
step, and there is no `config.yaml` key or environment variable that can do it instead. There is no
per-group or per-person plugin switch — that is what *settings* are for: a tone set for a group
and a search endpoint set for the installation are scoped settings of an enabled plugin, not
activations (D8).

Dependencies are a closure: turning a plugin on turns its requirements on (`recall` turns on
`memory`), and a plugin switched on after startup is started right then, so `start` is where it
resolves its requirements' APIs. Turning one off is refused while an enabled plugin needs it, with
the dependents named. A compiled-in plugin that is off contributes nothing: no section, no tools, no
handler, no page, and its routes answer 404. Its schema and data stay, because migrations run for
every compiled plugin (D9).

## The seven examples

| Example | Capabilities | What it proves |
|---|---|---|
| **clock** | `Settings`, `Context`, `Tools`, `Prompt(Rules)` | The person's saved time zone drives a per-turn `Now:` marker (date and part of day, never clock time), the exact `clock_now` tool in `iso`/`short` format and a stable time rule. No schema, no storage. |
| **folders** | `Tools`, `Objects`, `Prompt(Rules)` | The person's own sidebar folders: `list_folders`, `create_folder` and `move_to_folder` move the current chat, another chat or a panel item into a folder; `Objects::create_folder` and `Objects::set_item_folder` reuse the panel's ownership checks and personal events. |
| **messaging** | `Tools`, `Context`, `Prompt(Rules)`, `Delivery` | Explicit "send this to me / to Vitya" requests on Telegram: one `send_telegram_message` tool sends self-contained text and/or local files/images (workspace, readable attachment, artifact) to the caller or a person sharing an Icarus group. The engine enforces access, shared groups, saved Telegram chat id, local-file access, 10 files / 50 MB each / 100 MB per call limits, escaped captions and partial-upload reporting; evals cover negatives, explicit sends, multi-turn, missing files and private-chat refusal. |
| **titles** | `Tools`, `Objects`, `Events`, `Settings`, `Model` | A `rename_chat` tool the model calls, and a `turn.settled` handler that refines the engine or legacy-import placeholder (including legacy Telegram defaults and old first-line heuristic titles) from the first human message with the cheap model; manual titles, private chats and attachment-only messages stay untouched. The legacy sentinel request (`http/title.ts`) is now a tool plus an event. The OpenAI entry uses the same 34-character placeholder rule as the panel and Telegram, so `/v1` chats go through the same handler. |
| **personas** | `Schema`, `Objects`, `Prompt(Soul)`, `Prompt(Rules)`, `Ui` | Personas of its own schema assigned to nobody, one person, a group or everyone; edit rights follow the audience; a chat keeps the persona it was created with. Until one applies the soul is empty and that is a valid installation (D7). |
| **websearch** | `Schema`, `Secrets`, `Tools`, `Prompt(Rules)`, `Ui` | Search and page reading over many providers: the administrator's order and priorities in the plugin's own schema, keys in the vault, quarantines and seven-day counters, two tools and their page. |
| **memory** | `Schema`, `Objects`, `Prompt(Context)`, `Tools`, `Model`, `PluginApi`, `Ui`, `Jobs`, `Events`, `Settings` | Durable facts as collections (named topics with a mandatory one-sentence description) of records, in two scopes: personal and group. Writes (`create_collection`, `update_collection`, `add_memory`, `update_memory`, `remove_memory`) are embedded; collection names are unique per target including archived ones; a near-duplicate record stops `add_memory` with the existing record and its collection; records can move between collections in the same target. Reads have two levels: `search_memory` returns matching records grouped by collection with description, total/shown counts and a `read_more` reference to `read_collection` when records were left out; `list_collections` lists topics with counts; `read_collection` reads a whole collection (bounded at 200 records / 60,000 characters with an explicit truncation notice). The prompt encourages listing/reading whole collections for broad questions instead of trusting a few search snippets. Group writes need the person's explicit named request or continuation of a returned group record; private chats keep reads and refuse writes; `last_used_at` records the last prompt appearance and informs sweep archival order. A quiet `turn.settled` timer (30 minutes by default, per-person setting) has the cheap model review new messages, requires a verbatim quote from a person's message, rejects Icarus's advice, and writes personal collections/records only through the same paths. Migration 0010 carries sections and imported legacy files into collections and records (dropping old tables; history gains a `collection_id`) and renames the state table to `memory_sweep_state`. The daily **Sweep Memory** job merges duplicate collections, resolves contradictions and duplicate records (later updated wins, plans validated and applied atomically with `sweep` history snapshots), splits or archives records of collections over 12,000 characters (deterministic fallback archives the oldest), and archives the least recently used collections when a target exceeds 400 active ones down to 300. Archiving is `archived_at` soft delete; archived data stays in the database and the panel. The manager page shows scopes, collections (description, archived flag) and records, deletes selected records, keeps per-collection history snapshots and restores a version. The on-demand **Reindex Knowledge** job re-embeds collections and records after the embedding model changes. |
| **recall** | `Prompt(Context)`, `PluginApi`, `requires = ["memory"]` | A plugin that borrows another's API: a context section built from `memory.recent(...)` through the host, switched on with its requirement. |
| **skills** | `Schema`, `Objects`, `Tools`, `Prompt(Context)`, `Prompt(Rules)`, `Ui`, `Session` | Classic Agent Skills (`SKILL.md`) with optional UTF-8 attached files (scripts, styles, templates) stored in `files jsonb` on the skill and every version snapshot. Paths are safe relative paths (no traversal, no `SKILL.md`, no file/directory collisions; up to 32 files, 256 KiB each, 1 MiB total). Enabled skills are materialized into the agent directory as `skills/<name>/SKILL.md` plus `skills/<name>/<path>`; the same files are served read-only at `/api/plugins/skills/data/skills/{name}/files/{path}` with MIME by extension and the skill's object ACL (viewer+; the personal enabled switch controls prompt injection only). Active content gets `default-src 'none'; sandbox`. Static URLs use the current skill name, so renaming the skill changes them. Sharing an artifact that links a skill attachment requires the viewer to have access to that skill too; copying the attachment into the artifact's own files keeps the artifact self-contained. `skill_writer` creates a skill from JSON (`files` omitted on overwrite keeps existing attachments, `[]` clears them). To edit an existing skill incrementally, `fetch_skill` copies it to `/workspace/skills/<skill id>/` (`SKILL.md` plus attachments), pi edits individual files with `read`/`edit`/`write`, and `update_skill` publishes the whole working copy directory back atomically as a new version: newly added files become attachments, deleted local files remove them, symlinks and invalid paths/sizes are refused, a viewer role may fetch but not update, and a skill personally switched off is refused by both tools. The working copy carries a hidden base-version marker (accidental-staleness protection): `update_skill` refuses a stale copy after another editor changed the skill, and the marker plus all files are staged before the copy is swapped in. |
| **artifact** | `Schema`, `Objects`, `Tools`, `Prompt(Context)`, `Prompt(Rules)`, `Model`, `Ui` | A panel object (`artifact.html`) that is not a chat, its hidden chat, and the document published into the plugin's table: `list_artifacts` and `search_artifacts` find an artifact on demand (no artifact list in the prompt), and `publish_artifact`, `update_artifact` and `fetch_artifact` move it between the table and a workspace working copy edited with pi's own `read`, `edit` and `write`. A new artifact is created only on the person's explicit request; ordinary answers, tables and pictures stay in the chat. Every published version is snapshotted; a cheap one-shot model turns the diff into the change note shown in the history tab, and a restore adds a new current version without rewriting old ones. |

**Small mechanics (D12).** Ceremony follows the need, not a rule: the clock is a fine separate
plugin, while the language rule stays in the engine because the language is already a profile
setting the engine writes into the prompt. A multi-plugin crate (`core-behaviour` with several
small manifests) is allowed when one crate is all they share; nothing forces one file per switch.

## Running it

```bash
./script/server                 # service + panel on :8080; plugins are switched in the panel
./script/test                   # the service's integration tests and the panel's unit tests
./script/lint                   # formatting, clippy, translations, English-only

# the plugin system itself
DATABASE_URL=… cargo test -p icarus --test plugins

# the real thing: a pi 1.8.0 container, the bridge, a plugin tool called by the model
./script/pi-image
ICARUS_DOCKER_TESTS=1 DATABASE_URL=… cargo test -p icarus --test pi_bridge
```

`tests/plugins.rs` covers, in twenty-one tests: a capability mismatch is refused; every compiled
plugin's schema is deployed while it is switched off; the prompt is soul + context + tools + rules
with the language rule; the preview endpoint matches what pi gets; tools run in the service and a
bad token does nothing; the bridge delivers the prompt once and then only the hash; activation is a
closure and administrator-only; settings resolve user → group → install through the API; the cheap
model titles a chat and the key read is in the journal; memory stores, searches, updates and
removes, keeps personal and group scopes apart, and survives an embedding-model change by
reindexing through the Maintenance job; `recall` reads memory's API; websearch keeps its provider
keys in the vault, stores the dragged rotation and lifts a quarantine when the key changes; clock's
marker, tool and format setting follow the profile time zone and reach the container spec; a plugin page declares its level, serves its data and
answers 404 when switched off; every declared event kind reaches its handler and the service emits
`chat.created` by itself; the Maintenance API lists a job, runs it and returns its log; a job's
scheduler runs only while its plugin is switched on.

`tests/pi_bridge.rs` is the one that needs Docker: it starts a real `icarus-pi:1.8.0` container
against a mock OpenAI-compatible SSE endpoint, and asserts that the model received the assembled
system prompt and both tools (`rename_chat` and the Rust `clock_now`), that the volatile
context was appended to the last user message, that pi called the bridged tool, that the service
renamed the chat, and that the tool result came back to the model.

## What changes in the service

- `Cargo.toml`: the SDK, the host, the plugin crates and `pluginset`; `reqwest` for one-shot calls.
- `lib.rs::serve`: build the engine and the host after `db::connect`, deploy and start the plugins,
  spawn the jobs, attach the host to pi, and serve the bridge on its unix socket.
- `http.rs`: `AppState` gains `plugins: Arc<Host>`; the panel's plugin API, the `/internal` bridge
  router (socket only) and a nested service per plugin page.
- `migration/m20261212_000010_create_model_role.rs`: the `model_role` table.
- `repo.rs`: roles (`main`, `cheap`, with their effort), `model_role`, `user_groups`; the `main`
  role is what pi starts from.
- `model_client.rs`: the one-shot client and its audit.
- `plugin_engine.rs`: the service's implementation of the host's `Engine` and `Objects`.
- `plugins_api.rs`: `GET/PATCH /api/plugins`, `GET /api/plugin-pages`, `GET/PUT /api/plugins/{id}/settings`,
  `GET /api/prompt/preview`, `POST /internal/turn`, `POST /internal/tools/{name}`.
- `pi.rs`/`container.rs`: the session manifest, the plugin extension list and environment, the
  bridge socket mount and token, and `main`-role provider selection.
- `chat_api.rs`: `turn.settled` after a finished turn.
- `keys.rs`: `Feature::Plugin(id)` and `Module::Plugin(id)` — a plugin's vault door is its id.
- `providers_api.rs`: `GET /api/providers/roles` and `PUT /api/providers/roles/{role}`, separate
  from the provider list.
- `access.rs`: the signed-in person lookup moved here, so the host's engine can use it too.
- `icarus-core`: `Access` and `ProviderRole` for both sides.
- `panel`: the kit crate, the page crates and the `panel-plugins` set, `Route::Plugins` and
  `Route::PluginPage`, the Plugins screen, the nav built from `GET /api/plugin-pages`.

## Phases

1. **Host** — registry and validation, migrations, activation, prompt, tools, the bridge, the
   internal routes. Done.
2. **Settings, roles, one-shots, panel kit** — done, and `titles` is the first real user.
3. **Memory** — done: collections and records with scopes, grouped pgvector search plus full-collection reads, collection/record CRUD tools, prompt rules for contradictions and broad questions, background extraction, a daily sweep (merge, contradictions, archival limits), a manager page and evals.
4. **Personas** — done: several authored personas, an audience each, permissions, a chat picker
   and the assistant's name in the chat.
5. **Search** — done: `crates/plugins/websearch` routes search and page reading over the providers
   the administrator ordered, with priorities, quarantines and a page of its own.
6. **MCP** — done: servers as rows with one audience (`user`, `group` or `system`) and one global
   switch; the bearer token sits under the plugin's vault door and travels with the server, while an
   OAuth grant belongs to one person. HTTP servers are collections of callable tools backed by the plugin's own Rust client,
   so a missing grant holds the call while the chat shows the sign-in card; an OAuth server also
   offers a sign-out tool in its collection that clears only the caller's grant. Stdin servers go
   to pi through a generated `mcp.json` (`Session`).

**Non-goals.** Hot reload of Rust plugins, dynamic libraries, a sandbox for untrusted plugin code,
a marketplace, a second UI stack, and moving engine features (people, groups, chats, providers)
into plugins.

## What is deliberately not designed yet

A model that *writes* a persona is deferred; authoring and assigning one is what `personas` does
today. Likewise the first real MCP plugin, the memory sweep, and the title prompt itself: this document settles the host, not the products on top of it. Anthropic and Google remain
unspoken dialects for one-shot calls; pi talks to them, but a plugin's `Model` call refuses with a
clear error until the translation is worth writing.

## Decision log

| # | Decision |
|---|---|
| D1 | The prompt is assembled in Rust by the host, not by a pi extension. |
| D2 | Tools live in the service; one stock pi extension bridges them over HTTP. |
| D3 | A plugin page is a Leptos crate in the panel workspace, rendered through a shared panel kit. |
| D4 | One PostgreSQL schema per plugin, `plugin_<id>`, with foreign keys into the engine allowed. |
| D5 | The prompt is snapshotted into `session.json` at start and refreshed per run only when its hash changed. |
| D6 | The installation gains model roles (`main`, `cheap`) with a provider, model and thinking effort; `pi.rs` starts from `main`, plugins ask for `cheap`. |
| D7 | The soul is empty until a persona applies; the prompt is still tool catalog + context + rules. |
| D8 | Plugin activation is global; group- and person-level choices are scoped *settings*, not activations. |
| D9 | Migrations run for every compiled plugin, so toggling never leaves a plugin without its schema. |
| D10 | Strict boundary: AI behaviour is a plugin; providers, chats, folders, people, groups, keys, panel stay engine. |
| D11 | One-shot model calls go through the `Model` capability; the engine owns the transport and the key. |
| D12 | Ceremony follows the need: the clock is a plugin, the language rule stays in the engine. |
| D13 | Plugins are switched on one administrator page inside "AI capabilities", beside per-plugin pages. |
| D14 | A plugin's pi extension reads its settings as environment variables fixed at session start. |
| D15 | The bridge talks over a unix socket mounted into the container, with a per-chat token: no published port, no loopback problem. |
| D16 | Plugin page data lives at `/api/plugins/<id>/data/…`, separate from the engine's own `/api/plugins/<id>` so neither can shadow the other. |
| D17 | `Call` is owned and cloned per call, so events and jobs can outlive the request that caused them. |
| D18 | Background jobs are a plugin declaration and an engine screen: plugins register types and trigger them, the host owns runs, status and logs. Maintenance lists one row per type; its schedule is read-only. |
| D19 | A chat and a panel item are different entities. A chat can be hidden from the sidebar and rendered by a plugin; an item can be a plugin object with its own kind, icon and host plugin. |
