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
- **Means:** Move the notification from the right side of the bottom bar to its left side.
- **Product authority:** The request is the authority: "notifications now appear in the bottom right corner of the TUI screen; I want them in the bottom left, where the key hints appear". Active scope is the bottom bar of the task screen of the `narsor` TUI. The Web UI is not active scope (A6).
- **Open blockers:** None. Each unclear point has a recorded assumption (A1–A7).

---

## Product Contract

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

### Outstanding Questions

**Deferred to Planning**

- How the usage limits fit a partial room next to a notification: shrink by their existing rule for short room (`src/tui/task_app/usage.rs`, `bar_spans`) or be hidden. Both satisfy R3; planning picks the one the existing code supports.
- Which existing render tests in `tests/integration/tui_render.rs` change: the tests that check that the notification is on the right and goes before the usage limits must now check R1–R3.

### Assumptions

- **A1.** "Where the key hints appear" means the slot of the `? help` hint on the left of the bottom bar. The notification takes that slot, as it does today on the right. Not taken: show the notification beside `? help` (contradicts R10 of the earlier plan, which the request does not reopen); a pop-up above the bar (a new visual element the request does not ask for).
- **A2.** While a notification is visible, the right of the bar shows its usual content in the room that is left. Not taken: keep the right side empty during a notification (wastes the room the move frees, and the limits keep blinking); give the usage limits room first (could cut a notification that fits the row today).
- **A3.** Only the position changes. Not taken: change the lifetime, colours or texts (not in the request).
- **A4.** In text-entry contexts the notification shows on the left too, the same as everywhere else. Not taken: keep it on the right there (two positions for one element confuse the operator).
- **A5.** The quit-confirmation and *Opening* bars stay as they are, with no notification. Not taken: add the notification to them (they are prompts that name the keys that answer them; today they show no notification).
- **A6.** The TUI only. Not taken: also move the Web UI toast (the request names the TUI screen).
- **A7.** The user documentation changes in the same work. Not taken: leave the docs for later (`docs/user/tui.md` would then describe the wrong side).

### Sources

- `src/tui/task_app/layout.rs` — `render_bar`, `bar_right`, `bar_news`: the bar and the current position of the notification.
- `src/tui/task_app/notify.rs` — the notification: severity, icon, lifetime, held and counted notifications.
- `src/tui/keymap.rs` — `hint_line`: the `? help` hint.
- `docs/plans/2026-11-28-2158-feat-tui-task-list-keys-and-help-plan.md` — R10, R11, A5, A7, A8: the earlier rules for the bar.
- `docs/user/tui.md` — the bar description for the operator.
