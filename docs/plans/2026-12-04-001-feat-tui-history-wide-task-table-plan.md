---
title: "feat: TUI History wide task table"
type: feat
status: active
date: 2026-12-04
origin: docs/brainstorms/2026-12-04-tui-history-wide-task-table-requirements.md
---

# feat: TUI History wide task table

## Summary

The server adds two values to each archived task in the list response: the cost totals and the end time of the run. It calculates them from the run snapshot that the list already loads, so the list does no extra reads. The function that adds up the cost moves into `narsor-protocol`. The TUI header and the server then use the same function, so their numbers cannot differ. The TUI History gets its own wider split and a one-line row with columns. On narrow terminals, the columns drop by priority, the same way they do on the step axis. On the right panel, the *Przebieg* tab of an archived task shows only the step list. The pane that showed "rozmowa usunięta przy archiwizacji" is removed.

---

## Problem Frame

Today the History list shows two lines per task: an icon with the title, then the word "archiwum". To see the dates, the workflow or the cost, the owner must select each task. The cost comes from a timeline read for each task. See the origin document for the full problem description.

---

## Requirements

- R1. The left panel is wider and shows one task per row.
- R2. Columns, in this order: ticket, name, workflow, start date, end date, cost.
- R3. The rows do not show the "archiwum" status.
- R4. A task without a ticket has an empty ticket cell.
- R5. Start date = task creation time.
- R6. End date = the time the workflow reached its terminal state. If that is not known, the archive time.
- R7. The cost cell shows the same values as the cost line in the header of the task details.
- R8. If no cost data is known, the cost cell shows "—".
- R9. The newest task is at the top.
- R10. When the table does not fit, the columns drop in this order: the cost split, then the token counts, then the start date, then the workflow.
- R11. Ticket, name and end date are always shown.
- R12. The header of the right panel shows the full cost split at every width.
- R13. The right panel shows the header and the tabs *Przebieg* and *Info*.
- R14. The right panel does not show anything that needs the deleted task storage.
- R15. The list response gives the cost totals and the end time. The TUI does not read a timeline for each task to fill the table.

**Origin acceptance examples:** AE1 (covers R5, R6, R7), AE2 (covers R6, R8), AE3 (covers R10, R11, R12)

---

## Scope Boundaries

- The list of active tasks does not change. The new summary fields are filled only for archived tasks.
- The Web UI and `narsor-cli` do not change. The new fields are optional, so they still deserialize the response. `narsor-cli` keeps its paths through a re-export.
- The table has no sorting, filtering or search.
- The archive record gets no new stored data. The server calculates the totals and the end time from the existing snapshot each time it builds the list.

### Deferred to Follow-Up Work

- Show the new fields in the Web UI History (`crates/narsor-web/ui/js/ui/settings.js`). This is a separate change if it is wanted.
- Write a `docs/solutions/` entry about the archive run snapshot with `/ce-compound` after this lands. No solution doc covers it yet.

---

## Context & Research

### Relevant Code and Patterns

- History view: `src/tui/task_app/history.rs`
  - `row_of`, `render_list`, `render_details`, `start_history_read`, `when` (sort key).
  - The module doc describes the current layout and must be updated.
- Row text: `src/tui/task_app/list.rs`
  - `history_row_text` (two lines today), `RowText`, `title_of`.
- Layout: `src/tui/task_app/layout.rs`
  - `areas_for` uses `LIST_WIDTH = 28` when the terminal is at least `SPLIT_MIN_WIDTH = 100` columns wide. Below that width, the list and the details switch full screen (`Screen::Full`).
- Column table to copy: `AxisLayout` / `Column` / `table()` in `src/tui/task_app/tabs/progress.rs`.
  - It shrinks the label down to `MIN_LABEL` and then sets low-priority columns to width 0.
  - It joins columns with `COLUMN_GAP` and trims empty cells at the end of the row.
- Closed-run conversation pane: `src/tui/task_app/tabs/progress.rs`
  - `CONVERSATION_DELETED`, and the `closed_run` branch that splits the axis and the conversation.
- Cost: `src/client/task_usage_text.rs`
  - `TaskUsage` and `sum(&Timeline)` move to protocol.
  - `line(usage, with_subagents)` is the header line. `money`/`scaled` are private helpers.
  - The header uses it in `src/tui/task_app/detail.rs` `usage_text()`.
- Wire DTO: `crates/narsor-protocol/src/controller/task/summary.rs` `TaskSummary`.
  - Each newer field is `Option` with `#[serde(default, skip_serializing_if = "Option::is_none")]`.
  - Its doc comment says what a server from before the field sends.
- Server list: `crates/narsor-engine/src/controller_protocol/service/tasks/lookup.rs` (`list_tasks_where`) builds each summary with `summarize_with` in `.../tasks/summary.rs`.
  - Archived records are already in memory there.
  - `frozen_timeline` / `served_timeline` in `.../tasks/history.rs` return the snapshot timeline. If `archived_run` is missing, they fall back to the timeline of the runner's last report.
- Mouse: `src/tui/task_app/mouse.rs` maps clicks through `History::index_at` / `DrawnItems::item_at`, which follow the drawn item heights. One-line rows need no mouse change, but keep the click test.

### Institutional Learnings

- `docs/solutions/design-patterns/tui-step-axis-decoration-variant-and-one-priority-column-table-2026-11-12.md`
  - Use one layout path for the row. Empty columns get width 0.
  - The column priority is written in code. Trim the end of the row.
  - Keep the History `Bracketed` selection fill.
  - Test with a loop over widths.
- `docs/solutions/design-patterns/tui-axis-gap-constants-per-path-and-width-breakpoint-for-share-2026-11-12.md`
  - Use named breakpoint constants, and make the tests read the same constants.
- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`
  - `TaskSummary` is a response type, so new `Option` fields with a default are safe.
  - A test always runs one build against itself, so add a raw-JSON test without the new fields.
- `docs/solutions/design-patterns/show-only-what-harness-reports-count-without-tokens-record-fixture-2026-11-13.md`
  - Missing data is not zero.
  - Do not calculate substitute numbers. Show "—", not `$0.00`.
- `docs/solutions/design-patterns/tui-list-row-title-one-builder-for-screen-and-rows-2026-10-31.md`
  - Use one row builder for drawing and for `rows()`.
  - Do not change `title_of`. Add a narrow one-line helper.
- `docs/solutions/conventions/single-integration-test-crate-and-lean-target-2026-11-01.md`
  - Declare a new integration test module in `tests/integration/main.rs`.

---

## Key Technical Decisions

- **`TaskUsage` and `sum` move to `narsor-protocol`.** The server calculates the list totals. The TUI header calculates its totals from the timeline. If both use one function, the row and the header cannot disagree (R7). The formatting stays in the client. `src/client/task_usage_text.rs` re-exports the moved items, so `narsor-cli` and the TUI do not change their imports.
- **`TaskUsage` becomes a wire type.** It gets `Serialize`/`Deserialize`, and every field has `#[serde(default)]`. It goes on the summary as is. The server does not send a new, flatter "totals" shape, so the TUI formats exactly what the header formats.
- **New summary field: `archived_run: Option<ArchivedRunTotals>`.** It holds `usage: Option<TaskUsage>` and `ended_at: Option<DateTime<Utc>>`, and it is set only for archived tasks.
  - `None` on the whole field means the server is older than the field.
  - `Some` with `usage: None` means the server has no cost data for the task.
  - The TUI shows "—" in both cases. The field names may change during implementation.
- **End time = the latest `ended_at` of the positions in the served timeline** (decision confirmed with the owner). The snapshot has no field for "the workflow reached its terminal state". The runner's `observed_at` can be later than the real end, because the runner can report again while the task is archiving. The server sends only what it knows. The TUI falls back to `archive.completed_at`, then `archive.requested_at` (R6, AE2). The fallback is in the TUI, so it also works with an older server.
- **The totals come from the same served timeline as the header** (decision confirmed with the owner). Some legacy tasks have no `archived_run` but still have the timeline of the runner's last report. Their row shows the same cost as their header, not "—". AE2 still applies to tasks that have no timeline at all.
- **The History gets its own split.** At `SPLIT_MIN_WIDTH` and above, the History list takes most of the body (a named share or ratio constant). The details keep a named minimum width, about 44–50 columns. Below `SPLIT_MIN_WIDTH`, the History switches full screen as today, and the list then has the full width. The Tasks view keeps `LIST_WIDTH`.
- **The cost cell has three forms, from widest to narrowest.**
  1. The full header line (`line(usage, true)`).
  2. The combined total in money and tokens, without the split.
  3. The combined money only.
  - These forms follow R10: first the split goes, then the token counts.
  - After the cost form is reduced, the start date drops, then the workflow.
  - If the money is unknown at a level that shows only money, the cell shows "—".
- **Date format: local time, `YYYY-MM-DD HH:MM`.** The year is included because archives span years. The format uses local time, like the *Przebieg* clock. The start and end columns use the same format.
- **The *Przebieg* tab shows only the step list for an archived task** (decision confirmed with the owner). In closed-run mode, the axis uses the full width. The conversation pane and `CONVERSATION_DELETED` are removed (R14).

---

## Open Questions

### Resolved During Planning

- Shape of the API change and how older servers are handled: one optional nested field on `TaskSummary`. An older server leads to "—" and the archive time.
- Which field holds the terminal-state time: no field holds it. The plan uses the latest position `ended_at`.
- Do the snapshot and the record hold the cost totals: they hold per-position usage and `conductor_usage`. The totals are calculated from them with the shared `sum`.

### Deferred to Implementation

- The exact History list share and the details minimum width. Tune them by drawing at 100, 140 and 200 columns.
- The exact field and helper names (`ArchivedRunTotals`, `row_title_of`, the cost-cell formatter).
- If the axis-table helpers in `progress.rs` can be reused directly, or if the History needs its own small copy. Prefer to extract a shared helper only if it stays simple.

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for review, not implementation specification. The implementing agent should treat it as context, not code to reproduce.*

Column drop order, tried from the widest layout until the row fits:

| Step | ticket | name | workflow | start | end | cost |
|---|---|---|---|---|---|---|
| 0 (full) | ✓ | ✓ | ✓ | ✓ | ✓ | full line with split |
| 1 | ✓ | shrink to min | ✓ | ✓ | ✓ | full line with split |
| 2 | ✓ | min | ✓ | ✓ | ✓ | total money + tokens |
| 3 | ✓ | min | ✓ | ✓ | ✓ | total money |
| 4 | ✓ | min | ✓ | — | ✓ | total money |
| 5 | ✓ | min | — | — | ✓ | total money |
| last resort | ✓ | cut with `…` | — | — | ✓ | total money |

Data flow: the archive record holds `archived_run.timeline`. The server applies `frozen_timeline`, then `narsor_protocol::sum` and the max `ended_at`, and puts the result in `TaskSummary.archived_run`. The TUI turns this into one table row. The header still reads the timeline when a task is selected, because *Przebieg* needs the timeline anyway. It uses the same `sum`.

---

## Implementation Units

### U1. Shared usage sum and summary field in the protocol

**Goal:** Move `TaskUsage` and `sum` into `narsor-protocol`, make them wire types, and add the optional archived-run totals to `TaskSummary`.

**Requirements:** R7, R15

**Dependencies:** None

**Files:**
- Create: `crates/narsor-protocol/src/api/usage.rs` (or put the code next to `timeline.rs`)
- Modify: `crates/narsor-protocol/src/api.rs`, `crates/narsor-protocol/src/controller/task/summary.rs`, `src/client/task_usage_text.rs`
- Modify: the places that construct `TaskSummary` in full: `crates/narsor-engine/src/controller_protocol/service/tasks/summary.rs` and the test fixtures in `tests/integration/task_app_support/mod.rs`. Set the new field to `None` for now.
- Test: unit tests in the new protocol module and in `summary.rs`

**Approach:**
- Move `TaskUsage`, its methods, `sum`, `subagent_count_of` and the private helpers they need.
- `task_usage_text.rs` re-exports them and keeps `line`, `step_cells` and the formatting.
- Move the existing `sum` tests with the code. Keep the string-format tests in the client.
- The new field follows the `TaskSummary` pattern: an `Option`, `#[serde(default, skip_serializing_if = "Option::is_none")]`, and a doc comment that says what an older server sends.

**Patterns to follow:**
- The newer `Option` fields on `TaskSummary` (`actions`, `panel`, `environment_drift`).
- The test `a_position_usage_without_conductor_fields_reads_back`.

**Test scenarios:**
- Edge case: a `TaskSummary` JSON without the new field deserializes, and the field is `None` (older server).
- Edge case: a `TaskUsage` JSON with only `cost_usd` deserializes, and the other parts are `None`, not zero.
- Happy path: after the move, the `sum` tests still pass. This covers agent plus conductor, and a timeline where no position has usage, which gives `None`.

**Verification:** The workspace builds. The `narsor-cli` and TUI cost output does not change, and the existing `task_usage_text` string tests pass without edits.

---

### U2. Server fills archived-run totals in the task list

**Goal:** For each archived task, `list_tasks_where` sets the usage totals and the end time from the served timeline. It does no extra I/O.

**Requirements:** R5, R6, R7, R8, R15; AE1, AE2

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-engine/src/controller_protocol/service/tasks/summary.rs`, `crates/narsor-engine/src/controller_protocol/service/tasks/history.rs` (add a small helper if needed)
- Test: `tests/integration/task_archive.rs`

**Approach:**
- Only for records with an archive tombstone:
  - take `frozen_timeline`/`served_timeline` from the record that is already loaded;
  - `usage = sum(timeline)`;
  - `ended_at = max(positions[].ended_at)`.
- Active tasks keep `None`.
- Do not use `state_since`, because archiving overwrites it.

**Patterns to follow:**
- `served_timeline` usage in `history.rs`.
- The I/O measurement with `read_stats::IoStats` in `reads_with()` in `task_archive.rs`.

**Test scenarios:**
- Covers AE1. Happy path: an archived task has a snapshot whose positions end at different times and carry agent and conductor usage. The list summary has `usage` equal to `sum` of that timeline, and `ended_at` equal to the latest position end. The archive time is later and is not used.
- Covers AE2. Edge case: an archived record has neither `archived_run` nor a runner timeline. The summary has `archived_run` with `usage: None` and `ended_at: None`.
- Integration: listing N archived tasks does the same reads before and after this change. Assert with `IoStats` that no timeline or other per-task file is read beyond the record.
- Edge case: the active task list leaves the field `None`.

**Verification:** The `task_archive` tests pass, and the I/O assertion shows no new reads.

---

### U3. History layout: a wider list split

**Goal:** At split widths, the History list is wide and the details keep a usable minimum. The Tasks view does not change.

**Requirements:** R1, R12, R13

**Dependencies:** None (can run in parallel with U1–U2)

**Files:**
- Modify: `src/tui/task_app/layout.rs`, `src/tui/task_app/history.rs`
- Test: `tests/integration/tui_render.rs`

**Approach:**
- Add History-specific named constants: the list share and the details minimum width.
- `areas_for` (or a History variant of it) uses them when the view is History.
- Below `SPLIT_MIN_WIDTH`, the full-screen switch stays as it is.

**Patterns to follow:**
- The named breakpoint constants in `layout.rs`. Tests read the same constants (see the learning about the gap constants).

**Test scenarios:**
- Happy path: at 160 columns, the History list area is wider than `LIST_WIDTH`, and the details area is at least the History details minimum. The Tasks view at the same width still uses `LIST_WIDTH`.
- Edge case: at `SPLIT_MIN_WIDTH - 1`, the History still switches between the list and the details. Extend the existing test `the_history_in_a_narrow_terminal_switches_between_the_list_and_the_details`.

**Verification:** The existing History layout tests pass, with only the expected width changes.

---

### U4. One-line History table with priority column drop

**Goal:** Replace the two-line row with the column table, the cost-cell forms and the dates. Mouse hit-testing follows the one-line rows.

**Requirements:** R1–R11; AE1, AE2, AE3

**Dependencies:** U1, U3 (U2 for a meaningful end-to-end test, but the TUI can be built on fixtures)

**Files:**
- Modify: `src/tui/task_app/history.rs` (`row_of`, `render_list`, module doc), `src/tui/task_app/list.rs` (remove or replace `history_row_text`, and add a one-line title helper), `src/client/task_usage_text.rs` (the cost-cell forms)
- Modify: `tests/integration/task_app_support/mod.rs` (`archived(...)` fixture: let a test set usage and `ended_at`)
- Test: `tests/integration/tui_render.rs`, `tests/integration/tui_mouse.rs`, `tests/integration/tui_state.rs` (only where row text is asserted), the unit tests in `src/client/task_usage_text.rs`

**Approach:**
- Use one row builder for drawing and for `rows()`.
- The row builder does the following:
  - Columns: ticket (empty if none), name (one-line title), workflow id, start (`created_at`), end (`archived_run.ended_at`, else `archive.completed_at`, else `archive.requested_at`), cost.
  - It drops columns in the order shown in the table in High-Level Technical Design.
- The layout works on the whole visible list, not on each row. Every row uses the same columns, and each column width is the widest cell in that column, as in `AxisLayout`.
- The cost-cell formatter is in `task_usage_text.rs` next to `line`. It reuses `money`/`scaled`, and it gives the three forms. The combined money is `combined_cost_usd()`. The combined tokens are `total` plus `conductor_total`.
- `Bracketed` selection decoration stays. The "archiwum" label goes.
- The sort stays as it is: `when()`, newest first.
- Mouse: no code change. `DrawnItems` follows the drawn row heights.

**Patterns to follow:**
- `AxisLayout` / `Column` / `table()` in `src/tui/task_app/tabs/progress.rs`.
- The width-loop tests for the step axis in `tests/integration/tui_render.rs`.

**Test scenarios:**
- Covers AE1. Happy path: at a wide terminal, a task created on 10 Nov, with its last step ending on 12 Nov and archived on 20 Nov, shows a row with the ticket, the title, the workflow, `…-11-10 …`, `…-11-12 …` and the same cost text as the header line. The row is one line and has no "archiwum".
- Covers AE2. Edge case: a task has no usage, and `ended_at` is `None`. The row shows "—" in the cost cell and the archive time as the end date.
- Edge case: a summary from an older server has no `archived_run` field. The row shows "—" and the archive time.
- Edge case: a task without a ticket has an empty ticket cell. The name column stays aligned with the other rows.
- Covers AE3. Happy path: loop over the list widths from wide to narrow. The cost split disappears first, then the token counts, then the start date, then the workflow. Ticket, name and end date are present at every width. No row has trailing spaces.
- Happy path: the cost-cell formatter unit test gives the three forms for one usage with agent and conductor parts. The narrowest form shows "—" when the money is unknown but tokens are known.
- Integration: a mouse click on the third History row selects the third task.
- Happy path: the rows are newest first. Adapt the existing `history_rows()` assertions.

**Verification:** `the_history_is_a_list_beside_read_only_details` and the related tests assert the new one-line rows. The `NO_COLOR` and selection-fill tests still pass.

---

### U5. Right panel: closed-run *Przebieg* without the conversation pane

**Goal:** For an archived task, the *Przebieg* tab shows only the step list at full width. Nothing in the right panel needs the deleted storage.

**Requirements:** R12, R13, R14; AE3

**Dependencies:** U4 (for the AE3 list-row assertion)

**Files:**
- Modify: `src/tui/task_app/tabs/progress.rs` (the closed-run layout branch, and remove `CONVERSATION_DELETED` if nothing else uses it), `src/tui/task_app/history.rs` (module doc)
- Test: `tests/integration/tui_render.rs`, `tests/integration/tui_state.rs`

**Approach:**
- When `closed_run` is set, the Progress tab gives the whole tab area to the axis.
- Check the *Info* tab and the History key bindings (`Context::HistoryAxis` in `src/tui/keymap.rs`) for any other way into storage-backed views, for example conversation, transcript or workspace files. Remove the ones you find, and make the help/keymap tests show this.
- The header keeps the full cost line (`usage_text()`) at every width. Do not change it.

**Test scenarios:**
- Happy path: an archived task with steps, at a split width. The *Przebieg* tab shows the step rows across the details width, and the screen does not contain "rozmowa usunięta przy archiwizacji".
- Covers AE3. Integration: at a narrow terminal, the details screen of the History shows the full cost split in the header, while the list row (U4) shows only the money.
- Edge case: the existing test `the_history_tab_strip_has_only_przebieg_and_info` still passes. No key in the History details opens a conversation (keymap help lists no such action).

**Verification:** The History render and state tests pass. A search finds no closed-run path that still draws the conversation pane.

---

### U6. User documentation

**Goal:** `docs/user/tui.md` describes the History table, its columns, the meaning of the end date, and the narrow-terminal behaviour.

**Requirements:** R1–R14 (description only)

**Dependencies:** U4, U5

**Files:**
- Modify: `docs/user/tui.md`

**Test expectation:** none. This unit changes documentation only.

**Verification:** The History section matches the screen. It does not mention "archiwum" rows or the conversation pane for archived tasks.

---

## System-Wide Impact

- **Interaction graph:** The `TaskSummary` wire type changes, and the list builder in the engine changes. The TUI History reads the new field. The Web UI and `narsor-cli` deserialize `TaskSummary` and ignore the new optional field.
- **API surface parity:** The change is additive and optional. If the Web UI reads `TaskSummary` in JS, run the Node UI tests (`node --test crates/narsor-web/ui-tests/*.mjs`) once.
- **Version skew:**
  - A new TUI with an old server shows "—" and the archive time.
  - An old TUI with a new server ignores the field.
  - No update-order note is needed.
- **Unchanged invariants:**
  - The format of the header cost line.
  - The Tasks view layout.
  - The archive record on disk.
  - The archive index.
  - The active task list.

---

## Risks & Dependencies

| Risk | Mitigation |
|---|---|
| The latest step `ended_at` misses the real terminal moment, for example when a final decision or transition has no position. | The owner accepted this. The fallback is the archive time. The doc comment on the field says what it means. |
| The full cost line is long (60–80 cells), so the cost column takes most of the width at middle sizes. | The priority drop and the named History split constants. Tune them with draws at 100, 140 and 200 columns. |
| `sum` behaves differently after the move. | Move the existing tests with the code, and keep the client string tests unchanged as a check. |
| The list response gets larger with many archived tasks. | `TaskUsage` is about ten small optional numbers per task. This is acceptable. |

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-04-tui-history-wide-task-table-requirements.md](../brainstorms/2026-12-04-tui-history-wide-task-table-requirements.md)
- Run snapshot: `docs/brainstorms/2026-11-20-archive-task-with-run-snapshot-requirements.md`, `docs/plans/2026-11-20-002-feat-archive-task-run-snapshot-plan.md`
- Learnings: see Institutional Learnings above.
