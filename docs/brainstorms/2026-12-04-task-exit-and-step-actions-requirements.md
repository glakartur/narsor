# Task actions: "Choose exit" in Stopped, and "Change step"

Date: 2026-12-04. Size: small change.

## Intent

The server actions under `.` are inconsistent. The two actions that move a
task to another place in the workflow overlap and use names that are easy to
confuse:

- "Przejście ręczne" (manual transition) is a manual choice of an exit of
  the current step. The panel offers it only while the runner runs.
- "Wybierz krok" (choose step) forces the workflow to another step. The
  panel offers it only while the task is stopped.

The operator wants a clear split: **exit = a path the workflow declares**,
**step = a forced jump**. The operator also wants to choose an exit for a
stopped task.

## Goals

1. The panel offers "Przejście ręczne" also when `runner_state == Stopped`.
2. Rename "Przejście ręczne" to **"Wybierz wyjście"**. Description: it ends
   the current step with a chosen exit of the workflow.
3. Rename "Wybierz krok" to **"Zmień krok"**. Update its description to say
   that it forces the task to a step of the workflow.
4. In `Stopped`, "Wybierz wyjście" lists only the declared exits, without
   "Override: dowolny stan". "Zmień krok" is the jump to any place.
5. In `Running`, "Wybierz wyjście" keeps the override, because "Zmień krok"
   is not available there.

## Non-goals

- No change to "Zmień krok" availability (it stays `Stopped` only).
- No change to the other actions (Pause, Stop, Restart, Archive,
  RefreshEnvironment). They are a possible later cleanup.
- No new protocol action ids. `TaskActionId::Transition` and
  `TaskActionId::SelectStep` keep their ids. Only labels and descriptions
  change.

## Anti-goals

- In `Stopped`, an exit that the panel shows must not be refused at send.
  The offer and the server check must agree.
- An override must not be accepted for a stopped task through the API
  either. The offer and the send rule must agree.

## Approaches considered

- **(a)** Keep the override in both states. Rejected: it overlaps with
  "Zmień krok" in `Stopped`.
- **(b) Chosen.** Only declared exits in `Stopped`; the override stays only
  in `Running`; "Zmień krok" is the forced jump.
- **(c)** Remove the override and allow "Zmień krok" in `Running` (pause,
  then jump). Rejected for now: larger scope.

## What exists (findings)

- The send path already supports a `Transition` for a stopped task. In
  `operator_command_refusal`, `Stopped` is allowed. The command is queued
  for the next launch, and `resume_for_work` starts the task
  (`crates/narsor-engine/src/controller_protocol/service/operator/commands.rs`).
  `SelectStep` works the same way. `check_transition_legal` checks the exit
  against the state the runner reported last.
- Two gates block the offer:
  - `manual_transitions(record)` in
    `crates/narsor-engine/src/controller_protocol/service/tasks/view.rs`
    returns `None` when the state is not `Running`;
  - `unavailable_reason(.., Transition)` in `.../tasks/actions.rs` requires
    a live runner (`not_running`, `runner_unreachable`).
- Labels appear in `crates/narsor-engine/src/controller_protocol/service/tasks/{actions,panel}.rs`,
  in `crates/narsor-protocol/src/controller/task/actions.rs` (doc comments),
  in `src/tui/stepped.rs`, in TUI integration tests and in `docs/user/tui.md`.

## Left to the builder

- How to make `manual_transitions` / the offer omit the override in
  `Stopped` (for example a flag on `TransitionOffer`, or filtering in
  `transition_menu`), and how to refuse `forced: true` for a stopped task
  in `check_operator_command`.
- A test that a declared exit, sent for a stopped task, is applied after the
  resume (including the exit scripts of a gate step, if there are any).
  Follow the testing rules in AGENTS.md: one happy path and one or two edge
  cases (no override in `Stopped`; forced transition for a stopped task is
  refused).
- What a stopped task in a terminal state shows (it has no exits, so the
  action is not offered). This is the current rule. Keep it.
