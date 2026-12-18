---
name: review
description: >
  Blind code review of an implementation before opening a PR. Spawns an isolated reviewer
  subagent, classifies findings into must-fix and nitpicks, fixes serious issues and ignores pure
  style nitpicks. Use after implementing a task and before /check.
---

# Review

Run a blind code review after implementation, before the PR gate. The reviewer sees the diff and
requirements, not the conversation or your justifications.

## Steps

1. **Prepare the review input.** Gather:
   - `git diff` of uncommitted/since-base changes (and `git status` for new files);
   - the corrected request/issue and any design doc/brief;
   - relevant constraints (`AGENTS.md`, `design/ARCHITECTURE.md`, `design/VISUALS.md`,
     `design/DESIGN_SYSTEM.md`, plugin/evals docs if touched).
2. **Spawn a blind reviewer subagent.** Use the `reviewer` subagent with its own context; it must
   not edit files. Give it the review scope explicitly:
   - correctness, data loss, concurrency/races, cancellation/error paths;
   - access control and server-side permission enforcement;
   - migrations, schema isolation, secrets/settings;
   - architecture/plugin boundaries and reuse;
   - tests that actually guard the fixed behaviour, missing edge cases;
   - UI against `VISUALS.md`/`DESIGN_SYSTEM.md` (states, 375 px, localization, access) when UI
     changed;
   - simplicity and unnecessary entities.
   Require findings as `Must-fix` / `Should` / `Nit` with `file:line`, the concrete risk and a
   suggested fix. Ask it to say "clean" if nothing serious exists.
3. **Triage honestly.**
   - Fix every `Must-fix` and every serious `Should` (real bug, security/permission hole, data
     loss, broken test coverage or architecture violation).
   - **Ignore nitpicks and pure style preferences** — a blind reviewer will always find something
     to complain about. Do not rewrite working code to satisfy taste nits.
   - If a finding is wrong, record why and do not change code for it.
4. **Re-review only the fixes.** If must-fix changes were substantial, send the updated diff to a
   fresh blind reviewer for a focused re-check. Maximum 2 review rounds total; do not loop on
   diminishing returns.
5. **Report** what was fixed, what was declined as nitpicks, and confirm the diff is ready for
   `/check`.

## Rules

- Reviewer never edits files; the main agent applies fixes.
- Do not paste your own reasoning or the whole conversation into the reviewer prompt — give it the
  diff, spec and docs so it stays blind.
- A serious finding is worth fixing even if tests/lint are green; a style nit is not worth blocking
  a PR.
- After fixing, run the relevant focused tests (full gate belongs to `/check`).
