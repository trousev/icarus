---
name: check
description: >
  Final readiness gate before opening an Icarus PR: tests and lint, evals (if AI behaviour),
  independent live end-to-end verification with screenshots/evidence, review completion, and a PR
  body with proof. Use when implementation is ready to ship; do not open the PR until every
  applicable item passes.
---

# Check

This is the gate between "implemented" and "ready-to-merge PR". If an item is not satisfied, go
back and fix it; do not open the PR with a missing check.

Run Rust commands from `rust-rewrite/` unless stated. Builds are capped by `./script/limit` inside
the scripts; do not run uncapped workspace builds.

## 1. Automated checks

- Relevant targeted tests while iterating; final full gate:
  - `cd rust-rewrite && ./script/lint`
  - `cd rust-rewrite && ./script/test`
- Panel-only logic tests when relevant: `cd rust-rewrite/crates/panel && cargo test`
- If the panel changed: `cd rust-rewrite && ./script/panel --release` (the bundle is embedded at
  compile time).
- If plugins/host changed: `cargo test -p icarus --test plugins` (with `DATABASE_URL` or via
  `./script/test`) and Docker-backed `pi_bridge` when the bridge/pi path changed.
- Record exact commands and results; no "should pass".

## 2. Evals (when the change has an AI surface)

- New plugin or changed prompt/tools/extension/settings/events/jobs: dataset
  `rust-rewrite/evals/<plugin>/dataset.json` exists/updated (10–20 labelled cases, negative/implicit/
  explicit, multi-turn, settings, checkable labels).
- Run `cd rust-rewrite && ./script/evals --plugin <id>`.
- **Stability:** rerun any failed case. Record exact pass/fail counts; state whether a failure is
  deterministic (fix it) or flaky (rerun and report honestly). Do not claim stable after a single
  lucky pass; if results are unstable, explain the failure mode and fix the eval/behaviour or mark
  it clearly.
- Non-AI read-only inspector plugins are exempt: no fake dataset; exact-fidelity integration tests
  verify read-only/no-mutation/exact prompt fidelity.

## 3. Independent live end-to-end check

Tests are not enough; exercise the real feature the way a user does.

- Start the service on a free worktree port: `cd rust-rewrite && ./script/server --port <port>`
  (never 8080 or the main checkout's data). Wait until it is actually ready; stop it when done.
- **UI:** use the browser (Chrome DevTools / `browser-debug` skill) against the live instance.
  Check the real flow: loading, success, empty/error where relevant, navigation/back, console
  errors, network failures, permissions. Check desktop and 375 px mobile: no horizontal scroll,
  menu button does not overlap content.
- **Telegram/channel behaviour:** exercise the real stand/bot path; for visible formatting/images,
  capture a screenshot of the stand when useful.
- **Backend-only / no UI:** live evidence is sufficient (curl/transcript/log of real requests,
  DB/state check, real job/event run). Do not fake a UI screenshot.
- Capture screenshots for UI changes under `rust-rewrite/docs/screenshots/<feature>/` with clear
  names. Commit and push them before putting raw links in the PR body. Keep them in the branch so
  GitHub can render them.

## 4. Review and design gates

- `/review` is done: blind reviewer findings triaged, all must-fix/serious items fixed; nitpicks
  declined.
- If UI changed, the screen matches `design/VISUALS.md` and `design/DESIGN_SYSTEM.md` and the
  design brief/checklist.
- Access level is enforced server-side; no hidden-control-only permissions.
- Documentation updated when behaviour/contract changed (plugin docs, evals doc, design doc).

## 5. Open the PR

Only when all applicable items above pass:

- Ensure branch is pushed and up to date; resolve merge conflicts before asking for review.
- Create the PR with `gh pr create`, body containing:
  - `Closes #<issue>` / `Related: #<issue>` when applicable;
  - **What changed** (short, concrete);
  - **Verification**: exact commands and results (tests, lint, build, targeted integration);
  - **Evals**: dataset/run counts and stability note, or explicit exemption reason;
  - **Screenshots / live evidence**: embedded images (`![...](https://raw.githubusercontent.com/...`)
    for UI, or concrete live-evidence summary for backend/Telegram.
- Check CI status (`gh pr checks`); fix failures. Do not merge unless the user explicitly asks to
  merge; otherwise report the PR as ready for review/merge.
