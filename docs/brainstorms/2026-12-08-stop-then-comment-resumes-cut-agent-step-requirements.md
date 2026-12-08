---
date: 2026-12-08
topic: stop-then-comment-resumes-cut-agent-step
---

# Stop, then comment: the cut agent step goes on

## Summary

After the owner stops a task on an agent step, a resume (a comment in the
step chat, or a plain *Resume*) goes on with the step that the stop cut. The
comment reaches the agent the same way it does after a recovery today. A
runner that reports `running` but has no work to drive tells the owner so,
and does not stay silent.

---

## Problem Frame

Observed in the TUI on `wruw-bugfix v6`, step 2 (`diagnose`, an agent step):

1. The owner uses *Stop* while the agent works.
2. The task shows as stopped. The owner writes a comment in the step chat.
3. The header shows `● running · step 2 · ✨ diagnose · wruw-bugfix v6 · 10m`,
   but the footer shows `agent does not work · tracking`. Nothing happens.
4. The only way out is to stop the daemon and kill `narsor-runner`. After
   that the task works again.

Cause, found by reading the code (not yet shown by a test):

- *Stop* cuts the pass. Settling the cut reconciles the execution, and an
  agent action cut in flight leaves the execution `Unknown`. The runner then
  closes its session cleanly at the safe point.
- The resume starts a new runner. A cleanly closed session means a clean
  continuation, which only goes on with executions that are `Running` or
  `Paused`. For `Unknown` it logs "a comment to the agent waits, but the
  execution cannot take it" and starts no pass.
- The runner reports itself ready, so the control plane shows `running` and
  launches nothing else. No pass runs, so the footer shows that the agent
  does not work.
- Killing the runner leaves its session open. The next launch takes the
  recovery path, which recovers an `Unknown` execution and takes the
  comment. That is why the workaround works.

The cost: *Stop* followed by a comment — the normal way to correct an agent
— silently hangs the task, and the status in the TUI says the opposite of
what is true.

---

## Requirements

**Resume after a stop**
- R1. When a task stopped by *Stop* on an agent step is resumed, the step
  that the stop cut goes on: it is recovered as an interrupted action is
  recovered today (continue the step's session, or restart the step with a
  note).
- R2. The owner's comment that resumed the task reaches the agent with that
  recovery, once. It is not lost and not given twice.
- R3. R1 holds for a plain *Resume* without a comment too.
- R4. A pause (*Pause*, which waits for the step to end) and a resume after
  it keep working as today.

**Honest status**
- R5. A runner that reports `running` but has no pass, no pending input and
  nothing else it will start does not stay in that state silently. It
  reports that the owner must decide (the existing "owner decision
  required" problem), so the TUI shows the task as stopped with a reason,
  not as running.

---

## Acceptance Examples

- AE1. **Covers R1, R2.** Given an agent step cut by *Stop* and the task
  stopped, when the owner writes "check the logs first" in the step chat,
  the agent of that step works again and its next prompt holds the comment.
- AE2. **Covers R3.** Given the same stopped task, when the owner uses
  *Resume* without a comment, the agent of the cut step works again.
- AE3. **Covers R5.** Given a runner whose execution cannot go on and which
  starts no pass, the task does not show `running` with
  `agent does not work`; it shows that the owner must decide, with a reason.

---

## Success Criteria

- *Stop* → comment → the agent works again, with no daemon stop and no
  killed process.
- A test reproduces the hang before the fix and passes after it.
- The header and the footer never disagree for long: `running` means a pass
  runs, a question waits, or work is about to start.

---

## Scope Boundaries

- No change to what *Stop* means: it still ends in `Stopped` and
  `TaskState::Paused` (see
  `docs/solutions/design-patterns/stop-ends-stopped-interrupt-ends-interrupted-2026-11-11.md`).
- No change to *Interrupt*, auto-resume or loss counting.
- No new UI. R5 uses the existing problem report and its display.
- The conductor chat is out of scope; this is about the step chat comment
  and *Resume*.

---

## Key Decisions

- Reuse the recovery path for a clean start whose execution is `Unknown`,
  instead of changing what *Stop* writes into the execution: the stop
  semantics are documented and other paths rely on them.
- Add the safety net (R5) in the same change: the hang was hard to see
  because the runner looked healthy. It is separable if planning finds it
  costly.

---

## Dependencies / Assumptions

- The cause is from reading the code; planning should confirm it with a
  failing test first.
- Unverified: whether the web UI shows the same symptom. It uses the same
  server and runner, so the fix should cover it.
