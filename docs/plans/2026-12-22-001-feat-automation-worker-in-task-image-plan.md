---
title: "feat: Run automation scripts in the published task image"
type: feat
status: active
date: 2026-12-22
origin: docs/brainstorms/2026-12-22-automation-tools-in-task-image-requirements.md
---

# feat: Run automation scripts in the published task image

## Summary

The controller gets one new long-lived workload per instance: the
**automation worker**. On Kubernetes it is a Pod, in the local Docker work
mode it is a container. Both run the published task image, with
`narsor-observer-worker` and `narsor-cli` from the release (runtime bundle on
Kubernetes, host binaries in local Docker). The server issues the worker a
credential for each worker incarnation through the controller, stops
spawning its own worker when the controller reports an image capability,
and shows a queue reason when no task image is published. The local process mode keeps today's child
process. The security boundary is credentials: the worker credential, run
tokens and automation secrets reach only the worker environment.

---

## Problem Frame

Automation scripts that call `jira` or `glab` fail on platform instances,
because they run in the server container, whose image the administrator
chooses and which has no such tools. The user already owns the task image,
which has these tools for agents. See the origin document for the full
frame.

This plan replaces the direction of
`docs/follow-ups/2026-11-27-observer-worker-outside-server-pod.md` in four
points: the image is the user's published task image (not an operator
image), the controller manages the worker (the follow-up rejected this),
the credential comes through the controller (not a CLI-issued token in an
operator Secret), and the local Docker mode uses the same mechanism.

---

## Requirements

Carried from the origin document (R-IDs match the origin).

- R1. In a work mode with an image, all scripts of an instance run in one
  separate worker environment; never one per run or per automation.
- R2. The worker environment runs the published task image; Narsor
  binaries come from the release.
- R3. A new published image replaces the worker environment; a run lost in
  the change follows lost-run rules (no failure count).
- R4. In the local process mode the worker stays a child process.
- R5. Kubernetes and local Docker share one mechanism; parts that can be
  shared with the process mode are shared.
- R6, R7. The user chooses tools and their configuration through the task
  image and secrets; real CLIs work unchanged.
- R8. A script gets only its automation's declared secrets; automation
  secrets never reach task environments.
- R9. Scripts make effects with `narsor-cli` and a run token, as today.
- R10, R11. The worker environment does not widen what a task environment
  can do; gate answers and automation secrets are the critical assets.
- R12. The worker has its own revocable credential; the server keeps only
  its digest.
- R13. Without a published task image, queues do not run, show a visible
  reason, and count no failure.
- R14. A missing tool fails as any script error does.
- R15. On Kubernetes the worker sleeps and wakes with its instance.

**Origin actors:** A1 (instance owner), A2 (set author), A3 (platform
administrator: no part in tools), A4 (agent in a task: prompt-injection
target).
**Origin acceptance examples:** AE1 (R1, R2, R6, R7), AE2 (R10, R11), AE3
(R13), AE4 (R3), AE5 (R4, R5), AE6 (R14).

---

## Scope Boundaries

- No change to how scripts are written: same contract, same environment
  variables, same `narsor-cli` effect commands.
- No change to the local process mode beyond shared code (settings,
  worker binary).
- No uid split between the worker and its scripts inside the worker
  environment (user decision; see Key Technical Decisions).
- No egress NetworkPolicy for the worker Pod and no isolation between
  automations.
- No declaration of required tools in an automation.
- No change to the rights of runner credentials; they already have no
  effect route (verified: `gated_runner_routes()` in
  `crates/narsor-server/src/controller_protocol/http.rs`, and the closed
  conductor operation set in `crates/narsor-protocol/src/conductor_ops.rs`).
- No new tools in the server image.

### Deferred to Follow-Up Work

- Draining the old worker before a replacement (stop claims, wait for the
  run in progress, then replace): would avoid lost runs on publish; the
  plan ends them at once instead.

- Egress NetworkPolicy for the worker Pod (allow list of hosts): stays in
  the follow-up document, which this plan updates.
- A Narsor-shipped admission policy for customer clusters: the plan updates
  only the test fixture and the cluster contract example.

---

## Context & Research

### Relevant Code and Patterns

- Worker spawn and settings: `crates/narsor-server/src/observer_worker.rs`
  (`ObserverWorkerSettings`, `ScriptIsolation`, `observer_plan`),
  `crates/narsor-server/src/runtime.rs` (`observers_enabled`),
  `crates/narsor-shared/src/config/{settings.rs,resolve.rs}`
  (`SettingKey::Observer*`).
- Worker key: `ObserverWorkerKey` in
  `crates/narsor-engine/src/controller_protocol/credentials.rs` (credential
  table at the top of the file);
  `issue_observer_worker_key` / `authenticate_observer_worker` in
  `crates/narsor-engine/src/controller_protocol/service/observers/schedule.rs`.
- Runner credential minting by the controller (pattern for the worker
  credential): `/controller/v1/tasks/{id}/runner-credentials`,
  `issue_runner_session`, `verify_runner`; the Pod-owned launch Secret in
  `crates/narsor-controller/src/kubernetes/manifest.rs`.
- Worker routes and gates:
  `crates/narsor-server/src/controller_protocol/observer_http.rs`,
  `crates/narsor-server/src/auth_gate.rs` (`Principal::ObserverWorker`,
  `Principal::ObserverRun`); routing in
  `crates/narsor-server/src/api/routes.rs` (observer routes are on the
  internal listener when one exists).
- Worker binary: `crates/narsor-observer-worker/src/{cli.rs,worker.rs}`
  (`WorkerArgs`, `Worker::spec`, `inheritable_environment`, `read_secrets`,
  `Masker`).
- Task image record: `crates/narsor-engine/src/controller_protocol/service/task_image.rs`
  (`published_task_image`, `task_image_missing`); controller fetch
  `GET /controller/v1/task-image`; pinning in
  `crates/narsor-controller-runtime/src/environment/images.rs`.
- Kubernetes workloads: `crates/narsor-controller/src/kubernetes/{mod.rs,manifest.rs,names.rs,client.rs,watch.rs}`
  (runtime-bundle init container, `RUNTIME_MOUNT`, `SECRETS_MOUNT`,
  `labels(task, component)`, `workload_service_account`).
- Local Docker: `crates/narsor-controller/src/local/container/{mod.rs,secrets.rs,tests.rs}`
  (`ContainerRunners::run_request`, `SecretStore::copy_into`, labels),
  `crates/narsor-docker/src/docker.rs` (`run_args` hardening).
- Queue views and "no image" reason pattern:
  `crates/narsor-engine/src/controller_protocol/service/observers/queues.rs`
  (`ObserverQueueSummary.problem`, `automation_view`, `worker_missing`),
  `crates/narsor-engine/src/orchestration/model.rs`
  (`QueueReason::TaskImageMissing`), wire types in
  `crates/narsor-protocol/src/controller/observer.rs`, clients
  `src/cli/queue_text.rs`, `src/tui/queues/detail.rs`.
- Lost runs and counting: `count_failure`, `expire_run_if_lost`,
  `LOST_MESSAGE`, `claim_observer_run` in `schedule.rs`;
  `run_due_since` in `crates/narsor-engine/src/observers/model.rs`.
- Sleep: `crates/narsor-engine/src/controller_protocol/service/sleep.rs`
  (`sleep_verdict`, `BusyReason::ObserverRun`), gateway
  `crates/narsor-gateway/src/{kube.rs,supervisor.rs}` (scales controller,
  then server).
- Chart: `deploy/helm/narsor-instance/templates/{_helpers.tpl,server.yaml,controller.yaml,rbac-controller.yaml,networkpolicies.yaml}`;
  admission fixture `tests/kind/policies/narsor-admission.yaml`.
- Release images: `dist/images/Dockerfile` (stage `runtime` has only the
  musl runner), `dist/package-linux.sh`, `deploy/kind/images.Dockerfile`.

### Institutional Learnings

- `docs/follow-ups/2026-11-27-observer-worker-outside-server-pod.md`: one
  worker Pod at most; schedule, backoff, rounds, hooks and claim stay in the
  server; a rollout loses the run in progress (lost-run semantics).
- `docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md`:
  close every credential path in layers; nothing credential-bearing in the
  shared image.
- `docs/solutions/architecture-patterns/auto-resume-policy-for-lost-workloads-2026-10-11.md`:
  act only on a confirmed loss (never two workers); every new wire enum
  gets a `#[serde(other)]` fallback; upgrade order control plane →
  controllers → clients.
- `docs/solutions/logic-errors/observer-round-next-entry-claim-timestamp-reset-2026-11-15.md`:
  reset `run_due_since` on every path where a run ends, new lost-run causes
  included.
- `docs/residual-review-findings/feat-task-image-update-check.md`: old
  clients and new queue reasons need the fallback.
- `docs/follow-ups/2026-11-21-per-workflow-secrets.md`: in local Docker
  every task gets every stored secret; automation secrets must not share
  that release path.

### External References

None. The codebase has strong local patterns for every layer.

---

## Key Technical Decisions

- **The controller owns the worker.** It knows the published image, the
  runtime bundle and secret projection, and creates Pods today. The
  gateway's RBAC covers only two fixed Deployments and a Deployment cannot
  follow a dynamic image without template rights. A worker Pod with an
  owner reference to the controller's own Pod is deleted by Kubernetes
  garbage collection when the gateway scales the controller to 0, and the
  controller creates it again after the wake (R15). The owner reference
  target is the controller **Pod** (name and UID through the downward API),
  not its ReplicaSet: a Deployment scaled to 0 keeps its ReplicaSet, so a
  ReplicaSet owner would keep the worker alive during sleep. Because the
  controller Deployment uses `strategy: Recreate`, every controller Pod
  restart (upgrade, crash, eviction) also removes the worker; that is an
  accepted cause of lost runs. This reverses the follow-up's rejection of
  a controller-managed worker Pod.
- **Naming.** "Automation worker" is the workload (Pod or container);
  `narsor-observer-worker` stays the name of the program that runs in it,
  as in today's docs.
- **A separate workload family, not a task.** The worker is not keyed by a
  task and has no storage. It gets its own label value for the component
  (for example `automation-worker`), its own name, and its own reconcile
  step next to the task reconcile. It reuses the task Pod shape (non-root,
  drop ALL, `narsor-task` service account without a token, runtime-bundle
  init container) so the admission rules still hold.
- **Credential per worker incarnation, minted through the controller.** The
  controller asks the server for a worker credential when it creates a
  worker incarnation (as for runner credentials) and gives it to the Pod in
  a Secret that the Pod owns (or a file in local Docker). The server keeps
  only the digest of the latest one. It is revoked on every teardown: a new
  issue, an explicit revoke that the controller calls whenever it deletes
  the worker (no worker wanted, replacement, graceful stop, a failed create
  after the issue), and a controller revocation. No CLI command, no owner
  step. One credential kind and one gate serve all modes; only the issuer
  differs: in the process mode the server issues it to its own child at
  each start and keeps it in memory, as today, because no controller is
  involved. This
  reverses D5 of
  `docs/plans/2026-11-13-002-feat-obserwatory-zrodel-zewnetrznych-plan.md`
  only in part: the credential is still issued by the server, but it
  outlives the worker process and goes through the controller.
- **A new incarnation ends the old one's runs at once.** When the server
  issues a new worker credential, the old incarnation is confirmed gone
  (the controller issues only after that), so every run it had claimed is
  recorded as lost immediately, not at the run deadline (script limit plus
  one minute). A lost `check` run counts no failure (as today). A lost
  `in`/`out` hook run ended this way is retried and does **not** use one of
  the hook's attempts (today `lose_hook` counts a lost hook run as a failed
  attempt; that stays for losses at the deadline). Draining the old worker
  before a replacement was considered and deferred (see Scope Boundaries).
- **Where the worker runs follows the controller's reported image
  capability.** The server already receives each controller's
  `ImageCapability` with its heartbeat. `none` → the server spawns its
  child worker as today; `docker` or `registry` → the server spawns none and
  tells that controller a worker is wanted. This covers the local
  controller, an external local controller and Kubernetes the same way. A
  setting under `server.observer` (for example `placement`) exists only as
  an explicit override; when it does not match the reported capability, the
  queue summary shows a problem instead of silently running nowhere.
- **Scripts run with the worker's uid inside the worker environment** (user
  decision). The worker runs in the same-user isolation mode. A compromised
  script can read the worker credential and every automation secret in that
  environment, but not the server state or task environments. This is
  better than today (scripts in the server container) and keeps the
  hardened Pod shape.
- **Automation secrets: reuse, do not migrate.** On Kubernetes the worker
  Pod mounts the existing `narsor-observer-secrets` Secret with
  `optional: true` (an owner without automation secrets has none), and
  copies it to a `0700` in-memory directory, as the server does today. The
  owner creates this Secret as the task Secret today; that needs the
  namespace `admin` binding the chart gives through `owner.kubeSubjects`
  (`deploy/helm/narsor-instance/templates/rbac-owner.yaml`) — the same
  precondition the task Secret already has. In local Docker the worker
  container gets a `0700` copy of the existing `server.observer.secrets_dir`
  (no new store, no migration); that directory is already separate from the
  task `SecretStore`.
- **Scope of R10.** The server (the trusted control plane) keeps mounting
  `narsor-observer-secrets` for set fetch secrets, as today. R10's boundary
  is between the worker environment and task environments: no automation
  secret, run token or worker credential reaches a task environment.
- **Trust in the task image.** The published task image, set components
  included, now runs with the worker credential, run tokens and every
  automation secret, which can have wider rights than task secrets. The
  owner must trust everything in that image; the docs and release notes say
  so. The worker command and the first entries of the scripts' `PATH` come
  from the release (bundle or host binaries), not from the image.
- **Admission learns the worker.** Today the task-Pod policy accepts only
  the component labels `workload` and `reader`, and both delete guards (the
  VAP fixture and the Kyverno site profile) let the controller delete only
  those Pods. The new component value is allowed only for the exact worker
  Pod name, in the create rule and in both delete guards. Only that Pod may
  mount the observer Secret and its own credential Secret (exact names);
  every other Pod is refused. The controller code is the first barrier;
  admission is the second layer.
- **The worker environment fails visibly.** A worker that exits shortly
  after start (no `/bin/sh`, old glibc, wrong architecture) or a worker Pod
  still Pending after the backend's start timeout gets a new incarnation
  with a backoff (doubling up to a cap), and the controller reports the
  reason; the queue summary shows it instead of a bare `worker_missing`.
  A worker whose credential is refused exits, so the controller replaces
  it. The worker gets a writable, empty HOME (in-memory) so tools can write
  their configuration; scripts write tool configuration files from their
  secrets (profile `file` delivery is not reused). Resources: the backend's
  default task resources.
- **The runtime bundle gains static `narsor-observer-worker` and
  `narsor-cli`.** Task Pods then also see these binaries. This is
  acceptable: the boundary is credentials (R10).
- **No image → the controller creates no worker, the server makes no run
  due.** The queue summary shows a `task_image_missing` problem; the
  scheduler does not claim, count or back off. With an image but no
  running worker (starting, replacing), runs wait as today
  (`worker_missing`, `waiting_for_claim_since`).

---

## Open Questions

### Resolved During Planning

- Who starts and supervises the worker: the controller (see above).
- How automation secrets reach the worker without an administrator:
  Kubernetes reuses `narsor-observer-secrets`; local Docker copies
  `server.observer.secrets_dir`.
- Owner reference target: the controller Pod (a ReplicaSet survives scale
  to 0).
- Placement: from the controller's reported image capability; the setting
  is only an override.
- How the local Docker worker reaches the server of a network-mode local
  server: the observer routes join the loopback router of the local
  controller, and the container (host network) uses that URL.
- Credential bootstrap: minted per incarnation through the controller, not
  a CLI-issued token and not an enrollment code with a state volume.
- Effect routes on Kubernetes: they stay on the internal listener, which
  task Pods can already reach. No NetworkPolicy change; task Pods have no
  token for them (R10).
- How the gateway handles the worker: no gateway change; garbage
  collection through the owner reference.
- Can a runner already make effects: no (verified).

### Deferred to Implementation

- Whether garbage collection removes the worker fast enough on scale to 0
  (kind smoke test); fallback: the controller also deletes it on a graceful
  stop.
- Whether the copy of the observer Secret into a `0700` directory runs in
  the runtime-bundle init container or in the worker itself (a relaxed
  check for a mount the Pod alone sees).
- How the controller learns "a worker is wanted" (a field of an existing
  poll or a dedicated route): follow the shape of the task-image fetch.
- Whether a crashed worker container is restarted by Kubernetes
  (`restartPolicy: Always` needs an admission exception, because task Pods
  require `Never`) or replaced by the controller as a new incarnation.
  Decided: replacement by the controller, to keep one admission rule set.
- The glibc and base-image requirements of the user's image for the host
  binaries mounted in local Docker (the same as for the runner today).

---

## High-Level Technical Design

*This illustrates the intended approach and is directional guidance for
review, not implementation specification. The implementing agent should
treat it as context, not code to reproduce.*

```mermaid
sequenceDiagram
    participant S as server (control plane)
    participant C as controller
    participant W as worker Pod / container (task image)
    participant X as script (jira, glab)
    C->>S: poll: worker wanted? published image?
    alt no published image
        S-->>C: no worker wanted
        Note over S: queues show task_image_missing, no runs due
    else image published, placement task_image
        C->>S: issue worker credential (new incarnation)
        S-->>C: credential (server keeps digest, old one revoked)
        C->>W: create from task image + runtime bundle,<br/>credential Secret, observer secrets
        W->>S: claim due run (worker credential)
        S-->>W: run + run token
        W->>X: sh, declared secrets, NARSOR_TOKEN
        X->>S: narsor-cli task create / decide (run token)
        W->>S: result
    end
    Note over C,W: new image → replace incarnation (lost run, not counted)<br/>controller scaled to 0 → worker garbage-collected
```

| Work mode | Server spawns worker | Controller creates worker | Script tools |
| --- | --- | --- | --- |
| Local process | yes (unchanged) | no | host |
| Local Docker | no | one container | task image |
| Kubernetes | no | one Pod | task image |

---

## Implementation Units

### U1. Worker and CLI in the release runtime bundle

**Goal:** The runtime bundle carries static `narsor-observer-worker` and
`narsor-cli` next to the runner, so a Pod from any task image can run them.

**Requirements:** R2

**Dependencies:** none

**Files:**
- Modify: `dist/package-linux.sh`, `dist/images/Dockerfile` (stage
  `runtime`), `deploy/kind/images.Dockerfile`
- Modify: `docs/operations/container-images.md`
- Test: `tests/integration/deploy_manifests.rs` (or the existing packaging
  check, if one covers the bundle contents)

**Approach:**
- Build the two binaries for the musl target as the runner is built today.
- Keep the bundle layout (`/narsor/bin/...`) so the init container copies
  them with no change.

**Patterns to follow:** how `musl/narsor-runner` is built and copied.

**Test scenarios:**
- Happy path: the runtime stage of the image definition lists the worker,
  the CLI and the runner under the bundle's `bin` directory.

**Verification:** a locally built runtime image contains the three static
binaries and each prints its version without a dynamic loader.

---

### U2. Worker credential per incarnation

**Goal:** The server issues a revocable worker credential to the
controller for each worker incarnation; the observer worker gate accepts
it; the process mode keeps its in-memory key.

**Requirements:** R9, R10, R12

**Dependencies:** none

**Files:**
- Modify: `crates/narsor-engine/src/controller_protocol/credentials.rs`
  (credential table, persisted digest of the latest worker credential)
- Modify: `crates/narsor-engine/src/controller_protocol/service/observers/{schedule.rs,hooks.rs}`
  (issue, authenticate, revoke; lost runs of a replaced incarnation)
- Modify: `crates/narsor-server/src/controller_protocol/http.rs` (a
  controller route to issue a worker credential),
  `crates/narsor-server/src/auth_gate.rs`
- Modify: `crates/narsor-protocol/src/controller/observer.rs`,
  `crates/narsor-controller-client/src/client.rs`
- Test: `crates/narsor-engine/src/controller_protocol/service/observers/tests.rs`,
  `crates/narsor-server/src/controller_protocol/observer_http.rs` (in-file
  tests)

**Approach:**
- A worker credential has a recognizable prefix and carries an incarnation
  id; the server stores only the digest of the latest one, so a restart of
  the server keeps a running worker valid.
- Only an enrolled controller of the instance can ask for one; issuing a new
  one makes the previous one invalid. An explicit revoke route lets the
  controller end it on every teardown. Revoking the controller revokes it.
- The scope is the same as the key today: claim and result only.
- Issuing a new credential records every run that the previous incarnation
  claimed as lost at once (reset `run_due_since` on that path, as the
  learning requires). A lost `check` run counts no failure; a hook run lost
  this way is retried without using an attempt (a new loss cause next to
  the deadline loss in `lose_hook`).
- The process mode uses the same credential kind and gate; the server
  issues it to its own child at each start and keeps it in memory.

**Patterns to follow:** runner credential issue and verify; `expire_run_if_lost`
and `lose_hook` in `crates/narsor-engine/src/controller_protocol/service/observers/{schedule.rs,hooks.rs}`;
the existing `ObserverWorkerKey` test `only_the_observer_worker_key_issued_last_matches`.

**Test scenarios:**
- Happy path: a credential issued to the controller claims a due run and
  reports its result.
- Error path: the credential of a replaced incarnation is refused on claim.
- Error path: a worker credential is refused on the effect routes and on
  runner and controller routes; a run token and a runner credential are
  refused on the worker routes.
- Error path: after the controller is revoked, or after an explicit
  revoke, the worker credential is refused on claim.
- Covers AE4. Given a run claimed by incarnation 1, issuing the credential
  of incarnation 2 records the run as lost at once; the next tick lets
  incarnation 2 claim it; the failure count does not change.
- Edge case: a hook run (`in`/`out`) lost by a new incarnation is retried
  and its attempt count does not change; a hook run lost at its deadline
  still uses an attempt.
- Covers AE2. A runner credential (what a task environment holds) is
  refused on `task create` and `task decide` effect routes and on the
  worker routes.
- Edge case: after a server restart, the last issued worker credential
  still claims.

**Verification:** every credential kind is accepted only by its own gate,
and only the latest worker credential works.

---

### U3. Placement from image capability, "worker wanted" signal and the missing-image reason

**Goal:** The server derives where the worker runs from the controller's
reported image capability, stops spawning it in the image modes, tells the
controller whether a worker is wanted, serves the observer routes to a
local Docker worker, and shows a reason instead of running when no task
image exists.

**Requirements:** R1, R4, R5, R13

**Dependencies:** U2

**Files:**
- Modify: `crates/narsor-shared/src/config/settings.rs`,
  `crates/narsor-shared/src/config/resolve.rs` (optional placement
  override)
- Modify: `crates/narsor-server/src/observer_worker.rs`,
  `crates/narsor-server/src/runtime.rs`, `crates/narsor-server/src/settings.rs`
- Modify: `crates/narsor-server/src/api/routes.rs` (`local_controller_router`
  also serves the observer routes)
- Modify: the task show output (`src/cli/` task show text and `--json`
  `gate_automation`) for the reason
- Modify: `crates/narsor-engine/src/controller_protocol/service/observers/{queues.rs,schedule.rs}`,
  `crates/narsor-engine/src/observers/model.rs`
- Modify: `crates/narsor-protocol/src/controller/observer.rs` (queue
  problem value with a `#[serde(other)]` fallback; "worker wanted" in the
  controller's view)
- Modify: `src/cli/queue_text.rs`, `src/tui/queues/detail.rs`
- Test: `tests/integration/server_config.rs`, `tests/integration/config_resolve.rs`,
  `tests/integration/observers_schedule.rs`, `tests/integration/cli_queue.rs`

**Approach:**
- Effective placement: the controller's `ImageCapability` (`none` →
  server child; `docker`/`registry` → worker wanted from that controller).
  The server decides at runtime, so it starts or stops its child worker
  when the capability changes. A controller also reports that it can run
  the worker (a flag in its heartbeat); an older controller without it
  keeps the server's child worker, so a partial upgrade never leaves
  automations without a worker. An override that does not match the
  capability shows a queue problem.
- With an image capability the worker needs no script user and no
  configured server URL: on Kubernetes it uses the internal listener; in
  local Docker the observer routes join the local controller's loopback
  router, and the controller passes that URL (the container uses the host
  network). The worker passes the same URL to scripts as `NARSOR_SERVER`.
- The scheduler checks the published image before it makes a run due; with
  no image it leaves the pair waiting, with no claim, no failure and no
  backoff, and resets `run_due_since` if it was set.
- The queue summary gets a `task_image_missing` problem (and the worker
  start failure reason from U5/U6); the TUI, CLI, web and `task show` (for
  a task at a watched gate) show it as other problems (English text).
- The sleep verdict needs no change: with no image there is no run due, so
  the instance may sleep.

**Execution note:** start with a failing schedule test for "no image → no
run due, no failure".

**Patterns to follow:** `QueueReason::TaskImageMissing` in
`crates/narsor-engine/src/orchestration/model.rs`; `ObserverQueueSummary.problem`.

**Test scenarios:**
- Covers AE3. Given `placement: task_image`, no published image and an
  `always` queue, ticks pass and no run is claimed; the queue shows
  `task_image_missing`; the failure count stays 0. After the first publish
  the next tick makes a run due.
- Covers AE3. `task show` of a task waiting at a watched gate shows the
  missing-image reason.
- Covers AE5. Given a controller that reports capability `none`, the server
  spawns its child worker as before; when a controller reports `docker`,
  the server spawns none and reports a worker as wanted to that controller.
- Edge case: an override `task_image` with a controller that reports `none`
  shows a mismatch problem on the queue and runs nothing.
- Integration: on a network-mode local server, a worker that uses the local
  controller's loopback URL claims a run, and a script's `task create`
  through the same URL succeeds.
- Edge case: an old client reads an unknown queue problem without failing
  (fallback).

**Verification:** with an image capability the server never starts a
child worker, and the queue view and `task show` explain why nothing runs
before the first publish.

---

### U4. Worker binary inside the task image

**Goal:** The worker runs inside a task-image environment: it reads its
credential from a mounted file, uses the same-user mode, and keeps the
credential out of the scripts' environment.

**Requirements:** R7, R8, R9, R10

**Dependencies:** U2

**Files:**
- Modify: `crates/narsor-observer-worker/src/cli.rs`,
  `crates/narsor-observer-worker/src/worker.rs`
- Test: `crates/narsor-observer-worker/src/worker.rs` (in-file tests),
  `tests/integration/observers_worker.rs`

**Approach:**
- A credential-file option next to today's environment key; the worker
  reads it once and never passes it on.
- Script environment: the image's environment (its `HOME`, `PATH`), the
  declared secrets, `NARSOR_SERVER`, `NARSOR_TOKEN`, `NARSOR_OBSERVER_RUN`;
  never the credential path or any other `NARSOR_*`.
- `narsor-cli` from the bundle is on the scripts' `PATH` before the image's
  own entries, so the release version is used for effects.
- Secrets directory check: accept the `0700` copy made at Pod start
  (decided in implementation, see Open Questions).
- When the server refuses its credential (replaced or revoked), the worker
  exits with a distinct status, so the controller replaces it instead of a
  Pod that stays Running and idle.

**Patterns to follow:** `inheritable_environment`, `Masker`, the existing
`ProcessRunner` fake.

**Test scenarios:**
- Happy path: a script started in same-user mode with a credential file
  sees its declared secret, the run token and `NARSOR_SERVER`, and finds
  `narsor-cli` on `PATH`.
- Error path: the script's environment has no credential, no credential
  path and no undeclared secret.
- Edge case: the credential and the run token are masked in reported
  output.
- Error path: a claim refused for the credential makes the worker exit
  with its distinct status.

**Verification:** the worker runs with no capabilities and no second user,
and the script environment holds only what the contract lists.

---

### U5. Kubernetes: the automation worker Pod

**Goal:** The Kubernetes controller keeps exactly one worker Pod while a
worker is wanted, from the published image, and replaces or deletes it as
the image and the controller change.

**Requirements:** R1, R2, R3, R8, R10, R15

**Dependencies:** U1, U2, U3, U4

**Files:**
- Create: `crates/narsor-controller/src/kubernetes/automation_worker.rs`
  (manifest and reconcile)
- Modify: `crates/narsor-controller/src/kubernetes/{mod.rs,manifest.rs,names.rs,client.rs,watch.rs}`
- Modify: `crates/narsor-controller-runtime/src/backend.rs` (a small
  capability for one instance-level worker, separate from task workloads)
- Modify: `deploy/helm/narsor-instance/templates/controller.yaml` (downward
  API: the controller's own Pod name and UID), `rbac-controller.yaml` (only
  if Secret deletion or another verb is missing), `_helpers.tpl` (observer
  `placement: task_image` in the server config)
- Modify: `tests/kind/policies/narsor-admission.yaml` (component value
  for the exact worker name in the create rule and in
  `narsor-controller-delete-guard`; Secret name rules),
  `deploy/site-profiles/rancher-kyverno/manifests/kyverno-policy.yaml`
  (`controller-deletes-only-task-pods`), `docs/operations/cluster-contract.md`
- Test: `tests/integration/kubernetes_adapter.rs` (with `MockCluster`),
  `tests/integration/deploy_manifests.rs`

**Approach:**
- Pod shape: the task Pod shape (non-root, drop ALL, `narsor-task` service
  account without a token, runtime-bundle init container), command
  `narsor-observer-worker` from the bundle, the published image by digest,
  a Pod-owned credential Secret, the observer Secret as a projected volume
  with `optional: true`, a writable in-memory HOME, the backend's default
  task resources, and an owner reference to the controller's Pod.
- Reconcile (every teardown also revokes the credential through U2):
  - no worker wanted → delete the Pod;
  - wanted and none → issue a credential, create (on a failed create,
    revoke and delete what was created);
  - image digest changed → delete the old Pod, wait until it is confirmed
    gone, then issue and create;
  - a Pod whose owner is not the current controller Pod (left by a
    restarted controller) → delete it, wait until it is gone, then create;
  - a Pod that failed, vanished, or is Pending past the backend's start
    timeout → a new incarnation after a backoff that doubles up to a cap;
    the controller reports the exit or pending reason to the server.
  Never two worker Pods at once.
- Task Pods never get the observer Secret or the worker credential; the
  manifest builder for tasks has no path to them.
- Admission: the worker component value is allowed only for the exact
  worker Pod name, in the create rule and both delete guards; only that Pod
  may mount the observer Secret and its credential Secret (exact names).

**Execution note:** start with a `MockCluster` contract test for "never
two worker Pods".

**Patterns to follow:** `manifest::pod()`, the launch Secret, the reader
Pod as a second workload kind; `auto-resume-policy` learning (act on
confirmed loss only).

**Test scenarios:**
- Covers AE1. Given a published image and `placement: task_image`, one
  reconcile creates one worker Pod with the published image digest, the
  bundle init container, the observer Secret and a credential Secret; a
  second reconcile changes nothing.
- Covers AE4. Given a running worker Pod and a newly published image, the
  reconcile deletes the old Pod and creates the new one only after the old
  one is confirmed gone, and revokes the old credential.
- A task Pod manifest built for any task has no volume or env that
  references the observer Secret or a worker credential.
- Edge case: a worker Pod owned by a previous controller Pod is deleted,
  and a new one is created only after it is gone.
- Edge case: a worker Pod still Pending after the start timeout (its
  credential Secret never arrived) is replaced; a worker that exits at
  once is replaced after a growing backoff, and its reason reaches the
  server.
- Edge case: with no worker wanted (no image), an existing worker Pod is
  deleted and none is created.
- Error path: the server refuses to issue a credential (controller
  revoked) → no Pod is created, and the reconcile reports the error.
- Integration: the chart renders the downward-API fields; the admission
  fixture accepts the worker Pod, lets the controller delete it, and
  refuses a task-named Pod that mounts the observer Secret or a worker
  credential Secret.

**Verification:** in the kind smoke test (ignored test, live cluster, with
the enforced policies) an automation that calls a tool from the task image
creates a task, a new publish replaces the worker, and scaling the
controller to 0 removes the worker Pod.

---

### U6. Local Docker: the automation worker container

**Goal:** The local controller in the Docker work mode keeps one worker
container from the published image, with a copy of the existing observer
secrets directory.

**Requirements:** R1, R2, R3, R5, R8, R10

**Dependencies:** U2, U3, U4

**Files:**
- Create: `crates/narsor-controller/src/local/container/automation_worker.rs`
- Modify: `crates/narsor-controller/src/local/container/mod.rs`
- Test: `crates/narsor-controller/src/local/container/tests.rs` (with
  `narsor_docker::docker_fake`), `tests/integration/observers_worker.rs`

**Approach:**
- Same reconcile rules as U5 with containers (revoke on teardown, backoff
  for a worker that exits at once, reusing the runner's glibc and
  architecture recognition): bind-mount the host `narsor-observer-worker`
  and `narsor-cli`, mount a credential file (`0600`) and a `0700` copy of
  `server.observer.secrets_dir`, same hardening as task containers, own
  label value for the worker, the loopback URL from U3.
- The credential file and the secrets copy live in a controller-state
  directory that is never mounted into task containers and never under the
  task secret store; task containers keep getting only `SecretStore`
  copies.
- The controller removes the worker container on a graceful stop; at start
  it removes a worker container left by a previous controller process
  before it creates a new one.

**Patterns to follow:** `ContainerRunners::run_request`, `SecretStore`,
container labels.

**Test scenarios:**
- Covers AE5. With a published image, one worker container is created
  with the host worker and CLI mounted and the image by its id; a second
  reconcile changes nothing.
- Error path: a task container's mounts contain neither the worker
  credential file nor the observer secrets copy; the worker container's
  secret copy contains only the observer secrets directory.
- Error path: a worker container that exits at once with the glibc error
  is replaced after a growing backoff, and the reason reaches the server.
- Edge case: a new published image replaces the worker container; the old
  one is removed first.
- Edge case: on controller stop, the worker container is removed; a
  worker container left by a killed controller is removed at the next
  start before a new one is created.

**Verification:** on a local server in the Docker mode, an automation that
calls a tool from the task image runs, and a task container lists no
automation secret.

---

### U7. Documentation and the follow-up

**Goal:** Every place that describes where scripts run, which tools they
have and how secrets reach them tells the new story.

**Requirements:** R6, R7, R13, R14

**Dependencies:** U3, U5, U6

**Files:**
- Modify: `docs/operations/observer-worker.md`, `docs/user/automations.md`
  (§5 tools: "the tools of the task image"; the missing-image reason; a
  missing tool fails as any error), `docs/operations/instance-chart.md`,
  `docs/user/local-docker.md`, `docs/user/task-image.md`,
  `docs/user/configuration.md`, `docs/operations/gateway.md`,
  `docs/operations/container-images.md`, `docs/dev/components.md`
- Modify: `docs/follow-ups/2026-11-27-observer-worker-outside-server-pod.md`
  (mark the parts this plan replaces and what stays open)
- Test: `tests/integration/docs_links.rs`

**Approach:** follow `docs/dev/writing-docs.md`: one place per topic, a
table of work modes instead of prose, update every old description of
"scripts run in the server container".

**Test expectation:** none beyond the passing `docs_links` test --
documentation only.

**Verification:** a search for the old statements (scripts in the server
container, `insecure_same_user` on the chart) finds no stale text.

---

## System-Wide Impact

- **Interaction graph:** server (placement, credential, scheduler, queue
  view) ↔ controller (reconcile of a new workload) ↔ worker (claim, result)
  ↔ scripts (effects). The gateway is unchanged, but its sleep now also
  removes a Pod through garbage collection.
- **Error propagation:** worker creation, start and pending failures are
  reported by the controller and shown on the queues; runs then wait and are
  not counted.
- **Lost runs:** publish, wake, and every controller Pod restart (chart
  upgrade, crash, eviction; `strategy: Recreate`) replace the worker; the
  runs of the old incarnation end as lost at once (no failure count, hooks
  retried without using an attempt).
- **State lifecycle risks:** two worker incarnations at once would claim
  in parallel. Mitigation: replace only after the old one is confirmed
  gone, and the server accepts only the latest credential.
- **API surface parity:** CLI, TUI and web show the new queue problem.
- **Integration coverage:** the kind smoke test proves garbage collection
  on scale to 0 and a real tool call from the task image.
- **Unchanged invariants:** script contract, run token scope, schedule,
  backoff, hooks and claim stay in the server; runner rights unchanged;
  process mode unchanged.

---

## Risks & Dependencies

| Risk | Mitigation |
| --- | --- |
| A large task image makes the worker slow to start after each publish and wake | Runs wait and are not counted; document the effect |
| Garbage collection does not remove the worker on scale to 0 | Verify in kind (deferred question); fallback: the controller deletes the worker on graceful stop |
| A compromised script reads all automation secrets and the worker credential | Accepted by the user; documented; credential is per incarnation and revoked on every teardown |
| A malicious set component in the task image reads automation secrets | The owner must trust everything in the published image; docs and release notes say so; worker and `narsor-cli` come from the release |
| The worker Pod is outside the site egress policy for task Pods (`narsor-site-task-egress`) | Egress for the worker stays in the follow-up; documented |
| The admission CEL is only a test fixture and has never run against every customer cluster | The controller code is the first barrier; the cluster contract doc shows the new rule |
| Upgrade order: an old controller does not create a worker while the new server stops spawning one | The server spawns its child unless a controller reports an image capability **and** supports the worker (a capability flag in the heartbeat); the chart upgrade updates both |

---

## Documentation / Operational Notes

- Release notes: on platform instances automation scripts move from the
  server container to a worker Pod from the task image. Owners must have a
  published task image with the tools their automations use, and the
  existing `narsor-observer-secrets` Secret keeps working.
- A security review of U2, U4 and U5 before release (learning: credential
  paths in layers).

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-22-automation-tools-in-task-image-requirements.md](../brainstorms/2026-12-22-automation-tools-in-task-image-requirements.md)
- Follow-up: `docs/follow-ups/2026-11-27-observer-worker-outside-server-pod.md`
- Earlier plan (D5): `docs/plans/2026-11-13-002-feat-obserwatory-zrodel-zewnetrznych-plan.md`
