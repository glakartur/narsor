---
title: Remove Keys From the TUI Task List - Plan
type: refactor
date: 2026-11-29
topic: tui-task-list-key-removals
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Remove Keys From the TUI Task List - Plan

## Goal Capsule

- **Objective:** An operator with the task list active sees in `?` help, and can use, only the keys the operator chose in the previous key-set request. Keys that request dropped do nothing on the list.
- **Product authority:** Active scope is the task list (`Context::List`) of the `narsor` TUI. The request notes are the authority for which keys go. `docs/plans/2026-11-28-2158-feat-tui-task-list-keys-and-help-plan.md` is the authority for the keys that stay. Other panels and the Web UI are not active scope (A1).
- **Open blockers:** None. Each unclear point has a recorded assumption (A1–A6).

---

## Product Contract

### Summary

The `?` help of the task list still shows keys the operator asked to drop, and the keys still work. This work removes `o`, `c`, `r`, `m`, `Tab` and `Shift+Tab` from the task list, in help and in handling. It also replaces `g` and `G` with `Home` and `End`. `↑`, `↓`, `Home` and `End` stay in use but are not listed in help. All other list keys stay as they are.

### Problem Frame

The previous request set the list key set (`N`, `+`, `-`, `/`, `f`, `Enter`, `H`, `A`, `.`, `R`, `D`, `L`, `C`, `M`, `q`, `?`). That work kept `o`, `c`, `r`, `m`, `g`, `G`, `Tab` and `Shift+Tab` on the list, so help lists them and they act. The operator did not ask to keep them. The key table `src/tui/keymap.rs` is the one source for handling, bar and help, so the change belongs there.

### Key Decisions

- **Scope is the list context only.** Details, panels, history, forms and readers keep their `o`, `c`, `r`, `g`, `G` and `Tab` rows. Governs R5. (A1)
- **Removed means removed, not hidden.** A removed key is not a silent alias. Governs R1, R2. (A2)
- **`↑`, `↓`, `Home`, `End` are in use and out of help.** Governs R3, R4. (A3)

### Requirements

**Keys removed from the task list**

- R1. On the task list, `o`, `c`, `r`, `m`, `Tab` and `Shift+Tab` do nothing and are not in help.
- R2. On the task list, `g` and `G` do nothing and are not in help. `Home` goes to the top of the list and `End` goes to the bottom.

**Keys kept on the task list**

- R3. `↑` and `↓` move the cursor on the list. They are not in help.
- R4. `Home` and `End` are not in help. `j` and `k` stay on the list and in help.
- R5. Every other key of the list (`Space`, `Enter`, `.` and `Ctrl+.`, `N`, `z`, `/`, `f`, `H`, `R`, `A`, `C`, `L`, `+`, `-`, `M`, `D`, `q`, `?`) keeps its behavior and its help line.

**Consistency**

- R6. The same action stays reachable by another route where a removed key was its only list route: the task context menu (`Enter`, then the action menu) still offers open link, comment and retry send. No other route is added.
- R7. `?` help of the list shows no key that is not handled on the list, and the list handles no key that help does not show, except R3, R4 and the hidden aliases of the previous plan (`n`, `O`, `h`, `P`, `Ctrl+↑`, `Ctrl+↓`).
- R8. `docs/user/tui.md` lists the same keys for the list as the code. Text this work adds or changes is English.

### Acceptance Examples

- AE1. **Covers R1.** Given the task list is active and a task with a link is selected, when the operator presses `o`, nothing opens and no notification appears.
- AE2. **Covers R2.** Given the task list is active with a cursor in the middle, when the operator presses `End`, the cursor goes to the last task; `Home` goes to the first; `g` and `G` leave the cursor where it is.
- AE3. **Covers R1, R7.** Given the task list is active, when the operator presses `?`, help does not contain `o`, `c`, `r`, `m`, `g`, `G`, `Tab`, `Shift+Tab`, `↑`, `↓`, `Home` or `End`.
- AE4. **Covers R1.** Given the task list is active, when the operator presses `Tab`, the focus stays on the list.
- AE5. **Covers R6.** Given a task is selected, when the operator opens the context menu, the menu still offers the actions it offers today.

### Scope Boundaries

Deferred for later:

- Removing the same keys from details, panels, history, repositories and readers (A1).
- The Web UI (A1).
- Retiring the `MoveMode` action and the `Move` context if no key reaches them any more. Planning decides (see Outstanding Questions).

Outside this work: new keys; changes to the bottom bar or notifications; any change to the keys the previous plan added.

### Dependencies / Assumptions

- The key table in `src/tui/keymap.rs` stays the single source for handling, bar and help.
- Mouse handling of the list (click, wheel) is not a key and is not changed.

### Outstanding Questions

#### Deferred to Planning

- Whether `Action::MoveMode`, `Action::SwitchFocus` on the list and the `Context::Move` rows have other routes. If none, planning removes the dead rows and handlers; if some, it keeps them. Mouse click on the list may be the only route to details after `Tab` goes; planning confirms it still works.
- Which tests assert the removed keys (`tests/integration/tui_state.rs`, `tui_render.rs`, `check_consistency`) and must change by design.

---

## Recorded Assumptions

- **A1.** Scope is the task list context only. The request says "z listy tasków" and "pomoc" of that list. Not taken: removing the keys from every panel (larger, unasked, may break reading and step views that need `g`, `G`, `Tab`, `c`, `r`).
- **A2.** Removed keys are fully unbound, not kept as hidden aliases. The request says "nie tylko z pomocy ale też z obsługi". Not taken: hidden aliases, as done for `n` and `O` in the previous plan (contradicts the request).
- **A3.** "Zostają (poza pomocą, ale w użyciu) ↑ ↓ Home End" is read as: they keep working and are not listed in help. So help shows `j` and `k` without the arrows. Not taken: listing them in help (contradicts "poza pomocą"); removing `j` and `k` (not named in the request). If the operator meant "listed", this is a one-line change in the key table.
- **A4.** `Home` and `End` are new on the list; today only `g` and `G` do this there. Not taken: leaving the list without top and bottom keys.
- **A5.** The same actions stay available in the task context menu (R6), because that menu is the action route the previous plan keeps. Not taken: removing the actions themselves (only the keys were named).
- **A6.** `m` is removed with its move mode. `+` and `-` stay as the only list keys to move a task, as in the previous plan. Not taken: keeping `m` (named for removal).
