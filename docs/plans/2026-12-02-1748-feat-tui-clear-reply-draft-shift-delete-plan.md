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
- **Means:** `Shift+Delete` clears the draft through one key-map action that the shared field engine and the panel handle (KTD1, KTD2, KTD4). `Esc` keeps its leave-and-fold job and stops clearing anything.
- **Product authority:** The request note is the authority: "drafts of replies to the agent (the task's agent and the conductor); today `Esc` clears a draft, which does not work because `Esc` leaves the answer panel; clearing moves to `Shift+Delete`". Active scope is the TUI reply drafts named in R1. Other TUI forms and the Web UI are not active scope (A1, A9).
- **Open blockers:** None. Each unclear point has a recorded assumption (A1–A14).
- **Execution profile:** one PR on branch `narsor/ce-20261202-174622`, TUI crate code in `src/tui/` plus `docs/user/tui.md`. No protocol, server or Web UI change.
- **Stop conditions:** stop and ask when a change would touch the Web UI or the protocol, or would change how a TUI form outside R1 behaves, or when a test shows that `Shift+Delete` cannot be told from `Delete` in the key events the TUI receives.
- **Who finishes:** `ce-work` implements U1–U5 and runs the Verification Contract; the person reviews the PR.
- **Product Contract preservation:** Product Contract unchanged. The two questions deferred to planning are answered by KTD1–KTD5 and A10.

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

#### Resolved in Planning

- The wording of the bar notice: A10.
- Where the chord is matched: KTD1, KTD2 and KTD4.

### Sources / Research

- `src/tui/task_app/panel/state.rs`: `PanelState::on_key` clears `released` on `Action::Cancel` only when there are no entries; `on_forms_key` returns `Collapse` on `Esc` first, which is why the clear does not work with the server's forms. `render_released` draws "Szkic bez oczekiwania — skopiuj; Esc go usuwa".
- `src/tui/task_app/panel/chat/mod.rs` (the agent message, one draft per task, kept through any `Esc`) and `src/tui/task_app/tabs/conductor.rs` (the conductor box, `clear_draft`, the `✎ szkic` line).
- `src/tui/keymap.rs`: `Key::matches` ignores `Shift`, so `Shift+Delete` needs its own rule, as `Shift+Enter` has (`new line` rule near line 1690). The panel `Esc` binding text says "drafts stay".
- `src/tui/chooser.rs` and `src/tui/form/buffer.rs`: plain `Delete` removes the character under the cursor in text fields.
- `docs/user/tui.md`: the answer panel paragraphs and the key table rows for *Panel* and *Dyrygent*.
- `docs/plans/2026-11-29-1003-feat-tui-answer-panel-polish-plan.md`: A4 (`Esc` leaves and folds) and A8 (new UI text in English).

---

## Planning Contract

### Key Technical Decisions

- KTD1. **One `ClearDraft` action on `Shift+Delete`, in the `Panel` context of the key map.** `Key` gains a form that lists `Shift` on a non-character key (`Shift+Delete`). `Key::matches` requires `Shift` when the key lists it and ignores `Shift` as today when it does not, and `Key::display` writes `Shift+`. No existing row lists `Shift`, so no current lookup changes. One row in `Context::Panel`, under the help section *Task*, names the chord for the panel's help (A13). Not taken: a raw-event rule beside `is_newline`. That rule exists because the new line has several keys that depend on the terminal; this chord has one key, and a real row gives help, `key_of` and `check_consistency` for free.
- KTD2. **The shared field engine clears the field, but only in the choosers that opt in.** `Chooser` gets a builder flag in the style of `confirming_submit()`. In an opted-in chooser, `ClearDraft` in `on_fields_key` empties the field with the keys when it holds a draft (A12), keeps the focus on it, and returns a new `ChooserAction::Cleared`. The emptied field is no longer proposed and loses its error. Every other chooser lets the key fall through to the field edit, where `Delete` with `Shift` still removes one character, as today. The send confirmation needs no change: `on_confirm_key` already ignores a key with modifiers (R6, AE6). Not taken: matching the chord in each owner (the chat, the panel entry, the conductor box), because three copies of one field rule drift apart. Not taken: the chord in every chooser, because the Scope Boundaries keep the other forms' keys.
- KTD3. **Owners map `Cleared` to the bar notice and to "no draft".** The chat treats it as an edit (`Chat::edited` drops the send key and the error) and returns a new `ChatEffect::Cleared`. A panel entry treats it as an edit of its chooser or composer (`sent`, `key` and `error` reset, as for `ChooserAction::None`) and returns a new `PanelEffect::Cleared`. The application turns `PanelEffect::Cleared` and the conductor's `Cleared` into the notice of A10. The application already calls `sync_draft` after every panel key and every conductor key, so the remembered draft of the task follows (R7). Owners that never opt in map `Cleared` like `None`.
- KTD4. **The box of drafts without a waiting is cleared by the panel, not by the field engine.** In `WaitingPanel::on_key`, in the branch without entries, `Cancel` only collapses and `ClearDraft` removes every draft that `leftovers()` lists (A11), then returns `PanelEffect::Cleared`. With nothing listed, the key does nothing. The panel is then empty, so `panel_focused()` turns false and the box goes away (A4).
- KTD5. **Text that names the chord reads it from the key map.** The *Szkic bez oczekiwania* line, the hint line of *Wiadomość do agenta* and the conductor's typing hints build the key name with `key_of(Context::Panel, Action::ClearDraft)`, as the conductor's other hints use `key_of`. A later key change then cannot leave a stale name (R8).

### Assumptions

- A10. **Notice.** The bar says `draft cleared` with `Severity::Success`. Not taken: `Warning`, the severity of `PanelEffect::Notice`, because it means "not done"; Polish text, because A8 keeps new text in English.
- A11. **What the box clears.** `Shift+Delete` on *Szkic bez oczekiwania* removes every draft the box lists. With the server's forms and no form on offer, that list includes the draft of *Wiadomość do agenta* (`WaitingPanel::leftovers`), so that draft goes too. The old `Esc` cleared only the drafts of waitings that went away (`WaitingPanel::on_key` clears `released`), so it left that listed draft in the box; R3 asks for every listed draft. Not taken: clearing only the drafts of waitings that went away, because a listed draft would stay and the box would not go away, against R3.
- A12. **What counts as a draft in a field.** A field holds a draft when `ChooserField::is_drafted` says so. A blank field, or a field that still holds the conductor's proposed or preset value, holds no draft, and `Shift+Delete` does nothing there, with no notice (R6). Not taken: emptying a proposed value too, because R6 makes "no draft" a no-op and `is_drafted` is the definition the quit warning already uses.
- A13. **Where help lists the chord.** One row in `Context::Panel`. The panel's help (focus on the actions) lists it, and the hint lines of the agent message and the conductor box name it (KTD5). `Context::Panel` is also the help context of every other chooser while its keys are not in a field (the new-task and repositories forms, the action forms, *Harness*, *Limit*), so the row's description limits the chord to replies to the agent and the conductor, as other rows name their place ("zakładka Dyrygent: …"). Not taken: a row in `Context::Form`, because that context is the help of typing in every form, and there `?` is text, so the row would add nothing for the reply fields. Not taken: a new key-map context for reply forms, because one row with a limited description does the job.
- A14. **Where the chord is matched.** In the key map as a real row (KTD1), in the shared field engine behind an opt-in flag (KTD2), and in the panel for the box without a waiting (KTD4). The alternatives not taken are on those KTDs.

### Sequencing

U1 first (the action and the key). U2 next (the field engine). U3 and U4 build on U2 and touch different files, so either order works. U5 last (the user documentation).

### Risks

- **Terminals.** Most terminals send `Shift+Delete` as `CSI 3;2~`, which crossterm reports as `Delete` with `Shift`. Where a terminal or multiplexer drops `Shift`, the key is a plain `Delete` and removes one character (A7). The plan adds no fallback chord.
- **A new `ChooserAction` variant reaches every owner.** The compiler lists each `match`. Owners outside R1 (`stepped.rs`, `actions.rs`, `harness.rs`, `limit.rs`, `new_task/mod.rs`, `repositories.rs`) get an arm that does what `None` does. They never receive `Cleared`, because they do not opt in.

---

## Implementation Units

### U1. Shift on keys and the `ClearDraft` action

- **Goal:** the key map knows `Shift+Delete` as `ClearDraft` in the panel, and help shows it.
- **Requirements:** R2, R5, R8; KTD1, A13.
- **Dependencies:** none.
- **Files:** `src/tui/keymap.rs`; tests in `tests/integration/tui_state.rs` (module `foundations::key_map`).
- **Approach:**
  1. Add the `Key` constructor for a non-character key with `Shift`, and teach `matches` and `display` about it (KTD1). Update the `Key::Press` doc comment ("Shift is never listed").
  2. Add `Action::ClearDraft` with its doc comment, and put it in `Section::Task` in `section_of`.
  3. Add one `Context::Panel` row with an empty label and an English description that names where it works (A13): in a reply to the agent or the conductor, clear the field's text; on *Szkic bez oczekiwania*, remove those drafts; the terminal must report `Shift`.
- **Patterns to follow:** the `Newline` row and its description; `Key::alt` and `Key::ctrl_code` as constructors.
- **Test scenarios:**
  - `Shift+Delete` in the `Panel` stack looks up `ClearDraft`. Plain `Delete`, `Ctrl+Shift+Delete` and `Alt+Shift+Delete` look up nothing.
  - The help of the `Panel` stack lists `Shift+Delete` under *Task*. The help of the `Form` stack does not list it.
  - The existing `the_table_is_consistent` test still passes with the new row.
- **Verification:** the key-map tests pass and no existing lookup changes.

### U2. The field engine clears a field

- **Goal:** an opted-in chooser empties the field with the keys on `ClearDraft` and says so; every other chooser is unchanged.
- **Requirements:** R2, R5, R6; KTD2, A12.
- **Dependencies:** U1.
- **Files:** `src/tui/chooser.rs`; the `ChooserAction` matches in `src/tui/stepped.rs`, `src/tui/task_app/actions.rs`, `src/tui/task_app/harness.rs`, `src/tui/task_app/limit.rs`, `src/tui/task_app/new_task/mod.rs`, `src/tui/task_app/repositories.rs`; tests in `tests/integration/tui_state.rs` (module `foundations::chooser_state`). This seam proves the field rule without a terminal. It does not prove what an owner does with the result; U3 and U4 test that.
- **Approach:**
  1. Add the opt-in builder flag and keep it through `rebuilt`, as the other flags are kept.
  2. Add `ChooserAction::Cleared`. Handle `ClearDraft` in `on_fields_key` before the field edit, only when the flag is on (KTD2). Without the flag, the key goes on to `edit_field` as today.
  3. Add a `ChooserField` method that empties the value and resets `proposed`, `error` and `narrowed_by`. The existing `note_changes` then queues `FormEvent::Edited` and the resize.
  4. Give each owner outside R1 an arm for `Cleared` that does what `None` does.
- **Patterns to follow:** `confirming_submit()` and `with_inputs_layout()` for the flag; `ChooserField::paste` for resetting the field state after an edit.
- **Test scenarios:**
  - An opted-in chooser with two fields and text in both: `Shift+Delete` in the second field returns `Cleared`, empties only that field, keeps the keys on it (`is_typing`), and keeps the highlighted entry.
  - With shared fields (one note for an option menu), clearing the note keeps the highlighted option. Covers AE2 at the field level.
  - A blank field and a field with an untouched proposed value: `Shift+Delete` returns `None` and changes nothing.
  - Covers AE5. A field with `abc` and the cursor on `b`: plain `Delete` leaves `ac`.
  - A chooser without the flag: `Shift+Delete` in a field with `abc` and the cursor on `b` leaves `ac`.
  - Covers AE6. With the send confirmation open, `Shift+Delete` changes nothing and the confirmation stays. `Esc` then closes it with the text kept.
  - `Shift+Delete` with the keys on the list of entries returns `None`.
- **Verification:** the chooser tests pass, and the new-task and repositories form tests pass unchanged.

### U3. The answer panel: the agent message, a waiting's fields, and the box without a waiting

- **Goal:** `Shift+Delete` clears the agent message, a waiting's text field and the box of drafts without a waiting; `Esc` keeps every draft.
- **Requirements:** R1–R7; KTD2, KTD3, KTD4, KTD5, A4, A10, A11.
- **Dependencies:** U2.
- **Files:** `src/tui/task_app/panel/chat/mod.rs`, `src/tui/task_app/panel/chat/keys.rs`, `src/tui/task_app/panel/chat/view.rs`, `src/tui/task_app/panel/state.rs`, `src/tui/task_app/panel/request.rs`, `src/tui/task_app/panel/app.rs`; tests in `tests/integration/tui_panel.rs` (with the server's forms) and `tests/integration/tui_state.rs` (module `task_app_waiting`, without them). Both seams drive the whole application with key events, so they prove the notice and the quit draft too. They do not prove what a real terminal sends (A7).
- **Approach:**
  1. Turn the flag on for the chat's chooser, the entry's chooser and the entry's composer. Each place that makes a new one needs it: `Entry::build`, `Entry::empty_written_field` (it makes a new chooser after the text of action 0 is sent), and the rebuild where a missing composer is created. `rebuilt` keeps the flag.
  2. Map `Cleared` in `Chat::on_key`, in the entry's composer and chooser branches of `WaitingPanel::on_key`, and in `on_forms_key` (KTD3).
  3. Add `PanelEffect::Cleared` and handle it in `on_panel_key` with the notice of A10.
  4. In the branch without entries, make `Cancel` collapse without clearing and add the `ClearDraft` clear of KTD4.
  5. Build the *Szkic bez oczekiwania* line from the key map (KTD5): `Szkic bez oczekiwania — skopiuj; Shift+Delete go usuwa`.
  6. Add the clear hint to the hint line under *Wiadomość do agenta* (`Ctrl+J nowa linia · Enter wysyła` in `chat/view.rs`), with the key from KTD5 and an English label (A8).
- **Execution note:** first change the end of `a_waiting_that_goes_away_while_typing_folds_the_panel_and_keeps_the_draft` in `tests/integration/tui_state.rs`, which dismisses the box with `Esc`. It must now show that `Esc` keeps the drafts and `Shift+Delete` removes them.
- **Patterns to follow:** `Chat::paste` for the "an edit drops the key" rule; the existing `PanelEffect::Notice` arm in `on_panel_key`.
- **Test scenarios:**
  - Covers AE1. With the server's forms, two lines typed into *Wiadomość do agenta*, then `Shift+Delete`: the box is empty and still has the keys, the latest notice is `draft cleared`, and the task has no draft (`has_drafts()` is false), so `q` warns about nothing.
  - After a send of the agent message fails with a retryable error (the key is kept), `Shift+Delete`, new text and `Enter` with the confirmation send under a new key, not the old one (R7).
  - Covers AE2. A question with options, a highlighted option and a typed note: `Shift+Delete` in the note empties it, the option stays highlighted, and the draft of *Wiadomość do agenta* is unchanged.
  - Covers AE4. With the server's forms and a waiting that went away with a draft, plus a draft of *Wiadomość do agenta* listed in the box: `Esc` folds and both drafts are still listed after `Tab`. `Shift+Delete` removes both, the panel is no longer present, and the task has no draft.
  - Without the server's forms (the updated existing test): `Esc` on the box keeps the draft. `Shift+Delete` removes it and the box goes away.
  - Without the server's forms, after the text of action 0 is sent, text typed into a field of the same waiting and `Shift+Delete` leave the field empty.
  - Covers AE6. With the send confirmation of the agent message open, `Shift+Delete` changes nothing. `Esc` closes the confirmation with the text kept.
  - A render of the box shows `Shift+Delete go usuwa` and not `Esc go usuwa`.
  - A render of *Wiadomość do agenta* shows `Shift+Delete` in its hint line.
- **Verification:** the panel tests pass, and no panel text still says that `Esc` removes a draft.

### U4. The conductor box on *Dyrygent*

- **Goal:** `Shift+Delete` clears the conductor's text box while it has the keys, and only then.
- **Requirements:** R1, R2, R4, R6, R7, R8; KTD2, KTD3, KTD5, A5, A10.
- **Dependencies:** U2.
- **Files:** `src/tui/task_app/tabs/conductor.rs`; tests in `tests/integration/tui_state.rs` (module `task_app_conductor`) and the conductor key-line test in `tests/integration/tui_render.rs`.
- **Approach:**
  1. Turn the flag on in `new_composer`, so a composer made again by `set_draft` keeps it.
  2. Map `Cleared` in `on_conductor_typing_key` to the notice of A10. `sync_draft` already runs after the key.
  3. Add the clear hint to `key_line` while typing, with the key from KTD5 and an English label (A8).
  4. Update the module doc that says `Esc` leaves the box with the text kept, so that it also names `Shift+Delete`.
- **Patterns to follow:** the existing `named(...)` hints in `key_line`.
- **Test scenarios:**
  - Covers AE3. Text typed into the conductor box, then `Shift+Delete`: the box is empty and still has the keys, the notice is `draft cleared`, and the task has no draft.
  - Covers AE3. Text typed, `Esc`, the tab shows `✎ szkic: …`, then `Shift+Delete`: the draft is still there and nothing is cleared.
  - The key line while typing contains `Shift+Delete`.
- **Verification:** the conductor tests pass, and the `✎ szkic` line goes away after a clear.

### U5. User documentation

- **Goal:** `docs/user/tui.md` says how to clear a reply draft and no longer says that `Esc` removes one.
- **Requirements:** R8; A7.
- **Dependencies:** U3, U4.
- **Files:** `docs/user/tui.md`.
- **Approach:**
  1. In the answer panel paragraphs, add one sentence: `Shift+Delete` in a text field empties it, and on *Szkic bez oczekiwania* it removes those drafts. Note that the terminal must report `Shift`.
  2. In the keys table, add `Shift+Delete` to the *Panel* row and to the *Dyrygent* row (in the text box, after `c`).
- **Test expectation:** none — documentation only.
- **Verification:** a search of `docs/user/tui.md` finds `Shift+Delete` in the panel text and both table rows, and no sentence says that `Esc` removes a draft.

---

## Verification Contract

| Gate | Command or check | Proves |
|---|---|---|
| Build | `cargo build --workspace --bins` | the new action and variants compile in every owner |
| Tests | `cargo test --workspace --locked` (what CI runs), with `ORCHESTRATOR_ACTION_ID` unset | U1–U4 scenarios and every existing TUI test, including the key-map consistency test |
| Text sweep | search `src/tui` and `docs/user/tui.md` for `Esc go usuwa` and for text that says `Esc` removes a draft | R8 |

`--include-ignored` is not needed: no change touches process lifecycle, `claude` or Kubernetes. Inside a Narsor action, `ORCHESTRATOR_ACTION_ID` leaks into `conductor_invoke::claude_runs_read_only_in_the_workspace_without_an_action_attempt` and fails it; that failure is not part of this change.

## Definition of Done

- Every gate of the Verification Contract passes.
- U1–U5 are done, and each scenario named in a unit has a test or, for U5, the text check.
- AE1–AE6 each have at least one test that covers them.
- The TUI forms outside R1 behave as before: their existing tests pass unchanged.
- No code from an abandoned attempt is left in the diff.
