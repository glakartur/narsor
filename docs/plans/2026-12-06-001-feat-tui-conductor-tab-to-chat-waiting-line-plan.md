---
title: "feat: Conductor tab — Tab into the chat box, one waiting line instead of the panel"
type: feat
status: active
date: 2026-12-06
origin: docs/brainstorms/2026-12-06-conductor-tab-tab-to-chat-and-waiting-line-requirements.md
---

# feat: Conductor tab — Tab into the chat box, one waiting line instead of the panel

## Summary

On the TUI *Conductor* tab, `Tab` / `Shift+Tab` opens and leaves the chat
box (the `c` key goes away), the answer panel never expands or takes the
focus, and a single collapsed line says who waits, for what, and that the
answer is given on *Progress*. `Enter` and `.` from the list switch to
*Progress* when they need the panel.

---

## Problem Frame

The *Conductor* tab uses `c` to start writing while *Progress* and
*Conversation* use `Tab`; the answer panel competes with the chat box for
space and for `Tab`; and the collapsed panel (`[TAB] answer`) does not say
who waits or for what (see origin:
docs/brainstorms/2026-12-06-conductor-tab-tab-to-chat-and-waiting-line-requirements.md).

---

## Requirements

Carried from the origin document, unchanged:

- R1. `Tab` / `Shift+Tab` in the *Conductor* tab content opens the chat box with the focus, when the conductor can be written to.
- R2. In the chat box, `Tab` / `Shift+Tab` leaves the box; the text stays as a draft.
- R3. `Esc` in the box leaves it and keeps the text; `Esc` outside goes back to the list.
- R4. `c` no longer opens the box; the key line and help (`?`) name `Tab`.
- R5. `Enter` on the tab still expands / collapses the selected chat entry.
- R6. When the conductor cannot be written to, `Tab` does not open the box and says why.
- R7. The answer panel is never expanded and never takes the focus on the tab; `Tab` in the chat box no longer moves into the panel.
- R8. When the task waits, one collapsed line names who waits and for what (eight wordings, below).
- R9. The line shows the state of the wait, its age, `n/m` when more than one thing waits, and that the answer is given on *Progress*.
- R10. No line when nothing waits, even with server forms or a kept draft.
- R11. The line follows the waits as they change, without a key press.
- R12. `Enter` on the list with *Conductor* selected opens *Progress* with the panel expanded and focused when the task waits; otherwise it opens *Conductor*.
- R13. `.` with *Conductor* selected switches to *Progress* and opens the *Action* form there.

Acceptance examples AE1–AE5 of the origin are carried into the test
scenarios below.

---

## Scope Boundaries

- No change to the keys of other tabs, or to the answer panel itself on *Progress* and *Conversation*.
- No answering of a wait on the *Conductor* tab.
- No status line for a working agent on the *Conductor* tab when nothing waits.
- No change to the web UI or the CLI.

### Deferred to Follow-Up Work

- Moving the other *Conductor*-only keys (`u`, `m`, `←` / `→`) from the shared `Details` / `Reading` contexts into the new *Conductor* layer. They work as they are; moving them is a clean-up, not part of this change.

---

## Context & Research

### Relevant Code and Patterns

- `src/tui/task_app/tabs/conductor.rs` — the tab: `Conductor` state, the composer (`begin_compose` / `end_compose`), `key_line`, `render`, and `TaskApp::on_conductor_action` (handles `Action::Compose` and the "not ready" notice through `selected_conductor_task`).
- `src/tui/task_app/mod.rs` — `key_context()` (stack per place), `detail_keys()` (layer per tab), the key dispatch: today `Tab` in the chat box calls `focus_panel()`; `Action::SwitchFocus` in details calls `focus_panel()`; `shift_tab()` changes the tab.
- `src/tui/task_app/panel/app.rs` — `panel_focused()`, `open_selected()` (list `Enter`), `open_exit_choice()` (`.`), `focus_panel()`, `sync_waiting()` (keeps every panel in line with `task.attention`; called after list reads and events, which gives R11).
- `src/tui/task_app/panel/state.rs` — `WaitingPanel` and its `Entry` (attention item, `kind_word()`, `glyph()`, `role()`, `Model::Missing` when the content has not arrived), `preferred_height()`, `render()` (today draws `[TAB] answer` when collapsed with forms).
- `src/tui/task_app/detail.rs` — `render_view()` asks `waiting.preferred_height()` for the panel room and draws `waiting.render()` into `parts.panel` for every tab; the recorded `Panel::Answer` area feeds mouse clicks.
- `src/tui/task_app/mouse.rs` — `answer_mouse()` focuses the panel on a click in the `Panel::Answer` area.
- `src/tui/keymap.rs` — `Context`, `Stack::LAYERED`, `BINDINGS` (`c` → `Action::Compose` in `Details`; `Tab` / `Shift+Tab` → `SwitchFocus` in `Details`), `MORE_KEYS_ALLOWED`, `check_consistency` (forbids a layer shadowing its base, with an explicit exception for `AgentConversation` / `StepConversation` over `Details`), `help_entries_in`, `tab_of`.
- `src/tui/chat.rs` — `TAB_KEYS` (the stack the *Conductor* key line reads), used also for the undo hint.
- `src/tui/task_app/help.rs` — `place_name()` names the help place per layer.
- Tests: `tests/integration/tui_state.rs` (key map rows, the U12 *Conductor* module), `tests/integration/tui_render.rs` (the *Conductor* render tests press `c` today, around the conductor module).
- User docs: `docs/user/tui.md` (key tables), `docs/user/conductor.md` (mentions `c`).

### Institutional Learnings

- Keys come from the key map, never hard-coded in drawn text: the key line and help read `key_of` / `help_entries` (pattern of `key_line` and the 2026-11-28 keys plan).
- All person-facing text is English (AGENTS.md); the waiting-line wordings below are final.

### External References

None needed: the change follows strong local patterns (layers over `Details`, the panel's own collapsed line).

---

## Key Technical Decisions

- **A dedicated `Context::Conductor` layer over `Details`** (resolves origin question on R4). It binds `Tab` and `Shift+Tab` to `Action::Compose`, so the key line, the bar and help list `Tab` from the key map. Its scopes include `Reading`, as `AgentConversation` does, so every reading key keeps working. `check_consistency` gets the same refinement exception it has for `AgentConversation` over `Details`, and `MORE_KEYS_ALLOWED` lists `Compose` with `Tab` / `Shift+Tab` as the two directions of one key. The `c` row is removed. `TAB_KEYS` becomes this stack.
- **Help needs no change for shadowed rows.** The `?` window reads `keymap::help_content_in`, which already leaves out a row whose key an earlier scope binds, so the *Conductor* help lists `Tab` only for writing. `help_entries_in` (the modal bars) is not touched.
- **The line keys on the task's waits, not on the server's forms** (resolves origin question on R8). The source is the panel's entries, which `sync_waiting` keeps equal to `task.attention`; forms (message to a working agent, choice of exit) never produce a line (R10). The shown wait and `n/m` follow the panel's current entry, so the line names the same wait *Progress* would open on. A wait whose model is `Model::Missing`, or of kind `Unrecognized`, gets the generic wording.
- **The panel cannot be focused on *Conductor*.** The routes that set `panel_focus` today are `open_selected` (list `Enter`), `focus_panel` (`Tab` / `SwitchFocus`, `Tab` in the chat box) and `answer_mouse` (a click in the panel area); each is guarded on *Conductor*. `panel_focused()` also returns false while the tab is *Conductor*, as a safety net: a `panel_focus` left set on *Progress* never routes keys to the panel on *Conductor*, and comes back when the operator returns to *Progress*. A click on the waiting line does nothing.
- **`Enter` / `.` from the list switch to *Progress* only when they need the panel.** `open_selected` switches when the task has a wait (`task.attention` not empty); a released draft or offered forms alone leave the operator on *Conductor* (consistent with R10). `open_exit_choice` switches when on *Conductor*, because the *Action* form only exists in the panel; if the form cannot be shown, the tab returns to *Conductor*.

### Waiting-line wordings (R8, R9)

| Wait | Text |
|---|---|
| `Question` | The agent waits for your answer |
| `Approval` | The agent waits for your approval |
| `EntryLimit` | The workflow waits for your decision on the entry limit |
| `Problem` | The workflow waits for your reaction to a problem |
| `FailedStep` | The workflow waits for your reaction to a failed step |
| `ConductorProposal` | The conductor waits for your decision on its proposal |
| `ProvisioningFailed` | The task waits for you: provisioning failed |
| `Unrecognized`, or content not arrived | The task waits for you |

Line shape: `<glyph> <text> · <state> · <age>[ · n/m] · answer on Progress`, where the glyph and colour are the entry's own (`?` / `!`), the state part is left out when the wait has no state, and the line fits the width by dropping parts in this order: `n/m`, then the age, then the state, then `answer on Progress`; if the glyph and text alone do not fit, the text is cut with `…`.

---

## Implementation Units

### U1. The *Conductor* key layer: `Tab` writes, `c` goes away

**Goal:** `Tab` / `Shift+Tab` mean "write" on the *Conductor* tab content, from the key map; help and the key line say so.

**Requirements:** R1, R4, R6

**Dependencies:** none

**Files:**
- Modify: `src/tui/keymap.rs`
- Modify: `src/tui/chat.rs`
- Modify: `src/tui/task_app/mod.rs`
- Modify: `src/tui/task_app/help.rs`
- Test: `tests/integration/tui_state.rs`
- Test: `tests/integration/tui_render.rs`

**Approach:**
- Add `Context::Conductor` (a layer; name "conductor"), add it to `Context::ALL` and `Stack::LAYERED` over `Details`; its scopes are `[Conductor, Reading, Details, Global]`.
- Bind `Tab` and `Shift+Tab` in it to `Action::Compose` with the description "write to the conductor (Enter sends, Ctrl+J new line, Tab or Esc ends)"; remove the `c` row.
- Extend the `check_consistency` exception and `MORE_KEYS_ALLOWED` as described in Key Technical Decisions.
- `detail_keys` maps `DetailTab::Conductor` to the new layer; `TAB_KEYS` becomes `Stack::layered(Context::Conductor, Context::Details)`; `place_name` names it "Conductor".
- Extend `Stack::scopes()` so the `Reading` scope is inserted under the layer for `Context::Conductor` as for `AgentConversation`, and add `Conductor` to `Context::is_layer()`. Without this the tab loses `Esc`, the arrows, `Enter` and `←` / `→`.
- Help needs no change: `help_content_in` already hides unreached rows.
- The existing dispatch arm for `Action::Compose` already routes to `on_conductor_action`, which refuses with a reason when the conductor is not ready (R6).

**Patterns to follow:** the `AgentConversation` layer (scopes, consistency exception, help name).

**Test scenarios:**
- Happy path: the key map passes `check_consistency`; in the *Conductor* stack, `Tab` and `Shift+Tab` look up to `Compose`; in the plain `Details` stack and the `Reading` stack, they still look up to `SwitchFocus`. Covers AE1 (key part).
- Edge: `c` looks up to nothing in the *Conductor* stack.
- Happy path: `keymap::help_content` for the *Conductor* stack (tab keys of *Conductor*) lists `Tab/Shift+Tab` for writing and does not list "switch focus between the details and the answer panel".
- Error path: with the conductor not loaded (`Standing::Loading`) on the *Conductor* tab, `Tab` does not open the box and the bar says "the conductor state is not loaded yet".
- Update existing tests that press `c` (in `tests/integration/tui_render.rs`) to press `Tab`, and the key-row expectations in `tests/integration/tui_state.rs`.

**Verification:** the key line on the tab reads `Tab write · …`; `?` on the tab lists `Tab/Shift+Tab`; no consistency error.

---

### U2. The chat box keys and a panel that never takes the focus on *Conductor*

**Goal:** `Tab` leaves the chat box keeping the draft; the answer panel cannot be focused or expanded on the tab by any route.

**Requirements:** R2, R3, R5, R7

**Dependencies:** U1

**Files:**
- Modify: `src/tui/task_app/mod.rs`
- Modify: `src/tui/task_app/panel/app.rs`
- Modify: `src/tui/task_app/mouse.rs`
- Modify: `src/tui/task_app/tabs/conductor.rs`
- Test: `tests/integration/tui_state.rs`

**Approach:**
- In the key dispatch, `Tab` / `Shift+Tab` in the chat box (when not confirming) calls `end_compose` instead of `focus_panel`. `Esc` already ends the compose through `ChooserAction::Cancel`.
- `panel_focused()` is false while `detail.tab == DetailTab::Conductor`.
- `focus_panel` does nothing on *Conductor*; `answer_mouse` ignores clicks while the tab is *Conductor*; `open_selected` on *Conductor* never expands or focuses the panel (U4 adds the switch to *Progress* when the task waits).
- Text: the composer description says proposals are answered on *Progress* (not "in the Waiting for you panel"); the key line in the box names the key that ends typing from the `Form` stack as today plus `Tab`; update the module docs of `conductor.rs` (`c` → `Tab`, the panel → the waiting line).

**Test scenarios:**
- Covers AE1. On a ready *Conductor* tab: `Tab` opens the box with the focus; typing "hi" and `Tab` leaves the box, the draft is "hi" and the tab shows its `✎ draft:` line above the key line (the chat box's own draft line, not the waiting line); `Shift+Tab` behaves the same.
- Happy path: `Esc` in the box leaves it with the text kept; a second `Esc` goes back to the list (R3).
- Covers AE2. With a long entry selected and the box closed, `Enter` expands the entry and does not open the box.
- Edge (R7): with a task that waits, `Tab` in the box ends the compose and does not focus the panel; a click on the waiting line does not focus the panel; list `Enter` on *Conductor* for a task that offers only forms (no wait) opens the details with no panel focus and the panel not expanded.

**Verification:** no route (key, tab switch, click) gives the panel the focus while *Conductor* is shown.

---

### U3. The waiting line

**Goal:** In place of the panel, the *Conductor* tab shows one line naming who waits and for what, or nothing.

**Requirements:** R7, R8, R9, R10, R11

**Dependencies:** U2

**Files:**
- Modify: `src/tui/task_app/panel/state.rs`
- Modify: `src/tui/task_app/detail.rs`
- Test: `src/tui/task_app/panel/state.rs` (unit tests module, table-driven text)
- Test: `tests/integration/tui_render.rs`

**Approach:**
- `WaitingPanel` exposes a summary of the wait it would show: kind, state, since, whether its content is missing, the 1-based index and the count of waits. `None` when it has no entries (forms, drafts and released drafts do not count — R10).
- A pure function turns the summary, the server's now and a width into the line text per the wordings table; the glyph and role come from the entry.
- In `render_view`, only the `None` arm of the `panel_height` match and the `waiting.render` draw branch change on *Conductor*: 1 row when the summary exists, 0 otherwise, and the line drawn into `parts.panel`. The in-details action menu (`actions` branch) keeps priority on every tab, so `.` on *Conductor* still shows it.
- The age uses the panel's own `short_age` against the server's now (`task.as_of`), as the panel heading does, so it refreshes with the same redraws.
- R11 needs no new code: `sync_waiting` already rebuilds entries on list reads and events, and the line is read on each draw.

**Test scenarios:**
- Happy path, table-driven: each of the eight wait kinds (and a `Question` whose content is missing) produces its wording from the table.
- Covers AE3. A `Question` of step `review` asked 2 minutes ago renders a line containing "The agent waits for your answer · review · 2m · answer on Progress" (after the `?` glyph) at the bottom of the tab, and `Tab` in the tab content opens the chat box, not the panel.
- Edge: two waits render `1/2`; a wait without a state leaves the state part out; at narrow widths the parts drop in the stated order (table-driven over widths).
- Covers AE4. A working agent with only the message-to-agent form offered (no attention) shows no line, and the chat keeps the room.
- Integration (R11): after a list read in which the wait goes away, the next draw shows no line; after one in which the kind changes, the line text changes.

**Verification:** the render tests show the line and its absence; *Progress* and *Conversation* still draw the full panel.

---

### U4. `Enter` and `.` from the list switch to *Progress*

**Goal:** The two "answer now" routes from the list land where the panel can open.

**Requirements:** R12, R13

**Dependencies:** U2

**Files:**
- Modify: `src/tui/task_app/panel/app.rs`
- Test: `tests/integration/tui_state.rs`

**Approach:**
- `open_selected`: when the tab is *Conductor* and the task has a wait (`task.attention` not empty), switch the tab to *Progress* first, then continue as today (expand and focus). Without a wait, open the details on *Conductor* with the keys in the content.
- `open_exit_choice` (reached from `.` → the action menu → *Choose the exit*): when the tab is *Conductor*, switch to *Progress* first, then continue as today; when the *Action* form cannot be shown (the "no longer available" path), the tab goes back to *Conductor* with the same notice.
- Use the same tab switch as `shift_tab` would for *Progress* (`set_tab` and `back_to_axis`).

**Test scenarios:**
- Covers AE5. *Conductor* selected, the task waits for an answer: `Enter` on the list opens *Progress* with the panel expanded and focused.
- Edge: *Conductor* selected, nothing waits but the server offers the message-to-agent form: `Enter` opens the details on *Conductor*, keys in the content, no panel focus.
- Happy path: *Conductor* selected, a task whose step offers *Choose the exit*: `.` opens the action menu; choosing *Choose the exit* switches to *Progress* and shows the *Action* form focused.

**Verification:** both routes end on *Progress* with the panel focused; the tab stays *Conductor* when nothing waits.

---

### U5. User documentation

**Goal:** The user docs describe `Tab` and the waiting line.

**Requirements:** R4, R8

**Dependencies:** U1–U4

**Files:**
- Modify: `docs/user/tui.md`
- Modify: `docs/user/conductor.md`

**Approach:** replace `c` with `Tab` in the key tables and the chat sentence; add one sentence that the *Conductor* tab shows a waiting line and the answer is given on *Progress*.

**Test expectation:** none -- documentation only.

**Verification:** no mention of `c` as the write key for the conductor remains in `docs/user/`.

---

## System-Wide Impact

- **Interaction graph:** the key map consistency check, help, and the bar all read the new layer; the panel focus guard touches every path that sets the tab.
- **State lifecycle risks:** leaving the panel on entering *Conductor* must keep drafts (`waiting.leave()` keeps them; `sync_draft` keeps the app-level draft map).
- **Unchanged invariants:** the panel on *Progress* and *Conversation*, the web UI, the CLI and the protocol are not touched.

---

## Risks & Dependencies

| Risk | Mitigation |
|---|---|
| A path that sets the tab is missed and the panel keeps the focus on *Conductor* | `panel_focused()` itself is false on *Conductor*, so a missed path cannot route keys to the panel |
| Render tests that press `c` | Updated in U1 |

---

## Sources & References

- **Origin document:** docs/brainstorms/2026-12-06-conductor-tab-tab-to-chat-and-waiting-line-requirements.md
- Related plan: docs/plans/2026-12-05-0103-feat-tui-exit-choice-in-answer-panel-plan.md (the `.` exit choice)
