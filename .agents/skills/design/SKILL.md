---
name: design
description: >
  Design an Icarus UI screen or UI change before implementation, using the repository design
  system and visual taste guide, not an external prototype. Use for a new panel screen, plugin page,
  dialog, chat element or any visual change.
---

# Design

You are the designer for this task. Work from the repository rules, not from an external HTML
mockup.

## Read first

- `design/VISUALS.md` — taste: what the owner loves, guaranteed nitpicks and checklist.
- `design/DESIGN_SYSTEM.md` — tokens, typography, layout, components, states and panel map.
- `design/ARCHITECTURE.md` and `AGENTS.md` — access levels, plugin/panel boundaries, language rules.
- Existing panel code/styles in `rust-rewrite/crates/panel/` and the nearest existing plugin page:
  reuse existing classes, tokens, controls, dialogs and layouts instead of inventing a new visual
  language.

## Steps

1. **Ground the screen.** State its user, route/page, access level, entry point and the problem it
   solves. Confirm from `/feasibility` what is in scope and what is explicitly not.
2. **Inventory existing patterns.** Find the closest existing screen/component in the panel
   (settings rows, searchable combobox, segmented control, list/table, history side panel, share
   dialog, chat/tool rows, memory/skills/context pages). List what will be reused and where.
3. **Write the design brief.** Keep it concise; include:
   - screen structure and hierarchy (780 px column, shared shell/navigation);
   - components and states: loading, empty, error, disabled, editing, confirmation;
   - copy: short English source strings (`tr`/`trp`/`trn`), Russian catalog entries when added;
   - responsive behavior at 375 px and touch/hover behavior;
   - access and server enforcement (hiding a control is not permission);
   - explicit non-goals and any deliberate deviation from a pattern.
4. **Prototype only if it removes uncertainty.** For a new complex screen or tricky interaction, a
   throwaway HTML mockup may be written to `rust-rewrite/target/design/<feature>.html` (ignored by
   git) and inspected in the browser. Do not commit mockups. The approved design brief and the
   implementation are the source of truth. For a substantial new plugin/screen, commit a feature
   design doc at `rust-rewrite/docs/design/<feature>.md`; for a small change keep the brief in the
   task/PR.
5. **Review the design.**
   - New plugin, new screen, cross-cutting redesign: after the brief, run a **blind review with two
     subagents** — one product/taste reviewer against `VISUALS.md`/`DESIGN_SYSTEM.md`, one
     technical/architecture reviewer against `ARCHITECTURE.md` and the panel/plugin code. Fix real
     findings; ignore pure nitpicks.
   - A small change on an existing screen following an existing pattern: no extra blind review; use
     the checklist here and verify visually in the browser after implementation.
6. **Hand off to implementation.** Include a final checklist for the implementer and for `/check`:
   expected states, 375 px behavior, RU strings, and what screenshots will be needed.

## Rules

- Fewer entities, more air, large 24 px rounding, one 780 px column, no nested cards, no divider
  lines, no explanatory subtitles, no native selects, no invented metrics.
- If a proposed design contradicts `VISUALS.md`/`DESIGN_SYSTEM.md`, change the design, not the
  rules.
- Every design must work at 375 px without horizontal page scroll and with the floating menu
  button not overlapping content.
- Keep all documentation/comments English; Russian only in locale JSON and product UI copy.
