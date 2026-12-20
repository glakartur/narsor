---
title: "fix: Retry a failed task image pull for 15 minutes and let the failure expire"
type: fix
status: completed
date: 2026-12-20
origin: docs/brainstorms/2026-12-20-transient-image-pull-failure-requirements.md
issue: 236
---

# fix: Retry a failed task image pull for 15 minutes and let the failure expire

## Summary

In the docker work mode, `TaskImages` (`crates/narsor-controller/src/local/container/image.rs`)
keeps every pull error other than an unreachable daemon as a failure that
never expires. This plan changes the pull state machine:

- A failed registry pull runs again with a growing delay for about 15
  minutes from the first failure. Then the waiting tasks end with the last
  error.
- A new launch (start, resume, new task) clears a remembered failure and
  starts a new pull with a new window.

(see origin: docs/brainstorms/2026-12-20-transient-image-pull-failure-requirements.md)

---

## Problem Frame

Issue #236. Today a registry 5xx, a rate limit or an auth error becomes
`Pull::Failed(message)`. `prepare()` returns that failure to every later
caller until the controller restarts. The resume policy (D58) then uses up
its 5 attempts in about 42 minutes on the remembered failure. A short
registry outage blocks an image for every task on the computer.

---

## Requirements

Carried from the origin document:

- R1. A registry pull that fails with any error other than an unreachable
  daemon runs again with a growing delay.
- R2. While retries run, the task stays `Starting` and uses no resume
  attempt.
- R3. The retry window is about 15 minutes from the first failed pull. When
  the last attempt fails, the task ends with a problem that names the image
  and the last error.
- R4. Every failed attempt is a controller log warning with the image
  reference and the error.
- R5. A pull failure expires at the latest at the next start or resume of a
  task that needs the image. The controller then starts a new pull with a
  new window.
- R6. A new task that pins the same image after the failure starts a new
  pull.
- R7. An image that appears in the daemon by other means is used at the
  next check, during retries or after a failure.
- R8. An unreachable daemon: retry after 60 s, without a limit (unchanged).
- R9. A local image id that is not in the daemon fails at once (unchanged).
- R10. Garbage collection does nothing while a pull runs (unchanged).

---

## Scope Boundaries

- No classification of pull errors (see origin).
- No change to the unreachable-daemon retry or to the deadline of one
  `docker pull` call.
- No new task state, event or UI message during retries; the log only.
- No change to the resume policy (D58).
- The Kubernetes controller is out of scope.
- No persistence of the pull state across a controller restart: a restart
  starts a new window (accepted in the origin document).

### Deferred to Follow-Up Work

- None.

---

## Context & Research

### Relevant Code and Patterns

- `crates/narsor-controller/src/local/container/image.rs`: `TaskImages`,
  `Inner.pulls: Mutex<HashMap<String, Pull>>`, `Pull::{Running, Retrying,
  Failed}`, `prepare()`, the pull thread, `RETRY_DELAY` (60 s),
  `collect_garbage()` (skips only while a pull is `Running`).
- `crates/narsor-controller/src/local/container/mod.rs`: two callers of
  `prepare()`:
  - `create()`: called for every launch (start, resume, new task).
    `Failed` → `BackendError::rejected`.
  - `look()`: called on every observation of a workload that waits for its
    image. `Failed` → `ended(...)`, which records `exited` and the problem.
- `crates/narsor-controller-runtime/src/controller.rs` `confirm_loss`: an
  `Exited` workload with present storage is reported as
  `Observation::LossConfirmed`, so the control plane marks the task
  `Interrupted` and the resume policy acts on it. This confirms the origin
  document's assumption by code reading. The existing loss tests
  (`tests/integration/backend_contract_support/mod.rs`,
  `tests/integration/orchestration.rs`) cover that path for exited
  workloads in general.
- `crates/narsor-docker/src/docker_fake.rs`: `FakeDocker` has
  `fail_builds`, `fail_pushes`, `set_unreachable`, `on_call`, but no pull
  failure switch.
- `crates/narsor-controller/src/local/container/tests.rs`:
  `a_registry_image_is_pulled_in_the_background_while_the_task_waits` is
  the pattern for pull tests (fixture, `observe`, `settled`, `eventually`).
  The fixture builds `TaskImages::new(...)` in `Fixture::backend`.

### Institutional Learnings

- `docs/solutions/architecture-patterns/auto-resume-policy-for-lost-workloads-2026-10-11.md`:
  resume delays `[0, 30s, 2m, 10m, 30m]`; an owner's resume clears the
  counts; a loss is confirmed only for an absent or `Exited` workload.
- `docs/solutions/conventions/test-network-features-through-trait-seams-not-tcp-servers-2026-10-31.md`:
  test through the `DockerTransport` fake, not a real registry.

### External Research

Not needed: the change is local to one state machine with clear patterns.

---

## Key Technical Decisions

- **Retry schedule:** first delay 15 s, doubled after each failure, capped at
  2 min (15 s, 30 s, 60 s, 120 s, 120 s, …): about 10 attempts in the
  window. Rationale: a short outage recovers fast; the cap keeps a
  rate-limited registry from being hammered.
- **The window counts from the first failed pull** (the end of the first
  attempt), as the origin document says. One `docker pull` can take up to
  its own deadline, so counting from the start would shorten the window
  without reason.
- **One retry state for both kinds of error.** `Pull::Retrying` gets the
  data of the window: `retry_at`, plus for a registry error the time of the
  first failure, the current delay and the last error. An unreachable
  daemon keeps the fixed 60 s delay and no window (R8). An unreachable
  daemon during a registry window keeps the window open (the window is
  not reset and not ended by it).
- **Expiry on a new launch, not by time.** `create()` is the single entry
  for start, resume and new tasks. It asks with "this is a new launch",
  which removes a `Failed` entry before the normal flow, so a new pull with
  a new window starts (R5, R6). `look()` (a workload that already waits)
  still gets `Failed`, so a task that waited through the window ends with
  the error at its next observation, unless a new launch cleared the
  failure first (R3). A time-based expiry was rejected: the resume
  policy's first attempt comes 0 s after the loss and would hit the
  remembered failure.
- **A launch during a running window joins it.** A new launch while a
  registry window is still open does not restart the window. Otherwise a
  stream of new tasks could keep the window open forever. A new launch
  clears a `Failed` entry, and also a registry `Retrying` entry whose
  window already ended (nobody observed it after its last delay, for
  example because the waiting tasks were removed). Both start a new pull
  with a new window.
- **Accepted: a late joiner can end early.** A task that joins an open
  window near its end can get `Failed` after less than 15 minutes, and
  then uses one resume attempt. Its resume is a new launch, which gets a
  new full window. R2 holds for the window the task started; this edge is
  accepted to keep one window per image.
- **A new launch can rescue a waiting task.** If a new launch clears a
  `Failed` entry before the next `look()` of a waiting task, that task
  joins the new pull and its window instead of ending. This is safe (the
  task waits longer, still bounded by a window).
- **Timing is injectable for tests.** The schedule (first delay, cap,
  window, daemon delay) becomes a small value that `TaskImages` holds, with
  production defaults and a test constructor. Tests use real time with
  millisecond durations, like the existing pull test, instead of a clock
  abstraction.
- **Garbage collection:** unchanged; it skips only while a pull is
  `Running` (R10). A waiting retry is not a running pull.

---

## High-Level Technical Design

*This illustrates the intended approach and is directional guidance for
review, not implementation specification.*

```mermaid
stateDiagram-v2
    [*] --> Running: prepare, image absent
    Running --> [*]: pull ok (entry removed)
    Running --> RetryDaemon: daemon unreachable (retry in 60 s)
    Running --> RetryRegistry: other error, window open (retry after delay)
    Running --> Failed: other error, window over
    RetryDaemon --> Running: retry_at passed
    RetryRegistry --> Running: retry_at passed (delay doubles, cap 2 min)
    Failed --> Running: new launch (create) clears the entry
    Failed --> Failed: look() reports the failure
    RetryRegistry --> [*]: image found in the daemon (R7)
    Failed --> [*]: image found in the daemon (R7)
```

---

## Implementation Units

### U1. Pull failure switch in the Docker fake

**Goal:** Let tests make pulls fail with a registry error and recover.

**Requirements:** test support for R1–R6.

**Dependencies:** none.

**Files:**
- Modify: `crates/narsor-docker/src/docker_fake.rs`

**Approach:**
- Add `fail_pulls(Option<&str>)` next to `fail_pushes`: while set,
  `pull_image` records the call and returns `DockerError::Failed` with
  command `docker pull` and the message; `None` lets pulls succeed again.

**Patterns to follow:** `fail_pushes` / `push_failure`.

**Test scenarios:**
- Test expectation: none -- a test seam; U2 and U3 use it.

**Verification:** the fake compiles and existing tests pass.

---

### U2. Retry window and launch-time expiry in `TaskImages`

**Goal:** Replace the permanent `Failed` with a bounded retry window and
clear a failure on a new launch.

**Requirements:** R1, R2, R3, R4, R5, R6, R7, R8, R9, R10.

**Dependencies:** U1.

**Files:**
- Modify: `crates/narsor-controller/src/local/container/image.rs`
- Modify: `crates/narsor-controller/src/local/container/mod.rs` (`create()`
  asks as a new launch)
- Modify: `crates/narsor-controller/src/local.rs` (production schedule, if
  the constructor changes)
- Modify: `crates/narsor-controller/src/local/container/tests.rs` fixture
  (`Fixture::backend` sets the short schedule; tests do not call
  `use_backend` in the middle of a window, because it rebuilds the pull
  map)
- Test: `crates/narsor-controller/src/local/container/tests.rs`

**Approach:**
- Add a pull schedule value (daemon retry delay, first registry delay,
  delay cap, window) with defaults 60 s / 15 s / 2 min / 15 min, and a
  way for the test fixture to set short durations.
- Extend `Pull::Retrying` with the registry window data (first failure
  time, next delay, last error); a daemon retry has no window. `Pull::Running`
  also carries the window data of the attempt it runs, taken from the
  previous entry under the same lock as the insert, so a retry keeps the
  window (`collect_garbage` then matches `Running { .. }`).
- In the pull thread, on a non-daemon error:
  - log a warning with the reference and error (R4);
  - when the window has time left after the delay, store `Retrying` with
    `retry_at = now + delay` and the doubled delay (capped);
  - else store `Failed` with the message format used today.
- On a daemon error, keep the window data of an open registry window if
  any, and retry after the daemon delay.
- `prepare` takes whether the call is a new launch (an enum or a second
  method; name chosen at implementation). For a new launch, a `Failed`
  entry, or a registry `Retrying` entry whose window ended, is removed
  before the flow. `look()` passes "waiting".
- R7 during retries is a change: today a `Retrying` entry returns `Pending`
  before `inspect_image`. Check the daemon for a waiting registry retry
  before the `retry_at` early return, so an image that came in by other
  means is used at once. (A daemon retry keeps the early return: the
  daemon does not answer.)
- When a retry is due, the new pull keeps the window data, so the window
  is not reset by a retry.
- Unchanged: an image found by `inspect_image` for a `Failed` entry
  removes the entry and is ready (R7); a local image id that is not there fails at once (R9);
  `collect_garbage` skips only while `Running` (R10).
- Update the module and type docs to describe the window and the expiry.

**Execution note:** Write the transient-recovery test first; it fails today
because the first error ends the task.

**Patterns to follow:** the existing `Retrying` handling and pull thread in
`image.rs`; `a_registry_image_is_pulled_in_the_background_while_the_task_waits`.

**Test scenarios:**
- Covers AE1. Happy path: pulls fail with a registry error for a few retry
  delays, then succeed. The workload stays `Starting` on every observation,
  is never `Exited`, and ends `Running` on the pulled image; more than one
  pull call was made.
- Covers AE2. Error path: pulls fail for longer than the (short) window.
  The workload reaches `Exited` with a problem that names the reference and
  the registry error, and not before the window ran out.
- Covers AE3/AE4. Expiry: after the AE2 failure, pulls succeed again. A new
  launch (provision of a new task with the same image) does not get
  `Rejected`; it waits in `Starting`, a new pull runs, and it ends
  `Running`.
- Covers AE5. Edge: provision first, open a registry window with
  `fail_pulls`, then use an `on_call` hook that makes only `PullImage`
  calls see an unreachable daemon (the global `set_unreachable` would stop
  `inspect_image` before any pull, and would fail the provision
  preflight). The workload stays `Starting` past the registry window; when
  the daemon and the registry recover, it ends `Running`.
- Edge (stale window): a registry window ends with no observation (no
  `observe` calls after the failures); a new launch then gets a new full
  window and does not end after one attempt.
- Integration (origin assumption): a workload ended by a pull failure is
  observed by the backend as `Exited` with its storage present, the two
  conditions `confirm_loss` needs to report `LossConfirmed`. Assert this in
  the AE2 test after the end.
- Edge (R7): during a registry window, an image added to the fake by other
  means is used at the next observation without waiting for `retry_at`.

**Verification:** the new tests pass; the existing image and container
tests pass unchanged.

---

### U3. Operator documentation of the pull behavior

**Goal:** Say how a failed registry pull behaves in the docs that describe
the docker work mode.

**Requirements:** R1, R3, R5 (operator-visible behavior).

**Dependencies:** U2.

**Files:**
- Modify: the page under `docs/operations/` or `docs/install/` that
  describes task image pulls in the docker work mode (found with a search
  for "pull" at implementation; if no page describes the pull, only the
  module doc in U2 changes).

**Approach:** Follow `docs/dev/writing-docs.md`: update the one place that
describes the pull. State the 15-minute retry window, the log warning, and
that a new start or resume pulls again.

**Test scenarios:**
- Test expectation: none -- documentation; the `docs_links` test must pass.

**Verification:** `cargo test --workspace` passes, including `docs_links`.

---

## System-Wide Impact

- **Interaction graph:** `look()` → `prepare()` → `ended()` →
  `confirm_loss` → `LossConfirmed` → `Interrupted` → resume policy →
  `create()` → `prepare()` (new launch) → new pull. The change keeps this
  chain and moves the first `ended()` about 15 minutes later.
- **Error propagation:** `create()` no longer rejects a launch for a
  remembered registry failure; it still rejects a missing local image id.
- **State lifecycle risks:** the pull map stays in memory; a restart starts
  a new window (accepted).
- **Unchanged invariants:** daemon retry, local image id failure, garbage
  collection rule, resume policy, Kubernetes controller.

---

## Risks & Dependencies

| Risk | Mitigation |
|------|------------|
| Timing-based tests are flaky | Short but not tiny durations (tens of ms) and the existing `eventually` helper with generous limits |
| A permanent error reaches `AutoResumeExhausted` only after about 2 h | Accepted in the origin document; the first `Interrupted` with the error comes after about 15 min |
| Retries hammer a rate-limited registry | Delay doubles up to a 2 min cap: about 10 attempts in 15 min per image |

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-20-transient-image-pull-failure-requirements.md](../brainstorms/2026-12-20-transient-image-pull-failure-requirements.md)
- Related code: `crates/narsor-controller/src/local/container/image.rs`,
  `crates/narsor-controller/src/local/container/mod.rs`
- Related plan: `docs/plans/2026-12-19-003-feat-task-image-update-check-plan.md`
- Issue: #236
