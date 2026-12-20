---
date: 2026-12-20
topic: transient-image-pull-failure
issue: 236
---

# Transient registry pull errors must not block a task image

## Summary

When the local controller cannot pull a published task image from a
registry, the task waits while the controller retries the pull with a
growing delay for about 15 minutes. Only then does the task end with the
error. The failure expires, so the next start or resume of a task with that
image pulls again.

---

## Problem Frame

Issue #236 (P1, found by the code review of the task image update check).

In the docker work mode, the local controller pulls a registry task image
(`repository@sha256:…`) in a background job. Today only an unreachable
Docker daemon (or a pull that hits its deadline) schedules a retry. Every
other pull error — registry 5xx, rate limit, connection reset, DNS failure,
but also auth errors and an unknown manifest — is kept in the controller's
memory as a failure that never expires. The entry is removed only when the
image becomes ready, which a failed pull cannot cause.

Consequences:

- The task that waits for the image ends at once with the error.
- The control plane marks it `Interrupted`, and the resume policy (D58)
  resumes it up to 5 times (0 s, 30 s, 2 min, 10 min, 30 min). Each resume
  gets the same remembered failure at once, so the attempts are used up in
  about 42 minutes.
- A manual `narsor-cli task resume` / `task start`, and every new task that
  pins the same image, fails the same way.
- Only a controller restart clears the state.

Registry outages are the most common pull failure, so one short outage
blocks an image for every task on that computer until someone restarts the
controller.

---

## Requirements

**Retrying a failed pull**
- R1. When a registry pull fails with any error other than an unreachable
  daemon, the controller retries it with a growing delay between attempts.
- R2. While retries run, the task stays in `Starting`; it does not end and
  does not use up a resume attempt.
- R3. The retry window is about 15 minutes from the first failed pull. When
  the last attempt in the window fails, the task ends with a problem that
  names the image and the last error (as today).
- R4. Every failed attempt is written to the controller log as a warning
  with the image reference and the error.

**Expiry of a failure**
- R5. A pull failure is not remembered forever. At the latest at the next
  start or resume of a task that needs the image (automatic resume by the
  policy or an owner's `resume`/`start`), the controller starts a new pull
  with a new 15-minute window.
- R6. A new task that pins the same image after the failure also starts a
  new pull rather than failing at once.
- R7. When the image appears in the daemon by other means (for example a
  manual `docker pull`), the next check uses it at once, during retries or
  after a failure (as today).

**Unchanged behavior**
- R8. An unreachable Docker daemon keeps its current behavior: the pull runs
  again after 60 s, without a limit, and the task waits.
- R9. A local image id (not a registry reference) that is not in the daemon
  still fails at once with the existing message.
- R10. Garbage collection still does nothing while a pull runs.

---

## Acceptance Examples

- AE1. **Covers R1, R2.** Given a registry that answers 503 for 3 minutes,
  when a task needs its image, the task stays `Starting`, the controller
  retries, and the task starts after the registry recovers — with no
  `Interrupted` state and no resume attempt used.
- AE2. **Covers R3.** Given a registry that refuses the pull (for example
  unauthorized) for longer than 15 minutes, the task ends after about
  15 minutes with a problem that names the image and the registry error.
- AE3. **Covers R5.** Given a task that ended as in AE2 and a registry that
  now works, when the resume policy (or the owner) resumes the task, the
  controller pulls the image again and the task starts — without a
  controller restart.
- AE4. **Covers R6.** Given an image whose pull failed as in AE2, when a new
  task with the same image is created, the controller pulls again instead
  of refusing the launch at once.
- AE5. **Covers R8.** Given a daemon that does not answer, the task waits
  and the pull runs again every 60 s with no time limit (unchanged).

---

## Success Criteria

- A registry outage shorter than 15 minutes does not end any task; tasks
  start when the registry recovers.
- A longer outage ends the task, but automatic or manual resume works after
  the registry recovers. No controller restart is needed in any case.
- Automated tests cover a transient failure that recovers inside the
  window, a failure that runs out the window, and a new pull after the
  failure expired.

---

## Scope Boundaries

- No classification of pull errors by stderr text (transient vs permanent):
  every non-daemon error gets the same retry window.
- No change to the unreachable-daemon retry or to the 15-minute deadline of
  one `docker pull` call.
- No new task state, event or UI message while the controller retries; the
  reason is in the controller log only.
- No change to the resume policy (D58) or its attempt schedule.
- The Kubernetes controller is out of scope (the kubelet pulls images there).

---

## Key Decisions

- Retry in place for ~15 min, then fail: a short registry outage does not
  use up resume attempts or add `Interrupted` noise; a permanent error
  still surfaces within bounded time.
- No error classification: classifying by stderr text is unreliable, and a
  permanent error (for example a missing `docker login`) can be fixed while
  the controller retries.
- The failure expires before the next start/resume: otherwise the resume
  policy and owner `resume` would waste attempts on a remembered failure.
- Accepted worst case: a permanent error reaches `AutoResumeExhausted` only
  after about 2 hours (6 launches × 15 min plus the resume delays). The
  first `Interrupted` with the error is visible after about 15 minutes.

---

## Dependencies / Assumptions

- Assumption (not verified by a test yet): a local container workload that
  the controller ends before its start (the `ended` path) is seen by the
  control plane as a lost workload and becomes `Interrupted`, so the resume
  policy acts on it. The plan should confirm this with a test.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R1, R3][Technical] The exact retry schedule inside the
  15-minute window (start delay, growth factor, cap) and whether the window
  counts from the first failure or from the start of the first pull.
- [Affects R5][Technical] How the failure expires: on the next `prepare()`
  call after the task ended, after a fixed time, or both — as long as R5
  and R6 hold.
- [Affects R2][Technical] What the controller remembers across its own
  restart during retries (today the pull state is in memory only; a
  restart starting a new window is acceptable).
