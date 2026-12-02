---
title: TUI Clear a Reply Draft with Shift+Delete - Plan
type: feat
date: 2026-12-02
topic: tui-clear-reply-draft-shift-delete
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# TUI Clear a Reply Draft with Shift+Delete - Plan

## Goal Capsule

- **Objective:** An operator in the `narsor` TUI can throw away an unsent reply to the task's agent or to the conductor with one key chord, and no other key throws a draft away.
- **Means:** `Shift+Delete` clears the draft. `Esc` keeps its leave-and-fold job and stops clearing anything.
- **Product authority:** The request note is the authority: "drafts of replies to the agent (the task's agent and the conductor); today `Esc` clears a draft, which does not work because `Esc` leaves the answer panel; clearing moves to `Shift+Delete`". Active scope is the TUI reply drafts named in R1. Other TUI forms and the Web UI are not active scope (A1, A9).
- **Open blockers:** None. Each unclear point has a recorded assumption (A1–A9).

---

## Product Contract

### Summary

`Shift+Delete` clears the reply draft the operator is looking at: the text field that has the keys, or the box of drafts that lost their waiting. `Esc` only leaves and folds, as `Tab` does, and keeps every draft. The help, the hints and `docs/user/tui.md` name the new chord.

### Problem Frame

The answer panel polish (`docs/plans/2026-11-29-1003-feat-tui-answer-panel-polish-plan.md`, its A4) made `Esc` leave the panel and fold it. The box of drafts whose waiting went away still says "Szkic bez oczekiwania — skopiuj; Esc go usuwa", but with the server's forms `Esc` folds the panel first, so the drafts never go. The text box of the agent message and the conductor's text box have no clear key at all: `Esc` leaves them with the text kept, and the only way to empty a long draft is to hold `Backspace`. So the operator has no working way to drop a reply they decided not to send.

### Key Decisions

- **One chord, `Shift+Delete`, in every reply draft.** The request names it; one chord everywhere is easier to learn than one per place. Governs R2, R5.
- **Clear only what is in front of the operator.** A clear is not undoable, so it removes one field's text, never the drafts of other forms or other tasks (A2). Governs R2, R3.
- **No confirmation window.** The chord is deliberate and needs two keys; the old `Esc` clear had no window either (A3). Governs R4.
- **`Esc` never clears.** `Esc` already leaves and folds; one key with two jobs is the bug. Governs R5.

### Requirements

**What is cleared**

- R1. The reply drafts in scope are: the free message to the task's agent (*Wiadomość do agenta*), a text field of a waiting in the answer panel, the conductor's text box on the *Dyrygent* tab, and the box of drafts without a waiting (*Szkic bez oczekiwania*).
- R2. `Shift+Delete` in a text field of R1 that has the keys empties that field and only that field; the field keeps the keys.
- R3. `Shift+Delete` while the box of drafts without a waiting is shown removes every draft listed in that box, as the old `Esc` did.
- R4. A clear happens at once, with no confirmation, and the bar says that the draft was cleared.
- R5. Plain `Delete` keeps deleting the character under the cursor; `Esc` leaves or folds as today and never removes a draft, in the box of R3 too.

**Where the chord does nothing**

- R6. `Shift+Delete` does nothing when the place in focus holds no draft, when the focus is not on a field or box of R1 (for example the actions list or the *Dyrygent* history with the `✎ szkic` line), and while a send confirmation is open.

**After a clear**

- R7. A cleared draft counts as no draft everywhere: the `✎ szkic` line goes away, quitting does not warn about it, and a later send of new text is a new message, not a retry of the cleared one.

**Help and documentation**

- R8. The `?` help, the panel and *Dyrygent* key hints, the *Szkic bez oczekiwania* line and `docs/user/tui.md` name `Shift+Delete` for clearing; no text still says that `Esc` removes a draft.

### Acceptance Examples

- AE1. **Covers R2, R4, R7.** Given the operator types two lines into *Wiadomość do agenta*, when they press `Shift+Delete`, the box is empty and still has the cursor, and the bar says the draft was cleared. When they press `q`, no unsent-draft warning names this task.
- AE2. **Covers R2.** Given a waiting with options has a typed note and a highlighted option, when the operator presses `Shift+Delete` in the note field, the note is empty, the highlighted option stays, and the draft of the *Wiadomość do agenta* form is unchanged.
- AE3. **Covers R2, R6.** Given the operator types in the conductor's text box on *Dyrygent*, when they press `Shift+Delete`, the box is empty. Given they left the box with `Esc` and the tab shows `✎ szkic: …`, when they press `Shift+Delete`, the draft stays.
- AE4. **Covers R3, R5.** Given the panel shows *Szkic bez oczekiwania* with two drafts, when the operator presses `Esc`, the panel folds and the drafts are still there when it unfolds. When they press `Shift+Delete` on the box, both drafts are gone.
- AE5. **Covers R5.** Given a field holds `abc` with the cursor on `b`, when the operator presses plain `Delete`, the field reads `ac`, not empty.
- AE6. **Covers R6.** Given the send confirmation of the agent message is open, when the operator presses `Shift+Delete`, nothing changes; `Esc` closes the confirmation and the text is still there.

### Scope Boundaries

- Other TUI text fields (the new-task form, the repositories form, the list filter, action forms with no reply to an agent) keep their keys; extending the chord to them is deferred.
- The Web UI is not changed.
- No undo of a clear and no confirmation window (A3).
- No second chord for terminals that do not report `Shift` with `Delete` (A7); planning may propose one later.

### Assumptions

- **A1. Which drafts.** "Replies to the agent" covers the four places of R1: the task agent's answer panel (its free message and a waiting's text fields), the conductor's box, and the box of drafts that lost their waiting. Not taken: every text field of the TUI, which the request does not name.
- **A2. How much is cleared.** One field, the one with the keys; in the box without a waiting, all its drafts, as that box has no fields and the old `Esc` removed them all. Not taken: every field of the shown waiting (an option choice or a second field would go without being seen), or every draft of the task (other forms are hidden and would go too).
- **A3. No confirmation.** The clear is immediate, and the bar names it. Not taken: a `y` / `n` window (an extra step on a chord that is hard to press by accident; the old clear had none), or an undo (state for a rare case).
- **A4. Focus after a clear.** A text field keeps the keys, so the operator can type again. In the box without a waiting, the box goes away when it is empty, as after the old `Esc` clear. Not taken: leaving the field after a clear, which costs a key to type again.
- **A5. Not in focus, no clear.** The `✎ szkic` line on *Dyrygent* is a one-line preview; clearing it unseen is a data loss the operator cannot check. They press `c` to open the box, then `Shift+Delete`. Not taken: clearing from the history focus.
- **A6. Confirmation window.** The send confirmation keeps only its own keys (`Enter`, `Esc`), as today. Not taken: a clear that also closes the window.
- **A7. Terminals.** Most terminals report `Shift+Delete` as `Delete` with `Shift`. Where one does not, the key arrives as plain `Delete` and removes one character, so nothing is lost by surprise. The help says the chord needs a terminal that reports `Shift`, as it already does for `Shift+Enter`. Not taken: a fallback chord such as `Ctrl+U`, which the request does not ask for.
- **A8. Language of new text.** The bar notice is new text and is in English, as the answer panel polish did for `[TAB] answer` (its A8). Existing Polish strings stay Polish and only change the key name.
- **A9. Web UI.** The request is about the TUI. The Web UI has its own controls and is not changed.

### Outstanding Questions

#### Deferred to Planning

- The exact wording of the bar notice (for example `draft cleared`).
- Where the chord is matched: the shared field engine in `src/tui/chooser.rs` serves both the panel and the conductor box, while the box without a waiting is handled in `src/tui/task_app/panel/state.rs`.

### Sources / Research

- `src/tui/task_app/panel/state.rs`: `PanelState::on_key` clears `released` on `Action::Cancel` only when there are no entries; `on_forms_key` returns `Collapse` on `Esc` first, which is why the clear does not work with the server's forms. `render_released` draws "Szkic bez oczekiwania — skopiuj; Esc go usuwa".
- `src/tui/task_app/panel/chat/mod.rs` (the agent message, one draft per task, kept through any `Esc`) and `src/tui/task_app/tabs/conductor.rs` (the conductor box, `clear_draft`, the `✎ szkic` line).
- `src/tui/keymap.rs`: `Key::matches` ignores `Shift`, so `Shift+Delete` needs its own rule, as `Shift+Enter` has (`new line` rule near line 1690). The panel `Esc` binding text says "drafts stay".
- `src/tui/chooser.rs` and `src/tui/form/buffer.rs`: plain `Delete` removes the character under the cursor in text fields.
- `docs/user/tui.md`: the answer panel paragraphs and the key table rows for *Panel* and *Dyrygent*.
- `docs/plans/2026-11-29-1003-feat-tui-answer-panel-polish-plan.md`: A4 (`Esc` leaves and folds) and A8 (new UI text in English).
