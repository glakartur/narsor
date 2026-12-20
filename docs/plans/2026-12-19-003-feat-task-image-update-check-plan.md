---
title: "feat: Check the task image for updates on the user's computer and publish it through the server"
type: feat
status: completed
date: 2026-12-19
origin: docs/brainstorms/2026-12-19-task-image-update-check-requirements.md
---

# feat: Check the task image for updates on the user's computer and publish it through the server

## Summary

A one-shot `narsor-controller local image check|build` runs on the user's
computer. It compares the `version` outputs, the base digest and the script
texts with the **published record** of the instance, and writes the result
to one shared state file. The CLI, the TUI and the local `narsor-web` start
it, show the proposal and publish the result through a new owner API. The
controller of the instance reads the published record instead of
`runtime.yaml`. It reports what image it can run, so clients know whether to
publish a local image, push to a registry, or publish nothing. The
Kubernetes controller gets the runtime bundle from its Deployment
environment, which `narsor-admin` and the manifests set from the Narsor
version.

---

## Problem Frame

Today the local Docker controller rebuilds the task image by itself without
the user knowing. On Kubernetes nothing is checked, and publishing takes
`narsor-cli image build --push` plus a `kubectl` edit of the catalog
ConfigMap. The bundle in that ConfigMap is seeded once and goes stale after
every Narsor upgrade. See origin:
`docs/brainstorms/2026-12-19-task-image-update-check-requirements.md`.

---

## Assumptions

*This plan was written without synchronous user confirmation. The items
below are agent inferences that fill gaps in the input. They are bets that
must be reviewed before or during implementation.*

- **The frontend publishes, the controller builds.** The one-shot controller
  runs the scripts, builds and pushes, then writes the result (the record to
  publish) to the state file. The frontend that started it sends that record
  with the owner API client it already holds. This keeps the user's sign-in
  token out of `narsor-controller`. Only one function in
  `narsor-api-client` does the publication, so no logic is copied (R2). F1
  says that A2 publishes. This is the one deviation from it. A build that the
  user confirmed but that was not published (for example, the TUI quit) is
  published at the next frontend start, unless its baseline is stale
  (KTD10).
- **The registry prefix and the image user of the first registry build**:
  the prefix comes from `--push <prefix>` or the setting
  `client.image.registry` (the TUI and the web have no flag, so they need
  the setting). The UID:GID comes from the controller's capability report
  (KTD2). Later builds reuse the prefix recorded in the state file. An
  explicit `--push` overrides it and is recorded. A prefix with embedded
  credentials (`user:pass@`) is refused.
- **The task image definition** stays at `{catalog}/runtime/runtime.yaml` of
  the local catalog (`controller.local.catalog`, otherwise `catalog_dir`).
  `--runtime FILE` overrides it in the CLI.
- **`bundle:` and `built:` in a local `runtime.yaml` are refused** with a
  message that names the key and says to delete it. There is no silent
  ignore, which follows the schema-v1 removal precedent.
- **The setting rename:** `controller.local.docker.update_interval` is
  replaced by `client.image.check_interval` (default `24h`, `off` turns the
  automatic check off). The old key gives a startup warning that names the
  new key.
- **CLI exit codes for CI:** `image check` returns 0 when nothing is
  proposed, 3 when a proposal (or a missing publication) is waiting, 1 on a
  failure, and 2 on a usage error.
- **One owner per server.** The record is one per server, and only the
  owner (the existing owner gate) can publish.

---

## Requirements

Carried from the origin (R-IDs match the origin):

- R1–R3. One mechanism in `narsor-controller` (one-shot), the same in both
  modes. The `frontend` install role installs the controller too.
- R4–R7. When the check runs: TUI start, `narsor-web` start and periodic,
  at most once per interval. A manual check ignores the interval. A
  `narsor-web` switch. No self-rebuild in the local controller.
- R8–R11. What the check finds: version change, new base digest, changed
  script text, changed definition or no publication. Text comparison. A
  failed or slow script gives "unknown". Without Docker the base check is
  skipped and **Build** is replaced by "Docker is not available".
- R12–R16. Confirmation before every build. **Build / Skip these versions /
  Later**. A ready image gives **Publish new version**. Build = build +
  push + publish. After a publication, **Refresh environment** is offered
  for the stopped tasks on an older image.
- R17–R20. `runtime.yaml` leaves the ConfigMap. The instance stores only the
  published record. The bundle comes from the Narsor version. One local
  state file with a lock.
- R21. A `/etc/passwd` entry for the task user is part of the image
  contract.
- R22. No migration. Update order and user steps in
  `docs/operations/updates.md`.

**Origin actors:** A1 (user), A2 (one-shot controller), A3 (frontends), A4
(instance), A5 (administrator)
**Origin flows:** F1 (periodic check and build), F2 (manual check), F3
(first use of a new instance)
**Origin acceptance examples:** AE1–AE10 (each is mapped to a unit below)

---

## Scope Boundaries

### Deferred for later

(Carried from origin.)

- A version check on the instance side. The record keeps a `version` field
  and the component versions, so a later instance-side check can read it.
- An image build inside the cluster (kaniko, BuildKit).
- A sandbox for the `version` scripts (see KTD11 for the narrower rule this
  plan adds for set scripts).
- A default task image for a new user.

### Outside this product's identity

(Carried from origin.)

- Automatic builds without confirmation, in any mode.
- Removing the whole catalog ConfigMap. Only the `runtime.yaml` key goes.
- Changes to how the runner reaches the task Pod (the bundle stays one image
  copied by an init container).

### Deferred to Follow-Up Work

- Removing the R25 compatibility paths for old pinned environments
  (`docs/follow-ups/2026-12-12-remove-server-assembled-environment.md`).
  This plan keeps them.
- A drift badge for every task in the task list. This plan compares only the
  published image with the image of each task (a cheap string comparison),
  not a full re-resolve.
- A registry allow-list on the Kubernetes controller for published
  references (limits the damage of a stolen owner token).
- Cross-architecture builds (`--platform`). No supported client is
  non-x86_64 today.

---

## Context & Research

### Relevant Code and Patterns

- Model: `crates/narsor-model/src/domain/runtime_catalog.rs`
  (`RuntimeCatalog`, `TaskImageConfig`, `BuiltTaskImage`, `fingerprint()`,
  `seal()`, secret validation of `ComponentSecretConfig`),
  `crates/narsor-model/src/domain/environment.rs` (`TaskImage`,
  `ResolvedEnvironment`, `ResolvedImage`, `ImageSource`, `compute_identity`,
  `diff`).
- Build and check code: `crates/narsor-docker/src/task_image.rs`
  (`check_versions_reporting`, `build`, `dockerfile` already adds the passwd
  entry), `crates/narsor-docker/src/docker.rs` (`DockerTransport`),
  `crates/narsor-docker/src/docker_fake.rs` (`FakeDocker`).
- Local background builder to retire:
  `crates/narsor-controller/src/local/container/image.rs`
  (`TaskImageBuilds`, `BuildSettings.update_interval`, `REFRESH_MARKER`,
  cache `images/<hash>.json`, `DEFINITION_LABEL`, GC) and its use in
  `local/container/mod.rs` (`preflight`, `create`, `referenced_images`).
- One-shot pattern: `crates/narsor-controller/src/local.rs`
  (`LocalCommand`, `run_local_helper`), `src/cli/commands/secret.rs`
  (`controller_program`, exit code 2 = usage),
  `crates/narsor-shared/src/config/local_controller.rs` (`root_args`),
  `crates/narsor-api-client/src/api/launch.rs` (`sibling_executable`).
- Old CLI flows to replace: `src/cli/commands/image_build.rs`,
  `src/cli/commands/image.rs`, `src/cli/mod.rs` (`ImageCommand`).
- Environment assembly: `crates/narsor-controller-runtime/src/environment/`
  (`catalog.rs`, `assemble.rs` with the `_ => None` process-mode branch,
  `images.rs::global_task_image`), runtime caller
  `crates/narsor-controller-runtime/src/controller.rs` (`SpecMissing`,
  `report_environment`), Kubernetes backend
  `crates/narsor-controller/src/kubernetes/mod.rs` and `kubernetes/manifest.rs`,
  local backend `crates/narsor-controller/src/local.rs` and
  `local/backend.rs` (`assemble_here`).
- Controller protocol: `crates/narsor-server/src/controller_protocol/http.rs`
  (`controller_routes`), `crates/narsor-protocol/src/controller/*.rs`
  (`enrollment.rs` heartbeat, `task/summary.rs` `QueueReason`,
  `TaskSummary`), `crates/narsor-controller-client/src/client.rs`, engine
  handlers in `crates/narsor-engine/src/controller_protocol/service/**`,
  admission in `crates/narsor-engine/src/orchestration/`.
- Owner API pattern from catalog sets: `crates/narsor-server/src/api/routes/control.rs`,
  `crates/narsor-server/src/api/routes/control/catalog_set_tests.rs`,
  client method in `crates/narsor-api-client/src/api/client.rs`, CLI
  `src/cli/catalog_set.rs`, web `crates/narsor-web/ui/js/ui/sets.js`.
- Server state: `crates/narsor-store/src/paths.rs` (`ServerStatePaths`),
  `crates/narsor-store/src/atomic.rs`, `crates/narsor-store/src/lock.rs`.
- Refresh environment: `crates/narsor-engine/src/orchestration/control_plane.rs`
  (`request_environment_refresh`), `src/cli/remote.rs` (`task refresh-env`),
  TUI `src/tui/task_app/actions.rs` (`ActionSend::RefreshEnvironment`).
- Runner contract: `crates/narsor-runner/src/runner/preflight.rs`
  (`BaseImageContract::check`), `PROBLEM_BASE_IMAGE` in
  `crates/narsor-runner/src/runner/mod.rs`.
- Deploy: `deploy/helm/narsor-instance/templates/catalog.yaml` (seeded
  `runtime.yaml`), `templates/controller.yaml` (Deployment env re-rendered on
  upgrade), `files/catalog-init.sh`, `deploy/kubernetes/controller.yaml`,
  `crates/narsor-admin/src/values.rs`, `crates/narsor-admin/src/images.rs`,
  `crates/narsor-admin/src/commands/doctor.rs` (`task_image` → probe Pods),
  `dist/install.sh` (roles).
- TUI: `src/tui/task_app/background.rs` (`JobKey`, `Outcome`),
  `notify.rs`, `view_menu.rs`.
- Web: `crates/narsor-web/src/gateway.rs` (`Gateway::router`, guard,
  `session_matches`), `settings.rs`, `paths.rs`, `ui/js/ui/settings.js`,
  `ui/js/api.js`.
- Settings: `crates/narsor-shared/src/config/settings.rs` (`SettingKey`),
  `resolve.rs` (`local_docker_update_interval`).

### Institutional Learnings

- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`:
  hashed stored data (`ResolvedEnvironment`) must verify byte for byte. Add
  fixtures before changing the shape. Request types refuse unknown fields.
  View type changes need an update-order note. A removed CLI command is a
  clap error with exit code 2.
- `docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md`:
  an image reference that a remote server delivers is untrusted input.
  Validate it in the form the consuming tool reads.
- `docs/solutions/design-patterns/offer-and-consumer-must-share-one-predicate-comment-after-loss-2026-11-22.md`:
  write the accept rule of the publish endpoint and the consume rule of the
  controller together. Park a task with a clear problem. Do not fail every
  start.
- `docs/solutions/design-patterns/tui-reads-as-keyed-background-jobs-with-loading-marker-2026-10-22.md`
  and `docs/solutions/ui-bugs/tui-held-notification-must-yield-to-the-result-of-its-own-action-2026-11-26.md`:
  one job per key, `drain_jobs()` in tests, a notification yields to its own
  result.
- `docs/solutions/conventions/test-network-features-through-trait-seams-not-tcp-servers-2026-10-31.md`
  and `docs/solutions/conventions/single-integration-test-crate-and-lean-target-2026-11-01.md`:
  narrow traits, gated fakes, `now` as a parameter, a `mod` line in
  `tests/integration/main.rs` for every new file, no `set_var`.
- `docs/solutions/architecture-patterns/auto-resume-policy-for-lost-workloads-2026-10-11.md`:
  protocol enums end in `#[serde(other)] Unrecognized`. Upgrade order:
  control plane, then controllers, then clients.
- Plan precedents: `docs/plans/2026-11-21-001-feat-local-docker-work-mode-plan.md`
  (KTD5, KTD8, KTD12, KTD14), `docs/plans/2026-12-12-1522-refactor-one-server-one-backend-plan.md`,
  `docs/plans/2026-11-22-002-feat-refresh-task-environment-plan.md`,
  `docs/plans/2026-12-19-001-feat-shared-catalog-sets-plan.md`.

### External References

- None. `docker buildx imagetools inspect` (and, as a fallback,
  `docker manifest inspect`) gives the digest of a tag without a pull. The
  exact command is chosen at implementation, behind `DockerTransport`.

---

## Key Technical Decisions

- **KTD1. The published record is a versioned server file.** The server
  stores `PublishedTaskImage` (format `version: 1`) with a server-assigned
  `generation` in `{state}/narsor-server/task-image.json`, written
  atomically. The owner API has `GET` and `PUT /control/v1/task-image`. The
  record holds: the image reference (a `repo@sha256:` digest reference, or a
  local image id `sha256:…` with kind `local` and the Docker daemon id), the
  UID:GID it was built for, the tool images by digest, the secret mapping
  (image and per-component secrets), the component names with their
  versions and script-text hashes, the component `home` sources (local
  only), the base reference and digest, a definition hash, and the
  publication time. *Rationale:* the controller already assembles at start
  and refresh, so reading the record at that point gives R16 for free. New
  tasks get the new image. Pinned tasks keep theirs until `refresh-env`.

- **KTD2. The controller reports what image it can run; the server derives
  the publication target from that.** The heartbeat request carries an
  image capability (a protocol enum ending in `Unrecognized`):
  `none` (process mode), `docker { daemon_id, user }` (local Docker mode;
  the id from `docker info`), or `registry { user }` (Kubernetes, `user` =
  `run_as_user:run_as_group`). The server keeps the last report per
  controller. `GET /control/v1/task-image` returns `{record?, target}`:
  - `none` → no proposal, no wait, no build;
  - `docker` → the client compares its own Docker daemon id: the same daemon
    → publish a local image id; another daemon (a network-mode VM, an
    external local controller on another host) → `registry`;
  - `registry` → build with `user`, push and publish a digest reference.
  *Rationale:* `server.controller` cannot tell a same-host Docker from a
  network VM or an external local controller. The controller knows.

- **KTD3. A task waits on the server, not in the controller.** A new
  `QueueReason::TaskImageMissing` (and `#[serde(other)] Unrecognized` on the
  enum) keeps a controller-environment task queued while no record is stored
  and the target is not `none`. A `PUT` of the record re-runs admission, so
  waiting tasks start without a user action (AE6). The controller fetches
  the record only at assembly. *Rationale:* today an assembly failure makes
  the controller report the task lost; there is no controller-side park and
  retry, and the long-poll has no global wake. The server already queues
  for `ControllerOffline` the same way.

- **KTD4. New environments pin the published image, not the definition.**
  For new environments, `ResolvedEnvironment.base_image` is the published
  image (a new `ImageSource::PublishedTaskImage`), and a new optional field
  holds the component name/version list for `diff()`. `task_image` (the
  sealed definition with script texts) is no longer written, but it is still
  read so that old stored environments verify (`compute_identity`
  byte-compatible, new fields skipped when empty).
  The runtime controller fetches the record through
  `ControllerClient::task_image()` and passes it to
  `ExecutionBackend::assemble_environment` as an input, so backends stay
  free of control-plane calls.

- **KTD5. Old local tasks keep their images.** For an environment with a
  sealed `task_image` and no published image, the local controller uses the
  image that its cache entry (`images/<hash>.json`) or `DEFINITION_LABEL`
  maps to the definition hash. GC keeps those images while a task pins
  them. Only when no such image exists does the task get a problem that says
  to run `narsor-cli task refresh-env` after a publication. *Rationale:* R16
  and R22 say existing tasks keep their image, and only new tasks wait.

- **KTD6. The bundle comes from the controller's own configuration.** The
  Kubernetes controller reads `NARSOR_RUNTIME_BUNDLE` (and an equal key in
  its backend config for non-Helm installs). Helm renders it from
  `images.runtime` in the controller Deployment, which is re-rendered on
  every upgrade. The plain manifests carry the release image. *Rationale:*
  the seeded ConfigMaps never change on upgrade, and the Deployment env
  does (AE9).

- **KTD7. The local check state is one file with a lock in `narsor-shared`.**
  `{state}/narsor-image/` (mode 0700) with `state.json` (0600) and
  `state.lock` (flock); symlinks are refused. It holds: the last check
  (time, findings, warnings, the record generation it compared against),
  the skipped versions, the accepted set-script hashes (KTD11), a build
  waiting for publication (with its baseline generation), and the registry
  prefix and UID:GID of the last build. The types and the read/lock helpers
  live in `narsor-shared`, which the CLI, the TUI, `narsor-web` and the
  controller already depend on (`narsor-docker` gets a `narsor-shared`
  dependency; there is no cycle). The lock is held for the whole check, so a
  second program waits (with a "check in progress" message) and then reads
  the fresh result (AE5).

- **KTD8. The baseline of a check is the published record.** The frontend
  fetches the record and passes it to the one-shot controller (a file in the
  state directory). The check compares the current versions, base digest and
  script hashes against it. With no record, the check reports
  `not_published`. *Rationale:* an owner with two computers sees the same
  proposal on both, and a second computer does not propose a full rebuild of
  an image that is already published.

- **KTD9. The check is a pure function over a transport.** A new
  `narsor-docker` function takes the sealed definition, the baseline record,
  a `DockerTransport`, a script runner and `now`, and returns findings. The
  base check uses a new `DockerTransport::registry_digest(reference)` that
  reads the digest without a pull. For multi-arch images, the comparison
  uses the index digest (what the tag points to). A base named by digest has
  no base check. The `version` scripts keep the KTD12 rules of
  `docs/plans/2026-11-21-001-feat-local-docker-work-mode-plan.md`: scrubbed
  environment, 60 s timeout, output cap.

- **KTD10. A publication is conditional.** `PUT` carries the generation of
  the record the build was based on (`expected_generation`, none for a first
  publication). A different stored generation is refused with a code, and
  the frontend drops the waiting build and runs a new check. *Rationale:*
  a build from an older computer must not overwrite a newer record.

- **KTD11. An automatic check does not run changed set scripts.** A
  `version` script whose text comes from a catalog set (git, refreshed every
  15 min) runs in an automatic check only when its text hash is in the
  accepted list of the state file. Otherwise the check reports "script
  changed, run Check now to accept". A manual check and a confirmed build
  run it and add its hash to the accepted list. The user's own local scripts
  keep the origin rule (they run without confirmation). *Rationale:* the
  origin's "risk assessed as low" covered the user's own scripts, not text
  pushed by others.

- **KTD12. The local controller stops building.** `TaskImageBuilds` loses
  its request/poll background build and its update interval. GC stays and
  keeps the published image, the images in task records and live
  containers, the images that KTD5 maps for pinned tasks, and images younger
  than the keep time. The one-shot build labels images with the controller
  label and the definition label, so GC knows them.

- **KTD13. `narsor-web` gets local gateway endpoints, not proxied ones.**
  `/gateway/v1/task-image` (GET state), `/check`, `/build`, `/skip` (POST)
  exist only when `web.image_check` is on and the token mode is `server`
  (loopback bind, session token, `Host`/`Origin` checks of D36). The POST
  routes take no caller-supplied parameters: the prefix, user and runtime
  file come only from settings, the capability report and the state file.
  The periodic check loop runs whenever `web.image_check` is on, in both
  token modes; in `passthrough` mode only the routes are absent. The UI
  renders all script output and names as text (no `innerHTML`).

- **KTD14. The CLI surface is `narsor-cli image check | build | publish |
  skip`.** `image refresh` is removed (clap error, exit code 2).
  `image build` now starts the one-shot controller and then publishes.
  `image publish` sends a build that waits for publication. `image check`
  prints the current state, so no separate `status` command is needed.

---

## Open Questions

### Resolved During Planning

- Format, storage and delivery of the record (origin, deferred question on
  R18): KTD1, KTD3, KTD4.
- Where the controller gets the bundle and how install paths set it (R19):
  KTD6. `narsor-admin install|upgrade` already writes `images.runtime` into
  the Helm values. The plain manifests and `docs/install/server.md` name the
  env variable.
- A local image id as the published reference and GC (R15, R18): KTD1,
  KTD2, KTD12.
- Components with `home` (R18): the record carries the `home` sources only
  for a same-daemon `docker` target. The local controller copies them as
  today. A `registry` target refuses `home` in the one-shot build (before the
  push), and the Kubernetes controller refuses it again at assembly.
- CLI exit codes (R5): see Assumptions.
- Protection of the `narsor-web` build endpoint (R6, R15): KTD13.
- The fate of `image build`, `image refresh`, `controller.local.catalog` and
  the interval setting (R2, R7): KTD14 and Assumptions.
  `controller.local.catalog` stays: it still locates the local catalog.
- R9 against R13 ("comes back only for a newer version"): versions are
  compared as text (R9), so "newer" cannot be ordered. A skip hides exactly
  the skipped value. Any other value, lower ones included, shows the
  proposal again.
- The record format on a network server (multi-computer owner): KTD2,
  KTD8, KTD10.

### Deferred to Implementation

- The exact Docker command for `registry_digest` and its behavior with
  registries that refuse `HEAD` on manifests. It needs a real registry and
  an `#[ignore]`d test.
- How `ResolvedImage` carries a local image id. It requires `digest` and
  `pinned` (`repository@digest`) and its wire form is hashed. Options: a
  new `ImageSource` with `pinned` set to the id, or a sibling type. Decide
  after the persisted fixtures are captured (U5).
- Whether `diff()` needs a new field for the component versions or can read
  them from the published image entry.

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for
> review, not implementation specification. The implementing agent should
> treat it as context, not code to reproduce.*

```mermaid
sequenceDiagram
    participant F as Frontend (CLI / TUI / narsor-web)
    participant S as state.json (+ lock)
    participant C1 as narsor-controller (one-shot, user's computer)
    participant API as Server (owner API)
    participant C2 as Instance controller (local or Kubernetes)

    C2->>API: heartbeat with image capability
    F->>API: GET /control/v1/task-image (record + target)
    F->>C1: local image check (baseline = record)
    C1->>S: lock, run version scripts, registry digest, write findings
    F-->>F: proposal: Build / Skip / Later
    F->>C1: local image build [--push prefix --user uid:gid]
    C1->>S: write build data + record waiting for publication
    F->>API: PUT /control/v1/task-image (record, expected_generation)
    API-->>API: re-run admission of TaskImageMissing tasks
    C2->>API: GET /controller/v1/task-image at assembly
    F->>API: list stopped tasks on an older image → offer Refresh environment
```

What a frontend shows:

| Target | Findings | Skipped | Docker reachable | Frontend shows |
|---|---|---|---|---|
| `none` | — | — | — | nothing |
| any other | none, record published | — | — | nothing |
| any other | none, no record published | — | yes | **Build** (or **Publish new version** for a ready image), "not built" |
| any other | changes | no | yes | changes + **Build / Skip these versions / Later** |
| any other | changes | no | no | changes + "Docker is not available" |
| any other | changes | yes | — | nothing |
| any other | only "unknown" versions | — | — | warning only, no proposal |
| any other | set script not accepted | — | — | "script changed, run Check now" |
| any other | build waiting for publication | — | — | published at start (KTD10 decides) |

---

## Implementation Units

Each unit leaves the workspace building and `cargo test --workspace`
passing. Code that removes an old path lands in the same unit as its
replacement.

### Phase A — Data and check logic

### U1. Record, capability and local state types

**Goal:** Add `PublishedTaskImage`, the image capability, and the local
state file types. Nothing is removed yet.

**Requirements:** R18, R20, R13 (skip data), R9

**Dependencies:** None

**Files:**
- Create: `crates/narsor-protocol/src/controller/task_image.rs` (record,
  capability, target; enums end in `Unrecognized`)
- Modify: `crates/narsor-protocol/src/controller.rs` (re-export)
- Create: `crates/narsor-shared/src/task_image_state.rs` (state, paths,
  lock, permissions, interval rule `is_due(now, last, interval)`, skip rule,
  accepted set-script hashes)
- Modify: `crates/narsor-shared/src/lib.rs`
- Test: inline tests in both new files

**Approach:**
- The record refuses unknown fields on input (a request type) and carries
  `version: 1`. A record with another version is refused. Record
  validation (digest reference syntax, local id syntax, secret names and
  delivery with the rules of `runtime_catalog.rs`, no credentials in a
  reference) is one function used by the server and the controllers.
- The skip rule: a finding is hidden when the skipped value of the same
  component (or base digest) equals the found value after trimming.
- The lock reuses `narsor-store::FileLock` if the dependency graph allows,
  otherwise a small flock wrapper in the same module.

**Patterns to follow:** `narsor-store` `atomic.rs` and `lock.rs`; the
`version: 1` field of `catalog-sets.yaml`.

**Test scenarios:**
- Happy path: the state file round-trips; `is_due` is true at 24 h + 1 s
  and false at 2 h (AE5 basis); an interval of `off` is never due.
- Covers AE2. Skip `glab 1.53.0` → a finding `1.53.0` is hidden, a finding
  `1.54.0` is shown, ` 1.53.0\n` equals `1.53.0`; a lower `1.52.0` is shown.
- Error path: a record with `version: 2`, an unknown field, a reserved
  secret name, or a reference with `user:pass@` is refused.
- Edge case: the state directory is a symlink → refused.

**Verification:** the new types are used by no one yet, and the tree builds.

---

### U2. Check and digest logic in `narsor-docker`

**Goal:** One function that produces the findings of R8–R11 against the
published record, and a digest read without a pull.

**Requirements:** R1, R8, R9, R10, R11, R14

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-docker/Cargo.toml` (`narsor-shared`)
- Modify: `crates/narsor-docker/src/docker.rs` (`registry_digest`,
  `daemon_id`)
- Modify: `crates/narsor-docker/src/docker_fake.rs` (scripted digests,
  daemon id, unreachable)
- Modify: `crates/narsor-docker/src/task_image.rs` (`check` returning
  findings per KTD9 and KTD11; a ready image only resolves the digest)
- Test: `crates/narsor-docker/src/task_image.rs` tests (or a sibling
  `task_image_tests.rs`)

**Approach:**
- Outputs: findings per component (`changed{from,to}`, `unknown{warning}`,
  `script_changed`, `script_not_accepted`), base (`new_digest`, or skipped
  because there is no Docker), `definition_changed`, `not_published`.
- The script hashes are compared before any script runs (KTD11).

**Test scenarios:**
- Covers AE1. Record `glab 1.52.0`, script prints `1.53.0` → finding
  `glab 1.52.0 → 1.53.0`.
- Covers AE3. The `claude-code` script exits non-zero → `unknown` with a
  warning that names `claude-code`; no other finding → no proposal.
- Edge case: the script runs longer than the timeout → `unknown`.
- Covers AE4. `FakeDocker` unreachable → the version finding is still
  reported, the base is skipped, the result says Docker is not available.
- Covers AE7. No components, the base tag digest changed → a finding of
  kind "publish new version".
- Edge case: the install script text changed, versions equal →
  `script_changed`.
- Edge case: automatic mode, a set script with a new hash → not run,
  `script_not_accepted`; manual mode → run, its hash is returned as
  accepted.
- Edge case: no record → `not_published` plus all components.
- Integration (`#[ignore]`): `registry_digest` against a real registry.

**Verification:** the existing `check_versions_reporting` callers still
compile (they are removed in U3 and U8).

---

### U3. One-shot controller subcommands

**Goal:** `narsor-controller local image check|build` as the only place that
runs scripts and builds. The local controller's own background build is not
touched yet (U5 retires it).

**Requirements:** R1, R2, R12, R14, R15, R20, R21

**Dependencies:** U1, U2

**Files:**
- Modify: `crates/narsor-controller/src/local.rs` (`LocalCommand::Image`
  gets `Check{--force, --baseline FILE}` and `Build{--push <prefix>,
  --user, --runtime, --baseline FILE}`; `Refresh` stays until U5)
- Create: `crates/narsor-controller/src/local/image_command.rs`
- Modify: `crates/narsor-shared/src/config/settings.rs`, `resolve.rs`
  (`client.image.check_interval`, `client.image.registry`,
  `web.image_check`)
- Test: `crates/narsor-controller/src/local/image_command.rs` tests

**Approach:**
- `check` takes the lock, skips when not due unless `--force`, runs U2, and
  writes findings. It does not publish.
- `build` takes the lock, builds (or resolves the digest for a ready
  image), adds the passwd entry for `--user`, pushes when `--push` is
  given, labels with the controller and definition labels, refuses `home`
  sources with `--push`, and writes the build data and the record waiting
  for publication (with its baseline generation) into the state. Its stdout
  is a short JSON summary for the frontends. Exit codes: 0, 1, 2 as
  `secret set`.

**Patterns to follow:** `local secret set` (`run_local_helper`,
`--state-root`, `root_args`).

**Test scenarios:**
- Happy path: `check` with a due interval writes findings and the check
  time. A second `check` within the interval does nothing; `--force` runs.
- Covers AE5. Two `check` calls in parallel → the second waits for the lock
  and then sees a fresh result (no second script run).
- Happy path: `build` with `FakeDocker` writes the build data, the versions
  and a record with a local image id and the daemon id. With `--push` it
  records the registry prefix and a digest reference, and the Dockerfile has
  the passwd entry for the given `--user`.
- Error path: `build` without Docker exits 1 with "Docker is not
  available"; `build --push` with a `home` component exits 1 and names the
  component.

**Verification:** the subcommands work end to end with `FakeDocker`.

---

### Phase B — Instance side

### U4. Server: store, owner API, capability and admission

**Goal:** Store and serve the published record, keep the controllers'
capability reports, hold tasks while no image is published, and expose the
task image of each task for R16.

**Requirements:** R12, R15, R16, R18, R22, F3

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-store/src/paths.rs` (`task_image` path)
- Create: `crates/narsor-server/src/api/routes/control/task_image.rs`
  (`GET`/`PUT /control/v1/task-image`)
- Modify: `crates/narsor-server/src/api/routes/control.rs`
- Modify: `crates/narsor-server/src/controller_protocol/http.rs`
  (`GET /controller/v1/task-image`)
- Modify: `crates/narsor-protocol/src/controller/enrollment.rs` (capability
  in the heartbeat request), `crates/narsor-protocol/src/controller/task/summary.rs`
  (`QueueReason::TaskImageMissing`, `Unrecognized`; the image reference of
  the pinned environment, optional)
- Modify: engine admission and heartbeat handling in
  `crates/narsor-engine/src/orchestration/` and
  `crates/narsor-engine/src/controller_protocol/service/**`
- Modify: `crates/narsor-controller-client/src/client.rs`
  (`task_image()`, capability in heartbeat)
- Modify: `crates/narsor-api-client/src/api/client.rs`
  (`task_image()`, `publish_task_image()`)
- Test: `crates/narsor-server/src/api/routes/control/task_image_tests.rs`,
  `tests/integration/task_image_publish.rs` (+ `mod` line in
  `tests/integration/main.rs`)

**Approach:**
- `PUT` is owner-only, applies the U1 validation, checks
  `expected_generation` (KTD10), writes atomically, bumps the generation,
  and re-runs admission. `GET` is owner-only and returns `{record?, target}`.
- The controller route requires a controller credential.
- Admission: a task for a controller whose capability is not `none` stays
  queued with `TaskImageMissing` while no record exists.

**Patterns to follow:** catalog-set routes and tests (`tower::ServiceExt::oneshot`);
the `ControllerOffline` queue reason.

**Test scenarios:**
- Happy path: `PUT` then `GET` returns the record and the target; the
  controller route returns the same record.
- Error path: an anonymous or non-owner `GET`/`PUT` is refused; a malformed
  digest is refused with a `code`; an unknown field gives 400; a stale
  `expected_generation` is refused with its own code.
- Covers AE6. A task created before any publication is queued with
  `TaskImageMissing`; after a `PUT` it is admitted.
- Edge case: a controller with capability `none` → its tasks are admitted
  without a record.
- Edge case: `GET` before any publication returns no record and the target
  derived from the capability report.

**Verification:** a published record survives a server restart.

---

### U5. Controller assembly from the record; bundle; retire the old paths

**Goal:** Both controller kinds assemble from the published record. The
Kubernetes controller takes the bundle from its configuration. No
controller reads `runtime.yaml`. The local background build goes, and old
local tasks keep their images.

**Requirements:** R7, R12, R16, R17, R18, R19, F3

**Dependencies:** U1, U3, U4

**Files:**
- Modify: `crates/narsor-controller-runtime/src/environment/assemble.rs`,
  `images.rs`, `catalog.rs` (drop the `runtime()` read; take the record and
  the bundle as inputs), `crates/narsor-controller-runtime/src/controller.rs`
  (fetch the record, send the capability)
- Modify: `crates/narsor-model/src/domain/environment.rs`
  (`ImageSource::PublishedTaskImage`, the component versions for `diff`,
  identity compatibility)
- Modify: `crates/narsor-model/src/domain/runtime_catalog.rs` (drop
  `bundle`, `built`, `BuiltTaskImage`, `fingerprint`; refuse the old keys
  with a clear message)
- Modify: `crates/narsor-controller/src/kubernetes/mod.rs`,
  `kubernetes/manifest.rs` (`NARSOR_RUNTIME_BUNDLE`, UID:GID check),
  `crates/narsor-shared/src/kubernetes_backend.rs` (bundle key)
- Modify: `crates/narsor-controller/src/local.rs`, `local/backend.rs`,
  `local/container/mod.rs` (`preflight`/`create` use the pinned image;
  KTD5 compatibility), `local/container/image.rs` (remove the
  request/poll build, `update_interval`, `REFRESH_MARKER`; GC roots of
  KTD12), drop `LocalCommand::Image::Refresh`
- Modify: `crates/narsor-shared/src/config/settings.rs`, `resolve.rs`
  (remove `controller.local.docker.update_interval`, startup warning)
- Test: `crates/narsor-controller-runtime/src/environment/tests.rs`,
  `crates/narsor-controller/src/local/container/tests.rs`,
  `tests/integration/environment.rs`, `tests/fixtures/persisted/`
  (old-environment fixtures)

**Execution note:** Capture persisted fixtures of the current
`ResolvedEnvironment` (with a non-empty `task_image` and with a `bundle`)
before changing the type, and prove that they still verify.

**Approach:**
- The controller validates the record again before use (untrusted-server
  rule). A local id record on a Kubernetes controller, a record with `home`
  on Kubernetes, or a record whose UID:GID differs from
  `run_as_user:run_as_group` → a problem that names the cause (and the
  expected `--user`).
- Kubernetes without a bundle configured → a problem that names the
  setting.
- Process mode: no image, the record (when present) gives only the secret
  mapping and tools.

**Test scenarios:**
- Covers AE9. Bundle env `…:1.6.0` → a new and a refreshed task use the
  1.6.0 runner; nothing comes from a ConfigMap.
- Happy path: the environment of a new task pins the published reference
  and the component versions; `diff()` against the old environment lists
  `glab 1.52.0 → 1.53.0`.
- Error path: a local id record on Kubernetes → problem; a record with
  `home` on Kubernetes → problem; a UID:GID mismatch → problem that names
  the expected user.
- Integration: the local controller with a pinned published image creates
  the container without any build.
- Edge case (KTD5): a local task pinned to an old definition whose image is
  in the cache starts on that image; with no cached image it gets the
  `refresh-env` problem.
- Edge case: GC never removes the published image or a KTD5-mapped image of
  a pinned task.
- Integration: the old persisted fixtures verify (`digest_is_valid`,
  `check_pinned_digest`).
- Error path: `runtime.yaml` with `bundle:` or `task_image.built:` is
  refused with a message that names the key.

**Verification:** no controller crate reads `runtime.yaml`, and the local
controller starts no build by itself.

---

### U6. Runner: passwd entry in the image contract

**Goal:** The runner refuses an image without a passwd/group entry for the
task user.

**Requirements:** R21

**Dependencies:** None

**Files:**
- Modify: `crates/narsor-runner/src/runner/preflight.rs`
- Test: `crates/narsor-runner/src/runner/session_tests.rs` (or the
  preflight tests)

**Approach:** Read `/etc/passwd` and `/etc/group` under the contract root and
look for the current uid and gid. A missing entry is a `ContractViolation`
reported as `base_image_contract`, with the uid in the message.

**Test scenarios:**
- Covers AE8. A root without an entry for uid 1000 → a violation that names
  uid 1000.
- Happy path: an entry present → no violation.
- Edge case: the user present but the group missing → a violation that
  names the gid.

**Verification:** the existing contract tests still pass.

---

### U7. Deploy, admin and install role

**Goal:** Remove `runtime.yaml` from the catalog ConfigMap, set the bundle
from the Narsor version, and install the controller with the `frontend`
role.

**Requirements:** R3, R17, R19, R22

**Dependencies:** U5

**Files:**
- Modify: `deploy/helm/narsor-instance/templates/catalog.yaml`,
  `templates/controller.yaml` (env `NARSOR_RUNTIME_BUNDLE` from
  `images.runtime`), `files/catalog-init.sh`, `values.yaml` (drop
  `images.taskBase` if nothing else uses it)
- Modify: `deploy/kubernetes/controller.yaml` (and the catalog manifest, if
  any)
- Modify: `crates/narsor-admin/src/values.rs`, `crates/narsor-admin/src/images.rs`,
  `crates/narsor-admin/src/commands/doctor.rs` (the dry-run probe Pods use
  the runtime bundle image; no task-image read, no owner API call),
  `crates/narsor-admin/src/cluster/fake.rs`
- Modify: `dist/install.sh` (`frontend` role adds `narsor-controller`)
- Modify: `examples/catalog/runtime/runtime.yaml`, `src/cli/init.rs`
- Test: `tests/integration/deploy_manifests.rs`, `narsor-admin` tests

**Test scenarios:**
- Happy path: the rendered chart has no `runtime.yaml` key and the
  controller Deployment carries `NARSOR_RUNTIME_BUNDLE` equal to
  `images.runtime`; an upgrade with a new version renders the new bundle.
- Happy path: the `frontend` role lists `narsor-controller`.
- Happy path: `doctor` builds its probe Pods from the bundle image on a
  cluster with no `runtime.yaml` key.

**Verification:** `deploy_manifests` and the admin tests pass.

---

### Phase C — Frontends

### U8. Shared publication flow and CLI

**Goal:** One publication flow in `narsor-api-client` and the CLI surface of
KTD14.

**Requirements:** R2, R5, R12–R16

**Dependencies:** U3, U4

**Files:**
- Create: `crates/narsor-api-client/src/task_image.rs` (fetch record and
  target, compare the Docker daemon id, start the one-shot controller
  behind a narrow trait, publish with `expected_generation`, publish a
  waiting build at start, list stopped tasks on an older image; used by
  CLI, TUI and web)
- Modify: `src/cli/mod.rs` (`ImageCommand`)
- Replace: `src/cli/commands/image_build.rs`, `src/cli/commands/image.rs`
  with `src/cli/commands/image.rs` (thin: call the flow, render)
- Test: `tests/integration/cli_image.rs` (replaces `cli_image_build.rs`),
  pure render tests in `src/cli/commands/image.rs`, flow tests in
  `crates/narsor-api-client/src/task_image.rs`

**Approach:**
- `image build` asks the server for the target, starts the controller with
  or without `--push`/`--user`, publishes, and prints the stopped tasks on
  an older image with the `task refresh-env` command for each.
- `image skip` records the current findings as skipped.

**Test scenarios:**
- Happy path: `image check` with a proposal prints `glab 1.52.0 → 1.53.0`
  and exits 3; without changes it exits 0.
- Covers AE1 (CLI). `image build` publishes a record and the next `GET`
  returns it.
- Covers AE10. Two stopped tasks and one running task on the old image →
  `image build` lists only the two stopped tasks.
- Happy path: target `docker` with a different daemon id → the build is
  pushed with the prefix from `client.image.registry`.
- Error path: publish fails → exit 1, the state keeps the build waiting;
  `image publish` sends it later; a stale generation drops it and asks for
  a new check.
- Error path: `narsor-cli image refresh` is a clap error with exit code 2.
- Edge case: target `none` → `image check` exits 0 and says the controller
  runs no image.

**Verification:** no version or build logic remains in `src/cli`.

---

### U9. TUI: background check, proposal and build

**Goal:** The TUI checks at start when due, shows the proposal, builds on
confirmation, and offers **Refresh environment**.

**Requirements:** R4, R5, R11, R12, R13, R14, R16, F1, F2, F3

**Dependencies:** U8

**Files:**
- Modify: `src/tui/task_app/background.rs` (`JobKey::ImageCheck`,
  `JobKey::ImageBuild`)
- Create: `src/tui/task_app/task_image.rs` (proposal dialog, state view,
  "Check now")
- Modify: `src/tui/task_app/view_menu.rs`, `notify.rs` use,
  `src/tui/task_app/actions.rs` (refresh offer)
- Test: `src/tui/task_app/task_image.rs` tests (with `drain_jobs()`)

**Test scenarios:**
- Covers AE1 (TUI). A state with `glab 1.52.0 → 1.53.0` shows the three
  choices; **Build** starts one build job; a second **Build** while it runs
  starts nothing.
- Covers AE4. A state without Docker shows "Docker is not available" and no
  **Build**.
- Happy path: **Later** keeps the state; **Skip these versions** writes the
  skip and hides the proposal.
- Covers AE10. After the build, the offer lists only stopped tasks on the
  older image.
- Edge case: a check not due at start starts no job; a waiting build is
  published at start.

**Verification:** quitting during a build does not wait for it.

---

### U10. narsor-web: gateway endpoints, periodic check and UI

**Goal:** The local `narsor-web` checks at start and periodically, and the
browser shows the proposal and the actions.

**Requirements:** R4, R5, R6, R11–R16

**Dependencies:** U8

**Files:**
- Modify: `crates/narsor-web/src/gateway.rs` (routes of KTD13 behind the
  guard), `crates/narsor-web/src/settings.rs` (`web.image_check`)
- Create: `crates/narsor-web/src/task_image.rs` (loop and handlers)
- Create: `crates/narsor-web/ui/js/ui/task_image.js`; modify
  `ui/js/api.js`, `ui/js/ui/settings.js`
- Test: `crates/narsor-web/src/task_image.rs` tests,
  `crates/narsor-web/ui-tests/task_image.test.mjs`,
  `tests/integration/web_ui.rs`

**Test scenarios:**
- Happy path: `GET /gateway/v1/task-image` returns the shared state;
  `POST /build` with the session token starts one build.
- Error path: no session token, or a foreign `Origin` → refused;
  `passthrough` mode → the routes do not exist but the loop runs;
  `web.image_check = false` → the routes do not exist and no loop runs.
- Error path: a `POST /build` body with a prefix or a file path is ignored
  (the command line comes only from settings and state).
- Covers AE5. A state checked 2 h ago → the web shows it and runs no check.
- UI: the proposal renders the changes and the three buttons; "Docker is
  not available" replaces **Build**; a version string
  `<img src=x onerror=…>` renders as text.

**Verification:** the Node UI tests and `web_ui` pass.

---

### Phase D — Documentation

### U11. Documentation

**Goal:** Describe the new behavior in one place per topic and replace every
old description.

**Requirements:** R22, R3, R7, R19

**Dependencies:** U1–U10

**Files:**
- Modify: `docs/user/local-docker.md`, `docs/user/catalogue.md`,
  `docs/operations/container-images.md`, `docs/operations/instance-chart.md`,
  `docs/install/kubernetes.md`, `docs/install/linux.md`,
  `docs/install/server.md` (network server: images go through a registry),
  `docs/operations/updates.md` (update order: server, then controllers,
  then clients; the user publishes after the update; no bundle edit; old
  local tasks keep their images), `docs/dev/components.md`,
  `docs/dev/architecture.md` (the new flow)
- Test: `tests/integration/docs_links.rs`

**Test expectation:** none -- documentation only; the `docs_links` test
must pass.

**Verification:** no document still tells the user to edit the bundle,
copy `runtime.yaml` with `kubectl`, or run `image refresh`.

---

## System-Wide Impact

- **Interaction graph:** controllers → heartbeat capability → server;
  frontends → owner API (record + target) → one-shot controller
  (subprocess) → state file → owner API (publish) → admission → controllers
  (`/controller/v1/task-image`) → runner.
- **Error propagation:** script failures become warnings, not errors.
  Publication failures keep a build waiting in the state file. A missing
  record queues tasks with `TaskImageMissing` instead of failing them. A
  record the controller cannot use gives a task problem that names the
  cause.
- **State lifecycle risks:** the lock prevents two parallel checks; atomic
  writes prevent a torn state file; the generation precondition prevents a
  stale overwrite. GC must treat the published image and KTD5 images as
  roots.
- **API surface parity:** CLI, TUI and web share the flow in
  `narsor-api-client` and the state helpers in `narsor-shared`.
- **Integration coverage:** admission after publish; old persisted
  environments still verify; old local tasks keep their images; Helm
  upgrade renders a new bundle.
- **Unchanged invariants:** `refresh-env` semantics (stopped tasks only,
  generation bump); the catalog ConfigMap for profiles, workflows,
  automations, queues and `catalog-sets.yaml`; the bundle stays one image
  copied by an init container; process mode needs no image.

---

## Risks & Dependencies

| Risk | Mitigation |
|------|------------|
| Changing `ResolvedEnvironment` breaks the identity of stored tasks | Fixtures first (U5 execution note); new fields optional and skipped when empty |
| `registry_digest` does not work for some registries without a pull | Behind `DockerTransport`; fallback command; an `#[ignore]`d real-registry test; when it fails, the base check is skipped with a warning |
| A remote server delivers a crafted image reference to a local controller | One validation function on `PUT` and again in the controller before use |
| A changed set script runs on users' computers without confirmation | KTD11: automatic checks run only accepted set-script texts |
| Existing instances stop starting new tasks after the update | `TaskImageMissing` names the cause; documented in `docs/operations/updates.md` (R22 accepts this for new tasks) |
| The `narsor-web` build endpoint is reachable from another site | Server token mode only, session token, `Host`/`Origin` checks, no request parameters (KTD13) |
| The UID:GID of the image differs from the Pod user | The capability report gives the user to the build; the controller checks the record before use |

---

## Phased Delivery

- **Phase A (U1–U3):** data, check logic and the one-shot controller. Only
  additions; old paths keep working.
- **Phase B (U4–U7):** the instance side. U5 switches assembly to the record
  and retires the old paths in one step.
- **Phase C (U8–U10):** the frontends. U8 removes the old CLI flows.
- **Phase D (U11):** documentation.

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-19-task-image-update-check-requirements.md](../brainstorms/2026-12-19-task-image-update-check-requirements.md)
- Related plans: `docs/plans/2026-11-21-001-feat-local-docker-work-mode-plan.md`,
  `docs/plans/2026-12-12-1522-refactor-one-server-one-backend-plan.md`,
  `docs/plans/2026-11-22-002-feat-refresh-task-environment-plan.md`,
  `docs/plans/2026-12-19-001-feat-shared-catalog-sets-plan.md`
- Related follow-up: `docs/follow-ups/2026-12-12-remove-server-assembled-environment.md`
