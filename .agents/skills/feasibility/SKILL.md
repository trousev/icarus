---
name: feasibility
description: >
  Evaluate a feature request, issue or proposed design before any code or design work. Check what
  already exists, whether it fits Icarus architecture and visual/UX rules, and return a corrected
  request, a narrowed scope or a rejection. Use when the user asks "should we do this?", links an
  issue, proposes a feature or asks what is missing before starting work.
---

# Feasibility

Do not agree to a request on autopilot. Every request gets an honest evaluation against the
project's architecture, existing code, product sense and completeness. The output is either a
corrected request to work on, or a refusal with reasons.

## Read first

- `AGENTS.md` — access levels, plugins/evals, build and language rules.
- `design/ARCHITECTURE.md` — architecture rules and feasibility heuristics.
- `design/DESIGN_SYSTEM.md` and `design/VISUALS.md` — when the request has any UI/UX part.
- The linked issue(s), comments and any proposed design in the task.
- Existing code, docs, routes, plugins, settings and evals relevant to the request.

## Steps

1. **Restate the request** in one or two sentences: the actual user problem, not the proposed
   implementation.
2. **Audit what already exists.** Search code, panel screens, plugin manifests, API routes,
   docs, migrations and evals. Answer explicitly: already implemented? partially implemented?
   implemented differently? The rest of the request may disappear.
3. **Check architecture fit.**
   - Is this AI behaviour (plugin) or engine plumbing? Should it be a capability of an existing
     plugin instead of a new plugin or a host special case?
   - Does it need a new table/schema, setting, secret, migration, job or event? Reuse existing
     mechanisms first; prefer a scoped plugin setting over a new config file.
   - Is the access level defined for every new endpoint/screen? Apply the least-privilege level
     that fits; ask only if it is a genuine product trade-off.
   - Does the design follow `DESIGN_SYSTEM.md` and `VISUALS.md`? Our rules override a proposed
     design that contradicts them.
4. **Check scope and completeness.** Identify the useful core and explicit non-goals. Prefer a
   narrower slice that can ship end-to-end over a broad half-feature. If the request is a
   completely wrong direction, say so and reject it with reasons.
5. **Check consequences.** What tests/evals are required? Does it need a design brief? Does it
   touch existing behavior, migrations, permissions, Telegram/OpenAI entry, prompt cache or build
   constraints? List concrete risks and unknowns.
6. **Decide** one of: `already done`, `reject`, `narrow`, `reframe`, `accept as-is`. If information
   is genuinely missing and matters to the product, ask the user one concise question; otherwise
   decide from the rules above and proceed.

## Output format

Return a short, structured feasibility report:

```
Verdict: already done | reject | narrow | reframe | accept as-is

Why:
- existing implementation / evidence (paths, issues, screens)
- architecture or design conflict, if any

Corrected request (when not rejected):
- what to build, in scope
- explicit non-goals
- access level, affected plugins/modules
- design brief needed? evals needed? tests required
- key risks / assumptions

Next: <design | ai-design | implementation | close issue>
```

If the verdict is `reject` or `already done`, do not start implementation. If the user asked for an
end-to-end run, continue with the corrected request through `/design` (when UI is involved),
`/ai-design` (when AI behaviour is involved), implementation, `/review` and `/check`.
