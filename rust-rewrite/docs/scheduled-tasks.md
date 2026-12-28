# Scheduled tasks as artifacts: design

> Status: implemented in the `artifact` plugin. This replaces the legacy separate **Tasks** page
> and virtual **Tasks** sidebar tree. Issue #359 and `~/src/icarus/design/index.html` are the
> visual reference.

## Idea

A scheduled task is not a new object type in the panel. It is an **HTML artifact with a saved
prompt and a schedule**:

- one row in the left panel, like every artifact, with its own clock icon so a recurring task is
  distinct from a static document;
- a recurring task lives either in a pin, in a user folder, or in the virtual **Tasks** sidebar
  section — never in **Recent**;
- the row opens the artifact itself;
- the right-hand panel keeps the existing Artifact chat and History and, only for a scheduled
  task, adds **Schedule** (the prompt and repeat rule) and **Runs** (chats started by the
  schedule);
- an ordinary artifact stays a plain document: it has only **Chat** and **History**, no saved
  prompt, no schedule fields, and neither the panel nor the API lets it acquire a schedule;
- access, sharing, folders, pins, rename, history and version restore are artifact behaviour and
  need no second model.

A run starts a hidden, **read-only** chat owned by the artifact owner. The model works on the
previous published version of the artifact, updates it with the ordinary `update_artifact` tool,
and the answer stays in the run chat for reading. The person can read every run in the Runs tab,
but neither the panel nor the API lets them write into a scheduled-run chat.

## The artifact screen

Default: the artifact document fills the main pane. The right panel is closed. The pencil button
opens the right panel on **Chat**. The tab pill in the panel header has two modes for an ordinary
artifact (**Chat**, **History**) and four for a scheduled task:

```
┌──────────────────────────────────────┬─────────────────────────────┐
│                                      │  [chat] [history] [clock] [runs]  share  × │
│           published HTML             │                             │
│                                      │  Chat: hidden edit chat     │
│                                      │  History: artifact versions │
│                                      │  Schedule: prompt + repeat  │
│                                      │  Runs: scheduled chats      │
└──────────────────────────────────────┴─────────────────────────────┘
```

- **Chat** — the existing hidden edit chat, unchanged (streaming, attachments, personas).
- **History** — the existing artifact versions and restore flow, unchanged.
- **Schedule** — the prompt editor and repeat rule of a scheduled task; the tab exists only on
  scheduled tasks, which are created through the confirmed tools below.
- **Runs** — chats started by scheduled runs, newest first; like Schedule, only on scheduled
  tasks. A row is titled with the change note
  of the version the run published (the same title History shows), with its description, run
  time, status (running / done / failed) and error text if any. A run that changed nothing says
  so instead of leaving the time and status as an orphaned heading. Clicking a row opens that
  chat read-only; a back action returns to the run list.

The tab controls are 30×30 round icon buttons in one pill, matching the existing chat/history
pill. Tabs support arrow keys, Home and End.

## Schedule tab

Content stays inside the right panel, in one flat column; no cards, no separator rules, no
descriptive subtitles. Fields are stacked only where the narrow panel needs it:

```
┌─────────────────────────────────┐
│ Prompt                          │
│ ┌─────────────────────────────┐ │
│ │ Check my parcels and update │ │
│ │ the list of current statuses│ │
│ └─────────────────────────────┘ │
│                                 │
│ Repeat                          │
│ ( Once )( Daily )( Weekly )(Cron) │
│                                 │
│ 09:00              [Europe/...] │
│ (Mon)(Tue)(Wed)(Thu)(Fri)(Sat)(Sun) │
│                                 │
│ Next run: tomorrow, 09:00       │
│ Last run: today, 09:00 · done   │
│                                 │
│ [Save]  [Run now]  [Enabled ●]  │
└─────────────────────────────────┘
```

- **Prompt** is a plain textarea, 44 px radius, paper background, same font as the other forms.
  Empty prompt or schedule errors are refused with a short human message under the field.
- **Repeat** is a custom segmented control: Once, Daily, Weekly, Cron. It never uses a native
  select. Time and date are text inputs with `HH:MM` / `YYYY-MM-DD` hints, not ugly browser
  widgets. Weekdays are pill toggles.
- **Cron** is a single text field with a short hint for the five fields (`minute hour day month
  weekday`), macros `@daily`, `@weekly`, etc. Invalid or never-firing expressions are refused.
- **Enabled** is a compact pill toggle. Disabling keeps the prompt and schedule but stops runs;
  enabling recomputes the next run from now, never fires a missed time immediately.
- **Save** writes prompt, repeat, timezone and enabled in one request. A new task starts with
  the browser's time zone (`Intl.DateTimeFormat().resolvedOptions().timeZone`); the time zone is
  shown in its own field so a task created by the chat tool can be corrected, and "every day at
  09:00" stays 09:00 for the person across DST.
- **Run now** starts the same run path immediately; the button is disabled while a run for this
  artifact is running.
- Next/last run are formatted in the browser's local time. A failed last run shows the error
  text politely in place; a missing last run says it has not run yet.

The Schedule tab belongs to scheduled tasks only. Ordinary artifacts have no Schedule tab, and
the schedule endpoints refuse them (`this artifact has no schedule`) instead of turning them
into tasks. There is no delete-the-schedule flow in this iteration — the artifact itself can
still be deleted from its existing artifact controls. (Artifact deletion remains the
owner-only action.)

## Runs tab

```
┌─────────────────────────────────┐
│ Parcels refreshed         done  │
│ Two parcels are in transit.     │
│ 15 Feb, 09:00                   │
│ Run failed              failed  │
│ Could not reach the provider…   │
│ 14 Feb, 09:00                   │
│ No changes                done  │
│ 13 Feb, 09:00                   │
└─────────────────────────────────┘
```

- The list is newest first; dates are in the person's local time. The heading is the change
  note of the last artifact version the run published, so the run list and History read the
  same summary; running, failed and no-change runs fall back to their status wording.
- Opening a run shows the ordinary chat feed with `read_only` set: the composer and upload
  controls are hidden. The server also refuses `POST /api/chats/{id}/messages` and uploads to a
  read-only chat.
- Running rows show a spinner in place of the status icon; a failed row shows a discreet error
  icon and the error sentence.

## Creating a scheduled task from an ordinary chat

The assistant has two explicit tools, and creation is always confirmed by the person:

1. `propose_scheduled_task` validates the draft HTML, prompt and schedule and stores a pending
   proposal for the current chat. It creates **nothing** yet. It returns a proposal id and asks
   the model to show the person the exact title, prompt and schedule and wait for an explicit
   "yes".
2. `confirm_scheduled_task` accepts only a proposal from the same owner and chat, still pending,
   and only after a new explicit affirmative user message in that chat (it compares the saved
   history and refuses if the model tries to confirm in the same turn). On confirmation it
   publishes the artifact and activates the schedule, exactly like the ordinary publish path.

False positives are harmless: a proposal is invisible in the sidebar and does nothing until the
person confirms. The normal `publish_artifact` remains unchanged for ordinary artifacts.

## Data and ownership

The artifact plugin owns the schedule fields on `artifact` and an `artifact_run` table:

- `artifact`: `schedule_prompt`, `schedule` (jsonb repeat rule), `schedule_timezone`,
  `schedule_enabled`, `next_run_at`, `last_run_at`, `last_run_status`, `last_run_error`.
- `artifact_run`: id, artifact id, chat id, started/finished timestamps, status, error, and the
  last `version_id` the run published (the change note that titles the run in the Runs list).
- `chat` gets an engine-owned `read_only` boolean, so the read-only rule lives in the engine
  and is enforced by the chat API, not only hidden in the UI.

A schedule-driven plugin job asks the host to wake at the earliest `next_run_at` among enabled
scheduled artifacts instead of polling on a fixed interval. The host reads the next due time at
startup and after every run, and the plugin wakes it when a schedule is created or changed. A due
row is claimed atomically by moving `next_run_at` forward, then the run chat is created (hidden
and read-only), an `artifact_run` row is inserted, and the prompt is run through the engine's
`Turns` door as the artifact owner. A missed run is caught up once; the next run is computed from
the current moment. One run per artifact at a time (a `running` row or claimed next time prevents
overlap).

The prompt assembled for a run chat puts the previous published artifact into
`/workspace/artifacts/<id>/` and tells the model to read/update it with `update_artifact`; this
is the same artifact working copy used by the edit chat, so the model sees the previous version.

## Permissions and edge cases

- Viewing the schedule and runs of a scheduled task follows the artifact role: viewer reads,
  editor edits the schedule, owner shares/deletes. Ordinary artifacts have no schedule; guests
  are refused by the plugin page gate as everywhere.
- The schedule job runs as the installation, but creates and runs the chat as the artifact
  owner; the engine validates that the chat belongs to that owner.
- A deleted artifact cascades its runs and schedule; a deleted run chat is removed from the list.
- No provider or busy chat: the run ends with a failed status and the error is shown in the
  Runs tab and in the last-run line. A failed run does not stop future runs.
- Time zone changes only affect newly computed runs; existing next-run timestamps remain as
  computed until the schedule is saved again or the next run advances it.
- Narrow panel: the schedule fields stack, the weekday pills wrap, and the tab pill stays on one
  line; at 375 px there is no horizontal scroll.
- Empty runs state: a short centered note with the clock icon, matching the empty history state.

## Localization

All strings go through `tr()`/`trp()`/`trn()` in English and have Russian entries in
`crates/panel/locales/ru.json`.

## Screenshots

The artifact opens without the side panel:

![The scheduled artifact with the panel closed](artifacts/scheduled-artifact.png)

The Schedule tab with the saved prompt, next run and last run:

![The Schedule tab](artifacts/scheduled-schedule-tab.png)

The Runs tab:

![The Runs tab](artifacts/scheduled-runs-tab.png)

A scheduled run chat, read-only — no composer:

![A read-only scheduled run chat](artifacts/scheduled-run-readonly.png)
