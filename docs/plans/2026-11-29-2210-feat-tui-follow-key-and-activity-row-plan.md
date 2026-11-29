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
- **Product authority:** The request is the authority. In short: "`f` on the task list should only turn on the follow, without a jump to the task details and without a change of the selected tab. The follow and agent marker at the bottom of *Rozmowa* should also be on *Przebieg*. Add one blank line above the marker, because now it merges with the conversation." Active scope is the task screen of the `narsor` TUI. The Web UI and the *Dyrygent* tab are not active scope (A9, A10).
- **Open blockers:** None. Each unclear point has a recorded assumption (A1–A10).

---

## Product Contract

### Summary

`f` on the task list turns on the follow of the selected running task and changes nothing else. The focus stays on the list and the details keep their tab. The activity row of *Rozmowa* (glyph, `agent pracuje` / `agent nie pracuje`, `śledzi` / `f włącz śledzenie`) also shows at the bottom of *Przebieg*. On both tabs one blank row separates the activity row from the content above it.

### Problem Frame

Today `f` on the list opens the details, moves the focus there and switches the tab to *Przebieg* (`src/tui/task_app/mod.rs`, `follow_selected`). An operator who watches a task on *Rozmowa*, or who wants to stay on the list, must go back by hand after each `f`. *Przebieg* has no activity row (`src/tui/task_app/tabs/progress.rs`, `render`), so the operator cannot see there whether the timeline follows the running step or whether the agent works. On *Rozmowa* the activity row sits directly under the last conversation line (`src/tui/task_app/tabs/conversation.rs`, `render`), so it reads as part of the conversation.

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
