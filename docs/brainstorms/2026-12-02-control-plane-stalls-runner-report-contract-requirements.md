---
title: Control plane stalls and the runner report contract - Plan
type: fix
date: 2026-12-02
topic: control-plane-stalls-runner-report-contract
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Control plane stalls and the runner report contract - Plan

## Goal Capsule

- **Objective:** Operators and every other task get prompt answers from the
  control plane while runners report, at any number of active runners. When
  the control plane is slow, runners do not add to its load. Both sides
  follow one written runner report contract.
- **Means:** Runner requests run on the blocking pool behind admission limits and a time limit (KTD1–KTD3). Owner and controller paths that can wait on a task lock also run on the blocking pool, without admission (KTD1). Store trouble answers runners with `503` and `Retry-After` (KTD4, KTD5). A heartbeat that changes nothing is absorbed without a write (KTD6). Runners back off with jitter and honor the retry delay (KTD9).
- **Product authority:** The repository owner. The owner set the scope, the
  heartbeat history rule, the new runner API answer and the snapshot size
  rule on the pull request (Q1–Q4 in Key Decisions).
- **Planning authority:** The agent took the KTDs and Assumptions below without the owner. Each one that carries an `A<n>` mark is a resolved `[A<n>]` thread on the pull request. Reopen a thread to change its decision.
- **Execution profile:** One implementation pull request with nine units, built in the order U1 to U9. U1 writes the tests that reproduce today's stalls before any fix lands.
- **Stop conditions:** Stop and ask the owner when a unit would change `/runner/v1` in a way that is not additive (R2). Stop and ask the owner when, in the near-limit test of U7, the owner task list takes more than 200 ms in a release build (A22). When a U1 test passes on today's code, do not stop: record in the pull request that this inferred cause was not reproduced, and still deliver the requirement.
- **Open blockers:** None. The owner answered Q4 and its two follow-ups: the runner adds no size check, the snapshot limit goes up to 8 MiB, and a task over the limit gets no recovery inside Narsor. The contract document states an out-of-band workaround instead (KTD10, A18, A19, A23).
- **Who finishes:** `ce-work` implements the units on a new branch and opens the implementation pull request. The owner reviews and merges it.

---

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
  (Narrowed by Q4: for a task whose snapshot is over the limit, the next
  report does not carry the latest state, see KTD10.)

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
  task-history event, causes no task-record write and does not wake the
  task's waiters. The control plane still sees that the runner is alive, and
  lost-runner detection works as before.

**Answers under trouble**

- R8. When the control plane cannot serve a runner request because its store
  fails or it is overloaded, it answers "unavailable, try later": `503` with
  a retry delay, not `401`. A store stall never makes runners renew their
  credentials.
- R9. A snapshot larger than the stated limit is refused with a clear
  reason, and the runner logs that reason. In normal use a runner keeps its
  snapshots under the limit, also on a long task.
  (Narrowed by Q4: the runner does no work to stay under the limit. The
  limit is 8 MiB, so that no normal task reaches it. A task whose snapshot
  goes over it stops reporting, see KTD10.)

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
  These stall the runner, not the control plane. The owner deferred them
  (Q1).
- The cost on the runner of building a snapshot from the whole event log
  (`snapshot.rs:95`). R9 does not need it (Q4).

**Outside this work**

- `flock` on network filesystems and cancelling the controller long-poll.
  Both are open items in `docs/follow-ups/2026-10-03-zdalne-backendy-pozostale-prace.md`.
- Owner API performance that does not depend on runner traffic.
- A new, versioned runner protocol (see A1).

**Deferred to Follow-Up Work (found in planning)**

- The controller credential gate has the same fault as the runner gates: it turns a store error into `401` (`crates/narsor-engine/src/controller_protocol/credentials.rs:811-818`), and the controller then fences itself (`crates/narsor-controller-runtime/src/controller.rs:294-297`). This is controller traffic, not runner traffic, so it stays out of this work.
- `LocalBackend::wait_gone` blocks an async worker for up to 2 s. It is the same kind of fault, but it is not on the runner report path.
- During a store stall the gates answer `503`, never `401` (R8). A credential that expires during a stall longer than its lifetime (15 min) gets `401` after the stall ends, because it expired, and the runner renews it as it does for any expiry. The contract document states this case.
- Store the lessons of this work in `docs/solutions/` after it lands: blocking work on async workers, time limits that cannot cancel blocking work, `Retry-After`, and jitter.

**Considered and not built**

- An in-memory high-water mark of snapshot sequences. A skipped heartbeat has the stored content, so a late snapshot can never be applied over newer content (KTD6). Build it only if a test shows a reordered snapshot that is applied.
- A server-wide `tower` concurrency or load-shed layer. It cannot see tasks, so one stuck task would use up the whole limit (KTD2).
- Metrics. The repository has no metrics stack (A4). The warning of R12 is the signal for operators.
- A runner-side size check before a snapshot is sent: no timeline left out, no oldest links dropped. The owner chose no limiting in the runner and judged the case rare and unlikely (Q4, KTD10). After the review showed that an oversized snapshot freezes its task, the owner raised the limit to 8 MiB instead.
- An owner recovery for a task whose snapshot is over the limit: no snapshot sent without its timeline, no Archive allowed for a task with a refused snapshot. The owner chose an out-of-band workaround that the contract document states (Q4, A23).
- Fewer writes of the session contact time (`touch_runner`, `credentials.rs:712-742`). R7 forbids only the task-record write, and a write at most every 30 s would mark a stopped runner stale up to 30 s earlier than today, against AE2. Build it only if a measurement shows the session write as a real cost (KTD7).

---

### Key Decisions

`A<n>` entries are decisions taken without the owner. Each is also an
`[A<n>]` thread on the pull request; reopen the thread to change it. `Q<n>`
entries are questions that the owner answered in a `[Q<n>]` thread on the
pull request.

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
- Q1. **Scope: control-plane stalls caused by runner traffic, plus the
  contract (R1–R12).** Runner-side stalls caused by a slow control plane are
  deferred, as Scope Boundaries states. (session-settled: user-approved — chosen over
  also fixing the runner-side stalls here, and over a contract-only change:
  one piece of work keeps one goal.)
- Q2. **A heartbeat that changes nothing leaves no task-history entry and no
  record write (R7).** `narsor-cli` prints `RunnerReported` entries
  (`src/cli/task_text.rs:1221`), so users see fewer history lines.
  (session-settled: user-approved — chosen over one entry per heartbeat as
  today, and over at most one entry per minute: liveness already comes from
  the session's last contact.)
- Q3. **The runner API gets a `503` answer with a retry delay (R8, R11).**
  (session-settled: user-approved — chosen over a plain `500` with no retry
  hint: the change is additive, and older runners back off on it, AE4.)
- Q4. **The runner does not limit the size of its snapshots, and the
  snapshot limit is 8 MiB (R9).** The runner sends each snapshot as today,
  with no check before the send. A snapshot over the limit gets the clear
  refusal of R9, and the runner logs the reason. This narrows R9: a task
  whose snapshot goes over the limit freezes in the control plane (KTD10),
  and for that task R3's "the next report carries the latest state" no
  longer holds. At 8 MiB this happens at about 50 000 events. (session-settled:
  user-directed — first answer chosen over a snapshot sent without its
  timeline and over dropping the oldest timeline links: the owner judged the
  case rare and unlikely and asked for no limiting. Follow-up answer chosen
  over a snapshot over the limit sent without its timeline, and over keeping
  2 MiB: the owner saw the freeze and the cost of 8 MiB of server memory for
  one request, and picked the larger limit. Second follow-up answer, on how
  such a task gets out: the contract document states an out-of-band
  workaround, chosen over a snapshot over the limit sent without its
  timeline, and over an Archive allowed for a task with a refused snapshot:
  the owner keeps the plan as it is, and the U7 test finds what the
  workaround really does, A23.)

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

**Resolve Before Planning**

- None.

**Answered in planning**

- Which handlers move off the async workers, and how (R4): KTD1, KTD2.
- The time limits (R5, A2): KTD3. The snapshot size limit (R9): KTD10, Q4.
- How a task whose snapshot is over 8 MiB gets out of the control plane (Q4 recovery): it does not, inside Narsor. The contract document states the out-of-band workaround that the U7 test proves (KTD10, A23).
- The retry delay of the `503` answer and how it is sent (R8, R11): KTD4.
- How the control plane keeps liveness without a record write (R7): KTD6, KTD7.
- The jitter formula (R10): KTD9.

**Open, not blocking**

- None.

---

## Planning Contract

### Product Contract preservation

The IDs of the Product Contract are unchanged. Its meaning is unchanged except where the owner's answer to Q4 narrows R9 (and, for an oversized task, R3); R3 and R9 carry a note. Planning made four additions. Outstanding Questions now points each deferred question to the KTD that answers it. Key Decisions adds Q4, which the owner answered on the pull request, together with its two follow-ups. Scope Boundaries now lists the follow-ups and the mechanisms not built that planning found, and the follow-up on the cost of building a snapshot no longer depends on R9. The plan is added to this file, and no second plan file is made under `docs/plans/` (A7).

### Key Technical Decisions

- KTD1. **Every handler that can wait on a task lock runs on the blocking pool (A9).** This covers the runner gates `require_runner` and `require_runner_renewal` (`crates/narsor-server/src/controller_protocol/http.rs:387-415`) and each check of the runner long-poll `get_poll` (`runner_poll.rs:175-288`). It also covers the runner material upload `runner_publish_material` (`crates/narsor-engine/src/controller_protocol/service/tasks/materials.rs:118`). The controller commands long-poll `wait_for_commands` (`controller_commands.rs:26-45, 95-101`) runs a reschedule and a scan of all tasks on each wake, so it moves too. The owner relay reads (`reads/events.rs:26-73`, `reads/reader.rs:50-75`), the ownership check of `get_stream` (`http.rs:728-783`) and the owner material upload (`http.rs:1165-1182`) also move. Rationale: runner traffic holds task locks, and any handler that waits for such a lock on an async worker takes that worker from owner requests (R4, AE1). Not taken: moving only the `/runner/v1` handlers. Each applied snapshot wakes every controller long-poll, and that wake would still scan on the async workers.
- KTD2. **Runner work goes through an admission limit: 128 operations in flight for the whole process, and 4 for each task (A10).** The credential gate runs under the global permit only. The per-task permit is taken after the gate succeeds and is keyed by the task of the authenticated identity, never by a task named in an unverified token. A request over a limit gets `503` with the code `overloaded` at once. It does not wait in a queue. Rationale: a time limit (KTD3) cannot cancel blocking work. Thus each retry against a stuck task would hold one more blocking thread until the lock frees. Without a limit, these threads fill the pool of 512 that owner handlers also use. The per-task limit keeps one stuck task from using the global limit (R6). Keying it by the verified task keeps a caller with forged tokens from locking out the runner of another task. Not taken: a `tower` concurrency layer, because it cannot see tasks. No limit at all is also not taken.
- KTD3. **Each blocking store step of a runner request has a time limit of 5 s, and so has each check of the long-poll (A11).** A request with one store step therefore answers within 5 s. When the limit elapses, the answer is `503` with the code `slow_store`, and the server logs a warning (R12). The long-poll waits between checks for at most `max_long_poll` (30 s, `crates/narsor-engine/src/controller_protocol/service.rs:150`), as today. Material body transfers (upload and blob download) are bounded by the existing material transfer timeout of 300 s (`crates/narsor-controller-client/src/client.rs:25`). Their store steps keep the 5 s limit, and the admission permit is held only during those steps. The blocking work is not cancelled. It commits or fails later, and it keeps its admission permit until it ends. The values live in `ProtocolConfig` (`service.rs:100-158`), so tests can shorten them. Rationale: 5 s is half of the runner timeout of 10 s (A2). Not taken: 2 s, because a lock wait plus an fsync on a slow volume can take longer under normal load, and nothing has been measured. Separate values for each route are also not taken: one value is simpler to state in the contract.
- KTD4. **The retry delay is a standard `Retry-After` header in whole seconds, 5 s by default (A12).** Every runner `503` carries it. The JSON body keeps its shape (`RequestErrorResponse`, `crates/narsor-protocol/src/api.rs:253-258`) and gets new codes: `store_unavailable`, `overloaded`, `slow_store`. The value lives in `ProtocolConfig`. Rationale: an HTTP header changes no body that a client decodes, and it is the standard way to send this hint. Not taken: an optional field in the body.
- KTD5. **The runner gates keep a store error apart from a refused credential (A17).** `RunnerAuthenticator` (`crates/narsor-engine/src/controller_protocol/credentials.rs:204-218`) returns a result. A store error becomes `503 store_unavailable` with `Retry-After`. Only a missing or mismatched credential stays `401`. Inside the runner handlers, a store error (the persistence and lock errors of `OrchestrationError`) maps to a store-error protocol error that runner routes answer as `503 store_unavailable` with `Retry-After`; owner and controller routes keep answering it as today's bare `500`, because the controller treats a `503` differently (`crates/narsor-controller-runtime/src/controller.rs:288-306`). The `503` body carries a fixed message with no path and no error text; the error goes only to the warning log. A file existence check that hides an I/O error (`Path::exists`, `credentials.rs:695-698`, `control_plane.rs:1211`) changes to a check that reports the error (`try_exists`). An error in the files of one task affects only that task's runner, which is the lesson of commit `7f71402`. Governs R8.
- KTD6. **The server absorbs a heartbeat that changes nothing, inside `record_runner_snapshot_with` (A13).** The check runs after the sanitizing step and next to the redelivery check (`crates/narsor-engine/src/orchestration/runner_state.rs:128-149`). The snapshot must come from the same launch and incarnation, with a higher sequence. Its content must equal the stored snapshot when `snapshot_sequence`, `observed_at` and the `since` time of attention items are ignored. Attention items are compared by kind and target, because the runner sets `since` of a problem item to the observation time (`crates/narsor-runner/src/runner/snapshot.rs:221-226`). The fields that the update derives must not change: `safe_point_generation`, the slot-release deadline, `usage_wait`, and gate following. Then the mutation returns `Unchanged`: no history event, no record write, no `notify`, and no slot-release check (R7). The stored sequence stays at the last applied snapshot. The reorder check stays correct, because a skipped heartbeat always has the stored content. Not taken: a runner that does not send such heartbeats. Older runners would still send them, and a runner cannot see the derived fields.
- KTD7. **The session contact write stays as it is: `touch_runner` writes `last_contact_at` on each contact (A14).** R7 forbids only the task-record write, the history event and the wake-up; the session file is not the task record. The write keeps liveness exact: freshness stays the 90 s window after the real last contact (`summary.rs:175-201`), so AE2 holds. After KTD6 a heartbeat costs one small session write instead of a record write, an event file, a wake-up of every long-poll, and a scan of all tasks by every controller. Not taken: a write at most every 30 s, because it marks a stopped runner stale up to 30 s early. A last-contact map in memory is also not taken: a restart loses it, and it adds state.
- KTD8. **Owner views use the time of the last contact where they show or use the age of the runner's report (A15).** They use the newer of `last_contact_at` and `observed_at`. This covers the runner line of the CLI and the TUI (`src/cli/task_text.rs:836-845`, `src/tui/task_app/tabs/info.rs:334-347`), the CLI timeline and conversation lines (`src/cli/task_text.rs:930, 1084, 1113`), the TUI progress axis, which takes the report time as "now" (`src/tui/task_app/tabs/progress.rs:917, 1016`), and the runner row of the web UI (`crates/narsor-web/ui/js/ui/tabs/info.js:96`). `RunnerView` already carries `last_contact_at` (`summary.rs:39-42, 68`). Rationale: after KTD6, `observed_at` of an idle live task stops at its last change, so its age would grow without limit. Not taken: no change to the views.
- KTD9. **Runner retries use equal jitter, and a `Retry-After` is a lower limit for the wait (A16).** The base is `b = min(retry_max, retry_min * 2^(n-1))`, as today (`crates/narsor-runner/src/runner/mod.rs:977-994`). The wait is `b/2 + random(0, b/2)`. With a `Retry-After` of `r`, the wait is the larger of `r` and the jittered value, plus `random(0, r/2)`. The added spread keeps runners that got the same answer at the same moment from coming back together. A later failure goes on with the next step of the normal series. This applies to `Link::failed` and to the material backoff (`crates/narsor-runner/src/runner/materials.rs:110-121`). `narsor-runner` gets `rand = "0.10"`, which the workspace already uses (`crates/narsor-controller-client/src/pop.rs:81`). Usage reports keep their rule of no retry (R3), so a `503` on a usage report only drops that report. Not taken: full jitter, because it has no lower limit. The larger of `r` and the jittered value alone is also not taken: for the first four failures the jittered value is below 5 s, so every runner would come back exactly 5 s later.
- KTD10. **The snapshot body limit is 8 MiB, stated and enforced on the snapshot route. The runner adds no size check (Q4, A18, A19).** A shared constant in `narsor-protocol` sets it. The snapshot handler reads the body itself with that limit (A20), as the controller gate does (`crates/narsor-server/src/controller_protocol/http.rs:350`), and a larger body gets a bare `413`, as on the execution-state route. The status `413` is the reason that R9 and AE5 ask for. The server also logs a warning that names the task and the request kind on each `413` of the snapshot route (A21). Rationale of A21: a frozen task looks live to the operator, because each refused send refreshes its last contact (KTD8), and the runner's log is on the runner host; the warning follows the pattern of R12. Not taken: the runner log alone. The client maps a `413` on the snapshot route to the request error `snapshot_too_large`, and the runner logs the reason on every path that sends a snapshot (R9, AE5). The execution-state limit is the pattern for the server and the client (`crates/narsor-protocol/src/controller/relay.rs:263-266`, `crates/narsor-controller-client/src/client.rs:600-623`). The runner sends each snapshot as today and handles the refusal as a failed request with backoff (`crates/narsor-runner/src/runner/mod.rs:1900-1919`). Consequence, at about 50 000 events (Assumptions): a task whose snapshot is over the limit freezes in the control plane, because its timeline only grows and the control plane reads the task's state only from the last applied snapshot. Its end is never seen (`at_workflow_terminal_state`, `crates/narsor-engine/src/controller_protocol/service/tasks/view.rs:164-177`), so it keeps its scheduler slot (`slot_release_class`, `crates/narsor-engine/src/orchestration/model.rs:530-537`); with the default of 1 concurrent task, every other task waits. An owner cannot answer a new input request, because it is not in the stored snapshot. A pause never completes: `finish_at_safe_point` (`mod.rs:2168-2199`) resends the refused snapshot without end and does not poll. The runner stays live, because each refused send still passes the credential gate. It sends the oversized body again each time its backoff ends, and logs the reason each time. No owner action is known to free the task. Stop is a pause first (`crates/narsor-engine/src/controller_protocol/service/operator/commands.rs:52-73`), and the pause never completes. Archive is refused unless the stored snapshot shows a terminal workflow state (`archive_reason`, `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs:712-720`), and a manual transition to such a state also arrives only in a refused snapshot. The earlier text of this plan and of the `[Q4]` thread said that stopping or archiving the task recovers it; that was wrong. The owner then chose an out-of-band workaround over an owner recovery (Q4). Planning read the workaround in the code (A23). An operator stops the runner's workload by hand, which ends the resend of the 8 MiB body. The task is then lost (`Interrupted`) and still holds its slot (`holds_capacity`, `crates/narsor-engine/src/orchestration/model.rs:715-727`; `docs/operations/remote-backends.md:757-763`). Auto-resume and Restart start it on the same storage, so its first full snapshot is over the limit again, and the new runner resends it as before. That runner is live, so the task is not lost by itself: the operator ends each relaunched runner by hand again, and each such loss counts toward the resume limit (5 attempts by default, `ResumePolicy`, `crates/narsor-engine/src/orchestration/resume.rs:136-150`). When the resume limit is used up, the task shows `Error`, still holds its slot, and still cannot be archived. Thus no step inside Narsor frees the slot. The operator gives the other tasks room by raising `server.max_concurrent_tasks` by one: in the task-limit dialog of the web UI until the server restarts (`crates/narsor-web/ui/js/ui/settings.js:188-202`), or in the daemon configuration. The contract document states the case, the workaround and its limits, but only what the U7 test proves (U9). Cost: one snapshot request holds up to 8 MiB of body plus its parsed form. The handler takes the per-task permit of KTD2 before it reads the body (A20), so each task has at most 4 snapshot bodies in memory, whether they are being read, parsed, or held by blocking work after the request gave up. Only a runner that passed the credential gate gets that far, because the gate is a middleware that runs before the handler. Rationale: the owner picked 8 MiB on the `[Q4]` thread, so that the freeze moves from about 13 000 to about 50 000 events. A snapshot that works today stays under the limit, and an older runner sees no new refusal; only the answer and its reason are new. Reading of the follow-up answer (A19): the limit is 8 × 1024 × 1024 bytes, like the other MiB limits of the protocol. Option 3 keeps the server, client and runner-log steps that every option of the follow-up needed; its "no runner code" means no size handling in the runner. Not taken: dropping the client mapping and the runner log. R9 asks the runner to log the reason, and without the log a frozen task leaves no trace on the runner side. Reading of the owner's first answer (A18): "no limiting" means no limiting in the runner, and the server keeps a limit. Not taken: reading it as "no body limit on the snapshot route". That reading would let one caller fill the memory of the control plane with a single request, and it would drop the refusal that R9 asks for.

### High-Level Technical Design

A runner request through the control plane after this work (KTD1–KTD5):

```mermaid
flowchart TB
  A[Runner request] --> B{Global permit free?}
  B -->|no| O[503 overloaded + Retry-After]
  B -->|yes| C[Gate on the blocking pool: verify credential]
  C -->|store error| S[503 store_unavailable + Retry-After]
  C -->|refused| U[401]
  C -->|ok| P{Permit of the verified task free?}
  P -->|no| O
  P -->|yes| D[Handler on the blocking pool, under the task lock]
  D --> E{Each store step done within 5 s?}
  E -->|no| T[Warn task + kind, 503 slow_store + Retry-After; the work goes on and keeps its permit]
  E -->|yes| F[Answer as today: 200, 404, 409, 413]
```

How a snapshot is classified inside the task lock (KTD6). Only "Changed" writes, adds a `RunnerReported` event and wakes waiters:

```mermaid
flowchart TB
  A[Sanitized snapshot] --> B{Same launch and incarnation?}
  B -->|no| R1[Refused as today]
  B -->|yes| C{Same sequence as stored?}
  C -->|yes, equal content| N1[Unchanged: redelivery]
  C -->|yes, other content| R2[409 stale_snapshot]
  C -->|no| D{Lower sequence or cursor going back?}
  D -->|yes| R2
  D -->|no| E{Equal content when sequence, observed_at and attention since are ignored, and derived fields unchanged?}
  E -->|yes| N2[Unchanged: heartbeat absorbed]
  E -->|no| W[Changed: record write, RunnerReported, notify]
```

How the runner waits after a failed request (KTD9):

```mermaid
flowchart TB
  A[Request failed] --> B{401?}
  B -->|yes| C[Drop client, ask for renewal]
  B -->|no| D["b = min(retry_max, retry_min * 2^(n-1))"]
  C --> D
  D --> E[jittered = b/2 + random 0..b/2]
  E --> F{Retry-After present?}
  F -->|yes| G[wait = larger of Retry-After and jittered, plus random 0..Retry-After/2]
  F -->|no| H[wait = jittered]
```

### Assumptions

These are agent bets that nobody has confirmed. Tests in the named units confirm or refute them.

- The load test uses 20 runners (A8). Success Criteria 1 asks for a count derived from the default backend limits: the default is 1 concurrent task (`DEFAULT_MAX_CONCURRENT_TASKS`, `crates/narsor-engine/src/controller_protocol/service.rs:204`), and one runner cannot show runner traffic competing with owner requests. The plan therefore records 20, the count of AE1, as the derived number. U1.
- No normal task reaches a snapshot of 8 MiB. A snapshot grows by about 160 bytes per event: a link of about 60 bytes per event, plus about 700 bytes per state visit for its position and attempt summary together, at about one visit per 7 events. The review measured this on one local execution (73 events, 10 positions, a timeline of 11.7 KB). The limit is then reached at about 50 000 events (13 000 at the earlier 2 MiB). U7 measures the snapshot of a long test task.
- The snapshot handler takes the per-task permit of KTD2, then reads the body with the limit of KTD10, then parses it in the timed blocking helper of U3 (A20). So the parse of a body of up to 8 MiB never holds an async worker (R4), and a task cannot hold more than 4 snapshot bodies (KTD2). The parse gives the same rejection answers as the `Json` extractor today (`Json::from_bytes` of axum 0.8 and the same content-type check), so the change stays additive (R2). Not taken: keeping the `Json` extractor. It reads and parses the body on the async worker before any permit is taken, so one runner credential could hold any number of 8 MiB bodies at once, and a near-limit parse holds a worker four times longer than at 2 MiB.
- A stored snapshot near 8 MiB is parsed by every read of all tasks, not only by reads of its own task. `list_tasks` loads each task record in full (`crates/narsor-engine/src/orchestration/store.rs:239-243`): the owner task list, the controller commands wake, the owner stream catch-up and the scheduler passes all pay it. Archive keeps the snapshot in the record, so the cost stays after the task ends. Records are written as pretty JSON (`crates/narsor-store/src/atomic.rs:64`), so such a record takes roughly 15 MiB on disk and is rewritten on each applied snapshot. Nothing else breaks: the store reads task records with no size cap (`read_json`, `atomic.rs:166`), and the web gateway streams answers to the browser (`crates/narsor-web/src/gateway.rs:296-309`). The near-limit test of U7 measures the cost on the shared paths in a release build, and the work stops for the owner when the owner task list takes more than 200 ms (A22). Rationale: the owner client gives up after 800 ms (R4, AE1), so 200 ms leaves room for the rest of the request; a test build is not optimized and would overstate the cost. Not taken: no measurement, because the owner accepted the cost of 8 MiB per request, not a cost on every scan.
- The out-of-band workaround of Q4 is: stop the runner's workload by hand, then raise `server.max_concurrent_tasks` by one (A23). Read from the code and the operator guide, not run. Stopping the workload ends the resend of the oversized body, but the lost task keeps its slot (`holds_capacity`, `model.rs:715-727`), and each auto-resume starts it on the same storage, so its snapshot is refused again and the operator stops the workload again, until the resume limit is used up. Only the raised limit gives the other tasks room. The frozen task keeps its slot, its record and its scan cost (A22) for good. The U7 test proves each step, and U9 states only what it proves. Rationale: this is what the owner's answer allows without new code, and the operator can do it today. Not taken: a stop of the work when the test confirms that nothing inside Narsor frees the slot. Option 3 of the `[Q4]` thread already said that the workaround was not verified and that the task cannot be archived, and the owner chose it over both recoveries that need code. Not taken: a manual edit of the task record in the store. It is not a documented operator step, and a wrong edit can break the record.
- A runner sends a near-limit snapshot within its request timeout of 10 s (`crates/narsor-controller-client/src/client.rs:22`). That needs a link of about 7 Mbit/s or faster between runner and control plane. On a slower link the task freezes before the limit, and the runner logs a timeout instead of `snapshot_too_large`.
- The conversation summaries in a snapshot do not change while a runner is idle (`snapshot.rs:123-126`). This was not traced. If they change, such heartbeats are still written. The AE2 test in U5 shows it.
- `lock_task` never takes the lock of another task, also when it first runs a backend migration (`crates/narsor-engine/src/orchestration/store.rs:507-514`). The R6 test in U1 shows it.
- A retried input or command acknowledgement after a late commit changes nothing. Materials state this (`materials.rs:159-175`). U3 tests it for inputs and commands.

### Sequencing

U1 comes first, so that the stalls are visible before they are fixed. U2 adds the `503` answer that U3 uses. U3 and U4 move work off the async workers. U5 and U6 deliver R7 and its effect on the views. U7 and U8 change the client and the runner. U9 writes the contract, using the numbers that the earlier units fixed.

---

## Implementation Units

### U1. Tests that reproduce the stalls

- **Goal:** Tests that show AE1 and the cross-task case of R6 on today's code, so that each later fix is proven against them.
- **Requirements:** R4, R6; AE1; Success Criteria 1.
- **Dependencies:** None.
- **Files:** `crates/narsor-server/src/controller_protocol/runner_http.rs` (new test module, declared `#[cfg(test)]` in the module list of `crates/narsor-server/src/controller_protocol/`). If the fixture of `crates/narsor-server/src/controller_protocol/observer_http.rs:268-500` is needed by both, extract it to a shared test-support module.
- **Approach:**
  1. Build the router with a real `ProtocolService` on a temporary directory, as the observer fixture does.
  2. Run on a multi-thread runtime with 2 worker threads (pattern: `tests/integration/backend_contract.rs:70`), so that starved async workers become visible.
  3. Hold the lock of one task from a test thread with `narsor_store::lock::FileLock::acquire` on `paths.orchestration_task_lock_file(id)` (`crates/narsor-store/src/paths.rs:552`).
  4. Send at least as many concurrent polls for the locked task as the runtime has workers, so that today's blocking long-poll can take every worker.
  5. Spawn the owner request onto the runtime with `tokio::spawn`, so that it runs on a worker and not on the test thread.
  6. Drive requests with `tower::ServiceExt::oneshot` on clones of the router. Do not use a TCP server (`docs/solutions/conventions/test-network-features-through-trait-seams-not-tcp-servers-2026-10-31.md`).
- **Execution note:** Write these tests first and run them on today's code. They should fail. When one passes, record in the pull request that this inferred cause was not reproduced, and keep the test.
- **Patterns to follow:** `crates/narsor-server/src/controller_protocol/observer_http.rs:805-890` (`tokio::time::timeout(PROMPT, …)`, `still_waiting()`).
- **Test scenarios:**
  - Covers AE1. Twenty tasks with one runner identity each. The lock of one task is held for 5 s. Each runner sends polls and snapshots in a loop. An owner request for the task list returns within 800 ms on the real clock.
  - Covers R6. The lock of task A is held. A snapshot for task B gets `200` within the time limit of KTD3.
- **Verification:** Both tests exist. Their result on today's code is recorded in the pull request.

### U2. Store trouble answers 503 with a retry delay

- **Goal:** A store error in a runner gate or a runner handler gives `503` with `Retry-After`, never `401` (R8).
- **Requirements:** R8; AE3 (server side); KTD4, KTD5.
- **Dependencies:** U1.
- **Files:** `crates/narsor-engine/src/controller_protocol/credentials.rs`, `crates/narsor-engine/src/controller_protocol/service/enrollment/authentication.rs`, `crates/narsor-engine/src/controller_protocol/error.rs`, `crates/narsor-engine/src/controller_protocol/service.rs`, `crates/narsor-engine/src/orchestration/control_plane.rs`, `crates/narsor-server/src/controller_protocol/http.rs`; tests in `crates/narsor-server/src/controller_protocol/runner_http.rs`.
- **Approach:**
  1. Change `RunnerAuthenticator::authenticate_runner` to return a result, and keep `None` for a refusal.
  2. Let the unavailable protocol error carry an optional retry delay. Set the delay for the runner codes of KTD4.
  3. In the `IntoResponse` match (`http.rs:86-123`), add the `Retry-After` header when the error has a delay.
  4. Change the file existence checks of KTD5 to checks that report I/O errors.
  5. Map the persistence and lock errors of `OrchestrationError` to the store-error protocol error of KTD5, and answer it as `503` on runner routes only.
- **Patterns to follow:** the tuple response form of `blob_response` (`http.rs:1162`); the `break_task_lock` helper (`tests/integration/orchestration.rs:2059`).
- **Test scenarios:**
  - Covers AE3. The lock file of a task is replaced by a directory. A runner snapshot gets `503 store_unavailable` with `Retry-After: 5`, not `401`.
  - The session file of a runner cannot be read. The gate answers `503`. A credential of an older incarnation still gets `401`.
  - The files of task A are broken. A snapshot of task B still gets `200`.
  - The `503` body of a store error holds no file path and no error text.
  - A controller request that meets the same store error still gets `500`.
- **Verification:** No path from a store error to `401` remains in the runner gates.

### U3. Runner requests leave the async workers, with admission and a time limit

- **Goal:** Runner requests never hold async workers, never pile up behind a stuck task, and answer within the stated limit (R4, R5, R6, R12).
- **Requirements:** R4, R5, R6, R12; AE1; KTD1, KTD2, KTD3.
- **Dependencies:** U2.
- **Files:** `crates/narsor-engine/src/controller_protocol/service/runner_channel/admission.rs` (new), `crates/narsor-engine/src/controller_protocol/service/runner_channel/mod.rs`, `runner_poll.rs`, `long_poll.rs`, `crates/narsor-engine/src/controller_protocol/service/tasks/materials.rs`, `crates/narsor-engine/src/controller_protocol/service.rs`, `crates/narsor-server/src/controller_protocol/http.rs`; tests in `crates/narsor-server/src/controller_protocol/runner_http.rs` and the engine service tests.
- **Approach:**
  1. `admission.rs` holds the permits of KTD2. Getting a permit never waits. The gate takes only the global permit; the per-task permit follows from the verified identity.
  2. A timed runner helper replaces `blocking()` (`http.rs:66-78`) on runner routes. It gets a permit, runs the work on the blocking pool with the permit moved into it, and waits up to the limit of KTD3. When the limit elapses, it logs `tracing::warn!(task = %task_id, kind, elapsed_ms, "runner protocol: request over its time limit")` and answers `slow_store`. On the snapshot route the per-task permit is taken before the body is read, and the parse runs in the blocking work (A20, U7).
  3. The gates run through the same helper.
  4. Each check of `runner_poll` runs on the blocking pool. The wait between checks stays async, as in `claim_observer_run_waiting` (`crates/narsor-engine/src/controller_protocol/service/observers/claim_wait.rs:49-76`).
  5. `runner_publish_material` does its store work on the blocking pool.
- **Patterns to follow:** time limit to `503` in `reads/events.rs:93-104`; log capture in `crates/narsor-controller/src/local/container/tests.rs:719-724`.
- **Test scenarios:**
  - The task lock is held and the limit is shortened to 200 ms. A snapshot gets `503 slow_store` with `Retry-After` in less than 1 s. The captured log has one warning with the task and the request kind.
  - Five snapshot requests for one stuck task: the fifth gets `503 overloaded` at once, before its body is read. A request for another task gets `200`.
  - Requests with invalid tokens that name task A never make the real runner of task A get `503 overloaded`.
  - A snapshot over its time limit commits when the lock is released. The runner's next report has the same content, so it is absorbed. This is the next report of R3, not a replay of the failed one.
  - An input acknowledgement and a command acknowledgement commit late, and are then sent again: the second one changes nothing.
  - The task lock is held during a long-poll. The poll answers within its wait plus the limit, and does not hang.
- **Verification:** No runner handler or gate calls the store on an async worker. The U1 tests pass.

### U4. Controller and owner paths leave the async workers

- **Goal:** Waking controllers and owner reads of a locked task do not take async workers from other owner requests (R4).
- **Requirements:** R4; AE1; KTD1.
- **Dependencies:** U3.
- **Files:** `crates/narsor-engine/src/controller_protocol/service/runner_channel/controller_commands.rs`, `crates/narsor-engine/src/controller_protocol/service/reads/events.rs`, `crates/narsor-engine/src/controller_protocol/service/reads/reader.rs`, `crates/narsor-server/src/controller_protocol/http.rs`; tests in `crates/narsor-server/src/controller_protocol/runner_http.rs`.
- **Approach:** Run the checks of `wait_for_commands`, the reader lease of the relay reads, the ownership check of `get_stream`, and the owner material upload on the blocking pool. Owner routes do not use the runner admission of KTD2.
- **Test scenarios:**
  - The lock of task A is held. 100 changes of other tasks wake two controller long-polls on a 2-worker runtime. An owner task list returns within 800 ms.
  - The lock of task A is held. An owner relay read of task A waits, and an owner read of task B returns within 800 ms.
- **Verification:** The listed owner and controller paths reach the store only on the blocking pool.

### U5. A heartbeat that changes nothing costs no write

- **Goal:** A no-change heartbeat adds no history event, writes no task record and wakes no waiter. Liveness and lost-runner detection work as before (R7).
- **Requirements:** R7; AE2; KTD6; Q2 (Key Decisions).
- **Dependencies:** U3.
- **Files:** `crates/narsor-engine/src/orchestration/runner_state.rs`, `crates/narsor-engine/src/controller_protocol/service/runner_channel/runner_poll.rs`; tests in `tests/integration/orchestration.rs` and `crates/narsor-engine/src/controller_protocol/service/tests.rs`.
- **Approach:**
  1. Add the check of KTD6 inside the mutate closure, after the derived fields are computed and before the history event is built.
  2. Today `schedule_usage_wait` runs again only after an applied snapshot (`runner_poll.rs:133-161`). After this change, it must also run when an absorbed snapshot reports a usage wait that the record does not have yet.
  3. `touch_runner` keeps its write on each contact (KTD7).
- **Patterns to follow:** `a_redelivered_snapshot_changes_no_episode` (`tests/integration/orchestration.rs:5912`) and the helper `runner_reports` (`orchestration.rs:4593`).
- **Test scenarios:**
  - Covers AE2. With a `ManualClock`, a runner sends one heartbeat every 25 s for ten minutes, each with a new sequence and observation time and the same content; a runner that reports a problem does the same with attention `since` equal to the observation time. The history gets no new `RunnerReported` entry, the record revision does not change, a long-poll waiter of the task stays waiting, and the task summary shows a live runner.
  - A snapshot with a new execution status, and one with equal content but a new `safe_point_generation` after a pause request, are each applied: one `RunnerReported` entry each, and the revision grows.
  - After absorbed heartbeats, a snapshot with a lower sequence than the stored one, or with an event cursor that goes back, is still refused with `409`.
  - Covers AE2 (loss). With the heartbeats stopped, the runner shows as stale 90 s after its last contact, as today, and the existing tests of lost-runner detection and slot release pass without change.
- **Verification:** An idle task no longer grows its history or writes its record (Success Criteria 2).

### U6. Owner views show the last contact

- **Goal:** The CLI and the TUI show how long ago the runner made contact, so that an idle live task does not look old (KTD8).
- **Requirements:** R7 (visible effect); KTD8.
- **Dependencies:** U5.
- **Files:** `src/cli/task_text.rs`, `src/tui/task_app/tabs/info.rs`, `src/tui/task_app/tabs/progress.rs`, `crates/narsor-web/ui/js/ui/tabs/info.js`; tests next to each in their existing test modules.
- **Approach:** Use the newer of `last_contact_at` and `observed_at` in each place KTD8 lists; label the runner line as the last contact. `src/cli/task_text.rs:281` already prefers `last_contact_at` for the stale line. The timeline and conversation answers do not carry `last_contact_at`; take it from the task summary that the view already loads. Only if a view has no summary, add `last_contact_at` to that answer as an optional field (R2).
- **Test scenarios:**
  - The last snapshot is 10 min old and the last contact is 5 s old: the CLI and the TUI show 5 s.
  - A view without a session time falls back to the snapshot time.
  - On the TUI progress tab, the elapsed time of a step that waits at a gate keeps growing while the runner only sends heartbeats.
- **Verification:** No owner view shows the age of `observed_at` alone.

### U7. Snapshot size limit

- **Goal:** The control plane takes snapshots up to 8 MiB and refuses a larger one with a clear reason, and the runner logs that reason (R9). The runner adds no size check (Q4).
- **Requirements:** R9; AE5; KTD10; Q4; A20, A21, A22, A23.
- **Dependencies:** U2, U3.
- **Files:** a new constant next to `MAX_EXECUTION_STATE_BODY` in `crates/narsor-protocol/src/controller/relay.rs` (or next to the snapshot request type in `crates/narsor-protocol/src/controller/`), `crates/narsor-server/src/controller_protocol/http.rs`, `crates/narsor-controller-client/src/client.rs`, `crates/narsor-runner/src/runner/mod.rs`; tests in `http.rs` (body-limit tests at `http.rs:1309-1370`), `crates/narsor-controller-client/src/client.rs` and `crates/narsor-runner/src/runner/session_tests.rs`.
- **Approach:** On the server, the snapshot handler takes the per-task permit, reads the body with the limit, and parses it in the timed blocking helper of U3 (A20). On a body over the limit it logs `tracing::warn!` with the task and the request kind, and answers `413` (A21). In the client, follow the execution-state limit (KTD10). In the runner, `send_snapshot` (`mod.rs:851-859`), which every snapshot send uses (`report()`, `finish_at_safe_point` and `send_until`), logs a warning with the reason when the error is `snapshot_too_large`. The caller then fails the request as it does today. Add no check before the send.
- **Test scenarios:**
  - Covers AE5. A snapshot body of 8 MiB plus one byte gets `413`. The task record keeps the last good snapshot.
  - The `413` leaves one server warning that names the task and the request kind (A21).
  - Malformed JSON and a missing content type on the snapshot route get the same answers as before this work (A20, R2).
  - A valid snapshot of just under 8 MiB, mostly timeline, gets `200`. With that record in the store, time the owner task list and one controller commands wake in a release build (`cargo test --release`), and record both times in the pull request (A22).
  - A task whose snapshots are all refused (KTD10, A23). Check that Stop and Archive do not free its slot. Then end its runner by hand, as the workaround says: check that the task becomes lost and still holds its slot, and that a resume of it is refused again at its first snapshot. Repeat the stop for each auto-resume until the task shows `Error`, and check that it still holds its slot and that Archive is still refused. Then raise the concurrent task limit by one: check that a queued task starts. Record each result in the pull request; U9 states only what this test proves.
  - The client maps that `413` to the request error `snapshot_too_large`. The runner logs the reason, backs off, and does not ask for a renewal. This holds for a send from `report()` and from `finish_at_safe_point`.
  - The snapshot of a test task with 5 000 events, which visits states at a realistic rate (about one position per 7 events), is below the limit. Record its size and its bytes per event in the pull request.
- **Verification:** The snapshot route has its own body limit, and a refused snapshot leaves a log line that names the reason on the runner and on the server.

### U8. Runner jitter and the retry delay

- **Goal:** Runners spread their retries and wait at least the delay that a `503` asks for (R10, R11).
- **Requirements:** R10, R11; AE3 (runner side), AE4; KTD9.
- **Dependencies:** U2.
- **Files:** `crates/narsor-shared/src/api_error.rs`, `crates/narsor-controller-client/src/client.rs`, `crates/narsor-controller-runtime/src/controller.rs`, `crates/narsor-runner/src/runner/reader.rs`, `src/tui/task_app/detail.rs`, `crates/narsor-runner/src/runner/mod.rs`, `crates/narsor-runner/src/runner/materials.rs`, `crates/narsor-runner/Cargo.toml`, `Cargo.lock`; tests in `crates/narsor-runner/src/runner/session_tests.rs` and `crates/narsor-shared/src/api_error.rs`.
- **Approach:**
  1. `handle_json_response` (`api_error.rs:42-85`) reads `Retry-After` before it decodes the body, and `ClientError::Degraded` gets an optional retry delay. Update the matches that list all fields: `controller.rs:303`, `reader.rs:751`, `detail.rs:651`.
  2. `Link::failed` and the material backoff compute the wait as KTD9 states.
- **Test scenarios:**
  - Covers AE3. For one early attempt with `Retry-After: 5`, 1 000 waits all lie between 5 s and 7.5 s, and they are not all equal. No renewal is asked for.
  - Covers AE4. The new `503` with `store_unavailable` and the header decodes as `Degraded` through the same decode path that a previous-release runner uses, which leads to a failed request with backoff and no renewal (`crates/narsor-runner/src/runner/mod.rs:977-994`).
  - A JSON `503` without the header, as an older server sends it, gives the normal jittered backoff.
  - For one attempt number without a header, 1 000 waits all lie between `b/2` and `b`, and they are not all equal.
  - A `401` still drops the client and asks for a renewal. `a_refused_credential_is_renewed_and_failures_back_off` (`session_tests.rs:742-786`) checks bounds instead of exact delays.
- **Verification:** No runner retry path uses the plain exponential series without jitter.

### U9. The contract document and the update note

- **Goal:** One document states the runner report contract, and the update page states the update order (R1, R2, R3).
- **Requirements:** R1, R2, R3; Success Criteria 3; A1, A6.
- **Dependencies:** U2, U3, U5, U7, U8.
- **Files:** `docs/dev/runner-report-contract.md` (new), `docs/dev/components.md`, `docs/operations/updates.md`.
- **Approach:**
  1. The contract has one table row for each runner request: snapshot, usage, long-poll, renew, input and command acknowledgements, relay uploads, materials. Each row gives the pacing, the largest size, the possible answers, and what each answer means for the runner.
  2. Sections state the time limits (KTD3), the admission limits (KTD2), `Retry-After` (KTD4), the no-change heartbeat (R7), the snapshot size limit, what happens to a task whose snapshot goes over it, and the out-of-band workaround with its limits as the U7 test proved them (KTD10, A23), the rules that stay (R3), what each side does when the other is slow or away, and the additive-only rule (A1).
  3. Link the contract from the `/runner/v1` row of `docs/dev/components.md:153`.
  4. Add a section "Update to the runner report contract" to `docs/operations/updates.md`, in the shape of the usage-limit section: what changes, the update order (server first, then runners), and rollback. The rollback part states that a server of the earlier release refuses snapshots over 2 MiB again, so a task whose snapshot grew past 2 MiB freezes (KTD10) until the server is updated again.
- **Test expectation:** The docs link test `docs_links::relative_links_and_anchors_resolve` (`tests/integration/docs_links.rs`) covers the new links.
- **Verification:** A reader can answer "what may a runner send, and what does the control plane promise back?" from the contract alone.

---

## Verification Contract

| Gate | Command | When |
|---|---|---|
| Build | `cargo build --workspace --bins` | Before each unit is reported done |
| Workspace tests | `cargo test --workspace --locked` | Before the pull request is reported done; this is what CI runs |
| Server route tests | `cargo test -p narsor-server controller_protocol` | U1–U4, U7 |
| Engine tests | `cargo test -p narsor-engine controller_protocol` | U2, U3, U5 |
| Orchestration tests | `cargo test --test integration orchestration` | U5 |
| Runner and client tests | `cargo test -p narsor-runner` and `cargo test -p narsor-shared -p narsor-controller-client` | U7, U8 |
| Docs links | `cargo test --test integration docs_links` | U9 |

Inside a Narsor task, unset `ORCHESTRATOR_ACTION_ID` before running the workspace tests. Otherwise `conductor_invoke::claude_runs_read_only_in_the_workspace_without_an_action_attempt` fails for a reason outside this work. The `#[ignore]`d tests are not needed for this work.

---

## Definition of Done

- Each of R1–R12 is delivered and proven by the tests named in its units. AE1–AE5 each have a passing test.
- The pull request states, for each U1 test, whether it failed on the code before this work.
- The contract document exists, `docs/dev/components.md` links it, and `docs/operations/updates.md` has the update order.
- `/runner/v1` changed only in additive ways (R2). An older runner decodes every new answer (AE4).
- `cargo test --workspace --locked` passes.
- The diff holds no code from abandoned attempts, no unused helpers, and no debugging output.
