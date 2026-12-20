---
title: "fix: Hold tasks while the controller's Docker does not answer"
type: fix
status: completed
date: 2026-12-20
origin: docs/brainstorms/2026-12-20-docker-not-ready-at-start-requirements.md
issue: 237
---

# fix: Hold tasks while the controller's Docker does not answer

## Summary

A Docker-mode local controller gets a background Docker check. The check
runs often while Docker does not answer and rarely while it answers. The
results of task starts also update it. Every heartbeat reports
`docker_answers` and the last known daemon id. While the lease holder
reports "does not answer", the server holds admissions. New tasks and
owner resumes and starts of `Stopped` tasks wait in `Queued` with the
new reason `docker_not_answering`. Automatic resumes stay due, as they
do while the controller is offline. When the next heartbeat reports
"answers", the normal scheduling and resume passes release the tasks. All frontends
refuse **Build** with a Docker-specific reason. They share one flow.

---

## Problem Frame

Issue #237 (see origin: `docs/brainstorms/2026-12-20-docker-not-ready-at-start-requirements.md`).
`LocalBackend` stores the daemon id in a `OnceLock`. The controller reads
the id once at start, and after that only during environment assembly
while no id is stored. When Docker does not answer at start, every
heartbeat reports no capability and the server clears the stored one.
Tasks are then admitted and fail. **Build** is refused with "not connected".
A changed daemon id is never seen.

---

## Requirements

- R1. The background check never blocks a heartbeat.
- R2. The check runs about every 15 s while Docker does not answer. It
  runs rarely (5 min) while Docker answers, and also at each task start.
- R3. A failed check, also one at a task start, sets "does not answer" at
  once and switches to the frequent interval.
- R4. Every successful run of the checker reads the daemon id again. A
  changed id is reported in the next heartbeat. A successful check at
  task start records only the "answers" state (it uses the
  `check_available` call that the start already makes). This narrows
  origin R4 so that the start makes no extra Docker call. A changed id
  is seen at the next run of the checker.
- R5. A failed check keeps the last known daemon id.
- R6. A Docker-mode heartbeat reports the last known daemon id and whether
  the daemon answers.
- R7. While the controller reports "does not answer", the server holds
  every admission with its own queue reason. It releases the held tasks
  without a user action.
- R8. A held task does not fail. The task summary shows its wait like the
  other queue reasons.
- R9. While the controller reports "does not answer", every frontend
  refuses **Build** with the Docker reason.
- R10. An older peer works as today.
- R11. The process mode and Kubernetes do not change.

**Origin flows:** F1 (Docker is down at start), F2 (Docker stops while the
controller runs).
**Origin acceptance examples:** AE1, AE2, AE4 and AE5 in full. AE3 on the
controller side only; the frontend side is deferred (see Scope Boundaries).

---

## Scope Boundaries

- No change to running tasks when Docker stops, to the heartbeat interval
  (15 s) or to the D58 resume policy.
- No change to the Kubernetes controller or the process mode.
- No retry inside a task start. In the assembly path the task that finds
  the outage fails as today. In the container-create path the controller
  already retries silently while it is in `Provisioning`.

### Deferred to Follow-Up Work

- The client caches its own daemon id
  (`TaskImageFlow.daemon_id: OnceCell`) for the whole life of the process
  (AE3 on the frontend side). AE3 needs the *controller* to report the new
  id, and this plan delivers that. A long-running TUI or web process that
  keeps an old id of its own is a separate, client-side cache problem.
  Record it as a follow-up issue.
- The unfiled P2 about old clients that read new queue reasons. This plan
  covers it only with the note in the update order document.

---

## Context & Research

### Relevant Code and Patterns

- `crates/narsor-controller/src/local/backend.rs`: `daemon_id: Arc<OnceLock<String>>`,
  `docker_capability(ask)`, `assemble_here`, `create`, `off_thread`.
- `crates/narsor-controller/src/local.rs` (around line 695): the startup id
  read and the first heartbeat.
- `crates/narsor-controller/src/local/container/mod.rs`:
  `ContainerRunners::preflight` (`check_available`; `Unreachable` is
  transient) and the `docker-events` thread. That thread is the model for a
  dedicated checker thread.
- `crates/narsor-controller-runtime/src/backend.rs`:
  `ExecutionBackend::image_capability`.
  `crates/narsor-controller-runtime/src/controller.rs`: the heartbeat in
  `ensure_lease`.
- `crates/narsor-protocol/src/controller/enrollment.rs`: `HeartbeatRequest`
  (optional fields, no `deny_unknown_fields`, and `problem()`).
- `crates/narsor-protocol/src/controller/task/summary.rs`: `QueueReason`
  with `#[serde(other)] Unrecognized` and `describe()`.
- `crates/narsor-engine/src/controller_protocol/credentials.rs`:
  `ControllerRecord.image_capability`, `record_heartbeat_reporting`.
- `crates/narsor-engine/src/controller_protocol/service/enrollment/controllers.rs`:
  `ProtocolService::heartbeat`, which runs `reschedule()` on a change.
- `crates/narsor-engine/src/orchestration/scheduler.rs`: `schedule_with`
  (the `TaskImageMissing` branch) and `command_with_capacity_from`
  (`queue_resume`).
  `crates/narsor-engine/src/orchestration/control_plane.rs`:
  `command_routed` and `auto_resume`.
- `crates/narsor-engine/src/controller_protocol/service/scheduling/`:
  `limit_stop.rs::scheduling_policy`, `auto_resume.rs`.
- `crates/narsor-engine/src/controller_protocol/service/task_image.rs`:
  `task_image_target`, `TaskImageStatus`.
- `crates/narsor-api-client/src/task_image.rs`: `PublicationTarget::resolve`,
  `TaskImageFlow::build`. Also `task_image/text.rs` and
  `crates/narsor-web/src/task_image.rs`.
- Queue-reason labels: `src/cli/task_text.rs`,
  `src/tui/task_app/{tabs/info.rs,detail.rs,list.rs}`,
  `crates/narsor-web/ui/js/model.js`, `crates/narsor-web/ui/js/ui/tabs/info.js`.
- Test doubles: `crates/narsor-docker/src/docker_fake.rs` (`set_unreachable`,
  `set_daemon_id`) and `crates/narsor-api-client/src/task_image/testing.rs`.

### Institutional Learnings

- `docs/solutions/architecture-patterns/auto-resume-policy-for-lost-workloads-2026-10-11.md`:
  a wait in the queue uses no D58 attempt. Only an entry into `Interrupted`
  counts a loss, and this was verified in `orchestration/resume.rs`. Wire
  enums need `Unrecognized`. Upgrade order: server, controllers, clients.
  Test loop bodies as public functions.
- `docs/solutions/design-patterns/latest-value-reports-coalesce-per-key-one-send-at-a-time-2026-10-31.md`:
  one check at a time. The heartbeat reads one shared latest value.
- `docs/solutions/design-patterns/offer-and-consumer-must-share-one-predicate-comment-after-loss-2026-11-22.md`:
  the server hold and the frontend refusal share one meaning of the flag.
- `docs/solutions/conventions/test-network-features-through-trait-seams-not-tcp-servers-2026-10-31.md`:
  use `FakeDocker` and `ManualClock`. Do not use a real daemon.
- `docs/plans/2026-12-20-001-fix-transient-image-pull-failure-plan.md`:
  timings are injectable values. Tests use real time with millisecond
  durations.
- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`:
  web JS changes need `node --test crates/narsor-web/ui-tests/*.mjs`.

### External References

None. The local patterns cover this work.

---

## Key Technical Decisions

- **Wire shape: one new optional flag, not a new capability kind.**
  `HeartbeatRequest` gets `docker_answers: Option<bool>` (serde default,
  skipped when `None`). While a daemon id is known, `image_capability`
  stays `Docker { last id }`, also while Docker does not answer. An older
  server therefore keeps the id (R5, R10). When no id was ever read, the
  capability stays absent as today, so an older server admits tasks as
  today (AE5). Only `Some(false)` holds tasks. `None` (an older
  controller, the process mode or Kubernetes) never holds tasks (R10, R11).
  `TaskImageStatus` gets the same field for the frontends. The one
  meaning ("`Some(false)` means it does not answer") is a small helper in
  `narsor-protocol`. The server and the client flow both use it.
- **How each kind of admission is held.** Each kind uses the hold
  that already exists for it, so no new lifecycle route is needed.
  - A new task gets `QueueReason::DockerNotAnswering` in `schedule_with`.
    The task takes no place in the capacity line, like `TaskImageMissing`.
    The precedence is `ControllerOffline`, then `DockerNotAnswering`, then
    `TaskImageMissing`, then capacity.
  - An owner `Start` or `Resume` of a `Stopped` task that holds no slot
    goes to `Queued` at its own key (the existing `queue_resume` route,
    with Docker down as one more cause). The next pass gives it the Docker
    reason. In `command_with_capacity_from`, the check of
    `policy.docker_down` sits inside the `takes_slot` gate. The capacity
    rule does not change.
  - The automatic resume follows the controller-offline precedent in
    `auto_resume_pass`. While the lease holder reports "does not answer",
    the due attempt is skipped, the task stays `Interrupted`, keeps its
    slot (the D58 contract: "an interrupted task still holds its slot"),
    and the next pass after "answers" resumes it. Its summary shows the
    planned automatic resume (`LossState::AutoResume`), not a queue
    reason. This is a deliberate narrowing of R8 for this case: the task
    is not queued, and routing `Interrupted` through `Queued` would free
    its slot under a concurrency limit.
  - An owner `Start` or `Resume` of an `Interrupted` or `Unknown` task
    goes to `Provisioning` as today, because that task already holds its
    slot. With a stored daemon id the start waits in the controller
    (`preflight` returns a transient `Unreachable`). Without one, it fails
    once in assembly, the same "first task finds the outage" case that the
    origin accepts. This is a deliberate narrowing of R7 for this case.
- **Granted reservations stay.** This is the same as for
  `ControllerOffline`. A task that already holds a reservation or runs in
  `Provisioning` waits in the controller. The container-create path
  already retries `Unreachable` without a loss.
- **A held automatic resume uses no attempt.** The pass skips it before
  any receipt or `AutoResumed` event is written, and a loss is counted
  only on entry into `Interrupted` (verified in `orchestration/resume.rs`).
- **Checker: a dedicated thread.** The local backend in Docker mode owns
  a `docker-check` thread, like `docker-events`. The thread runs one
  check at a time with `docker.daemon_id()` and writes one shared state
  (`answers: Option<bool>`, `daemon_id: Option<String>`). The default
  intervals are 15 s while Docker does not answer and 5 min while it
  answers. Tests can inject them. A blocking call of up to 30 s never
  touches the async runtime or a heartbeat (R1).
- **The first check runs before the controller connects.** The existing
  startup `spawn_blocking`, which is awaited before connect, runs one
  check synchronously, and the thread starts after it. The first
  heartbeat, including the remote first heartbeat in
  `crates/narsor-controller/src/local.rs`, therefore carries a real
  result, not `None`. A `None` would let the new lease admit tasks into
  the F1 failure.
- **The checks at task start reuse calls that the start already makes.**
  `assemble_here` (the daemon id) and `ContainerRunners::preflight`
  (`check_available`) report their result to the shared state. A
  failure sets "does not answer" at once and wakes the checker to the
  frequent interval (R2, R3). No extra Docker call is added. With a
  stored id, Docker down makes `preflight` return a transient
  `Unreachable`, so that task waits in `Provisioning`. Without a stored
  id, assembly fails, the task becomes `Interrupted`, and its automatic
  resume is held (AE2).
- **Heartbeat when the state changes.** The controller loop sends a
  heartbeat early when the reported (capability, answers) pair differs
  from the last pair it sent. The checker fires the local backend's
  `WakeSignal` (the source of `ExecutionBackend::changed`) on any change
  of `answers` or the id, so an idle loop wakes up from its long poll and
  sends the heartbeat at once. The normal 15 s interval stays. This
  closes most of the race with the 0-second first automatic resume.
  What is left (the loss report arrives before the heartbeat) costs at
  most one attempt, and the origin accepts this ("except at most the task
  that discovers the outage").
- **Build refusal:** `PublicationTarget` gets a `DockerNotAnswering`
  variant. `PublicationTarget::resolve` returns it when the status reports
  `Some(false)`, and it takes precedence over `Unknown` and `Local`/
  `Registry`. `TaskImageFlow::build` refuses it with "Docker on the
  controller does not answer; start Docker there and try again." CLI, TUI
  and web all use this flow. Their exhaustive matches get the new arm.

---

## Open Questions

### Resolved During Planning

- The race with the first automatic resume: closed by the heartbeat on a
  change. The rest is accepted.
- `Interrupted` → `Queued` route: not used. Automatic resumes are skipped
  and keep their slot. Owner resumes of `Interrupted` tasks go straight
  to `Provisioning` (see Key Technical Decisions).
- The task start path while an id is stored: `preflight` is transient
  `Unreachable`, so the task waits in `Provisioning` and no loss is
  recorded. That call now also updates the state (R3).
- A wait in the queue uses no attempt: verified in
  `orchestration/resume.rs`, where only an entry into `Interrupted` counts.
- The check runs on a dedicated thread, with a rare interval of 5 min.
- Protocol shape: see the first decision.
- Frontends: the Build refusal is in one place, `TaskImageFlow::build`.

### Deferred to Implementation

- The exact place in the `Controller` loop where the early heartbeat
  happens, compared with the loss reports in the same iteration.

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for review, not implementation specification. The implementing agent should treat it as context, not code to reproduce.*

```mermaid
sequenceDiagram
    participant Chk as docker-check thread
    participant St as DockerState (shared)
    participant Ctl as Controller loop
    participant Srv as Server (ProtocolService)
    participant Sch as Scheduler
    Chk->>St: daemon_id() ok → answers=true, id=X / err → answers=false (keep id)
    Note over Chk: sleep 15 s if down, 5 min if up; woken by a failed start
    Ctl->>St: read (capability, answers)
    Ctl->>Srv: heartbeat {image_capability: Docker{X}, docker_answers:false} (early on change)
    Srv->>Srv: record; changed → reschedule()
    Srv->>Sch: policy.docker_down = lease holder reports Some(false)
    Sch-->>Srv: new tasks, Stopped resumes → Queued(docker_not_answering); auto resumes skipped
    Chk->>St: ok → answers=true
    Ctl->>Srv: heartbeat {docker_answers:true}
    Srv->>Sch: reschedule → Admit held tasks; next auto-resume pass resumes Interrupted
```

---

## Implementation Units

### U1. Protocol: Docker state in the heartbeat, status, and the queue reason

**Goal:** Wire types for the new state, compatible with older peers.

**Requirements:** R6, R8, R9, R10

**Dependencies:** none

**Files:**
- Modify: `crates/narsor-protocol/src/controller/enrollment.rs` (`HeartbeatRequest.docker_answers`)
- Modify: `crates/narsor-protocol/src/controller/task/summary.rs` (`QueueReason::DockerNotAnswering`, `describe`)
- Modify: `crates/narsor-protocol/src/controller/task_image.rs` (shared helper meaning "does not answer"; `TaskImageStatus.docker_answers`)
- Test: the same files' test modules

**Approach:**
- An optional `docker_answers` field with serde default and
  skip-if-none. The helper treats only `Some(false)` as "does not answer".
- `describe()`: "waiting for Docker on the controller".
- Add the same optional field to `TaskImageStatus` in
  `crates/narsor-protocol/src/controller/task_image.rs`. U4 fills it.

**Patterns to follow:** the existing `image_capability` field. The
`QueueReason::TaskImageMissing` variant and its test.

**Test scenarios:**
- A heartbeat with `docker_answers: false` and a Docker capability
  round-trips. A `{}` heartbeat decodes with `None` (an older controller).
- A heartbeat JSON with an unknown extra field still decodes (an older
  server receives a newer controller).
- `docker_not_answering` round-trips. The existing "newer reason reads as
  Unrecognized" test still holds.

**Verification:** the protocol tests pass. The new field is absent from
JSON when it is `None`.

---

### U2. Local controller: background Docker check and shared state

**Goal:** Replace the once-only daemon id with a state that is checked
again and again.

**Requirements:** R1, R2, R3, R4, R5, R11; F1, F2; AE1, AE2, AE3

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-controller/src/local/backend.rs` (replace `daemon_id: OnceLock` with a shared `DockerState`; `docker_capability`, `assemble_here`, `create`)
- Create: `crates/narsor-controller/src/local/docker_check.rs` (state, one-check function, thread loop, intervals)
- Modify: `crates/narsor-controller/src/local/container/mod.rs` (`preflight` reports the result of `check_available`)
- Modify: `crates/narsor-controller/src/local.rs` (run the first check in the awaited startup `spawn_blocking`, then start the checker thread in Docker mode, and wire the intervals into the configuration)
- Test: `crates/narsor-controller/src/local/docker_check.rs` (unit), `crates/narsor-controller/src/local/container/tests.rs`

**Approach:**
- The state has `answers: Option<bool>` (`None` until the first check)
  and `daemon_id: Option<String>`. On success it sets both. On failure
  it sets `answers = false` and keeps the id.
- `check_once(docker, state) -> next delay` is public and tested
  directly. The thread loop waits for the delay or for a wake-up from a
  failed start (a channel). The thread holds only the shared state, the
  `DockerTransport` and the wake signal, never a `LocalBackend` clone
  (`LocalBackend` is `Clone`). It stops when the last `Arc` of its wake
  sender is dropped. On a change of `answers` or the id it fires the
  backend's `WakeSignal`.
- The `docker_capability()` read returns `Docker { last id }` when an id
  is known. `docker_answers()` returns the state's `answers`. In the
  process mode the checker does not start and both return what they
  return today, with `answers` as `None`.
- `assemble_here`: with no stored id, call `daemon_id` once. Record a
  success or a failure in the state. The task still fails as today when
  there is no id.
- `preflight`: `Unreachable` from `check_available` records a failure.
  Success records "answers". The id is not read there, so the id is
  refreshed only by the checker or by assembly.

**Execution note:** Implement test-first against `FakeDocker`.

**Patterns to follow:** the `docker-events` thread in
`container/mod.rs`. `FakeDocker::set_unreachable` and `set_daemon_id`.

**Test scenarios:**
- Covers AE1. Start with the fake unreachable: the state is
  `answers=false`, no id, and the next delay is the down interval. Make
  the fake reachable and run the check: `answers=true` with the id, and
  the next delay is the up interval.
- Covers AE3. With the id `A` stored, the fake changes to `B`: the next
  check stores `B`.
- R5. With the id `A` stored, the fake becomes unreachable: after the
  check `answers=false` and the id is still `A`.
- Covers AE2 / R3. The state is "answers" and the fake is unreachable. A
  preflight at task start returns transient and the state flips to
  `answers=false` without a run of the checker. The checker is woken and
  uses the down interval.
- The thread loop with millisecond intervals: the fake starts
  unreachable and becomes reachable, and the state turns to "answers"
  within a few intervals.

**Verification:** the controller unit tests pass. No `OnceLock` id remains.

---

### U3. Controller runtime: report the state, heartbeat early on change

**Goal:** Every heartbeat carries `docker_answers`, and a change is sent
without waiting for 15 s.

**Requirements:** R6, R7 (latency), R10, R11

**Dependencies:** U1, U2

**Files:**
- Modify: `crates/narsor-controller-runtime/src/backend.rs` (`ExecutionBackend::docker_answers() -> Option<bool>`, default `None`)
- Modify: `crates/narsor-controller-runtime/src/controller.rs` (`ensure_lease`: fill the field; early send when the pair changed)
- Modify: `crates/narsor-controller/src/local.rs` (the remote first heartbeat also carries `docker_answers`)
- Modify: `crates/narsor-controller/src/local/backend.rs` (implement it)
- Modify: test doubles in `crates/narsor-controller-runtime/src/testkit.rs` and in the stub backend in `controller.rs` tests
- Test: `crates/narsor-controller-runtime/src/controller.rs` tests

**Approach:** Remember the last sent (capability, answers) pair. When a
lease is held and the current pair differs, send a heartbeat in this loop
iteration even when the interval has not elapsed. Kubernetes keeps the
default (`None`).

**Patterns to follow:** `the_capability_is_reported_and_the_published_record_reaches_assembly`
and `rig.link.heartbeats`.

**Test scenarios:**
- A stub backend reports `answers=false` and then `true`. The fake link
  receives a heartbeat with each value, and the second one comes before
  the heartbeat interval has elapsed.
- A backend that does not implement the method sends heartbeats without
  the field (R11).

**Verification:** the runtime tests pass.

---

### U4. Server: store the state and hold every admission

**Goal:** Hold new tasks, resumes and starts while the lease holder reports
"does not answer". Release them on the next pass after it answers.

**Requirements:** R7, R8, R10; F1, F2; AE1, AE2, AE4, AE5

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-engine/src/controller_protocol/credentials.rs` (`ControllerRecord.docker_answers`; `record_heartbeat_reporting` stores it and reports a change of either value)
- Modify: `crates/narsor-engine/src/controller_protocol/service/enrollment/controllers.rs` (pass the field)
- Modify: `crates/narsor-engine/src/orchestration/model.rs` (`SchedulingPolicy.docker_down`)
- Modify: `crates/narsor-engine/src/controller_protocol/service/scheduling/limit_stop.rs` (`scheduling_policy` reads the lease holder's report)
- Modify: `crates/narsor-engine/src/orchestration/scheduler.rs` (`schedule_with` branch; `command_with_capacity_from` queues a slot-taking Start/Resume of a `Stopped` task while Docker is down)
- Modify: `crates/narsor-engine/src/controller_protocol/service/scheduling/auto_resume.rs` (skip due attempts while the lease holder reports "does not answer", next to the `controller_online` gate)
- Modify: `crates/narsor-engine/src/controller_protocol/service/task_image.rs` (fill `TaskImageStatus.docker_answers` from the target controller)
- Test: `crates/narsor-engine/src/controller_protocol/service/tests.rs` or the `task_image.rs` tests, and `tests/integration/task_image_publish.rs` (or a new `tests/integration/docker_not_answering.rs`)

**Approach:**
- The state source is the controller that holds the lease. This is the
  same rule as for `task_image_target`, limited to the lease holder,
  because only that controller starts tasks.
- `schedule_with`: when `online && policy.docker_down`, a task without a
  reservation gets `DockerNotAnswering` and takes no place in the
  capacity line. Reservations already granted still get `Admit`.
- Command routing: in `command_with_capacity_from`, inside the
  `takes_slot` gate, `policy.docker_down` sets `queue_resume`. Only a
  `Stopped` task without a slot is affected. Its reservation is not
  touched, because it holds none.
- Automatic resume: `auto_resume_pass` skips a due attempt while the
  controller is offline *or* the lease holder reports "does not answer".
  No receipt and no event are written, and the attempt stays due.
- `ControllerRecord.docker_answers` is serde default + skip, so an older
  persisted record loads.

**Patterns to follow:** the `TaskImageMissing` branch and the `queue_resume`
logic. `a_task_waits_for_the_first_publication_and_starts_with_it` and
`an_offline_controller_withholds_capacity_but_keeps_granted_reservations`.

**Test scenarios:**
- Covers AE1. A heartbeat reports `docker_answers=false`, and a new task
  is `Queued` with `docker_not_answering`. A heartbeat with `true` makes
  it `Provisioning` (it is admitted) without any other action.
- Covers AE2. An `Interrupted` task whose attempt is due, with Docker
  down: the automatic resume pass does not resume it. The task stays
  `Interrupted` and holds its slot, `consecutive_losses` does not change,
  and no `AutoResumed` event is written. After a heartbeat with "answers",
  the next pass resumes it.
- An owner Resume of a `Stopped` task, with Docker down, goes to `Queued`
  with the Docker reason and is admitted after "answers". An owner Resume
  of an `Interrupted` task under a full concurrency limit, with Docker
  answering, still goes straight to `Provisioning` (regression guard for
  the capacity rule).
- A task that held a reservation before the outage stays admitted.
- Covers AE4. A heartbeat with `Docker{X}` and `answers=false`: the task
  image status target is still `Docker{X}` and carries
  `docker_answers=Some(false)`.
- Covers AE5 / R10. A heartbeat without `docker_answers` holds nothing,
  and an older persisted `ControllerRecord` without the field loads.
- A heartbeat that changes only `docker_answers` triggers a reschedule:
  the held task is admitted on that heartbeat, not only on the 5 s pass.

**Verification:** the engine and integration tests pass. In a real or
simulated run, a held task starts without a user action.

---

### U5. Frontends: Build refusal and queue-reason labels

**Goal:** Show the Docker reason everywhere a person sees it.

**Requirements:** R8, R9; AE4

**Dependencies:** U1, U4

**Files:**
- Modify: `crates/narsor-api-client/src/task_image.rs` (`PublicationTarget::DockerNotAnswering`, `resolve`, `build` refusal)
- Modify: `crates/narsor-api-client/src/task_image/text.rs` (`target_text`)
- Modify: `crates/narsor-api-client/src/task_image/testing.rs` (fake status carries the flag)
- Modify: `crates/narsor-web/src/task_image.rs` (`TargetView::of`)
- Modify: `src/cli/commands/image.rs`, `src/tui/task_app/task_image.rs` (exhaustive matches, if any)
- Modify: `src/cli/task_text.rs`, `src/tui/task_app/tabs/info.rs`, `src/tui/task_app/detail.rs`, `src/tui/task_app/list.rs` (queue labels and the blocked set)
- Modify: `crates/narsor-web/ui/js/model.js`, `crates/narsor-web/ui/js/ui/tabs/info.js` (and `ui/task_image.js` if the target kind is shown)
- Test: `crates/narsor-api-client/src/task_image.rs` tests, `tests/integration/cli_task_text.rs`, `crates/narsor-web/ui-tests/*.mjs`

**Approach:** `resolve` checks the shared "does not answer" helper first.
The refusal text names Docker on the controller, not the connection. The
queue label is "waiting for Docker on the controller". It belongs to the
blocked set, like `controller_offline`.

**Test scenarios:**
- Covers AE4. The status reports `Docker{X}` with `answers=false`, and a
  local daemon with id X: Build is refused with the Docker reason, and no
  build or publish is attempted.
- The status reports `answers=true` (or `None`): the target resolution is
  unchanged (`Local`).
- The CLI task text shows the Docker queue label for
  `docker_not_answering`. The web model maps it to the text and to the
  blocked state.

**Verification:** the api-client tests, the CLI text tests and the node UI
tests pass.

---

### U6. Documentation

**Goal:** Describe the new wait and the refusal, and correct the old text.

**Requirements:** all (user-facing description)

**Dependencies:** U1–U5

**Files:**
- Modify: `docs/user/local-docker.md` (Docker that does not answer: the background check, the held new tasks and resumes, the automatic resume that waits while it shows as planned, and the starts that still wait or fail)
- Modify: `docs/user/tasks.md` (the queue reason list)
- Modify: `docs/user/task-image.md` (the Build refusal row)
- Modify: `docs/operations/updates.md` (update order: server, controllers, clients; a warning for clients older than the `Unrecognized` fallback)
- Modify: `docs/dev/components.md` (the heartbeat fields)
- Modify: `docs/sources/narsor-owner-api-wire-reference.md` (the queue reason wire value), if it lists the reasons

**Approach:** Follow `docs/dev/writing-docs.md`: one place per topic, and
tables rather than prose.

**Test expectation:** the `docs_links` test passes. There is no behavior
test.

**Verification:** no document still says that the id is read only at start
or that Build is refused with "not connected" while the controller is
connected.

---

## System-Wide Impact

- **Interaction graph:** local backend → controller runtime heartbeat →
  server credentials → scheduler and command routing → task summaries →
  CLI/TUI/web. Task image status → client flow → Build.
- **State lifecycle risks:** no new lifecycle route. `Stopped` → `Queued`
  already exists, and automatic resumes are skipped as when the
  controller is offline.
- **API surface parity:** the server and all three frontends read one
  flag through one helper.
- **Unchanged invariants:** the D58 attempt counting, the heartbeat
  interval, running tasks, the Kubernetes controller and the process mode.
- **Version skew:** an older server ignores `docker_answers` (R10). An
  older client that has no `Unrecognized` fallback cannot read
  `docker_not_answering`. The update order document covers this.

---

## Risks & Dependencies

| Risk | Mitigation |
|------|------------|
| A held automatic resume is not shown as a queue reason (R8 narrowed) | The summary shows the planned automatic resume. The user doc in U6 says that it waits for Docker on the controller. |
| An owner resume of an `Interrupted` task without a stored id fails once (R7 narrowed) | The same accepted "first task finds the outage" case. After that the automatic resume is held. |
| Flapping Docker makes the heartbeats and reschedules churn | Send early only when the state changed. A reschedule is cheap and runs every 5 s anyway. |
| The checker thread outlives the backend | Stop it when the backend is dropped (a closed channel). |
| A loss report arrives before the early heartbeat and uses one attempt | Accepted by the origin. At most once per outage. |

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-20-docker-not-ready-at-start-requirements.md](../brainstorms/2026-12-20-docker-not-ready-at-start-requirements.md)
- Related plans: `docs/plans/2026-12-19-003-feat-task-image-update-check-plan.md`, `docs/plans/2026-12-20-001-fix-transient-image-pull-failure-plan.md`
- Issue: #237
