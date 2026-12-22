---
date: 2026-12-22
topic: automation-tools-in-task-image
---

# Automation scripts run in the task image

## Summary

Automation scripts run where the tasks of the instance run. In the work
modes with an image (Kubernetes and the local Docker mode), one separate
worker Pod or container per instance runs every script from the published
task image. The user brings the tools, their configuration and the secrets,
as for agents, with no step by the administrator. Scripts still make their
effects with `narsor-cli`, and the environment of a task gets no new right.

---

## Problem Frame

Automations in practice use real CLIs, such as `jira` and `glab`. The owner
already runs such automations and does not want to rewrite them with `curl`
and a REST API.

On a platform instance the observer worker, and with it every `check`,
`in` and `out` script, runs inside the server container
(`server.observer.insecure_same_user: true` in the `narsor-instance` chart).
The server image has only `ca-certificates`, `curl`, `git`, `jq` and
`openssh-client` (`dist/images/Dockerfile`, stage `server`). A script that
calls `jira` or `glab` fails at each run. After 5 failed runs in a row the
queue-automation pair stops in `error`, so a set with such automations is
broken from the moment it is enabled.

The user cannot fix this. The administrator chooses the server image for
all instances (`images.server` in the shared `values` block of
`admin.yaml`, applied by `narsor-admin instance add` and `upgrade`). The
user already owns a channel for tools, but only for tasks: the published
task image, its components (set components included, for example
`components/glab`) and the profile secrets with `env` or `file` delivery.
Automations do not use that channel.

The same gap exists in the local Docker mode: tasks run in the published
task image, but automation scripts run on the host. In the local process
mode tasks and scripts both run on the host with the user's tools and
logins, so the problem does not occur there.

The topic is already recorded as the "Tools" point of
`docs/follow-ups/2026-11-27-observer-worker-outside-server-pod.md`, with
the image built by the operator. This document changes the owner of the
image to the user and adds the local Docker mode.

---

## Actors

- A1. Instance owner (user): enables catalog sets, defines and publishes
  the task image, gives the secrets of automations and tasks.
- A2. Set author: writes automations that call CLIs and adds the
  components that install them.
- A3. Platform administrator: installs and upgrades instances; takes no
  part in automation tools.
- A4. Agent in a task: processes untrusted content (Jira issues, merge
  requests, repository files) and can be the target of prompt injection.

---

## Where scripts run

| Work mode of the instance | Tasks run in | Automation scripts run in (after) | Tools come from |
| --- | --- | --- | --- |
| Kubernetes (platform) | task Pods, published task image | one worker Pod per instance, published task image | user (task image) |
| Local Docker mode | containers, published task image | one worker container per instance, published task image | user (task image) |
| Local process mode | processes on the host | the worker process on the host (unchanged) | user (host) |

---

## Requirements

**Where scripts run**
- R1. In a work mode with an image, all automation scripts of an instance
  run in one separate worker environment (a Pod on Kubernetes, a container
  in the local Docker mode), not in the server container and not on the
  host. There is never a Pod or container per run or per automation.
- R2. The worker environment runs the published task image of the
  instance. The Narsor binaries that the worker and the scripts need
  (the worker itself, `narsor-cli`) come from the Narsor release, as for
  task environments, not from the user's image.
- R3. When the owner publishes a new task image, the worker environment
  changes to it. A run that is lost in the change follows the existing
  lost-run rules (no failure count).
- R4. In the local process mode, the worker stays a process of the server
  on the host, with the tools of the host.
- R5. Kubernetes and the local Docker mode share one mechanism. Only the
  way the worker environment starts (Pod or container) differs. Where a
  part of the process can also be shared with the local process mode
  (credential, contract with scripts, status), it is shared.

**Tools, configuration and secrets**
- R6. The user decides which tools automations can use, by the content of
  the task image (own definition and set components). The administrator
  and the Narsor release do not choose automation tools.
- R7. Scripts can call real CLIs (for example `jira`, `glab`) with no
  rewrite. The user configures them, for example with a configuration file
  or a token in an environment variable delivered as a secret.
- R8. A script still gets only the secrets that its automation declares.
  The secrets of automations do not reach task environments, and the
  secrets of tasks do not reach the worker environment unless an
  automation declares them.

**Effects and the security boundary**
- R9. Scripts in the worker environment make their effects with
  `narsor-cli` (task create, gate answer) as today: a run token valid for
  its own run, its effect routes and `check` runs only.
- R10. The worker environment does not widen what a task environment can
  do. The worker credential, the run tokens and the secrets of automations
  exist only in the worker environment. A task environment cannot read
  them or obtain them, although it runs the same image and has the same
  `narsor-cli`.
- R11. The most important effects to protect are the answers to decision
  gates (an agent must not pass its own review gate) and the secrets of
  automations (they can have wider rights than the secrets of a task).
- R12. The worker gets a revocable credential of its own, with the same
  scope as today's worker key: claim due runs and report their results.
  The server keeps only its digest.

**Status and lifecycle**
- R13. When an instance in a work mode with an image has no published
  task image, its queues do not run. The queue view and `task show` give
  a visible reason that tells the user to publish a task image. No run
  fails and no failure is counted.
- R14. When the image has no tool that a script calls, the run fails as
  today: the error is recorded and counted, and after 5 failed runs in a
  row the pair stops in `error`.
- R15. On Kubernetes the worker environment sleeps and wakes with its
  instance. The rules that keep an instance awake for a claimed or running
  automation run, and wake it before the next automation tick, stay true.

---

## Acceptance Examples

- AE1. **Covers R1, R2, R6, R7.** Given a platform instance whose published
  task image has `jira` and `glab` (from a set component), when the owner
  enables a set whose `check` script calls `glab mr list` and
  `jira issue list`, the runs succeed and create tasks, with no change by
  the administrator.
- AE2. **Covers R10, R11.** Given a task whose agent runs `narsor-cli task
  decide` or `narsor-cli task create` in its Pod, the control plane refuses
  the call, because the task environment has no run token and no worker
  credential, and cannot read them from the worker environment.
- AE3. **Covers R13.** Given a new platform instance with no published task
  image and an enabled set with queues, the queues do not run, the queue
  view shows "publish a task image" as the reason, and no failure is
  counted. After the first publish, the queues run with no other step.
- AE4. **Covers R3.** Given a worker environment that runs a script when the
  owner publishes a new task image, the run is recorded as lost, the next
  run uses the new image, and the failure count does not change.
- AE5. **Covers R4, R5.** Given a local server in the process mode, the
  automations run on the host with the user's tools and logins, as before.
  The same server switched to the Docker mode runs them in one container
  from the published task image.
- AE6. **Covers R14.** Given a published image without `jira` and an
  automation that calls it, each run fails with the "command not found"
  error in the queue view, and the pair stops in `error` after 5 failed
  runs in a row.

---

## Success Criteria

- The owner's existing `jira` and `glab` automations run on a platform
  instance unchanged, after the owner adds the tools to the task image.
- No administrator action is needed to add, change or configure an
  automation tool.
- A task agent cannot answer a gate, create a task through an automation
  route, or read a secret of an automation.
- The planner does not have to decide who owns the tools, what happens
  without an image, or how the local modes behave.

---

## Scope Boundaries

- No change to the local process mode beyond shared parts (R4, R5).
- No audit or narrowing of the rights that runners have today, beyond R10.
  A feature that lets an agent create subtasks is a separate decision.
- No declaration of required tools in an automation. A missing tool fails
  as any script error does (R14).
- No separate "automation image" next to the task image.
- No isolation between automations inside the worker environment (shared
  user, files and processes), and no list of allowed outbound hosts. Both
  stay in the follow-up.
- No tools in the Narsor server image beyond today's.

---

## Key Decisions

- Tools are the user's, not the administrator's: the administrator owns the
  server image for all instances, and the user already owns the task image.
- The task image, not a dedicated automation image: one place for the tools
  of agents and automations. Cost: a larger image and a worker change at
  each publish.
- Rejected: mounting tool images into the server Pod, because each change
  of tools restarts the control plane and depends on the cluster's K8s
  version. Rejected: installing tools at run time into a cache of the
  server container, because it creates a second way to define tools, next
  to image components, and keeps scripts next to the control plane.
- The security boundary is credentials, not binaries. `narsor-cli` in a task
  image is harmless while the task environment has no token for effects.
  "A runner must not create tasks" is not a requirement by itself: task
  creation is mostly a cost risk, while gate answers and automation secrets
  are the real boundary.
- The worker credential is long-lived and revocable. This reverses D5 ("no
  worker-token command") of
  `docs/plans/2026-11-13-002-feat-obserwatory-zrodel-zewnetrznych-plan.md`
  and must be recorded as a decision in the plan.
- The worker follows the work mode of the tasks, so the local Docker mode
  gets the same mechanism as Kubernetes.

---

## Dependencies / Assumptions

- Assumption (verified in docs): the published task image is known to the
  controller of the instance in both modes with an image.
- Assumption (unverified): on Kubernetes the user can deliver the secrets of
  automations without the administrator (today: the
  `narsor-observer-secrets` Secret copied by the server's init container).
- The NetworkPolicies of the instance let every Pod of the namespace reach
  the internal port of the server. The worker environment needs the route
  that its scripts use for effects; it must not open a new route for task
  Pods.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R1, R2][Technical] Who starts and supervises the worker
  environment: the controller (it knows the image and starts task Pods),
  the chart, or the server.
- [Affects R8][Technical] How the user delivers the secrets of automations
  on Kubernetes and in the local Docker mode without the administrator, and
  whether the `file` delivery of profiles is reused for configuration files
  such as the `jira` configuration.
- [Affects R12][Technical] Credential bootstrap: a long-lived credential
  issued by a command, or a one-time enrollment code, as the follow-up
  lists.
- [Affects R10][Technical] Whether the effect routes stay on the public
  port (only the gateway may reach it today) or move to the internal port,
  and how a NetworkPolicy then keeps task Pods out.
- [Affects R15][Technical] How the gateway scales the worker with the
  instance (today it scales the server and controller Deployments).
- [Affects R2][Needs research] What the task image must have for the worker
  to run in it (base, glibc), in line with the existing task image
  requirements.
