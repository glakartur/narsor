---
title: History Progress Without Step Panel - Plan
type: feat
date: 2026-12-27
topic: history-progress-without-step-panel
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# History Progress Without Step Panel - Plan

## Goal Capsule

- **Objective:** In the TUI History view, the Progress tab of an archived task shows only the step list, across the full width of the tab, so long step rows are no longer cut to leave room for a panel.
- **Means:** In the closed-run path of `progress::render`, draw no step panel and give the axis the whole tab as its room (KTD1, KTD2).
- **Product authority:** the confirmed scope of task 293 (route: change). Requirements below win on behaviour; KTDs win on mechanism.
- **Execution profile:** one pull request, U1, then U2 and U3. Rust workspace; `cargo test --workspace` is the gate.
- **Stop conditions:** stop and report if the change alters the Tasks view Progress tab (its axis width or its right panel), or if it needs a change in the server, the protocol or the History list.
- **Who finishes:** the implementing agent lands U1 and U2 in the same PR. No push or merge without the owner.

---

## Product Contract

### Summary

History → Progress stops drawing the right panel of the selected step (header, error line, notes, gate lines). The step list takes the full width of the tab instead of at most 70% (narrow tab) or 75% (wide tab), and a click on a step row selects that step. The Tasks view Progress tab keeps its panel and its axis share.

### Problem Frame

An archived run keeps only the header row of each step, not the conversation. In History the right panel therefore repeats what the step row already shows (glyph, name, duration), plus the action type, the decision maker, the error and the notes. To keep room for this panel, the axis is capped at 70%/75% of the tab, so a long step label or a wide usage row is cut although the tab has free columns.

### Requirements

**History → Progress**

- R1. For a closed run (History entry), the Progress tab draws nothing right of the step list: no step header, no error line, no notes, no gate lines.
- R2. For a closed run, the step list may use the full width of the tab when its rows need it. It never grows wider than the tab.
- R3. For a closed run, the mouse has no step area: a pointer right of the list is not a step spot, so a click or a wheel notch there changes nothing.
- R4. Step selection in History (`j`/`k` or Up/Down, `g`/`G` or Home/End, wheel over the list) keeps working and stays per entry.
- R8. In History → Progress, a click on a row of the step list selects that step, as it does in the Tasks view. The keys stay on the axis: a closed run has no step to enter.
- R5. A failed timeline read still shows `✗ could not load the progress: …` on the first row of the tab.

**Unchanged surfaces**

- R6. The Tasks view Progress tab keeps its right panel (facts, gate lines, conversation) and its 70%/75% axis cap.

**Documentation**

- R7. The module docs of `src/tui/task_app/history.rs` and `src/tui/task_app/tabs/progress.rs` describe the History Progress tab as a full-width step list without a step panel.

### Scope Boundaries

- Not in scope: the Tasks view Progress tab (including its mouse paths), moving the step error or any other panel fact into the step list, the Info tab, the History list, the server and the protocol.
- Considered and not built: a fallback that shows the error of a failed step in History. The person accepted that the error text is lost in History. Evidence that operators need it would reopen this as a new task.

### Deferred to Follow-Up Work

- The step error of an archived failed step is now visible nowhere in the TUI. If operators miss it, a follow-up can add it to the step row or to the Info tab.

### Sources

- `src/tui/task_app/tabs/progress.rs`: `render` (closed-run branch, `drawn.step`, `render_step`), `render_step` (closed-run branch draws the facts only), `axis_cap` and its two readers `AxisLayout::add_details` and `AxisLayout::table`, `Progress::spot_at`.
- `src/tui/task_app/history.rs`: `render_details` passes `closed_run: true`; module docs describe "the header row of every step".
- `src/tui/task_app/detail.rs`: `TaskDetail::on_wheel` routes `Spot::Step` to `scroll_step`; `render_view` calls `progress::render` with `closed_run`.
- `src/tui/task_app/mouse.rs`: `click_details` returns at once for any view other than Tasks, so today a click in History → Progress selects nothing; `click_progress` handles `Spot::Axis` and `Spot::Step` for the Tasks view; `wheel_details` already routes History to `History::on_detail_wheel`.
- `docs/solutions/design-patterns/tui-axis-gap-constants-per-path-and-width-breakpoint-for-share-2026-11-12.md`: `axis_cap` has two linked terms and two readers; a change to the room must reach both readers.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **Skip the panel in `render`, not inside `render_step`.** In the closed-run path, `render` stops after it draws the axis: it computes no content rect, sets no `drawn.step` and does not call `render_step`. `render_step` then has no closed-run caller, so its `closed_run` parameter and its facts-only branch go away. Because `drawn.step` stays `None`, `Progress::spot_at` never returns `Spot::Step` for a closed run (R3) with no change to `Spot`, `on_wheel` or `click_progress`, which the Tasks view still needs.
- KTD2. **Give `AxisLayout` an explicit room instead of a second cap function.** `AxisLayout::new` takes a room value with two cases: shared with the step panel (today's `axis_cap`) and the whole tab (cap = tab width). Both readers of the cap, `add_details` and `table`, take it from that one value, so the detail row (model, effort, harness) and the main row grow together (see the axis-gap learning in Sources). The minimum width (`today`) stays as it is. `render` passes the whole-tab room when `closed_run` is true and the shared room otherwise. Rejected: passing a widened `area_width` into the shared cap. The cap formula subtracts a content share, so the axis would still stop short of the tab edge, and the intent would be hidden.
- KTD3. **Keep `AXIS_GAP` out of the closed-run width.** With no panel there is nothing to separate, so the whole-tab cap is the tab width, not the tab width minus `AXIS_GAP`.

### Assumptions

- **"Clicking a row of the list still selects the step" is planned as R8.** The scope expects this behaviour, but the code does not have it today: `click_details` ignores every view other than Tasks. The plan adds the click so the confirmed outcome holds (U3). Rejected: keeping today's no-op and deferring the click, because the scope's words state the outcome and the change is small and easy to reverse. A click on a History list row keeps its current behaviour (it selects the entry, which keeps its own selected step).
- **Gate lines of an archived gate step go with the panel.** `render_step` added the gate automation lines under the header of the gate step. They are part of the panel, so R1 removes them too. Rejected: keeping a gate-only panel, because the scope removes the whole panel.
- **The step error is lost in History.** Confirmed by the person; recorded under Scope Boundaries.
- **`docs/user/tui.md` gets one short History paragraph; no docs under `docs/install/` or `docs/operations/` change.** The doc's Progress row describes the live tab, which does not change, so a reader would expect `Enter` and the step panel in History too. One paragraph under the tab table says that History shows only *Progress* and *Info*, that *Progress* is a full-width step list with no panel (so the error text of a failed step is not shown), and how a step is chosen. `docs/operations/updates.md` ("The History view shows the step headers frozen at archive") means the stored header rows of the steps, which History still shows as list rows. Rejected: leaving `docs/user/tui.md` unchanged, because the person-facing loss of the error text and the new click deserve one place in the user docs.
- **Wheel over the right part of a closed run changes nothing visible.** Before, it hit `Spot::Step` and `scroll_step` found no step view (a closed run builds none). After, it hits no spot. Both are no-ops.

### Sequencing

U1 changes the render path and its unit tests. U2 updates the integration render test that asserts the old panel, adds the width check, and updates the module docs. U3 adds click-to-select on the History step list and the mouse tests for R3 and R8. U2 and U3 depend on U1.

---

## Implementation Units

### U1. Draw the closed-run Progress tab as a full-width step list

- **Goal:** For a closed run, `progress::render` draws only the axis, sized against the whole tab.
- **Requirements:** R1, R2, R3, R5, R6.
- **Dependencies:** none.
- **Files:**
  - `src/tui/task_app/tabs/progress.rs` (code and its `#[cfg(test)] mod tests`).
- **Approach:**
  1. Add the room value of KTD2 and thread it through `AxisLayout::new`, `usage`, `table` and `add_details`. The shared case calls `axis_cap` as today; the whole-tab case caps at the tab width (KTD3).
  2. In `render`, pick the whole-tab room when `closed_run` is true. After `render_bracketed_list_plain`, return when `closed_run` is true (KTD1), before the content rect and `drawn.step` are set.
  3. Remove the `closed_run` parameter and the facts-only branch from `render_step`, and update its doc comment.
  4. Keep the failure row and the empty and loading messages above the axis as they are (R5).
- **Patterns to follow:** the existing `AxisRows` value passed into `AxisLayout::new`; the test helper `layout()` in the same module, extended with the room.
- **Test scenarios** (unit tests in `progress.rs`; they catch width arithmetic on both rooms but not what the frame draws):
  - Keep `the_axis_stays_within_its_share_and_leaves_the_rest_to_the_step` for the shared room unchanged. It guards R6: the Tasks view cap must not move.
  - New `a_closed_run_axis_takes_the_whole_tab_when_its_rows_need_it`: a step whose label plus usage needs about 190 columns, laid out with the whole-tab room at width 200. Assert the axis width is greater than 150 (the old 75% limit), at most 200, and the first row holds the full label with no `…`. Laid out with the shared room at the same width, assert the label is cut. This proves the room, not the label, decides the cut.
  - Extend `a_very_narrow_tab_cuts_the_label_and_never_panics` to loop over both rooms for widths 0..=60. Assert no panic, two rows, and an axis width never above the tab width.
- **Verification:** the unit tests pass; `render_step` has no `closed_run` parameter; `Progress::spot_at` is unchanged.

### U2. Prove the History tab in the integration render tests and update the module docs

- **Goal:** The integration render tests prove R1 to R6 on the drawn screen, and the module docs match the new tab.
- **Requirements:** R1, R2, R4, R5, R6, R7.
- **Dependencies:** U1.
- **Files:**
  - `tests/integration/tui_render.rs` (module with `history_axis`).
  - `src/tui/task_app/history.rs` (module docs).
  - `src/tui/task_app/tabs/progress.rs` (module docs and the doc comment of `render`).
- **Approach:**
  1. Replace `a_selected_archived_step_shows_its_facts_and_no_conversation_pane` with the test below, because it asserts the error line that R1 removes.
  2. Update the doc comment of `axis_column`, which says "the right side always names the selected step". After this change nothing is drawn on the right.
  3. In `history.rs`, rewrite the module paragraph under "Read only": *Progress* is the step list of the archived run across the full tab, with no panel for the selected step. Say that a step is picked with the keys or a click on its row. Keep the per-entry selection, the failed-read sentence and the reason (the archive kept no conversations).
  4. In `progress.rs`, add to the module docs and to the doc comment of `render` that a closed run draws the axis alone across the whole tab, and that the step panel is for live tasks only.
- **Patterns to follow:** `history_axis`, `archived_step`, `draw_app`, `draw_buffer`, `rows` and `layout::list_width(width, true)` as the existing History tests use them.
- **Test scenarios** (integration render tests; they catch what the frame draws but not the width arithmetic below the frame):
  - New `a_selected_archived_step_draws_only_the_step_list_across_the_tab` (R1, R2): one archived step with status `Failed`, error `brak miejsca na dysku`, `retry_pending` true, and a label long enough that its row needs more than 75% of the details width at a 220-column terminal (derive the length from `layout::list_width(220, true)` at run time). Then:
    - `start_detail_reads` starts no read (kept from the old test).
    - The screen does not contain `✗ brak miejsca na dysku`, `retry pending`, `loading the step conversation` or `storage deleted at archive`.
    - The step label appears exactly once in the details columns, which proves there is no step header.
    - The step row holds the full label with no `…`, and the label ends right of the old 75% limit of the details content width.
  - Keep `a_failed_read_of_the_archived_run_says_why_not_that_the_storage_is_gone` unchanged. It guards R5.
  - Keep `the_history_axis_scrolls_to_the_selected_step_in_both_layouts` and `the_selected_history_step_stays_in_view_across_the_layout_and_the_size` unchanged. They guard R4 (step keys and the per-entry selection).
  - Keep `the_step_header_says_the_kind_in_words_and_who_decides` (Tasks view, `tests/integration/tui_render.rs`) unchanged (R6). It renders a live task's Progress tab and asserts the header `✨ work #1 · agent` and `🧑🔀 approval #1 · decision · human`, so a panel lost in the Tasks view fails it.
- **Verification:** the new test fails on the code before U1 and passes after it; the kept tests pass without edits; the module docs no longer say that History shows the facts or the header of the selected step.

### U3. Select a History step with a click on its row

- **Goal:** A click on a step row in History → Progress selects that step, and a click or wheel notch right of the list does nothing.
- **Requirements:** R3, R4, R8.
- **Dependencies:** U1 (with no `drawn.step`, the area right of the list is no spot).
- **Files:**
  - `src/tui/task_app/mouse.rs` (`click_details`).
  - `src/tui/task_app/history.rs` (a click entry point next to `on_detail_wheel`).
  - `tests/integration/tui_mouse.rs` (module with `a_click_on_an_archived_task_selects_it_and_its_kept_run_follows`).
- **Approach:**
  1. In `click_details`, route a History view to a new `History` click method instead of returning, as `wheel_details` routes the wheel to `History::on_detail_wheel`.
  2. That method acts only on the Progress tab of the selected entry: `Spot::Axis(Some(index))` selects the step through `Progress::select`; any other spot does nothing. It does not enter a step (no `enter_step`), because a closed run has no conversation (R8).
  3. Leave the Tasks view path of `click_progress` as it is (R6).
- **Patterns to follow:** `History::on_detail_wheel` and `selected_detail_mut` in `history.rs`; the `Spot::Axis` arm of `click_progress` in `mouse.rs`.
- **Test scenarios** (integration mouse tests in `tui_mouse.rs`; they catch the routing from a screen cell to the selection, not the drawing):
  - New `a_click_on_an_archived_step_selects_it_and_beside_the_list_does_nothing`: History with one entry whose archived run has steps `plan` and `review`, keys on the details. Click the `review` row and assert the selected step label of that entry is `review`. Then click a cell right of the step list on the `plan` row and assert the selection is still `review`. Then send a wheel notch at that same cell and assert it is still `review` (R3).
  - Keep `a_click_on_an_archived_task_selects_it_and_its_kept_run_follows` unchanged. It guards the click on the History list.
- **Verification:** the new test fails before U3 and passes after it; the Tasks view mouse tests pass unchanged.

---

## Verification Contract

| Gate | Command | Proves |
|---|---|---|
| Workspace tests | `cargo test --workspace` | U1 unit tests, U2 integration render tests, U3 integration mouse tests, no regression elsewhere |
| Docs links | included in `cargo test --workspace` (`docs_links`) | no doc link broke, including in the new History paragraph of `docs/user/tui.md` |

Run no `#[ignore]`d tests: the change starts no process and calls no harness.

## Definition of Done

- R1 to R8 hold, proved by the tests named in U1, U2 and U3.
- The Tasks view Progress tab draws as before: its unit share test and `the_step_header_says_the_kind_in_words_and_who_decides` pass unchanged.
- `render_step` has no closed-run branch; no dead parameter or unused helper is left behind.
- `cargo test --workspace` passes.
- No code from abandoned attempts is left in the diff.
