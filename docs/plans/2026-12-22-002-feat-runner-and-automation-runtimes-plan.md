---
title: "feat: Separate runtimes for the runner and the automations"
type: feat
status: completed
date: 2026-12-22
origin: docs/brainstorms/2026-12-22-runner-and-automation-runtimes-requirements.md
---

# feat: Separate runtimes for the runner and the automations

## Summary

One `RuntimeKind` (`runner`, `automation`) goes through the whole image
path: definition file, local state, published record, routes, clients. The
components move to their own files, which both runtimes name. The controller
hands the automation worker the component secrets and host files next to the
image. The worker tells the server which secret values are missing, and the
server holds the queues.

---

## Problem Frame

Tasks and automation scripts share one published image, and every component
secret goes to every task. A token that only an automation needs therefore
reaches the agent, which reads untrusted content (see origin:
`docs/brainstorms/2026-12-22-runner-and-automation-runtimes-requirements.md`).

---

## Assumptions

*This plan was authored without synchronous user confirmation. The items
below are agent inferences that fill gaps in the input. Review them before
the change is merged.*

- **`home` in a component of a catalog set is refused.** The authors of a
  set could otherwise ask for a host path such as `~/.ssh` with their next
  push. Install scripts and secrets of set components are allowed. This
  narrows R5 and R19 for set components only.
- **`placement: server` stays outside the runtimes.** With this explicit
  setting the server's own child process runs the scripts without an image.
  They get secrets only from `automation.yaml`, as in the process mode.
- **`narsor-cli secret set` requires `--runtime`.** A default would let the
  owner store a value for the wrong runtime without noticing. Scripts that
  call the command must add the flag.
- **`narsor-cli image check` without `--runtime` checks both runtimes.**
  `build`, `publish` and `skip` require the flag. The old
  `--runtime <FILE>` becomes `--definition <FILE>`.
- **A new secret of a set component needs a check that showed it.** The
  owner's runtime file holds only names (R1), so the control is the
  proposal: a build refuses a secret of a set component that neither the
  published record nor the last check shown to the owner has.
- **A task that already pins a tool image keeps it.** Only a new or
  refreshed environment refuses `tools`.
- **A record published before the update keeps working for tasks,** with its
  image-level secrets, until the next publication.

---

## Requirements

R1-R23 keep the numbers of the origin document.

| Group | Requirements | Units |
| --- | --- | --- |
| Definitions | R1, R2, R3, R4, R5 | U1, U2, U3 |
| Host files | R19 | U1, U5, U7 |
| `narsor-cli` | R20, R22, R23 | U1, U2, U8 |
| Tool images | R21 | U1, U2, U3, U5 |
| Secrets of tasks | R6, R7 | U5 |
| Secrets of automations | R6, R8, R9, R11, R12 | U6, U7, U9 |
| Secret command | R10 | U9 |
| Check, build, publish | R13, R14, R15 | U2, U3, U4, U6 |
| Missing runtime | R16 | U4, U6 |
| Process mode, migration | R17, R18 | U1, U2, U5, U10 |

**Origin acceptance examples:** AE1 (U5, U7, U9), AE2 (U1, U5), AE3 (U7),
AE4 (U6, U7), AE5 (U6), AE6 (U6), AE7 (U1, U2), AE8 (U1), AE9 (U8),
AE10 (U5), AE11 (U8), AE12 (U8).

---

## Scope Boundaries

- No image by repository, workflow or step. No image composed from the needs
  of a task.
- No separate Pod or container for each workflow step.
- No secrets for only some workflows or steps
  (`docs/follow-ups/2026-11-21-per-workflow-secrets.md`).
- No isolation between automations in the worker.
- No change to profiles, except the removal of `tools`.
- No automatic conversion of an old `runtime.yaml`.

### Deferred to Follow-Up Work

- A remote control plane chooses the image and secret names of a local
  Docker controller (#244), and a build accepts `home` that such a
  controller refuses later (#240): existing issues, not made worse for
  tasks. The worker applies the same refusal of `home` as a task.
- Draining the worker before a replacement, and an egress policy for its
  Pod: `docs/follow-ups/2026-11-27-observer-worker-outside-server-pod.md`.
- Removal of the stored tool-image fields after no old launch spec is left.

---

## Context & Research

### Relevant Code and Patterns

| Concern | Where |
| --- | --- |
| Definition, checks, seal | `crates/narsor-model/src/domain/runtime_catalog.rs` (`refuse_bundle` is the pattern for a migration error) |
| Record and its validation | `crates/narsor-protocol/src/controller/task_image.rs`, `crates/narsor-model/src/domain/task_image_record.rs` |
| Dockerfile, check, hashes | `crates/narsor-docker/src/task_image.rs` |
| One-shot check and build | `crates/narsor-controller/src/local/image_command.rs` |
| Local state | `crates/narsor-shared/src/task_image_state.rs` |
| Server record and routes | `crates/narsor-engine/src/controller_protocol/service/task_image.rs`, `crates/narsor-server/src/api/routes/control/task_image.rs` |
| Client flow | `crates/narsor-api-client/src/task_image.rs` |
| Task environment | `crates/narsor-controller-runtime/src/environment/assemble.rs` |
| Worker: reconcile, Docker, Kubernetes, program | `crates/narsor-controller-runtime/src/automation_worker.rs`, `crates/narsor-controller/src/local/container/automation_worker.rs`, `crates/narsor-controller/src/kubernetes/automation_worker.rs`, `crates/narsor-observer-worker/src/worker.rs` |
| Hold of the queues | `crates/narsor-engine/src/controller_protocol/service/automation_worker.rs` (`hold_at`) |
| Secret and host-file delivery to a task | `crates/narsor-runner/src/runner/{secrets,home_sources}.rs` |

### Institutional Learnings

- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`:
  `tools` is in hashed, stored specs. Keep the stored fields; stop only the
  input and the production of new values.
- `docs/solutions/design-patterns/offer-and-consumer-must-share-one-predicate-comment-after-loss-2026-11-22.md`:
  one shared rule decides whether a runtime can run.
- `docs/solutions/logic-errors/gate-queue-entries-outlive-runner-problems-and-bad-files-2026-11-18.md`:
  test the recovery after a hold, not only the hold.
- `docs/solutions/architecture-patterns/auto-resume-policy-for-lost-workloads-2026-10-11.md`:
  a new wire enum variant needs a `#[serde(other)]` fallback in readers.
- `docs/residual-review-findings/feat-task-image-update-check.md`: #235 (the
  untrusted-server check ignores `image_components`) is closed by U7,
  because U7 extends host files to a second workload.

External research is not needed: every layer has a direct local pattern.

---

## Key Technical Decisions

- **Files.** `{catalog}/runtime/runtime-runner.yaml` and
  `{catalog}/runtime/runtime-automation.yaml` hold `base` and `components`
  (names). A component is `{catalog}/runtime/components/<name>/component.yaml`
  with `install`, `version`, `secrets`, `home`; its script paths are relative
  to its folder. The folder name is the component name, so a file cannot
  disagree with the list.
- **Set components.** `prefix/name` reads
  `{catalog}/sets/<prefix>/components/<name>/component.yaml`. The set format
  does not change, because a component is already a folder. A set component
  without this file is an error that names the set. The script source
  `{ set: … }` is removed: a component file has no use for it. The `prefix/`
  in the runtime file now marks the origin, so an automatic check still runs
  no changed `version` script of a set before the owner accepts it.
- **The record stays version 1.** A record without `tools` and image-level
  `secrets` is a valid version 1 record, so a mixed installation still runs
  tasks. A publication with either field is refused. Only a component name
  with a `/` is new; an older controller refuses it by name.
- **One state directory for each runtime.** The runner keeps
  `{state}/narsor-image/`; automations use `{state}/narsor-image/automation/`.
  Check, skips, pending build, generation and lock are then separate without
  a new format, and the runner's state survives the update.
- **One record file and one route for each runtime.** The runner keeps
  `task-image.json` and `/control/v1/task-image`. Automations get
  `automation-image.json` and `/control/v1/automation-image`. A query
  parameter is not safe: an older server would ignore it and store the
  automation image as the task image.
- **A build reuses the published image when nothing in it changes (R15).**
  The published record already has what decides this: base reference and
  digest, user, versions, and name and `script_hash` of each component in
  order. Components without an install script are left out of the comparison.
  The place must fit too: a registry reference only for a registry target
  (and below the prefix of `--push`), a local id only for a local target with
  the same daemon id. When Docker answers and does not have the local image,
  a build runs.
- **Reuse works without Docker.** With an unchanged base reference and no
  Docker, the published base digest stays and a warning says that the base
  was not checked. The check stores in the state whether a build would reuse
  the image, and all clients read this one flag before they refuse a build
  because of Docker or a missing registry prefix.
- **A task is outdated when its access differs.** The list of outdated tasks
  compares the component secrets and host files too, not only the image
  reference. Otherwise a removed secret stays in open tasks without a sign.
- **The wanted worker is image plus components.** The heartbeat answer
  carries the components' secrets and host files. A digest of all of them
  is the worker's identity, so a publication that changes only secrets
  replaces the worker. The run in progress is then lost and is not a
  failure, as with a new image today.
- **The worker reports missing values with each claim.** The controller on
  Kubernetes cannot read Secrets, but the worker sees the mounted files in
  both modes. The claim gets an optional body with the missing names. The
  server gives such a worker no run and holds the queues with the names. A
  claim without the body comes from an older worker: when the runtime has
  secrets or host files, the server holds too and asks for an update. The
  report is kept in memory and dropped with the worker's credential. The
  server decides from the body of the claim itself, so a restart is safe.
- **The Kubernetes worker follows its secrets.** It mirrors the mounted
  Secret into its private directory before each claim. Today it copies once
  at start, and an added value would never end the hold.
- **HOME is prepared before each claim.** Runs are strictly sequential. The
  worker writes each `file` secret as a new 0600 file and copies the host
  files into the shared in-memory HOME, and removes what a script left at a
  target. It uses no links: a script could change the source through them. A
  failure is reported in the claim body like a missing value and holds the
  queues; after the claim it would count as a failed run.
- **Host files reach the Docker worker through a mirrored directory.** The
  controller copies them into the worker's own directory at creation and at
  each observation, as it does with secrets. A direct mount of one file would
  keep the old content after an editor replaces the file.
- **An automation's own secret wins, and both values are masked.** The
  script can still read the component's value from the worker's directory.
- **`narsor-cli` is mounted next to the worker in Docker mode.** The script
  `PATH` already starts with this directory. The `server` role installs the
  program, and the controller checks that the file exists before it creates
  the worker.

---

## Open Questions

### Resolved During Planning

- File names, set components, `file` delivery, host files, missing values on
  Kubernetes, the program in Docker mode: see the decisions above.
- The `tool` field of profile secrets: it stays. It is a label and part of
  hashed specs.
- Fetch secrets of sets: the server refuses the publication of an automation
  record in which a set component names a fetch secret of a registered set.
  The same rule exists for set automations.

### Deferred to Implementation

- Whether the process mode delivers the record's secrets today or only lists
  them. In both cases U5 leaves them out.
- The exact split of the shared host-file code between the runner and the
  worker.

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for review, not implementation specification. The implementing agent should treat it as context, not code to reproduce.*

```mermaid
sequenceDiagram
    participant O as Owner (client)
    participant S as Server
    participant C as Controller
    participant W as Automation worker
    O->>S: PUT /control/v1/automation-image (record)
    C->>S: heartbeat
    S-->>C: wanted worker: image, secrets, host files
    C->>W: create (deliveries as arguments)
    loop before each claim
        W->>W: mirror secrets, look for each value, prepare HOME
        W->>S: claim { missing_secrets, problem }
        alt a value is missing or HOME cannot be prepared
            S-->>W: no run
            S->>S: hold the queues, show the names
        else all present
            S-->>W: run
            W->>W: run the script, mask
        end
    end
```

---

## Implementation Units

```mermaid
flowchart LR
    U1 --> U2 --> U3 --> U4
    U1 --> U5
    U3 --> U5
    U3 --> U6 --> U7
    U1 --> U8
    U7 --> U9
    U4 & U5 & U7 & U8 & U9 --> U10
```

### Phase 1: definitions, build and publication

### U1. Runtime and component files

**Goal:** Two runtime files with component names, component files, and the
refusal of the old format.

**Requirements:** R1, R2, R3, R4, R5, R18, R19, R20, R21

**Dependencies:** None

**Files:**
- Modify: `crates/narsor-model/src/domain/runtime_catalog.rs`, `crates/narsor-model/src/domain/environment.rs`, `crates/narsor-model/src/domain/task_image_record.rs`, `crates/narsor-shared/src/catalog_paths.rs`
- Modify: `examples/catalog/runtime/`, `src/cli/init.rs`
- Test: in-file tests of `runtime_catalog.rs` and `task_image_record.rs`, tests of `src/cli/init.rs`

**Approach:**
- One loader takes the catalogue directory and a `RuntimeKind` and returns
  the sealed definition or all its problems.
- A `runtime.yaml` or `runtime.yml` that is still there is an error, also
  next to the new files. Its text covers component files,
  `task_image.secrets`, `narsor-cli`, `tools` and `{ set: … }` scripts (the
  set must supply `component.yaml` first).
- The loader also returns which components come from a set.
- The entry `narsor-cli` without a component file is refused with "delete it".
- Duplicate delivery targets stay refused inside one runtime.
- For a component of `runtime-automation`, an environment variable must also
  match the rule of the worker (`[A-Z_][A-Z0-9_]*`).
- `init` writes both runtime files and the example component folders.

**Patterns to follow:** `refuse_bundle`, `read_inside`, `split_qualified`.

**Test scenarios:**
- Happy path: a component with install, version and a secret, named in both files, seals the same in both.
- Happy path: Covers AE2. A component with only a secret is valid and seals without an install script.
- Happy path: `team/glab` reads the set's `component.yaml` and its script.
- Error path: Covers AE8. A component with neither script nor secret is an error that names it, also when it has only `home`.
- Error path: Covers AE7. A `runtime.yaml` with component entries fails with the migration text.
- Error path: an unknown name, a set component without `component.yaml`, and a set component with `home` are each refused by name.

**Verification:** The example catalogue loads for both kinds.

---

### U2. Check and build for one runtime

**Goal:** The one-shot check and build work on one runtime with its own
state, and a change of secrets needs no image build.

**Requirements:** R13, R14, R15, R18, R20, R21

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-shared/src/task_image_state.rs`, `crates/narsor-docker/src/task_image.rs`, `crates/narsor-controller/src/local/image_command.rs`, `crates/narsor-controller/src/local/container/image.rs`
- Test: `crates/narsor-docker/src/task_image/check_tests.rs`, `crates/narsor-controller/src/local/image_command/tests.rs`

**Approach:**
- `--runtime` selects the kind, `--definition` the file.
- Components without an install script stay out of the Dockerfile, the build
  arguments and the comparison for reuse. A runtime with no install script at all is a
  ready image.
- The build argument name of a component must not collide between
  `team/glab` and `team-glab`.
- The check reports a secret that a component adds or removes as its own
  finding. A build refuses a set component's secret that the owner was not
  shown (see Assumptions).
- The early "Docker is not available" exit moves after the reuse decision.
- Garbage collection keeps the published and pending images of both states.

**Test scenarios:**
- Happy path: with a base named by tag and no Docker, a new secret-only component makes a proposal, and the build reuses the published image and its base digest.
- Edge case: a local image that Docker no longer has, and a change from a local to a registry target, each run a build.
- Error path: an automatic check does not run a changed `version` script of `team/glab`; a build refuses a secret that the set added after the last check.
- Happy path: a changed install script builds an image.
- Integration: a build for automations leaves the runner's pending build and last check untouched.
- Edge case: garbage collection keeps the published automation image while only the runner is rebuilt.
- Error path: Covers AE7. With an old `runtime.yaml`, build writes no state and starts no Docker build.

**Verification:** Both kinds check and build independently in the tests.

---

### U3. Published record for each runtime

**Goal:** The server stores and serves two independent records.

**Requirements:** R4, R13, R14, R21

**Dependencies:** U1, U2

**Files:**
- Modify: `crates/narsor-protocol/src/controller/task_image.rs`, `crates/narsor-engine/src/controller_protocol/service/task_image.rs`, `crates/narsor-store/src/paths.rs`, `crates/narsor-server/src/api/routes/control/task_image.rs`, `crates/narsor-api-client/src/api/client.rs`
- Test: `crates/narsor-server/src/api/routes/control/task_image_tests.rs`, `tests/integration/task_image_publish.rs`

**Approach:**
- The same handler serves both paths with a kind. Generations are separate.
- A publication with `tools` or image-level `secrets` is refused. A stored
  record with them is still read.
- The server refuses an automation record that takes a set's fetch secret
  through a component of a set.

**Test scenarios:**
- Happy path: publishing the automation record leaves the runner's record and generation unchanged, and the reverse.
- Edge case: a stored version 1 record with `tools` and `secrets` still loads.
- Error path: a publication with `tools` is refused with the reason.
- Error path: a wrong `expected_generation` for one kind is a conflict for this kind only.
- Error path: a set component that names a registered fetch secret is refused.

**Verification:** Both routes round-trip against a real server in the tests.

---

### U4. Clients: CLI, TUI and web

**Goal:** Every client shows and changes the two runtimes separately.

**Requirements:** R13, R16

**Dependencies:** U2, U3

**Files:**
- Modify: `crates/narsor-api-client/src/task_image.rs`, `src/cli/mod.rs`, `src/cli/commands/image.rs`, `src/tui/task_app/task_image.rs`, `src/tui/task_app/view_menu.rs`, `src/tui/task_app/background.rs`, `src/tui/task_app/actions.rs`, `crates/narsor-web/src/task_image.rs`, `crates/narsor-web/ui/js/api.js`, `crates/narsor-web/ui/js/ui/task_image.js`
- Test: `tests/integration/cli_image.rs`, in-file tests of the TUI and web modules, `crates/narsor-web/ui-tests/task_image.test.mjs`

**Approach:**
- `TaskImageFlow` is created for one kind; a frontend holds two.
- A runtime without a definition file and without a record is "not defined":
  no proposal and exit code 0, so an instance without automations sees no
  noise.
- Every proposal, build line and problem names its runtime.
- The outdated-task list exists only for the runner. The task summary gains
  what is needed to compare secrets and host files.
- The reuse flag of the state replaces the Docker refusals in the flow, the
  CLI, the TUI and the web.

**Test scenarios:**
- Happy path: `image check` without the flag prints both runtimes and exits with 3 when one has a proposal.
- Happy path: publishing the automation image lists no outdated tasks.
- Happy path: removing a secret-only component keeps the image and still lists an open task as outdated.
- Edge case: with a reusable image, a build goes through while the controller's Docker does not answer.
- Edge case: without `runtime-automation.yaml` and record, the check of both exits with 0.
- Error path: `image build` without `--runtime` is a usage error that names both values.
- Integration: the web gateway starts the check of the requested runtime only.

**Verification:** The Rust tests and `node --test` for the web UI pass.

### Phase 2: tasks and automations

### U5. Tasks use only the runner runtime

**Goal:** A task gets its image, secrets and host files from the runner's
record and nothing from the automations.

**Requirements:** R6, R7, R17, R19, R21

**Dependencies:** U1, U3

**Files:**
- Modify: `crates/narsor-controller-runtime/src/environment/assemble.rs`, `crates/narsor-controller-runtime/src/environment/profile.rs`, `crates/narsor-controller/src/local/backend.rs`
- Test: `crates/narsor-controller-runtime/src/environment/tests.rs`, `crates/narsor-controller/src/local/container/tests.rs`

**Approach:**
- A profile with `tools` stops the task with the text "add `gh` as a
  component of `runtime-runner`". The stored `tools` fields stay.
- Without an image user (process mode) no secret of the record is added.
- `check_home_sources` reads the new files.
- Image-level secrets are read only from a record stored before the update.

**Execution note:** Add a persisted-spec fixture with non-empty
`image_components` before the change.

**Test scenarios:**
- Happy path: Covers AE1, AE2. With both records present, the task has only the secrets of the runner's components.
- Error path: Covers AE10. A profile with `tools: [gh]` stops the task and names the component.
- Edge case: a stored record with image-level secrets still delivers them.
- Edge case: in process mode the environment has no secret of a record.
- Integration: stored launch specs with tool images still verify their digest.

**Verification:** The persisted fixtures pass unchanged.

---

### U6. The wanted worker and the hold of the queues

**Goal:** Automations run only from their own runtime and wait visibly.

**Requirements:** R12, R14, R16

**Dependencies:** U3

**Files:**
- Modify: `crates/narsor-protocol/src/controller/enrollment.rs`, `crates/narsor-protocol/src/controller/observer.rs`, `crates/narsor-engine/src/controller_protocol/service/automation_worker.rs`, `crates/narsor-engine/src/controller_protocol/service/observers/schedule.rs`, `crates/narsor-engine/src/controller_protocol/service/observers/claim_wait.rs`, `crates/narsor-server/src/controller_protocol/observer_http.rs`, `crates/narsor-controller-runtime/src/automation_worker.rs`, `crates/narsor-controller-runtime/src/backend.rs`
- Test: `crates/narsor-engine/src/controller_protocol/service/observers/tests.rs`, `crates/narsor-controller-runtime/src/controller.rs`

**Approach:**
- `hold_at` gets, in this order: the runtime is not published, the worker is
  older than the runtime needs, a value is missing or HOME cannot be
  prepared.
- The worker's identity is separate from its image reference, which the
  garbage collection reads from `worker.json`.
- Reported names are checked and bounded before they are shown, like
  `stored_worker_report`.
- The missing text names the secret and
  `narsor-cli secret set <name> --runtime automation`, or the Kubernetes
  Secret.

**Test scenarios:**
- Happy path: Covers AE5. A new runner record does not change the wanted worker.
- Happy path: a record that differs only in secrets replaces the worker.
- Error path: Covers AE6. With only the runner published, queues hold, name `runtime-automation`, and count no failure.
- Error path: Covers AE4. A claim that reports `gitlab-token` gets no run; the queue names it; the next claim without missing names gets the run.
- Edge case: a claim without a body holds only when the runtime has secrets or host files.

**Verification:** No held run ever appears in the failure count.

---

### U7. Component secrets and host files in the worker

**Goal:** Every script gets the component secrets and host files, masked and
overridable by its automation.

**Requirements:** R6, R8, R9, R11, R12, R19

**Dependencies:** U6

**Files:**
- Modify: `crates/narsor-observer-worker/src/worker.rs`, `crates/narsor-observer-worker/src/cli.rs`, `crates/narsor-controller/src/local/container/automation_worker.rs`, `crates/narsor-controller/src/kubernetes/automation_worker.rs`, `crates/narsor-controller/src/local/untrusted.rs`, `crates/narsor-runner/src/runner/home_sources.rs`
- Test: in-file tests of `worker.rs`, `crates/narsor-controller/src/local/container/tests.rs`, `tests/integration/kubernetes_adapter.rs`

**Approach:**
- Deliveries reach the worker as arguments in the form that the runner
  already uses (`name=env:VAR`, `name=file:path`).
- `file` values are also masked line by line for lines of 8 characters or
  more, because a script usually prints one line of a file.
- The Docker controller mirrors the host files with the checks and protected
  directories of a task. Kubernetes and a control plane beyond this machine
  refuse them; the refusal is the worker's visible problem.
- `UntrustedServer::check` also refuses `home` in `image_components` (#235).

**Test scenarios:**
- Happy path: Covers AE1. A script reads the automations' value of `GITLAB_TOKEN`.
- Happy path: Covers AE3. One automation's own secret wins; the next run of another automation gets the component's value; both values are masked.
- Happy path: a `file` secret is at its path in HOME for every run, also after a script deleted it, overwrote it or left a directory there.
- Error path: Covers AE4. A missing value makes the claim report the name; after the file appears in the source of a running worker, the next claim does not.
- Error path: a deleted host file holds the queues and counts no failure; a host file replaced by rename reaches the next run.
- Error path: a record with `home` on Kubernetes gives a visible problem and creates no Pod.
- Edge case: one line of a multi-line `file` secret in stderr is masked.

**Verification:** No test output contains an unmasked fixture value.

---

### U8. `narsor-cli` for automation scripts

**Goal:** The program of the installed release is always next to the worker.

**Requirements:** R20, R22, R23

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-controller/src/local/container/automation_worker.rs`, `crates/narsor-docker/src/task_image.rs`, `dist/install.sh`
- Test: `crates/narsor-controller/src/local/container/tests.rs`, existing tests of `dist/install.sh`

**Approach:** Remove the built-in component from the image build. Mount the
program read-only. A missing file is a clear problem before the container
starts. Kubernetes already takes it from the runtime bundle.

**Test scenarios:**
- Happy path: Covers AE9, AE12. The container request mounts the host's `narsor-cli` beside the worker.
- Error path: without the file, the worker problem names the file and the fix.
- Happy path: Covers AE9. The `server` role without frontends installs `narsor-cli`.
- Test expectation for AE11: none -- the program is only a file on `PATH`; nothing checks its use.

**Verification:** The install tests list the program for the `server` role.

---

### U9. `secret set` for a runtime

**Goal:** One command stores a value for the runtime the owner names.

**Requirements:** R10, R12

**Dependencies:** U7

**Files:**
- Modify: `src/cli/mod.rs`, `src/cli/commands/secret.rs`, `crates/narsor-controller/src/local.rs`, `crates/narsor-server/src/runtime.rs`, `crates/narsor-shared/src/config/resolve.rs`, `crates/narsor-controller/src/local/container/secrets.rs`
- Test: `tests/integration/secret_store.rs`, `tests/integration/server_config.rs`

**Approach:**
- `--runtime automation` writes to `server.observer.secrets_dir`. When it is
  unset, server and command use the same default directory below the state
  root, resolved by one shared function. The server creates the default at
  start (0700), because the process-mode worker refuses a missing directory.
- A directory of another user gives a permission error that names the
  directory.

**Test scenarios:**
- Happy path: Covers AE1. The same name set for both runtimes keeps two values.
- Happy path: with the setting unset, the server passes the directory that the command wrote to.
- Edge case: a process-mode server without the setting and without values starts its worker.
- Error path: without `--runtime` the command stores nothing and names both values.
- Edge case: the stored file has mode 0600 and the directory 0700.

**Verification:** A value set by the command is seen by the worker's copy.

### Phase 3: documentation

### U10. Documentation and migration

**Goal:** The documentation describes only the two runtimes and gives the
migration steps.

**Requirements:** R18, R20

**Dependencies:** U4, U5, U7, U8, U9

**Files:**
- Modify: `docs/user/{task-image,local-docker,automations,catalogue,cli,configuration,kubernetes,web,tui}.md`, `docs/operations/{updates,observer-worker,container-images,server}.md`, `docs/install/{linux,server,kubernetes}.md`, `docs/dev/{architecture,components}.md`
- Modify: `docs/follow-ups/2026-11-21-per-workflow-secrets.md`, `docs/follow-ups/2026-11-27-observer-worker-outside-server-pod.md`
- Test: the `docs_links` test

**Approach:** The section in `updates.md` gives the order: update, split
`runtime.yaml`, store the automations' values, publish both runtimes, refresh
or close open tasks, delete the automation-only values from the runner's
store, and replace tokens that an agent could already read. It
reverses the earlier instruction to add `narsor-cli`. It says that queues
wait until `runtime-automation` is published, and which files a rollback
needs.

**Test expectation:** none -- documentation; `docs_links` checks the links.

**Verification:** No page describes `runtime.yaml`, `task_image.secrets` or
`tools` as current.

---

## System-Wide Impact

- **Interaction graph:** definition, one-shot controller, state, clients,
  server records, heartbeat, worker, queue views.
- **Error propagation:** a missing runtime or value is a hold with a reason,
  never a failed run. A refusal of host files is the worker's problem text.
- **State lifecycle risks:** a publication of `runtime-automation` replaces
  the worker and loses the run in progress; the loss is not a failure.
- **API surface parity:** CLI, TUI and web get the same runtime selection.
- **Unchanged invariants:** the run token, the script contract, the two
  Kubernetes Secrets and the admission policies, the harness and Git secrets
  of tasks, and the digests of stored specs.

---

## Risks & Dependencies

| Risk | Mitigation |
| --- | --- |
| A value reaches the wrong runtime | Separate stores with no fallback; tests in both directions (U5, U7). A security specialist must review the result before release. |
| Queues stop after the update until the owner acts | Required by R16. The queue reason names the step, and `updates.md` puts it first. |
| Every script can read every component secret of the automations | Accepted in the origin document. `docs/user/automations.md` says so and names set automations and host files. |
| Stored specs stop verifying after the removal of `tools` | Stored fields stay; persisted fixtures cover them. |
| An older controller or worker runs without component secrets | The claim without a body is held (U6). Update order: server, controllers, clients. |
| Large change over many crates | One commit for each unit; the workspace tests after each phase. |

---

## Documentation / Operational Notes

- The update is breaking for the catalogue, `secret set`, the image commands
  and `image … --runtime <FILE>`.
- The kind smoke test and the tests with a real Docker daemon are not part of
  `cargo test --workspace`; the pull request must say whether they ran.

---

## Sources & References

- **Origin document:** [2026-12-22-runner-and-automation-runtimes-requirements.md](../brainstorms/2026-12-22-runner-and-automation-runtimes-requirements.md)
- Earlier plan: [2026-12-22-001-feat-automation-worker-in-task-image-plan.md](2026-12-22-001-feat-automation-worker-in-task-image-plan.md)
- Pull requests: #243, #257, #258. Issues: #235, #240, #244.
