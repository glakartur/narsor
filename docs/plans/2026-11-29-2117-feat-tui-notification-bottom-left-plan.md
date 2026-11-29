---
title: TUI Notification at the Bottom Left - Plan
type: feat
date: 2026-11-29
topic: tui-notification-bottom-left
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# TUI Notification at the Bottom Left - Plan

## Goal Capsule

- **Objective:** An operator of the `narsor` TUI sees each notification (event, warning, error) at the bottom left of the screen, where the `? help` hint is, and not at the bottom right.
- **Means:** The bar draws the notification first, from its left edge, and gives the right side only the columns that are left (KTD1).
- **Product authority:** The request is the authority: "notifications now appear in the bottom right corner of the TUI screen; I want them in the bottom left, where the key hints appear". Active scope is the bottom bar of the task screen of the `narsor` TUI. The Web UI is not active scope (A6). The Product Contract wins on behavior; the KTDs win on mechanism.
- **Execution profile:** One pull request. Two units: U1 (bar code and its tests), then U2 (user documentation). No new crate, dependency, data format or API.
- **Stop conditions:** Stop and ask on the pull request when a change would alter a notification's text, colour, lifetime or replacement rule (R4), or the quit-confirmation or *Opening* bar (R6).
- **Who finishes:** `ce-work` builds U1 and U2 on the branch of this plan and runs the Verification Contract.
- **Open blockers:** None. Each unclear point has a recorded assumption (A1–A9).

---

## Product Contract

Product Contract preservation: Product Contract unchanged. The two questions deferred to planning are answered by KTD2–KTD4 and A8–A9.

### Summary

The notification moves to the left side of the bottom bar. It takes the place of the `? help` hint, as it does today. The right side of the bar keeps its usual content (the mouse-off mark and the usage limits) while a notification is visible, in the room the notification leaves free. All other notification behavior stays the same.

### Problem Frame

Today a notification hides the `? help` hint on the left of the bar and appears on the right (`src/tui/task_app/layout.rs`, `render_bar`; `docs/user/tui.md`, bar description). The left of the bar is then empty, and the notification is far from the place where the operator looks for feedback on a key. The right of the bar also loses the usage limits while a notification is visible, so the limits appear and disappear with each notification. The `? help` hint and the notification already share one slot by rule (R10 of `docs/plans/2026-11-28-2158-feat-tui-task-list-keys-and-help-plan.md`), so the slot is the natural place for the notification.

### Key Decisions

- **The notification takes the place of the `? help` hint, on the left.** The two already share one slot; only the side changes. Governs R1, R2. (A1)
- **The right side shows its usual content during a notification, and the notification gets room first.** The limits stop blinking with each notification, and a long notification is still shown whole when it fits the row. Governs R3. (A2)
- **Nothing else about notifications changes.** The request is about position only. Governs R4. (A3)

### Requirements

**Position**

- R1. While a notification is visible, the bottom bar shows it on the left, from the column where the `? help` hint starts, in place of that hint.
- R2. The bottom bar never shows a notification on its right side.
- R3. While a notification is visible, the right of the bar shows what it shows without a notification (the mouse-off mark, the usage limits), in the columns the notification leaves free, with at least one blank column between them. The notification is never cut to make room for the right side.

**Unchanged behavior**

- R4. The icon, the severity colour, the 6 s lifetime, the rules for a new notification that replaces the current one (held and counted notifications included), the cut with `…` (a held notification is cut from the directory side of its path), and the return of `? help` when the notification ends stay as they are today.
- R5. Where the left of the bar is empty today because `?` is text the operator types (a form, a field of the answer panel), a notification also shows on the left.
- R6. The quit-confirmation bar and the *Opening* bar stay as they are today.

**Documentation**

- R7. `docs/user/tui.md` (the screen sketch and the bar description) and the doc comments of the bar code describe the new position.

### Acceptance Examples

- AE1. **Covers R1, R2.** Given the task list at 120 columns and a queued task selected, when the operator presses `+`, the success notification appears at the left of the bar where `? help` was, and the right of the bar shows no notification text.
- AE2. **Covers R3, R4.** Given the usage limits are known and a short notification is visible, the limits stay on the right of the bar. Six seconds later, `? help` is back on the left and the limits are still on the right.
- AE3. **Covers R3, R4.** Given a notification longer than the bar, it fills the row from the left and is cut with `…`. The right of the bar shows nothing.
- AE4. **Covers R5.** Given a form is open (the left of the bar is empty), when a notification is raised, it appears on the left of the bar.

### Scope Boundaries

- The Web UI toast (`crates/narsor-web/ui/js/ui/toast.js`) is outside this work (A6).
- Notification texts, colours, lifetime and sources are outside this work (R4).
- A notification history or a stack of more than one notification is outside this work.
- The usage limits keep their own cut rule (`usage::bar_spans`) when no notification is visible. This work does not change how they shrink on a narrow bar.

### Assumptions

- **A1.** "Where the key hints appear" means the slot of the `? help` hint on the left of the bottom bar. The notification takes that slot, as it does today on the right. Not taken: show the notification beside `? help` (contradicts R10 of the earlier plan, which the request does not reopen); a pop-up above the bar (a new visual element the request does not ask for).
- **A2.** While a notification is visible, the right of the bar shows its usual content in the room that is left. Not taken: keep the right side empty during a notification (wastes the room the move frees, and the limits keep blinking); give the usage limits room first (could cut a notification that fits the row today).
- **A3.** Only the position changes. Not taken: change the lifetime, colours or texts (not in the request).
- **A4.** In text-entry contexts the notification shows on the left too, the same as everywhere else. Not taken: keep it on the right there (two positions for one element confuse the operator).
- **A5.** The quit-confirmation and *Opening* bars stay as they are, with no notification. Not taken: add the notification to them (they are prompts that name the keys that answer them; today they show no notification).
- **A6.** The TUI only. Not taken: also move the Web UI toast (the request names the TUI screen).
- **A7.** The user documentation changes in the same work. Not taken: leave the docs for later (`docs/user/tui.md` would then describe the wrong side).
- **A8.** Next to a notification, the usage limits show only whole harnesses, from the first, as many as fit. When the first harness does not fit whole, the limits are not shown. Not taken: the existing cut rule of `usage::bar_spans` (a long notification would leave a lone `…` or `cl…` at the right edge); hide the limits during every notification (contradicts R3).
- **A9.** Next to a notification, the mouse-off mark shows whole or not at all, and it gets room before the usage limits, as today. Not taken: cut the mark (`f [M]` tells the operator nothing); give the limits room before the mark (the mark is the operator's own setting and names the key that undoes it).

### Sources

- `src/tui/task_app/layout.rs` — `render_bar`, `bar_right`, `bar_news`, `fit_path`: the bar and the current position of the notification.
- `src/tui/task_app/notify.rs` — the notification: severity, icon, lifetime, held and counted notifications.
- `src/tui/task_app/usage.rs` — `bar_spans`, `cut`: the usage limits and their rule for short room.
- `src/tui/keymap.rs` — `hint_line`: the `? help` hint.
- `docs/plans/2026-11-28-2158-feat-tui-task-list-keys-and-help-plan.md` — R10, R11, A5, A7, A8: the earlier rules for the bar.
- `docs/solutions/ui-bugs/tui-held-notification-must-yield-to-the-result-of-its-own-action-2026-11-26.md` — the held-notification rule that R4 keeps.
- `docs/user/tui.md` — the bar description for the operator.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **The notification is laid out first; the right side gets what is left.** `render_bar` measures the notification (cut to the whole row by `fit_path` or `fit_cells`, as today), draws it from the left edge of the bar area, and passes the right side the room `row − notification − 1`. Without a notification, the order stays as today: the right side first, the hint in what is left. This reverses only the notification case and keeps R3 ("never cut to make room") true by construction. Governs R1–R3.
- KTD2. **The notification starts in the first column of the bar area.** That is the first cell of the `? help` key cap, so the notification starts where the hint starts (R1). No blank lead column is added: AE3 needs the whole row for a long notification.
- KTD3. **During a notification, the limits use a whole-harness variant of `usage::bar_spans`.** Harnesses are dropped from the end until the rest fits. When even the first does not fit, the result is empty (A8). The existing `bar_spans` cut rule stays for the bar without a notification, so the narrow-bar tests (AE5 of the usage plan) do not change. A new function in `src/tui/task_app/usage.rs` next to `bar_spans` shares its segment and width helpers.
- KTD4. **The mouse-off mark is added only when it fits whole in the right-side room.** The limits get the room after the mark (A9). The right-side line never exceeds its room, so the right-aligned paragraph is never cut by ratatui from the left.
- KTD5. **`bar_news` splits in two.** The notification moves to its own left-side helper. The right side (`bar_right`) shows only the mark and the limits. No code path can put a notification on the right (R2).

### High-Level Technical Design

The bar row with a notification visible, before and after (directional sketch of columns, not exact text):

```text
before:  [                                     ][ ✓ NAR-12: moved after NAR-17      ]
after:   [ ✓ NAR-12: moved after NAR-17 ] [mouse off [M] ][claude 5h 1% ↻4h10m · 7d 90% ↻2d3h]
          ^ column 0 of the bar           ^ one blank column, then the right side
```

Room order with a notification (KTD1, KTD4, KTD3): notification (up to the whole row) → one blank column → mouse-off mark (whole or nothing) → usage limits (whole harnesses or nothing).

### Implementation Constraints

- Keep `render_bar` public with its signature: `tests/integration/tui_render.rs` draws it into a shifted area (`a_notification_longer_than_the_bar_is_cut_at_any_width`).
- Every drawn span stays inside the bar area at every width from 1 column, as the shifted-area tests check today.
- No change to `src/tui/task_app/notify.rs` behavior. Only its module doc changes (R4, R7).

---

## Implementation Units

### U1. Notification on the left of the bar

- **Goal:** The bar draws a visible notification from its left edge and keeps the mouse-off mark and the usage limits on the right in the room that is left.
- **Requirements:** R1, R2, R3, R4, R5, R6; AE1–AE4; A8, A9.
- **Dependencies:** None.
- **Files:**
  - `src/tui/task_app/layout.rs` (modify: `render_bar`, `bar_right`, `bar_news`, their doc comments)
  - `src/tui/task_app/usage.rs` (modify: add the whole-harness variant of `bar_spans`, KTD3; update the module doc line that names the right of the bar if needed)
  - `src/tui/task_app/notify.rs` (modify: module doc only, "on the right of the bottom bar" becomes the left)
  - `tests/integration/tui_render.rs` (modify: `task_app_usage_render` notification tests; `the_notification_sits_on_the_bar`)
- **Approach:**
  1. In `render_bar`, keep the quit-confirmation and *Opening* early returns unchanged (R6).
  2. When the notifier has a span, build the left line from it with the existing `fit_path` / `fit_cells` cut to the whole row (KTD1, KTD2). Draw it left-aligned in the bar area.
  3. Compute the right-side room per KTD1. Build the right side from the mark (KTD4) and the whole-harness limits (KTD3). Draw it right-aligned when it is not empty.
  4. Without a notification, keep today's path: `bar_right` first, then `keymap::hint_line` in the rest less one column.
  5. Text-entry contexts need no branch: the notification replaces the hint line whatever `hint_line` would return (R5).
- **Patterns to follow:** `keymap::hint_line` drops a hint that does not fit instead of cutting it. The mark and the first harness follow the same whole-or-nothing rule. `usage::bar_spans` and its `joined_width` helper measure harness segments.
- **Test scenarios:** all in `tests/integration/tui_render.rs`. These render tests draw the real `TaskApp` through `layout::render` / `render_bar` into a `TestBackend` buffer. They catch position, room and colour on the bar row. They do not catch terminal-specific rendering.
  - Covers AE1. Rewrite `the_notification_sits_on_the_bar`: after the refused move, the bar row starts with the warning text (`! move: the task is not queued`, trimmed) and does not contain `?`. Seven seconds later the bar is `? help` again, as today.
  - Covers AE2. Replace `the_notification_goes_before_the_usage_limits` with a test that draws a short notification at 160 columns with limits known. The row starts with `✗ strumień zdarzeń zakończony…` and ends with the limits text of the existing `AE4` constant of `task_app_usage_render` (`claude 5h 1% ↻4h10m · 7d 90% ↻2d3h`), with a blank column between them. At `now + LIFETIME` the row starts with the key hint and still ends with that limits text.
  - Covers AE3. Replace `a_long_notification_hides_the_keys_and_is_shown_whole`: a notification two columns shorter than a 100-column bar is shown whole from column 0. The row has no key cap and no limits text, and no lone `…` at the right edge (A8).
  - Keep `a_notification_longer_than_the_bar_is_cut_at_any_width` as it is: it must still pass at widths 1–80 in the shifted area. Add one assertion that the cut text starts at the area's first column.
  - A8 and A9 edges, one table-driven test over the room the notification leaves:
    - room for part of the first harness only: no limits;
    - two harnesses, room for the first only: the first, whole;
    - mouse off, room for the mark only: the row ends with `mouse off [M]` (trailing space trimmed), no limits;
    - mouse off, room less than the mark: the right side is blank.
  - Covers AE4. With a form open in the answer panel (reuse the `tui_mouse.rs` `asking_app` shape or the panel fixtures in `tui_render.rs`), a pushed notification appears at the left of the bar.
  - R6 regression: the existing `the_exit_confirmation_has_no_usage_limits` and `the_opening_screen_has_no_usage_limits` keep passing unchanged.
- **Verification:** The new and changed render tests pass. `tests/integration/tui_problems.rs::a_path_too_long_for_the_bar_keeps_its_file_name` still passes (the held path is cut from the directory side on the left). `tests/integration/tui_mouse.rs` mark tests still pass.

### U2. User documentation of the bar

- **Goal:** `docs/user/tui.md` describes the notification on the left of the bar and the right side during a notification.
- **Requirements:** R7; A7.
- **Dependencies:** U1 (the text describes what U1 builds).
- **Files:** `docs/user/tui.md` (modify: the screen sketch and the "The screen." paragraph).
- **Approach:**
  1. In the sketch, the bottom row no longer shows `powiadom.` on the right. It shows `? help` on the left and the usage limits on the right.
  2. In the paragraph, say that a notification takes the place of `? help` on the left, also where `?` is text, and that the right keeps the mouse-off mark and the limits in the room the notification leaves (whole harnesses only, A8).
  3. Keep the rest of the paragraph (the limits format, the 15 s read, the cut rule without a notification).
- **Patterns to follow:** The current paragraph's sentence style and terms (`bar`, `notification`, `subscription limits`).
- **Test scenarios:** Test expectation: none -- documentation only; U1's tests prove the behavior it describes.
- **Verification:** Neither the sketch nor the paragraph puts the notification on the right. `grep -nE "notification while one is visible, otherwise|powiadom\." docs/user/tui.md` finds nothing (the first fragment starts the line that today names the right-side notification; the second is the old sketch label).

---

## Verification Contract

| Gate | Command | Proves |
|---|---|---|
| Build | `cargo build --workspace --bins` | The binaries build. |
| Bar render tests | `cargo test --test integration task_app_usage_render` and `cargo test --test integration the_notification_sits_on_the_bar` | U1 behavior (R1–R5, AE1–AE4, A8, A9). |
| Full suite | `cargo test --workspace --locked` | No regression elsewhere, R6 included. This is what CI runs. |
| Lint | `cargo clippy --workspace --all-targets` | The new code follows the workspace lints. |

No `#[ignore]`d test is needed: the change does not start processes or call `claude`. The integration tests build as one target, `integration` (`tests/integration/main.rs`).

---

## Definition of Done

- U1: the bar shows a visible notification from its first column, never on its right, and the right side follows R3, A8 and A9. All Verification Contract gates pass.
- U2: `docs/user/tui.md` describes the new position, and the doc comments in `layout.rs`, `notify.rs` and `usage.rs` do not say the notification is on the right.
- Global: no notification text, colour, lifetime or replacement rule changed (R4). The quit-confirmation and *Opening* bars are unchanged (R6). No dead code from abandoned attempts is left in the diff, and `bar_news` has no remaining caller if it is removed.
