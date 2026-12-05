---
title: "feat(tui): workspaces below the usage line, under a labelled rule"
type: feat
status: active
date: 2026-12-05
---

# feat(tui): workspaces below the usage line, under a labelled rule

## Summary

In the TUI task details (a running task and an archived one in History), the
header shows the workspace rows first, then the status line, then the usage
(costs). Move the workspace rows below the usage, put a thin grey rule with a
label above them, and change each row from `name: repo …` to `[name] repo …`.

## Problem Frame

The status and the costs are what the operator looks at first; the workspace
rows push them down. The workspace rows also need a visual group of their own.

Target layout (directional, not a specification):

```text
● running · step 3 · implement · code-review v3 · 14m
total $68.30 · ✨ $34.15 ↑304 ↓72k · ⚡ $34.15 ↑304 ↓72k
 ── workspaces ──────────────────────────────────────────────
[code] orders-api  · ⎇ feat/nar-12-orders → main · +120 −34 · #42 ↗
[docs] orders-docs · ⎇ main
├──────────────────────────────────────────────────────────────┤
│  Conversation   Progress   Events   …                         │
```

## Requirements

- R1. The workspace rows come after the status line and the usage lines (in
  both views: a running task and a finished/archived task, `wrap_usage` or not).
- R2. A rule line separates them from the line above: grey (`Role::Done`),
  one blank cell at its left and at its right end, with the label inside it.
- R3. The label is `workspace` when the task has exactly one workspace (a
  monorepo) and `workspaces` when it has two or more. A task without
  workspaces shows no rule and no rows.
- R4. Each row starts with `[name]` instead of `name:`; the columns stay
  aligned between the rows (the name column is padded as today).
- R5. Pull request link spots (OSC 8 hyperlinks) still point at the right row
  and column after the move.

## Scope Boundaries

- Only the TUI detail header. The CLI text (`src/cli/task_text.rs`,
  `Workspace  …`) and the web UI do not change.
- No change to the column-fitting rules of `workspace_rows` (what is cut first
  on a narrow terminal).

---

## Key Technical Decisions

- **"Monorepo" means one workspace.** The model has no monorepo flag; a
  workflow with one workspace in `globals.workspaces` is the monorepo case.
  The label follows `task.workspaces.len()`.
- **Rule shape:** ` ── <label> ─…─ ` filling the header's inner width: a space,
  two `─`, a space, the label, a space, `─` up to `width - 1`, a space. All
  in `Role::Done`, also when the task is stale. If the width is too small for
  the label, cut it with the existing `fit_cells`.
- **The rule is one header line**, built in `header()` in
  `src/tui/task_app/detail.rs`, so the header height computation
  (`base_lines`) and clipping keep working without other changes. Link spot
  rows already come from `lines.len()` at push time, so moving the loop keeps
  R5.
- **Name format lives in `workspace_rows::Entry::of`:** `format!("[{}]", …)`
  in place of `format!("{}:", …)`. Width math uses `cells()` of the name, so
  the brackets need no other change.
- A side benefit: with many workspaces in a low frame, the status line and
  costs stay visible and the workspace rows are the ones clipped.

---

## Implementation Units

### U1. Bracketed workspace names

**Goal:** Rows read `[code] orders-api …`.

**Requirements:** R4

**Dependencies:** none

**Files:**
- Modify: `src/tui/task_app/workspace_rows.rs` (name format, module doc example)

**Approach:** Change the name text in `Entry::of`. Update the module doc
examples. `Part::Name` keeps its colour.

**Test scenarios:** covered by U2's render test (row text contains
`[code] orders-api` and `[docs] orders-docs`, names aligned).

**Verification:** existing workspace-row tests pass after their expected text
changes from `code:` to `[code]`.

### U2. Move the rows below the usage under a labelled rule

**Goal:** New header order: (title when cut) → status → usage → rule →
workspace rows.

**Requirements:** R1, R2, R3, R5

**Dependencies:** U1

**Files:**
- Modify: `src/tui/task_app/detail.rs` (`header()`, a small rule-line helper,
  module doc diagram)
- Modify: `tests/integration/tui_render.rs` (row constants such as
  `WORKSPACE_ROW`/`STATE_ROW`, `code:` lookups, the title-cut order test)

**Approach:** In `header()`, push the status and usage lines first; then, when
`task.workspaces` is not empty, push the rule line and the workspace rows,
recording link spots with the row index at push time.

**Test scenarios:**
- Happy path, two workspaces: the status row comes before the usage, then a
  row with `── workspaces ──` (not `workspace ──`), then `[code] orders-api`,
  then `[docs] orders-docs`; the rule row starts and ends with a blank cell
  inside the frame and its cells use the `Role::Done` colour.
- One workspace: the rule says `workspace` (singular).
- No workspaces: no rule row; the status line follows the frame top as before.
- A title the edge cuts: order is title → status → rule → `[code]` → `[docs]`
  (update the existing test).
- Hyperlinks on: the PR link spot is on the `[code]` row (existing link test
  keeps passing after the move).

**Verification:** `cargo test --workspace` passes; the archived (History)
view shows the same order, since it uses the same `header()`.

---

## Risks & Dependencies

- Many integration tests find rows by `code:` text or fixed row indices; they
  must be updated in the same change. Low risk, mechanical.
