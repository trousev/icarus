# Legacy data migration: pack on the old server, unpack into the new one

The move from the TypeScript Icarus to the Rust rewrite is two stages with a versioned exchange
folder between them:

1. **Pack (legacy):** `./script/export` reads an old installation (`config.yaml`, `.env`/`keys.json`
   and `dataDir`) without changing it and writes an `icarus-legacy-export` v1 folder.
2. **Unpack (new):** `icarus import <folder>` reads that folder into the new PostgreSQL database and
   `dataDir`, reports what was imported/skipped, verifies source vs destination counts, and can be
   run again safely.

Everything is JSON and Markdown files in folders (plus attachment/artifact bytes where needed). The
format is declared by `manifest.json` (`format: "icarus-legacy-export"`, `version: 1`) and documented
below so another importer or a manual review does not have to guess.

## Commands

On the old server, from the legacy repository root:

```sh
./script/export --config config.yaml --out ./icarus-export
# optional:
./script/export --config config.yaml --out ./icarus-export --dry-run
./script/export --config config.yaml --out ./icarus-export --no-secrets
```

`--dry-run` validates and counts without writing; `--no-secrets` omits `secrets.json` (the importer
then leaves keys for the administrator to re-enter). The pack is read-only on the old installation.

On the new service, with its config/data directory selected the same way as the service itself
(`ICARUS_CONFIG`, `ICARUS_DATA_DIR`, `--embedded` or `DATABASE_URL`):

```sh
# inventory only: no database connection, no files written
./target/debug/icarus --embedded import ./icarus-export --dry-run

# real import into a running or fresh installation (embedded PostgreSQL in ICARUS_DATA_DIR/pg)
./target/debug/icarus --embedded import ./icarus-export --json

# or a built service binary from the release delivery
./icarus-bin --embedded import ./icarus-export
```

The import takes a pre-import backup by default under `<dataDir>/import-backups/<timestamp>/`; pass
`--no-backup` only when the target is known to be empty and disposable. The command exits non-zero
when an entity failed or post-import verification did not match; otherwise it prints the report
(counts imported/skipped, warnings, unsupported items, verification). `--from <folder>` is an alias
for the positional folder.

## The intermediate format (v1)

```
manifest.json                 format, version, counts, unsupported[], notes[], nonGoals[]
installation.json             users, providers, model roles, search providers, MCP, settings
secrets.json                  optional, mode 0600; provider/search/MCP keys (never the Telegram token)
persona/legacy-icarus.md      reference copy of the old icarus.md (not applied over the new split persona)
users/
  <externalId>/
    profile.json              legacy profile reference (the normalized fields live in installation.users)
    folders.json              chat folders (id, name, createdAt, collapsed)
    tasks.json                legacy scheduled tasks (prompt, repeat, enabled, nextRunAt, ...)
    skills.json               personal skills (name, description, body, enabled, shared)
    skills-files/...          raw SKILL.md files for inspection/recovery
    memory/
      index.json              file list, descriptions, git line dates and git log summaries
      files/<path>.md         personal memory markdown, verbatim
    incoming/<name>           files from the old incoming folder
    chats/<key>/
      chat.json               metadata, sessions chain, messages[], attachment references
      attachments/<index>-... attachment bytes referenced by a message
shared-memory/
  index.json, files/...       family/shared memory markdown and provenance
shared-skills/
  registry.json, shares/...   legacy skill shares and raw snapshots (per-user prefs are noted as collapsed)
artifacts/<slug>/
  artifact.json               title, owner, entry, ACL, publicId (reported unsupported), files[]
  index.html                  HTML document
  files/...                   additional files (text files are imported; binary files are skipped and reported)
```

`manifest.json` also records **unsupported** items explicitly with `kind`, `source` and `reason`:
non-HTML artifacts (the new artifact plugin is HTML-only), skill bundle files beyond `SKILL.md`,
missing session files, unsupported providers, MCP headers/OAuth/stdio secrets that the new model
cannot represent, and any other item that would otherwise disappear silently. Notes record
intentional losses or manual follow-ups (public links, legacy `/v1` API key, the Telegram bot
token, cross-person skill preferences, re-auth for OAuth MCP servers).

## Mapping

| Legacy | New | Notes |
|---|---|---|
| `users` in `config.yaml` (`admin` flag) | `app_user.external_id`, `role` = `admin`/`user` | Old admins become new admins; everyone else `user`. |
| `profile.json` (`language`, `uiLanguage`) + `userLanguage` default | `app_user.bot_language`, `ui_language` | Per-user profile overrides the installation default. |
| `telegram.mapping` (username → person) | `app_user.telegram` | Normalized without `@`, lower case; unique per person. |
| `env.TZ` | `app_user.timezone` | Applied to imported people; invalid zones are ignored. |
| `models` tiers (`strong`, `fast`, `check`, `vision`) | `ai_provider` + `ai_provider_model` + `model_role` | `strong` → `main`, `fast` → `cheap`; legacy `thinking` maps to `off/low/medium/high/max`. `check`/`vision` have no separate new role but their models stay available. |
| `speech` provider/model | `transcription` role + provider model | Uses the same provider key. |
| Provider keys (`.env`, `keys.json`, `auth:`) | vault `ai_provider/<slug>` | Provider slug is derived from the API URL exactly like the panel does. Unknown provider kinds are reported unsupported. |
| Search keys/env providers and router state | `plugin_websearch` providers/router + vault `websearch/*` | Legacy keyless `you-free` is migrated when enabled. |
| `TELEGRAM_BOT_TOKEN` / `telegram.token` | not migrated | Deliberately neither exported nor imported: the old bot keeps running while both services run in parallel. Enter the token in the new panel's Service settings when switching over. |
| `users/<id>/chats.json` (and session chain) | `chat`, `chat_message`, `panel_item`, `chat_folder`, `channel_place` | Messages are the pi message snapshots in order; `/clear` becomes a `clear` divider row. Channel is `last_channel`; archive/folder/title/creation times are kept. A chat with no real messages (only `/clear` dividers count as no messages) whose session file is listed as missing in the export is imported as a hidden row without a `panel_item` or Telegram `channel_place`, so it does not appear as an empty ghost in the sidebar; re-importing removes a stale panel item and binding, unless the chat already gained messages in the new panel, and restores the item if a fixed export no longer reports the session file as missing. Legacy Telegram private places become `channel_place` rows; group chats are kept as chats without a bot binding (new Telegram supports private chats/topics). |
| Legacy task chats (`task` mark) | hidden read-only run chat + `plugin_artifact.artifact_run` | The parent scheduled task becomes a scheduled artifact (see below). |
| Artifact edit chats (`artifact` slug) | the artifact's hidden edit chat | The conversation history continues in the new hidden artifact chat. |
| Attachments (`incoming/`, message attachment note) | `chat_attachment` + `<data>/chats/<chat>/sessions/uploads/<uuid>` | Old prompt note is rewritten to `[icarus:attachments]` with new upload paths; unreferenced incoming files go to `<data>/users/<user>/workspace/incoming/`. |
| `memory/*.md` + `shared/` | `plugin_memory.memory_entry` (personal/group) + `memory_file` + `memory_version` | One legacy file becomes one new memory file named by its full path with `/` replaced by `:` (`people/vita.md` → `people:vita.md`), so each file keeps its own name instead of collapsing a folder into one shelf. List bullets/paragraphs become facts under that file name; frontmatter/headings are dropped (the first heading and the old index description are kept in `memory_file` for filename-aware search); `[YYYY-MM]` age tags are stripped. Git blame line dates seed entry timestamps. Shared memory goes to a group **Family** containing all imported people. A baseline history snapshot is written per file. Embeddings are computed when an `embedding` role exists; otherwise the report tells the admin to run **Reindex Knowledge** after choosing one. Re-importing an older memory import deletes its stem-prefixed rows and upgrades them to one-file-per-file layout. |
| Personal skills (`pi-agent/skills`, `.disabled/`) | `plugin_skills.skill` / `skill_version` / `skill_preference` + `object_access` | Shared skills become global viewer access; personal ones stay owned by their author. Disabled stays disabled as a personal preference of the people who could see it. Names/descriptions/bodies are validated; invalid/empty skills are skipped and reported. Legacy bundle files are reported unsupported. |
| Global `config.yaml` MCP + `dataDir/mcp` store | `plugin_mcp.server` / `server_preference` + vault `mcp/bearer.*` + `object_access` | HTTP bearer servers map to `auth=bearer`; stdio command/args map to `transport=stdin`; shared servers become global viewer access, personal ones stay owned. Disabled stays disabled as a personal preference. OAuth servers are imported without tokens (re-login needed). Custom headers/stdio env/per-user shared credentials are reported unsupported. Hidden built-in servers (artifacts/Maple) are not imported as MCP rows because their abilities moved to plugins. |
| `artifacts/<slug>/` | `plugin_artifact.artifact`, `artifact_version`, hidden chat, panel item, `object_access` | Only HTML artifacts are imported; Markdown/image artifacts are skipped and listed in `unsupported`. `.folder-acl.json` owner becomes the owner grant; family `read`/`write`/`admin` become a `registered` grant as `viewer`/`editor`. Public links and binary bundle files are reported unsupported. |
| `scheduled-tasks.json` | scheduled `plugin_artifact.artifact` (`schedule_prompt`, `schedule`, `schedule_timezone`, `schedule_enabled`, `next_run_at`) | The repeat rule (`once`/`daily`/`weekly`/`cron`) is preserved. The initial published HTML is a simple article with the task name and prompt; runs update it through the artifact workflow. Historical run chats become hidden read-only chats with `artifact_run` rows. |
| `sessionIdleMinutes` | `service_setting` `pi.idle_timeout_seconds` | Converted from minutes to seconds. |
| Legacy prompt blocks / `icarus.md` | Built-in **Icarus** persona in `plugin_personas` + plugin/engine prompt sections | See below. |

### Prompt split (also carries issue #311)

The old `icarus.md` mixed the character with memory, tool, artifact, skill, channel and language
instructions. In the rewrite the base character is a bundled persona (`plugin_personas.persona` with
`builtin = true`, seeded by migration `0005_builtin_persona`) and the other blocks belong to their
owners:

- persona soul: character, humor, voice, topic discipline, hands/boundaries — bundled
  `crates/plugins/personas/src/icarus.md`;
- memory rules: `memory` plugin;
- artifacts: `artifact` plugin;
- skills catalog: `skills` plugin (enabled skills with `/agent/skills/<name>/SKILL.md`);
- MCP: `mcp` plugin; web search: `websearch`; clock/subagents: their plugins;
- language: engine `language_rule`;
- private mode: engine rule.

Resolution: a personal persona beats a group persona, which beats an authored service-wide persona,
which beats the built-in **Icarus** persona. The built-in row is visible to everyone, editable only
by administrators (text/name), cannot be moved away from the service audience, and cannot be
deleted. `personas` ships switched on in a fresh installation so the product speaks as Icarus from
the first run; switching the plugin off removes its contribution and the soul stays empty (D7).
The old `icarus.md` file from an export is kept as `persona/legacy-icarus.md` for reference.

## pi session files are derived state

PostgreSQL is the canonical conversation store; pi's session file under
`<dataDir>/chats/<chatId>/sessions/` is harness state materialized before pi starts. The importer
does not need to carry raw session files: when the chat is continued (or after a lost data
directory, a database restore or a pi update), the service writes a current-format session file
from the `chat_message` rows of the active session id. If a file for that id is empty or corrupt
while the database has history, it is moved aside as `.quarantine-*` and rebuilt from the database.
A pi turn whose snapshot no longer contains already stored messages is refused instead of
overwriting the conversation. The format adapter is checked against the real pinned pi image by
`icarus --test pi_bridge` (`ICARUS_DOCKER_TESTS=1`), so a pi upgrade that changes the on-disk
schema fails the test instead of silently starting a fresh session.

## Idempotency, checkpoints and conflicts

- Deterministic UUIDs are derived from natural keys (for example `user:<externalId>`,
  `chat:<externalId>:<conversationId>`, `artifact:<owner>:<slug>`, `skill:<owner>:<legacyId>`).
  Rows are upserted by those ids or by natural unique keys (`conversation_id`, folder id, provider
  slug, skill name, MCP name), so a repeated import never duplicates entities.
- Each source item has a checksum in `import_checkpoint` (`source`, `entity`, `source_id`,
  `checksum`). An item whose checksum is unchanged is skipped; the checksum is written only after
  the item succeeds, so an interrupted import resumes at the failed item on the next run. Changing
  a source file changes its checksum and re-imports that item; upserts keep it duplicate-free.
- Conflicts with existing destination rows are resolved by natural key: users merge by
  `external_id` (profile/role updated from the export, existing Telegram kept when the export has
  none), chats reuse an existing `conversation_id`, providers update by URL slug, model roles and
  service settings overwrite with the exported value, skills/MCP servers with a conflicting unique
  name are skipped with a warning. Existing unrelated data is left alone. Re-running after the
  source changed updates the source-owned rows; it does not delete rows created in the new panel.
- After the import the command runs verification queries for users, folders, chats, messages,
  memory entries, skills, artifacts, providers and MCP servers and reports source vs destination
  counts. A mismatch or any entity error makes the CLI exit non-zero.

## Backups, partial failures and rollback

Before a real import the tool writes `<dataDir>/import-backups/<timestamp>/`:

- `db.json` — a logical JSON snapshot of every `public` and `plugin_*` table (for inspection and
  manual recovery);
- copies of the writable data areas (`avatars`, `chats`, `users`, `plugins`) and `.secrets`.

Production installations should still take their usual `pg_dump` + data-directory backup before a
migration; the built-in snapshot is a safety net for a fresh installation, not a replacement for a
database backup. Each entity is processed independently and errors are collected in the report:
one bad item does not roll back already imported entities, and running the import again resumes.
Rollback on a fresh target is: stop the service, restore the backup directory (or simply discard a
new empty installation and recreate it). On a target with existing data use `pg_dump`/volume restore
plus the backup directory.

## Explicit non-goals and unsupported items

- **Workspace contents are not exported or imported** (product decision): users start with an empty
  new workspace and refill their own files. Only service-owned data travels (memory, skills,
  artifacts, chats and their attachments, profiles, settings).
- **Artifacts are HTML-only** in the new plugin. Markdown/image artifacts and binary additional
  files are reported in `unsupported`; text additional files (`css`, `js`, `svg`, `json`, ...) are
  carried into the artifact bundle.
- **MCP feature parity is not attempted.** Server rows that fit the new model are carried (HTTP
  bearer, stdio command); arbitrary headers, stdio env secrets, OAuth tokens and per-person shared
  credentials are reported and handled on the new MCP page.
- **Public artifact links, legacy `/v1` API key, skill bundle files and per-person skill prefs** are
  reported; they require a manual follow-up or are intentionally dropped.
- Keys are sealed into the new installation's own vault with its own `.secrets` master key; they are
  never stored in the database in plaintext and are not copied between vaults at runtime.

## Verification and tests

- `crates/icarus/tests/import.rs` builds a legacy-style export fixture and proves: dry-run reports
  counts/unsupported without writing; full import maps every entity into the new tables/files;
  post-import verification passes; a second run uses checkpoints and changes no row counts.
- `packages/service/test/export-legacy.test.ts` packs a small old-style installation and checks the
  produced folder, counts, secrets and unsupported report.
- A live round-trip can be repeated with a temporary legacy `config.yaml`/`dataDir`:
  `./script/export` → `icarus --embedded import --dry-run` → `icarus --embedded import` into a
  free data directory, then open the new panel on the imported people/chats/plugins.
