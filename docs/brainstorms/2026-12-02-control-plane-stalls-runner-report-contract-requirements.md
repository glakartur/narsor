---
date: 2026-12-02
topic: control-plane-stalls-runner-report-contract
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Control plane stalls and the runner report contract

## Goal Capsule

- **Objective:** Operators and every other task get prompt answers from the
  control plane while runners report, at any number of active runners. When
  the control plane is slow, runners do not add to its load. Both sides
  follow one written runner report contract.
- **Product authority:** The repository owner. The task named only this file
  path, so the scope in this document is an assumption (see Q1). It is open
  for the owner's correction on the pull request.
- **Open blockers:** None for planning. Q1–Q3 are open on the pull request.
  Planning goes on with the assumptions written next to them.

## Product Contract

### Summary

Write down the runner report contract: which reports a runner sends, how
often, how large, what the control plane answers, and how fast. Then make the
control plane keep it. Runner traffic must not hold the workers or the disk
that owner requests need. A heartbeat that changes nothing must cost almost
nothing. A store failure must not look like a revoked credential.

---

### Problem Frame

There is no written contract for runner reports. The rules are spread over
module comments (`crates/narsor-runner/src/runner/mod.rs:80-88`,
`crates/narsor-runner/src/runner/snapshot.rs:1-13`,
`crates/narsor-engine/src/controller_protocol/mod.rs:71-72`) and one
solution note (`docs/solutions/design-patterns/latest-value-reports-coalesce-per-key-one-send-at-a-time-2026-10-31.md`).
`docs/dev/components.md` lists the `/runner/v1` calls but not their rules.

The code shows several ways in which runner traffic can stall the control
plane. These are inferences from reading the code. No incident report or
measurement backs them yet, so planning must confirm each one with a test
before it builds on it.

- **Blocking work on async workers.** The long-poll handler `get_poll`
  (`crates/narsor-server/src/controller_protocol/http.rs:1001-1007`) and the
  runner credential gate `require_runner` (`http.rs:402-414`) do file I/O
  under a blocking `flock` (`crates/narsor-store/src/lock.rs:39-60`) directly
  on the tokio async workers. The other runner handlers use `blocking()`
  (`http.rs:66-78`), whose comment states the risk: "so a loaded machine
  cannot starve the async workers". Owner requests share those workers and
  time out after 800 ms (`crates/narsor-api-client/src/api/client.rs:98-101`).
- **A durable write per heartbeat.** Each applied snapshot saves the task
  record with fsync and appends a `RunnerReported` event to the task history
  (`crates/narsor-engine/src/orchestration/runner_state.rs:190-205`). A
  heartbeat is not an exact duplicate, because its observation time changes,
  so every runner writes at least every 30 s and up to once a second while
  it is busy (`crates/narsor-runner/src/runner/mod.rs:282-291`). Each write
  also wakes the task's long-poll, which checks again under the same lock.
- **A store failure becomes `401`.** `authenticate_runner` turns any store
  error into "no identity" (`crates/narsor-engine/src/controller_protocol/credentials.rs:825-829`).
  The runner then drops its client and asks for a credential renewal
  (`crates/narsor-runner/src/runner/mod.rs:977-994`). A stalled store thus
  gets extra renewal requests from every runner.
- **Retries without spread.** The runner backoff is a fixed exponential
  series with no jitter (`mod.rs:986-990`). After a restart or a long stall,
  runners that failed at the same moment retry at the same moments.
- **No size limit for snapshots.** Usage reports have a 16 KiB limit
  (`http.rs:134`). Snapshots have only the framework default. The runner
  reads the whole event log for each snapshot (`snapshot.rs:95`), so a long
  task makes each report slower to build.

The one stall on record (commit `7f71402`) had another cause: an unreadable
archived task broke every task scan. It shows the effect, though: when the
control plane stalls, the scheduler, the controller and the TUI all stop.

---

### Requirements

**The contract**

- R1. One document under `docs/dev/` states the runner report contract. It
  covers each runner request (snapshot, usage, long-poll, renew, acks, relay
  uploads), its pacing, its largest size, the answers the control plane can
  give, the meaning of each answer for the runner, and what each side does
  when the other is slow or away.
- R2. The contract stays wire-compatible. Changes are additive, and an old
  runner with a new server, or a new runner with an old server, keeps
  working, in the update order of `docs/operations/updates.md`.
- R3. The existing rules stay. Work never waits for the control plane.
  Failed reports are not replayed: the next report carries the latest state.
  Usage reports are sent one at a time, the latest per harness, with no
  retry. Stale, reordered and redelivered snapshots are refused or ignored as
  they are today.

**Control plane responsiveness**

- R4. Runner requests never hold the workers that serve owner requests. A
  slow store on runner traffic does not make an owner request about another
  task miss its 800 ms timeout.
- R5. The control plane answers each runner request within a stated time
  limit. The long-poll is the one exception, and it never runs longer than
  its stated wait.
- R6. A report of one task never waits for the report or the lock of another
  task. The only exception is the scheduling decision at a limit-driven safe
  point (`runner_poll.rs:33-43`), which stays.
- R7. A heartbeat that changes nothing except its observation time adds no
  task-history event and does not wake the task's waiters. The control plane
  still sees that the runner is alive, and lost-runner detection works as
  before.

**Answers under trouble**

- R8. When the control plane cannot serve a runner request because its store
  fails or it is overloaded, it answers "unavailable, try later", not "not
  authorized". A store stall never makes runners renew their credentials.
- R9. A snapshot larger than the stated limit is refused with a clear
  reason, and the runner logs that reason. In normal use a runner keeps its
  snapshots under the limit, also on a long task.

**Runner pacing**

- R10. Runners spread their retries with jitter. After a control plane
  restart or stall, their reports do not arrive in synchronized waves.
- R11. A runner that gets "unavailable, try later" waits at least the time
  that the answer asks for, then follows its normal backoff.

**Visibility**

- R12. The control plane logs a warning when a runner request goes over its
  time limit (R5). The warning names the task and the request kind, so an
  operator can find a stall without a debugger.

---

### Acceptance Examples

- AE1. **Covers R4, R5.** Twenty runners poll and report. One task's store
  lock stays held for 5 s by a slow write. An owner request for the task
  list returns within 800 ms.
- AE2. **Covers R7.** A runner sits idle for ten minutes and sends only
  heartbeats. The task history gets no `RunnerReported` entry in that time,
  and the task still shows a live runner. When the heartbeats stop, the task
  is reported lost after the same delay as today.
- AE3. **Covers R8, R11.** The store returns an I/O error during a runner
  snapshot. The runner gets "unavailable, try later", waits, and sends again.
  It asks for no credential renewal.
- AE4. **Covers R2, R11.** A runner of the previous release gets the new
  "unavailable, try later" answer. It treats the answer as a failed request,
  backs off, and its task goes on.
- AE5. **Covers R9.** A test sends a snapshot over the limit. The control
  plane refuses it with the reason, and the task record keeps the last good
  state.

---

### Success Criteria

- A load test, with the number of active runners that planning derives from
  the default backend limits and records, shows that owner requests stay
  within 800 ms while the store is slowed down on purpose.
- An idle task no longer grows its task history or writes its record every
  30 s.
- A planner and a reviewer can answer "what may a runner send, and what does
  the control plane promise back?" from the contract document alone.

---

### Scope Boundaries

**Deferred to a follow-up**

- The runner's own responsiveness while a send runs. The snapshot send is
  awaited inside the runner loop for up to 10 s
  (`crates/narsor-runner/src/runner/mod.rs:1785-1790`), and
  `finish_at_safe_point` retries without a deadline (`mod.rs:2168-2199`).
  These stall the runner, not the control plane. See Q1.
- The cost on the runner of building a snapshot from the whole event log
  (`snapshot.rs:95`), unless R9 needs it.

**Outside this work**

- `flock` on network filesystems and cancelling the controller long-poll.
  Both are open items in `docs/follow-ups/2026-10-03-zdalne-backendy-pozostale-prace.md`.
- Owner API performance that does not depend on runner traffic.
- A new, versioned runner protocol (see A1).

---

### Key Decisions

Each decision is also an `[A<n>]` thread on the pull request. Reopen the
thread to change it.

- A1. **Changes to the runner protocol are additive only (R2).** Not taken:
  a versioned `/runner/v2` protocol, because it needs every runner and server
  updated in lockstep and a migration note, while the problems above can be
  fixed with additive changes.
- A2. **Time limits come from existing timeouts (R5).** The runner gives up
  on a request after 10 s
  (`crates/narsor-controller-client/src/client.rs:22`), so the limit for
  non-poll requests must be well below 10 s. Planning picks the number and
  writes it in the contract. Not taken: a value set here, because nothing
  has been measured yet.
- A3. **Retries get jitter on the runner (R10).** Not taken: rate limiting
  only on the server. A server limit refuses the load, but it does not stop
  synchronized retries from arriving.
- A4. **Problems are proven by tests that slow down the store on purpose,
  not by production metrics (success criteria).** There is no metrics stack
  in the repository. Not taken: adding metrics first, because that is a
  separate piece of work.
- A5. **This document stays at the path the task named,
  `docs/brainstorms/…-requirements.md`.** The `ce-brainstorm` default is
  `docs/plans/`. The task named this path, and the next workflow step reads
  it from here.
- A6. **The contract document lives under `docs/dev/` (R1)**, next to
  `components.md` and `workflow-schema.md`. Not taken: a solution note under
  `docs/solutions/`, because a contract is a reference, not a lesson.

---

### Dependencies / Assumptions

- The control plane already takes a runner as live from the last contact in
  its session as well as from the last applied snapshot
  (`crates/narsor-engine/src/controller_protocol/service/tasks/summary.rs:188-198`).
  R7 relies on this. Planning must confirm that lost-runner detection and
  slot release do not need a record write per heartbeat.
- An older runner treats any non-success answer other than `401` as a failed
  request with backoff (`crates/narsor-runner/src/runner/mod.rs:977-994`).
  R8, R11 and AE4 rely on this.

---

### Outstanding Questions

Open on the pull request. Planning goes on with the assumption given.

- Q1. **Scope.** The task gave only a file path. Assumption: this work fixes
  stalls of the control plane caused by runner traffic and writes the
  contract. Runner-side stalls caused by a slow control plane are deferred.
  Options: (a) as assumed, recommended; (b) also fix the runner-side stalls
  in this work; (c) only write the contract, with no change in behavior.
- Q2. **Heartbeats leave the task history (R7).** `narsor-cli` prints
  `RunnerReported` entries (`src/cli/task_text.rs:1221`), so users see fewer
  history lines. Assumption: yes. Options: (a) no history entry for a
  heartbeat, recommended; (b) one entry per heartbeat as today, which keeps
  the write cost; (c) one entry per minute at most.
- Q3. **A new "unavailable, try later" answer in the runner API (R8, R11).**
  Assumption: yes, as `503` with a retry delay. Options: (a) add it,
  recommended, because it is additive and old runners back off on it;
  (b) keep the current answers and only stop turning store errors into
  `401`, using a plain `500`.

### Deferred to Planning

- Which handlers move off the async workers, and how (R4).
- The exact time limits and the snapshot size limit (R5, R9, A2).
- How the control plane records liveness without a record write (R7).
- The jitter formula (R10).
