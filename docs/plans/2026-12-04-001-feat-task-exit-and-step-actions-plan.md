# "Wybierz wyjście" in Stopped, and "Zmień krok" — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Offer the manual exit choice for a stopped task (declared exits only), and rename the two "move" actions so that exit and step are easy to tell apart.

**Architecture:** The server builds the action offer (`crates/narsor-engine/src/controller_protocol/service/tasks/`). The send path already queues a `Transition` for a stopped task and resumes it; the runner already applies a queued `Transition` before any step runs (`take_startup_moves`, test `a_transition_queued_for_the_launch_is_taken_before_any_step_runs` in `crates/narsor-runner/src/runner/session_tests.rs`). So the work is: open the offer for `Stopped` without the override, refuse a forced transition for a stopped task, and change the labels. Clients are server-driven and need no logic change.

**Tech Stack:** Rust 2021, Cargo workspace.

**Spec:** `docs/brainstorms/2026-12-04-task-exit-and-step-actions-requirements.md`

## Global Constraints

- English for code, comments, tests, docs. Operator-facing UI strings stay Polish.
- No new `TaskActionId`. `Transition` and `SelectStep` keep their ids and wire format.
- New labels, exactly: `Wybierz wyjście` (was `Przejście ręczne`), `Zmień krok` (was `Wybierz krok`).
- New descriptions, exactly:
  - `Wybierz wyjście`: `Kończy bieżący krok wybranym wyjściem workflow. Lista pokazuje wyjścia bieżącego stanu. Gdy zadanie działa, override (przejście do dowolnego stanu) wymaga powodu i trafia do audytu.`
  - `Zmień krok`: `Wymusza przejście zadania do dowolnego kroku workflow, także po jego zakończeniu. Dla kroku agenta można dopisać komentarz.`
- Do not edit historical docs under `docs/plans/`, `docs/brainstorms/`, `docs/solutions/`.
- Do not commit unless Artur asks (AGENTS.md). "Commit" steps below mean: stage and stop; commit only if asked. Commit format: `<gitmoji> [NARSOR] <type>(<scope>): <summary>`.
- Run `cargo test --workspace` before reporting done.
- A parallel change (links submenu in the TUI `.` panel) edits `src/tui/task_app/actions.rs` and TUI tests in another worktree. Task 2 touches TUI test strings: expect a small merge, rebase on top of that work if it has landed.

## Review Focus

1. A stopped task whose runner snapshot is stale (no live runner): the offer must still show the exits. `runner_unreachable` must not apply to `Stopped`. → test in Task 1.
2. A stopped task in a terminal state of its workflow (finished): no exits, no override → the action is not offered. → test in Task 1.
3. A client that sends `forced: true` for a stopped task through the API: refused with `override_not_allowed`, nothing queued, task stays `Stopped`. → test in Task 1.
4. `PauseRequested` / `Interrupted` / `Unknown`: unchanged — no exit choice. → covered by the unchanged gate; assert in the Task 1 happy-path table.
5. The answer panel (`panel.rs::action_form`) now also shows the action form for a stopped task: label must be the new one. → assertion in Task 2.

---

### Task 1: Offer declared exits for a stopped task; refuse an override there

**Files:**
- Modify: `crates/narsor-engine/src/controller_protocol/service/tasks/view.rs` (`manual_transitions`, ~line 153)
- Modify: `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs` (`unavailable_reason`, `TaskActionId::Transition` arm, ~line 362)
- Modify: `crates/narsor-engine/src/controller_protocol/service/operator/commands.rs` (`check_operator_command`, the `Transition` block, ~line 152)
- Test: `crates/narsor-engine/src/controller_protocol/service/tests.rs` (view + command check), `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs` test module (offer)

**Interfaces:**
- Produces: `manual_transitions(record: &TaskRecord) -> Option<TransitionOffer>` — `Running`: as today; `Stopped`: the same offer with `override_allowed = false` and `override_targets` empty; other states: `None`.
- Produces: refusal `ProtocolError::bad_request("override_not_allowed", "a stopped task changes its step with SelectStep; an override needs a running task")` for `OperatorCommand::Transition { forced: true, .. }` when `record.runner_state == RunnerState::Stopped`. Checked before `check_transition_legal`.

- [ ] **Step 1: Write the failing tests**

In `service/tests.rs` (reuse `record_of` and `LEGACY_WITH_FIELD`; give the record a runner snapshot whose `execution_cursor.current_state = Some("work")` — add a small helper `with_reported_state(record, "work")` next to `record_of`):

```rust
#[test]
fn a_stopped_task_offers_its_declared_exits_without_the_override() {
    let running = with_reported_state(record_of(Some(LEGACY_WITH_FIELD), RunnerState::Running), "work");
    let stopped = with_reported_state(record_of(Some(LEGACY_WITH_FIELD), RunnerState::Stopped), "work");

    let live = manual_transitions(&running).unwrap();
    let paused = manual_transitions(&stopped).unwrap();

    assert!(live.has_override());
    assert_eq!(paused.exits, live.exits);
    assert!(!paused.override_allowed);
    assert!(paused.override_targets.is_empty());
    for state in [RunnerState::PauseRequested, RunnerState::Interrupted, RunnerState::Unknown, RunnerState::Queued] {
        let record = with_reported_state(record_of(Some(LEGACY_WITH_FIELD), state), "work");
        assert!(manual_transitions(&record).is_none(), "{state:?}");
    }
}
```

In the `actions.rs` test module (reuse `summary(..)`; set `manual_transitions` to an offer with one exit `done → completed`, no override; set `runner` to a stale/absent runner so `runner_unreachable` would fire):

- `a_stopped_task_offers_the_exit_choice_even_without_a_live_runner`: `offer(&task)` contains an entry with `id == TaskActionId::Transition` (the label is Task 2's), one child labelled `done → completed`, and no child labelled `Override: dowolny stan`.
- `a_finished_task_has_no_exit_to_choose`: stopped summary with `manual_transitions` = offer with no exits and no override → `unavailable_reason(&task, TaskActionId::Transition).is_some()` and no `Transition` entry in `offer(&task)`.

For the command check, test through the same path the server uses (`check_operator_command` is a method; if building the service is heavy, extract the forced-on-stopped rule into a free fn `check_override_state(record: &TaskRecord, forced: bool) -> ProtocolResult<()>` in `operator/commands.rs`, `pub(super)` like `check_step_choice`, and test that):

```rust
#[test]
fn an_override_is_refused_for_a_stopped_task() {
    let stopped = record_of(Some(LEGACY_WITH_FIELD), RunnerState::Stopped);
    let running = record_of(Some(LEGACY_WITH_FIELD), RunnerState::Running);

    match check_override_state(&stopped, true) {
        Err(ProtocolError::BadRequest { code, .. }) => assert_eq!(code, "override_not_allowed"),
        other => panic!("an override of a stopped task: {other:?}"),
    }
    assert!(check_override_state(&stopped, false).is_ok());
    assert!(check_override_state(&running, true).is_ok());
}
```

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p narsor-engine -- stopped_task override_is_refused finished_task_has_no_exit`
Expected: FAIL (`manual_transitions` returns `None` for `Stopped`; `check_override_state` not defined; Transition not offered).

- [ ] **Step 3: Implement**

- `view.rs::manual_transitions`: match on `record.runner_state`: `Running` → today's offer; `Stopped` → today's offer with the override cleared; else `None`. Update its doc comment (a stopped task carries the exit out at its next start; the override is the running task's only).
- `actions.rs::unavailable_reason`, `Transition` arm: apply `not_running(task).or(runner_unreachable(task))` only when `task.runner_state != RunnerState::Stopped`. Keep the exits/override check for both. The `manual_transitions == None` reason stays.
- `commands.rs`: add `check_override_state` and call it in the `Transition` block before `check_transition_legal`.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p narsor-engine`
Expected: PASS. Fix existing tests that asserted "no Transition for a stopped task" only where they contradict the spec; keep the rest.

- [ ] **Step 5: Stage**

```bash
git add crates/narsor-engine
```

### Task 2: Rename the two actions everywhere they show

**Files:**
- Modify: `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs` (`transition_menu` label/description ~line 218; `step_menu` label/description ~line 278; doc comments that name the labels)
- Modify: `crates/narsor-engine/src/controller_protocol/service/tasks/panel.rs:167` (`"Przejście ręczne"` → `"Wybierz wyjście"`)
- Modify: `src/tui/stepped.rs` (module doc line 14 and tests at ~809–1095: `Wybierz krok` → `Zmień krok`)
- Modify: `tests/integration/tui_render.rs:6308`, `tests/integration/tui_mouse.rs:875,904`, `tests/integration/tui_state.rs` (~8255, 8502, 8998–9053)
- Modify: `docs/user/tui.md` (~379–451): new names; in the actions table say *Wybierz wyjście* is offered while the task runs or is stopped, the override only while it runs; *Zmień krok* forces a step
- Check: `crates/narsor-web` and `crates/narsor-protocol` for the old strings (`grep -rn "Przejście ręczne\|Wybierz krok"` outside `docs/plans|brainstorms|solutions|sources`); update any hit

**Interfaces:**
- Consumes: Task 1 (the stopped-task offer test, to which Step 2 adds the label assertions).

- [ ] **Step 1: Change labels and descriptions** in `transition_menu`, `step_menu` and `panel.rs::action_form` to the exact strings in Global Constraints.

- [ ] **Step 2: Add the label assertions** to `a_stopped_task_offers_the_exit_choice_even_without_a_live_runner`: the `Transition` entry is labelled `Wybierz wyjście`, and the panel offer's action form (`panel.rs::action_form`) for the same task has one choice labelled `Wybierz wyjście`.

- [ ] **Step 3: Update the test strings and docs** listed above. Leave historical docs untouched.

- [ ] **Step 4: Verify no old label is left in live code**

Run: `grep -rn "Przejście ręczne\|Wybierz krok" --include=*.rs --include=*.md --include=*.ts --include=*.tsx --include=*.js --include=*.html . | grep -v "^./target\|docs/plans\|docs/brainstorms\|docs/solutions\|docs/sources\|docs/code-reviews"`
Expected: no output.

- [ ] **Step 5: Full test run**

Run: `cargo test --workspace`
Expected: all pass.

- [ ] **Step 6: Stage**

```bash
git add -A crates src tests docs/user/tui.md
```
