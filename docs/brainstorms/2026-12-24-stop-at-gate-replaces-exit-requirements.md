---
date: 2026-12-24
topic: stop-at-gate-replaces-exit
issue: 256
---

# Stop at a watched gate cancels the ordered exit

## Summary

*Stop* at a watched gate cuts the work at once, as it does in an agent step:
it cancels an exit that the runner has not taken and ends the gate's scripts.
Nothing continues by itself after that. The task offers the actions that fit
its real state (choose an exit, change the step, start the step again), and
each of them works.

---

## Problem Frame

Issue #256, seen with 0.65.0. A person chose the exit `abandon` at a gate
watched by an `on_episodes` queue. The exit was held while the `out` script
failed and was retried. The person then used *Stop*.

- The scripts ended and the gate became `released`, but the answer stayed
  `queued`. The task stayed `stopped` for about 22 hours.
- Each new exit was refused: the first exit wins, and "its exit scripts run",
  although they had ended long before.
- The TUI offered no action that worked. Only `narsor-cli task resume` helped.

Cause, found by reading the code and not yet shown by a test:

- The end of the exit scripts wakes only a live runner. A stopped task has
  none, and nothing resumes the task.
- The queued answer still counts as the exit of the episode, so every other
  exit is refused.
- The server accepts a resume of a stopped task but does not offer it.

The orders of a person are also treated in two ways today. *Stop* after a
command (*Change step*) rejects the command and opens the gate again. *Stop*
after an answer keeps the answer. Only the second case blocks the task.

---

## Actors

- A1. Person: orders an exit, *Stop*, *Pause* and the next action.
- A2. Server: keeps the last order, compares it with the real state and
  offers the actions.
- A3. Task runner: carries out the exit. A stopped task has no runner.
- A4. Automation worker: runs the scripts `in`, `check` and `out` of the gate.

---

## Key Flows

- F1. Stop while an exit is ordered
  - **Trigger:** A1 uses *Stop* after an exit was accepted and before the
    runner took it.
  - **Actors:** A1, A2, A4
  - **Steps:** The server cancels the exit. The running gate script is ended.
    The task stops at the gate. The task shows the actions of a stopped gate.
  - **Outcome:** The task is stopped at an open gate, with no waiting exit.
  - **Covered by:** R1, R2, R3, R4, R6
- F2. Continue after the stop
  - **Trigger:** A1 chooses an action of the stopped task.
  - **Actors:** A1, A2, A3, A4
  - **Steps:** The task resumes, or waits in the queue when no slot is free.
    The exit scripts run for the new choice. The runner carries out the choice.
  - **Outcome:** The task is in the chosen state or step, or the gate waits in
    a new episode.
  - **Covered by:** R5, R6, R7

| | *Stop* at the gate | *Pause* at the gate |
|---|---|---|
| Ordered exit | Cancelled | Kept; carried out after a resume |
| Running gate script | Ended at once | Exit scripts run to their end |
| `check` | Does not run | As today |
| The task continues when | A person acts | A person acts |

---

## Requirements

**Stop**
- R1. *Stop* replaces an earlier order to leave the gate that the runner has
  not taken. This is the same for an answer and for a command, whoever gave
  it (a person or an automation).
- R2. *Stop* ends a running `in`, `check` or `out` script of that gate at
  once, and no retry follows. A result that arrives later has no effect on the
  task.
- R3. After *Stop*, no automation chooses an exit, starts a script for the
  gate or resumes the task until a person acts. This holds also when no exit
  was ordered before the stop.
- R4. An exit that the runner took before *Stop* is not undone. *Stop* then
  applies to the step where the task is.

**Continue**
- R5. A new exit or a changed step at a stopped gate is accepted and resumes
  the task. The exit scripts run again for the new choice.
- R6. The server offers actions by the real state of the task, not by the
  order. A task stopped at a gate offers *Choose exit*, *Change step* and
  *Start again*. An offered action is not refused because of an earlier order.
- R7. *Start again* at a stopped gate starts the step from the beginning, as
  it does at a waiting gate today: `out` of the old episode runs, then `in` of
  a new one, then `check` on its schedule.

**Pause**
- R8. An owner's *Pause* does not cancel an ordered exit. The exit scripts
  run to their end, and the exit is carried out after a resume.
- R9. While a paused task has such an exit, the task shows which exit waits
  and offers an action that continues it. A different exit or step chosen
  meanwhile replaces it.

**Messages and existing tasks**
- R10. The description of *Stop* says that it cancels the ordered exit, when
  there is one.
- R11. No message says that exit scripts run after they ended.
- R12. A task that is already blocked as in issue #256 accepts a new exit
  after the update. It does not start by itself.

---

## Acceptance Examples

- AE1. **Covers R1, R2, R5.** Given `abandon` was chosen and `out` waits for a
  retry, when the person uses *Stop* and then chooses `abandon` again, the
  task ends as `cancelled`.
- AE2. **Covers R2.** Given `out` runs, when the person uses *Stop* and the
  script still reports success, the task stays stopped at the open gate.
- AE3. **Covers R3.** Given `out` removed the review label before *Stop*, when
  the schedule of `check` comes, `check` does not run and the task stays
  stopped.
- AE4. **Covers R4.** Given the runner took the exit to an agent step, when
  the person uses *Stop*, the agent step is cut and the gate does not open
  again.
- AE5. **Covers R6, R7.** Given a task stopped at a watched gate, when the
  person uses *Start again*, `in` runs in a new episode and the gate waits.
- AE6. **Covers R8, R9.** Given `abandon` was chosen and `out` runs, when the
  person uses *Pause*, the task shows that `abandon` waits. When the person
  continues it, the task ends as `cancelled`.
- AE7. **Covers R9.** Given the paused task of AE6, when the person chooses
  `approve` instead, the task leaves by `approve` and not by `abandon`.
- AE8. **Covers R12.** Given a stored task that is stopped, with a `released`
  gate and a queued `abandon`, when the person chooses an exit, it is accepted
  and carried out.

---

## Success Criteria

- A person can cancel a task stopped at a gate with the normal actions of the
  TUI, the web UI and the CLI, without `narsor-cli task resume`.
- No task stays stopped with an accepted exit that the person cannot see.
- A test reproduces the block of issue #256 before the fix and passes after it.

---

## Scope Boundaries

- No automatic resume after an owner's *Stop* or *Pause*, also for an exit to
  a terminal state.
- "The first exit wins" stays for a task that runs.
- Stops by a policy (slot release, limit of concurrent tasks) keep their
  behavior: they are not orders of a person, and an accepted exit survives
  them.
- Exit scripts of a terminal exit still finish before the task ends (item 5 of
  the issue is not included).
- No general redesign of all owner commands into one desired-state model.

---

## Key Decisions

- The last order of a person wins: it removes the conflict between "leave the
  gate" and "stop", and matches what *Stop* already does to a held command.
  The cost is that the person chooses `abandon` a second time.
- *Stop* means the same in each kind of step: work ends at once and only a
  person continues. This also prevents a wrong exit: `out` may have changed
  the source already, and `check` could read that as a finished review.
- *Pause* keeps the exit, because *Pause* lets the current step end.
- This differs from the main fix proposed in the issue (automatic resume). An
  automatic resume could start an agent step after the person used *Stop*.

---

## Dependencies / Assumptions

- The automation worker runs the gate scripts, not the task runner. It can end
  a script at its time limit. A way for the server to end a running script
  earlier was not found in a short search; planning must confirm this.
- A script can be cut in the middle. The documentation already requires `in`
  and `out` to be idempotent.
- `docs/user/tui.md`, `docs/user/tasks.md` and `docs/user/automations.md`
  describe the changed behavior and need an update.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R2][Technical] How does the stop reach the automation worker, and
  what happens when the worker does not answer?
- [Affects R3][Technical] How is an owner's *Stop* told apart from an owner's
  *Pause* and a policy stop after the task is stopped, also after a server
  restart?
- [Affects R1, R4][Technical] How is the race between *Stop* and the delivery
  of the exit to the runner settled?
- [Affects R12][Technical] How is a stored blocked task recognized, when its
  record does not say whether *Stop* or *Pause* stopped it?
