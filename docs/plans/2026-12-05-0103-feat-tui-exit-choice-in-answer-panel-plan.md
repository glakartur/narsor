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
- **Means:** The `.` entry *Wybierz wyjście* opens the answer panel of the task details on its *Action* form. The stepped submenu of exits goes away. The override goes out of *Wybierz wyjście*. The answer panel gets a foldable, focusable question and loses its blank rows and `g`/`G`.
- **Product authority:** Artur's request of 2026-12-05 (the two screens and the three notes, quoted in Problem Frame). Each point the request did not settle is an assumption in Key Decisions, also posted as a resolved `[A<n>]` thread on the pull request.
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

- R15. The answer panel has no `g`/`G` keys and no `▾ g/G przewija` hint; the help window does not list them for the panel.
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

- The outputs of a wait step and the declared exits of that step are the same set; the planner confirms it against the workflow model before R8 relies on it.
- The plan of 2026-12-04 (`docs/plans/2026-12-04-001-feat-task-exit-and-step-actions-plan.md`) has landed: *Wybierz wyjście* is offered for a stopped task without the override, and *Zmień krok* forces a step of a stopped task.

### Outstanding Questions

**Resolve Before Planning**

- None.

**Answered by the person**

- Q1. With the override gone from *Wybierz wyjście* (R1), a running task has no forced jump in the TUI or the web client: *Zmień krok* needs a stopped task, so the operator stops the task first. Answer (Artur, 2026-12-05): option 1, accept that (stop, then *Zmień krok*). See Key Decisions.

**Deferred to Planning**

- How the TUI sends an exit chosen in the *Action* form of a task that waits on nothing: from the exit entries the server already sends with the actions, or from a new field of the panel form (a protocol change the planner should avoid if the first works).
- Where the blank `│` rows come from (the panel's height estimate or the chooser's minimum list height) and how the height is fitted to the content.
- How the panel keeps the *Action* form of a working task shown after the operator opened it, and when it drops it (R7).

### Sources / Research

- `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs` — `transition_menu` builds the `.` submenu of exits and the *Override: dowolny stan* entry.
- `crates/narsor-engine/src/controller_protocol/service/tasks/panel.rs` — `offer_forms`, `action_form` (one *Wybierz wyjście* choice), `asks_the_owner` (no form while the agent works), `keeps_own_panel`.
- `src/tui/task_app/actions.rs` — `open_action`: the panel's *Action* choice opens the `.` menu today.
- `src/tui/task_app/panel/state.rs` — `Question`, `question_rows`, `on_question_key` (the foldable question of an agent's menu), `MAX_CONTEXT_ROWS`, `render_context` (`▾ g/G przewija`), `preferred_height`.
- `src/tui/chooser.rs` — `LIST_MIN_ROWS` and the divider drawn through the full height of the list area.
- `src/tui/conversation.rs` — `SPEECH_PREVIEW_LINES = 5`.
- `docs/user/tui.md` — the actions table and the forced jump text need an update.
