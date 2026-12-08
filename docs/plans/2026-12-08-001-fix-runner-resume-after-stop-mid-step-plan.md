---
title: "fix: A resume after a stop mid-step goes on with the cut agent step"
type: fix
status: completed
date: 2026-12-08
origin: docs/brainstorms/2026-12-08-stop-then-comment-resumes-cut-agent-step-requirements.md
---

# fix: A resume after a stop mid-step goes on with the cut agent step

## Summary

A clean launch whose execution is `Unknown` (left by *Stop* mid-step)
recovers the execution, with or without the owner's comment, as the
recovery path does today. A launch whose start fails for an execution that
should go on reports `owner_decision_required` instead of a raw error.

---

## Problem Frame

See origin. In short: *Stop* settles the cut pass, reconciliation leaves the
execution `Unknown`, and the runner closes its session cleanly. The next
launch is a clean continuation, and `go_on` starts a pass only for
`Running | Paused`. For `Unknown` it logs a warning and starts nothing, so the
task shows `running` while no agent works. Killing the runner leaves the
session open, the next launch recovers, and that is why the workaround works.

---

## Requirements

- R1. A resume after *Stop* on an agent step goes on with the cut step
  (origin R1, AE1).
- R2. The owner's comment reaches the agent with that recovery, exactly once
  (origin R2, AE1).
- R3. A plain *Resume* without a comment does the same (origin R3, AE2).
- R4. *Pause* and a resume after it keep working (origin R4).
- R5. A runner in `running` with no pass, no pending input and nothing it
  will start reports `owner_decision_required` (origin R5, AE3).

---

## Scope Boundaries

- *Stop* keeps its meaning: `Stopped` + `TaskState::Paused`; what
  `stop_step` writes into the execution does not change (see origin, and
  `docs/solutions/design-patterns/stop-ends-stopped-interrupt-ends-interrupted-2026-11-11.md`).
- No change to *Interrupt*, auto-resume, loss counting, the server's
  `submit_comment` / `resume_for_comment`, or the TUI.
- Conductor chat is out of scope.

### Deferred to Follow-Up Work

- A runner left idle after a **withdrawn limit stop** (`decide_limit_stop`
  sends `Continue` at the safe point, and `finish_at_safe_point` only
  reopens the session). This is not the owner's *Stop* path: an owner
  pause never gets `Continue` (Resume from `PauseRequested` is illegal), so
  it always ends in `Stopped` and goes through U1. A fix there must not
  recover an execution that an owner *Interrupt* or a usage-limit park left
  idle, so it needs its own design (see review notes in this plan's
  history).
- A general "idle while running" detector. After U1 no known owner path
  leaves a runner idle; a tick-based detector risks false positives.
- A `docs/solutions/` entry for this bug (after the fix lands, via
  `ce-compound`).

---

## Context & Research

### Relevant Code and Patterns

- `crates/narsor-runner/src/runner/mod.rs`
  - `start_work` — picks `Continuation::Clean` when the stored session is
    closed; `Clean` calls `take_startup_moves` then `go_on`.
  - `go_on` — the gap: `Failed` + comment recovers, `Running | Paused` takes
    the comment, every other status (incl. `Unknown`) only warns.
  - `recover` — already treats `NotApplicable { status: Unknown }` and
    `InterruptedAction` as "needs recovery" and calls `recover_with_message`
    with the owner's untaken comment. This is the behavior to reuse.
  - `recover_with_message` — begins the recovery, marks the comment as
    given, spawns the pass.
  - `resume_pass` — starts a pass only for `Running | Paused`.
  - `finish_at_safe_point` — on `RunnerDirective::Continue` it only calls
    `reopen_session` and returns to `drive`; no pass is started.
  - `stop_after_refused_moves` — the existing pattern for closing the
    session and reporting `PROBLEM_OWNER_DECISION` with a snapshot.
- `crates/narsor-runner/src/runner/commands.rs` — `stop_step` (abort pass,
  `settle_interrupted`).
- `crates/narsor-exec/src/engine/runner/human_input/operations.rs` —
  `settle_interrupted` runs `reconcile` first, which is what leaves the
  execution `Unknown` for an agent action cut in flight.

### Test fixtures to reuse

`crates/narsor-runner/src/runner/session_tests.rs`: `stopped_mid_step`
(clean stop, execution `Unknown`), `lost_mid_step`, `paused_between_steps`,
`resumed`, `launch_with_comment`, `launch_without_comment`, and the
existing tests `a_step_chosen_after_a_stop_mid_step_gets_the_owners_comment`
and `a_comment_after_a_loss_mid_step_continues_its_session` as shape models.

### Institutional Learnings

- `docs/solutions/design-patterns/stop-ends-stopped-interrupt-ends-interrupted-2026-11-11.md`
  — Stop ordering (`Pause` then `StopStep`); do not turn Stop into Interrupt.
- `docs/solutions/architecture-patterns/auto-resume-policy-for-lost-workloads-2026-10-11.md`
  — recovery runs only on an explicit owner or policy decision. A clean
  resume of a stopped task *is* an explicit owner decision, so recovering
  there does not break this rule.

---

## Key Technical Decisions

- **Recover in `go_on`, not in `stop_step`.** `go_on` is the one place both
  the clean launch and the live runner can reach; changing what `stop_step`
  leaves behind would touch the documented Stop semantics and every reader
  of `Unknown`.
- **Recovery comment does not name Stop.** A clean launch can also find
  `Unknown` after an *Interrupt* followed by a pause and resume, or after a
  refused startup move. The runner's comment says it is an owner resume of
  a step that was cut and whose effect is unknown. Exact wording is an
  implementation detail.
- **Live-runner `Continue` is out of scope.** Review showed it comes only
  from a withdrawn limit stop, not from the owner's *Stop*; see Deferred.
- **Safety net = a failed start reports `owner_decision_required`.** The
  net handles an engine error from `go_on` at the clean launch instead of
  letting it end the runner with a raw `RunnerError`. No new problem code,
  no new UI.

---

## Implementation Units

### U1. Clean launch recovers an `Unknown` execution

**Goal:** A resume (with or without comment) of a task stopped mid-step
starts the recovery of the cut step.

**Requirements:** R1, R2, R3, R4

**Dependencies:** none

**Files:**
- Modify: `crates/narsor-runner/src/runner/mod.rs`
- Test: `crates/narsor-runner/src/runner/session_tests.rs`

**Approach:**
- In `go_on`, handle `ExecutionStatus::Unknown` like the `needs_recovery`
  branch of `recover`: take the owner's untaken comment and call
  `recover_with_message` with the runner's comment (see Key Technical
  Decisions). `prepare_recover` already accepts `Unknown` with no in-flight
  action record.
- Leave the `Running | Paused`, `Failed` and terminal branches as they are.

**Execution note:** Start with the failing test for AE1; it must fail (the
agent of the cut step is never called) before the change. Settle the test
with a timeout so the red run fails, not hangs.

**Test scenarios:**
- Covers AE1. Given a new fixture that records an `ActionStarted` with a
  reported harness session (as `lost_mid_step` does), runs
  `settle_interrupted` so the execution is `Unknown`, and closes the session
  cleanly, plus a launch with the owner's comment and no startup moves:
  when the runner begins, the agent of the cut step is called with
  `resume_session` equal to that session id, its prompt holds the comment,
  the execution ends `Completed`, and the comment key is recorded as taken.
- Covers AE2. Same fixture, `launch_without_comment`: the agent of the cut
  step is called and the execution ends `Completed`.
- Edge: a second poll / relaunch that delivers the same comment does not
  give it to the agent a second time (taken-key check).
- Regression for R4: `paused_between_steps` + comment still goes on as today
  (the existing tests cover this; confirm they still pass, add none).

**Verification:** The new tests fail on `main` and pass after the change;
existing stop/select-step tests stay green.

### U3. Safety net: a failed start reports an owner decision

**Goal:** When the clean launch cannot start the work of an execution that
should go on (`Unknown`, `Running` or `Paused`), the runner closes its
session and reports `owner_decision_required`, so the TUI shows a stopped
task with a reason instead of a runner that died with a raw error.

**Requirements:** R5

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-runner/src/runner/mod.rs`
- Test: `crates/narsor-runner/src/runner/session_tests.rs`

**Approach:**
- In the `Continuation::Clean` branch of `start_work`, when `go_on` returns
  an engine error for an `Unknown`, `Running` or `Paused` execution, do not
  propagate it: close the session and report `PROBLEM_OWNER_DECISION` with
  a snapshot, as `stop_after_refused_moves` does, with a message that says
  the step could not be started and the owner must decide.
- Storage or I/O errors still propagate as today.

**Test scenarios:**
- Covers AE3. Given an `Unknown` execution that `try_begin_recover_with`
  refuses (for example, an existing claim on the execution), when the
  runner begins on a clean launch, it exits with `RunnerExit::Problem` whose
  code is `owner_decision_required`, and the session is closed.
- Negative: an execution waiting for input (`InputNeeded`) or finished
  (`Completed`) starts no pass and does not trigger the net.

**Verification:** The net fires only for a refused start; all existing
runner tests stay green.

---

## Risks & Dependencies

| Risk | Mitigation |
|------|------------|
| U3 hides a real bug behind an owner-decision problem. | Only engine refusals at the clean launch are caught; the problem message carries the engine's reason; storage errors still propagate. |
| A recovery after a clean stop restarts the step instead of continuing its session, losing agent context. | Same behavior as recovery after a loss today; the U1 fixture records a harness session and the test asserts `resume_session`. |

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-08-stop-then-comment-resumes-cut-agent-step-requirements.md](../brainstorms/2026-12-08-stop-then-comment-resumes-cut-agent-step-requirements.md)
- Related code: `crates/narsor-runner/src/runner/mod.rs`, `crates/narsor-runner/src/runner/commands.rs`
- Related plan: `docs/plans/2026-11-11-001-feat-akcje-taska-pauza-stop-panel-plan.md`
