---
date: 2026-12-04
topic: tui-history-wide-task-table
---

# TUI History: Wide Task Table

## Summary

The TUI History view (`Alt+2`) keeps two panels but the left panel becomes a wide table with one row per archived task: ticket, name, workflow, start date, end date and cost. The right panel keeps only what still exists after archiving.

---

## Problem Frame

The History list shows two lines per task: icon, title and the word "archiwum". The owner cannot compare archived tasks. To learn when a task ran, which workflow it used or what it cost, the owner must select each task and read its details. The cost is read from the task's run snapshot only after the row is selected. The "archiwum" status carries no information, because every task in this view is archived.

The right panel still offers things that archiving removed, for example the way into the conversation of a step.

---

## Requirements

**Left panel: table**
- R1. The left panel is wider than today and shows one task per row (one line).
- R2. Columns, in order: ticket, name, workflow, start date, end date, cost.
- R3. The "archived" status is removed from the rows.
- R4. A task without a ticket shows an empty ticket cell.
- R5. Start date is the task creation time.
- R6. End date is the moment the workflow reached its terminal state. For a task archived before the run snapshot existed, it is the archive time.
- R7. The cost column shows the same values as the cost line in the header of the task details: total, the part of the subagents, the part of the conductor; each in money and in token counts.
- R8. A task with no known cost data shows "—" in the cost column.
- R9. The order of rows stays newest first.

**Narrow terminal**
- R10. When the table does not fit, columns drop by priority: first the split of the cost (the total in money stays), then the token counts, then the start date, then the workflow.
- R11. Ticket, name and end date always stay.
- R12. The full cost split stays in the header of the right panel at every width.

**Right panel**
- R13. The right panel shows the task header (with the full cost line) and the tabs *Przebieg* and *Info*.
- R14. Everything that needs the deleted task storage is removed, for example the way into the conversation of a step.

**Data**
- R15. The list of archived tasks carries the cost totals and the terminal-state time of each task. The TUI does not read the timeline of each task to fill the table.

---

## Acceptance Examples

- AE1. **Covers R5, R6, R7.** Given an archived task created on 10 Nov, completed on 12 Nov and archived on 20 Nov, when the owner opens the History, the row shows start 10 Nov, end 12 Nov, and the cost totals of the task.
- AE2. **Covers R6, R8.** Given a task archived before the run snapshot existed, when the owner opens the History, the end date is the archive time and the cost column shows "—".
- AE3. **Covers R10, R11, R12.** Given a narrow terminal, when the owner opens the History, the cost split and the token counts are not in the row, ticket, name and end date are, and the header of the right panel shows the full cost split.

---

## Success Criteria

- The owner can compare archived tasks by workflow, dates and cost from the list alone, without selecting a row.
- Opening the History does not cause one read per archived task.

---

## Scope Boundaries

- The list of active tasks does not change.
- Web UI and `narsor-cli` do not change in this work.
- No sorting, filtering or search in the table (newest first only).
- No new data kept in the archive beyond the cost totals and terminal-state time that the list needs.

---

## Key Decisions

- **Costs come from the server in the list response.** The TUI reads the timeline of each task today; doing that for every row would send many requests. The server returns the totals from the archive snapshot with the list.
- **End date means workflow end, not archive time.** A task can be archived long after it finished; the archive time would mislead.
- **Columns drop by priority on narrow terminals.** The right panel always has the full cost split, so no information is lost.

---

## Dependencies / Assumptions

- The run snapshot (see `docs/brainstorms/2026-11-20-archive-task-with-run-snapshot-requirements.md`) holds the cost totals and the terminal-state time. Verify this during planning; it is not confirmed here.
- Today `TaskSummary` has the ticket, title, workflow id and version, creation time and archive times, but no cost.

---

## Outstanding Questions

### Deferred to Planning
- [Affects R15] Exact shape of the API change and how older servers (without the fields) are handled.
- [Affects R2, R10] Exact column widths and the text format of the cost cell at each width.
- [Affects R6] Which field holds the terminal-state time in the snapshot.
