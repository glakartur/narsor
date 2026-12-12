---
title: "refactor: One server, one backend; the controller owns the execution environment"
type: refactor
status: completed
date: 2026-12-12
origin: docs/brainstorms/2026-12-12-one-server-one-backend-requirements.md
---

# refactor: One server, one backend; the controller owns the execution environment

## Summary

Three phases, one PR each. Phase A removes the backend id and backend
selection from new stored data (hashed secret references keep their stored bytes), the protocol, the scheduler and the clients,
adds the server setting `controller: local | external`, and lets a network
server start its own local controller (Docker by default, process only with
consent). Phase B splits the launch spec: the server seals the task
definition, and the controller assembles and seals the execution
environment from its own configuration, with the environment code moved
from `narsor-engine` to `narsor-controller-runtime`; the catalogue backend
file goes. Phase C updates the chart and kind scripts for the
controller-owned environment, `narsor-admin` and the documentation; the
installer and chart changes that Phase A needs ship with Phase A.

---

## Decisions before Phases B and C (2026-12-12)

Phase A (U1–U5, U13) shipped in PR #209. The owner decided the following
before Phases B and C. Where this section and a later section disagree,
this section wins; the affected sections are already edited to match.

- **One backend only, in practice.** The owner runs a trusted server on a
  laptop and a network server on a VM (with the web frontend). Kubernetes
  and the external local controller stay supported and tested, but get no
  migration aids: no `updates.md` steps, no upgrade warnings.
- **No upgrade warnings and no update notes.** An old `backends/` directory
  in the catalogue and removed configuration keys are ignored silently.
  `updates.md` gets no section for this change (R20 and R22 reduced). The
  Phase A removed-keys warning (`legacy::removed_keys_warning`,
  `ParsedFile.removed`, its call in `narsor-server` and its test) is
  removed in Phase B too; the keys stay ignored.
- **Drift only at refresh.** No drift report from the read-only runner
  and no stored drift baseline. `task refresh-env` re-assembles the
  environment at the next start and records "environment refreshed" (with
  the old and new identity and the difference) or "environment unchanged".
  `task show --drift` either shows that last refresh result or is removed;
  pick the smaller change (R14 reduced).
- **Old tasks: as planned.** The R25 compatibility path for specs with a
  server-assembled environment stays as U6 describes, with its follow-up
  document.
- **The Phase A backend record goes completely in U9.** Remove
  `BackendRecord`, `RecordKind`, `ServerController`-based record selection
  (`server_backend`, `CatalogError::NoServerBackend`, the `local.yaml`
  special case, `check_server_backend` at start), the retained
  `IgnoredAny` fields for `trust_scope`/`capabilities`, and the per-call
  catalogue reads of the record on the runner-poll and slot-release paths.
  `SecretReference.backend` keeps its stored bytes for old specs only;
  new references carry no backend.

---

## Problem Frame

See origin: the multi-backend model is unused but shapes every layer, and
the server assembles an execution environment whose shape depends on the
runner kind, so it must know how each controller kind prepares its runners.
This plan carries out the origin's decisions; it adds no product behavior.

---

## Requirements

Carried from origin (R-IDs as in the origin document):

- R1–R5. One controller per server; `controller: local | external`; no backend id, backend selection or default backend; queue, positions and slots per server; lease and enrollment per server; with `external`, tasks queue with the existing "controller offline" reason until one enrolls.
- R6–R9. A network server set to `local` starts its own local controller; Docker is the default there; process needs a consent setting; an external local controller stays with its untrusted-server checks; the workstation trust scope and enrollment consent go.
- R10–R14. The server seals the task definition; the controller assembles the environment of its kind from its own configuration (`runtime.yaml`, profiles, secrets, resources, local workspace folder) for every kind; the runner verifies both parts; an environment that cannot be assembled stops the task at start with a readable problem; refresh-env, drift and environment identity come from the controller.
- R15–R19. No catalogue backend file; task resources in the Kubernetes controller settings; slot and usage-wait periods in the server configuration; no harness allowlist; one Kubernetes Secret keyed by secret name.
- R20–R22. Old backend files and removed keys ignored silently (no warning, see "Decisions before Phases B and C"); old records, specs and events keep working without migration; no `updates.md` section.
- R23–R24. No `fake` backend kind; documentation and architecture decisions updated.

Plan-local requirement:

- R25. Every compatibility path that exists only to read the old spec shape (a server-assembled environment in the spec) is marked in the code as temporary, with the condition for its removal, and listed in a follow-up document.

**Origin acceptance examples:** AE1 (R6, R7), AE2 (R8), AE3 (R5), AE4 (R11, R13), AE5 (R19, R22), AE6 (R20), AE7 (R21).

---

## Scope Boundaries

Carried from origin:

- Several backends in one server, now or later.
- Moving the task definition (workflow, inputs, repositories) to the controller.
- Limiting CPU and memory of local tasks.
- Stronger isolation of the Docker work mode.
- High availability or several owners per server.

Plan-local:

- An external local controller keeps the Docker work mode refused (today's behavior). Allowing it needs its own security review: #198.
- No migration of stored data; no rewrite of old launch specs.

### Deferred to Follow-Up Work

- Removing the old-spec compatibility path (R25): after every task created before Phase B is archived or refreshed; tracked in `docs/follow-ups/2026-12-12-remove-server-assembled-environment.md`.

---

## Context & Research

### Relevant Code and Patterns

- Backend model: `crates/narsor-engine/src/environment/backend.rs` (`BackendRecord`, `TrustScope`, `BackendLimits`, `BackendSecret`), `crates/narsor-engine/src/environment/catalog.rs`, `crates/narsor-controller-runtime/src/backend.rs` (`BackendKind`, `BackendCapabilities`, `TaskResources`), `crates/narsor-protocol/src/identifier.rs` (`BackendId`).
- Orchestration: `crates/narsor-engine/src/orchestration/{model,store,scheduler,position,control_plane,error}.rs`; the lease and schedule paths in `crates/narsor-store/src/paths.rs`; `service/scheduling/{backends,backend_limit,slot_release,usage_resume,auto_resume}.rs`; enrollment and lease in `crates/narsor-engine/src/controller_protocol/{credentials.rs,service/enrollment/,service/lease/}`.
- Launch: `crates/narsor-engine/src/launch.rs` (`CatalogLaunchResolver`, `resources`, `environment`, `require_task_image_secrets`, the `runs_container_images` branches), `crates/narsor-engine/src/environment/resolver.rs`, `service/tasks/{refresh,summary,actions}.rs`; spec types in `crates/narsor-model/src/domain/{task.rs,environment.rs}` (`TaskLaunchSpec`, `ResolvedEnvironment`, `SecretReference`, `GitIdentity`).
- Spec delivery: D82 — `GET /controller/v1/tasks/{id}/launch-spec` and `GET /runner/v1/launch-spec` in `crates/narsor-server/src/controller_protocol/http.rs`, `--launch-digest`; the runner side in `crates/narsor-runner`.
- Protocol and clients: `crates/narsor-protocol/src/controller/{enrollment,lease,control_plane,task/create,task/summary}.rs`, `crates/narsor-api-client/src/api/client.rs`, `src/cli/{remote.rs,mod.rs,task_text.rs}`, `src/tui/task_app/{list.rs,tabs/info.rs,new_task/mod.rs}`, `crates/narsor-web/ui/js/{model.js,app.js,tasklist.js,tabs/info.js,newtask.js}`.
- Server runtime: `crates/narsor-server/src/{runtime.rs,settings.rs,local_controller.rs,bootstrap.rs}`.
- Controllers: `crates/narsor-controller/src/{controller.rs,local.rs}`, `local/{untrusted.rs,container/mod.rs,container/secrets.rs}`, `kubernetes/manifest.rs`; Kubernetes settings in `crates/narsor-shared/src/kubernetes_backend.rs` (`KubernetesBackendConfig`, `REMOVED_SETTINGS`).
- Settings: `crates/narsor-shared/src/config/{settings.rs,scope.rs,file.rs,resolve.rs,legacy.rs,check.rs,local_controller.rs}`.
- Deploy: `src/cli/init.rs`, `deploy/helm/narsor-instance/{values.yaml,templates/,files/catalog-init.sh}`, `crates/narsor-admin/src/commands/doctor.rs`, `crates/narsor-admin/src/cluster/fake.rs`, `deploy/kind/{server.sh,server.yaml,smoke-charts.sh}`, `deploy/kubernetes/controller.yaml`.
- Crate boundary: `narsor-controller` depends on `narsor-controller-runtime`, `narsor-model`, `narsor-protocol`, `narsor-shared`, not on `narsor-engine`.

### Institutional Learnings

- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`: stored records keep no `deny_unknown_fields` and drop a removed key on the next save; hashed data keeps its stored bytes (the `stored_step_images` precedent in `environment.rs`, fixtures in `tests/fixtures/persisted/`); removed CLI flags are tested with `Cli::try_parse_from` (exit 2); the web UI tests run with `node --test crates/narsor-web/ui-tests/*.mjs`, not with `cargo test`.
- Removed configuration keys: D79 ignore-with-warning (`crates/narsor-shared/src/config/legacy.rs`, `REMOVED_FLAT_KEYS`) for the server configuration and the catalogue; D96 refuse-by-name (`REMOVED_SETTINGS`) stays the rule for the Kubernetes controller settings file.
- `docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md`: the external local controller's checks are layered on purpose; keep their regression tests.
- `tests/integration/state_ownership.rs` lists exact source lines; `crates/narsor-server/src/controller_protocol/runner_http/route_invariant.rs` lists every runner route.

### External References

None. The repository has strong local patterns for every part of this work.

---

## Key Technical Decisions

- **Phased delivery, one PR per phase.** Phase A is releasable on its own; Phase B changes the runner and controller protocol and is easier to review alone.
- **No backend id in new data; old data read through ignored fields.** Stored records (`TaskRecord`, `ArchiveRow`, `ControllerRecord`, `EnrollmentRecord`, `BackendLease`) drop `backend_id` and read old files unchanged. Hashed data (`SecretReference.backend`, `.key` inside `ResolvedEnvironment`) keeps its stored bytes through a private retained field, as `stored_step_images` does.
- **One lease and schedule location per server.** The lease and schedule files move from `orchestration/backends/{id}/` to one server-level location. An old directory is ignored; the next controller start takes a new lease. Controller identities stay valid: their stored backend id is ignored. Because an identity enrolled for another backend could now take the one lease, only the lease holder acts on tasks. (The planned start warning for several active identities was removed after Phase A: the owner runs one controller.)
- **`server.controller: local | external`.** A trusted server defaults to `local` and refuses `external`. A network server has no default: it refuses to start without the setting and names it, because an existing VM install (a hand-started controller, today's `server` role) would otherwise start a second controller after the update. The installer writes `local`, the chart writes `external`. It replaces the decision made today by the security mode alone (`runs_local_controller`).
- **The local controller of a network server gets a dedicated loopback listener.** The server opens a listener on `127.0.0.1` with a system-chosen port, serving only the controller and runner routes, and gives its child that URL, whatever `server.bind` and `server.internal.bind` are. The child is therefore trusted by its own checks, and the Docker refusal does not apply to it. The process-mode consent setting lives in the `controller.local` section, so `config show` and the server's pre-start check of the controller section report it.
- **The environment code moves to `narsor-controller-runtime`.** Moves: the profile reader, the reader of `runtime/` and `profiles/`, image resolution, task-image sealing and secret declarations. Stays in `narsor-engine`: definition assembly, the repository registry, workflows and automations. The persistence helpers they share (`write_atomic`, catalogue paths) move to `narsor-shared`. The server keeps the task definition (workflow, inputs, repositories, workspace choice, title, ticket, harness and profile requests by name).
- **Two seals; the server keeps the pinned environment as opaque data.** The server seals the task definition (today's digest, over the spec without the environment). At a task's first start the controller assembles the environment, seals it with its own digest and reports it to the server, which stores it per task generation without interpreting it. Later starts fetch the stored environment, re-check it with the controller's own checks, and re-assemble only after a recorded refresh. The runner verifies the definition digest and the environment digest against the server's record. This keeps D83 (the environment is fixed between starts).
- **Old specs: the stored environment is the pinned environment.** A spec that still carries a server-assembled environment is treated as that task's pinned environment until the owner refreshes it: the controller applies its own checks to it (digest-only images on Kubernetes, the untrusted-server checks of an external local controller), mounts its stored Secret references unchanged, and launches the runner with today's single-digest arguments, which the server serves on the old route for such specs. This path is accepted only for tasks whose records predate Phase B, and is marked as temporary (R25). The server logs at start how many unarchived tasks still use it; that count reaching zero is the removal trigger.
- **Environment failures are task problems at start.** A new controller-to-server report, "environment problem", names what is missing; the server records it as a task event, and the task stops and shows it. A missing key of the Kubernetes task Secret is found by the runner, not the controller: the Secret is mounted with optional items, the runner checks every declared secret before work and reports the missing one. The controller keeps no right to read Secrets.
- **Refresh-env is asynchronous.** `task refresh-env` answers "requested" and marks the pinned environment for re-assembly; at the next start the controller re-assembles it and the server records an "environment refreshed" or "environment unchanged" event with the identities and the difference. This event is the only drift report.
- **Removed keys:** `server.defaults.backend` and `server.bootstrap_enrollment.backend` are ignored silently; the catalogue's `backends/` directory is ignored silently. The Kubernetes controller settings only gain keys in this change (task resources); its existing refuse-by-name list is unchanged.
- **Phase A keeps one backend record.** Until U9, the server still assembles the environment from a catalogue backend record, chosen without an id: with `controller: local` the built-in local record (or `backends/local.yaml` when present); with `external` the single file in `backends/`, and the server refuses to start when there are none or several. The record's kind is the stand-in for "runs container images" until U7.
- **Untrusted-server checks cover environment assembly.** An external local controller with a remote control plane resolves only profiles and secrets present in its own configuration and token store, never user credentials, and applies its existing checks to every environment it starts.
- **`BackendKind`, `BackendCapabilities` and the `kind()` / `capabilities()` trait methods are removed.** Only `runs_container_images()` used the kind, and that decision moves into the controllers. The fake adapter of the contract tests stays as an `ExecutionBackend` implementation.

---

## Open Questions

### Resolved During Planning

- Server knowledge of the runner kind: none needed once the controller assembles the environment (Phase A uses the single backend record, see Key Technical Decisions).
- Where the pinned environment lives: on the server, as opaque data per task generation, reported by the controller.
- A missing Kubernetes task-Secret key: found and reported by the runner; the controller does not read Secrets.
- Tasks before a controller enrolls (`external`): queued with the existing "controller offline" reason (the wording the owner sees).
- Old specs: used as stored until refreshed; the compatibility path is temporary and tracked (R25).
- External local controller and Docker: stays refused (Scope Boundaries).
- `fake` kind: removed; the fake adapter stays.

### Deferred to Implementation

- The exact transport of the controller-assembled environment to the runner (launch Secret key, workload file) and of its digest: follows the existing launch material of each controller kind.
- The server-level path names for the lease and schedule files.
- The name of the task Secret on Kubernetes and whether the chart seeds it empty.
- Whether `TaskLaunchSpec.resources` stays in the definition as an optional owner request or leaves the spec: depends on what the create request carries today.
- Wording of warnings and problems.

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for review, not implementation specification. The implementing agent should treat it as context, not code to reproduce.*

```mermaid
sequenceDiagram
    participant O as owner (CLI, TUI, web)
    participant S as narsor-server
    participant C as controller (local or kubernetes)
    participant R as runner
    O->>S: task create (workflow, inputs, repositories, profile/harness by name)
    S->>S: assemble + seal task definition (definition digest)
    C->>S: poll: start task (task id, generation, definition digest)
    C->>S: GET task definition
    C->>C: assemble environment of its kind from its own config<br/>(runtime.yaml, profiles, secrets, resources, local folder)
    alt environment cannot be assembled
        C->>S: report problem (names what is missing)
    else assembled
        C->>C: seal environment (environment digest)
        C->>R: start with both digests + environment material
        R->>S: GET task definition, verify definition digest
        R->>R: verify environment digest
    end
```

Phase dependency graph:

```mermaid
flowchart LR
    U1 --> U2 --> U3
    U2 --> U4 --> U5
    U4 --> U13
    U5 --> U13
    U3 --> U6
    U6 --> U7 --> U8
    U7 --> U9
    U7 --> U11
    U8 --> U10
    U9 --> U10
    U13 --> U10
    U10 --> U12
    U11 --> U12
```

---

## Implementation Units

### Phase A — one backend

### U1. Persisted fixtures of the old shapes

**Goal:** Capture, with the current code, the stored shapes that carry a backend id or a server-assembled environment, before any field changes.

**Requirements:** R21

**Dependencies:** None

**Files:**
- Create: `tests/fixtures/persisted/` — a task record, an archive row, a controller record, an enrollment record, a lease, and launch specs with non-empty local and Kubernetes `SecretReference`s and a `GitIdentity` credential.
- Test: `tests/integration/launch_spec_contract.rs`, a new `tests/integration/backend_removal_compat.rs`

**Approach:**
- Generate fixtures from the base commit, one per historic value shape (the `step_images` defect passed only because its fixture was empty).
- Tests load each fixture with today's code and assert the stored digest and environment identity verify; they keep passing through every later unit.

**Execution note:** Characterization first: these tests must pass before U2 changes any type.

**Patterns to follow:** `tests/fixtures/persisted/launch_spec_with_step_images_before_removal.json` and its tests.

**Test scenarios:**
- Happy path: each fixture loads and its digest verifies.
- Edge case: a Kubernetes spec with two secret references from two Secrets verifies byte for byte after a load-save round trip.

**Verification:** The fixtures exist and the tests pass on the base code.

### U2. Remove the backend id from the engine core

**Goal:** One queue, one lease and one enrollment scope per server; no backend id in new data.

**Requirements:** R1, R3, R4, R5, R21, R23

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-engine/src/orchestration/{model,store,scheduler,position,control_plane,error}.rs`, `crates/narsor-engine/src/controller_protocol/{credentials.rs,error.rs}`, `crates/narsor-engine/src/controller_protocol/service/{enrollment/,lease/,scheduling/}`, `crates/narsor-store/src/paths.rs`, `crates/narsor-protocol/src/identifier.rs`, `crates/narsor-controller-runtime/src/{backend.rs,controller.rs,testkit.rs}`, `crates/narsor-model/src/domain/{task.rs,environment.rs}`
- Test: `tests/integration/{orchestration.rs,backend_removal_compat.rs,backend_contract.rs}`, `tests/integration/backend_contract_support/fake.rs`, `tests/integration/state_ownership.rs`

**Approach:**
- Remove `backend_id` from `TaskAssignment`, `NewTask`, `ArchiveRow`, `ControllerIdentity`/`ControllerRecord`/`EnrollmentRecord`, `LeaseToken`/`BackendLease`; old files still load (no `deny_unknown_fields`) and the next save drops the key.
- `SecretReference.backend` and `.key` keep their stored bytes through a retained private field. New references written in Phase A carry the id of the single backend record that Phase A uses (see Key Technical Decisions), until U7 replaces secret resolution.
- Remove `WrongBackend`, `BackendOrder`, `migrate_backend`, `lock_schedule(backend_id)`, `DefaultBackendSelection`; the scheduler and positions become per server.
- Keep `QueueReason::BackendUnknown` readable in stored events (alias or `#[serde(other)]`), and stop producing it.
- Remove `BackendKind`, `BackendCapabilities` and the `kind()`/`capabilities()` methods of `ExecutionBackend`; the launch resolver keeps a local stand-in for "runs container images" until U7 removes the need.

**Patterns to follow:** `TaskRecord.legacy_rank`/`legacy_priority`, `BackendLimits.retired_max_concurrent_tasks`.

**Test scenarios:**
- Covers AE7. Integration: tasks loaded from U1 fixtures are listed, admitted, resumed and archived.
- Happy path: two tasks share one queue and one slot budget; `task move` reorders them.
- Edge case: an old `orchestration/backends/k8s/lease.json` exists; a controller start takes the new server lease and the old file is ignored.
- Error path: a second controller identity is fenced by the lease holder, as before.
- Integration: an enrolled controller identity from a fixture (with a backend id) still authenticates.
- Edge case: two active controller identities at server start produce one warning that names both.
- Happy path (Phase A record): `controller: local` uses the built-in record; `external` with one `backends/k8s.yaml` uses it; `external` with two files refuses to start and names them.

**Verification:** No production code reads or writes a backend id outside the retained `SecretReference` bytes and the Phase A backend record; all integration suites pass.

### U3. Remove backend selection from the protocol, API and clients

**Goal:** Owners never see or choose a backend.

**Requirements:** R2, R5

**Dependencies:** U2

**Files:**
- Modify: `crates/narsor-protocol/src/controller/{enrollment.rs,lease.rs,control_plane.rs,task/create.rs,task/summary.rs}`, `crates/narsor-protocol/src/internal.rs`, `crates/narsor-server/src/controller_protocol/http.rs`, `crates/narsor-api-client/src/api/client.rs`, `src/cli/{remote.rs,mod.rs,task_text.rs}`, `src/tui/task_app/{list.rs,tabs/info.rs,new_task/mod.rs}`, `crates/narsor-web/ui/js/{model.js,app.js,tasklist.js,tabs/info.js,newtask.js}`, `deploy/kind/smoke-charts.sh`
- Test: `tests/integration/{cli_execution_reads.rs,tui_*.rs}`, `crates/narsor-web/ui-tests/{model.test.mjs,store.test.mjs}`, CLI parse tests in `src/cli/`

**Approach:**
- Remove `/control/v1/default-backend` and `/control/v1/backends/{id}/limit`; the enrollment route becomes `/control/v1/enrollments`; the slot limit route becomes server-level.
- `CreateTaskRequest` no longer has `backend_id`; a request that still sends it is refused (`deny_unknown_fields`) with a clear message.
- `TaskSummary` drops `backend_id`; old clients must be upgraded with the server.
- Remove `narsor-cli backend`, `task create --backend` and the `<backend>` argument of `controller enroll-code`.
- TUI and web: remove the backend column, info row and per-backend slot grouping.

**Patterns to follow:** earlier field removals listed in the serde convention learning.

**Test scenarios:**
- Error path: `Cli::try_parse_from(["narsor-cli","task","create","--backend","k8s",…])` exits with code 2; same for `narsor-cli backend default`.
- Error path: a create request with `backend_id` gets a 400 that names the field.
- Happy path: `controller enroll-code` without a backend creates a code; `controller list` shows the holder.
- Happy path: the task list in the TUI and the web shows one queue with the `slots N/M` counter.
- Integration: the web UI tests pass with `node --test`.

**Verification:** `grep` finds no backend id in the protocol crate, CLI, TUI or web UI except retained compatibility.

### U4. `server.controller` and the local controller of a network server

**Goal:** The server starts its own local controller whenever `controller: local`, in both modes; Docker is the default in network mode; process needs consent.

**Requirements:** R1, R6, R7, R8, R20

**Dependencies:** U2

**Files:**
- Modify: `crates/narsor-shared/src/config/{settings.rs,scope.rs,file.rs,resolve.rs,legacy.rs,local_controller.rs}`, `crates/narsor-server/src/{runtime.rs,settings.rs,local_controller.rs,bootstrap.rs}`, `crates/narsor-controller/src/local.rs`
- Test: `tests/integration/{server_config.rs,bootstrap_enrollment.rs}`, unit tests in `crates/narsor-shared/src/config/`

**Approach:**
- New settings: `server.controller` (`local` default, `external`) and a process-mode consent in the `controller.local` section; add them to `SettingKey::ALL` and the scopes.
- Remove `server.defaults.backend` and `server.bootstrap_enrollment.backend`; list them as removed-and-ignored keys with a warning that names the replacement.
- `runs_local_controller` follows `server.controller`; a trusted server defaults to `local` and refuses `external`; a network server refuses to start without the setting.
- In network mode with `local`, the server opens a dedicated `127.0.0.1` listener (system-chosen port, controller and runner routes only) for its child, and the default work mode is Docker; process without consent refuses start.
- A `controller.local` setting for allowed local workspace roots, defaulting to `server.local_workspace_roots` for a child controller (used from U7).
- Remove `refuse_declared_local_backend`, `ensure_local_backend`, `without_builtin_local` and the default-backend warning.

**Patterns to follow:** D79 legacy keys in `config/legacy.rs`; `worker_url()` in `runtime.rs`; the pre-start controller check in `settings.rs`.

**Test scenarios:**
- Covers AE1. Integration: a network server with `controller: local` and no work-mode setting starts a local controller in Docker mode (fake Docker transport) and runs a task.
- Covers AE2. Error path: network + `controller: local` + `mode: process` without consent refuses to start and names the consent setting; with consent it starts and logs one warning.
- Covers AE3. Integration: `controller: external` with no enrolled controller queues a created task with "controller offline"; after enrollment it starts.
- Edge case: a configuration file with `server.defaults.backend` starts with one warning naming the removed key.
- Error path: a trusted server with `controller: external` refuses to start.
- Error path: a network server without `server.controller` refuses to start and names the setting.
- Edge case: `server.internal.bind` is a non-loopback IP and `server.bind` a specific IP; the child still gets a loopback URL and a Docker task starts.

**Verification:** `narsor-cli config show` lists both new settings with their sources.

### U5. Remove the workstation trust scope; keep the external local controller

**Goal:** An external local controller enrolls without a trust scope or consent flag and keeps its untrusted-server checks.

**Requirements:** R9

**Dependencies:** U4

**Files:**
- Modify: `crates/narsor-engine/src/environment/backend.rs` (`TrustScope`), `crates/narsor-engine/src/controller_protocol/service/enrollment/codes.rs`, `crates/narsor-protocol/src/controller/enrollment.rs` (`accept_workstation_risk`), `src/cli/remote.rs`, `crates/narsor-controller/src/{local.rs,local/untrusted.rs}`
- Test: `crates/narsor-controller/src/local/untrusted.rs` tests, `tests/integration/` local controller suites, CLI parse tests

**Approach:**
- Remove the consent check at enrollment and the `--accept-workstation-risk` flag; the external local controller still prints its warning at start.
- Keep `check_transport`, `untrusted_check`, `withhold_user_credentials`, the pinned-credential git access and the Docker refusal for a remote control plane unchanged.

**Patterns to follow:** the regression tests named in the untrusted-control-plane learning.

**Test scenarios:**
- Error path: `controller enroll-code --accept-workstation-risk` exits with code 2.
- Happy path: an external local controller with a remote (non-loopback, fake) control plane enrolls and applies its untrusted checks.
- Error path: the same controller with `mode: docker` refuses to start, as today.

**Verification:** All untrusted-control-plane regression tests pass unchanged.

### U13. Installer and chart for Phase A

**Goal:** Phase A stays installable: the installer and the chart write `server.controller` and no backend selection.

**Requirements:** R1, R6, R7, R8, R9, R20

**Dependencies:** U4, U5

**Files:**
- Modify: `src/cli/init.rs`, `deploy/helm/narsor-instance/templates/{_helpers.tpl,server.yaml}`, `deploy/helm/narsor-instance/values.yaml` (`bootstrapEnrollment.backend`)
- Test: `src/cli/init.rs` unit tests

**Approach:**
- Installer `server` role: drop `--backend-id` and the workstation backend file and command; write `server.controller: local` and the Docker work mode; process mode only with an explicit installer option that writes the consent with a risk comment.
- Chart: drop `defaults.backend` and `bootstrap_enrollment.backend`; write `server.controller: external`.

**Test scenarios:**
- Happy path: `narsor-cli init --role server --non-interactive …` writes `controller: local` and the Docker work mode and no backend file.
- Error path: the removed `--backend-id` option is refused with a message.
- Happy path: the installer option for process mode writes the consent and its comment.
- Happy path: the rendered chart sets `controller: external` and has no default backend.

**Verification:** A fresh `server` install starts and runs a Docker task; a fresh chart install enrolls its controller.

### Phase B — the controller owns the execution environment

### U6. Split the launch spec into a sealed definition and an environment

**Goal:** The server seals only the task definition; the spec types and the runner verify two parts.

**Requirements:** R10, R12, R21, R25

**Dependencies:** U3 (both change the controller and runner routes)

**Files:**
- Modify: `crates/narsor-model/src/domain/{task.rs,environment.rs}`, `crates/narsor-protocol/src/launch.rs`, `crates/narsor-engine/src/launch.rs`, `crates/narsor-server/src/controller_protocol/http.rs`, `crates/narsor-runner/src/` (launch-spec fetch and verification), `crates/narsor-controller-runtime/src/` (launch material)
- Create: `docs/follow-ups/2026-12-12-remove-server-assembled-environment.md`
- Test: `tests/integration/{launch_spec_contract.rs,backend_removal_compat.rs}`, `crates/narsor-server/src/controller_protocol/runner_http/route_invariant.rs`

**Approach:**
- New specs carry no `environment` and no backend-derived data; the definition digest covers the definition only. Old specs keep their stored environment and digest (U1 fixtures).
- New controller routes: report a sealed environment for a task generation, fetch the pinned environment, report an environment problem. The server stores the environment as opaque data and records problems as task events.
- The controller passes the runner the definition digest and the environment digest; the runner fetches the definition from the server, reads the environment from the launch material, and refuses a mismatch with either digest in the server's record.
- Old specs: the server serves today's full spec on the old runner route, and the controller launches the runner with today's single-digest arguments; accepted only for task records that predate Phase B. The server logs the count of unarchived tasks on this path at start.
- Every code path that reads a stored server-assembled environment carries a marker comment naming R25 and the follow-up file, with the removal condition: every task created before Phase B is archived or refreshed.
- The route invariant table stays complete; no runner route changes the definition.

**Execution note:** Start with failing contract tests for the two digests and for an old spec.

**Patterns to follow:** D82 digest verification; `stored_step_images` retained bytes.

**Test scenarios:**
- Happy path: a new task's runner verifies both digests and starts.
- Error path: a tampered environment (changed image) fails the environment digest; the runner reports `launch_spec_invalid` and initializes nothing.
- Covers AE7. Integration: an old Kubernetes spec (U1 fixture) starts through the old single-digest runner protocol with its stored environment and Secret references.
- Error path: a new task whose spec carries an environment is refused.
- Happy path: a second start of a task reuses the pinned environment even though `runtime.yaml` changed.
- Integration: the route invariant tests pass with the changed routes.

**Verification:** The follow-up document exists and every compatibility path names it.

### U7. Environment assembly in the controllers

**Goal:** Each controller kind assembles the environment of its kind from its own configuration; the server no longer reads `runtime.yaml`, profiles or local folders.

**Requirements:** R11, R13, R16, R19

**Dependencies:** U6

**Files:**
- Modify: `crates/narsor-shared/src/` (persistence helpers moved from `narsor-engine`)
- Create: an `environment` module in `crates/narsor-controller-runtime/src/` (runtime catalogue, profiles, image resolution, task-image sealing, secret declarations), moved from `crates/narsor-engine/src/{environment/,launch.rs}`
- Modify: `crates/narsor-controller/src/{local.rs,local/container/mod.rs,local/container/secrets.rs,kubernetes/manifest.rs,controller.rs}`, `crates/narsor-shared/src/kubernetes_backend.rs` (resources, task Secret name), `crates/narsor-engine/src/launch.rs` (keeps definition only)
- Test: `tests/integration/{environment.rs,environment_support/mod.rs,kubernetes_adapter.rs,backend_contract.rs}`, `tests/integration/backend_contract_support/local_docker.rs`

**Approach:**
- Local controller: reads `runtime.yaml` and profiles from its configured catalogue directory (default: the server's catalogue for a child controller), seals the task image definition, resolves secrets from the token store, and checks a local folder workspace against its allowed roots (U4 setting) and reads it. With a remote control plane, it resolves only profiles and secrets present in its own configuration and token store, and keeps its untrusted-server checks on every environment.
- Kubernetes controller: reads `runtime.yaml` and `profile-<id>.yaml` from the `narsor-catalog` ConfigMap mounted read-only (flat key layout, as the ConfigMap holds it), requires images by digest and the runtime bundle, takes task resources from its settings, and mounts the declared keys of one task Secret as optional items; the runner reports a missing key.
- Secrets: declared once with name and delivery in `runtime.yaml` or a profile; profile secret entries gain a delivery; the repository `git_credential` keeps a name and is delivered for git only.
- An environment that cannot be assembled is sent as an environment problem (U6 route) that names the missing item.

**Patterns to follow:** today's `CatalogLaunchResolver` helpers (moved, not rewritten); `SecretStore::copy_into`; projected Secret volume in `manifest.rs`.

**Test scenarios:**
- Covers AE4. Error path: Kubernetes `runtime.yaml` names an image without a digest; the task stops with a problem naming the image; after the fix a start succeeds.
- Covers AE5. Happy path: a profile declares `github-token` with `env: GH_TOKEN`; the Pod mounts only that key of the task Secret and the runner sets the variable.
- Covers AE5. Error path: the key is missing in the task Secret; the task stops with a problem naming the secret and the Secret.
- Happy path: a local Docker task builds its image from the sealed definition and gets its token-store secrets.
- Edge case: a local folder workspace outside the controller's allowed roots is refused with a problem.
- Error path: an external local controller with a remote control plane receives a definition that names a profile absent from its configuration; the task stops with a problem and no token-store secret is delivered.

**Verification:** `narsor-engine` has no dependency on the runtime catalogue or profiles for new tasks.

### U8. Refresh-env, drift and environment identity from the controller

**Goal:** The controller re-assembles and reports; the server records and shows.

**Requirements:** R14

**Dependencies:** U7

**Files:**
- Modify: `crates/narsor-engine/src/controller_protocol/service/tasks/{refresh.rs,summary.rs,actions.rs}`, `crates/narsor-protocol/src/controller/` (refresh command, identity and drift report), `crates/narsor-controller/src/`, `src/cli/task_text.rs`, `src/tui/task_app/tabs/info.rs`, `crates/narsor-web/ui/js/tabs/info.js`
- Test: `tests/integration/refresh_environment.rs`

**Approach:**
- `task refresh-env` answers "requested" and marks the pinned environment for re-assembly; at the next start the controller assembles it again and the server records an "environment refreshed" or "environment unchanged" event.
- No separate drift report: the refresh event is the drift report. `task show --drift` shows the last refresh result or is removed (smaller change wins); remove the server-side drift computation it replaces.

**Test scenarios:**
- Happy path: change `runtime.yaml`, refresh a stopped task, resume it: the new environment is used and an event records the old and new identity.
- Edge case: refresh with no change records an "environment unchanged" event at the next start and keeps the identity.
- Error path: refresh of a running task is refused, as today.

**Verification:** The server code has no catalogue read in the refresh path.

### U9. Remove the catalogue backend file and move its settings

**Goal:** No `backends/` in the catalogue; periods in the server configuration; no harness allowlist.

**Requirements:** R15, R17, R18, R20

**Dependencies:** U7

**Files:**
- Modify: `crates/narsor-engine/src/environment/{backend.rs,catalog.rs,mod.rs,resolver.rs}` (delete `BackendRecord` and the catalogue backend loading), `crates/narsor-engine/src/controller_protocol/service/scheduling/{slot_release.rs,usage_resume.rs}`, `crates/narsor-shared/src/config/settings.rs`, `crates/narsor-store/src/paths.rs` (`BACKENDS_DIR`)
- Test: `tests/integration/{environment.rs,orchestration.rs,server_config.rs}`

**Approach:**
- Slot-release and usage-wait periods become `server.*` settings with today's defaults and limits (1–86400), read at every decision as today.
- A catalogue with a `backends/` directory starts and ignores it silently.
- Remove the harness allowlist and its refusal.
- Remove the Phase A backend record and its selection completely (see "Decisions before Phases B and C"), and the Phase A removed-keys warning.

**Test scenarios:**
- Covers AE6. Edge case: a catalogue with `backends/k8s.yaml` starts and ignores it.
- Happy path: a non-default slot grace period set in the server configuration is used by the slot release policy.
- Error path: a period of 0 is refused by the configuration check with the setting's name.
- Happy path: a task that requests a harness the removed allowlist would have refused is accepted and starts.

**Verification:** `grep` finds no `BackendRecord` in the workspace.

### Phase C — deployment and documentation

**Phase C state after PR #211 (2026-12-12).** Phase B already delivered
part of Phase C; these facts shape U10–U12:

- `KubernetesBackendConfig` (`crates/narsor-shared/src/kubernetes_backend.rs`)
  has `catalog_dir` (default `/etc/narsor/catalog`), `task_secret`
  (default `narsor-task-secrets`), `default_task_resources` and
  `max_task_resources`. The Kubernetes controller reads `runtime.yaml` and
  `profile-<id>.yaml` from `catalog_dir` (flat layout). Task Pods mount the
  task Secret with optional items, so a missing Secret is a runner report,
  not a Pod that never starts.
- `narsor-admin doctor` already takes the largest task from `backend.yaml`
  (`largest_task`). U11 has no code left; its documentation moves to U12.
- The chart and the kind manifests still seed a catalogue `backend-<id>.yaml`
  that the server now ignores, so `backend.maxConcurrentTasks`,
  `defaultResources` and `maxResources` have no effect today, and the
  controller Deployments do not mount the catalogue.

### U10. Chart, kind and manifests for the controller-owned environment

**Goal:** The chart and the Kubernetes paths deliver the Phase B configuration.

**Requirements:** R16, R17, R19, R20

**Dependencies:** U8, U9, U13

**Files:**
- Modify: `deploy/helm/narsor-instance/{values.yaml,templates/catalog.yaml,templates/controller.yaml,templates/_helpers.tpl,files/catalog-init.sh}`, `deploy/kind/{server.sh,server.yaml}`, `deploy/kubernetes/controller.yaml`, `deploy/site-profiles/*/admin.yaml` (comments only, if they name removed values)
- Test: `tests/integration/deploy_manifests.rs`; `deploy/kind/smoke-charts.sh` (operator-run)

**Approach:**
- Chart values keep the `backend:` key (it describes the controller's
  `backend.yaml`, and the site profiles set it); `backend.id` and
  `backend.harnesses` go; `backend.taskSecret` is new (default
  `narsor-task-secrets`). An old values file with `id` or `harnesses`
  still renders: Helm ignores unknown values.
- `backend.maxConcurrentTasks` goes to the server configuration as
  `server.max_concurrent_tasks` (`_helpers.tpl`); `defaultResources` and
  `maxResources` go to the seeded `backend.yaml` as
  `default_task_resources` and `max_task_resources`; `task_secret` too.
- The seeded catalogue drops `backend-<id>.yaml`; `runtime.yaml` and
  `profile-default.yaml` stay (the controller reads them; the server copy
  is harmless).
- Controller Deployment (chart and `deploy/kubernetes/controller.yaml`):
  mount `narsor-catalog` read-only at `/etc/narsor/catalog` (the default
  `catalog_dir`) and move the controller ConfigMap to
  `/etc/narsor/controller` (`NARSOR_KUBERNETES_CONFIG` follows). A volume
  mounted inside the read-only ConfigMap mount at `/etc/narsor` needs a
  mount point in a read-only volume, which container runtimes refuse;
  sibling mounts avoid that and keep the default, so a user-owned
  `backend.yaml` seeded before this change needs no edit. ConfigMap volume
  updates reach the controller without a restart (no `subPath`).
- The chart does not create the task Secret: the mount is optional, and the
  owner creates `narsor-task-secrets` with the keys the profiles declare
  (documented in U12).
- `catalog-init.sh` (chart and the copy in `deploy/kind/server.yaml`)
  ignores a `backend-*` key silently and no longer creates `backends/`.
- kind: `deploy/kind/server.sh` writes no `backend-k8s.yaml`; the kind
  server configuration sets `max_concurrent_tasks: 2`; the lease message
  names no backend.

**Test scenarios:**
- Happy path: `deploy/kubernetes/controller.yaml` — its `backend.yaml`
  parses as `KubernetesBackendConfig` without problems, the Deployment
  mounts the ConfigMap `narsor-catalog` at that config's `catalog_dir`, and
  `NARSOR_KUBERNETES_CONFIG` names a file inside the mount of the
  controller ConfigMap.
- Happy path (operator, `smoke-charts.sh`): the rendered chart contains no
  backend id or `backend-` catalogue key, mounts the catalogue into the
  controller and sets task resources in `backend.yaml` and
  `max_concurrent_tasks` in the server configuration.

**Verification:** No file under `deploy/` writes a catalogue `backend-*`
key; the kind smoke test passes on a fresh cluster (operator step).

### U11. `narsor-admin`

**Goal:** `doctor` reads the largest task from the controller settings.

**Requirements:** R16

**Dependencies:** U7

**Status:** Delivered in Phase B (`largest_task` in
`crates/narsor-admin/src/commands/doctor.rs` reads `backend.yaml`). Phase C
only corrects the `narsor-admin` documentation (U12), which still names the
catalogue's `limits.max_resources`.

**Test expectation:** none -- existing tests in
`crates/narsor-admin/src/commands/tests.rs` cover it.

**Verification:** `narsor-admin` reads no catalogue backend key.

### U12. Documentation and architecture decisions

**Goal:** The documentation describes the new setups and the split of responsibility.

**Requirements:** R24 (R22 dropped)

**Dependencies:** U10, U11

**Files:**
- Modify: `docs/install/{README.md,server.md,kubernetes.md}`, `docs/operations/{server.md,instance-chart.md,narsor-admin.md,cluster-contract.md}`, `docs/user/{catalogue.md,tasks.md,cli.md,configuration.md,kubernetes.md,local-docker.md,agents.md,tui.md,connecting.md}`, `docs/dev/{architecture.md,components.md}`, `docs/README.md`

**Approach:**
- Remove the mixed-backend paragraph, "a computer as a backend" as a
  second backend, the catalogue `backends/` sections and `--backend`;
  describe `server.controller`, the Docker default, the consent and the
  external controller (one controller per server).
- The catalogue guide: the server keeps workflows, automations, queues and
  repositories; the controller assembles the environment from
  `runtime.yaml` and profiles (its own catalogue directory, or the
  `narsor-catalog` ConfigMap on Kubernetes); task secrets are declared by
  name in `runtime.yaml` or a profile and come from the token store
  (local) or the task Secret (Kubernetes); environment problems appear at
  start, not at `task create`.
- Chart and Kubernetes guides: the values table from U10, the `backend.yaml`
  keys (`catalog_dir`, `task_secret`, task resources), and how to create the
  task Secret.
- Keep the word "backend" where it names the controller's settings file
  `backend.yaml` or a kind of controller in general prose; remove it where
  it means a registered backend with an id.
- No `updates.md` section (owner decision); describe the current setups only, not the upgrade.
- Amend D65, D68, D81, D82, D83, D84 and D96 in `docs/dev/architecture.md`, and add a decision row for this change.

**Test expectation:** none -- documentation; every relative link in the changed documents must resolve (checked with a small link check over `docs/`).

**Verification:** No document mentions a backend id, `--backend` or the catalogue backend file except history (`docs/plans/`, `docs/brainstorms/`, `docs/operations/updates.md` past sections, architecture decision history).

---

## System-Wide Impact

- **Interaction graph:** owner API, controller protocol, runner protocol, scheduler, observer gates (unchanged: they read the definition), conductor (unchanged), TUI, web UI, CLI, installer, chart, `narsor-admin`.
- **Error propagation:** environment failures move from a refused `task create` to a workload problem at start; the task shows it and can be started again.
- **State lifecycle risks:** old lease and schedule directories are ignored, not deleted; old specs keep verifying; a running Phase-A task resumed after Phase B uses its stored environment.
- **API surface parity:** CLI, TUI and web drop the backend together; old clients break on `TaskSummary` and must be upgraded with the server.
- **Integration coverage:** two-digest verification across server, controller and runner; Docker mode under a network server; Kubernetes Secret mounting.
- **Unchanged invariants:** a runner cannot change its definition or environment (D96); the external local controller's untrusted-server checks; observer gates read the pinned definition.

---

## Risks & Dependencies

| Risk | Mitigation |
|------|------------|
| Old launch specs stop verifying after a type change | U1 fixtures with non-empty secret references; retained bytes for hashed fields |
| Environment errors surface later than before | Problems name the missing item; documented in the catalogue guide |
| Existing Kubernetes instances lose task secrets | Not used by the owner; the problem names the missing key and the Secret |
| The Docker work mode under a network server meets an untested path | Contract tests with the fake Docker transport; loopback URL for the child |
| Old clients against the new server | All binaries upgrade together |
| Security of removing the workstation consent | The external controller's checks stay; review the enrollment change with a security specialist |
| An old controller identity takes the one server lease | Not relevant: the owner runs one controller; only the lease holder acts on tasks |
| A hostile server dictates an environment through the old-spec path | Path limited to pre-Phase-B tasks; the controller's own checks apply to stored environments |

---

## Phased Delivery

- **Phase A (U1–U5, U13), PR 1:** one backend, `server.controller`, network-server local controller, no workstation scope, installer and chart. Releasable alone; the server still assembles the environment from the single backend record.
- **Phase B (U6–U9), PR 2:** spec split, environment in controllers, refresh (the only drift report) from the controller, catalogue backend file and the Phase A backend record removed.
- **Phase C (U10–U12), PR 3:** chart and kind for the controller-owned environment, `narsor-admin`, documentation.

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-12-one-server-one-backend-requirements.md](../brainstorms/2026-12-12-one-server-one-backend-requirements.md)
- Learnings: `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`, `docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md`
- Decisions: D65, D68, D79, D81, D82, D83, D84, D96 in `docs/dev/architecture.md`
- Related PRs: #196 (cluster contract, launch-definition invariant), #197 (documentation restructuring)
