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
- **Open blockers:** None. Each unclear point has a recorded assumption (A1–A7).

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

- R6. The same action stays reachable by another route where a removed key was its only list route: the task context menu (`.`) still offers move, open link and comment, and retry send stays on `r` in the task details (`Enter`, then `r`). No other route is added. (A7)
- R7. `?` help of the list shows no key that is not handled on the list, and the list handles no key that help does not show, except R3, R4 and the hidden aliases of the previous plan (`n`, `O`, `h`, `P`, `Ctrl+↑`, `Ctrl+↓`).
- R8. `docs/user/tui.md` lists the same keys for the list as the code. Text this work adds or changes is English.

### Acceptance Examples

- AE1. **Covers R1.** Given the task list is active and a task with a link is selected, when the operator presses `o`, nothing opens and no notification appears.
- AE2. **Covers R2.** Given the task list is active with a cursor in the middle, when the operator presses `End`, the cursor goes to the last task; `Home` goes to the first; `g` and `G` leave the cursor where it is.
- AE3. **Covers R1, R7.** Given the task list is active, when the operator presses `?`, help does not contain `o`, `c`, `r`, `m`, `g`, `G`, `Tab`, `Shift+Tab`, `↑`, `↓`, `Home` or `End`.
- AE4. **Covers R1.** Given the task list is active, when the operator presses `Tab`, the focus stays on the list.
- AE5. **Covers R6.** Given a task is selected, when the operator opens the context menu, the menu still offers the actions it offers today. Given a task that did not reach the server, when the operator opens it with `Enter` and presses `r`, the send is retried.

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

Both resolved in the Planning Contract: KTD3 (`MoveMode` and `Context::Move` stay; the list `SwitchFocus` arm goes) and KTD6 (tests to change).

---

## Recorded Assumptions

- **A1.** Scope is the task list context only. The request says "z listy tasków" and "pomoc" of that list. Not taken: removing the keys from every panel (larger, unasked, may break reading and step views that need `g`, `G`, `Tab`, `c`, `r`).
- **A2.** Removed keys are fully unbound, not kept as hidden aliases. The request says "nie tylko z pomocy ale też z obsługi". Not taken: hidden aliases, as done for `n` and `O` in the previous plan (contradicts the request).
- **A3.** "Zostają (poza pomocą, ale w użyciu) ↑ ↓ Home End" is read as: they keep working and are not listed in help. So help shows `j` and `k` without the arrows. Not taken: listing them in help (contradicts "poza pomocą"); removing `j` and `k` (not named in the request). If the operator meant "listed", this is a one-line change in the key table.
- **A4.** `Home` and `End` are new on the list; today only `g` and `G` do this there. Not taken: leaving the list without top and bottom keys.
- **A5.** The same actions stay available in the task context menu (R6), because that menu is the action route the previous plan keeps. Not taken: removing the actions themselves (only the keys were named).
- **A6.** `m` is removed with its move mode. `+` and `-` stay as the only list keys to move a task, as in the previous plan. Not taken: keeping `m` (named for removal).
- **A7.** The context menu has no retry-send item (it offers move, open link and comment; `Retry send` is only the key `r` on the list and in the details). R6 as first written said the menu offers it, which is false today. Planning corrects the wording: retry send stays reachable on `r` in the task details, and the two "not sent" texts name that key. Not taken: adding a retry item to the menu (R6 says no other route is added; new behavior, unasked); dropping retry from the list with no route (a not-sent task could not be retried by key).

---

## Planning Contract

**Product Contract preservation:** changed: R6 and AE5 — wording only, to match the code (the menu has no retry-send item; A7). R1–R5, R7, R8 and AE1–AE4 keep their meaning and IDs.

### Key Technical Decisions

- KTD1. **Change only `Context::List` rows in `src/tui/keymap.rs`.** Delete the rows `o` (`OpenLink`), `c` (`Comment`), `r` (`RetrySend`), `m` (`MoveMode`), `Tab` and `BackTab` (`SwitchFocus`). The same actions keep their `Context::Details` and `Context::Menu` rows, so other panels do not change (A1). `Global` has no `o`, `c`, `r`, `m`, `g`, `G` or `Tab`, so a removed key falls through to nothing (AE1, AE4).
- KTD2. **Arrows and `Home` / `End` become hidden aliases.** `Down` and `Up` become `bind_alias` rows; `g` and `G` rows are deleted and `Home` / `End` are added as `bind_alias` rows for `Top` / `Bottom`. `bind_alias` rows are looked up but left out of help, bar and `key_of` (previous plan, KTD4), which is exactly "in use, out of help" (A3, A4). `j` and `k` keep their visible rows. Check how `help_entries` merges `j` with `↓` today, so the `j` line stays one line and shows only `j`.
- KTD3. **`MoveMode`, `Context::Move` and `SwitchFocus` handling.** `MoveMode` still has the `m` rows in `Context::Details` and `Context::Menu`, so the action, `Context::Move` and `start_move_mode` stay. The arm `Action::SwitchFocus if context == Context::List` in `src/tui/task_app/mod.rs` has no key left; delete it. The `Details` arm stays. Details are still reached from the list by `Enter` (`open_selected`) and by mouse click (`src/tui/task_app/mouse.rs`, `Gesture::Click` on `Panel::List`; confirm it moves focus, and add no code if it does).
- KTD4. **Retry-send texts follow the key.** `src/tui/task_app/new_task/mod.rs` (about lines 1224 and 1468) builds "not sent" texts with `keymap::key_of(Context::List, Action::RetrySend)`. After KTD1 that is `None` and the text shows an empty key. Look the key up in `Context::Details` and word the text so it says to open the task first. (A7)
- KTD5. **Sections need no change.** `section_of` covers every action; removing rows leaves no action without a section. Keys that stay in other contexts keep their sections.
- KTD6. **Tests that assert the removed keys change by design.** Candidates from the search (check each, the line numbers move): `tests/integration/tui_state.rs` — the loop at about line 985 asserts `m` → `MoveMode` and `o` → `OpenLink` over `List`, `Details` and `Menu` (drop `List` for those two keys); the `ch(&mut app, 'g' / 'G' / 'm')` calls and `KeyCode::Tab` presses on the list (about lines 2672–2955, 3228, 5502–5528, 6283–7224); `tests/integration/tui_render.rs` — `press` of `'G'`, `'m'`, `'c'`, `Tab`, `BackTab` (about lines 1508, 1511, 2170, 4325, 4368, 4371, 5465–5470, 6459–6579, 7041). Each of these either presses a key on the list (switch it to `Home` / `End` / `Enter` / the menu) or presses it in another context (no change). `check_consistency` stays the gate.
- KTD7. **Docs follow code.** `docs/user/tui.md`: the `+` / `-` / `m` row (about line 56 and 330), the `o` and `c` rows (about 338–340), the retry text (about 379), the List row of the key table (about line 406), and any list mention of `g` / `G` or `Tab`.

### Risks & Dependencies

- **No key to reach details from the list except `Enter` and mouse.** Intended by the request (A1); `Enter` already opens the task.
- **`Tab` in a stack that layers the list under a form or panel** must keep working: only `Context::List` rows go. `check_consistency` over every stack catches a clash.
- **Many tests press the removed keys.** Most press them in details or readers and stay valid; the work is sorting them (KTD6), not rewriting them.

---

## Implementation Units

### U1. Remove and replace the list rows in the key table

- **Goal:** `Context::List` has no `o`, `c`, `r`, `m`, `Tab`, `BackTab`, `g`, `G`; it has hidden `↑`, `↓`, `Home`, `End`.
- **Requirements:** R1, R2, R3, R4, R5, R7, AE1, AE2, AE3, AE4.
- **Files:** `src/tui/keymap.rs`; test `tests/integration/tui_state.rs` (key-map block near lines 760–1030).
- **Approach:** KTD1, KTD2, KTD3 (delete the dead `SwitchFocus` list arm in `src/tui/task_app/mod.rs`).
- **Test scenarios:** one table-driven test over `Context::List`: `o`, `c`, `r`, `m`, `g`, `G`, `Tab`, `BackTab` give `None` (AE1, AE4); `Home` / `End` give `Top` / `Bottom`; `↑` / `↓` give `Up` / `Down`. `help_entries(List)` contains none of those keys, and contains `j` and `k` (AE3). The same keys still resolve in `Details` and `Menu` where they did (R7 guard, replaces the old loop for `m` and `o`). `check_consistency` passes.
- **Verification:** `cargo test --workspace` (key-map tests).

### U2. Behavior on the list and the retry-send text

- **Goal:** the cursor goes to the ends by `Home` / `End`; removed keys change nothing; retry-send texts name a working key.
- **Requirements:** R1, R2, R6, AE1, AE2, AE4, AE5.
- **Files:** `src/tui/task_app/new_task/mod.rs`; tests `tests/integration/tui_state.rs`, `tests/integration/tui_render.rs` (existing list tests, see KTD6).
- **Approach:** KTD4 and KTD6. Update each existing test that pressed a removed key on the list.
- **Test scenarios:** list with a cursor in the middle: `End` → last task, `Home` → first, `g` and `G` leave it (AE2); `o` on a task with a link produces no request and no notification (AE1); `Tab` leaves the focus on the list (AE4); a task whose send failed: opening it and pressing `r` retries with the same id, and the notification text names `r` and not an empty key (AE5, A7).
- **Verification:** the tests pass.

### U3. Documentation

- **Goal:** the user guide lists the same keys for the list as the code.
- **Requirements:** R8.
- **Files:** `docs/user/tui.md` (KTD7).
- **Approach:** write in English. List row: `j` / `k`, `/`, `f`, `Space`, `Enter`, `Ctrl+.` (or `.`), `N`, `z`, `H`, `R`, `A`, `+` / `-`, `C`, `L`, `M`, `D`, `q`, `?`; say that `↑` / `↓` / `Home` / `End` also work and are not listed in help. Keep `m`, `o`, `c`, `r`, `g`, `G`, `Tab` in the rows of the panels that still have them.
- **Test scenarios:** none (documentation).
- **Verification:** read the table against `keymap.rs`.

---

## Verification Contract

| Check | Command | Applies to |
|---|---|---|
| Unit and integration tests | `cargo test --workspace` | U1–U2 |
| Build | `cargo build --workspace --bins` | U1–U2 |
| Key-table consistency | `check_consistency` test inside the suite | U1 |

Ignored tests are not needed: no process, `claude` or cluster behavior changes.

## Definition of Done

- On the task list `o`, `c`, `r`, `m`, `g`, `G`, `Tab`, `Shift+Tab` do nothing and are not in help; `Home` / `End` go to the ends and `↑` / `↓` move, all out of help.
- Other panels keep their keys; retry send is reachable on `r` in the details and its texts name that key.
- `docs/user/tui.md` matches the code.
- `cargo test --workspace` passes; changed tests test the new contract, and no dead code remains (the list `SwitchFocus` arm is gone).
