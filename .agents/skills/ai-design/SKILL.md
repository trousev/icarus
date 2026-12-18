---
name: ai-design
description: >
  Design an Icarus AI feature, plugin, prompt, tool, extension, model call or AI settings change
  before implementation: behaviour contract, token economy, eval dataset and test plan, with a
  mandatory blind review of what was written. Use for any AI-shaped behaviour, including changes to
  an existing plugin's prompt/tools/settings.
---

# AI design

Plan AI behaviour so it is unambiguous, cheap, testable and safe. AI behaviour is a plugin, not a
service special case.

## Read first

- `AGENTS.md` and `design/ARCHITECTURE.md` — plugin boundary, capabilities, access, model roles,
  prompt rules, eval rules.
- `rust-rewrite/docs/plugins.md` (decisions D1–D19), `rust-rewrite/docs/writing-plugins.md` and
  `rust-rewrite/docs/evals.md`.
- The existing plugin(s) and `rust-rewrite/evals/<id>/dataset.json` closest to the change.

## Steps

1. **Classify the AI surface.** Is this a new plugin or a change to an existing plugin? Which
   capabilities does it need (`Prompt(Soul|Context|Rules)`, `Tools`, `Model`, `Events`, `Jobs`,
   `Settings`, `Ui`, `PiExtension`...)? What belongs in deterministic Rust code instead of a model?
   Is it a non-AI read-only inspector (eval-exempt, exact-fidelity integration tests only)?
2. **Define the behaviour contract.**
   - What the assistant must do, must not do, and what happens when the model/tool/provider fails.
   - When the model should call a tool vs stay out of the way; negative cases matter as much as
     positive ones.
   - Inputs/outputs, tool schemas, settings and their scopes/defaults, access level and server-side
     enforcement, secrets via the vault.
3. **Design the prompt and token economy.**
   - Stable text in the host-assembled system prompt (cache-friendly prefix); volatile text
     (current time, attachments, fresh recall) in the per-turn block.
   - Write prompts plainly and unambiguously: short ordered rules, explicit tool-use triggers,
     exact expected output shape, no contradictions or duplicated instructions.
   - Use `Role::Cheap` for titles, background extraction, classification and other short jobs;
     keep `max_tokens` tight; avoid unnecessary per-turn calls and huge tool schemas; prefer
     events/jobs over blocking a turn; fall back deterministically when structured output fails.
   - Model role changes (main/cheap/embedding/transcription) and providers must be respected; a
     plugin never sees a provider URL/key.
4. **Plan evals before implementation.**
   - Dataset path `rust-rewrite/evals/<plugin>/dataset.json`, 10–20 labelled conversations
     (unless the plugin legitimately needs a broader surface, then stay readable, up to ~40).
   - Cover three bands: negative (plugin stays out of the way), implicit (useful without naming the
     capability), explicit (user demands it); include multi-turn, a non-default setting, and the
     edge cases that change behaviour.
   - Every `expect` is checkable: name the tool/argument, the required answer content, what must
     not appear, or the state change. Never write "answers well".
   - English in dataset/conversations/labels; no wall-clock timestamps in the file; one behaviour
     per case. For post-turn behaviour use `cases[].tools: false` and/or `world` as documented.
   - Define the stability protocol: run `rust-rewrite/script/evals --plugin <id>`; rerun any
     failure, report exact counts and whether a failure is deterministic or flaky. Do not hide a
     flaky failure behind one rerun.
5. **Plan tests and verification.** Integration/unit tests for wiring, permissions, read-only
   invariants, no-mutation, settings resolution, migrations; panel logic tests for UI helpers.
   State the commands and the live/end-to-end evidence required by `/check`.
6. **Blind review of the written plan/prompts/evals.** Before handing off, spawn a blind reviewer
   subagent (`subagent`, agent `reviewer`) with the plan, prompt text and dataset outline plus the
   relevant docs. Ask it to find ambiguity, contradictions, cases the model could game, missing
   negatives, token waste, access/security holes and untestable labels. Fix real findings, ignore
   style nitpicks.

## Output format

```
AI surface: plugin id / capabilities / eval-exempt?
Behaviour contract:
- must do / must not do / failure behaviour
Prompt and models:
- sections, per-turn text, tools, roles, token/cost notes, settings
Eval plan:
- dataset cases (ids and what each proves), judge criteria, stability procedure
Test and live verification plan
Risks / open questions
Review: findings addressed
```

Do not implement the AI behaviour until the plan and its evals are clear; then continue with
implementation, `/review` and `/check`.
