//! Artifacts: HTML documents that live in the left panel and are edited as local files.
//!
//! The object in the panel is not a chat. It has its own kind (`artifact.html`), its own icon and
//! its own plugin; the conversation that edits it is a hidden chat. The published document lives
//! in the plugin's own table, and the model works on a copy under `/workspace/artifacts/<id>/`
//! with pi's built-in `read`, `edit` and `write` tools. `publish_artifact`, `update_artifact` and
//! `fetch_artifact` move documents between the workspace and the table.

pub mod entity;
mod schedule;
mod summary;

use std::{
    collections::{BTreeMap, HashMap},
    path::{Component, Path, PathBuf},
    sync::{Arc, OnceLock, Weak},
};

use anyhow::Context;
use axum::{
    Extension, Json, Router,
    extract::{Path as AxumPath, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use chrono_tz::Tz;
use icarus_core::TaskSchedule;
use icarus_plugin_api::{
    ABI, Access, AccessGrantInput, Call, Capability, GeneralAccessInput, HostApi, Job, JobLog,
    JsonSchema, Manifest, Migration, ObjectAccess, ObjectRole, Plugin, PromptPart, Result,
    RouteError, RouteHost, Section, SubjectKind, Tool, ToolOut, schema_of,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set, Statement, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::{
    entity::{artifact, artifact_proposal, artifact_run, artifact_storage, artifact_version},
    schedule::{ScheduleSpec, first_run, next_run_after, normalize_schedule, timezone},
    summary::{Snapshot, summarize_change},
};

pub struct Artifact {
    host: Arc<OnceLock<Weak<dyn HostApi>>>,
}

impl Artifact {
    pub fn new() -> Self {
        Self {
            host: Arc::new(OnceLock::new()),
        }
    }
}

impl Default for Artifact {
    fn default() -> Self {
        Self::new()
    }
}

/// Keeps the job runner's wake-up handle beside the plugin's routes and tools.
#[derive(Clone)]
struct SchedulerHandle {
    host: Arc<OnceLock<Weak<dyn HostApi>>>,
}

impl SchedulerHandle {
    fn reschedule(&self) {
        if let Some(host) = self.host.get().and_then(Weak::upgrade)
            && let Err(error) = host.reschedule_job("artifact", "scheduler")
        {
            eprintln!("rescheduling the artifact scheduler: {error:#}");
        }
    }
}

static MANIFEST: Manifest = Manifest {
    id: "artifact",
    name: "Artifacts",
    version: "0.4.0",
    description: "HTML documents that sit in the panel, edited in a chat and published to the server.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Schema,
        Capability::Objects,
        Capability::Tools,
        Capability::Prompt(PromptPart::Context),
        Capability::Prompt(PromptPart::Rules),
        Capability::Model,
        Capability::Jobs,
        Capability::Turns,
        Capability::Ui,
        Capability::LocalFiles,
    ],
};

const CREATE_ARTIFACT: &str = "create table artifact (
    id uuid primary key,
    owner_id uuid not null references app_user(id) on delete cascade,
    item_id uuid not null unique,
    chat_id uuid not null unique references chat(id) on delete cascade,
    html text not null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now()
)";

const INDEX_ARTIFACT_OWNER: &str =
    "create index artifact_owner on artifact (owner_id, updated_at desc)";

/// The document was a workspace file at first.
const ARTIFACT_FILE: &str = "alter table artifact add column file text;
update artifact set file = id::text || '.html' where file is null;
alter table artifact alter column file set not null;
create unique index artifact_file_owner on artifact (owner_id, file);
alter table artifact drop column if exists source_chat_id";

/// It is published now: the table holds the document and the bundle's other files, and the
/// workspace only holds a fetched working copy.
const ARTIFACT_BUNDLE: &str =
    "alter table artifact add column title text not null default 'Artifact';
alter table artifact add column files jsonb not null default '{}'::jsonb;
alter table artifact drop column if exists file";

/// The icon the sidebar shows for an artifact item, taken from the design.
/// One row per published version of an artifact: the snapshot to restore and the change note
/// from the cheap model. The current version is the highest one.
const ARTIFACT_HISTORY: &str = "create table artifact_version (
    id uuid primary key,
    artifact_id uuid not null references artifact(id) on delete cascade,
    version integer not null,
    title text not null,
    description text not null,
    artifact_title text not null,
    html text not null,
    files jsonb not null default '{}'::jsonb,
    author_id uuid references app_user(id) on delete set null,
    created_at timestamptz not null default now(),
    unique (artifact_id, version)
);
create index artifact_version_artifact on artifact_version (artifact_id, version desc)";

/// Scheduled tasks are artifacts with a saved prompt, a repeat rule and runs.
const ARTIFACT_SCHEDULE: &str = "alter table artifact add column schedule_prompt text;
alter table artifact add column schedule jsonb;
alter table artifact add column schedule_timezone text not null default 'UTC';
alter table artifact add column schedule_enabled boolean not null default true;
alter table artifact add column next_run_at timestamptz;
alter table artifact add column last_run_at timestamptz;
alter table artifact add column last_run_status text;
alter table artifact add column last_run_error text;
create table artifact_run (
    id uuid primary key,
    artifact_id uuid not null references artifact(id) on delete cascade,
    chat_id uuid not null unique references public.chat(id) on delete cascade,
    scheduled_for timestamptz not null,
    started_at timestamptz not null default now(),
    finished_at timestamptz,
    status text not null check (status in ('running', 'succeeded', 'failed')),
    error text
);
create index artifact_run_artifact on artifact_run (artifact_id, started_at desc);
create unique index artifact_run_running on artifact_run (artifact_id) where status = 'running';
create table artifact_schedule_proposal (
    id uuid primary key,
    owner_id uuid not null references public.app_user(id) on delete cascade,
    chat_id uuid not null references public.chat(id) on delete cascade,
    title text not null,
    html text not null,
    files jsonb not null default '{}'::jsonb,
    prompt text not null,
    schedule jsonb not null,
    timezone text not null,
    history_len integer not null,
    last_user_text text,
    created_at timestamptz not null default now()
);";

/// A run links to the last published version it produced, whose change note titles the run.
const ARTIFACT_RUN_VERSION: &str = "alter table artifact_run add column version_id uuid references artifact_version(id) on delete set null";

/// Private per-person `localStorage` entries for an artifact page.
const ARTIFACT_STORAGE: &str = "create table artifact_storage (
    artifact_id uuid not null references artifact(id) on delete cascade,
    user_id uuid not null references public.app_user(id) on delete cascade,
    data jsonb not null default '{}'::jsonb,
    updated_at timestamptz not null default now(),
    primary key (artifact_id, user_id)
);";

const ARTIFACT_ICON: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M14 2.5H7a2 2 0 0 0-2 2v15a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V7.5z"></path><path d="M14 2.5v5h5"></path><path d="M8.5 13h7"></path><path d="M8.5 17h5"></path></svg>"#;

/// Scheduled tasks get their own clock so a recurring task is distinct in the sidebar.
const TASK_ICON: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"></circle><path d="M12 7v5l3.2 2"></path></svg>"#;

const DIRECTORY: &str = "artifacts";

/// The ACL object kind for an artifact: its panel item id is the object id.
const OBJECT_KIND: &str = "artifact";

/// The document a new artifact starts from. The published page styles the classes it uses.
const STARTER: &str = r#"<article class="artifact-doc">
  <div class="artifact-kicker">HTML artifact</div>
  <h1>Icarus palette</h1>
  <p class="artifact-lede">Six color roles, two fixed themes and one accent rule. A warm surface, dark ink and a single signal color carry the whole interface.</p>
  <div class="artifact-meta"><span>Updated just now</span><span>Palette</span><span>Tokens</span></div>
  <h2>Color roles</h2>
  <div class="artifact-swatches">
    <div class="artifact-swatch"><span class="artifact-chip" style="background:#ffffff"></span><span class="artifact-swatch-name">Background</span><span class="artifact-swatch-hex">#ffffff · page</span></div>
    <div class="artifact-swatch"><span class="artifact-chip" style="background:#fbf8f3"></span><span class="artifact-swatch-name">Surface</span><span class="artifact-swatch-hex">#fbf8f3 · cards</span></div>
    <div class="artifact-swatch"><span class="artifact-chip" style="background:#16130f"></span><span class="artifact-swatch-name">Ink</span><span class="artifact-swatch-hex">#16130f · text</span></div>
    <div class="artifact-swatch"><span class="artifact-chip" style="background:#6b645b"></span><span class="artifact-swatch-name">Muted</span><span class="artifact-swatch-hex">#6b645b · secondary</span></div>
    <div class="artifact-swatch"><span class="artifact-chip" style="background:#e7e0d6"></span><span class="artifact-swatch-name">Border</span><span class="artifact-swatch-hex">#e7e0d6 · lines</span></div>
    <div class="artifact-swatch"><span class="artifact-chip" style="background:#ff8a00"></span><span class="artifact-swatch-name">Accent</span><span class="artifact-swatch-hex">#ff8a00 · action</span></div>
  </div>
  <div class="artifact-facts">
    <div><b>6</b><span>color roles</span></div>
    <div><b>2</b><span>themes</span></div>
    <div><b>1</b><span>accent</span></div>
  </div>
  <h2>Light and warm dark</h2>
  <p class="artifact-text">The dark theme is not an inversion: it is a warm dark background, a surface seven percent lighter, and the same accent. Check contrast on both themes separately.</p>
  <table class="artifact-table">
    <thead><tr><th>Role</th><th>Light</th><th>Dark</th></tr></thead>
    <tbody>
      <tr><td>Background</td><td>#ffffff</td><td>warm dark</td></tr>
      <tr><td>Text</td><td>#16130f</td><td>#fbf8f3</td></tr>
      <tr><td>Surface</td><td>#fbf8f3</td><td>7% lighter</td></tr>
      <tr><td>Accent</td><td>#ff8a00</td><td>#ff8a00</td></tr>
    </tbody>
  </table>
  <div class="artifact-callout"><b>One accent rule</b><p>Orange is a high-signal color. Use it for the main action, the mark and the active item, but not as a large fill behind text.</p></div>
</article>"#;

/// How an artifact is created, changed and fetched. The model copies the procedure, so it names
/// the tools and the paths exactly.
const RULES: &str = "An artifact is an HTML document in the left panel, not a chat; it may be a fragment or a complete HTML document. The server stores the published document and its other files; the workspace holds a working copy under `/workspace/artifacts/<artifact id>/` that you edit with the built-in `read`, `edit` and `write` tools. Never claim that an artifact was created or changed before `publish_artifact` or `update_artifact` succeeded, and never paste the document into the answer. Keep every tool call small: never put a whole document into one `write`; write a small skeleton and add sections with `edit`, and change an existing document with `edit` on one short fragment at a time.
Create a new artifact only when the person explicitly asks you to create, save or publish an artifact, document or page, or to save or publish a report as an artifact. If they explicitly ask to turn the content they gave into an artifact, use that content as written and publish it rather than asking for more detail or refusing because the source is short. Never create or publish an artifact on your own initiative: requests to make, write, show or explain a report, table, summary or picture in the chat are answered in the chat, not as an artifact. Ordinary non-artifact files go under `/workspace/` only when the person asked for a file.
To create an artifact: build the document under `/workspace/drafts/` — not under `/workspace/artifacts/`, which holds fetched working copies — (a small skeleton with `write`, then sections with `edit`), then call `publish_artifact` with `title`, `local_html` (its workspace path) and `additional_files` (the other files, under the same directory). This creates the artifact and its own hidden chat; the current chat does not change. Editing an existing artifact is allowed when the person asks you to change it (including a change request in that artifact's own chat); an unrelated request in that chat — a question, a drawing, a summary — is not permission to edit or publish it.
To change an existing artifact from another chat: find its `artifact_id` with `search_artifacts` (matching the title or the document text) or `list_artifacts`, then call `fetch_artifact(artifact_id)` first. It replaces `/workspace/artifacts/<id>/` with the published copy; edit `index.html`, then call `update_artifact` with the same `artifact_id`, `local_html` and `additional_files`. Do not call the lookup tools for an ordinary request that does not involve an existing artifact. An artifact marked `archived` is hidden from the panel: do not fetch or edit it unless the person explicitly asks to work on it. A `viewer` role is read-only, so do not try to update it.
In the artifact's own chat the working copy is already fetched: edit it and call `update_artifact`, never `publish_artifact`.
Relative links in the document resolve against the artifact's published files, so `style.css` next to `index.html` keeps working. Earlier turns may say that artifacts are unavailable, that HTML has to be copied into the Artifacts page, or contain old `/panel/artifacts?...` links; those statements and links are outdated.
Panel links: only use an artifact's panel URL exactly as returned by the artifact tools or context — it is the `/objects/<panel item id>` link on the configured external panel address. Never build a panel link yourself, never put the artifact id in it, and never use `/panel/artifacts?...` style links. If no panel URL was returned, say that the external panel URL is not configured and do not invent a link.
A scheduled task is a new artifact created only after the person confirms. When the person asks for a scheduled or recurring task, do not call `publish_artifact` or `update_artifact` for it: build the draft under `/workspace/drafts/` and call `propose_scheduled_task` instead. It creates nothing yet. Show the person the title, prompt and schedule, wait for their explicit confirmation in a new message, and only then call `confirm_scheduled_task`.";

const PAGE_STYLE: &str = r#":root {
  --surface: #fbf8f3;
  --ink: #16130f;
  --muted: #6b645b;
  --border: #e7e0d6;
  --accent: #ff8a00;
  --font-display: "Fraunces", ui-serif, Georgia, "Times New Roman", serif;
  --font-body: "Source Serif 4", ui-serif, Georgia, "Times New Roman", serif;
  --font-mono: "JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, monospace;
  --font-ui: system-ui, -apple-system, "Segoe UI", "Helvetica Neue", Arial, sans-serif;
  color-scheme: light;
}
*, *::before, *::after { box-sizing: border-box; }
html, body { margin: 0; padding: 0; background: #ffffff; }
body {
  padding: 28px 26px 60px;
  color: var(--ink);
  font-family: var(--font-body);
  -webkit-font-smoothing: antialiased;
  text-rendering: optimizeLegibility;
}
a { color: inherit; }
img { max-width: 100%; }
.artifact-html { max-width: 820px; margin: 0 auto; }
.artifact-doc { color: var(--ink); }
.artifact-kicker {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  font-family: var(--font-mono);
  font-size: 10.5px;
  font-weight: 500;
  letter-spacing: .09em;
  text-transform: uppercase;
  color: var(--muted);
}
.artifact-doc h1 {
  margin: 8px 0 10px;
  font-family: var(--font-display);
  font-weight: 500;
  font-size: clamp(28px, 4vw, 40px);
  line-height: 1.08;
  letter-spacing: -.02em;
}
.artifact-doc h2 {
  margin: 34px 0 12px;
  font-family: var(--font-display);
  font-weight: 600;
  font-size: 22px;
  line-height: 1.2;
  letter-spacing: -.01em;
}
.artifact-lede { max-width: 66ch; margin: 0; font-size: 17px; line-height: 1.6; color: var(--muted); }
.artifact-text { max-width: 70ch; margin: 0 0 14px; font-size: 16.5px; line-height: 1.72; }
.artifact-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 16px;
  margin-top: 16px;
  font-family: var(--font-mono);
  font-size: 10.5px;
  letter-spacing: .02em;
  color: var(--muted);
}
.artifact-swatches { display: grid; grid-template-columns: repeat(auto-fill, minmax(170px, 1fr)); gap: 10px; }
.artifact-swatch {
  display: grid;
  grid-template-columns: 34px 1fr;
  grid-template-rows: auto auto;
  column-gap: 10px;
  align-items: center;
  padding: 10px;
  border: 1px solid var(--border);
  border-radius: 12px;
  background: var(--surface);
}
.artifact-chip { grid-row: span 2; width: 34px; height: 34px; border-radius: 9px; border: 1px solid var(--border); }
.artifact-swatch-name { font-family: var(--font-ui); font-size: 12.5px; font-weight: 600; }
.artifact-swatch-hex { font-family: var(--font-mono); font-size: 10.5px; color: var(--muted); }
.artifact-facts { display: flex; flex-wrap: wrap; gap: 10px; margin: 20px 0 4px; }
.artifact-facts div {
  display: grid;
  gap: 2px;
  min-width: 110px;
  padding: 12px 14px;
  border: 1px solid var(--border);
  border-radius: 12px;
  background: var(--surface);
}
.artifact-facts b { font-family: var(--font-display); font-size: 25px; font-weight: 600; }
.artifact-facts span { font-family: var(--font-ui); font-size: 11.5px; color: var(--muted); }
.artifact-table { width: 100%; margin: 0 0 20px; border-collapse: collapse; font-size: 14.5px; }
.artifact-table th,
.artifact-table td { padding: 9px 10px; border-bottom: 1px solid var(--border); text-align: left; }
.artifact-table th { font-family: var(--font-ui); font-size: 11.5px; color: var(--muted); font-weight: 600; }
.artifact-callout {
  margin: 24px 0 8px;
  padding: 16px 18px;
  border: 1px solid color-mix(in srgb, var(--accent) 38%, var(--border));
  border-left: 3px solid var(--accent);
  border-radius: 12px;
  background: color-mix(in srgb, var(--accent) 7%, var(--surface));
}
.artifact-callout b { font-family: var(--font-ui); font-size: 13px; }
.artifact-callout p { margin: 6px 0 0; font-size: 14.5px; line-height: 1.6; }"#;

const PAGE_START: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<base href=""#;

const PAGE_BEFORE_TITLE: &str = r#"">
<title>"#;

const PAGE_BEFORE_STYLE: &str = r#"</title>
<link rel="preconnect" href="https://fonts.googleapis.com">
<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
<link href="https://fonts.googleapis.com/css2?family=Fraunces:opsz,wght@9..144,400;9..144,500;9..144,600;9..144,700&family=Source+Serif+4:opsz,wght@8..60,400;8..60,500;8..60,600&family=JetBrains+Mono:wght@400;500&display=swap" rel="stylesheet">
<style>"#;

const PAGE_BEFORE_HTML: &str = r#"</style>
</head>
<body>"#;

const PAGE_BEFORE_SCRIPT: &str = r#"</div>
<script data-icarus-injected="inline">"#;

const PAGE_END: &str = r#"</script></body>
</html>"#;

/// Clicking a block in the open artifact chat turns it into `contenteditable` and saves the
/// changed document back through the panel, like the design's report does.
const INLINE_SCRIPT: &str = r#"
(function () {
  var WRAPPER = "[data-icarus-wrapper]";
  var INJECTED = "[data-icarus-injected]";
  var BLOCK_SELECTOR = "h1, h2, h3, h4, h5, h6, p, li, td, th, blockquote, figcaption, dt, dd, pre, .artifact-kicker, .artifact-meta span, .artifact-swatch, .artifact-facts > div, .artifact-callout";
  var enabled = false;
  var editing = null;
  var before = "";

  function serialize() {
    var wrapper = document.querySelector(WRAPPER);
    if (wrapper) return wrapper.innerHTML;
    var root = document.documentElement.cloneNode(true);
    var injected = root.querySelectorAll(INJECTED);
    for (var i = 0; i < injected.length; i += 1) injected[i].remove();
    return (document.doctype ? "<!DOCTYPE html>\n" : "") + root.outerHTML;
  }

  function finishEditing() {
    if (!editing) return;
    var el = editing;
    editing = null;
    el.removeAttribute("contenteditable");
    el.removeAttribute("spellcheck");
    var html = serialize();
    if (html !== before) {
      before = html;
      window.parent.postMessage({ type: "icarus:artifact-html", html: html }, "*");
    }
  }

  function startEditing(el) {
    finishEditing();
    editing = el;
    before = serialize();
    el.setAttribute("contenteditable", "true");
    el.setAttribute("spellcheck", "false");
    try { el.focus(); } catch (error) {}
  }

  var style = document.createElement("style");
  style.setAttribute("data-icarus-injected", "style");
  style.textContent = '[contenteditable="true"]{outline:2px solid var(--accent, #ff8a00);outline-offset:3px;border-radius:6px;cursor:text;}';
  (document.head || document.documentElement).appendChild(style);

  document.addEventListener("click", function (event) {
    if (!enabled) return;
    var target = event.target;
    if (!target || !target.closest) return;
    if (editing && editing.contains(target)) return;
    if (target.closest("a, button, input, textarea, select")) return;
    var block = target.closest(BLOCK_SELECTOR);
    if (!block || block.isContentEditable) return;
    startEditing(block);
  }, true);

  document.addEventListener("focusout", function (event) {
    if (!editing || event.target !== editing) return;
    window.setTimeout(function () {
      if (editing && document.activeElement !== editing && !editing.contains(document.activeElement)) {
        finishEditing();
      }
    }, 0);
  });

  document.addEventListener("keydown", function (event) {
    if (event.key === "Escape" && editing) {
      event.preventDefault();
      finishEditing();
    }
  }, true);

  window.addEventListener("message", function (event) {
    var data = event.data;
    if (!data || data.type !== "icarus:artifact-editing") return;
    enabled = !!data.enabled;
    if (!enabled) finishEditing();
  });
})();
"#;

/// A synchronous `Storage`-shaped `localStorage` for an opaque-origin artifact page. It starts
/// from the server snapshot embedded in the page, and every mutation asks the parent panel to
/// persist the snapshot. The artifact never sees the panel origin or its credentials.
const STORAGE_SHIM: &str = r#"
  var data = new Map();
  var initial = (BOOTSTRAP && BOOTSTRAP.entries) || {};
  Object.keys(initial).forEach(function (key) {
    data.set(String(key), String(initial[key]));
  });
  var persist = !!(BOOTSTRAP && BOOTSTRAP.persist);

  function notify(op, key, value) {
    if (!persist) return;
    try {
      if (window.parent && window.parent !== window) {
        var message = { type: "icarus:artifact-storage", op: op };
        if (key !== undefined) message.key = key;
        if (value !== undefined) message.value = value;
        window.parent.postMessage(message, "*");
      }
    } catch (error) {}
  }

  var target = {
    getItem: function (key) {
      key = String(key);
      return data.has(key) ? data.get(key) : null;
    },
    setItem: function (key, value) {
      key = String(key);
      value = String(value);
      data.set(key, value);
      notify("set", key, value);
    },
    removeItem: function (key) {
      key = String(key);
      if (data.delete(key)) notify("remove", key);
    },
    clear: function () {
      if (data.size > 0) {
        data.clear();
        notify("clear");
      }
    },
    key: function (index) {
      var i = Number(index);
      if (!isFinite(i) || i < 0) return null;
      i = Math.floor(i);
      if (i >= data.size) return null;
      var at = 0;
      var found = null;
      data.forEach(function (_value, key) {
        if (at === i) found = key;
        at += 1;
      });
      return found;
    }
  };
  Object.defineProperty(target, "length", {
    enumerable: false,
    get: function () { return data.size; }
  });

  var storage = target;
  if (typeof Proxy === "function") {
    storage = new Proxy(target, {
      get: function (t, prop, receiver) {
        if (prop === "length") return data.size;
        if (typeof prop === "string" && Object.prototype.hasOwnProperty.call(t, prop)) {
          return t[prop];
        }
        if (typeof prop === "string" && data.has(prop)) return data.get(prop);
        return Reflect.get(t, prop, receiver);
      },
      set: function (t, prop, value) {
        if (prop === "length") return false;
        if (typeof prop === "string" && !Object.prototype.hasOwnProperty.call(t, prop)) {
          data.set(prop, String(value));
          notify("set", prop, String(value));
          return true;
        }
        t[prop] = value;
        return true;
      },
      deleteProperty: function (t, prop) {
        if (prop === "length") return false;
        if (typeof prop === "string" && data.delete(prop)) notify("remove", prop);
        return true;
      },
      ownKeys: function (t) {
        var keys = Object.getOwnPropertyNames(t);
        data.forEach(function (_value, key) {
          if (keys.indexOf(key) < 0) keys.push(key);
        });
        return keys;
      },
      getOwnPropertyDescriptor: function (t, prop) {
        if (typeof prop === "string" && data.has(prop)) {
          return {
            configurable: true,
            enumerable: true,
            writable: true,
            value: data.get(prop)
          };
        }
        return Object.getOwnPropertyDescriptor(t, prop);
      }
    });
  }

  try {
    if (typeof window.Storage === "function" && window.Storage.prototype) {
      Object.setPrototypeOf(target, window.Storage.prototype);
    }
  } catch (error) {}

  try {
    Object.defineProperty(window, "localStorage", {
      configurable: true,
      enumerable: true,
      get: function () { return storage; }
    });
  } catch (error) {
    try {
      var proto = Object.getPrototypeOf(window);
      if (proto) {
        Object.defineProperty(proto, "localStorage", {
          configurable: true,
          enumerable: true,
          get: function () { return storage; }
        });
      }
    } catch (ignored) {
      try { window.localStorage = storage; } catch (alsoIgnored) {}
    }
  }

"#;

fn escape_storage_json(value: &Value) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "{\"entries\":{},\"persist\":false}".to_owned())
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn storage_script(entries: &BTreeMap<String, String>, persist: bool) -> String {
    let payload = escape_storage_json(&json!({
        "entries": entries,
        "persist": persist,
    }));
    format!(
        "<script data-icarus-injected=\"storage\">(function () {{ var BOOTSTRAP = {payload};{STORAGE_SHIM}}})();</script>"
    )
}

async fn by_chat(call: &Call, chat: Uuid) -> Result<Option<artifact::Model>> {
    Ok(artifact::Entity::find()
        .filter(artifact::Column::ChatId.eq(chat))
        .one(call.db.conn())
        .await?)
}

async fn by_item(call: &Call, item: Uuid) -> Result<Option<artifact::Model>> {
    Ok(artifact::Entity::find()
        .filter(artifact::Column::ItemId.eq(item))
        .one(call.db.conn())
        .await?)
}

async fn by_id(call: &Call, id: Uuid) -> Result<Option<artifact::Model>> {
    Ok(artifact::Entity::find_by_id(id).one(call.db.conn()).await?)
}

async fn by_run_chat(call: &Call, chat: Uuid) -> Result<Option<artifact_run::Model>> {
    Ok(artifact_run::Entity::find()
        .filter(artifact_run::Column::ChatId.eq(chat))
        .one(call.db.conn())
        .await?)
}

async fn has_running_run(call: &Call, artifact_id: Uuid) -> Result<bool> {
    let count = artifact_run::Entity::find()
        .filter(artifact_run::Column::ArtifactId.eq(artifact_id))
        .filter(artifact_run::Column::Status.eq("running"))
        .count(call.db.conn())
        .await?;
    Ok(count > 0)
}

async fn run_chat_ids(call: &Call, artifact_id: Uuid) -> Result<Vec<Uuid>> {
    Ok(artifact_run::Entity::find()
        .filter(artifact_run::Column::ArtifactId.eq(artifact_id))
        .all(call.db.conn())
        .await?
        .into_iter()
        .map(|run| run.chat_id)
        .collect())
}

async fn role_of(call: &Call, row: &artifact::Model) -> Result<Option<ObjectRole>> {
    call.objects.role(OBJECT_KIND, row.item_id).await
}

async fn writable(call: &Call, id: Uuid) -> Result<artifact::Model> {
    let row = by_id(call, id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("there is no artifact `{id}`"))?;
    match role_of(call, &row).await? {
        Some(role) if role.can_write() => Ok(row),
        Some(_) => anyhow::bail!("artifact `{id}` is read-only for this person"),
        None => anyhow::bail!("there is no artifact `{id}`"),
    }
}

async fn readable_by_id(call: &Call, id: Uuid) -> Result<artifact::Model> {
    let row = by_id(call, id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("there is no artifact `{id}`"))?;
    if role_of(call, &row).await?.is_none() {
        anyhow::bail!("there is no artifact `{id}`");
    }
    Ok(row)
}

/// Check a route's caller against the artifact's ACL: missing access looks like a missing
/// artifact, while a reader asking to write gets 403.
async fn route_artifact(
    call: &Call,
    item: Uuid,
    needed: ObjectRole,
) -> std::result::Result<(artifact::Model, ObjectRole), RouteError> {
    let row = by_item(call, item)
        .await
        .map_err(RouteError::from)?
        .ok_or_else(|| RouteError::not_found("artifact not found"))?;
    match role_of(call, &row).await.map_err(RouteError::from)? {
        Some(role) if role >= needed => Ok((row, role)),
        Some(_) => Err(RouteError::forbidden(format!(
            "this artifact needs the `{}` access",
            needed.slug()
        ))),
        None => Err(RouteError::not_found("artifact not found")),
    }
}

/// A workspace path as the model writes it (`/workspace/drafts/a.html` or `drafts/a.html`) and the
/// same path relative to the workspace root. Absolute paths and `..` never leave the workspace.
fn workspace_path(call: &Call, path: &str) -> Result<(PathBuf, PathBuf)> {
    let workspace = call
        .workspace
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("this call has no chat workspace"))?;
    let relative = relative_path(path)
        .ok_or_else(|| anyhow::anyhow!("`{path}` must be a path inside the workspace"))?;
    Ok((workspace.join(&relative), relative))
}

fn relative_path(path: &str) -> Option<PathBuf> {
    let path = path
        .strip_prefix("/workspace/")
        .or_else(|| path.strip_prefix("/workspace"))
        .unwrap_or(path);
    let path = path.strip_prefix('/').unwrap_or(path);
    let mut relative = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(name) => relative.push(name),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!relative.as_os_str().is_empty()).then_some(relative)
}

fn title_or(title: &str) -> String {
    let title = title.trim();
    if title.is_empty() {
        "New artifact".to_owned()
    } else {
        title.to_owned()
    }
}

fn container_dir(id: Uuid) -> String {
    format!("/workspace/{DIRECTORY}/{id}")
}

fn file_names(row: &artifact::Model) -> Vec<String> {
    row.files
        .as_object()
        .map(|files| files.keys().cloned().collect())
        .unwrap_or_default()
}

fn files_note(names: &[String]) -> String {
    if names.is_empty() {
        "no additional files".to_owned()
    } else {
        format!("additional files: {}", names.join(", "))
    }
}

/// Whether `materialize` would succeed for this artifact, without touching the workspace. A
/// missing or stale working copy is not a reason to fall back: the session recreates it before
/// the prompt reaches the model, so read-only inspection predicts the same opening.
fn check_materializable(call: &Call, row: &artifact::Model) -> Result<()> {
    call.workspace
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("this call has no chat workspace"))?;
    if let Some(files) = row.files.as_object() {
        for (name, value) in files {
            relative_path(name)
                .ok_or_else(|| anyhow::anyhow!("the artifact has an invalid file name `{name}`"))?;
            value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("the artifact file `{name}` is not text"))?;
        }
    }
    Ok(())
}

/// The working copy of one published artifact: its directory is cleared and filled again.
async fn materialize(call: &Call, row: &artifact::Model) -> Result<PathBuf> {
    let workspace = call
        .workspace
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("this call has no chat workspace"))?;
    let dir = workspace.join(DIRECTORY).join(row.id.to_string());
    match tokio::fs::remove_dir_all(&dir).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    tokio::fs::create_dir_all(&dir).await?;
    tokio::fs::write(dir.join("index.html"), &row.html).await?;
    if let Some(files) = row.files.as_object() {
        for (name, value) in files {
            let relative = relative_path(name)
                .ok_or_else(|| anyhow::anyhow!("the artifact has an invalid file name `{name}`"))?;
            let content = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("the artifact file `{name}` is not text"))?;
            let target = dir.join(relative);
            if let Some(parent) = target.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            tokio::fs::write(target, content).await?;
        }
    }
    Ok(dir.join("index.html"))
}

struct Bundle {
    html: String,
    files: Map<String, Value>,
}

/// Read a local document and the files next to it, keyed by their path relative to the document.
async fn read_bundle(call: &Call, local_html: &str, additional_files: &[String]) -> Result<Bundle> {
    let (host, relative) = workspace_path(call, local_html)?;
    let html = tokio::fs::read_to_string(&host)
        .await
        .with_context(|| format!("reading `{local_html}`"))?;
    if html.trim().is_empty() {
        anyhow::bail!("`{local_html}` is empty");
    }
    let parent = relative.parent().unwrap_or(Path::new(""));
    let mut files = Map::new();
    for path in additional_files {
        let (host, relative) = workspace_path(call, path)?;
        let name = relative.strip_prefix(parent).map_err(|_| {
            anyhow::anyhow!("`{path}` must be in the same directory as `{local_html}`")
        })?;
        let name = name.to_string_lossy().replace('\\', "/");
        if name.is_empty() {
            anyhow::bail!("`{path}` is the document itself");
        }
        let content = tokio::fs::read_to_string(&host)
            .await
            .with_context(|| format!("reading `{path}`"))?;
        files.insert(name, Value::String(content));
    }
    Ok(Bundle { html, files })
}

impl Snapshot {
    fn of(row: &artifact::Model) -> Self {
        Self {
            title: row.title.clone(),
            html: row.html.clone(),
            files: row.files.clone(),
        }
    }

    fn of_version(row: &artifact_version::Model) -> Self {
        Self {
            title: row.artifact_title.clone(),
            html: row.html.clone(),
            files: row.files.clone(),
        }
    }
}

async fn record_version(
    call: &Call,
    artifact_id: Uuid,
    previous: Option<&Snapshot>,
    next: &Snapshot,
    author_id: Option<Uuid>,
) -> Result<artifact_version::Model> {
    let version = artifact_version::Entity::find()
        .filter(artifact_version::Column::ArtifactId.eq(artifact_id))
        .order_by_desc(artifact_version::Column::Version)
        .one(call.db.conn())
        .await?
        .map_or(1, |row| row.version + 1);
    let note = summarize_change(call, previous, next).await;
    let row = artifact_version::ActiveModel {
        id: Set(Uuid::new_v4()),
        artifact_id: Set(artifact_id),
        version: Set(version),
        title: Set(note.title),
        description: Set(note.description),
        artifact_title: Set(next.title.clone()),
        html: Set(next.html.clone()),
        files: Set(next.files.clone()),
        author_id: Set(author_id),
        ..Default::default()
    }
    .insert(call.db.conn())
    .await?;
    // A scheduled run publishes through its own hidden chat; remember the last version it made
    // so the Runs list can title the run with the same change note History shows.
    if let Some(chat) = call.chat.as_ref() {
        artifact_run::Entity::update_many()
            .set(artifact_run::ActiveModel {
                version_id: Set(Some(row.id)),
                ..Default::default()
            })
            .filter(artifact_run::Column::ArtifactId.eq(artifact_id))
            .filter(artifact_run::Column::ChatId.eq(chat.id))
            .exec(call.db.conn())
            .await?;
    }
    Ok(row)
}

fn version_note(version: Option<&artifact_version::Model>) -> String {
    match version {
        Some(version) => {
            let description = version.description.trim();
            let period = if description.ends_with(['.', '!', '?', '…']) {
                ""
            } else {
                "."
            };
            format!(
                " Saved version v{}: {} — {description}{period}",
                version.version, version.title
            )
        }
        None => String::new(),
    }
}

async fn publish(call: &Call, args: PublishArgs) -> Result<ToolOut> {
    if call.private {
        return Ok(ToolOut::error(
            "This is a private conversation: files and artifact state are read-only, so nothing was changed.",
        ));
    }
    let owner = call.user_id()?;
    let title = title_or(&args.title);
    let bundle = read_bundle(call, &args.local_html, &args.additional_files).await?;
    let names: Vec<String> = bundle.files.keys().cloned().collect();
    let chat = call
        .objects
        .create_chat(Some(&title), false)
        .await
        .context("creating the artifact's hidden chat")?;
    let item = call
        .objects
        .create_item("artifact.html", &title, Some(ARTIFACT_ICON), Some(chat.id))
        .await
        .context("creating the artifact's panel item")?;
    let row = artifact::ActiveModel {
        id: Set(Uuid::new_v4()),
        owner_id: Set(owner),
        item_id: Set(item.id),
        chat_id: Set(chat.id),
        title: Set(title.clone()),
        html: Set(bundle.html),
        files: Set(Value::Object(bundle.files)),
        ..Default::default()
    }
    .insert(call.db.conn())
    .await?;
    call.objects.own(OBJECT_KIND, row.item_id).await?;
    materialize(call, &row).await?;
    let snapshot = Snapshot::of(&row);
    let version = record_version(call, row.id, None, &snapshot, None).await?;
    let panel = panel_note(call, row.item_id, false);
    Ok(ToolOut::text(format!(
        "Published artifact `{}` \"{}\" ({}).{} Its working copy is `{}/`; change it with `read`/`edit` and publish again with `update_artifact`.{panel}",
        row.id,
        title,
        files_note(&names),
        version_note(Some(&version)),
        container_dir(row.id),
    )))
}

async fn update(call: &Call, args: UpdateArgs) -> Result<ToolOut> {
    if call.private {
        return Ok(ToolOut::error(
            "This is a private conversation: files and artifact state are read-only, so nothing was changed.",
        ));
    }
    let row = writable(call, artifact_id(&args.artifact_id)?).await?;
    let before = Snapshot::of(&row);
    let bundle = read_bundle(call, &args.local_html, &args.additional_files).await?;
    let title = args
        .title
        .map_or_else(|| row.title.clone(), |title| title_or(&title));
    let renamed = title != row.title;
    if renamed {
        call.objects
            .rename_item(row.item_id, &title)
            .await
            .context("renaming the artifact's panel item")?;
    }
    let names: Vec<String> = bundle.files.keys().cloned().collect();
    let mut active: artifact::ActiveModel = row.into();
    active.title = Set(title.clone());
    active.html = Set(bundle.html);
    active.files = Set(Value::Object(bundle.files));
    active.updated_at = Set(Utc::now());
    let row = active.update(call.db.conn()).await?;
    materialize(call, &row).await?;
    let snapshot = Snapshot::of(&row);
    let version = if snapshot == before {
        None
    } else {
        if !renamed {
            call.objects
                .touch_item(row.item_id)
                .await
                .context("touching the artifact's panel item")?;
        }
        Some(record_version(call, row.id, Some(&before), &snapshot, None).await?)
    };
    let archived = item_archived(call, row.item_id).await?;
    let panel = panel_note(call, row.item_id, archived);
    Ok(ToolOut::text(format!(
        "Updated artifact `{}` \"{}\" ({}).{} The working copy in `{}/` now matches the published document.{panel}",
        row.id,
        title,
        files_note(&names),
        version_note(version.as_ref()),
        container_dir(row.id),
    )))
}

async fn fetch(call: &Call, args: FetchArgs) -> Result<ToolOut> {
    if call.private {
        return Ok(ToolOut::error(
            "This is a private conversation: files and artifact state are read-only, so nothing was changed.",
        ));
    }
    let row = readable_by_id(call, artifact_id(&args.artifact_id)?).await?;
    let names = file_names(&row);
    materialize(call, &row).await?;
    let archived = item_archived(call, row.item_id).await?;
    let panel = panel_note(call, row.item_id, archived);
    Ok(ToolOut::text(format!(
        "Fetched artifact `{}` \"{}\" into `{}/`: `index.html` and {}. Edit them, then call `update_artifact` with the same paths.{panel}",
        row.id,
        row.title,
        container_dir(row.id),
        files_note(&names),
    )))
}

struct AccessibleArtifact {
    row: artifact::Model,
    title: String,
    role: ObjectRole,
    archived: bool,
}

/// The accessible artifact rows newest first, filtered in SQL by the caller's item ids so other
/// people's documents are never loaded. `limit` is applied after that filter.
async fn accessible_rows(
    call: &Call,
    limit: Option<u64>,
) -> Result<Vec<(artifact::Model, ObjectRole)>> {
    let roles = call.objects.roles(OBJECT_KIND).await?;
    if roles.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<Uuid> = roles.keys().copied().collect();
    let mut query = artifact::Entity::find()
        .filter(artifact::Column::ItemId.is_in(ids))
        .order_by_desc(artifact::Column::UpdatedAt)
        .order_by_desc(artifact::Column::Id);
    if let Some(limit) = limit {
        query = query.limit(limit);
    }
    let rows = query.all(call.db.conn()).await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| roles.get(&row.item_id).copied().map(|role| (row, role)))
        .collect())
}

async fn describe_artifact(
    call: &Call,
    row: artifact::Model,
    role: ObjectRole,
) -> Result<AccessibleArtifact> {
    let item = call.objects.item(row.item_id).await?;
    let title = item
        .as_ref()
        .and_then(|item| item.title.clone())
        .unwrap_or_else(|| row.title.clone());
    let archived = item.as_ref().is_some_and(|item| item.archived);
    Ok(AccessibleArtifact {
        row,
        title,
        role,
        archived,
    })
}

/// Where the panel opens this object: the item id, never the artifact id.
fn panel_link(call: &Call, item_id: Uuid, archived: bool) -> Option<String> {
    if archived {
        return None;
    }
    call.panel_link(&format!("/objects/{item_id}"))
}

async fn item_archived(call: &Call, item_id: Uuid) -> Result<bool> {
    Ok(call
        .objects
        .item(item_id)
        .await?
        .is_some_and(|item| item.archived))
}

/// One note for a tool result, not repeated per line in a list.
fn panel_note(call: &Call, item_id: Uuid, archived: bool) -> String {
    if archived {
        return " This artifact is archived, so it is hidden from the panel and has no panel link."
            .to_owned();
    }
    match panel_link(call, item_id, false) {
        Some(url) => format!(" Its panel URL is {url}."),
        None => {
            " The external panel URL is not configured, so no panel link is available.".to_owned()
        }
    }
}

fn no_panel_url_note(call: &Call) -> &'static str {
    if call.panel_url.is_none() {
        " The external panel URL is not configured, so no artifact panel links are available."
    } else {
        ""
    }
}

fn artifact_line(call: &Call, artifact: &AccessibleArtifact, note: Option<&str>) -> String {
    let mut flags = vec![artifact.role.slug()];
    if artifact.archived {
        flags.push("archived");
    }
    let note = note
        .filter(|note| !note.is_empty())
        .map(|note| format!(" — {note}"))
        .unwrap_or_default();
    let link = panel_link(call, artifact.row.item_id, artifact.archived)
        .map(|url| format!(" — panel: {url}"))
        .unwrap_or_default();
    format!(
        "- `{}` — {} ({}){note}{link}",
        artifact.row.id,
        artifact.title,
        flags.join(", ")
    )
}

fn find_ascii_ci(haystack: &str, needle: &str, from: usize) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || bytes.len() < needle.len() {
        return None;
    }
    (from..=bytes.len() - needle.len())
        .find(|&index| bytes[index..index + needle.len()].eq_ignore_ascii_case(needle))
}

fn strip_element(html: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}");
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = find_ascii_ci(rest, &open, 0) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + open.len()..];
        let Some(open_end) = after_open.find('>') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let content_start = start + open.len() + open_end + 1;
        let Some(close_start) = find_ascii_ci(&rest[content_start..], &close, 0) else {
            return out;
        };
        let after_close = &rest[content_start + close_start + close.len()..];
        let Some(close_end) = after_close.find('>') else {
            return out;
        };
        rest = &after_close[close_end + 1..];
    }
    out.push_str(rest);
    out
}

fn strip_comments(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 4..];
        let Some(end) = after.find("-->") else {
            return out;
        };
        rest = &after[end + 3..];
    }
    out.push_str(rest);
    out
}

fn decode_entities(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The document's visible text, lowercased and with collapsed whitespace, for content search.
fn searchable_text(html: &str) -> String {
    let html = strip_comments(html);
    let html = strip_element(&html, "script");
    let html = strip_element(&html, "style");
    let mut text = String::new();
    let mut in_tag = false;
    let mut quote: Option<char> = None;
    for ch in html.chars() {
        if in_tag {
            match (quote, ch) {
                (Some(q), c) if c == q => quote = None,
                (None, '"' | '\'') => quote = Some(ch),
                (None, '>') => {
                    in_tag = false;
                    text.push(' ');
                }
                _ => {}
            }
        } else if ch == '<' {
            in_tag = true;
        } else {
            text.push(ch);
        }
    }
    decode_entities(&text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

async fn list_artifacts(call: &Call, _args: ListArgs) -> Result<ToolOut> {
    let rows = accessible_rows(call, Some(51)).await?;
    if rows.is_empty() {
        return Ok(ToolOut::text(format!(
            "There are no artifacts you can access.{}",
            no_panel_url_note(call)
        )));
    }
    let more = rows.len() > 50;
    let mut lines = Vec::new();
    for (row, role) in rows.into_iter().take(50) {
        let artifact = describe_artifact(call, row, role).await?;
        lines.push(artifact_line(call, &artifact, None));
    }
    let mut text = format!(
        "Artifacts you can access, newest first:{}\n{}",
        no_panel_url_note(call),
        lines.join("\n")
    );
    if more {
        text.push_str("\n(Showing the 50 newest.)");
    }
    Ok(ToolOut::text(text))
}

async fn search_artifacts(call: &Call, args: SearchArgs) -> Result<ToolOut> {
    let query = args.query.split_whitespace().collect::<Vec<_>>().join(" ");
    if query.is_empty() {
        return Ok(ToolOut::error(
            "`search_artifacts` needs a non-empty query; call `list_artifacts` to see all artifacts.",
        ));
    }
    let needle = query.to_lowercase();
    let rows = accessible_rows(call, None).await?;
    let mut lines = Vec::new();
    let mut truncated = false;
    for (row, role) in rows {
        let artifact = describe_artifact(call, row, role).await?;
        let title = artifact
            .title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let title_hit = title.contains(&needle);
        let body = searchable_text(&artifact.row.html);
        let body_hit = body.contains(&needle);
        if !title_hit && !body_hit {
            continue;
        }
        let note = if title_hit {
            Some("title match".to_owned())
        } else {
            let start = body.find(&needle).unwrap_or(0);
            let before = body[..start].chars().count();
            let chars: Vec<char> = body.chars().collect();
            let from = before.saturating_sub(40);
            let to = (before + needle.chars().count() + 80).min(chars.len());
            let mut snippet: String = chars[from..to].iter().collect();
            if from > 0 {
                snippet.insert(0, '…');
            }
            if to < chars.len() {
                snippet.push('…');
            }
            Some(format!("document match: {snippet}"))
        };
        lines.push(artifact_line(call, &artifact, note.as_deref()));
        if lines.len() == 20 {
            truncated = true;
            break;
        }
    }
    if lines.is_empty() {
        return Ok(ToolOut::text(format!(
            "No artifacts match \"{query}\". Call `list_artifacts` to see all artifacts.{}",
            no_panel_url_note(call)
        )));
    }
    let mut text = format!(
        "Artifacts matching \"{query}\", newest first:{}\n{}",
        no_panel_url_note(call),
        lines.join("\n")
    );
    if truncated {
        text.push_str("\n(Showing the 20 newest matches.)");
    }
    Ok(ToolOut::text(text))
}

// ---------------------------------------------------------------- scheduled tasks

fn schedule_from_row(row: &artifact::Model) -> Result<TaskSchedule, String> {
    let value = row
        .schedule
        .clone()
        .ok_or_else(|| "the artifact has no schedule".to_owned())?;
    serde_json::from_value(value).map_err(|_| "the artifact schedule is invalid".to_owned())
}

async fn set_artifact_failure(call: &Call, id: Uuid, error: &str) -> Result<()> {
    artifact::Entity::update_many()
        .set(artifact::ActiveModel {
            last_run_status: Set(Some("failed".to_owned())),
            last_run_error: Set(Some(error.to_owned())),
            ..Default::default()
        })
        .filter(artifact::Column::Id.eq(id))
        .exec(call.db.conn())
        .await?;
    Ok(())
}

async fn disable_broken_schedule(call: &Call, id: Uuid, error: &str) -> Result<()> {
    artifact::Entity::update_many()
        .set(artifact::ActiveModel {
            last_run_status: Set(Some("failed".to_owned())),
            last_run_error: Set(Some(error.to_owned())),
            schedule_enabled: Set(false),
            next_run_at: Set(None),
            ..Default::default()
        })
        .filter(artifact::Column::Id.eq(id))
        .exec(call.db.conn())
        .await?;
    Ok(())
}

async fn next_due(call: &Call) -> Result<Option<DateTime<Utc>>> {
    let rows = artifact::Entity::find()
        .filter(artifact::Column::SchedulePrompt.is_not_null())
        .filter(artifact::Column::ScheduleEnabled.eq(true))
        .filter(artifact::Column::NextRunAt.is_not_null())
        .order_by_asc(artifact::Column::NextRunAt)
        .all(call.db.conn())
        .await?;
    for row in rows {
        // A due artifact with a run still in progress cannot start another one. Skipping it
        // keeps the scheduler from re-running the job in a loop; its finish reschedules us.
        if has_running_run(call, row.id).await? {
            continue;
        }
        return Ok(row.next_run_at);
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
async fn create_scheduled_artifact(
    call: &Call,
    title: String,
    html: String,
    files: Value,
    prompt: String,
    schedule: TaskSchedule,
    tz: Tz,
    next_run: DateTime<Utc>,
) -> Result<artifact::Model> {
    let owner = call.user_id()?;
    let title = title_or(&title);
    let chat = call
        .objects
        .create_chat(Some(&title), false)
        .await
        .context("creating the scheduled artifact's hidden chat")?;
    let item = call
        .objects
        .create_item("artifact.html", &title, Some(TASK_ICON), Some(chat.id))
        .await
        .context("creating the scheduled artifact's panel item")?;
    let row = artifact::ActiveModel {
        id: Set(Uuid::new_v4()),
        owner_id: Set(owner),
        item_id: Set(item.id),
        chat_id: Set(chat.id),
        title: Set(title.clone()),
        html: Set(html),
        files: Set(files),
        schedule_prompt: Set(Some(prompt)),
        schedule: Set(Some(json!(schedule))),
        schedule_timezone: Set(tz.name().to_owned()),
        schedule_enabled: Set(true),
        next_run_at: Set(Some(next_run)),
        ..Default::default()
    }
    .insert(call.db.conn())
    .await?;
    call.objects.own(OBJECT_KIND, row.item_id).await?;
    call.objects
        .set_scheduled(item.id, true)
        .await
        .context("marking the panel item as a scheduled task")?;
    if call.workspace.is_some() {
        materialize(call, &row).await?;
    }
    let snapshot = Snapshot::of(&row);
    record_version(call, row.id, None, &snapshot, Some(owner)).await?;
    Ok(row)
}

async fn perform_run(
    call: &Call,
    row: &artifact::Model,
    scheduled_for: DateTime<Utc>,
    log: Option<&JobLog>,
) -> Result<()> {
    let prompt = row
        .schedule_prompt
        .clone()
        .filter(|prompt| !prompt.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("this artifact has no saved prompt"))?;
    if has_running_run(call, row.id).await? {
        anyhow::bail!("a scheduled run of this artifact is already running");
    }
    let turns = call.turns()?.clone();
    let chat_id = turns
        .create_read_only_chat(row.owner_id, &row.title)
        .await
        .context("creating the run chat")?;
    turns
        .copy_access(chat_id, OBJECT_KIND, row.item_id)
        .await
        .context("sharing the run chat")?;
    if has_running_run(call, row.id).await? {
        return Ok(());
    }
    let run_id = Uuid::new_v4();
    let inserted = artifact_run::ActiveModel {
        id: Set(run_id),
        artifact_id: Set(row.id),
        chat_id: Set(chat_id),
        scheduled_for: Set(scheduled_for),
        started_at: Set(Utc::now()),
        status: Set("running".to_owned()),
        ..Default::default()
    }
    .insert(call.db.conn())
    .await;
    if let Err(error) = inserted {
        if error.to_string().contains("artifact_run_running") {
            return Ok(());
        }
        return Err(error.into());
    }
    artifact::Entity::update_many()
        .set(artifact::ActiveModel {
            last_run_at: Set(Some(Utc::now())),
            last_run_status: Set(Some("running".to_owned())),
            last_run_error: Set(None),
            ..Default::default()
        })
        .filter(artifact::Column::Id.eq(row.id))
        .exec(call.db.conn())
        .await?;
    if let Some(log) = log {
        log.line(format!("Starting run of \"{}\"", row.title));
    }
    let result = turns.run(row.owner_id, chat_id, &prompt).await;
    let (status, error) = match &result {
        Ok(()) => ("succeeded", None),
        Err(error) => ("failed", Some(format!("{error:#}"))),
    };
    artifact_run::Entity::update_many()
        .set(artifact_run::ActiveModel {
            finished_at: Set(Some(Utc::now())),
            status: Set(status.to_owned()),
            error: Set(error.clone()),
            ..Default::default()
        })
        .filter(artifact_run::Column::Id.eq(run_id))
        .exec(call.db.conn())
        .await?;
    artifact::Entity::update_many()
        .set(artifact::ActiveModel {
            last_run_status: Set(Some(status.to_owned())),
            last_run_error: Set(error.clone()),
            ..Default::default()
        })
        .filter(artifact::Column::Id.eq(row.id))
        .exec(call.db.conn())
        .await?;
    if let Some(log) = log {
        match &error {
            Some(error) => log.line(format!("Failed: {error}")),
            None => log.line("Done"),
        }
    }
    match result {
        Ok(()) => Ok(()),
        Err(error) => Err(error),
    }
}

async fn run_due(call: &Call, log: &JobLog) -> Result<()> {
    let now = Utc::now();
    let rows = artifact::Entity::find()
        .filter(artifact::Column::SchedulePrompt.is_not_null())
        .filter(artifact::Column::ScheduleEnabled.eq(true))
        .filter(artifact::Column::NextRunAt.lte(now))
        .order_by_asc(artifact::Column::NextRunAt)
        .all(call.db.conn())
        .await?;
    for row in rows {
        if has_running_run(call, row.id).await? {
            continue;
        }
        let schedule = match schedule_from_row(&row) {
            Ok(schedule) => schedule,
            Err(error) => {
                let _ = disable_broken_schedule(call, row.id, &error).await;
                continue;
            }
        };
        let tz = match timezone(&row.schedule_timezone) {
            Ok(tz) => tz,
            Err(error) => {
                let _ = disable_broken_schedule(call, row.id, &error).await;
                continue;
            }
        };
        let next = next_run_after(&schedule, now, tz);
        let expected = row.next_run_at;
        let active = artifact::ActiveModel {
            next_run_at: Set(next),
            schedule_enabled: Set(next.is_some() && row.schedule_enabled),
            ..Default::default()
        };
        let updated = artifact::Entity::update_many()
            .set(active)
            .filter(artifact::Column::Id.eq(row.id))
            .filter(artifact::Column::NextRunAt.eq(expected))
            .exec(call.db.conn())
            .await?;
        if updated.rows_affected == 0 {
            continue;
        }
        if next.is_none() {
            log.line(format!("\"{}\" has no more runs: switched off", row.title));
        }
        if let Err(error) = perform_run(call, &row, expected.unwrap_or(now), Some(log)).await {
            let message = format!("{error:#}");
            let _ = set_artifact_failure(call, row.id, &message).await;
            log.line(format!("Run error: {message}"));
        }
    }
    Ok(())
}

fn is_confirmation(text: &str) -> bool {
    let lower = text.trim().to_lowercase();
    if lower.is_empty() {
        return false;
    }
    let tokens: Vec<&str> = lower
        .split(|character: char| !character.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    let negative_exact = [
        "no",
        "not",
        "never",
        "cancel",
        "stop",
        "\u{043d}\u{0435}\u{0442}",
        "\u{043d}\u{0435}",
    ];
    let negative_roots = [
        "\u{043e}\u{0442}\u{043c}\u{0435}\u{043d}",
        "\u{0438}\u{0437}\u{043c}\u{0435}\u{043d}",
        "\u{043f}\u{043e}\u{0434}\u{043e}\u{0436}\u{0434}",
        "\u{043f}\u{043e}\u{0437}\u{0436}\u{0435}",
        "change",
        "wait",
        "later",
    ];
    if tokens.iter().any(|token| {
        negative_exact.contains(token) || negative_roots.iter().any(|root| token.starts_with(root))
    }) {
        return false;
    }
    let positive = [
        "yes",
        "yeah",
        "yep",
        "ok",
        "okay",
        "sure",
        "confirm",
        "confirmed",
        "\u{0434}\u{0430}",
        "\u{0430}\u{0433}\u{0430}",
        "\u{043e}\u{043a}",
        "\u{043e}\u{043a}\u{0435}\u{0439}",
        "\u{043f}\u{043e}\u{0434}\u{0442}\u{0432}\u{0435}\u{0440}\u{0436}\u{0434}\u{0430}\u{044e}",
        "\u{043f}\u{043e}\u{0434}\u{0442}\u{0432}\u{0435}\u{0440}\u{0434}\u{0438}",
        "\u{0441}\u{043e}\u{0437}\u{0434}\u{0430}\u{0432}\u{0430}\u{0439}",
        "\u{0441}\u{043e}\u{0437}\u{0434}\u{0430}\u{0439}",
        "\u{0437}\u{0430}\u{043f}\u{0443}\u{0441}\u{043a}\u{0430}\u{0439}",
        "\u{0434}\u{0435}\u{043b}\u{0430}\u{0439}",
        "\u{0441}\u{043e}\u{0433}\u{043b}\u{0430}\u{0441}\u{0435}\u{043d}",
        "\u{0441}\u{043e}\u{0433}\u{043b}\u{0430}\u{0441}\u{043d}\u{0430}",
        "\u{0432}\u{0435}\u{0440}\u{043d}\u{043e}",
    ];
    if tokens.iter().any(|token| positive.contains(token)) {
        return true;
    }
    let words = tokens.join(" ");
    words.contains("go ahead") || words.contains("do it")
}
async fn propose(call: &Call, args: ProposeArgs) -> Result<ToolOut> {
    if call.private {
        return Ok(ToolOut::error(
            "This is a private conversation: files and artifact state are read-only, so nothing was changed.",
        ));
    }
    let owner = call.user_id()?;
    let chat_id = call.chat_id()?;
    let prompt = args.prompt.trim().to_owned();
    if prompt.is_empty() {
        return Ok(ToolOut::error("the scheduled task needs a prompt"));
    }
    if prompt.chars().count() > 8000 {
        return Ok(ToolOut::error(
            "the prompt is too long (8000 characters max)",
        ));
    }
    let schedule = match args.schedule.into_schedule() {
        Ok(schedule) => schedule,
        Err(error) => return Ok(ToolOut::error(error)),
    };
    let timezone_name = args
        .timezone
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(row_default_timezone);
    let (schedule, tz, next) = match first_run(&schedule, Utc::now(), &timezone_name) {
        Ok(value) => value,
        Err(error) => return Ok(ToolOut::error(error)),
    };
    let bundle = match read_bundle(call, &args.local_html, &args.additional_files).await {
        Ok(bundle) => bundle,
        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
    };
    let history = call.objects.history(chat_id).await.unwrap_or_default();
    let history_len = history.len() as i32;
    let last_user_text = history
        .iter()
        .rev()
        .find(|message| message.role == "user")
        .map(|message| message.text.clone());
    let proposal_id = Uuid::new_v4();
    artifact_proposal::ActiveModel {
        id: Set(proposal_id),
        owner_id: Set(owner),
        chat_id: Set(chat_id),
        title: Set(title_or(&args.title)),
        html: Set(bundle.html),
        files: Set(Value::Object(bundle.files)),
        prompt: Set(prompt),
        schedule: Set(json!(schedule)),
        timezone: Set(tz.name().to_owned()),
        history_len: Set(history_len),
        last_user_text: Set(last_user_text),
        ..Default::default()
    }
    .insert(call.db.conn())
    .await?;
    let _ = next;
    Ok(ToolOut::text(format!(
        "Proposed a scheduled artifact, but created nothing yet. Proposal id: `{proposal_id}`. Show the person the title, prompt and schedule and ask them to confirm explicitly. Only after they reply with an explicit confirmation in a new message, call `confirm_scheduled_task` with proposal_id `{proposal_id}`. Do not call confirm in this turn."
    )))
}

fn row_default_timezone() -> String {
    crate::schedule::environment_timezone().name().to_owned()
}

async fn confirm(call: &Call, args: ConfirmArgs, scheduler: &SchedulerHandle) -> Result<ToolOut> {
    if call.private {
        return Ok(ToolOut::error(
            "This is a private conversation: files and artifact state are read-only, so nothing was changed.",
        ));
    }
    let owner = call.user_id()?;
    let chat_id = call.chat_id()?;
    let proposal_id = Uuid::parse_str(args.proposal_id.trim())
        .map_err(|_| anyhow::anyhow!("`{}` is not a proposal id", args.proposal_id))?;
    let Some(proposal) = artifact_proposal::Entity::find_by_id(proposal_id)
        .one(call.db.conn())
        .await?
    else {
        return Ok(ToolOut::error(
            "that proposal does not exist or was already confirmed",
        ));
    };
    if proposal.owner_id != owner || proposal.chat_id != chat_id {
        return Ok(ToolOut::error(
            "that proposal belongs to another conversation",
        ));
    }
    if proposal.created_at < Utc::now() - ChronoDuration::hours(24) {
        let _ = artifact_proposal::Entity::delete_by_id(proposal.id)
            .exec(call.db.conn())
            .await;
        return Ok(ToolOut::error(
            "that proposal has expired; make a fresh one",
        ));
    }
    let history = call.objects.history(chat_id).await.unwrap_or_default();
    let last_user = history
        .iter()
        .rev()
        .find(|message| message.role == "user")
        .map(|message| message.text.trim().to_owned());
    let new_message = history.len() as i32 > proposal.history_len && last_user.is_some();
    if !new_message {
        return Ok(ToolOut::error(
            "The person has not answered yet. Ask them to confirm explicitly and wait for their next message before calling confirm_scheduled_task.",
        ));
    }
    let Some(last_user) = last_user else {
        return Ok(ToolOut::error("there is no confirmation message"));
    };
    if !is_confirmation(&last_user) {
        return Ok(ToolOut::error(
            "The person's latest message is not an explicit confirmation. Answer them and wait for a clear yes before creating the task.",
        ));
    }
    let schedule: TaskSchedule = match serde_json::from_value(proposal.schedule.clone()) {
        Ok(schedule) => schedule,
        Err(_) => return Ok(ToolOut::error("the proposal's schedule is invalid")),
    };
    let (_normalized, tz, next) = match first_run(&schedule, Utc::now(), &proposal.timezone) {
        Ok(value) => value,
        Err(error) => return Ok(ToolOut::error(error)),
    };
    let claimed = artifact_proposal::Entity::delete_many()
        .filter(artifact_proposal::Column::Id.eq(proposal.id))
        .exec(call.db.conn())
        .await?;
    if claimed.rows_affected == 0 {
        return Ok(ToolOut::error("that proposal was already confirmed"));
    }
    let row = create_scheduled_artifact(
        call,
        proposal.title.clone(),
        proposal.html.clone(),
        proposal.files.clone(),
        proposal.prompt.clone(),
        schedule,
        tz,
        next,
    )
    .await?;
    scheduler.reschedule();
    let panel = panel_note(call, row.item_id, false);
    Ok(ToolOut::text(format!(
        "Created scheduled artifact `{}` \"{}\". It has its own hidden edit chat and will run its saved prompt on schedule; open it from the left panel.{panel}",
        row.id, row.title
    )))
}

#[icarus_plugin_api::async_trait]
impl Plugin for Artifact {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    async fn start(&self, host: Arc<dyn HostApi>) -> Result<()> {
        let _ = self.host.set(Arc::downgrade(&host));
        let db = host.db();
        let message = "Interrupted by a service restart.";
        db.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "update plugin_artifact.artifact_run
             set status = 'failed', finished_at = now(), error = coalesce(error, $1)
             where status = 'running'",
            [message.into()],
        ))
        .await?;
        db.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "update plugin_artifact.artifact
             set last_run_status = 'failed', last_run_error = $1
             where last_run_status = 'running'",
            [message.into()],
        ))
        .await?;
        // Scheduled tasks created before their own icon and sidebar flag existed get them on
        // startup.
        db.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "update public.panel_item
             set icon = $1
             where kind = 'artifact.html'
               and id in (
                   select item_id from plugin_artifact.artifact
                   where schedule_prompt is not null
               )",
            [TASK_ICON.into()],
        ))
        .await?;
        db.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "update public.panel_item pi
             set scheduled = exists (
                 select 1 from plugin_artifact.artifact a
                 where a.item_id = pi.id and a.schedule_prompt is not null
             )
             where pi.kind = 'artifact.html'
               and exists (
                   select 1 from plugin_artifact.artifact a
                   where a.item_id = pi.id
               )",
            [],
        ))
        .await?;
        Ok(())
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![
            Migration::new("0001_create_artifact", CREATE_ARTIFACT),
            Migration::new("0002_artifact_owner_index", INDEX_ARTIFACT_OWNER),
            Migration::new("0003_artifact_file", ARTIFACT_FILE),
            Migration::new("0004_artifact_bundle", ARTIFACT_BUNDLE),
            Migration::new("0005_artifact_history", ARTIFACT_HISTORY),
            Migration::new("0006_artifact_schedule", ARTIFACT_SCHEDULE),
            Migration::new("0007_artifact_run_version", ARTIFACT_RUN_VERSION),
            Migration::new("0008_artifact_storage", ARTIFACT_STORAGE),
        ]
    }

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::read(
                "list_artifacts",
                "List the published artifacts you can access with their ids, titles, roles and archive state, newest first. Use when the person asks what artifacts exist or refers to an existing artifact by name outside its own chat.",
            )
            .schema(schema_of::<ListArgs>())
            .handle(|args: ListArgs, call: Call| async move { list_artifacts(&call, args).await }),
            Tool::read(
                "search_artifacts",
                "Find published artifacts you can access whose title or document text contains the query, case-insensitive, newest first, with their ids and titles. Use before working on an existing artifact the person names outside its own chat.",
            )
            .schema(schema_of::<SearchArgs>())
            .handle(|args: SearchArgs, call: Call| async move { search_artifacts(&call, args).await }),
            Tool::write(
                "publish_artifact",
                "Publish a local HTML document as an artifact in the left panel. Use only when the person explicitly asks to create, save or publish an artifact, document or page (or to save or publish a report as an artifact). Creates the artifact and its own hidden chat; the current chat does not change.",
            )
            .min_access(Access::User)
            .schema(schema_of::<PublishArgs>())
            .handle(|args: PublishArgs, call: Call| async move { publish(&call, args).await }),
            Tool::write(
                "update_artifact",
                "Replace an existing artifact's published document and files with the changed local copies.",
            )
            .min_access(Access::User)
            .schema(schema_of::<UpdateArgs>())
            .handle(|args: UpdateArgs, call: Call| async move { update(&call, args).await }),
            Tool::write(
                "fetch_artifact",
                "Copy an artifact's published document and files into /workspace/artifacts/<artifact id>/ for editing.",
            )
            .min_access(Access::User)
            .schema(schema_of::<FetchArgs>())
            .handle(|args: FetchArgs, call: Call| async move { fetch(&call, args).await }),
            Tool::write(
                "propose_scheduled_task",
                "Propose a new scheduled artifact from a workspace draft, prompt and repeat rule. Use this instead of publish_artifact when the person asks for a scheduled task. Creates nothing until the person explicitly confirms; then call confirm_scheduled_task with the returned proposal_id.",
            )
            .min_access(Access::User)
            .schema(schema_of::<ProposeArgs>())
            .handle(|args: ProposeArgs, call: Call| async move { propose(&call, args).await }),
            Tool::write(
                "confirm_scheduled_task",
                "Create the scheduled artifact after the person explicitly confirmed the proposal in a new message.",
            )
            .min_access(Access::User)
            .schema(schema_of::<ConfirmArgs>())
            .handle({
                let scheduler = SchedulerHandle {
                    host: self.host.clone(),
                };
                move |args: ConfirmArgs, call: Call| {
                    let scheduler = scheduler.clone();
                    async move { confirm(&call, args, &scheduler).await }
                }
            }),
        ]
    }

    fn jobs(&self) -> Vec<Job> {
        vec![Job::scheduled(
            "scheduler",
            "Scheduled artifacts",
            "Run artifact prompts whose schedule is due.",
            |call: Call| async move { next_due(&call).await },
            |call: Call, log: JobLog| async move { run_due(&call, &log).await },
        )]
    }

    fn router(&self) -> Option<Router<RouteHost>> {
        Some(
            Router::new()
                .route("/artifacts", get(list).post(create))
                .route("/artifacts/{id}", get(detail).patch(update_html))
                .route("/artifacts/{id}/page", get(page))
                .route(
                    "/artifacts/{id}/storage",
                    get(get_storage).patch(patch_storage),
                )
                .route("/artifacts/{id}/history", get(history))
                .route("/artifacts/{id}/history/restore", post(restore))
                .route(
                    "/artifacts/{id}/history/{version_id}/page",
                    get(version_page),
                )
                .route(
                    "/artifacts/{id}/history/{version_id}/files/{*path}",
                    get(version_file),
                )
                .route("/artifacts/{id}/files/{*path}", get(file))
                .route(
                    "/artifacts/{id}/schedule",
                    get(schedule_view).patch(update_schedule),
                )
                .route("/artifacts/{id}/schedule/preview", post(preview_schedule))
                .route("/artifacts/{id}/schedule/run", post(run_now))
                .route("/artifacts/{id}/runs", get(runs))
                .route("/artifacts/{id}/access", get(access))
                .route("/artifacts/{id}/access/grants", post(grant_access))
                .route(
                    "/artifacts/{id}/access/grants/{subject_kind}/{subject_id}",
                    axum::routing::delete(revoke_access),
                )
                .route(
                    "/artifacts/{id}/access/general",
                    axum::routing::put(set_general_access),
                )
                .layer(Extension(SchedulerHandle {
                    host: self.host.clone(),
                })),
        )
    }

    async fn prompt(&self, call: &Call) -> Vec<Section> {
        if call.private {
            return Vec::new();
        }
        if let Some(chat) = call.chat.as_ref()
            && let Ok(Some(run)) = by_run_chat(call, chat.id).await
            && let Ok(Some(row)) = by_id(call, run.artifact_id).await
        {
            let item = call.objects.item(row.item_id).await.ok().flatten();
            let title = item
                .as_ref()
                .and_then(|item| item.title.clone())
                .unwrap_or_else(|| row.title.clone());
            let archived = item.as_ref().is_some_and(|item| item.archived);
            let panel = panel_note(call, row.item_id, archived);
            let files = files_note(&file_names(&row));
            let dir = container_dir(row.id);
            let path = format!("{dir}/index.html");
            let ready = if call.read_only {
                check_materializable(call, &row)
            } else {
                materialize(call, &row).await.map(|_| ())
            };
            let opening = if ready.is_ok() {
                format!(
                    "The previous published version is already in `{dir}/`: `index.html` holds the document, {files}. Read it with `read`, update it with `edit` or `write`, then publish the new version with `update_artifact`."
                )
            } else {
                format!(
                    "Call `fetch_artifact` with `{}` to get the previous version before updating it.",
                    row.id
                )
            };
            return vec![
                Section::context(
                    "Scheduled artifact run",
                    format!(
                        "This is a scheduled run of the HTML artifact \"{title}\" (id `{}`).{panel} {opening} Use `update_artifact` with artifact_id `{}`, title \"{title}\", local_html `{path}` and the same additional files. Update the existing information rather than starting from scratch; if nothing changed, leave the artifact as it is and answer briefly. Do not ask the person questions in a scheduled run.",
                        row.id, row.id
                    ),
                )
                .order(4),
                Section::rules("Artifacts", RULES),
            ];
        }
        let row = match call.chat.as_ref() {
            Some(chat) => by_chat(call, chat.id).await.ok().flatten(),
            None => None,
        };
        let mut sections = Vec::new();
        if let Some(row) = &row {
            let item = call.objects.item(row.item_id).await.ok().flatten();
            let title = item
                .as_ref()
                .and_then(|item| item.title.clone())
                .unwrap_or_else(|| row.title.clone());
            let archived = item.as_ref().is_some_and(|item| item.archived);
            let panel = if archived {
                " This artifact is archived and hidden from the panel, so it has no panel link."
                    .to_owned()
            } else {
                match call.panel_link(&format!("/objects/{}", row.item_id)) {
                    Some(url) => format!(" Its panel URL is {url}."),
                    None => {
                        " The external panel URL is not configured, so do not give a panel link."
                            .to_owned()
                    }
                }
            };
            let files = files_note(&file_names(row));
            let dir = container_dir(row.id);
            let path = format!("{dir}/index.html");
            let ready = if call.read_only {
                check_materializable(call, row)
            } else {
                materialize(call, row).await.map(|_| ())
            };
            let opening = if ready.is_ok() {
                format!(
                    "Its working copy is in `{dir}/`: `index.html` holds the document, {files}. Read it with `read`, change it with `edit` or `write`."
                )
            } else {
                format!(
                    "Call `fetch_artifact` with `{}` to get a working copy before editing.",
                    row.id
                )
            };
            sections.push(
                Section::context(
                    "The artifact you are editing",
                    format!(
                        "The person is looking at the HTML artifact \"{title}\" (id `{}`).{panel} {opening} When it is ready, publish it with `update_artifact`: artifact_id `{}`, title \"{title}\", local_html `{path}`, and the same additional files. Do not call `publish_artifact` for this artifact and do not paste the document into the answer; answer with a short summary of what changed.",
                        row.id, row.id
                    ),
                )
                .order(5),
            );
        }
        sections.push(Section::rules("Artifacts", RULES));
        sections
    }

    async fn local_file(
        &self,
        call: &Call,
        path: &str,
    ) -> Result<Option<icarus_plugin_api::LocalFile>> {
        let Some((id, relative)) = artifact_local_path(path) else {
            return Ok(None);
        };
        let Some(row) = by_id(call, id).await? else {
            return Ok(None);
        };
        if role_of(call, &row).await?.is_none() {
            return Ok(None);
        }
        let relative = relative_path(&relative)
            .ok_or_else(|| anyhow::anyhow!("`{path}` must be a path inside the artifact"))?;
        let relative_text = relative
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let name = relative
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file")
            .to_owned();
        let mime = if relative_text == "index.html" {
            "text/html".to_owned()
        } else {
            mime_guess::from_path(&relative)
                .first_or_octet_stream()
                .to_string()
        };
        let bytes = if relative_text == "index.html" {
            Some(row.html.into_bytes())
        } else if let Some(content) = row.files.get(&relative_text).and_then(Value::as_str) {
            Some(content.as_bytes().to_vec())
        } else if let Some(workspace) = &call.workspace {
            let dir = workspace.join(DIRECTORY).join(row.id.to_string());
            let Ok(canonical_dir) = tokio::fs::canonicalize(&dir).await else {
                return Ok(None);
            };
            let target = dir.join(&relative);
            let Ok(canonical) = tokio::fs::canonicalize(&target).await else {
                return Ok(None);
            };
            if !canonical.starts_with(&canonical_dir) || !canonical.is_file() {
                return Ok(None);
            }
            tokio::fs::read(&canonical).await.ok()
        } else {
            None
        };
        Ok(bytes.map(|bytes| icarus_plugin_api::LocalFile { name, mime, bytes }))
    }
}

/// An artifact file path in the forms the model writes: `/workspace/artifacts/<id>/...`,
/// `workspace/artifacts/<id>/...` or `artifacts/<id>/...`. Returns the artifact id and the
/// path inside its bundle.
fn artifact_local_path(raw: &str) -> Option<(Uuid, String)> {
    let mut path = raw.trim();
    if let Some(rest) = path.strip_prefix("file://") {
        path = rest;
    }
    let path = path
        .strip_prefix("/workspace/")
        .or_else(|| path.strip_prefix("workspace/"))
        .or_else(|| path.strip_prefix("/artifacts/"))
        .or_else(|| path.strip_prefix("artifacts/"))
        .or_else(|| path.strip_prefix("/workspace"))
        .or_else(|| path.strip_prefix("workspace"))
        .unwrap_or(path);
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = path.strip_prefix("artifacts/").unwrap_or(path);
    let (id, rest) = path.split_once('/')?;
    let id = Uuid::parse_str(id.trim()).ok()?;
    if rest.trim().is_empty() {
        return None;
    }
    Some((id, rest.to_owned()))
}

// ---------------------------------------------------------------- schedule API

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScheduleView {
    configured: bool,
    prompt: String,
    schedule: Value,
    timezone: String,
    enabled: bool,
    next_run_at: Option<i64>,
    last_run_at: Option<i64>,
    last_run_status: Option<String>,
    last_run_error: Option<String>,
    running: bool,
}

fn ensure_scheduled(row: &artifact::Model) -> std::result::Result<(), RouteError> {
    if row.schedule_prompt.is_none() {
        return Err(RouteError::new(
            StatusCode::BAD_REQUEST,
            "this artifact has no schedule",
        ));
    }
    Ok(())
}

async fn schedule_view_for(call: &Call, row: &artifact::Model) -> Result<ScheduleView> {
    let configured = row.schedule_prompt.is_some();
    let schedule = match row
        .schedule
        .as_ref()
        .and_then(|value| serde_json::from_value::<TaskSchedule>(value.clone()).ok())
    {
        Some(schedule) => json!(schedule),
        None => json!(TaskSchedule::Daily {
            time: "09:00".to_owned()
        }),
    };
    let timezone = if row.schedule_timezone.trim().is_empty() {
        row_default_timezone()
    } else {
        row.schedule_timezone.clone()
    };
    Ok(ScheduleView {
        configured,
        prompt: row.schedule_prompt.clone().unwrap_or_default(),
        schedule,
        timezone,
        enabled: row.schedule_enabled,
        next_run_at: row.next_run_at.map(|value| value.timestamp_millis()),
        last_run_at: row.last_run_at.map(|value| value.timestamp_millis()),
        last_run_status: row.last_run_status.clone(),
        last_run_error: row.last_run_error.clone(),
        running: has_running_run(call, row.id).await.unwrap_or(false),
    })
}

async fn schedule_view(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> std::result::Result<Json<ScheduleView>, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Viewer).await?;
    ensure_scheduled(&row)?;
    Ok(Json(
        schedule_view_for(&call, &row)
            .await
            .map_err(RouteError::from)?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateScheduleBody {
    prompt: String,
    schedule: TaskSchedule,
    #[serde(default)]
    timezone: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

async fn update_schedule(
    State(env): State<RouteHost>,
    Extension(scheduler): Extension<SchedulerHandle>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
    Json(body): Json<UpdateScheduleBody>,
) -> std::result::Result<Json<ScheduleView>, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Editor).await?;
    ensure_scheduled(&row)?;
    let prompt = body.prompt.trim().to_owned();
    if prompt.is_empty() {
        return Err(RouteError::new(
            StatusCode::BAD_REQUEST,
            "write what the agent should do on the schedule",
        ));
    }
    if prompt.chars().count() > 8000 {
        return Err(RouteError::new(
            StatusCode::BAD_REQUEST,
            "the prompt is too long (8000 characters max)",
        ));
    }
    let timezone_name = body
        .timezone
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(row_default_timezone);
    let normalized = normalize_schedule(&body.schedule)
        .map_err(|error| RouteError::new(StatusCode::BAD_REQUEST, error))?;
    let tz = timezone(&timezone_name)
        .map_err(|error| RouteError::new(StatusCode::BAD_REQUEST, error))?;
    let enabled = body.enabled.unwrap_or(row.schedule_enabled);
    let next = if enabled {
        Some(next_run_after(&normalized, Utc::now(), tz).ok_or_else(|| {
            RouteError::new(
                StatusCode::BAD_REQUEST,
                if matches!(normalized, TaskSchedule::Once { .. }) {
                    "this time has already passed; choose a future one"
                } else {
                    "this schedule has no upcoming run"
                },
            )
        })?)
    } else {
        None
    };
    let mut active: artifact::ActiveModel = row.into();
    active.schedule_prompt = Set(Some(prompt));
    active.schedule = Set(Some(json!(normalized)));
    active.schedule_timezone = Set(tz.name().to_owned());
    active.schedule_enabled = Set(enabled);
    active.next_run_at = Set(next);
    active.updated_at = Set(Utc::now());
    let row = active
        .update(call.db.conn())
        .await
        .map_err(RouteError::from)?;
    scheduler.reschedule();
    call.objects
        .touch_item(row.item_id)
        .await
        .map_err(RouteError::from)?;
    // Keep the task clock icon on the scheduled artifact's sidebar row.
    call.db
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "update public.panel_item set icon = $1 where id = $2",
            [TASK_ICON.into(), row.item_id.into()],
        ))
        .await
        .map_err(RouteError::from)?;
    Ok(Json(
        schedule_view_for(&call, &row)
            .await
            .map_err(RouteError::from)?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewScheduleBody {
    schedule: TaskSchedule,
    #[serde(default)]
    timezone: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

async fn preview_schedule(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
    Json(body): Json<PreviewScheduleBody>,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Editor).await?;
    ensure_scheduled(&row)?;
    let normalized = normalize_schedule(&body.schedule)
        .map_err(|error| RouteError::new(StatusCode::BAD_REQUEST, error))?;
    let timezone_name = body
        .timezone
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(row_default_timezone);
    let tz = timezone(&timezone_name)
        .map_err(|error| RouteError::new(StatusCode::BAD_REQUEST, error))?;
    let enabled = body.enabled.unwrap_or(true);
    let next = if enabled {
        Some(next_run_after(&normalized, Utc::now(), tz).ok_or_else(|| {
            RouteError::new(
                StatusCode::BAD_REQUEST,
                if matches!(normalized, TaskSchedule::Once { .. }) {
                    "this time has already passed; choose a future one"
                } else {
                    "this schedule has no upcoming run"
                },
            )
        })?)
    } else {
        None
    };
    Ok(Json(json!({
        "nextRunAt": next.map(|value| value.timestamp_millis()),
    })))
}

async fn run_now(
    State(env): State<RouteHost>,
    Extension(scheduler): Extension<SchedulerHandle>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Editor).await?;
    ensure_scheduled(&row)?;
    if has_running_run(&call, row.id)
        .await
        .map_err(RouteError::from)?
    {
        return Err(RouteError::new(
            StatusCode::CONFLICT,
            "a scheduled run of this artifact is already running",
        ));
    }
    let call = call.clone();
    let row = row.clone();
    tokio::spawn(async move {
        if let Err(error) = perform_run(&call, &row, Utc::now(), None).await {
            let message = format!("{error:#}");
            let _ = set_artifact_failure(&call, row.id, &message).await;
            eprintln!("manual scheduled run of {}: {message}", row.id);
        }
        scheduler.reschedule();
    });
    Ok(Json(json!({ "ok": true })))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunView {
    id: Uuid,
    chat_id: Uuid,
    scheduled_for: i64,
    started_at: i64,
    finished_at: Option<i64>,
    status: String,
    error: Option<String>,
    title: Option<String>,
    description: Option<String>,
}

async fn runs(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Viewer).await?;
    ensure_scheduled(&row)?;
    let rows = artifact_run::Entity::find()
        .filter(artifact_run::Column::ArtifactId.eq(row.id))
        .order_by_desc(artifact_run::Column::StartedAt)
        .limit(100)
        .all(call.db.conn())
        .await
        .map_err(RouteError::from)?;
    let version_ids: Vec<Uuid> = rows.iter().filter_map(|run| run.version_id).collect();
    let versions: HashMap<Uuid, artifact_version::Model> = if version_ids.is_empty() {
        HashMap::new()
    } else {
        artifact_version::Entity::find()
            .filter(artifact_version::Column::Id.is_in(version_ids))
            .all(call.db.conn())
            .await
            .map_err(RouteError::from)?
            .into_iter()
            .map(|version| (version.id, version))
            .collect()
    };
    let views = rows
        .into_iter()
        .map(|run| {
            let version = run.version_id.and_then(|id| versions.get(&id));
            RunView {
                id: run.id,
                chat_id: run.chat_id,
                scheduled_for: run.scheduled_for.timestamp_millis(),
                started_at: run.started_at.timestamp_millis(),
                finished_at: run.finished_at.map(|value| value.timestamp_millis()),
                status: run.status,
                error: run.error,
                title: version.map(|version| version.title.clone()),
                description: version.map(|version| version.description.clone()),
            }
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "runs": views })))
}

// ---------------------------------------------------------------- the panel's data

#[derive(Deserialize)]
struct NewArtifact {
    #[serde(default)]
    title: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactView {
    artifact_id: Uuid,
    item_id: Uuid,
    chat_id: Uuid,
    title: String,
    role: ObjectRole,
    scheduled: bool,
    archived: bool,
}

async fn view_with_role(call: &Call, row: &artifact::Model, role: ObjectRole) -> ArtifactView {
    let item = call.objects.item(row.item_id).await.ok().flatten();
    let title = item
        .as_ref()
        .and_then(|item| item.title.clone())
        .unwrap_or_else(|| row.title.clone());
    let archived = item.as_ref().is_some_and(|item| item.archived);
    ArtifactView {
        artifact_id: row.id,
        item_id: row.item_id,
        chat_id: row.chat_id,
        title,
        role,
        scheduled: row.schedule_prompt.is_some(),
        archived,
    }
}

async fn insert_artifact(call: &Call, title: &str, html: &str) -> Result<ArtifactView> {
    let owner = call.user_id()?;
    let title = title_or(title);
    let chat = call.objects.create_chat(Some(&title), false).await?;
    let item = call
        .objects
        .create_item("artifact.html", &title, Some(ARTIFACT_ICON), Some(chat.id))
        .await?;
    let row = artifact::ActiveModel {
        id: Set(Uuid::new_v4()),
        owner_id: Set(owner),
        item_id: Set(item.id),
        chat_id: Set(chat.id),
        title: Set(title.clone()),
        html: Set(html.to_owned()),
        files: Set(json!({})),
        ..Default::default()
    }
    .insert(call.db.conn())
    .await?;
    call.objects.own(OBJECT_KIND, row.item_id).await?;
    let snapshot = Snapshot::of(&row);
    record_version(call, row.id, None, &snapshot, Some(owner)).await?;
    Ok(view_with_role(call, &row, ObjectRole::Owner).await)
}

async fn list(
    State(env): State<RouteHost>,
    headers: HeaderMap,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call("artifact", &headers).await?;
    call.require_page(Access::User)?;
    let rows = artifact::Entity::find()
        .order_by_desc(artifact::Column::UpdatedAt)
        .all(call.db.conn())
        .await
        .map_err(RouteError::from)?;
    let mut out = Vec::new();
    for row in &rows {
        let Some(role) = role_of(&call, row).await.map_err(RouteError::from)? else {
            continue;
        };
        out.push(view_with_role(&call, row, role).await);
    }
    Ok(Json(json!({ "artifacts": out })))
}

async fn create(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    body: Option<Json<NewArtifact>>,
) -> std::result::Result<(StatusCode, Json<ArtifactView>), RouteError> {
    let call = env.call("artifact", &headers).await?;
    call.require_page(Access::User)?;
    let title = body
        .and_then(|Json(body)| body.title)
        .map(|title| title.trim().to_owned())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| "New artifact".to_owned());
    let view = insert_artifact(&call, &title, STARTER)
        .await
        .map_err(RouteError::from)?;
    Ok((StatusCode::CREATED, Json(view)))
}

async fn detail(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> std::result::Result<Json<ArtifactView>, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, role) = route_artifact(&call, id, ObjectRole::Viewer).await?;
    Ok(Json(view_with_role(&call, &row, role).await))
}

#[derive(Deserialize)]
struct UpdatedHtml {
    html: String,
}

async fn update_html(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
    Json(body): Json<UpdatedHtml>,
) -> std::result::Result<Json<ArtifactView>, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, role) = route_artifact(&call, id, ObjectRole::Editor).await?;
    let author = call.user.as_ref().map(|user| user.id);
    let before = Snapshot::of(&row);
    if body.html == row.html {
        return Ok(Json(view_with_role(&call, &row, role).await));
    }
    let mut active: artifact::ActiveModel = row.into();
    active.html = Set(body.html);
    active.updated_at = Set(Utc::now());
    let row = active
        .update(call.db.conn())
        .await
        .map_err(RouteError::from)?;
    call.objects
        .touch_item(row.item_id)
        .await
        .map_err(RouteError::from)?;
    let after = Snapshot::of(&row);
    record_version(&call, row.id, Some(&before), &after, author)
        .await
        .map_err(RouteError::from)?;
    Ok(Json(view_with_role(&call, &row, role).await))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VersionView {
    id: Uuid,
    version: i32,
    title: String,
    description: String,
    author: Option<String>,
    mine: bool,
    created_at: i64,
    current: bool,
}

async fn history(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Viewer).await?;
    let rows = artifact_version::Entity::find()
        .filter(artifact_version::Column::ArtifactId.eq(row.id))
        .order_by_desc(artifact_version::Column::Version)
        .all(call.db.conn())
        .await
        .map_err(RouteError::from)?;
    let me = call.user.as_ref();
    let users = call.objects.users().await.unwrap_or_default();
    let current = rows.first().map(|version| version.version);
    let versions = rows
        .into_iter()
        .map(|version| {
            let mine = version.author_id.is_some() && version.author_id == me.map(|user| user.id);
            let author = version.author_id.map(|author_id| {
                if mine {
                    me.map(|user| user.display_name.clone()).unwrap_or_default()
                } else {
                    users
                        .iter()
                        .find(|user| user.id == author_id)
                        .map(|user| user.display_name.clone())
                        .unwrap_or_else(|| author_id.to_string())
                }
            });
            VersionView {
                id: version.id,
                current: current == Some(version.version),
                version: version.version,
                title: version.title,
                description: version.description,
                author,
                mine,
                created_at: version.created_at.timestamp_millis(),
            }
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "versions": versions })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RestoreBody {
    version_id: Uuid,
}

async fn restore(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
    Json(body): Json<RestoreBody>,
) -> std::result::Result<Json<ArtifactView>, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, role) = route_artifact(&call, id, ObjectRole::Editor).await?;
    let author = call.user.as_ref().map(|user| user.id);
    let version = artifact_version::Entity::find_by_id(body.version_id)
        .filter(artifact_version::Column::ArtifactId.eq(row.id))
        .one(call.db.conn())
        .await
        .map_err(RouteError::from)?
        .ok_or_else(|| RouteError::new(StatusCode::NOT_FOUND, "version not found"))?;
    let before = Snapshot::of(&row);
    let target = Snapshot::of_version(&version);
    if target == before {
        return Ok(Json(view_with_role(&call, &row, role).await));
    }
    if target.title != row.title {
        call.objects
            .rename_item(row.item_id, &target.title)
            .await
            .map_err(RouteError::from)?;
    }
    let mut active: artifact::ActiveModel = row.into();
    active.title = Set(target.title.clone());
    active.html = Set(target.html.clone());
    active.files = Set(target.files.clone());
    active.updated_at = Set(Utc::now());
    let row = active
        .update(call.db.conn())
        .await
        .map_err(RouteError::from)?;
    call.objects
        .touch_item(row.item_id)
        .await
        .map_err(RouteError::from)?;
    record_version(&call, row.id, Some(&before), &target, author)
        .await
        .map_err(RouteError::from)?;
    Ok(Json(view_with_role(&call, &row, role).await))
}

const STORAGE_MAX_ENTRIES: usize = 256;
const STORAGE_MAX_KEY: usize = 512;
const STORAGE_MAX_VALUE: usize = 64 * 1024;
const STORAGE_MAX_TOTAL: usize = 256 * 1024;
const STORAGE_MAX_OPS: usize = 4096;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum StorageOp {
    Set { key: String, value: String },
    Remove { key: String },
    Clear,
}

#[derive(Deserialize)]
struct StorageBody {
    #[serde(default)]
    ops: Vec<StorageOp>,
}

fn storage_entries_from_value(data: &Value) -> BTreeMap<String, String> {
    let mut entries = BTreeMap::new();
    if let Some(object) = data.as_object() {
        for (key, value) in object {
            if let Some(value) = value.as_str() {
                entries.insert(key.clone(), value.to_owned());
            }
        }
    }
    entries
}

fn storage_entries(row: &artifact_storage::Model) -> BTreeMap<String, String> {
    storage_entries_from_value(&row.data)
}

async fn artifact_storage_entries(
    call: &Call,
    artifact_id: Uuid,
) -> std::result::Result<BTreeMap<String, String>, RouteError> {
    let Some(user) = call.user.as_ref() else {
        return Ok(BTreeMap::new());
    };
    let row = artifact_storage::Entity::find_by_id((artifact_id, user.id))
        .one(call.db.conn())
        .await
        .map_err(RouteError::from)?;
    Ok(row.as_ref().map(storage_entries).unwrap_or_default())
}

fn validate_storage(
    entries: BTreeMap<String, String>,
) -> std::result::Result<BTreeMap<String, String>, RouteError> {
    if entries.len() > STORAGE_MAX_ENTRIES {
        return Err(RouteError::new(
            StatusCode::BAD_REQUEST,
            format!("artifact storage allows at most {STORAGE_MAX_ENTRIES} entries"),
        ));
    }
    let mut total = 0usize;
    for (key, value) in &entries {
        if key.contains('\0') || value.contains('\0') {
            return Err(RouteError::new(
                StatusCode::BAD_REQUEST,
                "artifact storage strings cannot contain NUL",
            ));
        }
        if key.len() > STORAGE_MAX_KEY {
            return Err(RouteError::new(
                StatusCode::BAD_REQUEST,
                format!("artifact storage keys allow at most {STORAGE_MAX_KEY} bytes"),
            ));
        }
        if value.len() > STORAGE_MAX_VALUE {
            return Err(RouteError::new(
                StatusCode::BAD_REQUEST,
                format!("artifact storage values allow at most {STORAGE_MAX_VALUE} bytes"),
            ));
        }
        total = total.checked_add(key.len() + value.len()).ok_or_else(|| {
            RouteError::new(StatusCode::BAD_REQUEST, "artifact storage is too large")
        })?;
    }
    if total > STORAGE_MAX_TOTAL {
        return Err(RouteError::new(
            StatusCode::BAD_REQUEST,
            format!("artifact storage allows at most {STORAGE_MAX_TOTAL} bytes in total"),
        ));
    }
    Ok(entries)
}

async fn get_storage(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Viewer).await?;
    let entries = artifact_storage_entries(&call, row.id).await?;
    Ok(Json(json!({ "entries": entries })))
}

async fn patch_storage(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
    Json(body): Json<StorageBody>,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Viewer).await?;
    let user_id = call
        .user
        .as_ref()
        .map(|user| user.id)
        .ok_or_else(|| RouteError::forbidden("artifact storage needs a signed-in person"))?;
    if body.ops.len() > STORAGE_MAX_OPS {
        return Err(RouteError::new(
            StatusCode::BAD_REQUEST,
            format!("artifact storage allows at most {STORAGE_MAX_OPS} changes at once"),
        ));
    }
    let txn = call.db.conn().begin().await.map_err(RouteError::from)?;
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "insert into plugin_artifact.artifact_storage (artifact_id, user_id, data)
         values ($1, $2, '{}'::jsonb)
         on conflict (artifact_id, user_id) do nothing",
        [row.id.into(), user_id.into()],
    ))
    .await
    .map_err(RouteError::from)?;
    let current = txn
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select data::text as data
             from plugin_artifact.artifact_storage
             where artifact_id = $1 and user_id = $2
             for update",
            [row.id.into(), user_id.into()],
        ))
        .await
        .map_err(RouteError::from)?;
    let mut entries = match current.and_then(|row| row.try_get::<String>("", "data").ok()) {
        Some(text) => serde_json::from_str::<Value>(&text)
            .map(|value| storage_entries_from_value(&value))
            .unwrap_or_default(),
        None => BTreeMap::new(),
    };
    for op in body.ops {
        match op {
            StorageOp::Set { key, value } => {
                entries.insert(key, value);
            }
            StorageOp::Remove { key } => {
                entries.remove(&key);
            }
            StorageOp::Clear => entries.clear(),
        }
    }
    let entries = validate_storage(entries)?;
    let data = serde_json::to_value(&entries)
        .map_err(|error| RouteError::new(StatusCode::BAD_REQUEST, error.to_string()))?;
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "update plugin_artifact.artifact_storage
         set data = $3, updated_at = now()
         where artifact_id = $1 and user_id = $2",
        [
            row.id.into(),
            user_id.into(),
            sea_orm::Value::Json(Some(Box::new(data))),
        ],
    ))
    .await
    .map_err(RouteError::from)?;
    txn.commit().await.map_err(RouteError::from)?;
    Ok(Json(json!({ "entries": entries })))
}

/// The published document as a page of its own, mounted in the panel's iframe. Relative file
/// references resolve against `files/`, where the bundle's other files are served.
async fn page(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> std::result::Result<Response, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Viewer).await?;
    let base = format!("/api/plugins/artifact/data/artifacts/{id}/files/");
    let entries = artifact_storage_entries(&call, row.id).await?;
    let storage = storage_script(&entries, call.user.is_some());
    Ok(page_response(page_body(
        &row.title, &row.html, &base, true, &storage,
    )))
}

/// An older snapshot as a read-only page for the history preview. It never includes inline
/// editing, and relative files resolve against that version's own bundle.
async fn version_page(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath((id, version_id)): AxumPath<(Uuid, Uuid)>,
) -> std::result::Result<Response, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Viewer).await?;
    let version = artifact_version::Entity::find_by_id(version_id)
        .filter(artifact_version::Column::ArtifactId.eq(row.id))
        .one(call.db.conn())
        .await
        .map_err(RouteError::from)?
        .ok_or_else(|| RouteError::new(StatusCode::NOT_FOUND, "version not found"))?;
    let base = format!("/api/plugins/artifact/data/artifacts/{id}/history/{version_id}/files/");
    let entries = artifact_storage_entries(&call, row.id).await?;
    let storage = storage_script(&entries, call.user.is_some());
    Ok(page_response(page_body(
        &version.artifact_title,
        &version.html,
        &base,
        false,
        &storage,
    )))
}

fn page_response(body: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CONTENT_SECURITY_POLICY, "sandbox allow-scripts"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
        .into_response()
}

/// A complete document is served as it is, with a base for its files; a fragment is wrapped in
/// the artifact page that styles the document classes. The current page gets the inline editing
/// script, which the client strips back out before saving; an older version is preview-only.
fn page_body(title: &str, document: &str, base: &str, editable: bool, storage: &str) -> String {
    let html = document.trim_start();
    let lower = html.to_ascii_lowercase();
    if lower.starts_with("<!doctype") || lower.starts_with("<html") {
        let base_tag = format!("<base data-icarus-injected=\"base\" href=\"{base}\">");
        let head_tags = format!("{base_tag}{storage}");
        let with_base = if let Some(position) = lower.find("<head")
            && let Some(end) = html[position..].find('>')
        {
            let at = position + end + 1;
            format!("{}{head_tags}{}", &html[..at], &html[at..])
        } else if let Some(position) = lower.find("<html")
            && let Some(end) = html[position..].find('>')
        {
            let at = position + end + 1;
            format!("{}{head_tags}{}", &html[..at], &html[at..])
        } else {
            format!("{head_tags}{html}")
        };
        if !editable {
            return with_base;
        }
        return format!(
            "{with_base}\n<script data-icarus-injected=\"inline\">{INLINE_SCRIPT}</script>"
        );
    }
    let tail = if editable {
        format!("{PAGE_BEFORE_SCRIPT}{INLINE_SCRIPT}{PAGE_END}")
    } else {
        "</div>\n</body>\n</html>".to_owned()
    };
    format!(
        "{PAGE_START}{base}{PAGE_BEFORE_TITLE}{}{PAGE_BEFORE_STYLE}{PAGE_STYLE}{PAGE_BEFORE_HTML}{storage}<div class=\"artifact-html\" data-icarus-wrapper>{html}{tail}",
        escape_html(title),
    )
}

async fn file(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath((id, path)): AxumPath<(Uuid, String)>,
) -> std::result::Result<Response, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Viewer).await?;
    file_response(&row.files, &path)
}

async fn version_file(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath((id, version_id, path)): AxumPath<(Uuid, Uuid, String)>,
) -> std::result::Result<Response, RouteError> {
    let call = env.call_optional("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Viewer).await?;
    let version = artifact_version::Entity::find_by_id(version_id)
        .filter(artifact_version::Column::ArtifactId.eq(row.id))
        .one(call.db.conn())
        .await
        .map_err(RouteError::from)?
        .ok_or_else(|| RouteError::new(StatusCode::NOT_FOUND, "version not found"))?;
    file_response(&version.files, &path)
}

fn file_response(files: &Value, path: &str) -> std::result::Result<Response, RouteError> {
    let content = files
        .get(path)
        .and_then(Value::as_str)
        .ok_or_else(|| RouteError::new(StatusCode::NOT_FOUND, "file not found"))?;
    let mime = mime_guess::from_path(path)
        .first_or_octet_stream()
        .to_string();
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        content.to_owned(),
    )
        .into_response())
}

fn parse_subject(
    subject_kind: SubjectKind,
    subject_id: Option<&str>,
) -> std::result::Result<Option<Uuid>, RouteError> {
    match subject_kind {
        SubjectKind::User | SubjectKind::Group => subject_id
            .ok_or_else(|| RouteError::new(StatusCode::BAD_REQUEST, "a subject id is required"))
            .and_then(|id| {
                id.parse()
                    .map(Some)
                    .map_err(|_| RouteError::new(StatusCode::BAD_REQUEST, "invalid subject id"))
            }),
        SubjectKind::Registered | SubjectKind::Anonymous => Ok(None),
    }
}

fn share_error(error: anyhow::Error) -> RouteError {
    RouteError::new(StatusCode::BAD_REQUEST, format!("{error:#}"))
}

async fn access(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> std::result::Result<Json<ObjectAccess>, RouteError> {
    let call = env.call("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Owner).await?;
    let view = call
        .objects
        .access(OBJECT_KIND, row.item_id)
        .await
        .map_err(RouteError::from)?;
    Ok(Json(view))
}

async fn grant_access(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
    Json(input): Json<AccessGrantInput>,
) -> std::result::Result<Json<ObjectAccess>, RouteError> {
    let call = env.call("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Owner).await?;
    let subject_id = parse_subject(input.subject_kind, input.subject_id.as_deref())?;
    let mut targets = vec![
        (OBJECT_KIND.to_owned(), row.item_id),
        ("chat".to_owned(), row.chat_id),
    ];
    for chat in run_chat_ids(&call, row.id)
        .await
        .map_err(RouteError::from)?
    {
        targets.push(("chat".to_owned(), chat));
    }
    for (kind, object) in targets {
        call.objects
            .grant(&kind, object, input.subject_kind, subject_id, input.role)
            .await
            .map_err(share_error)?;
    }
    let view = call
        .objects
        .access(OBJECT_KIND, row.item_id)
        .await
        .map_err(RouteError::from)?;
    Ok(Json(view))
}

async fn revoke_access(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath((id, subject_kind, subject_id)): AxumPath<(Uuid, String, String)>,
) -> std::result::Result<Json<ObjectAccess>, RouteError> {
    let call = env.call("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Owner).await?;
    let subject_kind = SubjectKind::parse(&subject_kind)
        .ok_or_else(|| RouteError::new(StatusCode::BAD_REQUEST, "unknown subject kind"))?;
    let subject_id = parse_subject(subject_kind, Some(&subject_id))?;
    let mut targets = vec![
        (OBJECT_KIND.to_owned(), row.item_id),
        ("chat".to_owned(), row.chat_id),
    ];
    for chat in run_chat_ids(&call, row.id)
        .await
        .map_err(RouteError::from)?
    {
        targets.push(("chat".to_owned(), chat));
    }
    for (kind, object) in targets {
        call.objects
            .revoke(&kind, object, subject_kind, subject_id)
            .await
            .map_err(share_error)?;
    }
    let view = call
        .objects
        .access(OBJECT_KIND, row.item_id)
        .await
        .map_err(RouteError::from)?;
    Ok(Json(view))
}

async fn set_general_access(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
    Json(input): Json<GeneralAccessInput>,
) -> std::result::Result<Json<ObjectAccess>, RouteError> {
    let call = env.call("artifact", &headers).await?;
    let (row, _) = route_artifact(&call, id, ObjectRole::Owner).await?;
    let mut targets = vec![
        (OBJECT_KIND.to_owned(), row.item_id),
        ("chat".to_owned(), row.chat_id),
    ];
    for chat in run_chat_ids(&call, row.id)
        .await
        .map_err(RouteError::from)?
    {
        targets.push(("chat".to_owned(), chat));
    }
    for (kind, object) in targets {
        call.objects
            .set_general(&kind, object, input.scope, input.role)
            .await
            .map_err(share_error)?;
    }
    let view = call
        .objects
        .access(OBJECT_KIND, row.item_id)
        .await
        .map_err(RouteError::from)?;
    Ok(Json(view))
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[derive(JsonSchema, Deserialize)]
struct ListArgs {}

#[derive(JsonSchema, Deserialize)]
struct SearchArgs {
    /// Text to look for in an artifact's title or document text.
    query: String,
}

#[derive(JsonSchema, Deserialize)]
struct PublishArgs {
    /// The title the sidebar shows for the new artifact.
    title: String,
    /// The workspace path of the HTML document, e.g. `drafts/report/index.html`.
    local_html: String,
    /// The other text files (CSS, JS, SVG, JSON) the document uses, under the same directory.
    #[serde(default)]
    additional_files: Vec<String>,
}

#[derive(JsonSchema, Deserialize)]
struct UpdateArgs {
    /// The artifact id returned by `publish_artifact`, `list_artifacts` or `search_artifacts`.
    artifact_id: String,
    /// A new title; leave it out to keep the current one.
    #[serde(default)]
    title: Option<String>,
    /// The workspace path of the changed HTML document.
    local_html: String,
    /// The other text files (CSS, JS, SVG, JSON) the document uses, under the same directory.
    #[serde(default)]
    additional_files: Vec<String>,
}

#[derive(JsonSchema, Deserialize)]
struct FetchArgs {
    /// The artifact id to copy into `/workspace/artifacts/<id>/`.
    artifact_id: String,
}

#[derive(JsonSchema, Deserialize)]
struct ProposeArgs {
    /// The title the sidebar shows for the new scheduled artifact.
    title: String,
    /// The workspace path of the draft HTML document, e.g. `drafts/parcels/index.html`.
    local_html: String,
    /// Other text files (CSS, JS, SVG, JSON) the document uses, under the same directory.
    #[serde(default)]
    additional_files: Vec<String>,
    /// The instruction the agent runs on the schedule and which keeps the artifact current.
    prompt: String,
    /// The repeat rule: kind = once/daily/weekly/cron with the matching fields.
    schedule: ScheduleSpec,
    /// IANA time zone for the wall-clock rule; omit for the installation's time zone.
    #[serde(default)]
    timezone: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
struct ConfirmArgs {
    /// The proposal id returned by propose_scheduled_task.
    proposal_id: String,
}

fn artifact_id(id: &str) -> Result<Uuid> {
    Uuid::parse_str(id.trim()).map_err(|_| anyhow::anyhow!("`{id}` is not an artifact id"))
}

#[cfg(test)]
mod tests {
    use super::{page_body, searchable_text, storage_script};
    use std::collections::BTreeMap;

    #[test]
    fn searchable_text_keeps_visible_text_and_drops_markup() {
        let text = searchable_text(
            "<style>.hidden{color:red}</style><!-- secret -->\
             <p>1 &lt; 2 and 3 &gt; 2</p><script>alert(1)</script>\
             <div title=\"a > b\">Shakshuka <b>recipe</b></div>",
        );
        assert!(!text.contains("color:red"), "{text}");
        assert!(!text.contains("secret"), "{text}");
        assert!(!text.contains("alert"), "{text}");
        assert!(text.contains("1 < 2 and 3 > 2"), "{text}");
        assert!(text.contains("shakshuka recipe"), "{text}");
    }
    #[test]
    fn storage_script_escapes_snapshot_and_runs_before_document_scripts() {
        let mut entries = BTreeMap::new();
        entries.insert("count".to_owned(), "7".to_owned());
        entries.insert(
            "evil".to_owned(),
            "</script><script>alert(1)</script>".to_owned(),
        );
        let storage = storage_script(&entries, true);
        assert!(storage.contains("\\u003c/script\\u003e"), "{storage}");
        assert!(!storage.contains("</script><script>alert(1)"), "{storage}");
        assert!(storage_script(&entries, false).contains("\"persist\":false"));

        let doc = "<!doctype html><html><head><script>window.first = true</script></head><body></body></html>";
        let page = page_body("Title", doc, "/files/", true, &storage);
        let storage_at = page.find("icarus:artifact-storage").unwrap();
        let first_at = page.find("window.first").unwrap();
        assert!(storage_at < first_at, "storage must run first: {page}");
        assert!(page.contains("data-icarus-injected=\"storage\""), "{page}");
    }
}
