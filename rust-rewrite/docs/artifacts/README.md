# Artifacts, end to end

Screenshots from a local run (`./script/server --port 8081 --debug`) with the `artifact` plugin
switched on and a real model behind it.

## What an artifact is

An artifact is an HTML document with an id, owned by the server, not by the workspace. It has a
row in the left panel (`artifact.html`), a hidden chat that edits it, and a published bundle in
the plugin's own table: the document plus any extra files it refers to. The panel renders the
published page in an iframe, so relative links such as `style.css` work and the document's own
markup cannot leak into the panel.

Artifact pages still get a working `window.localStorage`, without letting them into the panel's
origin. The server injects a synchronous `Storage`-shaped shim into the sandboxed page before any
artifact script runs, with the initial snapshot embedded as JSON. The shim reads and writes an
in-memory map immediately, and sends a full snapshot to the parent panel through `postMessage`.
The panel persists it through the plugin route `GET/PATCH
/api/plugins/artifact/data/artifacts/{item}/storage`; PATCH applies per-key changes atomically, so two open tabs (for example the artifact and its full-screen view) do not overwrite each other's keys. The storage is private to the authenticated
person and the artifact (`artifact_id`, `user_id`), is capped at 256 entries and 256 KiB total, and
never creates an artifact version. Anonymous viewers get in-memory storage only. The panel keeps
the artifact in its `sandbox="allow-scripts"` iframe, so the page still has an opaque origin and
cannot read the panel DOM, cookies, or API; full screen opens through `/objects/{id}?fullscreen=1`
so the same bridge is present.

The model still edits artifacts as if they were local files. The difference is the working copy:
the server copies the published bundle to `/workspace/artifacts/<artifact id>/`, the model changes
`index.html` with pi's built-in `read`, `edit` and `write`, and the artifact plugin publishes the
changed copy back.

## The tools

| Tool | When |
|---|---|
| `list_artifacts()` | See the 50 newest artifacts the person can access with their ids, titles, roles and archive state. |
| `search_artifacts(query)` | Find up to 20 accessible artifacts whose title or visible document text contains the query, with a match note. |
| `publish_artifact(title, local_html, additional_files)` | A new artifact becomes a panel object. Creates its own hidden chat; the current chat does not change. |
| `update_artifact(artifact_id, title, local_html, additional_files)` | The document or its files changed, and a published artifact is already open (or was fetched). |
| `fetch_artifact(artifact_id)` | Work on an existing artifact from another chat: fetch it first, which clears `/workspace/artifacts/<id>/` and fills it with the published copy. |

The prompt in an artifact's own chat already fetches the working copy before the turn, so that
chat only needs `read`/`edit`/`write` and `update_artifact`. Other chats do not carry the
person's artifact list; when the person names an existing artifact, the model looks it up with
`search_artifacts` or `list_artifacts`, then calls `fetch_artifact` first.

## The artifact screen and the chat that edits it

The object in the left panel is `artifact.html`, rendered by the artifact plugin. The chat on the
right is a hidden chat: it is not a row in the sidebar, and the panel mounts the same
`Conversation` component the main screen uses. The person asked for a new heading; the model read
`/workspace/artifacts/<id>/index.html` and changed it with pi's built-in `edit` tool, then
published it with `update_artifact`, and the document updated beside the chat. The chat's
collapsed tool group counts the `read`, `edit` and `update_artifact` calls.

![The artifact screen with the chat beside it](live-edit.png)

## Creating an artifact from an ordinary chat

The person wrote "Make this an artifact" in a normal chat. The model used the built-in `write`
tool to create a small skeleton under `/workspace/drafts/`, added the sections with the built-in
`edit` tool, and called `publish_artifact` with the title and the local HTML path. The published
copy lives in the plugin's table; the draft stays a workspace file, and the only files under
`/workspace/artifacts/` are fetched working copies. That created the artifact in the left
panel with its own hidden chat. The source chat ("Artifact demo") stayed exactly as it was; the
new artifact opens on its own document and chat.

![An artifact created from a chat](created-from-chat.png)

## A bundle with its own stylesheet

The document may link extra files: `publish_artifact` stores them next to the document and serves
them from the artifact URL, so `style.css` keeps resolving. The panel renders the published page
in an iframe, isolated from the panel's own styles and scripts.

![An artifact with its published stylesheet](published-bundle.png)

## History and restore

Every publish, inline edit and restore is snapshotted in the plugin's `artifact_version` table.
The history tab lists the versions newest first, marks the current one, and lets the person
select an older snapshot to preview it in the document pane with inline editing off. Restoring
happens from that preview and asks for confirmation first; a restore never rewrites history, it
adds a new current version. Each
version carries a title and a one-sentence description written by one cheap model call over a diff
between the previous and the new bundle. The prompt asks for JSON, sent as a strict
`response_format` when the provider supports it, with a prompt-only retry and a deterministic
fallback when the model is unavailable or the answer is not valid JSON.

The tab lives in the artifact panel beside the chat, matching the design's two-icon tab pill.

![The artifact history tab](history.png)

## An object is renamed, pinned and filed like a chat

The object menu works on the panel item, not on a chat: rename, pin and folders are the same
actions the sidebar offers for conversations.

![The object menu](object-menu.png)

## Scheduled artifacts

A scheduled task is an artifact created with a saved prompt and a repeat rule; it keeps all
artifact behaviour. Only such an artifact has the **Schedule** (prompt, repeat rule, time zone,
enabled, next/last run) and **Runs** (chats started by the scheduler, readable and read-only)
tabs. Ordinary artifacts have just Chat and History and cannot be given a schedule. The schedule
runs through a host-scheduled job that wakes at the earliest due artifact instead of polling. The
design and the confirmation-gated tools are in [`../scheduled-tasks.md`](../scheduled-tasks.md).
