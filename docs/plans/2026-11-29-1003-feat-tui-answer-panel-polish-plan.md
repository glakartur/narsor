---
title: TUI Answer Panel Polish - Plan
type: feat
date: 2026-11-29
topic: tui-answer-panel-polish
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# TUI Answer Panel Polish - Plan

## Goal Capsule

- **Objective:** An operator who answers a task in the `narsor` TUI sees which kinds of reply the panel offers and which one is active, switches between them with one clear key pair, reads the agent's question without scrolling when it is short, and cannot send an option answer that has no option.
- **Product authority:** Active scope is the answer panel at the bottom of the task details (the form panel, `TaskSummary.panel`). The request notes are the authority. Other panels, the action panel menu, the Web UI and the server-side form offer are not active scope (A1).
- **Open blockers:** None. Each unclear point has a recorded assumption (A1–A10).
- **Product Contract preservation:** Product Contract unchanged; the three deferred questions are settled as A9, A10 and in KTD3.

---

## Product Contract

### Summary

Five changes to the answer panel. A panel the operator leaves folds to one line, `[TAB] answer`. The kinds of reply sit as named items on the top border of the panel, with the active one marked, instead of the `1/3` counter. `PageUp` / `PageDown` switch between the kinds, not `Esc`. The panel for a question with options gets one note field that always belongs to a chosen option. The agent's question shows in full up to 5 lines; a longer one folds and behaves like a long entry in the conversation.

### Problem Frame

Today the panel opens with a line such as `1/3 · Esc przełącza`. The counter does not say what the three forms are. `Esc` does two jobs: it switches forms and, in other panels, folds the panel. A panel of one kind cannot be folded by `Esc`. The question panel has a text field per option, so text can sit on an option that is not the answer. The question text scrolls inside a small pane with `g` / `G`, which hides short questions behind a scroll and has no way to jump to the question from the fields. `PageUp` / `PageDown` currently scroll that text (`description_scroll` in `src/tui/chooser.rs`), so they are free to move once the text no longer scrolls.

### Key Decisions

- **Folded state is one line, `[TAB] answer`, in English.** It stands for the whole panel, whatever the kind of reply. Governs R1, R2. (A2)
- **Kind titles go on the top border, active one marked in the style of the details tabs.** No new visual language. Governs R3, R4. (A3)
- **`PageUp` / `PageDown` replace `Esc` for switching, and `Esc` takes over the leave-and-fold job.** Governs R5, R6. (A4)
- **The note field belongs to the highlighted option; no option, no text.** Free text is the job of the free conversation form. Governs R8, R9. (A5)
- **Long question text reuses the conversation's fold behavior.** Governs R10–R12. (A6)

### Requirements

**Folding**

- R1. When the operator leaves the answer panel, the panel folds to one line that reads `[TAB] answer`. Drafts of every form stay.
- R2. `Tab` on the folded line gives the keys back to the panel and unfolds it on the form that was shown last. A new waiting unfolds as before (A2).

**Kinds of reply on the top border**

- R3. The top border of the panel lists every kind of reply on offer (for example `Answer`, `Chat`, `Action`), each as a visible item, in the order the server offers them. The `n/m` counter is removed.
- R4. The active kind is marked so it reads without colour too (same device as the active tab of the details, which also uses bold or reverse plus colour). A panel with one kind shows that one item, marked.

**Switching**

- R5. `PageDown` shows the next kind and `PageUp` the previous one, round. They work from a field too. With one kind they do nothing.
- R6. `Esc` no longer switches kinds. `Esc` leaves the panel and folds it as `Tab` does (R1). Where a field has its own `Esc` (a reader, a confirm), that use stays (A4).
- R7. `docs/user/tui.md`, `?` help and the bar show the new keys. No text still names `Esc przełącza`.

**Question with options**

- R8. The panel for an agent question with options has exactly one note field for the whole panel, shown under the options. Its text is sent with the highlighted option.
- R9. Text cannot be sent without an option. Sending needs a highlighted option; the note is optional. Text typed with no option applies is refused with a notice that points at the free conversation kind (A5).

**Question text**

- R10. The question text shows in full when it takes 5 lines or fewer at the current width. It has no `g` / `G` scrolling, and `PageUp` / `PageDown` no longer scroll it.
- R11. A question longer than 5 lines shows its first 5 lines and a mark that more text exists, like a long entry in the conversation. The question is a stop in the arrow-key walk through the form fields; where it stands, a `>` marker shows it.
- R12. `Enter` on the question stop expands it to the full text and `Enter` again folds it. An expanded question that is taller than the room shows as much as fits and the panel scrolls with the cursor (A6).

### Acceptance Examples

- AE1. **Covers R1, R2.** Given the answer panel has focus with a typed draft, when the operator presses `Tab`, the panel shows one line `[TAB] answer`. When they press `Tab` again, the panel is back with the draft.
- AE2. **Covers R3, R4.** Given the server offers answer, chat and action, the top border shows the three names and the active one is marked; no `1/3` appears.
- AE3. **Covers R5, R6.** Given the panel is on `Answer`, when the operator presses `PageDown`, `Chat` is active. When they press `Esc`, the panel folds and the kind does not change.
- AE4. **Covers R8, R9.** Given a question with three options, when the operator types a note on option 2 and presses `Enter`, the answer sent is option 2 with the note. When the operator picks the free conversation kind instead, the text goes to the agent as a message.
- AE5. **Covers R10, R11, R12.** Given a question of 3 lines, all 3 show and `g` / `G` do nothing. Given a question of 12 lines, 5 show with a "more" mark; the arrows reach the question and `>` marks it; `Enter` shows all 12 and `Enter` again folds it.

### Scope Boundaries

- The server-side offer of forms and the protocol (`narsor_protocol::panel`) do not change.
- The action panel (`Ctrl+.`) and the task list keep their keys.
- Panels of other waitings (approval, problem, failed step) get R1–R7 because they share the panel. R8–R12 apply only to the agent-question panel with options (A1, A5).
- Mouse handling of the new items is deferred; keys are the contract.

### Outstanding Questions

#### Deferred to Planning

- How the top-border items are drawn when the border is narrower than all the titles (shorten, scroll, or drop to the active one).
- Whether the folded line shows an attention mark when a new waiting arrives while folded.
- The exact "more" mark text of a folded long question, reusing the conversation's wording.

### Assumptions

- **A1. Scope.** R1–R7 apply to every panel that has the form switcher; R8–R12 only to the agent question with options. Not taken: limiting all five to the question panel, which would leave the other panels with the old `Esc` and two key sets.
- **A2. Folded line.** `[TAB] answer` is the one line for every waiting kind and has no counts. Not taken: a line per kind of waiting, which the request does not ask for.
- **A3. Marking.** The active title reuses the details tab marking. Not taken: brackets around the title, which would collide with the `[TAB]` key hint style.
- **A4. `Esc`.** `Esc` leaves and folds like `Tab`. Not taken: `Esc` doing nothing (leaves the key unused and surprises), or keeping a switch role (the request moves it off).
- **A5. Note field.** One field for the highlighted option; the text stays when the highlight moves, and goes with the option highlighted at send time. Not taken: a field per option (the old design) or a note per option kept separately (more state, not asked for). No highlighted option means no field to type in.
- **A6. Long question.** First 5 lines when folded, as the conversation folds long entries. Not taken: 5 lines minus one for a "more" row; planning may adjust to the conversation's exact rule.
- **A7. `g` / `G`.** Removed from the question text only; other panels keep them.
- **A8. Language.** New UI text is English (`[TAB] answer`); existing Polish strings stay.
- **A9. Narrow border.** When the titles do not fit the top border, show only the active title, then cut it with `…` if it still does not fit. Not taken: scrolling the titles (state and keys for a rare case) or shortening every title (names get unclear).
- **A10. Folded line and new waiting.** The folded line stays `[TAB] answer`, with no attention mark. A new waiting unfolds the panel (R2), so nothing hides. Not taken: a mark on the folded line (a second state with no use case).

---

## Implementation Plan

### Research Findings

- `src/tui/task_app/panel/header.rs` builds the `n/m · Esc przełącza` line (`position_hint`). It is called from `src/tui/task_app/panel/state.rs` (two render sites near lines 1391 and 1587). The switcher with `next()`, `position()` and `len()` lives in `src/tui/task_app/panel/switcher.rs`.
- `PanelState::on_forms_key` in `state.rs` makes `Esc` call `switcher.next()`. `PanelState` already has `collapsed` / `is_collapsed()`. `on_panel_key` in `src/tui/task_app/panel/app.rs` makes `Tab` / `BackTab` give the focus back to the list.
- The question text is the `Opis` pane of `Chooser` in `src/tui/chooser.rs` (`description_scroll`, `PageUp` / `PageDown` handlers near line 1166, render near line 1800). Each item has its own `fields`; `carry_over` copies drafts when the items refresh.
- The conversation folds a long entry to `SPEECH_PREVIEW_LINES = 5` lines (`src/tui/conversation.rs`) and has a cut note. Reuse that constant and wording.
- Active-tab marking is in `src/tui/style.rs` (bold / reverse plus colour). Reuse the same role.
- Docs to update: `docs/user/tui.md` (the paragraph about `1/2 · Esc przełącza`), `?` help and bar text in `src/tui/keymap.rs`.

### Key Technical Decisions

- **KTD1. Fold with the existing `collapsed` state.** `Tab` and `Esc` both set the panel focus off and fold. No new state machine.
- **KTD2. Titles come from `PanelFormKind`.** The title text maps from the kind in one function next to the switcher; an unknown kind gets a neutral title. The protocol does not change.
- **KTD3. Narrow border: see A9. Folded attention mark: see A10. "More" mark text: reuse the conversation's cut wording.**
- **KTD4. One note field per option panel.** The chooser keeps one field for the whole panel instead of one per item. The highlighted option decides which option the note joins at send time (A5).
- **KTD5. Question is a focus stop, not a scroll pane.** The chooser gets a `Question` stop at the top of the arrow walk, with a folded / expanded flag. The `description_scroll` state is removed for the agent-question panel only (A7).

### Implementation Units

**U1. Fold and unfold with `Tab` / `Esc`** (R1, R2, R6)
- Files: `src/tui/task_app/panel/app.rs`, `src/tui/task_app/panel/state.rs`, `src/tui/task_app/panel/request.rs` if the request type needs a variant.
- Approach: `Esc` in `on_forms_key` leaves the panel and folds, as `Tab` does, unless a field has its own `Esc` (reader, confirm). Render the folded form as the single line `[TAB] answer`. `Tab` on the folded line gives the focus back and unfolds on the last shown form. Drafts stay in the existing per-form state.
- Test file: `src/tui/task_app/panel/state.rs` (existing test module).
- Scenarios: AE1 (draft kept over fold and unfold); `Esc` folds and does not change the kind (AE3); `Esc` inside a confirm still closes the confirm only.

**U2. Kind titles on the top border** (R3, R4, R7)
- Files: `src/tui/task_app/panel/header.rs` (replace `position_hint` with a title-list builder), `src/tui/task_app/panel/state.rs` (render sites), `src/tui/task_app/panel/switcher.rs` if it needs a titles accessor.
- Approach: build border spans from the switcher: all titles in server order, the active one in the details-tab style. One kind: one marked item. Apply A9 when narrow.
- Test file: `src/tui/task_app/panel/header.rs`. Replace the `position_hint` test.
- Scenarios: AE2 (three titles, one marked, no `1/3`); the mark reads without colour (assert the modifier); narrow width falls to the active title; one kind.

**U3. `PageUp` / `PageDown` switch kinds** (R5, R6, R7)
- Files: `src/tui/task_app/panel/state.rs` (`on_forms_key`), `src/tui/task_app/panel/switcher.rs` (add `prev()`), `src/tui/keymap.rs` (help and bar text), `docs/user/tui.md`.
- Approach: handle `PageDown` / `PageUp` before the slot dispatch so they work from a field. With one kind they do nothing. Remove the `Esc przełącza` strings everywhere.
- Depends on: U1, U2, and U5 (the chooser must stop using these keys first).
- Scenarios: AE3 (round trip next and previous; works from a text field; one kind is a no-op).

**U4. One note field for the option panel** (R8, R9)
- Files: `src/tui/chooser.rs`, `src/tui/task_app/panel/state.rs` for the submit path.
- Approach: for the agent-question panel with options, the chooser holds one note field shown under the options. The text stays when the highlight moves. Submit sends the highlighted option with the note. With no highlighted option, typing is refused with a notice that names the free conversation kind.
- Test file: `src/tui/chooser.rs` (existing test module).
- Scenarios: AE4 (note on option 2 goes with option 2; note stays after the highlight moves and goes with the new option); no option gives the notice and no send; empty note is allowed.

**U5. Question text without scroll, with fold** (R10, R11, R12)
- Files: `src/tui/chooser.rs` (remove `description_scroll` use for the question, add the `Question` stop and flag, change the render near line 1800), `src/tui/conversation.rs` (export or share the 5-line constant and the cut wording).
- Approach: at most 5 wrapped lines show in full. A longer text shows 5 lines plus the mark. The arrows reach the question stop and show `>`. `Enter` expands, `Enter` folds. An expanded text taller than the room shows what fits, and the panel scrolls with the cursor. `g` / `G` do nothing on this text; other panels keep them (A7).
- Test file: `src/tui/chooser.rs`.
- Scenarios: AE5 (3 lines full, `g` / `G` no effect; 12 lines show 5 plus mark; the arrows reach the question and `>` marks it; `Enter` expands and folds); `PageUp` / `PageDown` no longer scroll it.

### Sequencing

U5 and U4 first (they free `PageUp` / `PageDown` and reshape the chooser), then U1, U2, U3. U1 and U2 are independent of U4 and U5.

### Risks

- `Esc` changes meaning in panels of other waitings (A1). A user who knows the old key meets a new one; the help and `docs/user/tui.md` change in U3 covers it.
- Removing per-option fields changes draft carry-over in `carry_over` on refresh. Check that a refresh keeps the one note.
- Width and height maths of the folded question near small terminals: cover with a render test at a narrow width.

### Verification

`cargo test --workspace` must pass. Run the `narsor` TUI by hand on a question with options and on a long question to check the keys. Follow the testing rules in `AGENTS.md`: one happy-path test and 1–3 edge cases per unit, no tests of private helpers.
