---
title: TUI Task List Keys, Sectioned Help and Bar Notifications - Plan
type: feat
date: 2026-11-28
topic: tui-task-list-keys-and-help
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# TUI Task List Keys, Sectioned Help and Bar Notifications - Plan

## Goal Capsule

- **Objective:** An operator with the task list active can reach every common task action with one fixed key, learn all keys from one `?` help view that groups them by purpose, and see events and errors in the place where shortcuts used to be.
- **Product authority:** Active scope is the `narsor` TUI, with the task list as the active panel. The Web UI is not active scope (see Scope Boundaries and A1). The notes of the request are the authority for key names and bar behavior.
- **Open blockers:** None. Each unclear point has a recorded assumption (A1–A6).

---

## Product Contract

### Summary

The task list gets this key set: `Shift+N` new task, `+` / `-` move task up / down the queue, `/` filter, `f` follow progress, `Enter` open task, `Shift+H` history, `Shift+A` automations, `.` task context menu, `Shift+R` repositories, `Shift+D` dump logs, `?` help. The bottom bar shows only `? help`. The `?` view lists all keys of the active panel in four sections. Notifications (events, errors) are shown on the bar in place of every shortcut, `?` included, while they last. All new and changed TUI text is English.

### Problem Frame

Today the bar lists many shortcuts per context, so it is crowded and is cut at narrow widths. The task list uses `n`, `O`, `Ctrl+↑` / `Ctrl+↓` and others that differ from the keys the operator now wants. Notifications share the bar with the shortcuts and give way to them (`docs/user/tui.md`, bar description). The key table is one source for handling, bar and help (`src/tui/keymap.rs`), so the change belongs in that table.

### Key Decisions

- **One discoverability place: `?`.** The bar names only `?`; every other key is in help. Governs R8, R9.
- **Notifications own the bar while shown.** They replace all shortcuts, `?` too, and `?` returns when the notification ends. Governs R10, R11. (A5)
- **TUI first, Web UI later.** The request says the Web UI is optional. Governs Scope Boundaries. (A1)
- **Old keys stay as hidden aliases** where a new key replaces them, so handlers keep working. They are not shown in help. Governs R2. (A3)

### Requirements

**Task list keys**

- R1. With the task list active, these keys work: `Shift+N` new task; `+` move the task up the queue; `-` move it down; `/` enter filter mode; `f` follow progress of the task; `Enter` enter the task; `Shift+H` history; `Shift+A` automations; `.` context menu on the task; `Shift+R` repositories mode; `Shift+D` dump logs; `?` help.
- R2. A key that these keys replace in the task list (`n`, `O`, `Ctrl+↑`, `Ctrl+↓`, `H`, `R`, `D`) keeps working silently where it works now, unless it clashes with a new key. No key means two things in one context.
- R3. `+` and `-` move the selected task one place per press and keep the same rules as the current move keys: only a queued task moves, otherwise a warning notification says why.
- R4. `f` on the list opens the selected task on *Przebieg* with follow mode on, so the view tracks the current step. If the task has no running step, a warning notification says so and nothing opens.
- R5. `Shift+A` opens the existing read-only queues view that `O` opens now. Its name in the interface is "Automations".
- R6. `Shift+D` writes the problem log as `D` does now (`docs/user/tui.md`). Like all letter keys it is text while the operator types in a field.
- R7. Keys of other panels (details, history, repositories, automations, forms) are not changed by this work, except that their help is sectioned (R9).

**Bottom bar and help**

- R8. The bottom bar shows only the key `?` and the word "help". No other shortcut is on the bar, in any panel.
- R9. The `?` view shows the keys of the active panel in four sections, in this order: **View** (modes and navigation of the screen: filter, follow, history, automations, repositories, move through the list), **Task** (act on the selected task: open, context menu, new task, answer), **Task management** (change the queue: move up / down, and the other queue and limit keys), **Other** (help, quit, dump logs, mouse, harness). Each key is in exactly one section. A section with no key in the active panel is not shown. Help differs by active panel.
- R10. A notification (event, error, warning, success) is shown on the bar in the place of all shortcuts, `?` included. It keeps its severity colour and icon, and is cut with `…` when too long.
- R11. When the notification expires (6 s today), the `? help` hint returns. A new notification replaces the one shown.

**Language**

- R12. Text that this work adds or changes is English: the bar, the help title, section names, key descriptions in help, and the notification texts of the keys in R1. This holds in the TUI. Existing Polish text that this work does not touch stays.

### Acceptance Examples

- AE1. **Covers R8.** Given any panel, when the screen is drawn, the bar reads `? help` and nothing else.
- AE2. **Covers R3.** Given a queued task is selected, when the operator presses `+`, the task moves up one place and a success notification replaces `? help` on the bar.
- AE3. **Covers R3.** Given a task that is not queued is selected, when the operator presses `-`, nothing moves and a warning notification says why.
- AE4. **Covers R10, R11.** Given a notification is shown, the bar has no `?`; six seconds later `? help` is back.
- AE5. **Covers R9.** Given the task list is active, when the operator presses `?`, help shows View, Task, Task management and Other; `+` and `-` are under Task management and `Shift+H` is under View.
- AE6. **Covers R4.** Given a task with a running step, when the operator presses `f` on the list, the task opens on *Przebieg* in follow mode.

### Scope Boundaries

Deferred for later:

- The Web UI: keys, help and notifications (A1). Its toast slot already exists (`crates/narsor-web/ui/js/ui/toast.js`).
- Translating existing Polish TUI text that this work does not touch (A4).
- Making the automations view editable (A2).

Outside this work: changing keys of panels other than the task list (R7); new notification sources.

### Dependencies / Assumptions

- The single key table in `src/tui/keymap.rs` stays the one source for handling, bar and help.
- `+` is `Shift+=` on many layouts; the terminal reports the character, and the key is matched by character.

### Outstanding Questions

#### Deferred to Planning

- Which existing keys clash with a new key in the task list (for example `h`, `L`, `m`, `c`) and how help groups them into the four sections. Planning reads the table and decides.
- Whether the terminal key reports `Shift+N` as `N` with or without the shift flag; planning handles both.

---

## Recorded Assumptions

- **A1.** Scope is the TUI. The request says "may also be WebUI", so it is optional. Not taken: doing both now (larger, unasked); Web UI first (the request leads with the TUI).
- **A2.** "Automations" is the current read-only queues view, only renamed in the interface. Not taken: a new editable view (new scope, unasked).
- **A3.** Replaced keys stay as hidden aliases. Not taken: removing them (breaks operator habits and tests with no gain the request names).
- **A4.** Only touched text becomes English. Not taken: translating the whole TUI (large, cross-cutting, and the request does not name it).
- **A5.** A notification replaces the whole bar, `?` included, as the request says "in place of all shortcuts (also ?)". Not taken: keeping `?` beside it (contradicts the request).
- **A6.** `f` on the list means "open on *Przebieg* with follow on". `f` exists today only on the step timeline. Not taken: a persistent per-task follow flag on the list (new stored state, unasked).
