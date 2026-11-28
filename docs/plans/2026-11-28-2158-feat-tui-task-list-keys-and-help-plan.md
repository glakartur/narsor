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

The task list gets this key set: `Shift+N` new task, `+` / `-` move task up / down the queue, `/` filter, `f` follow progress, `Enter` open task, `Shift+H` history, `Shift+A` automations, `.` task context menu, `Shift+R` repositories, `Shift+D` dump logs, `Shift+L` task limit, `Shift+C` default harness, `Shift+M` mouse on / off, `q` quit, `?` help. The bottom bar shows only `? help`. The `?` view lists all keys of the active panel in four sections. Notifications (events, errors) are shown on the bar in place of every shortcut, `?` included, while they last. All new and changed TUI text is English.

### Problem Frame

Today the bar lists many shortcuts per context, so it is crowded and is cut at narrow widths. The task list uses `n`, `O`, `Ctrl+↑` / `Ctrl+↓` and others that differ from the keys the operator now wants. Notifications share the bar with the shortcuts and give way to them (`docs/user/tui.md`, bar description). The key table is one source for handling, bar and help (`src/tui/keymap.rs`), so the change belongs in that table.

### Key Decisions

- **One discoverability place: `?`.** The bar names only `?`; every other key is in help. Governs R8, R9.
- **Notifications own the bar while shown.** They replace all shortcuts, `?` too, and `?` returns when the notification ends. Governs R10, R11. (A5)
- **TUI first, Web UI later.** The request says the Web UI is optional. Governs Scope Boundaries. (A1)
- **Old keys stay as hidden aliases** where a new key replaces them, so handlers keep working. They are not shown in help. Governs R2. (A3)

### Requirements

**Task list keys**

- R1. With the task list active, these keys work: `Shift+N` new task; `+` move the task up the queue; `-` move it down; `/` enter filter mode; `f` follow progress of the task; `Enter` enter the task; `Shift+H` history; `Shift+A` automations; `.` context menu on the task; `Shift+R` repositories mode; `Shift+D` dump logs; `Shift+L` task limit; `Shift+C` default harness; `Shift+M` mouse on / off; `q` quit; `?` help.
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
- **A7.** In text-entry contexts (`Form`, `FormConfirm`) the bar is empty on the left, because `?` is text there and a `? help` hint would mislead. Everywhere `?` works the bar reads `? help`. Not taken: showing `? help` in forms (a hint for a key that does not work); keeping the old form hints (contradicts R8).
- **A8.** The usage-limit text, the `mysz wył. [P]` mark and the two modal bars (quit confirmation, *Opening*) stay as they are. R8 is about the shortcut list; these are status or a prompt that names the one key that answers it. Not taken: removing them (loses state the operator needs).
- **A9.** The descriptions of the keys of the task list and of the global keys are translated to English, so the help of the list is not half Polish. Descriptions of other panels stay Polish (R7, A4). Not taken: translating every description (large, cross-cutting); leaving list help Polish (contradicts R12).
- **A10.** The note "shift+h harness, shift+L limit", with the answers recorded on the PR, sets: `Shift+C` harness, `Shift+M` mouse, `Shift+L` limit, `q` quit; `Shift+H` stays history. Not taken: harness on `Shift+H` (clashes with history).

---

## Planning Contract

**Product Contract preservation:** unchanged. R1–R12, AE1–AE6 keep their meaning and IDs. Planning resolves both "Deferred to Planning" questions (KTD2, KTD3) and adds A7–A10 for points the contract left open.

### Key Technical Decisions

- KTD1. **Most keys of R1 already exist; only four are new.** In `src/tui/keymap.rs` the keys `/`, `.`, `Enter`, `H`, `R`, `D` and `?` already work on the list; the keymap matches by character and ignores Shift, so `H`, `R`, `D` are the `Shift+` keys. New rows: `N` (new task), `A` (automations), `+` and `-` (move), `f` (follow). Old `n`, `O`, `Ctrl+↑`, `Ctrl+↓` become aliases (KTD4). `Shift+N` reaches the table as `N` with or without the shift flag, so both terminal reports work (answers the deferred question).
- KTD1a. **Harness, mouse and load-more move.** On the operator's decision in the PR review, the default harness chooser is `Shift+C` (it was `h`) in every panel that has it, the mouse toggle is `Shift+M` (it was `P`), and `Shift+H` stays history. `Shift+L` (limit) and `q` (quit) already work and are only added to the key list. `M` was the *Dyrygent* tab's "load more" key, so that action moves to `l`. `h` and `P` stay as hidden aliases (KTD4).
- KTD2. **No clash needs resolving.** `N`, `A`, `+`, `-`, `f` are unbound in `Context::List`, `Context::Global` and the stacks that contain them. `h`, `L`, `m`, `c`, `o`, `r` stay as they are. `check_consistency` proves this per stack and stays the gate.
- KTD3. **Sections come from a function, not a new column.** `Section { View, Task, TaskManagement, Other }` and a `section_of(action)` function in `src/tui/keymap.rs` map each `Action` to one section (so each key is in exactly one, R9). Adding a column to about 150 `bind` rows is churn with no gain. A test walks every action that appears in `BINDINGS` and fails when one has no section. Mapping for the list: **View** — `Filter`, `FollowTask`, `History`, `Queues`, `Repositories`, `ToggleDone`, `Down`, `Up`, `Top`, `Bottom`, `NextWaiting`, `SwitchFocus`; **Task** — `Open`, `ActionMenu`, `NewTask`, `OpenLink`, `Comment`, `RetrySend`; **Task management** — `MoveUp`, `MoveDown`, `MoveMode`, `ChooseHarness`, `ChooseLimit`; **Other** — `Help`, `Quit`, `DumpProblems`, `ToggleMouse`. Actions of other panels get a section by the same rule (navigation and view switches are View, acting on an entry is Task, queue and limit changes are Task management, the rest Other).
- KTD4. **Aliases are a flag on the row.** `Binding` gets a `hidden: bool` set by a new `bind_alias(...)` constructor (`bind` keeps its signature, so tests that call it still compile). Hidden rows are looked up, take part in `check_consistency`, and are left out of `help_entries`, `hints` and `key_of`. The aliases are `n`, `O`, `Ctrl+↑`, `Ctrl+↓` in `Context::List`, `h` where the harness chooser is bound, and `P` for the mouse toggle. `Ctrl+.` stays visible as it is today. (A3)
- KTD5. **`FollowTask` is its own action.** `Action::Follow` already means "toggle follow" in details and readers; a list `f` that opens a task is a different behavior and a different help line. Handler in `src/tui/task_app/mod.rs`: if the selected task state is `Running`, select it, open it as `open_selected` does, set the tab to *Przebieg* and set follow on (an explicit on, not a toggle; a new `Progress::follow_running` in `src/tui/task_app/tabs/progress.rs`). Otherwise a warning notification and nothing opens (R4). *Przebieg* already starts with follow on, so the set-on matters only after the operator turned it off. (A6)
- KTD6. **`+` and `-` reuse `step_move`.** They map to the existing `Action::MoveUp` / `MoveDown`, so R3's rules and warnings come from `movable_selection` and `step_move` unchanged. The success notification of AE2 is raised where the move result is already reported; U3 checks that it exists and adds it only if missing.
- KTD7. **Bar and help rendering change in `keymap.rs` and `layout.rs`.** `hint_line` returns one hint, `?` and `help`, when the stack inherits `Global`, otherwise an empty line (A7). `render_bar` in `src/tui/task_app/layout.rs` already prefers the notification on the right; the left hint is dropped while `notifier().span()` is `Some` (R10, A5) and returns when it is `None` (R11, the 6 s expiry is existing behavior). `render_help_entries` groups entries by `Section` in the fixed order, skips empty sections, and titles the popup "Help". The raw-conversation variants follow the same code path.
- KTD8. **Docs follow code.** `docs/user/tui.md` (bar description, key tables, the move and queues rows) changes in the same PR.

### High-Level Technical Design

*Directional, not implementation.*

```text
key event -> lookup(stack)  -> Action -> handler          (aliases included)
stack     -> help_entries() -> drop hidden -> group by section_of(action)
                                           -> View / Task / Task management / Other
bar       -> notification active ? notification : hint("?", "help") if stack inherits Global
```

### Risks & Dependencies

- **Existing tests assert old bar text and Polish help** (`tests/integration/tui_render.rs`, `tui_state.rs`: "Pomoc", per-context hints, the narrow-bar test). They change by design; update them to the new contract rather than deleting coverage.
- **Terminals that do not report `+`/`-` as plain characters** are covered by the aliases (`Ctrl+↑` / `Ctrl+↓`).
- **Hiding all shortcuts from the bar** lowers discoverability of the action panel and move keys; help is the only place. This is the requested trade.

---

## Implementation Units

### U1. Sections, aliases and the new list keys in the key table

- **Goal:** the key table carries `N`, `A`, `+`, `-`, `f`, the hidden aliases and a section per action.
- **Requirements:** R1, R2, R3, R5, R6, R9.
- **Files:** `src/tui/keymap.rs`; test `tests/integration/tui_state.rs` (key-map block near line 566).
- **Approach:** add `Section`, `section_of`, `Binding.hidden`, `bind_alias`, `Action::FollowTask`. Add the rows of KTD1; convert `n`, `O`, `Ctrl+↑`, `Ctrl+↓` to aliases. Translate the descriptions of list and global rows to English (A9). `Context::name` values used as help headers go away from the help view (U4).
- **Test scenarios:** `check_consistency` passes over `BINDINGS`; `lookup(List, N)` is `NewTask` with and without the shift flag, and `n` still is; `+` / `-` give `MoveUp` / `MoveDown`, `Ctrl+↑` still does; `O` and `A` both give `Queues`; every action in `BINDINGS` has a section; `help_entries(List)` lists `N`, `A`, `+`, `-`, `f` and none of the aliases.
- **Verification:** `cargo test --workspace` (key-map tests).

### U2. `f` follows the selected task

- **Goal:** `f` on the list opens a running task on *Przebieg* with follow on.
- **Requirements:** R4, AE6.
- **Files:** `src/tui/task_app/mod.rs`, `src/tui/task_app/tabs/progress.rs`, `src/tui/task_app/panel/app.rs` (reuse `open_selected`); test `tests/integration/tui_state.rs`.
- **Approach:** KTD5. English warning text, for example "follow: the task has no running step".
- **Test scenarios:** a running task, follow off before: `f` focuses details, tab is *Przebieg*, follow is on (AE6); a queued or finished task: warning notification, focus and tab unchanged.
- **Verification:** the two tests pass.

### U3. `+` / `-` and `N` / `A` handlers, English notification texts

- **Goal:** the new keys reach their handlers and their notifications are English.
- **Requirements:** R1, R3, R5, R12, AE2, AE3.
- **Files:** `src/tui/task_app/mod.rs` (handlers at the `match action` block, `step_move`, `movable_selection`), `src/tui/task_app/actions.rs` (move result text); test `tests/integration/tui_state.rs`.
- **Approach:** the existing arms already serve `NewTask`, `Queues`, `MoveUp`, `MoveDown`, so only texts the key paths raise are changed: the move warnings and success text, and the "finish the form first" warning. The view is named "Automations" where `Queues` shows its title (`src/tui/task_app/queues.rs`).
- **Test scenarios:** queued task, `+` produces a `Move` request and a success notification after it is applied (AE2); non-queued task, `-` produces no request and a warning that says why (AE3); `A` opens the queues view titled Automations; `D` still writes the problem log; with a form open `N` is text, not a command.
- **Verification:** the tests pass.

### U4. One-hint bar and sectioned help

- **Goal:** the bar shows `? help` or a notification; `?` shows four sections.
- **Requirements:** R8, R9, R10, R11, R12, AE1, AE4, AE5.
- **Files:** `src/tui/keymap.rs` (`hints`, `hint_line`, `raw_conversation_hint_line`, `render_help_entries`), `src/tui/task_app/layout.rs` (`render_bar`, `bar_right`); tests `tests/integration/tui_render.rs`, `tests/integration/tui_state.rs`.
- **Approach:** KTD7, A7, A8. Keep the quit-confirmation and *Opening* bars.
- **Test scenarios:** in the list, the details and a history stack the bar text is `? help` (AE1); after a notification the bar has the notification and no `?`, and after expiry `? help` is back (AE4); with the list active help shows View, Task, Task management, Other in that order, `+` and `-` under Task management and `H` under View (AE5); in a stack with no entries for a section that section is not drawn; in a form the left of the bar is empty.
- **Verification:** the tests pass; update the old assertions on "Pomoc" and per-context hints.

### U5. Documentation

- **Goal:** the user guide matches the new keys, bar and help.
- **Requirements:** R1, R8, R9, R10.
- **Files:** `docs/user/tui.md` (bar text near line 37, move rows near lines 52, 311 and 326, queues row near 346, key tables near 390–407).
- **Approach:** KTD8; write in English. Name `N`, `A`, `+`, `-`, `f` as the primary keys and the old ones as silent aliases.
- **Test scenarios:** none (documentation).
- **Verification:** read the tables against `keymap.rs`.

---

## Verification Contract

| Check | Command | Applies to |
|---|---|---|
| Unit and integration tests | `cargo test --workspace` | U1–U4 |
| Build | `cargo build --workspace --bins` | U1–U4 |
| Key-table consistency | `check_consistency` test inside the suite | U1 |

Ignored tests are not needed: no process, `claude` or cluster behavior changes.

## Definition of Done

- Every key of R1 works on the task list; `n`, `O`, `Ctrl+↑`, `Ctrl+↓` still work and are not in help.
- The bar is `? help` or a notification, as in AE1 and AE4; `?` shows the four sections of AE5.
- Text added or changed by this work is English (R12); other panels' keys are unchanged (R7).
- `docs/user/tui.md` matches the code.
- `cargo test --workspace` passes; replaced assertions test the new contract, and no dead or experimental code remains in the diff.
