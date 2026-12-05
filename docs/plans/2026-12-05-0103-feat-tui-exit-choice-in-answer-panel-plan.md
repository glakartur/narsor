---
title: "One exit choice: the answer panel for Wybierz wyjście - Plan"
type: feat
date: 2026-12-05
topic: tui-exit-choice-in-answer-panel
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# One exit choice: the answer panel for Wybierz wyjście - Plan

## Goal Capsule

- **Objective:** An operator who chooses the exit of a workflow step sees one view and one behaviour, whether they come from the `.` action menu or from the task details. That view shows the question in full when the operator needs it and wastes no rows.
- **Means:** The `.` entry *Wybierz wyjście* opens the answer panel of the task details on its *Action* form (KTD2). The stepped submenu of exits goes away in the TUI. The override goes out of *Wybierz wyjście* (KTD1). The answer panel gets a foldable, focusable question and loses its blank rows and its scroll keys (KTD7, KTD8).
- **Product authority:** Artur's request of 2026-12-05 (the two screens and the three notes, quoted in Problem Frame). Each point the request did not settle is an assumption in Key Decisions or in Key Technical Decisions, also posted as a resolved `[A<n>]` thread on the pull request.
- **Authority order:** the Requirements (R) win on product behaviour; a KTD wins on mechanism inside its R; a unit overrides neither.
- **Execution profile:** one implementation pull request, units U1 to U6 in order. No protocol type changes (KTD3). This document's pull request holds only the plan.
- **Stop conditions:** stop and ask on the pull request when an implementation step needs a new field in `narsor-protocol`, a change to what the server accepts at the send (`require_available`, `check_override_state`), or a change to the web client's code. Each one is outside the plan.
- **Finish:** `ce-work` builds the units and runs the Verification Contract; a person reviews and merges.
- **Open blockers:** None. The one question for the person (Q1, the forced jump of a running task) has its answer: option 1, recorded in Key Decisions.

---

## Product Contract

### Summary

*Wybierz wyjście* in the `.` menu stops being a second, different form. It opens the answer panel of the task on its *Action* form, which lists the exits of the current step. The override leaves this action; a forced jump to any step is *Zmień krok*. The answer panel shows up to 5 lines of the question; a longer question folds, takes the cursor with `↑` from the first choice, unfolds with `Enter` and scrolls. Rows that hold only the divider `│` and the `g`/`G` keys go away.

### Problem Frame

Two paths lead to the same operation: the operator picks the exit of the current workflow step by hand. Today they show two different forms.

From the `.` menu:

```
╭ Akcje › Wybierz wyjście · krok 1 z 2 ───────
│   Akcje                          │  Opis
│   | 1 | abandon → cancelled      │
│     2   answered → brainstorm    │  Stop the
│     3   Override: dowolny stan   │  Przechod
```

From the task details (the answer panel):

```
 ? Pytanie · requirements_questions · 3m  Action

 Questions wait for you on the pull request https://g
 resolve the threads: the agent does it. To answer a

 uzasadnienie: 1 open threads wait for the person. ▾ g/G przewija

   Akcje             │  Opis
   | 1 | answered    │
     2   abandon     │  The questions have answers on
                     │
                     │
                     │
                     │
                     │
```

The answer panel is the more complete view: it shows the question, the reason and the description of each exit. The `.` form shows none of that, and it adds *Override: dowolny stan*, which is not an exit of the step. Artur's notes:

1. *Override: dowolny stan* is not part of *Wybierz wyjście*; *Zmień krok* does that. Remove it from this menu.
2. Both paths lead to the same operation, so they must not do it in different ways. The answer panel view is the more complete one, and `.` → *Wybierz wyjście* must open it.
3. In the answer panel: drop the extra rows that hold only `│`; remove `g/G przewija` and the `g`/`G` keys; show up to 5 lines of the question; a longer question shows like a speech in the conversation (its first 5 lines), takes the focus with `↑` on the first choice, folds and unfolds with `Enter`, scrolls with the arrows and `PgUp`/`PgDn` when unfolded and still too tall, and gives the focus to the next field with `↓` after its last line.

The code today (see Sources): the server builds the `.` submenu of exits and the override in one function, and the answer panel's *Action* form in another. For a task that waits on nothing, the panel's *Action* form holds one choice, *Wybierz wyjście*, which opens the `.` submenu. The agent's question with a menu already has a foldable, focusable question; other forms show at most 4 context rows and scroll them with `g`/`G`.

### Key Decisions

- **The override leaves *Wybierz wyjście* in the offer of the server, for every client.** The server builds the menu for the TUI and the web client alike, so a TUI-only filter would leave the two clients different. The forced transition stays in the protocol and in `narsor-cli task transition --override`. Not taken: hide it only in the TUI (clients diverge); delete the forced transition from the API (a public contract change nobody asked for). Governs R1, R2.
- **`.` → *Wybierz wyjście* opens the answer panel; the stepped submenu of exits goes away.** One view for one operation, per note 2. Not taken: restyle the stepped submenu to look like the panel (two implementations stay and drift again); show the panel as a floating window over the list (a third view). Governs R3, R4, R5.
- **The label stays *Wybierz wyjście*.** The request says "Wybierz akcję" once and *Wybierz wyjście* elsewhere; the plan of 2026-12-04 chose *Wybierz wyjście* to tell it from *Zmień krok*. Not taken: rename to *Wybierz akcję* (it undoes that choice and names no exit). Governs R3.
- **For a task that waits on nothing, the panel's *Action* form lists the exits themselves.** Today its only choice opens the `.` submenu; with R3 that would be a loop. Not taken: keep the one choice (loop, or the old submenu stays alive). Governs R6.
- **A working agent keeps its manual exit, and the panel does not open by itself for it.** Today `.` offers the exits while the agent works, and the panel shows no form then. The capability stays; the panel shows the *Action* form for a working task only when `.` → *Wybierz wyjście* asks for it. Not taken: drop the exit choice while the agent works (a capability nobody asked to remove); show the panel for every working task (changes the default view of every task). Governs R5, R7.
- **A running task has no forced jump in the TUI or the web client; the operator stops the task, then uses *Zmień krok*.** Artur answered Q1 with option 1 on 2026-12-05 ([thread](https://github.com/glakartur/narsor/pull/180#discussion_r4808008904)). The CLI keeps `task transition --override`. Not taken: extend *Zmień krok* to a running task (separate work: the step change relies on a stopped runner); keep the override in the `.` menu under *Zmień krok* while the task runs (a second path to the same operation, against note 2). Governs R1, R2.
- **The question rules hold for every form of the answer panel that has a question.** The request shows the *Action* form of a wait, but the same panel draws the answer, permission and entry-limit forms; one rule for all keeps them alike. It reuses the existing behaviour of an agent's question with a menu. Not taken: only the *Action* form (two behaviours in one panel). Governs R9–R14.
- **`g`/`G` leave only the answer panel.** The note is about the panel; other views (lists, transcript, help) keep their keys. Not taken: remove `g`/`G` from the whole TUI (out of scope). Governs R15.
- **The whole context of the wait is the question.** The reason line (`uzasadnienie: …`) and the other context lines count in the 5 lines and fold with the text. Not taken: keep the reason outside the fold (one more rule, and it can be long too). Governs R9.

### Requirements

**The exit choice**

- R1. *Wybierz wyjście* lists only the exits the workflow declares for the current step; it has no *Override: dowolny stan* entry, in the TUI and in the web client.
- R2. The forced transition stays available through `narsor-cli task transition --override --reason`, and the server keeps accepting it as today.
- R3. Choosing *Wybierz wyjście* in the `.` menu closes the menu and opens the details of the task with the answer panel unfolded, focused, on its *Action* form, the cursor on the first exit.
- R4. The `.` menu has no submenu of exits any more; an exit is chosen and sent only from the answer panel.
- R5. The `.` menu offers *Wybierz wyjście* exactly when the answer panel can show the *Action* form of that task; the two never disagree.
- R6. The *Action* form of a task that waits on nothing (an agent at work, a stopped task) lists the declared exits as its choices, each with its description and target state, and sends the chosen exit as the transition `.` sent before.
- R7. While the agent works, the answer panel stays as it is today until the operator opens it with `.` → *Wybierz wyjście*; then it shows the *Action* form only.
- R8. When the task waits on a step whose answer is the choice of an output, the *Action* form is the form of that wait (today's panel), and choosing an exit answers the wait.

**The question in the answer panel**

- R9. A question of up to 5 lines (at the panel's width) shows whole and is not a stop of the cursor.
- R10. A question of more than 5 lines shows folded: its first 5 lines and a line that says how many lines are hidden and that `Enter` shows all, as a long speech shows in the conversation.
- R11. `↑` on the first choice of the form moves the focus to a long question, marked as the agent's question with a menu marks it today.
- R12. With the focus on the question, `Enter` unfolds it, and `Enter` again folds it.
- R13. An unfolded question taller than its room scrolls with `↑`/`↓` and `PgUp`/`PgDn` while it has the focus.
- R14. `↓` on the last line of the question (folded, or unfolded and scrolled to its end) moves the focus to the first choice of the form.

**Rows and keys**

- R15. The answer panel has no keys that scroll its context and no `▾ g/G przewija` hint; the help window does not list such keys for the panel. Today these keys are `Home`/`End`: the hint still names `g`/`G`, which the panel no longer binds.
- R16. The answer panel takes only the rows its content needs: no row below the choices and their description holds only the divider `│`.

### Acceptance Examples

- AE1. **Covers R1, R3, R8.** Given a task waiting in `requirements_questions` for an output (`answered`, `abandon`), when the operator presses `.` and chooses *Wybierz wyjście*, then the details open with the answer panel on its *Action* form, the cursor on `answered`, the question and the reason above it, and no *Override* entry anywhere.
- AE2. **Covers R6, R7.** Given an agent at work in a step with exits `done → review` and `abandon → cancelled`, when the operator chooses `.` → *Wybierz wyjście*, then the answer panel opens with those two exits; choosing `done` and confirming sends the same transition as before. When the operator leaves the panel, the details of the working task show no panel form again.
- AE3. **Covers R5.** Given a task whose panel shows a failed step or a proposal of the conductor (a panel of its own), when the operator opens `.`, then *Wybierz wyjście* is not offered.
- AE4. **Covers R9–R14.** Given a question of 12 lines in a panel 20 rows tall, when the panel opens, then 5 lines show with `› 7 more lines · Enter shows all`. `↑` on the first choice puts the focus on the question; `Enter` unfolds it; `↓` scrolls line by line and `PgDn` by a page; at the last line, `↓` puts the cursor on the first choice.
- AE5. **Covers R9.** Given a question of 3 lines, when the cursor is on the first choice and the operator presses `↑`, then the focus stays in the list.
- AE6. **Covers R15, R16.** Given the answer panel of AE1 with two exits, then the panel draws no row with only `│` under the second exit's description, and `g` and `G` do nothing in it.

### Scope Boundaries

- Not in scope: making *Zmień krok* available for a running task (Q1, answered: stop the task first).
- Not in scope: showing the target state (`→ cancelled`) in the choices of a wait form; the wait form shows what the workflow gives it, as today.
- Not in scope: the layout of the web client's panel; it gets only what the server changes (R1, R5, R6).
- Not in scope: `g`/`G` in other views of the TUI.
- Not in scope: the CLI.

### Dependencies / Assumptions

- The outputs of a wait step and the declared exits of that step are close but not always the same list. Confirmed in planning: the validator requires a choice for every transition label and a transition for every choice (`TransitionWithoutChoice`, `ChoiceWithoutTransition` in `crates/narsor-model/src/workflow/validator.rs`), so a step with outputs always has exits; but `transition_offer` keeps one exit per target state (`crates/narsor-engine/src/controller_protocol/service/tasks/view.rs`). R8 does not depend on equality: the *Action* form of such a wait is the wait's own form, with the wait's outputs, as today.
- The plan of 2026-12-04 (`docs/plans/2026-12-04-001-feat-task-exit-and-step-actions-plan.md`) has landed. Confirmed in planning: `manual_transitions` drops the override for a stopped task, and `step_menu` builds *Zmień krok*.

### Outstanding Questions

**Resolve Before Planning**

- None.

**Answered by the person**

- Q1. With the override gone from *Wybierz wyjście* (R1), a running task has no forced jump in the TUI or the web client: *Zmień krok* needs a stopped task, so the operator stops the task first. Answer (Artur, 2026-12-05): option 1, accept that (stop, then *Zmień krok*). See Key Decisions.

**Resolved in planning**

- How the TUI sends an exit chosen in the *Action* form of a task that waits on nothing: from the entries of the *Wybierz wyjście* offer the server already sends, with no protocol change. See KTD3.
- Where the blank `│` rows come from and how the height fits the content. See KTD8.
- How the panel keeps the *Action* form of a working task, and when it drops it (R7). See KTD4.

### Sources / Research

- `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs` — `transition_menu` builds the `.` submenu of exits and the *Override: dowolny stan* entry.
- `crates/narsor-engine/src/controller_protocol/service/tasks/panel.rs` — `offer_forms`, `action_form` (one *Wybierz wyjście* choice), `asks_the_owner` (no form while the agent works), `keeps_own_panel`.
- `src/tui/task_app/actions.rs` — `open_action`: the panel's *Action* choice opens the `.` menu today.
- `src/tui/task_app/panel/state.rs` — `Question`, `question_rows`, `on_question_key` (the foldable question of an agent's menu), `MAX_CONTEXT_ROWS`, `render_context` (`▾ g/G przewija`), `preferred_height`.
- `src/tui/chooser.rs` — `LIST_MIN_ROWS` and the divider drawn through the full height of the list area.
- `src/tui/conversation.rs` — `SPEECH_PREVIEW_LINES = 5`.
- `docs/user/tui.md` — the actions table and the forced jump text need an update.

---

## Planning Contract

Product Contract preservation: changed R15 only. It now names the keys the hint stands for (`Home`/`End`), because the panel no longer binds `g`/`G` (KTD7). No other requirement, key decision or acceptance example changed in meaning.

### Key Technical Decisions

- KTD1. **One server rule says whether a task has an exit choice now.** A new offer-only check in `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs` decides both whether `offer()` lists *Wybierz wyjście* and whether `action_form` in `panel.rs` adds the *Action* form, so the two cannot disagree (R5). For a working agent the server still adds no *Action* form (`asks_the_owner`, KTD4); there R5 holds through the TUI's local form of KTD4, which is built from the same offer. The check refuses when the task keeps its own panel (`keeps_own_panel`, AE3) or the state has no declared exits; otherwise it is today's `unavailable_reason(Transition)`. The check at the send (`require_available`, `check_override_state`) does not change, so `narsor-cli task transition --override` keeps working where the workflow allows it (R2). A wait whose answer is the choice of an output (`CompleteStep`, `ResolveOutput`) counts as an exit choice even when the runner check refuses, because its *Action* form is the wait's own form and stays (R8); such a step always has exits, because the validator gives every output a transition. Not taken: change `unavailable_reason(Transition)` itself (it is also the send check, so the CLI's forced jump from a state with no exits would be refused).
- KTD2. **The server keeps *Wybierz wyjście* as a submenu of the declared exits; only the TUI opens the panel from it.** `transition_menu` loses the override child and the override sentence of its description (R1), and keeps one child per exit with its `send`. The web client keeps drawing that submenu from its `.` menu, as Scope Boundaries ask. The TUI draws the entry as a leaf and, when chosen, closes the menu and opens the panel (R3, R4). This is one named exception to the rule of `docs/solutions/design-patterns/tui-panel-actions-from-server-offer-2026-11-13.md` that the TUI does not match on the action id: the TUI decides only where it shows the choice, never what the choice does. Not taken: make the entry a leaf for every client (the web client's *Action* form today is a button that opens the `.` menu, so the web client would loop); add a protocol field that tells a client to open the panel (a public contract change the request did not ask for).
- KTD3. **An exit chosen in the panel is sent with the `send` of the matching child of the *Wybierz wyjście* offer.** The server builds the per-exit `PanelChoice` list of `action_form` (R6) and the submenu children from one helper, with the same label (`<exit> → <target>`) and description. The TUI finds the child with the label of the chosen choice and sends its `send`, through the same path the `.` menu used (`chosen_action`). When no child matches (the offer changed), the TUI sends nothing and says *akcja nie jest już dostępna*. Not taken: a `send` field on `PanelChoice` (a protocol change; the requirements ask to avoid it when the offer already carries the command).
- KTD4. **For a working agent, the TUI builds the *Action* form it was asked for from the *Wybierz wyjście* offer.** The server still offers no panel form while the agent works (`asks_the_owner`), so the web client and the default view of the TUI do not change (R7). `.` → *Wybierz wyjście* sets a request on the task's `WaitingPanel`; while it is set and the server's offer has no *Action* form, the panel shows one local *Action* form whose choices are the children of the offer. The request ends when any of these happens: the server accepts an exit sent from that form (the app then drops the panel focus, as `answer()` does after a successful send); the task's panel loses the focus by any route (`Tab`, `Esc`, a mouse click outside the panel, a change of the view or of the selected task); the server's offer gets forms of its own; or *Wybierz wyjście* leaves the offer (the bar then says *akcja nie jest już dostępna*). Without the first two, the panel of a working agent would stay open on the exits of its next step. Not taken: the server offers the *Action* form for every working task (the web client would show its panel for every working task).
- KTD5. **Choosing an exit in the panel asks to confirm first.** The manual chooser gets the same confirm step as the wait forms (`confirming_submit`), as the `.` menu asked before. An exit ends the step, and the TUI must not do that on one stray `Enter`. Not taken: send at once (one key ends a step).
- KTD6. **The question rule of an agent's menu becomes the rule of every panel entry with context.** `Entry::on_question_key`, `question_rows` and the menu branch of `render` and `preferred_height` stop depending on `is_option_menu`; every `Entry` (answer, permission, entry limit, output of a step, and the owner's own panels drawn by the same code) uses them (R9–R14). `MAX_CONTEXT_ROWS`, `context_scroll` and `render_context` go. `PageUp`/`PageDown` scroll the question only while it has the cursor, is unfolded and is taller than its room; otherwise they keep switching forms or, in a panel without server forms, keep their current use (R13). Not taken: give `PageUp`/`PageDown` to the question whenever it has the cursor (the form switch would stop working from a folded question).
- KTD7. **The panel's scroll bindings go with the hint.** The `Home`/`End` bindings of `Context::Panel` in `src/tui/keymap.rs` (`Action::Top`/`Action::Bottom`) and the `▾ g/G przewija` span go (R15). The help window reads the keymap, so it lists them no more. Other contexts keep their `Home`/`End`. Not taken: keep `Home`/`End` to jump inside an unfolded question (a key that only that one state uses; the request asks the panel to lose its scroll keys).
- KTD8. **The panel takes the rows its content needs.** Two places add rows that hold only `│`: `render_with_style` in `src/tui/chooser.rs` draws the divider through the whole `top` area, and the panel gives the chooser `Constraint::Min(0)`, so every spare row of the panel goes under the list. The fix: the footer chooser reports the rows it needs as the larger of its list and its wrapped description, the panel asks for that height in `preferred_height`, and the divider stops at the last row of the list or the description (R16). The exact count of the panel's fixed rows (the `7 +` in `preferred_height`) is checked against a drawn screen during U5.

### High-Level Technical Design

What `.` → *Wybierz wyjście* does in the TUI (KTD1–KTD4):

```mermaid
flowchart TB
  A[Operator chooses Wybierz wyjscie in the dot menu] --> B[Close the menu, open the task details, focus the panel]
  B --> C{Server panel offer has an Action form?}
  C -->|yes, the wait form of an output choice| D[Show the wait form: choosing an output answers the wait]
  C -->|yes, the exits of the step| E[Show the server Action form: one choice per exit]
  C -->|no, the agent works| F[Set the request on the panel: local Action form from the offer children]
  E --> G[Choose an exit, confirm]
  F --> G
  G --> H[Send the send of the matching child of the Wybierz wyjscie offer]
  F --> I{Operator leaves the panel, server forms appear, or the offer loses the entry?}
  I -->|yes| J[Drop the request: the panel shows no form again]
```

The question of a panel entry (KTD6), for each key while the panel has the keyboard:

| Where the cursor is | Key | Effect |
|---|---|---|
| First choice, question longer than 5 rows | `↑` | Cursor goes to the question |
| First choice, question of 5 rows or less | `↑` | Nothing changes |
| Question | `Enter` | Fold or unfold |
| Question, unfolded and taller than its room | `↓` / `↑` | Scroll one row; `↓` at the last row goes to the first choice |
| Question, unfolded and taller than its room | `PageDown` / `PageUp` | Scroll one room's height |
| Question, folded or fully shown | `↓` | First choice |
| Question, folded or fully shown | `PageDown` / `PageUp` | Switch form, as from a choice |

### Assumptions

- The TUI opens `.` only on the task list of the *Zadania* view (`open_menu` reads `self.list.selected()`), so U3 opens the details of that view. If another view opens the `.` menu, U3 handles it the same way.
- A task that waits on an agent's question (`ResumeAgent`) and has exits shows both forms; `.` → *Wybierz wyjście* opens its *Action* form, the server's exit list, as `offer_forms` builds it today.

### Sources

- `docs/solutions/design-patterns/tui-panel-actions-from-server-offer-2026-11-13.md` — the server describes each action and the TUI draws it; KTD2 records the one exception.
- `docs/solutions/ui-bugs/tui-action-panel-refresh-stale-generation-and-lost-action-lock-2026-11-13.md` — the generation an action is sent with; U2 keeps the generation of the summary the panel was drawn from.
- `crates/narsor-engine/src/controller_protocol/service/operator/commands.rs` — `operator_action` maps a transition to `TaskActionId::Transition` for `require_available`; `check_override_state` refuses an override of a stopped task. Both stay as they are.
- `crates/narsor-web/ui/js/ui/answer.js` — `AnswerPanel` draws an *Action* form without a definition as the button *Otwórz akcje (.)*, and ignores `choices`.
- `tests/integration/tui_panel.rs` — the tests of the foldable question of an agent's menu (`a_long_question_folds_to_five_lines_and_the_arrows_reach_it` and its neighbours) are the pattern for U4.

---

## Implementation Units

### U1. Server: the exit choice without the override, one rule for the menu and the panel

- **Goal:** The server offers *Wybierz wyjście* with the declared exits only, and offers it exactly when the panel has an *Action* form.
- **Requirements:** R1, R2, R5, R6, R8; AE3.
- **Dependencies:** none.
- **Files:**
  - `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs` (`transition_menu`, `offer`, the new offer-only check, tests)
  - `crates/narsor-engine/src/controller_protocol/service/tasks/panel.rs` (`action_form`)
- **Approach:**
  1. Add the offer-only check of KTD1 next to `unavailable_reason` and use it in `offer()` for `TaskActionId::Transition`.
  2. Remove the override child and the override sentence from `transition_menu`; move the per-exit label and description into one helper.
  3. Make `action_form` use the check and the helper: one `PanelChoice` per exit, `action: Some(TaskActionId::Transition)`.
  4. Leave `require_available`, `unavailable_reason(Transition)` and `check_override_state` as they are.
- **Patterns to follow:** the test helpers `stopped_with_exits`, `offered`, `summary` in the test module of `actions.rs`; `task_panel` for the panel offer.
- **Test scenarios:**
  - Covers AE1. A running task in a state with exits and an allowed override: the *Wybierz wyjście* offer has one child per exit and no child named *Override: dowolny stan*.
  - A running task in a state with an allowed override but no exits: *Wybierz wyjście* is not in the offer, and the panel offer has no *Action* form.
  - The same task: `require_available` with a forced transition does not refuse (R2).
  - Covers AE3. A task with a `FailedStep` attention item and exits: *Wybierz wyjście* is not in the offer.
  - A stopped task with exits: the panel's *Action* form has one choice per exit, and each choice's label and description equal a child of the *Wybierz wyjście* offer.
  - A task that waits on a `CompleteStep` form: the offer has *Wybierz wyjście*, and the panel offer has the wait's *Action* form.
  - Replace `the_override_fills_its_target_and_reason_from_the_fields` with the first scenario; keep `a_finished_task_has_no_exit_to_choose`.
- **Verification:** the engine tests pass; no test or code outside `narsor-engine` still builds an override child.

### U2. TUI: the panel's Action form lists the exits and sends the chosen exit

- **Goal:** In the task details, the *Action* form of a task that waits on nothing shows the exits and sends the chosen one after a confirmation.
- **Requirements:** R6; KTD3, KTD5.
- **Dependencies:** U1.
- **Files:**
  - `src/tui/task_app/panel/state.rs` (`manual_items`, `sync_forms`, `on_forms_key`, `manual_action`; `is_confirming` and `is_typing`, which return `false` for the manual form today, report the manual chooser's state so that `Esc`, `Tab` and the page keys act on the confirmation, not on the panel)
  - `src/tui/task_app/panel/request.rs` (`PanelEffect`)
  - `src/tui/task_app/panel/app.rs` (`on_panel_key`)
  - `src/tui/task_app/actions.rs` (`chosen_action` takes the task and generation, not the overlay; `open_action` goes when nothing calls it)
  - `tests/integration/tui_panel.rs`
- **Approach:**
  1. The manual chooser confirms before it submits (KTD5).
  2. A submitted choice gives a new `PanelEffect` that names the chosen label; the old `PanelEffect::Action` and `open_action` go when nothing else uses them.
  3. `on_panel_key` finds the child of the *Wybierz wyjście* offer with that label and sends it through the refactored `chosen_action`, with the generation of the summary the panel was drawn from.
- **Patterns to follow:** `the_manual_action_form_sends_the_task_action` and `action_task` in `tests/integration/tui_panel.rs`.
- **Test scenarios:**
  - A stopped task with exits `done → completed` and `abandon → cancelled`: the panel's *Action* form lists both; choosing `done` and confirming sends `OperatorCommand::Transition { target: "completed", forced: false, reason: None }`.
  - The operator declines the confirmation: nothing is sent and the cursor stays on the choice.
  - The offer loses the chosen exit between the draw and the confirmation: nothing is sent and the bar says *akcja nie jest już dostępna*.
- **Verification:** the test of the old one-choice *Action* form is replaced; the panel never opens the `.` menu.

### U3. TUI: `.` → *Wybierz wyjście* opens the answer panel

- **Goal:** The `.` entry opens the details of the task with the panel unfolded, focused, on its *Action* form, the cursor on the first exit; for a working agent, the requested form lives until the operator leaves it.
- **Requirements:** R3, R4, R5, R7, R8; AE1, AE2; KTD2, KTD4.
- **Dependencies:** U2.
- **Files:**
  - `src/tui/task_app/actions.rs` (`entry_of` or `panel_entries`: the *Wybierz wyjście* entry is a leaf; `on_panel_outcome`: the leaf opens the panel)
  - `src/tui/task_app/panel/app.rs` (a new open-on-exit-choice step next to `open_selected` and `focus_panel`; `on_panel_key` drops the request on leave)
  - `src/tui/task_app/panel/state.rs` (the request flag, the local *Action* form in `sync_forms`, selecting the *Action* form in the switcher)
  - `tests/integration/tui_state.rs` (module `transitions`), `tests/integration/tui_panel.rs`, `tests/integration/tui_render.rs`, `tests/integration/tui_mouse.rs`
- **Approach:**
  1. Draw the *Wybierz wyjście* offer as a leaf with its description; choosing it closes the overlay and runs the new open step.
  2. The open step focuses the details, opens them like `open_selected`, sets the request on the task's `WaitingPanel`, selects the *Action* form (the server's, or the local one) and puts the cursor on the first choice.
  3. `sync_forms` adds the local *Action* form only while the request is set and the server's offer has no *Action* form; it drops the request under the conditions of KTD4.
- **Patterns to follow:** `open_links` (a client entry that opens something other than a submenu); `open_selected` and `focus_panel` in `panel/app.rs`.
- **Test scenarios:**
  - Covers AE1. A task waiting in `requirements_questions` for `answered` or `abandon`: `.` → *Wybierz wyjście* closes the menu, the details show the panel on its *Action* form with the cursor on `answered`, the question above it, and the screen has no *Override*.
  - Covers AE2. An agent at work with exits `done → review` and `abandon → cancelled`: `.` → *Wybierz wyjście* shows a panel with those two exits; choosing `done` and confirming sends the transition to `review`.
  - Covers AE2. The same task: after `Tab` out of the panel, the details show no panel form, and a new read of the task does not bring it back.
  - Covers AE2. After a confirmed exit of a working agent, the details show no panel form, also when the agent's next step offers exits of its own.
  - A mouse click on the task list while the requested form shows: the request ends, and the details of the working task show no panel form.
  - The working task's offer loses *Wybierz wyjście* (the agent finished) while the requested form is shown: the form goes and the bar says *akcja nie jest już dostępna*.
  - The `.` menu shows *Wybierz wyjście* without a submenu marker; the old tests of the exit submenu and the override (`the_exits_are_a_submenu_…`, `esc_leaves_the_list_of_exits_for_the_panel`, `the_override_…`) are replaced by the scenarios above, and the mouse test of `tui_mouse.rs` clicks the entry and finds the panel.
- **Verification:** no code path of the TUI draws the children of the *Wybierz wyjście* offer as a menu.

### U4. TUI: the question of every panel form folds, takes the cursor and scrolls

- **Goal:** Every panel entry with context shows up to 5 rows, folds a longer question, and walks, unfolds and scrolls it with the keys of the table in High-Level Technical Design.
- **Requirements:** R9–R14; AE4, AE5; KTD6.
- **Dependencies:** none (can land before U2 and U3).
- **Files:**
  - `src/tui/task_app/panel/state.rs` (`Entry::on_question_key`, `question_rows`, `question_is_long`, `render`, `preferred_height`; `MAX_CONTEXT_ROWS`, `context_scroll`, `render_context` go)
  - `src/tui/keymap.rs` (the descriptions of `PageDown`/`PageUp` in `Context::Panel`)
  - `tests/integration/tui_panel.rs`
- **Approach:**
  1. Drop the `is_option_menu` condition from the question code; keep `NO_OPTION` only for an agent's menu, where typed text has nowhere to go.
  2. Route `PageDown`/`PageUp` to the question before `on_forms_key` only under the condition of KTD6.
  3. Let a legacy panel (no server forms) use the same question; its action 0 is the first choice.
- **Patterns to follow:** the existing tests `a_short_question_shows_whole_and_is_not_a_stop`, `a_long_question_folds_to_five_lines_and_the_arrows_reach_it`, `an_expanded_question_in_a_small_terminal_walks_its_rows_with_the_cursor`.
- **Test scenarios:**
  - Covers AE4. An output wait (`output_wait`) with a 12-line question in a panel 20 rows tall: 5 lines and `7 more lines · Enter shows all` show; `↑` on the first choice marks the question; `Enter` unfolds; `↓` scrolls one row and `PageDown` one room; at the last row `↓` puts the cursor on the first choice.
  - Covers AE5. A permission wait with a 3-line context: `↑` on the first choice leaves the cursor in the list.
  - A folded question with the cursor on it in a panel with two forms: `PageDown` switches the form.
  - A question whose reason line (`uzasadnienie: …`) makes it 6 rows: it folds, and the reason is hidden with the text (Key Decision: the whole context is the question).
- **Verification:** the old tests of the agent's menu still pass unchanged.

### U5. TUI: no blank rows and no scroll keys in the panel

- **Goal:** The panel is as tall as its content, has no row that holds only `│`, and has no scroll keys or hint.
- **Requirements:** R15, R16; AE6; KTD7, KTD8.
- **Dependencies:** U4 (it removes `render_context`, which holds the hint).
- **Files:**
  - `src/tui/chooser.rs` (`preferred_height`, `render_with_style`)
  - `src/tui/task_app/panel/state.rs` (`preferred_height`, the chooser area in `render`)
  - `src/tui/keymap.rs` (the `Home`/`End` bindings of `Context::Panel`)
  - `tests/integration/tui_render.rs`, `tests/integration/tui_panel.rs`
- **Approach:**
  1. Remove the two `Context::Panel` bindings of KTD7; check that any keymap test that pairs `Top` with `Bottom` still holds.
  2. Make the footer chooser's height the larger of its list and its wrapped description; stop the divider at that height.
  3. Give the chooser in the panel a fixed `Length` from that height and fit the panel's fixed rows to a drawn screen. Use the same footer measure in the `Slot::Manual` branch of `preferred_height`: the manual *Action* form is drawn as a footer but sized today with the framed list's height.
- **Patterns to follow:** `screen(&mut app, width, height)` in `tests/integration/tui_panel.rs`.
- **Test scenarios:**
  - Covers AE6. The panel of AE1 with two exits at 120 × 40: no drawn row of the panel holds only `│` and spaces after the trimmed text, and the text `g/G` is not on the screen.
  - Covers AE6. `Home` and `End` in that panel change nothing on the screen, and the help window for the panel lists neither.
  - An exit with a description of 6 wrapped lines: the divider goes down beside all 6 lines and stops there.
  - The *Action* form of a stopped task with two short exits: no drawn row of the panel under the list and its description holds only `│`.
- **Verification:** the details below the panel get the rows the panel no longer takes.

### U6. Documentation of the exit choice and the panel

- **Goal:** The user documentation says what the TUI does after U1–U5.
- **Requirements:** R1–R4, R7, R9–R16.
- **Dependencies:** U1–U5.
- **Files:** `docs/user/tui.md` (the action panel steps near *Wybierz wyjście*, the actions table row of *Wybierz wyjście*, the *A forced jump* paragraph, the answer panel keys).
- **Approach:** *Wybierz wyjście* opens the answer panel on its *Action* form; the override is only in `narsor-cli task transition --override --reason`; a running task with no exit for the operator is stopped first and then uses *Zmień krok*; the question folds at 5 lines and takes the cursor with `↑`.
- **Test expectation:** none -- documentation only; `tests/integration/docs_links.rs` checks the links.
- **Verification:** no sentence of `docs/user/tui.md` still offers the override from the TUI or mentions `g/G` in the panel.

---

## Verification Contract

| Gate | Command | Applies to |
|---|---|---|
| Build | `cargo build --workspace --bins` | all units |
| Tests | `cargo test --locked --workspace` (what CI runs) | all units |

The `#[ignore]`d tests (real processes, the real `claude` binary, a live cluster) are not needed: no unit touches a process lifecycle. The web client's tests (`crates/narsor-web/ui-tests`) run only if the server's change to `PanelChoice` content breaks one; no web code changes.

---

## Definition of Done

- Every acceptance example AE1–AE6 has a test named in a unit, and it passes.
- `cargo test --locked --workspace` passes.
- No code builds an *Override: dowolny stan* entry, and `narsor-cli task transition --override` still works where the workflow allows it (U1's `require_available` scenario).
- The TUI has no path that draws the children of the *Wybierz wyjście* offer as a menu, and no `PanelEffect` or helper that only the old path used (`open_action` if nothing else calls it).
- `MAX_CONTEXT_ROWS`, `render_context`, the `▾ g/G przewija` text and the `Home`/`End` bindings of `Context::Panel` are gone.
- `docs/user/tui.md` matches the behaviour (U6).
- No code from an abandoned attempt stays in the diff.
