# Writing a plugin

A plugin is one Rust crate that adds AI behaviour to Icarus: prompt sections, tools, event
handlers, jobs, settings, a page, a pi extension. The host owns everything cross-cutting
(registry, activation, migrations, the prompt, the tool bridge, the panel routes); a plugin
declares what it needs and gets exactly that.

This guide is for plugin authors. The design, the reasoning and the decisions are in
[`plugins.md`](plugins.md); the working examples are `crates/plugins/*`.

## First: should this be a plugin?

If disabling it would break identity, transport or the session lifecycle, it is the engine.
Everything AI-shaped is a plugin: personas, memory, titles, search, MCP, tool
guards, channel rules. Providers, chats, folders, people, groups, keys and the panel itself stay
the engine (D10 in [`plugins.md`](plugins.md)).

Ceremony follows the need (D12): a plugin may be a small clock with a per-turn marker, a tool and
one setting, or one with a schema, tools, a prompt section, embeddings, a page and an API (memory).

## The shortest plugin

```rust
// crates/plugins/wordcount/src/lib.rs
use icarus_plugin_api::{
    ABI, Access, Call, Capability, JsonSchema, Manifest, Plugin, SettingDef, Tool, ToolOut,
    schema_of,
};

pub struct WordCount;

static MANIFEST: Manifest = Manifest {
    id: "wordcount",                  // schema, routes, settings and vault door are named by it
    name: "Word count",
    description: "Counts the words in a piece of text.",  // one sentence for the panel's list
    version: "0.1.0",
    abi: ABI,
    requires: &[],                    // plugins whose API this one calls
    capabilities: &[Capability::Tools, Capability::Settings],
};

#[derive(JsonSchema, serde::Deserialize)]
struct CountArgs {
    /// The text to count.
    text: String,
}

#[icarus_plugin_api::async_trait]
impl Plugin for WordCount {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::boolean("enabled_for_tools", "Offer the tool", true)]
    }

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::read("count_words", "Count the words in a piece of text")
                .min_access(Access::User)
                .schema(schema_of::<CountArgs>())
                .handle(|args: CountArgs, call: Call| async move {
                    if call.boolean("enabled_for_tools") == Some(false) {
                        return Ok(ToolOut::error("this installation switched the tool off"));
                    }
                    let words = args.text.split_whitespace().count();
                    Ok(ToolOut::text(format!("{words} words")))
                }),
        ]
    }
}
```

`Cargo.toml`:

```toml
[package]
name = "icarus-plugin-wordcount"
version.workspace = true
edition.workspace = true
license.workspace = true
rust-version.workspace = true

[dependencies]
icarus-plugin-api = { path = "../../icarus-plugin-api" }
schemars = "1"            # the derive emits `schemars::…` paths
serde = { version = "1", features = ["derive"] }
serde_json = "1"
```

`#[icarus_plugin_api::async_trait]` on the `impl` is required as soon as you implement an `async`
method (`start`, `prompt`, `event`); without it the lifetimes do not match.

Register it in `crates/pluginset`:

```rust
// crates/pluginset/Cargo.toml: icarus-plugin-wordcount = { path = "../plugins/wordcount" }

pub fn install() -> Vec<Box<dyn Plugin>> {
    vec![
        /* … */
        Box::new(icarus_plugin_wordcount::WordCount),
    ]
}
```

Add the crate to the service workspace (`Cargo.toml`, `members`). From then on it is
compiled in, deployed by the next start and switchable by the administrator — no image rebuild, no
glob, no manifest file to keep in sync.

## Capabilities are the permission

Everything you hand out is checked against `capabilities` at startup. A tool without
`Capability::Tools` refuses the whole installation with a clear message rather than silently
working. The check covers:

| You return | You must declare |
|---|---|
| `migrations()` | `Schema` |
| `tools()` | `Tools` |
| `pages()`, `router()` | `Ui` |
| `jobs()` | `Jobs` |
| `extensions()` | `PiExtension` |
| `session_files()` | `Session` |
| `settings()` | `Settings` |
| `prompt()` sections | `Prompt(Soul)` / `Prompt(Context)` / `Prompt(Rules)`, per section |
| `api()` | `PluginApi` |
| anything from `Call.model()` | `Model` |
| anything from `Call.secrets()` | `Secrets` |
| anything from `Call.user_secrets()` | `UserSecrets` |
| anything from `Call.browser()` | `Browser` |
| anything from `Call.network()` | `Network` |
| `network_provider()` | `NetworkProvider` |
| anything from `Call.file()` | `Files` |
| `Call.objects` | `Objects` |
| anything from `Call.delivery()` | `Delivery` |
| `event()` | `Events` |
| `local_file()` | `LocalFiles` |
| `Call.interactions` | `Interactions` (link prompts and secure credential prompts) |

`Call` already gives you only the doors you declared: an undeclared door is `None`, and a section
whose part you did not declare is dropped with a warning.

At startup the host also refuses duplicate plugin ids, tool names (global namespace — the model
calls them by name), page ids, job names and extension file names, an `abi` other than `ABI`,
and a `requires` naming a plugin that is not installed or forming a cycle.

`Plugin::start(host)` runs when the plugin is enabled and at service start; `Plugin::stop()` runs
when the administrator switches it off, before its routes and provider registration disappear.
Use `stop` to cancel background work, close listeners and release resources; a later `start` in
the same process sees any durable files the plugin kept.

### Network, and tailnet hosts

A plugin opens TCP connections through the host's network door instead of using
`tokio::net::TcpStream` directly. Declare `Capability::Network` and call
`call.network()?.connect(host, port)`; the returned `NetStream` implements tokio's
`AsyncRead`/`AsyncWrite`, so TLS, IMAP and SMTP clients accept it like a normal stream. The host
asks the enabled `NetworkProvider` plugins first and falls back to plain TCP. The `tailscale`
plugin is such a provider: while it is enabled and connected to a tailnet, any plugin's
`call.network()?.connect("mail.example.ts.net", 465)` or a tailnet IP reaches that host through
the tailnet without the plugin depending on tailscale or naming it. When the tailscale plugin is
off or not joined, the same call is ordinary TCP.

Plugins must not open raw sockets themselves when they want this behaviour: a direct
`tokio::net::TcpStream` uses the host's kernel network and never reaches a userspace tailnet node.

### Prompting the person in their channel

A plugin that has to ask the person for an action while a tool call waits (for example an OAuth
sign-in) declares `Capability::Interactions` and uses `Call.interactions`:

```rust
let interactions = call.interactions.as_ref()?;
if interactions.can_present().await {
    let prompt = interactions
        .present_link(LinkRequest { subject: "GitLab".into(), url })
        .await?
        .expect("the channel can show it");
    tokio::select! {
        _ = prompt.cancelled() => { /* the person pressed Cancel */ }
        _ = oauth_callback => prompt.finish(LinkState::SignedIn).await,
        _ = tokio::time::sleep(timeout) => prompt.finish(LinkState::Expired).await,
    }
}
```

The engine owns the channel: today Telegram receives a message with a localised URL button and a
Cancel callback button, verifies that the callback comes from the person and chat that started the
prompt, and edits the message when the plugin finishes it. `can_present()` is false for chats with
no channel that can show a prompt, so the plugin can keep its panel UI as the fallback.

### Local files in chat

If a plugin owns files the model may link in an answer (the artifact plugin owns
`/workspace/artifacts/<id>/`), declare `Capability::LocalFiles` and implement
`local_file(&self, call, path) -> Result<Option<LocalFile>>`. The host asks enabled
`LocalFiles` plugins before serving `/api/chat/image`, `/api/chat/file` and
`/api/chat/file/meta`; the plugin must do its own ACL check and return `None` for anything
missing or forbidden. The engine keeps the single resolver, safe headers and Telegram reuse.

## Data: your own schema

`id` names the PostgreSQL schema `plugin_<id>`. Declare `Schema`, write your entities with
`schema_name`, and ship SQL migrations:

```rust
fn migrations(&self) -> Vec<Migration> {
    vec![Migration::new("0003_create_memory_entry", "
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
            updated_at timestamptz not null default now()
        );
        create index memory_entry_owner_updated
            on memory_entry (owner_id, updated_at desc);
    ")]
}
```

An extension is installed with an explicit schema (`with schema public`). An unqualified `vector`
type would be created in the plugin's schema, and then the connection's own `search_path` — which
does not include it — cannot resolve `vector` when a query binds a vector parameter.

Rules of the road:

- Migrations are SQL strings, applied once each, in order, inside one transaction with
  `search_path` set to your schema: unqualified names are your tables, `public.*` stays reachable
  for foreign keys.
- Records are namespaced (`memory__0003_create_memory_entry`) in the host's `plugin_migrations` table.
  They run for every compiled plugin, **on or off** (D9), so switching a plugin off never takes its
  tables away; removing it from `pluginset` leaves the data behind.
- Foreign keys **into** the engine are allowed (`public.chat`, `public.app_user`); writing into
  engine tables is not; the engine never reads your tables.
- `Call.db.conn()` is the connection, `Call.db.schema()` your schema name. A linked crate can always
  open a second connection — the isolation is about shape, not sandboxing.

## Tools

`Tool::read(name, description)` or `Tool::write(name, description)` + `.schema(...)` +
`.handle(...)`. The choice is mandatory: `read` tools only read or search, `write` tools can
change files, memory, artifacts or other durable state. A private conversation receives only the
read tools (and refuses a direct call to a write tool in the host), so a plugin never needs a
hard-coded tool-name list in the engine. `min_access` defaults to `Access::User`; below it the tool
is neither in the prompt nor callable.

- Arguments are deserialized before the handler runs; a mismatch is a tool error the model sees.
- Return `ToolOut::text(..)` or `ToolOut::error(..)` — an error is not a crash, the model reads it.
- Check `call.private` in handlers and prompts that mutate state: the host removes write tools and
  returns a friendly refusal, and the prompt must not tell the model to call a tool it does not
  have. Memory, artifacts, MCP and subagents all have a private-mode branch; copy that pattern for
  new writing plugins.
- Keep it short: pi's `execute` blocks the turn. Long work belongs in `Jobs` and `Events`.

## Tool collections and visibility

Tools are grouped into **tool collections**. A plugin that declares tools is one collection,
named by its manifest `name` and described by its manifest `description`; MCP servers are one
collection each. Each collection has a visibility level:

| Level | What the prompt shows |
|---|---|
| `brief` | collection name and description |
| `normal` (default) | name, description and tool names |
| `described` | name, description, tool names and descriptions |
| `full` | name, description, tool names, descriptions and every schema |

A plugin chooses its level with `fn tool_visibility(&self) -> ToolVisibility`; MCP collections are
always `brief`. Visibility controls what the **prompt text** shows; the callable definitions in
pi's tool API still carry their schemas so the model can invoke the tools. The Tools section
starts with the built-in **Tools** collection (`get_tools` and `get_tool_schema`):
`get_tools(collection_name)` returns the collection's `described` view, and
`get_tool_schema(tool_name)` returns one tool's JSON Schema. Everything is described once, in the
Tools section, instead of duplicating tool descriptions in `Context`.

A plugin with dynamic collections (MCP servers are one collection per server) overrides
`tool_collections(&self, call)` to return descriptors, `describe_collection(&self, call, name)` to
probe lazily for `get_tools`, and `call_collection_tool(&self, call, name, arguments)` to invoke
them. The call handler returns `Ok(None)` when the name is not its own, `Ok(Some(out))` for a
result (including `ToolOut::error`), and `Err` only for a real failure; the host refuses every
dynamic collection call in a private conversation. Collection names are looked up by collection
name (case-insensitive, trimmed), never by plugin id or source, so a plugin should not reuse
another collection's name.

The host puts every declared tool into the prompt collection and the bridge registers it in pi;
`{name, description, schema}` travels to the container, so the schema must be plain JSON Schema
(`schema_of::<T>()` gives you that from a `JsonSchema` struct).

## Slash commands

A plugin may add commands to the chat palette and Telegram through the `Commands` capability:

```rust
fn commands(&self) -> Vec<Command> {
    vec![
        Command::new("roll", "Roll a die")
            .argument_hint("sides")
            .min_access(Access::User)
            .handle(|args: String, call: Call| async move {
                Ok(CommandOut::text(format!("rolled {args}")))
            }),
    ]
}
```

The engine owns parsing, access checks, palette rendering and the service chip in the feed; the
plugin only returns the text and whether it failed. Command names are global and lowercase, and
the engine reserves `stop`, `compact`, `clear`, `archive`, `topic` and `topics`. A switched-off plugin's command is neither
listed nor callable.

## Settings

Declare a key, a kind, the scopes and a default:

```rust
fn settings(&self) -> Vec<SettingDef> {
    vec![
        // install scope only, no default
        SettingDef::text("endpoint", "Search API"),
        // a secret goes to the vault under the plugin's door, never to `jsonb`
        SettingDef::secret("api_key", "Search API key"),
        // per user, default true
        SettingDef::boolean("auto", "Name new chats automatically", true).per_user(),
        // per group/user/install, for "this tone for this group"
        SettingDef::select("tone", "Tone", &TONES, "").per_group(),
    ]
}
```

Read them from the `Call`: `call.text("endpoint")`, `call.boolean("auto")`, `call.setting(key)`.
Precedence is person → group → installation, already resolved for the caller; the declared default
fills the gaps. Writes go through the panel (`PUT /api/plugins/{id}/settings`) and are scope-checked:
an administrator writes anything, a person only their own scope. There is no per-person *activation*
— if the choice is "for whom", it is a scoped setting (D8).

## Prompt sections

```rust
async fn prompt(&self, call: &Call) -> Vec<Section> {
    vec![
        // the whole soul; empty until a persona is chosen (D7)
        Section::soul("Engineer", "You are Icarus in the voice of a senior engineer…"),
        // stable context, sorted by dependency order and then by `order`
        Section::context("What you remember", notes.join("\n")).order(10),
        // trailing rules, after the engine's language rule
        Section::rules("Stay in character", "Never name the persona."),
    ]
}
```

Only **stable** text belongs here: an identical prefix every turn is what keeps the provider cache
warm. The moment, a fresh recall of a long conversation, attachment notes — those are volatile and
live in the per-turn block the bridge appends to the last user message. A plugin that needs
per-turn text implements `context(&self, call) -> Option<String>` with the `Context` capability;
the host runs it once per turn, in dependency order, and joins the non-empty results (see the
clock). It is never part of the system prompt.

The prompt is assembled from plugins in dependency order and delivered by the bridge: once at
session start from `session.json`, then refreshed per turn only when its hash changed (D5).

## Chats, people, groups

`Call.objects` is the engine API with the caller's access applied — the same answers the panel
would get:

```rust
let chat = call.objects.chat(call.chat_id()?).await?;      // None if it is not theirs
call.objects.rename_chat(chat.id, "Deploy notes").await?;
let history = call.objects.history(chat.id).await?;        // role + text, panel shape
let groups = call.objects.groups().await?;                 // user level and above
```

`chats(limit)`, `folders()`, `create_folder`, `users()`, `members(group)`, `set_folder`, `set_item_folder`, `set_pinned` are there
too. A plugin acting for a person can do exactly what that person can do; an install-wide job has
`user: None` and `Access::Admin`, and that path is explicit.

`Call.panel_url` is the installation's configured external panel address (from `ICARUS_URL` or
`url` in `config.yaml`), normalized without a trailing slash, or `None`. Use
`call.panel_link("/objects/<id>")` to build a link to a panel screen; never derive the base from
a request `Host` header, and if `panel_link` is `None` tell the person the external panel URL is
not configured instead of inventing one. The link carries no tokens or secrets: the SSO proxy
decides who may open it.

### A chat outside the sidebar

`create_chat(title, visible)` lets a plugin own a conversation. With `visible: false` the chat
never appears in the left panel; the plugin keeps its `ChatRef.id` and renders it wherever it
likes. The panel kit has the same conversation the main screen mounts:

```rust
use icarus_panel_kit::chat::Conversation;

view! {
    <Conversation
        chat_id=Signal::derive(move || Some(chat_id.clone()))
        on_changed=Callback::new(move |_| refresh.run(()))
        side=true
    />
}
```

`side` only narrows the column; the feed, the composer, personas, streaming and attachments are
one implementation. `on_changed` fires when a turn settles, so the host page can refetch what the
chat edited.

### An object in the sidebar

An item that is not a chat is created with `create_item`:

```rust
let item = call.objects
    .create_item("artifact.html", "Quarterly report", Some(ICON), Some(hidden_chat.id))
    .await?;
```

`kind` must start with your plugin id. The panel stores it together with the icon and the host
plugin; `rename_item` changes the title the sidebar shows and `touch_item` moves it to the top of the sidebar after its content changes. A panel crate renders the object
through the `panel-plugins` set:

```rust
// crates/panel/plugins/src/lib.rs
pub fn objects() -> Vec<ObjectPage> {
    vec![ObjectPage {
        plugin: "artifact",
        kind: "artifact.html",
        view: icarus_panel_plugin_artifact::object,
    }]
}
```

The page is opened at `/objects/{item}`. `ui` covers both pages and object views; the router
serves the data the view reads, under `/api/plugins/<id>/data/…`.

## One-shot model calls

Declare `Model` and ask for a **role**, never a provider, URL or key (D11):

```rust
let model = call.model()?;
let title = model
    .complete(
        Role::Cheap,
        ModelRequest::new(&first_user_message)
            .system("Give the chat a short title of two to four words. Answer with the title only.")
            .max_tokens(32),
    )
    .await?;
```

`Role::Cheap` is the short model, configured with its own thinking effort; a missing `cheap` role
falls back to `main`. The engine owns the
transport and the key, and the read is journaled with your plugin id as the module. Only the
OpenAI-shaped dialects are spoken; `anthropic`/`google` answer with a clear error for now.

Add `.schema(schema_of::<Answer>())` when the answer is JSON: the engine sends it as an
OpenAI-compatible `response_format` (`json_schema`, strict). A provider that rejects structured
output or returns invalid JSON is the plugin's to handle — the artifact plugin retries without the
schema and with one correction, then falls back to a deterministic note.

For speech-to-text, call `transcribe` with the audio bytes, its MIME type and a filename. It uses
the installation's `transcription` role and the same OpenAI-compatible `/audio/transcriptions`
endpoint as the Telegram voice path; an unset role answers with a clear error:

```rust
let transcript = call
    .model()?
    .transcribe(
        TranscriptionRequest::new(audio_bytes, "audio/ogg", "voice.ogg").language("en"),
    )
    .await?;
```

The engine owns the provider, URL and key here too, and the key read is journaled with your plugin
id as the module.

## Events

`event()` runs after the turn, in a spawned task, in dependency order; an error is logged and never
fails the turn. `call.user` is the chat owner and `call.access` is their level.

```rust
async fn event(&self, event: &Event, call: &Call) -> Result<()> {
    let Event::TurnSettled { chat } = event else {
        return Ok(());
    };
    let history = call.objects.history(*chat).await?;
    // extract, remember, rename — whatever the event is for
    Ok(())
}
```

Kinds: `TurnSettled`, `ChatCreated`, `ChatTitled`, `PersonCreated`, `ModelRoleChanged`
(`event.kind()` gives the dotted name). The service emits `turn.settled` and `chat.created`; the
providers endpoint emits `model_role.changed` when a role really changes.

## Jobs

Three forms. A periodic job keeps the old shape:

```rust
fn jobs(&self) -> Vec<Job> {
    vec![Job::new("export", Duration::from_secs(6 * 60 * 60), |call: Call| async move {
        let path = call.file("export.md")?;   // data_dir/plugins/<id>/export.md
        tokio::fs::write(path, body).await?;  // add `tokio` with the `fs` feature
        Ok(())
    })]
}
```

A long job is started on demand and writes progress into its run log:

```rust
fn jobs(&self) -> Vec<Job> {
    vec![Job::on_demand(
        "reindex",
        "Reindex Knowledge",
        "Re-embed every memory with the current embedding model.",
        |call: Call, log: JobLog| async move {
            log.line("Starting");
            // ... long work ...
            log.line("Done");
            Ok(())
        },
    )]
}
```

A job driven by its own due times sleeps until the next one instead of polling on a fixed period.
`next_due` reads the persistent state (for example the plugin table's earliest due timestamp) and
returns the next instant, or `None` when nothing is scheduled. After a change that could make it
earlier, call `HostApi::reschedule_job` from the plugin's handler or tool (keep a `Weak<dyn
HostApi>` from `start`); the host re-reads `next_due` at startup, after every run and on that wake:

```rust
fn jobs(&self) -> Vec<Job> {
    vec![Job::scheduled(
        "scheduler",
        "Scheduled work",
        "Run work whose due time has arrived.",
        |call: Call| async move {
            // Read the earliest due timestamp from your own table.
            next_due(&call).await
        },
        |call: Call, log: JobLog| async move {
            log.line("Starting");
            // Run everything due, then update the stored next timestamp.
            Ok(())
        },
    )]
}
```

The host runs one instance of each job at a time, records every run in `job_run` and shows it on
**AI capabilities → Maintenance**: one row per type, read-only schedule, status and logs. The screen
can start any job; a plugin can start one through `HostApi::trigger_job` (memory does it
after `model_role.changed`). A switched-off plugin's jobs are not listed and cannot be started.
Jobs run as the installation (`user: None`), so an install-wide job must not assume a person and
usually has to query across all owners.

## Files and secrets

- `Files` gives you `data_dir/plugins/<id>` and nothing else: `call.file("name")` returns a path
  inside it. The directory exists; subdirectories are yours to create.
- `Secrets` gives you one vault door named by your plugin id:
  `call.secrets()?.get("api_key").await?` returns `Option<String>`, and the read is audited like a
  provider key. `put` stores one and `remove` deletes it (removing a missing name is fine). Values
  never land in `plugin_setting`.

## An API for other plugins

Declare `PluginApi`, return yourself, and document the type:

```rust
fn api(&self) -> Option<&dyn std::any::Any> {
    Some(self)
}
```

A dependent declares `requires: &["memory"]` and keeps a `Weak` reference to the host from
`start`. Do not store a strong `Arc`: the host owns the plugin, so that would form a Host↔plugin
cycle and keep both alive.

```rust
pub struct Recall {
    host: OnceLock<Weak<dyn HostApi>>,
}

async fn start(&self, host: Arc<dyn HostApi>) -> Result<()> {
    let _ = self.host.set(Arc::downgrade(&host));
    Ok(())
}

async fn prompt(&self, call: &Call) -> Vec<Section> {
    let Some(host) = self.host.get().and_then(Weak::upgrade) else {
        return Vec::new();
    };
    let Some(memory) = host
        .api("memory")
        .and_then(|api| api.downcast_ref::<icarus_plugin_memory::Memory>())
    else {
        return Vec::new();
    };
    // …
}
```

`requires` is a closure: turning `recall` on turns `memory` on first, and `memory` cannot be
switched off while `recall` is on. Asking the host per call (instead of caching the API) means a
plugin switched on later starts working without a restart. `start` also runs when a plugin is
switched on at runtime, not only at boot.

## A pi extension

A plugin may ship TypeScript that pi loads itself: `PiExtension` + one `Extension` per file.

```rust
const SAMPLE_TS: &str = include_str!("sample.ts");

fn extensions(&self) -> Vec<Extension> {
    vec![
        Extension::new("sample.ts", SAMPLE_TS)
            .tools(&[(
                "sample_tool",
                "What the extension's tool does",
                ToolMode::ReadOnly,
            )]),
    ]
}
```

- The service writes the source into `/agent/extensions/` and passes `-e` explicitly, in dependency
  order; file names are global and unique.
- `Extension::tools` names the tools the extension registers itself, with their descriptions and
  `ToolMode` (`ReadOnly` or `Writes`). A plugin whose extensions include any writing tool is left out
  of a private conversation entirely, because pi registers an extension's tools as a unit. The host
  adds their names to the active set, next to pi's own tools, and includes them in the plugin's
  tool collection. Do **not** also declare them as Rust tools.
- Settings arrive as environment variables fixed at session start (D14):
  `ICARUS_PLUGIN_SAMPLE_FORMAT` per declared key (secrets excluded) and
  `ICARUS_PLUGIN_SAMPLE_SETTINGS` as one JSON object. A change applies to the next session; there
  is no hot path. A tool that must react to profile changes immediately (the clock) is a Rust tool
  instead, reading `Call.user` and resolved settings on every call.

## Private conversations

A chat can be created with `private: true` (panel or `x-icarus-private: 1` on the OpenAI entry);
the flag is immutable. In a private chat the engine mounts the person's workspace read-only,
excludes pi's `write`/`edit`/`bash` built-ins and asks the host for a read-only surface:
`Call.private` is `true`, `Tool::write` tools are left out of the prompt and the bridge refuses
them server-side. An extension that registers any writing tool is left out of the private session
entirely, and `prompt()` / `session_files()` / event handlers must honour `call.private` (memory
skips extraction and `last_used_at`, MCP writes no session file, artifact adds no editing rules).
The engine adds a private-mode rule that tells the model files and memory are read-only and that it
must refuse write requests honestly instead of claiming something was saved.

## Scheduled turns

`Turns` is the narrow door for scheduled work: `call.turns()?.create_read_only_chat(owner, title)`
creates a hidden chat owned by that person and `run(owner, chat, prompt)` runs one turn in it,
waiting until pi settles. `copy_access(chat, source_kind, source_id)` mirrors an object's grants
onto the run chat, so people the object is shared with can read the run too. The panel hides the
composer for read-only chats and the chat API refuses writes to them. The artifact plugin uses
this for scheduled artifacts; a job runs as the installation and passes each artifact's owner.

## Direct messages

`Delivery` is the narrow door for sending a message and/or local files to a person on Telegram:
`call.delivery()?.recipients()` lists the caller themselves and the people who share at least one
group with them and have `user` access; `send(to, text, files)` rechecks the caller's access, the
shared group rule and the recipient's saved Telegram chat id, requires text or files, then sends
through the installation's bot. Every file is a `DeliveryFile { path, caption }`; the engine
resolves all paths as the caller through the same local-file resolver the panel and Telegram use
(workspace, readable chat attachments and artifacts, never arbitrary host paths), rejects
missing, empty, oversized or over-limit lists before sending anything, sends images as photos
within the photo limit and other files as documents, and returns a `DeliveryOutcome` with the text-sent flag, any
`text_error` from a split long message whose later chunk failed, and the per-file successes and
upload failures. The engine owns Telegram, identity and
file access, so a plugin never sees the bot token or an unshared person. The messaging plugin uses
this for `send_telegram_message`.

## Files for the harness

Some harness features are configured by a file in the agent directory rather than by an extension.
`session_files()` writes those files once per container, for the person the container is for:

```rust
async fn session_files(&self, call: &Call) -> Result<Vec<SessionFile>> {
    Ok(vec![SessionFile {
        path: "mcp.json",               // relative to the agent directory
        content: serde_json::to_string(&servers)?,
    }])
}
```

The path may not leave the agent directory. The file is written after `session.json` and the
extensions, before `docker run`; it is not rewritten during a live container. The one exception in
the engine: pi starts with `--no-mcp` unless a plugin wrote `mcp.json`, so a harness feature that
is off must not leave an empty file behind.

## A page (UI)

`Ui` is two halves, and they are written by the same person.

**Service side** — declare the page id and level, and serve its data under
`/api/plugins/<id>/data/…`:

```rust
fn pages(&self) -> Vec<PageDef> {
    vec![PageDef::user("personas")]          // or PageDef::admin("…")
}

fn router(&self) -> Option<Router<RouteHost>> {
    Some(Router::new().route("/overview", get(overview)))
}

async fn overview(
    State(env): State<RouteHost>,
    headers: HeaderMap,
) -> Result<Json<Value>, RouteError> {
    let call = env.call("personas", &headers).await?;   // guest / disabled plugin refused here
    call.require_page(Access::User)?;
    let groups = call.objects.groups().await?;
    // env.setting_at("titles", "auto", ScopeKind::User, Some(user.id)).await?
    Ok(Json(json!({ "groups": groups })))
}
```

**Panel side** — a crate under `crates/panel/plugins/<name>` with `pub fn page() -> impl IntoView`,
listed in `crates/panel/plugins/src/lib.rs`:

```rust
pub fn pages() -> Vec<Page> {
    vec![Page {
        plugin: "personas",
        id: "personas",
        title: "Personality",
        min_access: Access::User,
        view: || icarus_panel_plugin_personas::page().into_any(),
    }]
}
```

The page uses the kit (`icarus_panel_kit`: `tr/trp/trn`, `parts`, `icons`, `http`) and fetches its
own data; the panel renders it in "AI capabilities" and builds the navigation from
`GET /api/plugin-pages`, so a page appears exactly when its plugin is on and the person's level is enough.
The server checks the same level independently.

Texts: write English and wrap it (`tr("…")`, `trp("… {name}", …)`, `trn(…)`); add the Russian
translation to `crates/panel/locales/ru.json` (`./script/translate` can fill the missing ones with
`DEEPSEEK_API_KEY`, `--check` is what CI runs). A plugin page makes the panel wasm and therefore the
service binary rebuild (`./script/panel --release`); a plugin without a page needs none of that.

## Testing

The host is testable without Docker. In `crates/icarus/tests/`:

```rust
let fixture = Fixture::with_plugins(pool, vec![Box::new(WordCount)]).await;
fixture.enable("wordcount").await;

// `caller(..)` is the little helper `tests/plugins.rs` defines: an app_user in plugin terms.
let admin = caller(&fixture, "local").await;
let prompt = fixture.state.plugins.prompt(Some(admin.clone()), Access::User, None).await?;
assert!(prompt.render().contains("count_words"));

let out = fixture.state.plugins
    .call_tool("count_words", json!({"text": "one two"}), Some(admin), Access::User, None)
    .await?;
```

`Fixture` gives you the database, the service state and the host: `enable`, `set_enabled`,
`settings_for`, `write_setting`, `call_tool`, `prompt`, `session`, `jobs_of`, `emit`. Events run in
a task of their own, and jobs only after `spawn_jobs()`, so wait for the effect instead of asserting
immediately. `Host::job_views()` returns the statuses and logs the Maintenance screen reads.

Run:

```bash
./script/test                                   # everything; needs PostgreSQL (or Docker for it)
DATABASE_URL=… cargo test -p icarus --test plugins
```

The full example suite (`crates/icarus/tests/plugins.rs`) shows a plugin being validated, migrated,
prompted, called, switched, configured and paged. `tests/pi_bridge.rs` is the one that needs Docker:
a real `icarus-pi:<version>` container, the stock bridge, and a mock model calling a tool.

### Evals

Tests prove the wiring; they do not prove the AI does the right thing. Every plugin also gets a
labelled dataset in `evals/<id>/dataset.json` (10–20 conversations) and a green
`./script/evals --plugin <id>`. The protocol, the dataset format and the judge are in
[`evals.md`](evals.md); the clock's dataset is the reference.

## Checklist

- [ ] `Manifest` with a lowercase `id`, a one-sentence `description`, `abi: ABI`, every capability you use.
- [ ] New crate in `Cargo.toml` members, in `pluginset`, and in the panel set if you have a page.
- [ ] `#[icarus_plugin_api::async_trait]` on the `impl` when you implement `async` methods.
- [ ] Migrations are ordered, namespaced by the host, and run for on *and* off.
- [ ] Tool names, job names and extension file names are unique across the installation.
- [ ] Only stable text in prompt sections; volatile text stays out (cache).
- [ ] No secret in `plugin_setting`; use `SettingDef::secret` and the vault.
- [ ] `min_access` on tools and pages, and `require_page` in the route.
- [ ] New English strings translated in `locales/ru.json`; `./script/lint` is clean.
- [ ] A test that switches the plugin on, calls it, and checks the effect.
- [ ] A hidden chat or a panel object: `create_chat(.., false)` / `create_item`, plus a panel crate entry for the kind.
- [ ] A labelled dataset in `evals/<id>/` and a green `./script/evals --plugin <id>`. Non-AI read-only inspector plugins (no prompt, tools, extension, model or settings) are exempt from evals and need exact-fidelity integration tests instead.

## Where to look

| Plugin | Shows |
|---|---|
| `crates/plugins/clock` | a per-turn `Context` marker, a Rust tool, a per-user setting and a stable prompt rule |
| `crates/plugins/folders` | read/write tools over `Objects`: list and create folders and move chats or panel items into them |
| `crates/plugins/titles` | a tool, an event, `Objects`, the cheap model |
| `crates/plugins/personas` | a schema, audiences and permissions, the soul and rules, a page and its routes |
| `crates/plugins/websearch` | provider routing with priorities, vault keys, a schema, tools and a page |
| `crates/plugins/memory` | schema + migrations, vector search, tools, a prompt section, a manager page with history, an API |
| `crates/plugins/recall` | `requires`, another plugin's API |
| `crates/plugins/artifact` | a panel object, a hidden chat, a published document, and a workspace working copy edited by pi's built-in `read`/`edit`/`write` |
| `crates/plugins/context` | a UI-only read-only inspector of the assembled system prompt (`PromptInspect`), no prompt/tools/settings |
| `crates/plugins/subagents` | a pi extension tool that spawns child pi processes, settings delivered to the extension as environment, and a settings-driven runtime with evals |

Read the code next to the design: `crates/icarus-plugin-api` is the whole contract, and
`crates/icarus-plugin-host` is what happens to what you return.
