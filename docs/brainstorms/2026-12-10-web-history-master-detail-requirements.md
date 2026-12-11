---
date: 2026-12-10
topic: web-history-master-detail
---

# Web UI History: Master-Detail View

## Summary

The web UI History becomes a master-detail view: a wide, searchable and sortable table of archived tasks on the left, and a details panel on the right with a run summary, a step timeline with cost shares, Info, a link to the task and a new *Clone* action. The server starts to record each task's outcome, and *Clone* is a new server action for a task in any state.

---

## Problem Frame

The History page of the web UI is a list of buttons. Each row shows a state icon, the title, the identifier, the workflow and the archive date. To learn anything more — the cost, when the run ended, how long it took, which steps ran — the owner opens each task in a dialog, one at a time. The owner cannot compare archived tasks from the list.

The TUI History already shows one row per task with ticket, name, workflow, start, end and cost (`docs/brainstorms/2026-12-04-tui-history-wide-task-table-requirements.md`), and the server already sends the cost totals and the end time of each archived task in the list. The web UI does not use them. A browser has far more room than a terminal, but today it shows less.

Two more gaps came up:

- No client knows how a task ended. The workflow declares a status (`completed`, `failed`, `cancelled`) for each terminal state, but the task does not keep it, and an archived task loses the means to tell.
- To run the same work again, the owner fills the new-task form from nothing.

---

## Requirements

**Layout**
- R1. The History page has two panes, like the Tasks page: the table on the left and the details of the selected task on the right. The dialog for an archived task is removed.
- R2. The selected task is in the page address, so a link opens the History with that task selected. A link to a task that is not in the archive shows the History with no selection and a message.
- R3. On a narrow screen, the details replace the table, with a way back, as on the Tasks page.
- R4. The keyboard moves the selection up and down the table, as on the Tasks page.

**Table**
- R5. One row per archived task. Columns: ticket, name, workflow, outcome, start, end, duration, cost.
- R6. Start is the task creation time. End is when the run ended; for a task with no known end, the archive time. Duration is end minus start.
- R7. The cost column shows the total in money; the full split (subagents, conductor, tokens) is shown on hover and in the details panel.
- R8. A task with no cost data shows "—"; a task with no recorded outcome shows "unknown".
- R9. One search field filters the rows by ticket, name and workflow, as the owner types.
- R10. A click on a column header sorts by that column; a second click reverses the order.
- R11. The default order is by end, the most recently ended first.

**Details panel**
- R12. The panel header shows the title, ticket, workflow and version, the workspaces and the full cost line.
- R13. A summary card shows: the outcome, the total duration, the time spent waiting for a person against the time of agent and script work, and how many steps ran more than once (repeated visits and retries).
- R14. A step timeline shows each step on a time axis with its duration, its status and its share of the task's cost.
- R15. The *Info* content of today's dialog stays in the panel.
- R16. The panel says that the conversations, the events and the conductor chat were removed when the task was archived.
- R17. The panel has a way to copy the link to the task (R2).
- R18. The panel offers the *Clone* action (R22–R26).

**Task outcome**
- R19. When a task reaches a terminal state of its workflow, the server records the outcome: the terminal state and the status the workflow gives it.
- R20. When a task is archived without a recorded outcome (for example after a stop or an error), the server records at archive time how the task stood: stopped, error, or the state it was in.
- R21. The outcome stays with the archived task and comes in the list of archived tasks, so the table does not read each task's timeline.

**Clone**
- R22. *Clone* is an action the server offers, for a task in any state, active or archived. Every client that draws the server's actions shows it.
- R23. *Clone* opens a form filled from the source task: ticket, title, workflow, input data and repositories. The owner can change any field before the new task is created.
- R24. The clone uses the current version of the workflow from the catalogue. When it differs from the version of the source task, the form says so.
- R25. When the source workflow is no longer in the catalogue, the server refuses *Clone* with a reason.
- R26. The new task is independent of the source: it shares no storage, conversation or history with it.

---

## Acceptance Examples

- AE1. **Covers R6, R11.** Given task A created 1 Dec and ended 3 Dec, and task B created 2 Dec and ended 2 Dec, when the owner opens the History, A is above B.
- AE2. **Covers R8, R20.** Given a task archived before this change, when the owner opens the History, its outcome cell says "unknown". Given a task stopped and archived after this change, its outcome says "stopped".
- AE3. **Covers R2, R3.** Given a link to an archived task, when the owner opens it on a phone, the details of that task show, with a way back to the table.
- AE4. **Covers R24.** Given an archived task that ran workflow `fix-bug` v3, and the catalogue has v5, when the owner clones it, the form is filled and says that the new task uses v5, not v3.
- AE5. **Covers R25.** Given a task whose workflow was removed from the catalogue, when the owner opens its actions, *Clone* is not available, with the reason.

---

## Success Criteria

- The owner compares archived tasks by outcome, workflow, dates, duration and cost from the table alone, and finds one task by ticket or name without scrolling.
- The owner sees where the time and money of one run went without leaving the History.
- The owner starts the same work again in a few clicks, from History or from an active task.
- Opening the History does not cause one read per archived task.

---

## Scope Boundaries

- No export of a task or of the table.
- No filters beyond the search field (no date range, cost or outcome filters), and no analysis across tasks (sums per workflow, trends).
- Conversations, events and conductor chat of archived tasks are not restored.
- No migration of outcomes for tasks archived before this change; they show "unknown".
- The TUI and the web Tasks list do not show the outcome of active tasks in this work. They get *Clone* only because it is a server action.
- The TUI History table does not change, except that it may show the outcome if planning finds it free.

---

## Key Decisions

- **Master-detail on its own page, not archived tasks as a filter of the Tasks list:** the History needs other columns and another default order than the active list.
- **Search and column sorting only:** enough to find and compare tasks; filters add controls the owner did not ask for.
- **Outcome is recorded, not guessed:** a client cannot reliably derive it from the last step; the workflow already declares the status of each terminal state, so the server records it when the task gets there, and at the latest at archive time.
- ***Clone*, not *Re-run*:** it creates a new task from the source's data, and works for a task in any state.
- ***Clone* is a server action:** actions come from the server, so the TUI and the CLI get it without their own work.
- **Clone uses the current workflow version:** a clone is new work and should run on the current catalogue; pinning the old version would fail once it leaves the catalogue.

---

## Dependencies / Assumptions

- The server sends each archived task's cost totals and run end in the list (`archived_run`). Verified in `crates/narsor-protocol/src/controller/task/summary.rs`.
- The archived timeline keeps, per step, status, start and end, who decides, visit, attempts and usage. Verified in `crates/narsor-protocol/src/api/timeline.rs`. The human-wait time and the repeats of R13 are derived from it.
- Today action fields have no default values. A filled *Clone* form needs them; a client that ignores them shows empty fields.
- Assumption, not verified: the input data and repositories of a task are still readable after archiving. If they are not, *Clone* of an archived task fills only what is kept.

---

## Outstanding Questions

### Deferred to Planning
- [Affects R19, R20] Where the outcome is stored and how it reaches the list; how a workflow with the list form of `terminal_states` (every state means `completed`) is shown.
- [Affects R13] The exact rule for "time waiting for a person": human gates and human decisions only, or also pauses and waits for a usage limit.
- [Affects R23] How a filled form is carried by the action protocol, and how the TUI and CLI draw it.
- [Affects R14] The form of the timeline (bars on a shared time axis) and of the cost share, and how a run of many steps stays readable.
