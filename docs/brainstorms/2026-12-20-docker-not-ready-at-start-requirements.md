---
date: 2026-12-20
topic: docker-not-ready-at-start
issue: 237
---

# Tasks wait while the controller's Docker does not answer

## Summary

A local controller in the Docker work mode checks its Docker daemon in the
background and reports in every heartbeat whether the daemon answers, with
the last known daemon id. While the daemon does not answer, the server holds
every admission to that controller with a clear reason. When the daemon
answers again, the held tasks start without a user action.

---

## Problem Frame

Issue #237 (P1, found by the code review of the task image update check).

A Docker-mode local controller reads the daemon id once, at its start. When
dockerd or Docker Desktop does not answer at that moment, the id is never
read again except while a task's environment is assembled. Every heartbeat
then reports no image capability, and the server clears the stored one.

Consequences until the controller restarts:

- The server treats the controller like one that runs no task images, so
  new tasks are admitted and then fail at start ("no task image is
  published" or "cannot read the id of its Docker daemon").
- Every frontend refuses **Build** with "start it, wait for it to connect",
  although the controller is connected.
- The id is cached for the life of the process, so a daemon id that changes
  while the controller runs (Docker Desktop reset, a switch to another
  Docker context) is never seen either. Frontends then compare their own
  new id with the old one and pick the wrong publication target.

In the Docker mode every working runner is a container with no fallback to
a host process, so no task can start while the daemon does not answer.

What the user sees after the change:

| Situation | What the user sees |
|---|---|
| Docker does not answer | the task waits with "waiting for Docker on the controller" |
| Docker answers again | the task starts by itself |
| Build while Docker does not answer | refused with "Docker on the controller does not answer" |

---

## Key Flows

```
            every ~15 s: check Docker            rarely (e.g. 5 min) + at each task start
                ┌───────┐                                ┌───────┐
                ▼       │                                ▼       │
        ┌──────────────────┐   Docker answers     ┌──────────────────┐
        │ Docker does NOT  │ ───────────────────► │ Docker answers   │
        │ answer           │                      │                  │
        │                  │ ◄─────────────────── │                  │
        │ server: tasks    │   a check failed     │ server: tasks    │
        │ WAIT             │                      │ start            │
        └──────────────────┘                      └──────────────────┘
```

- F1. Docker is not up when the controller starts
  - **Trigger:** the controller starts before dockerd or Docker Desktop
    answers.
  - **Steps:** the controller reports "does not answer"; the server holds
    new tasks; the controller checks every ~15 s; Docker comes up; the next
    heartbeat reports "answers" with the daemon id; the server admits the
    held tasks.
  - **Outcome:** tasks start without a controller restart or a user action.
  - **Covered by:** R1, R2, R4, R6, R7
- F2. Docker stops while the controller runs
  - **Trigger:** the user quits Docker Desktop.
  - **Steps:** the next rare check, or the next task start, fails; the
    controller switches to "does not answer" at once; the server holds
    tasks from the next heartbeat on. A task that started inside that gap
    can fail once, becomes `Interrupted`, and its automatic resume waits
    with the other tasks.
  - **Outcome:** when Docker answers again, every waiting task, including
    the one that failed, starts by itself.
  - **Covered by:** R2, R3, R6, R7, R8

---

## Requirements

**Checking Docker (local controller, Docker mode)**
- R1. The controller checks whether its Docker daemon answers, in the
  background, so that a heartbeat never waits for Docker.
- R2. While the daemon does not answer, the controller checks about every
  15 seconds. While it answers, the controller checks rarely (for example
  every 5 minutes) and also when it starts a task.
- R3. A failed check, including one at a task start, switches the
  controller to "does not answer" at once and back to the frequent checks.
- R4. Every successful check reads the daemon id again. A changed id is
  reported in the next heartbeat.
- R5. A failed check keeps the last known daemon id. Only the "answers /
  does not answer" state changes.

**Reporting and holding tasks**
- R6. Every heartbeat of a Docker-mode controller reports the last known
  daemon id (if any) and whether the daemon answers.
- R7. While the controller reports "does not answer", the server holds every
  admission to it — new tasks, automatic resumes and owner resumes/starts,
  with or without a pinned environment — with its own queue reason, which
  says that the task waits for Docker on the controller. When the
  controller reports "answers", the held tasks are admitted without a user
  action.
- R8. A task held for this reason does not fail and does not end. Its wait
  is visible in the task summary like the other queue reasons.

**Build**
- R9. While the controller reports "does not answer", every frontend
  refuses **Build** with a reason that says Docker on the controller does
  not answer, not that the controller is not connected.

**Compatibility**
- R10. A server that does not know the new state, or a controller that
  does not report it, behaves as today: nothing is held for this reason.
- R11. The process mode and the Kubernetes controller never report "does
  not answer" and are not changed.

---

## Acceptance Examples

- AE1. **Covers R1, R2, R6, R7.** Given a Docker-mode controller that
  started while Docker did not answer, when a user creates a task, the task
  waits with the Docker reason. When Docker comes up, the task starts within
  about 30 seconds (one check plus one heartbeat), without a controller
  restart.
- AE2. **Covers R3, R7, R8.** Given a controller whose Docker answered and
  then stopped, when a task start fails because of Docker, the controller
  switches to "does not answer" at once. The task's automatic resume waits
  with the Docker reason and starts when Docker answers again.
- AE3. **Covers R4.** Given a controller whose daemon id changes (Docker
  Desktop reset), the next heartbeat after a successful check reports the
  new id, and a frontend on the same daemon builds a local image again.
- AE4. **Covers R5, R9.** Given a controller that reported a daemon id and
  then lost Docker, when a user asks for **Build**, the frontend refuses it
  with the Docker reason, and the server still knows the last daemon id.
- AE5. **Covers R10.** Given an older server, when a new controller reports
  "does not answer", tasks are admitted as today.

---

## Success Criteria

- A Docker-mode controller that started before Docker never needs a restart
  to run tasks or to allow **Build**.
- While Docker does not answer, no new task and no automatic resume fails
  because of it, except at most the task that discovers the outage.
- When Docker answers again, every waiting task starts without a user
  action.
- Automated tests cover: Docker not answering at start and coming up later;
  Docker stopping while the controller runs; a changed daemon id; an older
  peer that does not know the new state.

---

## Scope Boundaries

- Tasks that already run when Docker stops: their observation and handling
  do not change.
- No change to the heartbeat interval (15 s) or to the resume policy (D58).
- The Kubernetes controller and the process mode are not changed.
- No retry inside a task start when Docker does not answer: the task that
  discovers the outage fails as today and is resumed by the policy.

---

## Key Decisions

- Hold tasks instead of admitting them to fail: a failed start uses up a
  resume attempt (5 attempts in about 42 minutes), and the user sees a
  misleading error. Holding needs a protocol and server change, which is
  accepted.
- Hold every admission, not only tasks that need a task image: in the
  Docker mode no task starts without Docker, including resumed tasks with a
  pinned environment.
- Hold also when Docker stops later, not only at start: the user cannot tell
  "Docker was not up yet" from "I quit Docker Desktop", so both give the
  same result.
- Frequent checks only while Docker does not answer: the held tasks must
  start soon after Docker comes back; while Docker answers, rare checks and
  the check at task start are enough. Cost: a task that starts between two
  rare checks after Docker stopped can fail once.
- Keep the last known daemon id when a check fails: the publication target
  does not flicker during a short outage.
- Refresh the daemon id on every successful check: a changed daemon is the
  same class of "stuck until restart" problem and costs nothing extra.

---

## Dependencies / Assumptions

- Verified: a failed environment assembly at task start is reported as a
  lost workload with a known state, so the task becomes `Interrupted` and
  the resume policy (D58) resumes it.
- Assumption (not verified): a task that waits in the queue for this reason
  uses up no resume attempt; attempts are counted on a loss, not on a wait.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R7][Technical] The first automatic resume runs after 0 s. If the
  server admits it before the heartbeat that reports "does not answer", it
  fails too and uses a second attempt. Decide whether this race is
  acceptable or whether the controller should send a heartbeat at once when
  the state changes.
- [Affects R3][Technical] When the daemon id is cached, the task start may
  not call Docker before the container is created. Find which path a
  container start takes when Docker does not answer, make sure it is
  reported as a lost workload (as in AE2), and make sure it updates the
  Docker state (R3).
- [Affects R8][Needs research] Confirm that a wait in the queue uses up no
  resume attempt and does not reset or advance the D58 schedule.
- [Affects R2][Technical] The rare check interval and whether the check
  runs on its own thread or on the async runtime with a blocking task; a
  check can take up to the Docker call timeout (30 s).
- [Affects R6, R10][Technical] The protocol shape of the new state, so that
  an older server ignores it and keeps the reported daemon id.
- [Affects R9][Technical] Which frontends (CLI, TUI, web) show the Build
  refusal and where the reason text lives.
