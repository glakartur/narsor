---
title: "fix: Stop at a watched gate cancels the ordered exit"
type: fix
status: completed
date: 2026-12-24
origin: docs/brainstorms/2026-12-24-stop-at-gate-replaces-exit-requirements.md
issue: 256
---

# fix: Stop at a watched gate cancels the ordered exit

## Summary

The task record gets a durable mark of the owner's *Stop*. The same write that
sets the mark cancels an exit the runner has not taken. The mark holds back
every gate script and every automation decision until a person resumes,
starts or archives the task. The worker learns through a new long-poll route that its run ended, and
kills the script. The offer of actions is derived from the exit that really
waits, so a paused or an already blocked task can always go on.

---

## Problem Frame

Issue #256: an accepted exit stayed `queued` on a `Stopped` task, nothing
resumed the task, and the exit blocked every other exit (see origin). Research
confirmed the cause and found three related faults:

- *Pause* drops an exit ordered by a command (`obsolete_reason` rejects it at
  the next poll), although it keeps an exit ordered by an answer.
- `check` and `observer_decide` do not look at the runner state, so an
  automation can answer and resume a task its owner stopped.
- *Stop* during a policy pause can resume the task: the queued `StopStep`
  counts as pending owner work (`resume_for_stranded_work`,
  `decide_limit_stop`), and an accepted limit stop goes back to the queue.

---

## Assumptions

*This plan was authored without synchronous user confirmation. The items below
are agent inferences that fill gaps in the input. Review them.*

- "Until a person acts" ends at the owner's resume, start or archive. A new
  exit or a changed step resumes the task, so it ends the hold too.
- An answer sent between *Stop* and the safe point (state `PauseRequested`) is
  refused with "the task is stopping". Commands are already refused there.
- The action that continues a waiting exit is a plain resume, labelled
  *Continue*. No new command is added.
- *Start again* is offered at every stopped gate that waits for its answer,
  watched or not: a waiting gate already offers it the same way.
- A run ended by *Stop* writes no error file and uses no attempt: the script
  did not fail.
- A worker older than the new route runs the cut script to its time limit; its
  result is refused. The server and the worker normally come from one release.
- Exit scripts of an episode the task already left keep running after *Stop*:
  R4 says that exit is not undone, and R3 speaks of the gate the task is at.

---

## Requirements

R1–R12 are those of the origin document.

- R1. *Stop* replaces an exit the runner has not taken, answer or command.
- R2. *Stop* ends running gate scripts at once, with no retry; late results
  have no effect.
- R3. After *Stop* no automation chooses, runs a script or resumes.
- R4. A taken exit is not undone.
- R5. A new exit or step at a stopped gate is accepted, resumes the task and
  runs the exit scripts again.
- R6. Offers follow the real state: *Choose exit*, *Change step*, *Start again*.
- R7. *Start again* at a stopped gate starts a new episode.
- R8. *Pause* keeps an ordered exit.
- R9. A paused task shows the waiting exit, offers to continue it, and lets
  another exit or step replace it.
- R10. The *Stop* description names the cancelled exit.
- R11. No message says that exit scripts run after they ended.
- R12. A stored blocked task accepts a new exit and does not start by itself.

**Origin actors:** A1 (person), A2 (server), A3 (task runner), A4 (automation worker)
**Origin flows:** F1 (stop while an exit is ordered), F2 (continue after the stop)
**Origin acceptance examples:** AE1 (R1, R2, R5), AE2 (R2), AE3 (R3), AE4 (R4), AE5 (R6, R7), AE6 (R8, R9), AE7 (R9), AE8 (R12)

---

## Scope Boundaries

- No automatic resume after an owner's *Stop* or *Pause*.
- "The first exit wins" stays for a task that runs, and always for an
  automation. A person can replace the exit of a task that is `Stopped`,
  whether *Stop* or *Pause* stopped it (R5, R9).
- Policy stops keep their behavior, and an accepted exit survives them.
- Exit scripts of a terminal exit still finish before the task ends.
- No general desired-state model for owner commands.
- An answer to a gate or question that is not watched keeps its behavior.

### Deferred to Follow-Up Work

- An exit ordered while `in` runs marks `in` as skipped. When that exit is
  cancelled, `in` does not run again in the episode. This is the existing rule
  for a refused exit and does not change here.
- A `task stop` command in `narsor-cli`: the CLI has none today.

---

## Context & Research

### Relevant Code and Patterns

- `crates/narsor-engine/src/orchestration/runner_state.rs`: `hold_gate_exit`,
  `reopen_unused_exit`, `deliver_inputs`, `queue_input_from`, `gate_of_hook`.
- `crates/narsor-engine/src/orchestration/operator_commands.rs`:
  `obsolete_reason`, `commands_for`, `queue_operator_command`.
- `crates/narsor-engine/src/orchestration/control_plane.rs`: owner commands,
  controller observations (the move to `Stopped`).
- `crates/narsor-engine/src/controller_protocol/service/`: `operator/`
  (submit paths), `observers/` (claims, results, effects), `tasks/actions.rs`
  (offer), `tasks/view.rs` (summary), `runner_channel/reports.rs`.
- `crates/narsor-observer-worker/src/worker.rs`: a dropped run kills its
  process group. `observers/claim_wait.rs`: the long-poll pattern to copy.
- Tests: `tests/integration/queue_hooks.rs` (`Fixture`, `ready_gate`).

### Institutional Learnings

- `docs/solutions/design-patterns/stop-ends-stopped-interrupt-ends-interrupted-2026-11-11.md`:
  keep the order pause, then cut.
- `docs/solutions/design-patterns/offer-and-consumer-must-share-one-predicate-comment-after-loss-2026-11-22.md`:
  the offer and the accept rule share one predicate.
- `docs/solutions/design-patterns/tui-panel-actions-from-server-offer-2026-11-13.md`:
  labels and descriptions live in the server's offer.
- `docs/solutions/logic-errors/observer-round-next-entry-claim-timestamp-reset-2026-11-15.md`:
  every end of a run resets `run_due_since`.

---

## Key Technical Decisions

- **A stored mark, `owner_stop`, on the task record.** Receipts cannot tell
  *Stop* from *Pause* when the stop comes during a pause, and settled commands
  are forgotten. The field defaults to `false`, so old records load.
- **The mark and the cancellation are one mutation.** Delivery is a mutation of
  the same record, so either the exit is delivered first or it is cancelled.
  The pause of a stop is recognized by its key prefix `stop-pause:`, which
  joins `RESERVED_KEY_PREFIXES`: no client can send it.
- **The owner's stop takes over a policy pause.** With the mark set, a pause is
  no longer the policy's: no limit requeue, no return to `Running`, no resume
  for stranded work.
- **`StopStep` is never work that resumes a task.** An open one is settled as
  applied when the task becomes `Stopped`.
- **An item already sent to the runner is decided later.** `Delivered` does
  not prove "taken". Such an item is left to the runner's verdict, and what is
  still open at the watched gate when the task becomes `Stopped` is cancelled
  then: no runner is left that could take it. Until then `deliver_inputs`
  gives it out no more. A start or resume of a lost task with the mark cancels
  it before the mark is cleared.
- **Cancel reuses `reopen_exit`.** The item is settled, the exit scripts are
  pending again and the exit generation rises.
- **Replacement at a stopped task uses the same path** (settle, reopen, begin
  the new exit). It needs no knowledge of *Stop* or *Pause*, so it also
  recovers the stored blocked tasks (R12). Only a person's order replaces; an
  automation's answer is refused while an exit is open.
- **A kept exit command moves to the next launch.** A pause no longer rejects
  the exit command of the watched gate. The runner that pauses does not get
  it. The next start or resume binds it to the new launch, also after a lost
  runner. The runner keeps the progress of each command in the task storage
  (`command_progress`), so it does not carry a command out twice.
- **The server frees the run first, then tells the worker.** The run leaves the
  pair's record, which ends its token and refuses its result. Correctness never
  waits for the worker. The worker holds a long-poll beside the script.

---

## Open Questions

### Resolved During Planning

- How does the stop reach the worker? `GET /observer/v1/worker/runs/{run}/ended`,
  held up to the claim wait. A worker that does not answer changes nothing on
  the server; an older one runs the script to its limit.
- How is *Stop* told from *Pause* and a policy stop, also after a restart? By
  the stored mark.
- How is the race with the delivery settled? By the shared record mutation and
  the second look when the task becomes `Stopped`.
- How is a stored blocked task recognized? It is not: any open exit at the
  watched gate of a `Stopped` task gives way to a new one.

### Deferred to Implementation

- Exact helper names, and which existing tests assert the old rejection of an
  exit command by a pause.

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for review, not implementation specification. The implementing agent should treat it as context, not code to reproduce.*

```mermaid
sequenceDiagram
    participant P as Person
    participant S as Server
    participant W as Worker
    participant R as Runner
    P->>S: Stop
    S->>S: one write: PauseRequested, owner_stop, cancel exit, reopen gate
    S->>S: end the gate's runs in the pair records
    W-->>S: long-poll: is my run still wanted?
    S-->>W: ended
    W->>W: kill the process group, claim again
    R->>S: safe point
    S->>S: Stopped, cancel an exit still open at the gate
    P->>S: choose exit
    S->>S: hold the exit, resume, clear owner_stop
    S->>W: out for the new choice
    S->>R: deliver the exit
```

| Order at the gate | Exit held | Exit sent, no verdict | Exit taken |
|---|---|---|---|
| *Stop* | cancelled now | cancelled at `Stopped` if the gate still waits | kept |
| *Pause* | kept | kept | kept |
| New exit, task `Stopped` | replaces it | replaces it | not possible |
| New exit, task runs | refused, first wins | refused | refused |

---

## Implementation Units

### U1. Stop cancels the exit in the task record

**Goal:** The owner's *Stop* marks the record and cancels an untaken exit.

**Requirements:** R1, R3, R4; F1

**Dependencies:** None

**Files:**
- Modify: `crates/narsor-engine/src/orchestration/model.rs`
- Modify: `crates/narsor-engine/src/orchestration/resume.rs`
- Modify: `crates/narsor-engine/src/orchestration/control_plane.rs`
- Modify: `crates/narsor-engine/src/orchestration/runner_state.rs`
- Modify: `crates/narsor-engine/src/orchestration/operator_commands.rs`
- Modify: `crates/narsor-engine/src/orchestration/scheduler.rs`
- Test: `tests/integration/queue_hooks.rs`

**Approach:**
- Set `owner_stop` in the pause of a stop and in an accepted `StopStep`. Clear
  it at a resume, a start or an archive.
- Cancel an answer that is still `Queued` for the watched episode, and a held
  exit command. Look again when an observation moves the task to `Stopped`,
  and at a resume of a lost task.
- `pause_requested_by_policy` and `pause_requested_by_limit` are false with the
  mark; the stop clears `limit_stop_accepted` and `usage_wait`.
- Write the cancelled exit to the history.
- Refuse an automation's answer while the mark is set, and a person's answer
  while the task is still stopping.

**Execution note:** Start with a failing test that reproduces issue #256.

**Patterns to follow:** `reopen_unused_exit`, `note_reopened_gate`.

**Test scenarios:**
- Covers AE1. Integration: `abandon` ordered, `out` waits for a retry, *Stop*, `abandon` again -> accepted, `out` runs, the runner gets it.
- Covers AE4. Edge case: the runner reported the agent step before *Stop* -> the exit stays consumed, no gate opens.
- Edge case: an answer was delivered but not taken, the runner stops at the gate -> the answer is obsolete and a new exit is accepted.
- Happy path: a held *Change step* and *Stop* -> the same result as for an answer.

- Edge case: the workload is lost while the task stops, then a resume -> the new runner does not get the old answer.
- Edge case: *Stop* during a limit pause, before and after the limit stop is accepted -> `Stopped`, and it stays there.

**Verification:** After *Stop* an untaken exit is cancelled and the gate is back before its exit. One already sent is cancelled at `Stopped` when the gate still waits.

### U2. A stopped task accepts another exit; a pause keeps it

**Goal:** Replacement at `Stopped`; exit commands survive a pause.

**Requirements:** R5, R8, R9, R11, R12; F2

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-engine/src/orchestration/runner_state.rs`
- Modify: `crates/narsor-engine/src/orchestration/operator_commands.rs`
- Modify: `crates/narsor-engine/src/orchestration/control_plane.rs`
- Modify: `crates/narsor-engine/src/controller_protocol/service/operator/input.rs`
- Modify: `crates/narsor-engine/src/controller_protocol/service/operator/commands.rs`
- Modify: `crates/narsor-engine/src/controller_protocol/service/runner_channel/reports.rs`
- Test: `tests/integration/queue_hooks.rs`

**Approach:**
- At a `Stopped` task a new exit settles the open one, reopens the gate and
  begins the new exit, so `out` runs for the new choice.
- The refusal text says that exit scripts run only while they do.
- A resume for work happens only while that work is still open and the task has
  not moved since it was read. Stranded work never resumes an owner's stop.

**Test scenarios:**
- Covers AE6. *Pause* while `out` runs for an answer; `out` ends; resume -> the runner gets `abandon`. The same for an exit ordered by a transition.
- Covers AE7. The paused task gets `approve` -> `out` runs with `approve`, and only `approve` reaches the runner.
- Covers AE8. A record with `released`, a queued `abandon` and no mark -> it stays stopped through a pass and accepts a new exit.
- Edge case: the same *Stop* request is sent again after `Stopped` -> the task stays `Stopped`.
- Error path: a paused task with an ordered `abandon`; a `check` run decides `approve` -> refused, `abandon` stays.
- Error path: a second exit on a running task -> still refused; after `out` ended the text does not say that scripts run.

**Verification:** No exit is refused at a `Stopped` task because of an earlier one.

### U3. The hold and the end of gate runs on the server

**Goal:** No gate script starts or counts after *Stop*, and running ones end.

**Requirements:** R2, R3

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-engine/src/controller_protocol/service/observers/hooks.rs`
- Modify: `crates/narsor-engine/src/controller_protocol/service/observers/schedule.rs`
- Modify: `crates/narsor-engine/src/controller_protocol/service/observers/entries.rs`
- Modify: `crates/narsor-engine/src/controller_protocol/service/operator/commands.rs`
- Modify: `crates/narsor-engine/src/controller_protocol/service/sleep.rs`
- Test: `tests/integration/queue_hooks.rs`

**Approach:**
- The hook claim and the entry check skip the watched gate of a marked task;
  the entry stays on its queue.
- After *Stop*, end the runs of the episode in the pair records: no error file,
  no attempt, the round goes on. A claim looks at the task again after it saved
  its run, and the periodic pass repeats the end after a crash.
- Every command that clears the mark wakes the waiting claims after its write.
- Pending scripts of a marked task do not keep the instance awake.

**Test scenarios:**
- Covers AE2. `out` runs, *Stop*, the script reports success -> the result is refused, the task stays stopped, the gate is open.
- Covers AE3. `out` removed the label, *Stop*, the tick of `check` comes -> nothing to claim; the same with no exit ordered.
- Edge case: `in` runs, *Stop* -> no retry; after a resume `in` runs again.
- Error path: a `check` run that started before *Stop* decides after it -> refused, the task stays stopped.

**Verification:** Between *Stop* and the next act of a person no claim returns a run for the task.

### U4. The worker ends a cancelled script

**Goal:** The script process ends at once.

**Requirements:** R2

**Dependencies:** U3

**Files:**
- Modify: `crates/narsor-protocol/src/controller/observer.rs`
- Modify: `crates/narsor-engine/src/controller_protocol/service/observers/claim_wait.rs`
- Modify: `crates/narsor-server/src/controller_protocol/observer_http.rs`
- Modify: `crates/narsor-api-client/src/api.rs` (or where `claim_observer_run` lives)
- Modify: `crates/narsor-observer-worker/src/worker.rs`
- Test: `tests/integration/observers_worker.rs`, `crates/narsor-server/src/controller_protocol/observer_http.rs`

**Approach:**
- The route answers whether the run ended, held like a claim. Only the current
  worker key opens it. Ending a run wakes it.
- The worker waits for the script and for the route together. When the run
  ended, it drops the script (the group is killed) and sends no result. A
  server without the route turns the watch off for the run; another error is
  tried again after a pause and never ends the script. A server that shuts down
  answers "not ended".

**Test scenarios:**
- Happy path: a script sleeps, the run ends on the server -> the process is gone and the worker claims again.
- Error path: the server has no such route, or does not answer -> the script finishes and its result is sent.
- Integration: the route is refused without the worker key, and answers at once for a run that is not in progress.

**Verification:** A cancelled script does not outlive the stop by more than a moment.

### U5. Offers, views and messages

**Goal:** Clients show the waiting exit and actions that work.

**Requirements:** R6, R7, R9, R10, R11

**Dependencies:** U2

**Files:**
- Modify: `crates/narsor-protocol/src/controller/task/summary.rs`
- Modify: `crates/narsor-engine/src/controller_protocol/service/tasks/view.rs`
- Modify: `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs`
- Modify: `src/cli/task_text.rs`, `src/tui/task_app/tabs/gate.rs`, `crates/narsor-web/ui/js/text.js`
- Test: `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs`, `tests/integration/cli_task_text.rs`, `tests/integration/queue_hooks.rs`

**Approach:**
- An optional summary field names the exit that is ordered and not taken. The
  offer uses it for *Continue* (a resume) at a `Stopped` task that still has
  such an exit (after *Pause*, not after *Stop*) and for the text of
  *Stop*.
- *Start again* is offered at a stopped gate.
- The gate text of a stopped task says that the exit waits for a resume.

**Test scenarios:**
- Covers AE5. A task stopped at a watched gate, *Start again* -> `out` runs, then `in` in a new episode, then the gate waits.
- Happy path: after *Stop* the gate offers *Choose exit*, *Change step*, *Start again*, and no *Continue*; a paused gate with an exit also offers *Continue*, which names it.
- Happy path: *Stop* names the exit when one is ordered, and says nothing of it otherwise.
- Edge case: the CLI text of a stopped task with an ended `out` does not say that scripts run.

**Verification:** Every offered action of a stopped gate is accepted when sent.

### U6. Documentation

**Goal:** The documents describe the new behavior.

**Requirements:** Success criteria

**Dependencies:** U1–U5

**Files:**
- Modify: `docs/user/tasks.md`, `docs/user/tui.md`, `docs/user/automations.md`, `docs/user/web.md`
- Modify: `docs/dev/domain-model.md`, `docs/dev/workflow-schema.md`, `docs/dev/architecture.md` where they describe the old rule
- Modify: `docs/operations/updates.md`

**Approach:** Follow `docs/dev/writing-docs.md`: one place per topic, links elsewhere.

**Test scenarios:** Test expectation: none -- documentation; the `docs_links` test must pass.

**Verification:** No document says that *Stop* keeps an ordered exit.

---

## System-Wide Impact

- **Interaction graph:** owner commands, operator commands, answers, the runner poll, controller observations, the hook and `check` claims, the worker loop, the sleep verdict.
- **Error propagation:** a failure to end a run on the server is logged; the pass repeats it. The stop itself never fails because of it.
- **State lifecycle risks:** a crash between the stop and the end of the runs; a claim that races with the stop.
- **API surface parity:** the server's offer serves the TUI and the web UI; the CLI has `task resume`, `transition`, `select-step` and `restart-step`.
- **Unchanged invariants:** the wire commands, the order pause then cut, the runner, `exiting_gates`, and "the first exit wins" for a running task.

---

## Risks & Dependencies

| Risk | Mitigation |
|------|------------|
| A kept exit command is carried out twice | The last snapshot must still show its gate, and the runner's `command_progress` settles a repeated command from its record |
| A person's order races with *Stop* and resumes the task | The resume needs the work to be open and the generation unchanged |
| A server that is rolled back ignores the mark | It behaves as before the change; no record becomes unreadable |
| The watch adds load | One held request per running script, and the worker runs one script at a time |

---

## Sources & References

- **Origin document:** [requirements](../brainstorms/2026-12-24-stop-at-gate-replaces-exit-requirements.md)
- Issue: #256
