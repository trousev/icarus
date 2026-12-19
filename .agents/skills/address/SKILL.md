---
name: address
description: >
  Take an Icarus issue URL or problem statement end to end to a ready-to-review PR: feasibility
  and scope narrowing, human approval when scope is nontrivial, design and AI design when needed,
  implementation, independent live verification, blind review and a PR with evidence. Use when the
  user gives an issue or problem and asks to address it.
---

# Address an issue or problem end to end

Always work from `AGENTS.md`, `design/ARCHITECTURE.md`, `design/VISUALS.md` and
`design/DESIGN_SYSTEM.md`. Keep scope honest: understand the problem, narrow it, ask the human
when a real product/scope decision is needed, implement, verify live, review and open a PR.

## Pipeline

### 1. Feasibility and scope

Load and follow `.agents/skills/feasibility/SKILL.md` with the issue URL or problem text.

- Read the issue/comments, inspect existing code, docs, routes, plugins, design and evals.
- Produce the feasibility report: `already done` / `reject` / `narrow` / `reframe` /
  `accept as-is`, with the corrected request, explicit non-goals, access level, required
  design/AI work and risks.
- If `already done` or `reject`: report the evidence and stop (propose closing the issue or
  closing with a reason; do not start code work).
- Decide whether the scope needs human approval before continuing. **Ask the human for approval
  when the scope is nontrivial**:
  - a new user-facing feature, plugin, screen or channel;
  - access/permission/auth/impersonation changes or migrations/data-model changes;
  - new AI behaviour (prompt/tools/model/evals) with product trade-offs;
  - cross-cutting or multi-PR work, architectural change, or several plausible directions;
  - incomplete requirements or an unclear access level.
  Present a concise human-readable summary: problem, proposed scope and non-goals, approach,
  key decisions/risks, your recommendation, and the specific question. Wait for the answer
  before implementing.
- If the task is a clearly scoped small fix (doc/one-line/mechanical bugfix with an obvious
  expected behaviour), continue without an approval interruption.

### 2. Design when UI is involved

If the change touches any screen, dialog, control, chat element or visual state, load and follow
`.agents/skills/design/SKILL.md`:

- read `VISUALS.md`, `DESIGN_SYSTEM.md` and existing panel components;
- produce a short design brief (layout, reused components, states, RU/EN copy, access, 375 px);
- for a new plugin/screen or cross-cutting redesign, run the conditional blind design review
  (product/taste + technical/architecture); for a small pattern-following change, use the
  checklist and verify in the browser after implementation;
- if the design introduces a real product/UX choice not covered by the approved scope, ask the
  human with the brief and a recommendation before coding.

### 3. AI design when AI behaviour is involved

If the change adds or alters any AI surface (prompt, tool, extension, model call, event/job,
settings, or an existing plugin's behaviour), load and follow
`.agents/skills/ai-design/SKILL.md`:

- define the behaviour contract, model roles, token/cost approach and failure behaviour;
- plan the eval dataset (10–20 labelled cases, negative/implicit/explicit, multi-turn, settings,
  checkable labels) and tests; record the eval-exemption reason for non-AI read-only inspectors;
- run the mandatory blind review of the written plan/prompts/evals and address real findings.

### 4. Implement

Implement the corrected scope end to end in the worktree.

- Follow the architecture and design briefs; reuse existing plugins, capabilities, settings,
  components, tokens and patterns instead of adding parallel entities.
- Enforce access on the server; keep migrations, plugin schemas, docs and localization in sync.
- Add/adjust unit and integration tests and evals alongside the behaviour, not as an afterthought.
- Run focused checks while iterating; build the release panel when the panel changed; keep the
  diff free of unrelated changes.
- Never run several cargo/build/test commands in parallel in one worktree (including parallel
  tool calls or a background cargo/trunk command). They serialize on the cargo file lock and
  waste minutes; start one command only after the previous one has finished.

### 5. Review when needed

For substantive code changes, load and follow `.agents/skills/review/SKILL.md`: spawn a blind
reviewer subagent with the diff and requirements, fix all `Must-fix` and serious `Should`
findings, ignore pure nitpicks, and re-check only the fixes (max 2 rounds). Trivial docs or
one-line mechanical changes may skip the blind review and use self-review.

### 6. Verify live, open the PR (mandatory finish)

**The task is not finished until the PR exists.** Never stop after implementing, testing or
reporting locally: the human reviews work through the PR. The only valid outcomes without a PR
are `already done` / `reject` (stage 1) or awaiting the human's scope approval (stage 1). In
every other case, create the PR even if some checks are still failing or the result is partial:
open it as a draft with an explicit "what is still failing / open" section rather than ending
without a PR.

Before opening the PR, load and follow `.agents/skills/check/SKILL.md`:

- `cd rust-rewrite && ./script/lint` and `./script/test` (plus targeted tests/builds);
- evals for AI surfaces with stable/reported results, or the explicit non-AI exemption;
- independent live end-to-end verification on a free worktree port with browser checks and
  screenshots for UI (or concrete live evidence for backend/Telegram; screenshots of the
  Telegram stand when visual formatting/images matter);
- **Screenshots are required for every UI change and must appear in the PR.** Capture them
  from the live instance (desktop and 375 px where layout matters), save under
  `rust-rewrite/docs/screenshots/<feature>/`, commit and push them with the branch, then embed
  them in the PR body as rendered Markdown images using
  `https://raw.githubusercontent.com/<owner>/<repo>/<branch>/rust-rewrite/docs/screenshots/...`
  (or `gh pr create` with the images already on the pushed branch). A PR body that only links
  the branch or describes screenshots is not enough — the images must render in the PR.
- commit and push all changes; create the PR with `gh pr create`, body containing
  `Closes/Related` issue link, what changed, exact verification commands/results, evals and the
  embedded screenshots/live evidence.
- Check CI (`gh pr checks`). Do not merge unless the user explicitly asks; report the PR URL,
  what was verified and anything still open. Always include the PR URL in the final message.

## Escalation and communication style

- The problem -> narrowed scope -> approval -> implementation -> live verification -> review ->
  PR is the default path; skip only the stages that genuinely do not apply.
- Whenever you escalate to the human, give a human-readable summary: high-level context,
  high-level problem/decision, options with a recommendation, and what you need from them.
- Do not guess on product scope, access levels or visual taste when the human's decision is
  required; do not interrupt for things the rules already decide.
- Report progress at stage boundaries and keep replies in the user's language while project
  docs/skills/code stay English.
- Never end a task with "implemented locally" when a PR could be opened: push, open the PR
  (draft if checks are red), attach the screenshots, and report the PR URL. The human checks
  the work by the PR.
