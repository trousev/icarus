# Icarus

A self-hosted assistant service: chats, people and groups, providers, plugins, panel, pi
containers, Telegram and the OpenAI-compatible `/v1` entry. Here is the stack, the layout and how
it runs.

## Decisions

| Layer | Choice | Why |
|---|---|---|
| Service | Rust: `axum` + `tokio` | One process for every entry, SSE out of the box, tokio processes for `docker run` |
| State | PostgreSQL 18 + SeaORM 2 | Concurrency, `jsonb`, FTS, pgvector, advisory locks, LISTEN/NOTIFY |
| Vectors | `pgvector` 0.8 | Rights and data in one transaction: "someone else's is invisible in search" is filtered in SQL |
| Harness | pi, TypeScript, in a separate Docker container per conversation | Upstream pi; the service talks to it over JSONL on stdio |
| Panel | Rust: `leptos` 0.8 (CSR) + `trunk` | One language, one contract crate, no JS toolchain |
| UI | Hand-written CSS from `design/` | The design system is the source; no build step over the styles |
| Desktop | Tauri 2, later | The same bundle in the system webview; there will be no separate UI |
| Contract | `icarus-core` | The service and the panel use the same Rust types |
| Build | `dist/` is embedded into the binary | One delivery, no Node in production |

Versions are pinned in `Cargo.toml` — the service and the panel have one each; a link to them is the only source of truth.

## Plugins

Every AI mechanic is a plugin: a Rust crate with a manifest and a small trait, compiled into the
installation through `crates/pluginset`, switched by the administrator in the panel, and deployed
with its own PostgreSQL schema. The host owns the prompt, the tool bridge, the roles, the events,
the background jobs with their Maintenance screen, and the page routes; a plugin declares what it needs and the host refuses the rest.
`docs/plugins.md` is the design and the map of what exists, `docs/writing-plugins.md` is the guide
for writing one, and `crates/plugins/*` are the six example plugins they describe.

## ORM and migrations

**SeaORM 2.0.4 + sea-orm-migration 2.0.4** was chosen. The ideal is a Django ORM with migrations
generated from the code, but Rust has no mature code-first generator. SeaORM is SQLAlchemy-style:
entities are described in code, migrations stay versioned files instead of magic. Models, columns and
relations are typed (`DeriveEntityModel` gives `Model`, `ActiveModel`, `Column`, `Relation`), queries go
through them, without raw SQL. `Migrator` keeps the applied versions in the `seaql_migrations` table.
We do not write our own migration generator based on a model diff: that would be immature magic of our
own instead of an ORM.

Models (`crates/icarus/src/entity/`):

- `app_user` — a person: `id`, `external_id` (the id from `x-icarus-user-id`, unique),
  `display_name`, `role` (`guest`/`user`/`admin`, `guest` by default), `telegram`,
  `bot_language` and `ui_language` (both `ru` by default), the avatar MIME and the moment it
  changed, `created_at`. The image itself lives in `<data>/avatars/<user_id>`.
- `chat` — conversation: `id`, `owner_id` → `app_user` (`ON DELETE CASCADE`),
  `conversation_id` (from `x-icarus-conversation-id`, unique), `pi_session_id` (unique),
  `title`, `unread`, `folder_id` → `chat_folder` (`ON DELETE SET NULL`), `pinned`,
  `created_at`, `updated_at`.
- `chat_folder` — chat folder: `id`, `owner_id` → `app_user` (cascade), `name`, `created_at`.
- `app_group` — a group of people: `id`, `name`, `created_at`. AI features will attach to groups later.
- `group_member` — membership: `group_id` → `app_group` (cascade), `user_id` → `app_user` (cascade),
  the pair is the primary key, so adding a member twice is a no-op.
- `chat_message` — snapshot of the pi history: `id bigserial`, `chat_id` → `chat` (`ON DELETE CASCADE`),
  `seq`, `role`, `payload jsonb`, `created_at`, a unique pair `(chat_id, seq)`. Rows are not
  appended, they are replaced whole after every turn.
- `pi_instance` — the log of pi containers: `id`, `chat_id` → `chat` (cascade), `user_id` → `app_user`
  (cascade), `container_name` (not unique: restarts), `session_id`, `started_at`,
  `last_active_at`, `stopped_at`, `stop_reason` (`idle`/`limit`/`exited`/`restart`).
- `service_setting` — service settings: `key` (pk), `value jsonb`, `updated_at`. The limit, watchdog
  and pi memory defaults are seeded by migrations.

Queries live in `crates/icarus/src/repo.rs`: find or create a user, create a chat, find a chat by
`conversation_id`, list the owner's chats (newest first), update the title and `updated_at`,
pin a chat, move it into a folder, create and list folders, list users, create/rename/delete a
group and add/remove its members, set the avatar MIME, replace the history snapshot,
start/touch/stop a pi instance, read settings.

Migrations are applied at start: `db::connect` opens a `DatabaseConnection` and calls
`Migrator::up`. There is no separate install step, and a repeated run applies nothing twice.

The schema assumes an empty database: the baseline migrations do not use `IF NOT EXISTS` and fail on a
conflict instead of silently leaving old tables behind. A database from the old skeleton is not
supported — it has to be recreated: remove the cluster (`~/.icarus/data/pg` for the embedded one,
`docker compose down -v postgres` for the container) and `./script/server` applies the schema from
scratch.

How to add a migration:

1. a new file `crates/icarus/src/migration/mYYYYMMDD_NNNNNN_name.rs` — the file name becomes the
   version in `seaql_migrations`;
2. inside, `Migration` and `MigrationTrait::up`, the schema is built with `Table::create()` and the
   `schema::*` helpers, not raw SQL;
3. add `Box::new(...::Migration)` to `Migrator::migrations()` — the order of the list is the order of
   application;
4. check it with a test or a run: the migration is applied to a temporary `#[sqlx::test]` database.

## pi in Docker and the OpenAI-compatible API

The production run of pi is container-only: one `docker run` per conversation, there is no fallback to
running pi on the host. The image is built from `docker/pi/Dockerfile` (`node:24-bookworm-slim`). pi and
every transitive dependency come from the committed lockfile (`docker/pi/package-lock.json`, installed
with `npm ci`); `pi.version` is checked against it at build time. The image is tagged with the product
version, not the pi version, so it rolls together with the service:

```sh
./script/pi-image          # idempotent; --force rebuilds; prints the tag icarus-pi:<product version>
./script/browser-image     # idempotent; --force rebuilds; prints the tag icarus-moli:<product version>
```

To bump pi: change `pi.version`, set the same version in `docker/pi/package.json`, and regenerate
`docker/pi/package-lock.json` (`npm install --package-lock-only` in `docker/pi`); `./script/lint` fails
until the three agree.

`./script/server` builds both container images itself when they are missing and passes
`ICARUS_PI_IMAGE` and `ICARUS_BROWSER_IMAGE` to the service. When Docker is unavailable or the image is missing, `POST /v1/chat/completions` answers 503
(`pi_unavailable`) instead of starting pi on the host.

API (`crates/icarus/src/openai.rs`):

- `POST /v1/chat/completions` — stream (`data: {...}` + `data: [DONE]`) and non-stream;
- `GET /v1/models` — the models of every connected provider.

A conversation is identified only by the `x-icarus-conversation-id` header; without it (or with an
empty one) — 400 in the OpenAI format, without fallbacks to the history or the body. Of `messages`
only the last user message is taken: the history lives in pi. When there is no message — 400. A second
request while an answer is running — 409.

At creation, `x-icarus-private: 1` (also `true`, `yes` or `on`) starts a private conversation: the
person's workspace is mounted read-only and memory files/extraction are read-only. The flag is
immutable — a later request keeps the conversation's mode whether or not it sends the header.

Every conversation gets a stable `pi_session_id`. `Pi` (`crates/icarus/src/pi.rs`) is a registry of
live containers: the first turn starts a pi container in RPC mode with `--session-id` and
`--session-dir`, the next ones reuse it; a dead container is started again with the same id.
The workspace is the person's own `<data>/users/<user_id>/workspace`, mounted read-write (read-only
for a private conversation): the files a normal chat writes stay there and the person's other chats
see them. Sessions are
`<data>/chats/<chat_id>/sessions`, the history survives a service restart.

The history is written by the `extensions/icarus-history.ts` extension (in the image —
`/opt/icarus/extensions/icarus-history.ts`): on `agent_before_settle` it atomically writes
`{"sessionId","messages"}` to `$ICARUS_HISTORY_PATH` (`/sessions/history.json`). The service reads the
host path `<data>/chats/<chat_id>/sessions/history.json` after `agent_settled` and replaces the
snapshot in `chat_message` in one transaction (delete the old rows, insert the new ones by `seq`) and
updates `chat.updated_at`.

Config besides `DATABASE_URL` and `ICARUS_ADDR`:

| Variable | Default | What it is |
|---|---|---|
| `ICARUS_DATA_DIR` | `./data`; `~/.icarus/data` from `./script/server` | pi sessions, user workspaces, the master key file |
| `ICARUS_DATA_VOLUME` | not set | the named volume `ICARUS_DATA_DIR` is a mount of; pi is started on the host daemon and needs the volume's host path |
| `ICARUS_UID`, `ICARUS_GID` | `1000` | who the service and pi run as, and who owns the data |
| `ICARUS_PI_IMAGE` | `icarus-pi:<product version>` | the pi image |
| `ICARUS_BROWSER_IMAGE` | `icarus-moli:<product version>` | the Moli browser image |
| `ICARUS_PI_ORPHANS` | `own` | `own` removes only this installation's pi containers; `all` removes every `icarus-pi-*` (only for an installation that owns the daemon) |
| `ICARUS_API_KEY` | not set | when set, `/v1` requires `Authorization: Bearer` |
| `ICARUS_CONFIG` | `config.yaml` | the YAML config of the service; `./script/server` substitutes `config.development.yaml` |
| `ICARUS_TELEGRAM_API_BASE` | `https://api.telegram.org` | Bot API base, overridable for tests and a local stand |
| `ICARUS_URL` | `url` in `config.yaml` when set | external panel address (for example `https://icarus.example`) used for panel links such as artifact URLs; without either, the assistant does not invent links |

Stored keys (providers, search, MCP) live in the database, sealed with the installation master key
`<data>/.secrets`. The service generates that file on the first run, mode 600, and has no environment
override for it: a broken file stops the service instead of silently making every stored key
unreadable. **Back up `.secrets` together with the database** — without it the keys are lost, and
replacing it means re-entering every key.

### Channels and Telegram

There is one engine path for a turn, shared by the web panel, the OpenAI-compatible `/v1`
entry and Telegram. A channel adapter normalizes its own input, resolves the person and calls
the shared turn service; the reply goes only to the channel that started the turn. The web
panel observes every turn of a chat through its live log (SSE), so Telegram turns and their
pictures appear there in real time. An answer written in the panel is **not** sent to
Telegram, but the next Telegram message continues the same chat with that context.

The Telegram bot token is an administrator setting in **Settings → Service settings**, stored
sealed in the database next to the other keys and checked with `getMe` before it is saved. The
bot starts, restarts or stops when the token is saved or removed, and the screen shows the bot's
`@username` and numeric ID from Telegram; there is no environment-token fallback.

There is no mapping in `config.yaml`: a person links their Telegram account in **Settings**
(`app_user.telegram`, compared case-insensitively and without `@`; one username can belong to
one person). The bot refuses unknown usernames and guests; `user` and `admin` work.

Telegram lives in `crates/icarus/src/telegram/`:

- long polling with `getUpdates`; the whole answer is sent once via `sendMessage` (split at
  the message limit), while the turn runs only the chat action changes and messages are never
  edited;
- Markdown entities become canonical Markdown on input; Markdown becomes Telegram HTML on
  output (bold, italic, strike, spoiler, code/pre, quotes, links, lists, tables rendered as
  aligned monospace), with a plain-text fallback when Telegram rejects markup;
- photos, image documents and other documents become ordinary `chat_attachment` files and
  reach the model (images natively, other files by path);
- voice messages are transcribed with the `transcription` model role;
- private chats and forum topics are separate chats; a topic maps by `(chat id, thread id,
  user id)` in `channel_place`; group chats are not supported;
- topic names follow the chat title from the panel, AI titles and `/rename`; the last name
  written to Telegram is kept in `channel_place.metadata` to ignore the echoed service message;
- archiving a chat deletes its Telegram topic together with the messages; Telegram failures are
  logged and never fail the panel change;
- polling honours `retry_after`, backs off up to a minute, stops on a refused token, and stops
  gracefully before pi containers and the database are shut down.

Screenshots from a live run against a local Bot API stand:
[panel](docs/screenshots/telegram/01-telegram-chat-in-panel.png),
[panel continuing the chat](docs/screenshots/telegram/02-panel-continues-chat.png),
[Telegram stand](docs/screenshots/telegram/03-telegram-stand.png).

### Providers and model roles

A **provider** is an API address, a key and a list of models. Providers live in the database and are
managed in the panel under *AI capabilities → Providers*. Every connected provider and every model
chosen for it reaches pi; the provider list has no "in use" flag.

**Model roles** are chosen separately, below the providers: `main` (the default model that answers
in a chat), `cheap` (the model behind one-shot calls: titles, classification),
`embedding` (the model that turns text into vectors for memory and search) and `transcription` (the
model that turns voice messages into text). The memory plugin uses the embedding role; nothing calls
transcription yet. A role is a provider,
one of its models and a thinking effort (`off`, `low`, `medium`, `high`, `max`). pi starts a
container with `--provider`, `--model` and `--thinking` from the `main` role; plugins ask for the
`cheap` role through the `Model` capability and the service sends its effort as `reasoning_effort`;
`embed` goes to the `embedding` role's `/embeddings` endpoint with the same provider key and audit.
A missing `cheap` role falls back to `main`. A fresh installation has no providers, and a chat
answers `503` until an administrator adds one and chooses a default model.

The models are the provider's own, not a catalog in the panel. The list is asked for as soon as
there is a key: pasting one, pressing Enter in the field or leaving it sends
`POST /api/providers/models`, and opening a saved provider sends the same request with its stored
key. Every model the provider lists is offered, whatever it does: a chat model, an embedding one or
an image one. The service reads the list from the provider (`/models` for the OpenAI-compatible
kinds, `/v1/models` for Anthropic, `/v1beta/models` for Google). A host that refuses the key or does
not list its models says so in the editor, and the models can still be typed by hand for a `custom`
provider. The editor labels each model with what the provider's catalog says it does (`text`,
`text2image`, `embedding`, `speech`, `transcription`, `video`, `rerank`) and reads it from the id
when the catalog lists only ids. When the provider also lists a price — OpenRouter does, per token
under `pricing` — the editor shows input and output per million tokens (`$0.2 / $2.5`); a provider
that says nothing gets its models listed without a price. Saving a provider also saves what its
catalog says about the chosen models — reasoning, vision, context window, output limit, price and
type — and `models.json` is assembled from those rows, never from a catalog baked into the service.
A role takes only what it can do: the chat roles take chat models, the embedding role embedding
ones, the transcription role voice models; the rest are shown with their label and disabled in the
role pickers.

`kind` is either a provider pi knows itself — `openai`, `anthropic`, `google`, `mistral`,
`openrouter`, `deepseek` — or `deepinfra` / `custom`, which the service describes for pi in
`<data>/chats/<chat_id>/agent/models.json` (baseUrl, `openai-completions`, the models with the
capabilities its catalog gave them) and sets `PI_CODING_AGENT_DIR=/agent`. The key reaches the
container through the variable of its kind (`OPENAI_API_KEY` and so on); a described provider gets
`ICARUS_PROVIDER_<SLUG>_KEY`, so several of them can be connected at once.

The provider's `slug` comes from its API URL once, at creation (`https://api.openai.com/v1` →
`apiopenaicomv1`), and never changes: the key is stored under `ai_provider`/`<slug>`, and pi
addresses a described provider by it. `GET /api/providers/roles` reads the roles and `PUT
/api/providers/roles/{role}` sets one; deleting a provider cascades to the roles that named it.

Production no longer reads `ICARUS_PI` and `ICARUS_PI_EXTENSION`: there is no host run. `./script/pi`
remains a release-delivery step (the pi tree in the bundle), and the extension path is fixed in the
image.

## Panel and SSO

The panel has no password: the SSO proxy names the signed-in person. nginx with Authelia checks the
session and sets `Remote-User`; the service reads that name from the `panel.userHeader` header
(`Remote-User` by default) and creates the person with that id. The service port must not be exposed
past the proxy: whoever reaches it directly can call themselves any header.

For a local run without a proxy `./script/server` substitutes
`ICARUS_CONFIG=config.development.yaml`:

```yaml
panel:
  userHeader: Remote-User
  devUser: local
  devRole: admin
```

`panel.devUser` is who counts as signed in, only when the header is missing entirely. `panel.devRole`
is that person's access level (`guest`, `user` or `admin`); it is required with `devUser` — the
service refuses to start without it — and it is re-applied on every request, so the development
profile cannot be demoted by accident. Without the header and without `devUser` the panel answers
401. Production uses a `config.yaml` without `devUser`.

## Panel screens

The panel is `crates/panel`: a workspace of its own, because it builds for wasm32 with a release
profile tuned for it. `./script/panel` writes the bundle to `crates/panel/dist`, which
`crates/icarus` embeds at compile time.

The address bar names the screen, so a reload keeps it and a link can be shared:

| URL | Screen |
|---|---|
| `/`, `/chats` | a new chat — the welcome screen |
| `/chats/{id}` | a chat and its feed |
| `/settings/personal`, `/settings` | personal settings |
| `/settings/security` | the security section, still a placeholder |
| `/admin` | people and groups |

Anything else is replaced with `/chats`. `crates/panel/src/route.rs` parses the path and owns the
history; the service answers a path that is not a file with `index.html`, so a deep link
works before the panel starts. The admin screen keeps its selection in memory only: `/admin`
always opens the first person or group.

## Localization

English is the source language. A developer writes the text where it is used and wraps it:

```rust
view! { <button>{move || tr("New chat")}</button> }
view! { <span>{move || trp("Download {name}", &[("name", &name)])}</span> }
view! { <span>{move || trn("{count} member", "{count} members", count)}</span> }
```

`crates/panel/src/i18n.rs` provides `tr()`, `trn()` for plurals, and size/time formatting for the
locale. The English text is the key, so English needs no file and a missing translation falls
back to the source. Every other language is `crates/panel/locales/<language>.json`, mapping those
keys to a string or, for plurals, to the CLDR forms the language uses. The language is picked
at load: `?lang=ru` wins, then the language saved in the profile, then
`navigator.language`, then Russian; the module sets `<html lang>` and the tab title.

`./script/translate` fills the catalogs from the code. It reads `DEEPSEEK_API_KEY` from `.env`
here or in the repository root, translates only what is missing or invalid, drops entries whose
English text is gone, keeps `{name}`/`{count}` parameters and writes the file after each batch.
A rerun continues where the previous one stopped; a translated entry is never translated again.
To add a language, create `crates/panel/locales/<language>.json` with `{}` and include it from
`crates/panel/src/i18n.rs`; `LANGUAGES` and the settings selector pick it up from there. Add the
code to `UI_LANGUAGES` in `crates/icarus/src/profile_api.rs`, which validates the
saved setting, then run `./script/translate`.

`./script/translate --check` verifies every catalog without the network: a missing or stale
entry, a broken parameter, a missing plural form or a `tr()` call with a variable instead of a
string literal fails it. `./script/lint` runs this check, so an incomplete translation does not
pass.

Server messages (`crates/icarus/src/*.rs`) are not localized: the panel shows them as is.

## Statuses and attachments

`GET /api/chats` returns `unread` (there is an answer that was not opened) and `working` (a pi turn is
running in the chat). `POST /api/chats/{id}/read` clears the unread mark. The panel blinks a dot while
pi works and fills it in for an answer that was not opened.

The question is stored when the turn starts, so a page that reloads mid-answer still shows it.
`GET /api/chats/{id}` also returns `working`; when it is true, the page joins
`GET /api/chats/{id}/events`, which replays the turn and follows the rest of the answer. A finished
turn answers `204` and the page reads the saved history.

Files: `POST /api/chats/{id}/attachments` (multipart, up to 50 MB), served by
`GET /api/attachments/{id}`. The files live in `<data>/chats/<chat_id>/sessions/uploads`, that is
inside the mounted `/sessions`; images go into pi as vision input, for the rest a path like
`/sessions/uploads/<id>` is added to the prompt. SVG and other active content is served as a file, not
inline.

## Folders and pinning

`GET /api/chats` and `GET /api/panel/items` return `{items, nextCursor, pinnedCount, archivedCount}`:
newest first by effective item time with the item id as a tie-breaker. Query parameters are `q`
(title and message search), `cursor` (the `nextCursor` of the previous page), `limit` (default 30,
max 100), `archived` (`true`/`false`), `pinned` (`true`/`false`) and `folder` (a folder id). The
panel uses the section filters to load a folder, pinned or archive section directly when its old
items are outside the first page.

`GET /api/folders` lists the owner's folders alphabetically with `collapsed` and `itemCount`;
`POST /api/folders` with `{name, chatId?}` creates a folder and moves a chat into it right away.
`PATCH /api/folders/{id}` changes `name` and/or `collapsed`; `DELETE /api/folders/{id}` deletes
the folder and moves its chats back to the inbox, answering `{ok, id, movedChats}`. Only the
owner can change or delete a folder. `PATCH /api/chats/{id}` changes `title`, `pinned`,
`archived` and `folderId` (`null` removes the chat from its folder; a missing field leaves it
alone). The panel groups chats into "Pinned", folders, "Recent" and "Archive"; moving a chat into
a folder unpins it, as in the mockup. The folder `⋯` menu renames or deletes a folder (with a
confirmation that says how many chats return to the inbox); collapsing a folder is stored on the
server so it survives reloads and other devices.

## Users and groups

The admin screen is reached from the profile menu at the bottom of the sidebar. The service stores
everyone the SSO proxy signs in (`x-icarus-user-id`); the panel lists them and groups them.

`GET /api/users` returns everyone in display-name order (`id`, `externalId`, `displayName`, `role`).
`GET /api/groups` returns the groups with `memberIds`, in name order. `POST /api/groups` with
`{name}` creates one, `PATCH /api/groups/{id}` renames it, `DELETE /api/groups/{id}` removes it and
its memberships. `PUT /api/groups/{id}/members/{userId}` adds a person (already a member — no
error), `DELETE` of the same address removes them. An unknown group or user is 404; an empty name
is 400.

Groups are installation-wide for now; AI features will attach to them and to users later. People
appear here after the SSO proxy signs them in; an administrator promotes them from the user page.

## Access levels

Each person has exactly one level in `app_user.role`. `crates/icarus/src/access.rs` maps the level
to rights and is the only place that compares roles.

| Level | May do |
|---|---|
| `guest` | nothing in the panel: it shows the refusal screen, and every chat and admin endpoint answers 403. The profile endpoint stays readable so the panel knows the level and can render that screen. |
| `user` | own chats: create, read, rename, folders and attachments. May read the users and groups lists. |
| `admin` | everything, including groups, membership and other people's levels. |

The API enforces the levels:

- `GET /api/users`, `GET /api/groups` — `user`.
- `POST /api/groups`, `PATCH`/`DELETE /api/groups/{id}`, member `PUT`/`DELETE` —
  `admin`.
- `/api/chats…` and `/api/folders` — `user`.
- `GET /api/profile` and `GET /api/profile/avatar` — any signed-in person: a guest needs the
  profile to render the refusal screen. Changing the profile (`PATCH /api/profile`) and the
  avatar (`PUT`/`DELETE`) needs `user`.

`PATCH /api/users/{id}` with `{role}` changes a level; only an administrator may call it, and an
unknown level is 400. Hiding a button in the panel is a convenience, not a permission: the server
checks every endpoint.

### Impersonation

An administrator can view the panel as another person without a second session.
`POST /api/impersonation/{userId}` sets an `icarus_impersonate` cookie (HttpOnly, SameSite=Lax).
On every `/api` and `/v1` request the middleware in `crates/icarus/src/impersonation.rs` checks
that the real person — named by the SSO header or `panel.devUser` — is an administrator, then
rewrites both the panel identity header and `x-icarus-user-id` to the target. Every handler
therefore sees the target, and the target's level and ownership apply: impersonating a guest
shows the refusal screen and refuses `/v1` with 403, and a chat created through `/v1` belongs to
the target.

`DELETE /api/impersonation` clears the cookie and needs no identity, so an administrator can leave
even from a guest. While the cookie is set, `GET /api/profile` carries `impersonating` (`id`,
`login`, `displayName`) and the panel shows a red "You're impersonating <login>" banner with a
stop button. The start and stop endpoints always see the real person: they are excluded from the
identity rewrite. The button is hidden from non-administrators in the panel, and the server checks
the real level on start.

The OpenAI-compatible `/v1` entry resolves identity itself in this order: the panel identity header,
then `x-icarus-user-id`, then `panel.devUser` (the panel reads only its own header and `panel.devUser`).
A named person needs at least `user` access (guests get 403), and an existing conversation must be
one they can edit. Only a request with no identity at all keeps the legacy `anonymous` fallback,
which continues only conversations owned by `anonymous`. Its separate `ICARUS_API_KEY` check is
unchanged, and impersonation applies to `/v1` too.

## Profile and settings

`GET /api/profile` returns the signed-in person: login (`external_id`), display name, role,
Telegram, the bot and interface languages, and `avatarUrl` (`null` until an avatar is set).
`PATCH /api/profile` saves any combination of `telegram`, `botLanguage` and `uiLanguage`
(`ru` or `en`; both languages default to `ru`). The Telegram username is stored without `@`
and in lower case, validated and unique across people; an empty string clears it. The panel
applies the interface language at load and after the change, and `?lang=` overrides the saved
profile. `PUT /api/profile/avatar` takes the image itself with its `Content-Type` (png, jpeg,
gif, webp or avif, up to 2 MB), `DELETE /api/profile/avatar` clears it,
`GET /api/profile/avatar` serves it. The URL carries a version, so the panel caches it for
good.

## The Docker jail

The pi container (`crates/icarus/src/container.rs`) is started like this:

- `--read-only`, `--cap-drop ALL`, `--security-opt no-new-privileges`, `--pids-limit 256`;
- `--user <uid>:<gid>` and `--tmpfs /tmp`, `--tmpfs /home/node` — the same user as the service, so the
  sessions belong to it; these two are the only writable places outside the mounts;
- `-v <host data>/users/<user_id>/workspace:/workspace:rw` — the person's working folder, shared by their chats;
- `-v <host data>/chats/<chat_id>/sessions:/sessions` — pi sessions and `history.json`;
- `-v <host data>/chats/<chat_id>/agent:/agent` — `models.json` of the custom provider and pi settings;
- `-v <host path>:<container path>:ro|rw` — optional administrator bind mounts from Settings → Service
  settings, added to every pi container; `/workspace`, `/sessions`, `/agent`, `/tmp`, `/home/node`
  and `/opt/icarus` are reserved and cannot be mounted over. Read-only prevents file writes, not
  reading secrets or using control sockets (such as the Docker socket), and every mount is visible
  to every user's chats;
- `ICARUS_HISTORY_PATH=/sessions/history.json`, `PI_CODING_AGENT_DIR=/agent`; the provider key goes
  into the variable from `ICARUS_PI_API_KEY_ENV`;
- `~/.pi` from the host is not mounted: host keys, MCP and settings do not reach the container.

`<host data>` is where the host keeps the installation data: the configured `ICARUS_DATA_PATH`
in production, mounted at the same absolute path inside the container, or the mountpoint of
`ICARUS_DATA_VOLUME` when a named volume is used. See [Production](#production).

To check the isolation (the container name comes from `docker ps`, prefix `icarus-pi-`):

```sh
docker inspect <name> --format '{{.HostConfig.ReadonlyRootfs}} {{.HostConfig.CapDrop}} {{.HostConfig.SecurityOpt}}'
docker exec <name> touch /workspace/x     # the file appears on the host
docker exec <name> touch /etc/x           # Read-only file system
```

### Limits, idle and the watchdog

The settings live in `service_setting` and are edited by an administrator on
Settings → Service settings (`GET`/`PATCH /api/settings/service`):

| Key | Default | Range | What it is |
|---|---|---|---|
| `pi.max_instances` | 20 | 1–1000 | the maximum number of live containers in total |
| `pi.max_per_user` | 10 | 1–1000 | the maximum number of live containers per person |
| `pi.idle_timeout_seconds` | 3600 | 1–31536000 | how many seconds a container lives without activity |
| `pi.watchdog_interval_seconds` | 60 | 1–86400 | the period of the background check |
| `pi.memory_limit_mb` | 1024 | 128–65536 | the memory cap of one pi container in MB (`--memory` and `--memory-swap`) |
| `pi.mounts` | `[]` | list | host directories bind-mounted into every pi container: `hostPath`, `containerPath`, `readOnly`; read-write needs an explicit warning in the panel |

When a new instance starts and on every watchdog tick the limits are checked: when they are exceeded,
the oldest by `last_active_at` are killed (LRU), and the row gets `stop_reason = 'limit'`.
`last_active_at` is updated on an accepted prompt and after `agent_settled`. An idle container
(`now - last_active_at >= idle_timeout_seconds`) gets `stop_reason = 'idle'`. A container that died on
its own gets `stop_reason = 'exited'` on the next turn or tick; at service start the containers of the
previous run are removed and the open rows get `stop_reason = 'restart'`. Container names carry a tag
of the data directory (`icarus-pi-<tag>-…`), and by default the startup cleanup and every watchdog
tick touch only that prefix, so another instance on the same daemon (another port, a copy of the
database with the same chat ids) keeps its chats alive. `ICARUS_PI_ORPHANS=all` opts into the old
host-wide cleanup of every `icarus-pi-*` container for an installation that owns the daemon.

The watchdog is a background tokio task in `App::serve`; on every tick it re-reads the settings, so
`pi.idle_timeout_seconds` and `pi.watchdog_interval_seconds` apply without a restart. The memory cap is
read when a container starts, so it applies to the next started pi. The watchdog does not run on an
HTTP turn.

A value outside the range is refused without touching the stored settings.

`stop_reason`: `idle` — the idle timeout, `limit` — pushed out for a limit, `exited` — the container
died on its own, `restart` — left over from a previous service run.


## Rejected

- **Leptos / Dioxus** — the best Rust frontends, but the core is 2–3 people and 0.9/0.8 break the API.
  For the panel that is extra risk without a win: Rust is already taken by the service.
- **Yew** — last release in March 2026. Alive, but the slowest of the Rust web frameworks.
- **Sycamore** — a single maintainer.
- **askama/maud + htmx** — minimal and reliable, but the chat would still be on JS, and the admin UI
  would gain little. `leptos` keeps the chat in Rust and keeps the JSON+SSE contract untouched.
- **SQLite** — one writer, no `jsonb` indexes, FTS and vectors in one place. Replaced with PostgreSQL.
- **Next.js / SSR** — the panel is behind SSO, there is no SEO; a client-side app is simpler.
- **A separate vector database** (Qdrant/Weaviate) — a second source of truth that has to be kept in
  agreement with the rights. pgvector does not require that.

## Consequences

- Two scripts are the whole work cycle: `./script/update` installs the dependencies, `./script/server`
  builds the panel and starts the service with PostgreSQL embedded. `compose.yaml` keeps the container
  for `./script/test`, which needs a server of its own; `ICARUS_DATABASE=external` runs the service
  against it.
- Desktop mode (Tauri) — either a thin client to the server or the same `--embedded` server inside the
  app: the database is a child postmaster, not a container.
- An installation backup = `pg_dump` + the files of memory, skills and artifacts (they stay on disk).
- Migrations — `sea-orm-migration`, versioned files; the working path is forward only, a rollback is a
  restore from a dump.
- The scheduler uses an advisory lock: a missed run is caught up exactly once.
- Search is a hybrid: `tsvector` for words, `pgvector` for meaning, merged through RRF, the rights —
  in `WHERE`.

## Open questions

- The dimension of the embeddings: a `vector(N)` column fixes N. Either one embedding provider per
  installation or a table per dimension. To be decided together with memory.
- The format of the configuration file (TOML) and its minimum: the data path, the address and port, the
  SSO header, `DATABASE_URL`.
- Panel authentication: a signed cookie after the SSO headers; for the API — Bearer tokens in the
  database (hash).

## Running

From this folder — two commands:

```sh
./script/update    # Rust crates, the wasm32 target, the panel crates
export DEEPINFRA_API_KEY=...   # the key of the default provider (DeepInfra)
./script/server    # builds the panel, then pi image + service with PostgreSQL embedded; Ctrl+C stops everything
```

`./script/server` calls `./script/pi-image`: if the `icarus-pi:<product version>` image is missing, it
gets built. The key is needed so pi in the container can call the provider; `~/.pi` is not mounted for that.
Instead of `DEEPINFRA_API_KEY` you can set `ICARUS_PI_API_KEY` — that is the general override.

`./script/server` reads `.env` from the checkout root; in a git worktree it also falls back to
the main checkout's `.env`. Already set environment variables beat the files.
In `.env` you can put the key and the provider choice, for example for DeepSeek:
`DEEPSEEK_API_KEY=...`, `ICARUS_PI_PROVIDER=deepseek`, `ICARUS_PI_MODEL=deepseek-flash`.

- panel: `http://127.0.0.1:8080` (the service serves it; `./script/server --debug` serves the debug
  bundle instead — readable names and console warnings, 62 MB of WASM)
- panel development with live rebuild: `cd crates/panel && trunk serve` — `http://127.0.0.1:5173`, proxies `/api`
- API: `http://127.0.0.1:8080/api/health`
- database: `127.0.0.1:55432` — deliberately not 5432: a packaged PostgreSQL may sit on the standard
  one. The port changes with a single variable: `ICARUS_PG_PORT=55433 ./script/server`.

`./script/server` keeps the data in `~/.icarus/data` and creates it when it is missing: pi sessions,
user workspaces and the master key are the same for every worktree, so they are not copied around.
`ICARUS_DATA_DIR` overrides the path; the service itself still defaults to `./data`.

`./script/server --port 8081` starts a second instance next to the first one — two panel builds in two
browser tabs. The first start on a port copies `~/.icarus/data` into `~/.icarus/data-<port>`: the same
people, chats and provider keys, but a database of its own (one embedded cluster per directory). The
master key stays a link to `~/.icarus/data/.secrets`; a live default cluster makes the copy a crash
snapshot, which PostgreSQL recovers. `./script/server --help` lists the flags.

The database is the service's own PostgreSQL (`--embedded`, the binaries come from the crate), so no
container is started for it. `ICARUS_DATABASE=external ./script/server` brings back the one from
`compose.yaml`; `./script/test` starts a container for itself either way.

Migrations are applied at start.

### Without a container: `--embedded`

`./script/server` runs this way by default; the flag is for a manual run of the binary:

```sh
cargo run -p icarus -- --embedded      # the cluster lives in $ICARUS_DATA_DIR/pg
```

`--embedded` replaces `DATABASE_URL`: the service starts PostgreSQL 17.5 from the bundled binaries
(`pglite-rs`) in the same data directory as `.secrets`, and applies the same migrations. One thing to
run, one directory to back up; the postmaster is a child process, stopped on SIGTERM together with the
service. A `kill -9` leaves it behind — the next start reports the locked cluster instead of guessing.

Two notes. The bundled server is 17.5 while `compose.yaml` gives 18; the schema uses nothing newer.
The binaries are unpacked once per version into `PGLITE_RUNTIME_DIR` (a temporary directory by
default, some 18 MB); the database itself lives in the data directory. And the library also has a
single-process mode (one connection, no child process): it is not used here, because it exits with
code 100 whenever stdout is not a pipe or a terminal, which a service cannot promise.

A repeated run starts with cleanup: `script/server` stops the container of the previous run and kills
its own processes on the ports. It does not touch anyone else's processes — it says who took the port.

## Delivery

`./script/bundle` builds the panel and the release binary, installs pi (`./script/pi` → `target/pi`,
from the same lockfile) and packs it all into `target/bundle/icarus-<version>-<target>.tar.gz`: the
`icarus` wrapper, `icarus-bin`, the `pi/` tree and `extensions/`. The pi tree stays in the delivery;
the production run does not come from it but from the Docker image — and in both places it is exactly
`pi.version` (1.8.0). Running needs Docker and a built image; the Dockerfile is in the repository
(`docker/pi/Dockerfile`), the image is tagged with the product version:

```sh
./script/pi-image    # on a machine with the repository: builds icarus-pi:<product version>
./script/browser-image # ... and icarus-moli:<product version>
./icarus
```

### Version

`MAJOR.MINOR` lives in `Cargo.toml`; the patch is the number of commits in history. `./script/version`
prints `0.1.<commits>`, so a release needs no version bump commit: releases are cut from main, where the
count only grows. The value is compiled in (`build.rs` sets `ICARUS_VERSION`) and returned by
`/api/health`; `./script/release` tags the current main commit as `v<version>`. `build.rs` also
records the short source revision (`revision`, from `ICARUS_REVISION` or git). `/api/health` stays
the fast public minimum (service, DB, version, revision); the admin-only `GET /api/diagnostics` and
Settings → Service status show Docker, the pi image, containers, discrepancies, users and the last
startup cleanup and watchdog tick.

The pi and Moli images are tagged with the same product version (`icarus-pi:<version>` and
`icarus-moli:<version>`); `pi.version` and `docker/browser/VERSION` are only the upstream pins inside
them and are recorded in their image labels. Production pins the images explicitly, e.g.
`ICARUS_PI_IMAGE=ghcr.io/trousev/icarus-pi:<version>` and
`ICARUS_BROWSER_IMAGE=ghcr.io/trousev/icarus-moli:<version>`.

## Production

A tag `v<version>` starts `rust-release.yml`, which builds and pushes all three images to GHCR:

| Image | Dockerfile | What it is |
|---|---|---|
| `ghcr.io/trousev/icarus:<version>` | `docker/service/Dockerfile` | the service with the panel embedded; carries the Docker CLI |
| `ghcr.io/trousev/icarus-pi:<version>` | `docker/pi/Dockerfile` | pi from the lockfile; one container per conversation |
| `ghcr.io/trousev/icarus-moli:<version>` | `docker/browser/Dockerfile` | Moli browser engine; one container per chat |

All are `linux/amd64`. Make the three GHCR packages public after the first release, or log the host in
to `ghcr.io` with a read-only token; otherwise `docker pull` fails.

### Install

A host with Docker and the compose plugin, a port for the service, and an SSO proxy in front that
sets the `Remote-User` header. `compose.production.yaml` is the whole stack. Its state lives in
three bind-mounted host directories: `ICARUS_DATA_PATH` holds the installation (chats, sessions,
`.secrets`), `ICARUS_CONFIG_PATH` the service config, and `ICARUS_PG_PATH` the database (Postgres
is `pgvector/pgvector:pg18`). Only `127.0.0.1:${ICARUS_PORT}` is published.

1. Take the compose file and `.env.example` from the release tag, with a `.env` next to them:

```sh
curl -fsSLO https://raw.githubusercontent.com/trousev/icarus/v<version>/compose.production.yaml
curl -fsSLO https://raw.githubusercontent.com/trousev/icarus/v<version>/.env.example
cp .env.example .env
```

Edit `.env`:

```dotenv
ICARUS_VERSION=<version>
ICARUS_COMPOSE_PROJECT=icarus              # change to run another stack beside it
ICARUS_PORT=8080
ICARUS_DATA_PATH=/var/media/icarus/data   # default /srv/icarus/data
ICARUS_CONFIG_PATH=/var/media/icarus/config # default /srv/icarus/config
ICARUS_PG_PATH=/var/media/icarus/pg         # default /srv/icarus/pg
POSTGRES_PASSWORD=<secret>
DATABASE_URL=postgres://icarus:<secret>@postgres:5432/icarus
DOCKER_GID=<gid>            # getent group docker | cut -d: -f3
# ICARUS_UID=1000           # who the service and pi run as, and who owns the data
# ICARUS_GID=1000
# ICARUS_API_KEY=...        # optional: /v1 then requires Authorization: Bearer
# ICARUS_URL=https://icarus.example/  # optional: external panel address for links in chat
```

`ICARUS_VERSION` pins all three images: one number names the service, pi and Moli. The three path defaults
live in `/srv/icarus`; use any absolute host paths you want, for example on a larger disk.
The data directory is mounted at the same absolute path inside the container so pi containers on
the host daemon receive it directly. Create the directories before starting:

```sh
mkdir -p "${ICARUS_DATA_PATH:-/srv/icarus/data}" "${ICARUS_CONFIG_PATH:-/srv/icarus/config}" "${ICARUS_PG_PATH:-/srv/icarus/pg}"
```

2. Pull all three images and start. The pi and Moli images are not compose services, so they are
pulled explicitly:

```sh
docker compose -f compose.production.yaml pull
docker pull "ghcr.io/trousev/icarus-pi:$ICARUS_VERSION"
docker pull "ghcr.io/trousev/icarus-moli:$ICARUS_VERSION"
docker compose -f compose.production.yaml up -d --wait
```

Migrations run at start; `--wait` returns when both health checks pass. The first start seeds
`/etc/icarus/config.yaml` with `panel.userHeader: Remote-User`; when the proxy sets another header,
write the file and restart:

```sh
docker compose -f compose.production.yaml cp config.yaml icarus:/etc/icarus/config.yaml
docker compose -f compose.production.yaml restart icarus
```

3. Check it: `curl -fsS http://127.0.0.1:8080/api/health` (the `ICARUS_PORT` from `.env`) answers
`{"ok":true,"version":"<version>","db":true}`, and the panel opens through the proxy. A chat answers
`503` until an administrator adds an AI provider on the Providers screen.

4. Make yourself an administrator. Whoever the proxy passes in is created as `guest`, which the panel
answers with the refusal screen; promote the first person once, and the rest is in the panel:

```sh
docker compose -f compose.production.yaml exec postgres psql -U icarus -d icarus \
  -c "UPDATE app_user SET role='admin' WHERE external_id='<Remote-User>'"
```

### Update and rollback

Bump `ICARUS_VERSION` in `.env`, then pull and recreate:

```sh
docker compose -f compose.production.yaml pull
docker pull "ghcr.io/trousev/icarus-pi:$ICARUS_VERSION"
docker pull "ghcr.io/trousev/icarus-moli:$ICARUS_VERSION"
docker compose -f compose.production.yaml up -d --wait
```

Or deploy from a checkout over SSH with the pinned version of that checkout:

```sh
./script/deploy user@server:/path/to/folder
```

The remote folder is the compose folder. When it has no `.env`, the script generates one with a
random `POSTGRES_PASSWORD`, a matching `DATABASE_URL`, `DOCKER_GID` from the host's Docker socket
or `docker` group, `ICARUS_PORT=8080`, the deployed `ICARUS_VERSION`, the compose project name
(`ICARUS_COMPOSE_PROJECT=icarus`) and the data paths. The paths default to `/srv/icarus/data`,
`/srv/icarus/config` and `/srv/icarus/pg`; override them with `ICARUS_DATA_PATH`,
`ICARUS_CONFIG_PATH` and `ICARUS_PG_PATH` in the local environment when generating `.env`.
If `ICARUS_URL` is passed to `script/deploy`, the external panel address is written to `.env`
too; the deploy workflow does not override deployment settings and leaves project, paths, port
and `ICARUS_URL` to the server's `.env`. If `.env` already exists, `ICARUS_VERSION` is updated
(and `ICARUS_URL` only when the variable is provided). The script uploads
`compose.production.yaml` from the checkout, creates the configured host directories, validates
the stack with `docker compose config`, and backs up the running installation under
`<folder>/backups/<timestamp>/` (`icarus.sql.gz`, `icarus-data.tgz`, `icarus-config.tgz`, the old
`.env` and compose file). It then pulls the service, pi and Moli images for `./script/version`, updates
`ICARUS_VERSION` in `.env`, runs `docker compose pull` and `up -d --wait`, and verifies the running
service image, the pi and Moli images and `/api/health` with the expected version. If the update fails it
restores the previous `.env` and compose file and tries `up -d --wait`; migrations are forward
only, so a rollback across a destructive migration is still a restore from the backup above.
The server needs Docker with the compose plugin and access to GHCR (run `docker login ghcr.io`
there if the packages are private). Publish the release first with `./script/release`.

Pushes to `main` also run the `Rust deploy` workflow: it builds the images for
`./script/version`, then runs `./script/deploy` against
`trousev@$DEPLOY_HOST:/home/trousev/deployments/icarus-rust` with the production environment's
`DEPLOY_HOST` and `DEPLOY_SSH_SECRET`, project `icarus-rust` and data paths under
`/var/media/icarus`.

Rollback: point `ICARUS_VERSION` at the previous release and repeat.

### Data directories, backup and user

The stack bind-mounts `ICARUS_DATA_PATH`, `ICARUS_CONFIG_PATH` and `ICARUS_PG_PATH` from the host
(defaulting to `/srv/icarus/data`, `/srv/icarus/config` and `/srv/icarus/pg`). The data directory
is mounted at the same absolute path inside the container, because pi is a sibling container on
the same daemon and the service hands it that host path directly. The same works with a named
volume via `ICARUS_DATA_VOLUME`, but the production compose uses host paths so the data and the
database can live on another disk.

Back up before a release with a destructive migration; expand/contract is the rule for the schema:

```sh
docker compose -f compose.production.yaml exec postgres pg_dump -U icarus icarus | gzip > icarus.sql.gz
tar czf icarus-data.tgz -C "${ICARUS_DATA_PATH:-/srv/icarus/data}" .
tar czf icarus-config.tgz -C "${ICARUS_CONFIG_PATH:-/srv/icarus/config}" .
```

Restore is the same in reverse: `tar xzf` back into the directory, `gunzip -c icarus.sql.gz |` into
`psql`. `.secrets` lives in `ICARUS_DATA_PATH` — without it the stored keys are unreadable.
For PostgreSQL, back up with `pg_dump` rather than copying `ICARUS_PG_PATH` while the database is
running.

`ICARUS_UID`/`ICARUS_GID` say who runs and owns all of it; the entrypoint re-owns the data directory
when the number changes. The service controls the host Docker daemon through the socket — the price of
running pi in containers — so the port must stay behind the proxy.

## Checks

```sh
./script/lint       # rustfmt, clippy -D warnings, translation check (service and panel)
./script/test       # cargo test for the service (needs a database — starts one itself) and the panel
./script/translate  # fill missing panel translations (needs DEEPSEEK_API_KEY)
```

The service tests are integration tests: `#[sqlx::test(migrations = false)]` creates a temporary
database, then `Migrator::up` applies the SeaORM schema. pi in tests is the fake process
`tests/fake_pi` (Python 3, JSONL RPC without network). The panel tests cover the pure logic —
routing, markdown, titles and the stream folding — and run with `cargo test` in `crates/panel/`.

A single binary with the panel inside: `./script/panel --release && ./script/limit cargo build --release`.

## Memory

Several worktrees build at the same time, and one unconstrained build takes the whole machine with
it. Two numbers keep a build small: `jobs = 2` in `.cargo/config.toml` and the 3 GB cgroup that
`./script/limit` puts around it — `./script/lint`, `./script/test`, `./script/panel`,
`./script/server` and `./script/bundle` go through it. Two jobs keep a cold
`cargo test --workspace` from spawning enough rustc and rust-lld to hit the cap. The agent sandbox
gives pi and all its children 4 GB, so the cap leaves 1 GB for pi. A bare `cargo build` gets the
jobs limit but not the cgroup; when it matters, wrap it:
`./script/limit cargo build --release`.

The machine also has one global build queue. The `cargo`, `rustc` and `cargo-clippy` wrappers on
`PATH` take an exclusive `flock` on
`${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/agent-build.lock` for every build-like command, so only
one agent compiles at a time across all worktrees. Waiting is expected: a queued build sleeps in
userspace and is not hung, so do not kill or retry it. `cargo run`, `cargo test` and `cargo bench`
release the lock after the build and run outside it; doc tests stay locked.

