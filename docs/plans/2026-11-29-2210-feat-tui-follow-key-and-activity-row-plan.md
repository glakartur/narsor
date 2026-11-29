---
title: TUI Follow Key on the List and Activity Row on Przebieg - Plan
type: feat
date: 2026-11-29
topic: tui-follow-key-and-activity-row
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# TUI Follow Key on the List and Activity Row on Przebieg - Plan

## Goal Capsule

- **Objective:** An operator of the `narsor` TUI can turn on the follow of a running task from the task list and stay on the list, with the details on the tab they chose. On *Rozmowa* and *Przebieg* they can see at the bottom of the tab whether the agent works and whether the tab follows, apart from the conversation text.
- **Means:** `f` on the list calls one detail-level "follow the running task" operation instead of opening the details (KTD1). *Rozmowa* and *Przebieg* reserve their bottom rows through one shared layout helper (KTD3), and *Przebieg* draws the existing activity row there (KTD4).
- **Product authority:** The request is the authority. In short: "`f` on the task list should only turn on the follow, without a jump to the task details and without a change of the selected tab. The follow and agent marker at the bottom of *Rozmowa* should also be on *Przebieg*. Add one blank line above the marker, because now it merges with the conversation." Active scope is the task screen of the `narsor` TUI. The Web UI and the *Dyrygent* tab are not active scope (A9, A10). The Product Contract wins on behavior; the KTDs win on mechanism.
- **Execution profile:** One pull request, on the branch of this plan. Four units: U1 (the `f` key), U2 (the bottom rows of *Rozmowa*), U3 (the activity row on *Przebieg*), U4 (help text and user documentation). No new crate, dependency, data format or API.
- **Stop conditions:** Stop and ask on the pull request when a change would alter `f` inside the details (R9), the words, glyphs or colours of the activity row, the *Dyrygent* tab, or the history's *Przebieg* beyond R7.
- **Who finishes:** `ce-work` builds U1–U4 on the branch of this plan and runs the Verification Contract.
- **Open blockers:** None. Each unclear point has a recorded assumption (A1–A16).

---

## Product Contract

Product Contract preservation: changed: Problem Frame — a factual correction only (*Przebieg* already shows its follow state in the tab rule, but not whether the agent works). Requirements unchanged. Planning adds A11–A16 under Planning Contract for points the requirements leave open.

### Summary

`f` on the task list turns on the follow of the selected running task and changes nothing else. The focus stays on the list and the details keep their tab. The activity row of *Rozmowa* (glyph, `agent pracuje` / `agent nie pracuje`, `śledzi` / `f włącz śledzenie`) also shows at the bottom of *Przebieg*. On both tabs one blank row separates the activity row from the content above it.

### Problem Frame

Today `f` on the list opens the details, moves the focus there and switches the tab to *Przebieg* (`src/tui/task_app/mod.rs`, `follow_selected`). An operator who watches a task on *Rozmowa*, or who wants to stay on the list, must go back by hand after each `f`. *Przebieg* has no activity row (`src/tui/task_app/tabs/progress.rs`, `render`). Only a small label on the tab rule (`↧ podąża [f]` / `· ręcznie [f]`, drawn in `src/tui/task_app/detail.rs`, `render_view`) says whether the timeline follows the running step, and nothing says whether the agent works. On *Rozmowa* the activity row sits directly under the last conversation line (`src/tui/task_app/tabs/conversation.rs`, `render`), so it reads as part of the conversation.

### Key Decisions

- **`f` on the list turns the follow on for both *Przebieg* and *Rozmowa* of the task, and does not toggle it.** With no tab switch, the follow must be on whichever of the two tabs the operator looks at. Governs R1, R2. (A1, A2)
- **The activity row on *Przebieg* is the same row as on *Rozmowa*.** Same words, glyph, colours and key hint; only the follow state it reports is the follow of *Przebieg*. Governs R5, R6. (A6, A7)
- **One blank row above the activity row on both tabs.** Governs R8. (A8)

### Requirements

**`f` on the task list**

- R1. When the operator presses `f` on the task list and the selected task is running, the follow of *Przebieg* (the selected step follows the running step) and the follow of *Rozmowa* (the newest step at its newest entry) of that task turn on. A follow that is already on stays on.
- R2. After `f` on the list, the focus stays on the list, the selected task stays selected, and the selected tab of the details does not change.
- R3. When the selected task is not running, `f` on the list changes nothing and the bar shows a warning, as today.
- R4. When `f` turns the follow on, the bar shows a short success notification that the follow of the task is on. (A4)

**Activity row on *Przebieg***

- R5. *Przebieg* of a task on the task screen shows the activity row in the last row of the tab, across the full width of the tab, with the same content and colours as on *Rozmowa*: the moving or standing glyph, `agent pracuje` or `agent nie pracuje` for the selected step, then `śledzi` while *Przebieg* follows, or the follow key and `włącz śledzenie` while it does not. The row is grey while the connection is lost.
- R6. The follow state that the row on *Przebieg* reports is the follow of *Przebieg*, and it changes as soon as the follow changes (`f` on the timeline, a manual move of the selection, `f` on the list).
- R7. *Przebieg* of a history entry (a closed run) shows no activity row. (A7)

**Blank row**

- R8. On *Rozmowa* and on *Przebieg* (R5), one blank row separates the activity row from the tab content above it. When the tab has too few rows for the content, the blank row and the activity row, the content gives up rows first. (A8)

**Unchanged and documentation**

- R9. `f` inside the details (on the *Przebieg* timeline, on *Rozmowa*, and on the other tabs) keeps its current behavior.
- R10. The help text of `f` on the list (`src/tui/keymap.rs`) and `docs/user/tui.md` (the list keys table and the key summary) describe the new behavior of `f` and the activity row on *Przebieg*.

### Acceptance Examples

- AE1. **Covers R1, R2, R4.** Given a running task selected on the list and the details on *Rozmowa* with follow off, when the operator presses `f`, the focus stays on the list, the details still show *Rozmowa*, its activity row says `śledzi`, and the bar shows the success notification. When the operator then opens *Przebieg*, its activity row also says `śledzi` and the running step is selected.
- AE2. **Covers R2.** Given a running task selected on the list and the details on *Info*, when the operator presses `f`, the details still show *Info*.
- AE3. **Covers R3.** Given a finished task selected on the list, when the operator presses `f`, the focus and the tab do not change, and the bar shows the warning that the task has no running step.
- AE4. **Covers R5, R6.** Given *Przebieg* of a running task with follow on, the last row of the tab reads `<glyph> agent pracuje · śledzi`. When the operator moves the selection to an older, finished step, the row reads `<glyph> agent nie pracuje · f włącz śledzenie`.
- AE5. **Covers R8.** Given *Rozmowa* or *Przebieg* with enough content to fill the tab, the row above the activity row is blank.
- AE6. **Covers R7.** Given *Przebieg* of a history entry, the tab shows no activity row.

### Scope Boundaries

- The activity row of *Dyrygent* (`dyrygent pracuje`) does not change (A9).
- The Web UI does not change (A10).
- `f` on *Zdarzenia*, *Dyrygent*, *Stan* and *Info* keeps its current behavior; `f` on the list does not turn on their follow (A5).
- The words, glyphs and colours of the activity row do not change.

### Assumptions

- **A1.** `f` on the list turns on the follow of both *Przebieg* and *Rozmowa*. Not taken: turn on only the follow of *Przebieg*, as today (the operator on *Rozmowa* would see no effect); turn on only the follow of the selected tab (an operator who opens the other tab next finds it not following, so the key means different things by tab).
- **A2.** `f` on the list turns the follow on and does not toggle it, as today. Not taken: a toggle (a second `f` would turn off a follow the operator cannot see from the list, and the request asks only to remove the jump).
- **A3.** A task that is not running keeps today's warning and no change. Not taken: turn the follow on anyway (there is nothing running to follow; the request does not touch this case).
- **A4.** A short success notification confirms the follow. Not taken: no notification (with the details on *Zdarzenia*, *Stan* or *Info*, or a narrow screen, `f` would have no visible effect, and the operator could not tell that the key worked).
- **A5.** `f` on the list does not turn on the follow of *Zdarzenia*, *Dyrygent*, *Stan* or *Info*. Not taken: turn on the follow of every tab (those tabs follow the end of a log, not the running step; the request is about the step follow and the old `f` touched only *Przebieg*).
- **A6.** On *Przebieg* the row spans the full tab width, under the timeline and the step content. Not taken: put it only under the step conversation on the right (the follow it reports belongs to the timeline, which is on the left).
- **A7.** *Przebieg* of a history entry shows no row. Not taken: show `agent nie pracuje` there (a closed run has nothing to follow and no `f` key, so the row would give a key that does not exist).
- **A8.** The blank row has no rule or other mark, and the content gives up rows first when the tab is short. Not taken: a horizontal rule (the request asks for one blank row); drop the blank row before the content shrinks (the row would merge with the conversation again on a short terminal).
- **A9.** *Dyrygent* is out of scope. Its row is a different marker (the conductor works, no follow state) and the request names *Rozmowa* and *Przebieg*. Not taken: add the blank row to *Dyrygent* too (not asked for; a separate small change if wanted).
- **A10.** The TUI only. The request names the TUI keys and tabs. Not taken: matching changes in the Web UI (the request does not mention it; a separate change if wanted).

### Sources

- `src/tui/task_app/mod.rs` — `follow_selected`: `f` on the list today.
- `src/tui/task_app/panel/app.rs` — `open_selected`: the focus change that `f` must no longer make.
- `src/tui/task_app/detail.rs` — `follow_running_step`, the module sketch of the details with the activity row.
- `src/tui/task_app/tabs/conversation.rs` — `activity_row`, `render`, `Conversation::follows`, `Conversation::agent_works`.
- `src/tui/task_app/tabs/progress.rs` — `render`, `Progress::follows`, `Progress::follow_running`, `Progress::is_paused`.
- `src/tui/task_app/tabs/activity.rs` — `activity_line`, shared by *Rozmowa* and *Dyrygent*.
- `src/tui/keymap.rs` — `Action::FollowTask`, the `f` binding of the list and its help text; `Context::HistoryAxis` has no `f`.
- `docs/user/tui.md` — the list keys table and the key summary.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **`f` on the list calls one detail-level operation and does not open the details.** `follow_selected` in `src/tui/task_app/mod.rs` keeps its running-task check and warning (R3), drops `open_selected` and the tab change, and calls a `TaskDetail` operation that turns on both follows (R1). The operation replaces `follow_running_step` in `src/tui/task_app/detail.rs`, which has only this caller. Without `open_selected`, the focus, `panel_focus`, `details_opened` and the answer panel stay as they are (R2, A15). Governs R1–R3.
- KTD2. **The follow of *Rozmowa* gets a set-on operation, and the conversation is put together again.** `Conversation` has only `toggle_follow` today. A new method sets `follow = true` and is a no-op when the follow is on. The detail operation then calls `rebuild_conversation`, the same step that `f` on *Rozmowa* takes, so the selection moves to the newest step and its reader goes to the end. It rebuilds only when `Conversation::is_built` is true: an unbuilt conversation is built by `sync_detail` later, and its first build already follows. A rebuild before the timeline is read would mark an empty conversation as built and stop `sync_detail` from building it (`detail.rs`, the `DetailTab::Conversation` arm). *Przebieg* reuses `Progress::follow_running`, which already sets the follow on and selects the running step. Governs R1.
- KTD3. **One layout helper reserves the bottom rows of a tab, bottom-up.** A function in `src/tui/task_app/tabs/activity.rs` takes the tab area and returns the activity row's area, the content area, and leaves one blank row between them. Rows go first to the activity row, then to the blank row, then to the content (R8, A12). *Rozmowa* (`conversation::render`) and *Przebieg* (`progress::render`) both call it. One helper keeps the two tabs from drifting apart. *Dyrygent* does not call it (A9). Governs R5, R8.
- KTD4. **The row on *Przebieg* reuses `activity_line`, and `progress::render` draws it.** `progress::render` already knows `closed_run` and is the only caller that needs the row. It reserves the rows with KTD3 before the failure line and before the empty-timeline branch, so the row also shows while the timeline loads (A11). The words are those of `conversation::activity_row`: works from a new `Progress` method that reads the raw status of the selected step, as `Conversation::agent_works` does (A13), follow from `Progress::follows`, the key from `key_of(Stack::layered(Context::Axis, Context::Details), Action::Follow)` at both focus levels of the tab (inside the step's conversation `f` does nothing, but `Esc` goes back to the axis where it works), role `Live` or `Attention`, grey when stale. The `glyph: &str` parameter becomes `Glyphs`, because the row needs the standing glyph too. `detail.rs` already holds both glyphs in `ViewOptions`. The words are not shared through a new function: the two rows differ in where the follow state and the key come from, and two short functions read more simply than one with a source parameter. Governs R5–R7.
- KTD5. **The success notification uses the existing notifier.** `follow_selected` calls `self.notify(Severity::Success, …)` after it turns the follow on (R4, A14). The notifier already replaces and expires notifications. Governs R4.
- KTD6. **The glyph moves on *Przebieg* through the existing animation tick.** `advance_animation` (`background.rs`) moves the frame only while `activity_moves` (`detail.rs`) is true, and that function knows only *Rozmowa* and *Dyrygent*. It gets a `DetailTab::Progress` arm that calls the same `Progress` method as the row (KTD4). Without this arm the glyph would stand still while the agent works. Governs R5.
- KTD7. **The follow label leaves the tab rule of *Przebieg*.** `render_view` in `detail.rs` stops passing the `↧ podąża [f]` / `· ręcznie [f]` label to `rule_line`, so the rule under the tabs is plain on every tab (A16). The activity row reports the follow state instead, as it already does on *Rozmowa*. Governs R5.

### High-Level Technical Design

The bottom of *Rozmowa* and *Przebieg* after the change (KTD3). Directional sketch of rows, not exact text:

```text
row h-3   … the last line of the content (conversation, or timeline and step) …
row h-2   (blank)
row h-1   ⠋ agent pracuje · śledzi
```

Rows for a tab of height `h` (KTD3, A12):

| `h` | Content | Blank row | Activity row |
|---|---|---|---|
| 0 | 0 | no | no |
| 1 | 0 | no | yes |
| 2 | 0 | yes | yes |
| 3 or more | `h − 2` | yes | yes |

### Assumptions

These are planning bets that the requirements leave open. Each has its own resolved `[A<n>]` thread on the pull request.

- A11. *Przebieg* shows the activity row whenever it shows the timeline area: also while the timeline loads, when it has no steps yet, and under a failed-read line. It shows no row when the tab shows the not-started message of a queued task, as *Rozmowa* does today: that message replaces the content of every tab (`render_view` in `detail.rs`), so R5's "same as on *Rozmowa*" gives no row there. Not taken: a row only when steps exist (the tab would change height when the first step arrives, and *Rozmowa* already shows its row while it loads); a row on a queued task too (it would show a follow key for a task with nothing to follow, the reason of A7).
- A12. The bottom-up order of R8 also holds for very short tabs: a tab of one row shows only the activity row, and a tab of two rows shows the blank row and the activity row. Today *Rozmowa* shows only content below two rows. Not taken: keep that threshold (the activity row would go before the content, against R8). In practice the TUI's minimum screen size keeps tabs taller than this.
- A13. "agent pracuje" on *Przebieg* reads the raw status of the selected step, as *Rozmowa* does, so the two rows always agree for the same step (Key Decision: the same row as on *Rozmowa*). Not taken: the status after the gate overlay (`tabs/gate.rs`, `overlay`), which shows a gate step as failed while an entry script failed (the row would agree with the `✗` glyph on the axis but disagree with *Rozmowa* for the same step).
- A14. The success notification reads `follow: on — Przebieg and Rozmowa follow the running step`, in English like the existing warning `follow: the task has no running step`. Not taken: Polish words (the two notifications of one key would be in two languages).
- A15. `f` on the list does not mark the details as opened and does not unfold the answer panel. `open_selected` did both. Not taken: keep those side effects (they belong to opening the details, which R2 removes; a running task has a runner, so its reads do not wait for the open mark).
- A16. The follow label on the tab rule of *Przebieg* (`↧ podąża [f]` / `· ręcznie [f]`) goes away, because the activity row now reports the same follow state. This follows the precedent of *Rozmowa*, whose rule label left when it got its activity row (`docs/plans/2026-11-28-1718-feat-multi-chat-conductor-plan.md`, R13). Not taken: keep the label (the tab would show one follow state twice, in two different words).

### Implementation Constraints

- `f` inside the details keeps its code path: `on_axis_action` and `on_conversation_action` in `detail.rs` keep calling the toggles (R9).
- The mouse areas that `progress::render` and `conversation::render` record (`progress.drawn`, `conversation.window`) must cover only the content area, not the blank or the activity row, so a click on the row selects nothing.
- `tests/integration/tui_render.rs` and `tests/integration/tui_mouse.rs` place content by row. Tests that count rows of a filled *Rozmowa* or *Przebieg* may need one row less of content; change the expected numbers, not the behavior they check.

---

## Implementation Units

### U1. `f` on the list turns on both follows and stays on the list

- **Goal:** `f` on the list turns on the follow of *Przebieg* and *Rozmowa* of the running task, keeps the focus and the tab, and confirms with a notification.
- **Requirements:** R1, R2, R3, R4, R9; AE1, AE2, AE3; A1–A4, A14, A15.
- **Dependencies:** None.
- **Files:**
  - `src/tui/task_app/mod.rs` (modify: `follow_selected` and its doc comment)
  - `src/tui/task_app/detail.rs` (modify: replace `follow_running_step` with the operation of KTD1)
  - `src/tui/task_app/tabs/conversation.rs` (modify: add the set-on method of KTD2)
  - `tests/integration/tui_state.rs` (modify: the `following` module)
- **Approach:**
  1. In `follow_selected`, keep the early return and warning for a task that is not running (R3).
  2. Remove `open_selected()` and `self.detail.tab = DetailTab::Progress`.
  3. Call the new detail operation on `self.detail.view_mut(&id)`. It calls `progress.follow_running()`, the new `Conversation` set-on method, then `rebuild_conversation` when the conversation is built (KTD1, KTD2).
  4. Notify with `Severity::Success` and the text of A14 (KTD5).
- **Patterns to follow:** `Progress::follow_running` (set, not toggle). `on_conversation_action` for the rebuild after a follow change. `toggle_mouse` for a success notification.
- **Test scenarios:** all in the `following` module of `tests/integration/tui_state.rs`. They drive the real `TaskApp` with key events and read the state through `app.detail()` and `app.notifier()`. They catch focus, tab, follow state and notification. They do not catch what is drawn.
  - Covers AE1, AE2. Replace `f_opens_a_running_task_on_progress_with_the_follow_on_even_after_it_was_turned_off` with a table-driven test over the details tab (*Rozmowa*, *Info*, *Przebieg*). Given a running task selected on the list with both follows turned off before, when `f` is pressed: the focus is `Focus::List`, the tab is unchanged, `progress().follows()` and `conversation().follows()` are true, and the latest notification is `Severity::Success`. A second `f` leaves both follows on (the list's `f` sets and never toggles).
  - Covers AE1 (second half). With a timeline read in which a step runs and the *Przebieg* selection moved by hand to an older step, `f` on the list makes `progress().selected_label()` the running step's label.
  - `f` on a running task whose details were never read: both follows are on, and once the timeline and attempts are read, *Rozmowa* shows the newest step (KTD2 guard).
  - Covers AE3. Keep `f_on_a_task_with_no_running_step_warns_and_opens_nothing` as it is. It already checks the focus, the tab and the warning.
  - R9 regression: the existing timeline tests that toggle the follow with `f` on the axis (around `tests/integration/tui_state.rs:3267`) keep passing unchanged.
- **Verification:** The `following` tests pass. No test or code path still expects `f` on the list to open the details.

### U2. One blank row above the activity row of *Rozmowa*

- **Goal:** *Rozmowa* reserves its bottom rows through the shared helper, so one blank row separates the activity row from the conversation.
- **Requirements:** R8; AE5; A8, A12.
- **Dependencies:** None.
- **Files:**
  - `src/tui/task_app/tabs/activity.rs` (modify: add the layout helper of KTD3 and its unit test; update the module doc)
  - `src/tui/task_app/tabs/conversation.rs` (modify: `render` uses the helper)
  - `tests/integration/tui_render.rs` (modify: the *Rozmowa* activity-row tests near `a_running_step_moves_the_activity_row_which_says_how_to_follow_again`)
- **Approach:**
  1. Add the helper per KTD3 and the table in High-Level Technical Design.
  2. In `conversation::render`, replace the `area.height >= 2` branch with the helper. Draw `activity_row` in the row it returns. Draw the notes and the conversation in the content area it returns.
  3. Leave the blank row undrawn: the frame is cleared each draw, so the row stays blank.
- **Patterns to follow:** `render_notes` returns the area left under the rows it took. `under_strip` in `detail.rs` splits a tab area by rows.
- **Test scenarios:**
  - The helper, table-driven over heights 0, 1, 2, 3 and 20, in `activity.rs`: the activity row, blank row and content heights match the table in High-Level Technical Design, and the three areas do not overlap. This unit test catches the R8 order at sizes the full screen cannot reach. It does not catch which tabs use the helper.
  - Covers AE5 (*Rozmowa*). In `tests/integration/tui_render.rs`, with `conversation_of_two_steps` and a conversation long enough to fill the tab, the row directly above the activity row is blank, and the row above that holds conversation text.
  - The existing `a_running_step_moves_the_activity_row_which_says_how_to_follow_again` and `a_step_that_does_not_run_stands_still_in_colour` keep passing.
- **Verification:** The new and existing *Rozmowa* render tests pass. *Dyrygent* render tests are unchanged (A9).

### U3. The activity row on *Przebieg*

- **Goal:** *Przebieg* of a task shows the activity row at its bottom, across the full width, with the follow state of *Przebieg*. The history's *Przebieg* shows no row.
- **Requirements:** R5, R6, R7, R8; AE4, AE5, AE6; A6, A7, A11, A13, A16; KTD4, KTD6, KTD7.
- **Dependencies:** U2 (the layout helper).
- **Files:**
  - `src/tui/task_app/tabs/progress.rs` (modify: `render` and its doc comment, the row function of KTD4, the module doc)
  - `src/tui/task_app/detail.rs` (modify: the `progress::render` call passes `Glyphs`; `activity_moves` gets the *Przebieg* arm of KTD6; `render_view` drops the rule label of KTD7; the module sketch shows the blank row)
  - `tests/integration/tui_render.rs` (modify: add *Przebieg* activity-row tests next to the existing *Przebieg* render tests that call `set_tab(DetailTab::Progress)`)
- **Approach:**
  1. Change the `glyph: &str` parameter of `progress::render` to `Glyphs`. Pass `glyphs.moving` where the function uses the moving glyph today.
  2. At the top of `render`, when `closed_run` is false, reserve the rows with the KTD3 helper. Draw the row there. Give the rest of the function the content area (A11). When `closed_run` is true, use the whole area as today (R7).
  3. Add the `Progress` method of KTD4: whether the selected step works, from its raw status (A13).
  4. Build the row per KTD4 with that method.
  5. Add the `DetailTab::Progress` arm to `activity_moves` (KTD6).
  6. Keep `progress.drawn` inside the content area (Implementation Constraints).
  7. In `render_view`, drop the follow label from the tab rule (KTD7).
- **Patterns to follow:** `conversation::activity_row` for the words, roles and key lookup. `Conversation::agent_works` for the works method.
- **Test scenarios:** all in `tests/integration/tui_render.rs`. They draw the real `TaskApp` into a `TestBackend` buffer. They catch the row's text, place and colour. They do not catch the glyph animation timing beyond one tick.
  - Covers AE4, R6. Table-driven over key sequences on *Przebieg* of a running task with a running and a finished step:
    - no keys: the last row of the tab reads `agent pracuje · śledzi` in the `Live` colour, and the glyph moves after `advance_animation` (KTD6);
    - `j` to the finished step: `agent nie pracuje · f włącz śledzenie` in the `Attention` colour, with the standing glyph `⠿`;
    - `j` then `f`: `agent pracuje · śledzi` again;
    - connection lost: the row is in the `Done` (grey) colour.
  - Covers AE5 (*Przebieg*). The row directly above the activity row is blank across the full width, under the axis and under the step content. The activity row starts at the axis's left column (A6). The tab rule has no `podąża` or `ręcznie` label (A16).
  - A11. Before the timeline is read (`wczytuję przebieg…`), the activity row is on the last row of the tab.
  - Covers AE6. On the history's *Przebieg* of an archived run, the screen has no `agent ` text, and `rozmowa usunięta przy archiwizacji` is still shown.
- **Verification:** The new *Przebieg* tests pass. The existing *Przebieg*, history and mouse tests pass, with row counts changed only where Implementation Constraints allows.

### U4. Help text and user documentation

- **Goal:** The help of `f` on the list and `docs/user/tui.md` describe the new `f` and the activity row on *Przebieg*.
- **Requirements:** R10.
- **Dependencies:** U1, U3 (the text describes what they build).
- **Files:**
  - `src/tui/keymap.rs` (modify: the doc comment of `Action::FollowTask` and the help text of the list's `f` binding)
  - `docs/user/tui.md` (modify: the list keys table row of `f`, the key summary row "List", the *Przebieg* part of the tabs paragraph)
- **Approach:**
  1. Help text: `f` turns on the follow of the running task's *Przebieg* and *Rozmowa* and stays on the list. Keep it short, as the other list help texts are.
  2. List keys table: the same meaning, plus "a task with no running step changes nothing and the bar says so".
  3. Key summary: keep `f follow progress` or change it to `f follow` to match the help label; do not change the other entries.
  4. Tabs paragraph: say that *Przebieg* has the same activity row as *Rozmowa*, which reports the follow of the step list, and that one blank row separates the row from the content on both tabs. Say that the history's *Przebieg* has no row. Remove any mention of a follow label on the tab rule of *Przebieg*, if the text has one (A16).
- **Patterns to follow:** The current sentence style of `docs/user/tui.md` and the English help texts of the list bindings in `keymap.rs`.
- **Test scenarios:** Test expectation: none -- text only; U1 and U3 prove the behavior. If a keymap test compares help texts, update its expected string.
- **Verification:** `grep -n "opens the selected running task\|open the running task on Przebieg" docs/user/tui.md src/tui/keymap.rs` finds nothing.

---

## Verification Contract

| Gate | Command | Proves |
|---|---|---|
| Build | `cargo build --workspace --bins` | The binaries build. |
| Focused tests | `cargo test --test integration following` and `cargo test --test integration activity` | U1–U3 behavior (R1–R8, AE1–AE6). |
| Unit test | `cargo test --lib activity` | The KTD3 helper's row order (R8, A12). |
| Full suite | `cargo test --workspace --locked` | No regression elsewhere, R9 included. This is what CI runs. |
| Lint | `cargo clippy --workspace --all-targets` | The new code follows the workspace lints. |

No `#[ignore]`d test is needed: the change does not start processes or call `claude`. The integration tests build as one target, `integration` (`tests/integration/main.rs`). The exact test-name filters above may need adjusting to the names the implementer chooses.

---

## Definition of Done

- U1: `f` on the list keeps the focus and the tab, turns on both follows of a running task, and shows the success notification. A task that is not running gives the warning, as before.
- U2: *Rozmowa* has one blank row above its activity row, and the shared helper follows the row order of KTD3.
- U3: *Przebieg* of a task shows the activity row with its own follow state, its tab rule has no follow label, and the history's *Przebieg* shows none.
- U4: the help text and `docs/user/tui.md` describe the new `f` and the row on *Przebieg*.
- All Verification Contract gates pass. The diff holds no code from abandoned attempts, and no doc comment still says that `f` on the list opens the details.
