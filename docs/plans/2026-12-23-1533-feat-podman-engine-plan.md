---
title: Podman as a container engine of the Docker work mode - Plan
type: feat
date: 2026-12-23
topic: podman-engine
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Podman as a container engine of the Docker work mode - Plan

## Goal Capsule

- **Objective:** An operator can run local tasks isolated in containers on a host with only Podman, without giving the Narsor user a root-equivalent `docker` group.
- **Means:** Podman, mainly rootless, becomes a second engine of the existing `controller.local.mode: docker` work mode, behind the unchanged `DockerTransport` trait (KTD1).
- **Product authority:** this Product Contract wins on behaviour; the Planning Contract's KTDs win on mechanism. Rootless Docker stays out of scope.
- **Stop conditions:** stop and report if Podman cannot keep the host uid on task storage with `--userns=keep-id` (R4), or if a change would weaken an option of the run request on either engine (R5).
- **Execution profile:** one PR, six units, dependency order U1 → U2 → U3/U4 → U5 → U6.
- **Open blockers:** none.

---

## Product Contract

### Summary

The Docker work mode gets a configured container engine: `docker` (today's behaviour) or `podman`. With rootless Podman the host uid is kept inside the container, so task storage keeps its owner. Everything else of the work mode (hardening, host network, mounts, task images, secrets, garbage collection, D58 resume) behaves the same on both engines.

### Problem Frame

The Docker work mode (D81 in `docs/dev/architecture.md`) accepts only a rootful Docker daemon. The availability check refuses rootless Docker and Podman (`crates/narsor-docker/src/docker.rs`), because their uid mapping breaks the ownership of task storage. Two costs follow. A user who may run the work mode is in the `docker` group, which is root on the host (`docs/user/local-docker.md` warns about this). A host with only Podman, such as RHEL or Fedora, cannot use the work mode at all and falls back to host processes that see the whole file system. The original plan (`docs/plans/2026-11-21-001-feat-local-docker-work-mode-plan.md`) deferred Podman with `--userns=keep-id` as the expected route.

### Key Decisions

- **Podman only; rootless Docker stays refused.** Rootless Docker cannot keep the host uid (only `--user 0` maps to the host user, and Claude Code refuses bypass permissions as root) and its host network is the RootlessKit namespace, not the host's. Governs R9. (session-settled: user-directed — chosen over also supporting rootless Docker: it needs root in the container and a network workaround, a different security model.)
- **The native `podman` CLI, not the Docker CLI against `podman.socket`.** The socket route needs the Docker CLI on Podman-only hosts and a `userns=keep-id` default in `containers.conf` that changes every container of the user. Governs R3.
- **The engine is configured, not detected at each start.** Images and the daemon identity belong to one engine; a silent switch would orphan built images and refuse recorded resumes. Governs R1, R2.
- **The mode keeps its name `docker`.** Podman is an engine of that mode. Renaming the mode (for example to `container`) would need a configuration migration and is deferred.
- **Missing linger warns, it does not block.** A lost container is already a resumable workload loss (D58); a hard refusal would block hosts where the daemon runs in a long-lived session anyway. Governs R7.

### Requirements

**Engine selection**

- R1. The local controller's configuration names the engine of the Docker work mode, `docker` or `podman`; an absent value means `docker`, so existing configurations do not change.
- R2. `narsor-cli init`, when it writes the Docker work mode, detects which engine the host has (Podman, rootful Docker, or both) and writes the engine explicitly; with both present it prefers rootful Docker unless the operator chooses otherwise.
- R3. Every component that calls the engine today uses the configured engine: the runner containers, the automation worker containers, the image build job, and `narsor-cli image build`, `push` and `refresh`.

**Container behaviour on Podman**

- R4. With rootless Podman, files a task writes on task storage are owned by the host user of the daemon, the same as with rootful Docker.
- R5. A container on Podman gets the same hardening, host network, mounts, memory directories, environment allowlist and labels as on Docker (KTD5 of D81); no option of the run request becomes weaker on Podman.
- R6. Observation, events, logs, image labels, garbage collection, the registry digest check and the daemon identity check work on Podman with the same outcomes as on Docker, including the D58 resume of a container removed from outside.

**Availability and operator guidance**

- R7. When the engine is rootless Podman and the daemon's user has no systemd linger, `narsor-cli init` and the controller start log a warning that logout or a service stop ends running tasks.
- R8. A Podman older than the supported minimum version is refused with a readable problem that names the found and the needed version.
- R9. Rootless Docker is still refused; the problem tells the operator to use Podman or rootful Docker. A `docker` command that is really Podman (the `podman-docker` shim) is recognised as Podman and is not refused as rootless Docker.
- R10. Rootful Podman works when the daemon itself runs as root; it gets no separate handling beyond R1–R9.

**Documentation**

- R11. `docs/user/local-docker.md`, `docs/install/linux.md` and D81 describe Podman as a supported engine, its requirements (minimum version, linger), and remove the "Podman is not supported" statements.

### Acceptance Examples

- AE1. **Covers R4.** Given rootless Podman as engine, when a task's agent creates a file on task storage, then on the host the file belongs to the daemon's user and the host-side reader and archive can read and remove it.
- AE2. **Covers R1, R3.** Given a configuration with no engine set on a rootful Docker host, when the daemon starts, then it behaves as before this change and uses the `docker` command.
- AE3. **Covers R7.** Given rootless Podman without linger, when the controller starts, then the log has one warning about linger and tasks still start.
- AE4. **Covers R9.** Given `docker` is the `podman-docker` shim and the engine is `docker`, when the availability check runs, then the problem says the host has Podman and that the engine should be set to `podman`.
- AE5. **Covers R6.** Given a running task container on Podman, when someone removes it with `podman rm -f`, then the controller sees a workload loss and resumes the task on the same image.

### Scope Boundaries

- Rootless Docker (see Key Decisions).
- Renaming the work mode `docker`.
- Kubernetes backends; they do not use the local engine.
- Dropping the host network or a Unix-socket forwarder for the control plane.
- A systemd unit or automatic `loginctl enable-linger`; Narsor only warns (R7).
- A test run against a real Podman in CI; a real-Podman test may exist as `#[ignore]`d.

### Dependencies / Assumptions

- The daemon of the `local` role runs as the operator's own user, so rootless Podman uses that user's image storage; `narsor-cli image build` must run as the same user (the daemon identity check already guards a mismatch).
- Assumption (not verified on a real host): rootless Podman `--network host` joins the host network namespace, so the runner reaches the local daemon as it does under Docker.
- Assumption: Podman's `--init`, `--cap-drop ALL`, `--security-opt no-new-privileges`, `--pull never` and tmpfs options accept the values the run request uses today.

### Outstanding Questions

The five questions deferred to planning are resolved: the minimum version in KTD4, the daemon identity in KTD5 and KTD6, the registry digest in KTD7, the shim detection in KTD4, and the passwd entry in KTD10.

### Sources / Research

- `crates/narsor-docker/src/docker.rs` — the transport, `run_args`, `parse_info` and the rootless refusal.
- `crates/narsor-docker/src/docker_fake.rs` — the fake the contract suite runs on.
- `crates/narsor-controller/src/local/docker_check.rs`, `local/container/`, `local/image_command.rs` — the callers of the transport.
- `docs/dev/architecture.md` D81 — the work mode decision that lists Podman as rejected.
- `docs/plans/2026-11-21-001-feat-local-docker-work-mode-plan.md` — the deferral of Podman with `--userns=keep-id`.
- `docs/user/local-docker.md` — operator guide to update.

**Product Contract preservation:** Product Contract unchanged; the deferred planning questions now point to the KTDs that answer them.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **One CLI transport, parameterised by engine.** `DockerCli` in `crates/narsor-docker/src/docker.rs` gets a `ContainerEngine` (`Docker`, `Podman`) that picks the program and the engine-specific deltas of KTD3–KTD9; the `DockerTransport` trait and `FakeDocker` stay as they are. A second transport type would duplicate the timeout, process-group and output handling that both engines share. The enum lives in `narsor-shared` next to `LocalMode` (`narsor-docker` already depends on it). Governs R3.
- KTD2. **The setting is `controller.local.engine: docker | podman`, default `docker`.** `controller.local.docker` cannot hold it: `is_removed_group` in `crates/narsor-shared/src/config/settings.rs` treats that section as one that only holds removed keys. The value is checked with `one_of` like `controller.local.mode`, and the setting is read only in Docker mode. Governs R1.
- KTD3. **Podman runs add `--userns=keep-id` when the controller runs rootless (effective uid not 0); every other `run` option stays the same.** `--user <uid>:<gid>` stays, so the container user is the host user (R4). Rootful Podman rejects `keep-id`, so a controller running as root omits it (R10). `run_args` stays the one owner of the hardening (R5).
- KTD4. **The availability check per engine.** Docker: `docker --version` first; output that starts with `podman` is the `podman-docker` shim and gives a new `DockerError::PodmanShim` that tells the operator to set `controller.local.engine: podman` (R9, AE4). Then today's `info` check, which still refuses rootless Docker with a message naming Podman as the alternative. Podman: `podman info` with a template for the version and `Host.Security.Rootless`; versions below 4.4 give `DockerError::TooOld { found, needed }` (R8). 4.4 is the floor because RHEL 8.8 and 9.2 ship it and it has the `keep-id`, `--pull never`, `events --format json` and `--digestfile` behaviour this plan uses.
- KTD5. **The Podman daemon id is `podman-` plus the first 32 hex digits of SHA-256 over `/etc/machine-id`, `Host.Hostname` and `Store.GraphRoot` from `podman info`.** Rootless Podman has no daemon id. The graph root names the user's image store, and the machine id separates cloned hosts that share a hostname and home path. Without the machine id, such hosts would get one id and the client would publish a local image to a controller that does not have it. The value passes `daemon_id_problem` in `crates/narsor-protocol/src/controller/task_image.rs` unchanged. A host rename changes the id, which only sends the next build down the registry path. The client (KTD6) uses the same derivation, so it lives in one function both crates call.
- KTD6. **The client compares the controller's id against the ids of both engines; there is no wire change.** `DockerDaemon::daemon_id` in `crates/narsor-api-client/src/task_image.rs` becomes a list (Docker's `info` id and the KTD5 id, each when its CLI answers) and `PublicationTarget::resolve` matches any of them. Adding an `engine` field to `ImageCapability` was rejected: it touches a stored heartbeat type for a fact the id already identifies.
- KTD7. **The Podman registry digest uses `skopeo inspect --format '{{.Digest}}' docker://<ref>`.** Podman has no `buildx imagetools`. A missing `skopeo` reads as `NotInstalled`, so the base check gives its existing "cannot read the digest of the base image" warning rather than failing (`crates/narsor-docker/src/task_image.rs`, around `registry_digest`).
- KTD8. **Podman events are normalised to Docker's.** Filters `event=start|died|remove|oom`; the JSON line's `Status`, `Name` and `Attributes` become `ContainerEvent` with `died` → `die` and `remove` → `destroy`, so `follow_container_events` callers see the same actions on both engines (R6, AE5).
- KTD9. **Podman outputs are normalised at the parser boundary.** Image ids without `sha256:` get the prefix, so published local image ids keep their shape. Container states `configured` and `initialized` read as Starting, and `stopped` and `stopping` as Exited. `push` passes `--digestfile` into a temporary file, because Podman prints no digest. Podman error texts are added to `classify_failure`: `image not known` as Missing, and `cannot connect to podman` or `unable to connect to podman` as Unreachable. Error messages and `command_line` name the engine's program, not the literal `docker`.
- KTD10. **The task image keeps its passwd and group entry.** `keep-id` adds an entry only when the image has none, and one Dockerfile for both engines keeps the definition hash engine-independent.
- KTD12. **Podman containers run with `--security-opt label=disable`.** On SELinux-enforcing hosts (RHEL, Fedora) Podman confines containers by default and denies bind mounts of task storage. Docker runs without SELinux separation by default, so this keeps parity with Docker and weakens nothing R5 compares against. Relabelling the mounts (`:z` or `relabel=shared`) was rejected: it rewrites host labels of the runner binary, the configuration file and the user's local workspace sources. Governs R4, R5.
- KTD11. **The linger check reads `/var/lib/systemd/linger/<user>` through an injected lookup.** It runs only for Podman when the effective uid is not 0. It logs one warning at controller start and prints one at `init`, and never blocks (R7, AE3).

### High-Level Technical Design

The engine is read once and passed into the one transport; every caller keeps calling `DockerTransport`.

```mermaid
flowchart TB
  CFG[controller.local.engine] --> START[controller start: local.rs]
  CFG --> HELPER[narsor-controller local docker check / image check / image build]
  INIT[narsor-cli init] -->|local docker check --engine e| HELPER
  START --> CLI[DockerCli with ContainerEngine]
  HELPER --> CLI
  CLI -->|Docker| D[docker CLI]
  CLI -->|Podman| P[podman CLI and skopeo]
  CLIENT[narsor-cli image flow] --> IDS[local ids: docker info id, podman id]
  IDS --> RESOLVE[PublicationTarget::resolve matches any id]
```

### Assumptions

- Rootless Podman `--network host` joins the host's network namespace, so the runner reaches the local daemon as under Docker. A real-Podman `#[ignore]`d test checks this.
- `skopeo inspect` `.Digest` of a multi-platform tag is the index digest, as `buildx imagetools` gives. The `#[ignore]`d test checks this against a public multi-platform image. If it does not hold, the base check warns and does not compare (KTD7).
- `--init` on Podman needs `catatonit` installed, as Podman packages normally provide. Without it the run fails with Podman's own message, which `classify_failure` passes on.
- The daemon of the `local` role runs as the operator's user, so `narsor-cli image build` and the controller share one rootless image store.

### Sequencing

U1 creates the setting and the enum that every later unit uses. U2 makes the transport engine-aware. U3 and U4 wire it into the controller and the client and do not depend on each other. U5 wires it into `init` and follows U3, whose `local docker check --engine` it calls. U6 documents the finished behaviour.

---

## Implementation Units

### U1. Engine setting

- **Goal:** `controller.local.engine` exists, is validated, and resolves to a `ContainerEngine`.
- **Requirements:** R1; KTD1, KTD2.
- **Dependencies:** none.
- **Files:** `crates/narsor-shared/src/config/settings.rs`, `crates/narsor-shared/src/config/file.rs`, `crates/narsor-shared/src/config/resolve.rs`, `crates/narsor-shared/src/config/local_controller.rs`; tests in the existing test modules of those files.
- **Approach:**
  1. Add the `LocalEngine` setting key with the `controller.local.engine` path, the `LOCAL_ENGINES` values and the built-in `docker`, mirroring `LocalMode`.
  2. Add `ContainerEngine` with `as_str` and `Resolved::local_engine()`.
  3. The setting is in the controller scope, so the server forwards its variable without new code.
- **Patterns to follow:** `SettingKey::LocalMode`, `LOCAL_MODES`, `Resolved::local_mode`.
- **Test scenarios:**
  - An absent setting resolves to Docker, and `podman` from the file or `NARSOR_CONTROLLER__LOCAL__ENGINE` resolves to Podman (table-driven). Covers AE2.
  - `controller.local.engine: lxc` is refused with a problem that names the allowed values.
- **Verification:** the configuration tests pass and `--check-config` reports a bad engine.

### U2. Engine-aware transport

- **Goal:** `DockerCli` runs either engine with the deltas of KTD3–KTD9.
- **Requirements:** R3, R4, R5, R6, R8, R9, R10; KTD1, KTD3–KTD10, KTD12.
- **Dependencies:** U1.
- **Files:** `crates/narsor-docker/src/docker.rs`, `crates/narsor-docker/src/docker_fake.rs` (only if `DockerError` variants need fake setters), tests in the `docker.rs` test module.
- **Approach:**
  1. Replace `Default` with a constructor that takes the engine. Keep a `docker` default only if callers would otherwise need a placeholder.
  2. Pass the engine and the rootless flag into `run_args`, `container_events_args`, `parse_container_event`, `container_state`, `parse_image_inspect`, `classify_failure` and the info parsers as plain inputs, so the tests stay pure.
  3. Add `PodmanShim` and `TooOld` to `DockerError`. Each `Display` text names the fix (R8, R9).
  4. Add one `#[ignore]`d real-Podman test: run a container with a task-like request, write a file to a bind mount, check host ownership, then remove the container and see a `destroy` event. Covers AE1 and AE5.
- **Execution note:** test the argument builders and parsers as pure functions with captured engine outputs. Do not use the fake-program script pattern of `availability_check_refuses_rootless_docker` for new tests.
- **Patterns to follow:** the existing `run_args`, `parse_info`, `pushed_digest` tests and their table style.
- **Test scenarios:**
  - `run_args` for Podman rootless contains `--userns=keep-id` with `--user 1000:100` and `--security-opt label=disable` (KTD12), and the Podman rootful and Docker variants have no `--userns`. All three keep `--init`, `--network host`, `--cap-drop ALL`, `--security-opt no-new-privileges`, `--pull never` (table-driven, R5).
  - Podman info `4.9.3` with rootless true is accepted. `4.3.1` gives `TooOld` naming 4.3.1 and 4.4 (R8).
  - Docker `--version` output `podman version 4.9.3` gives `PodmanShim` whose message names `controller.local.engine: podman`. Covers AE4.
  - Docker info with the `rootless` security option is still refused, and the message names Podman (R9).
  - The KTD5 daemon id for a given machine id, hostname and graph root is stable, changes when the machine id changes, starts with `podman-` and passes `daemon_id_problem`.
  - The Podman event lines for `died` and `remove` parse to actions `die` and `destroy` with the name and labels (R6).
  - Podman inspect states `configured`, `stopped` and `exited` map to Starting, Exited and Exited.
  - A Podman image id without a prefix becomes `sha256:<hex>`.
  - `Error: foo: image not known` classifies as Missing.
- **Verification:** `cargo test -p narsor-docker` passes. The ignored real-Podman test passes on a Podman host when run on purpose.

### U3. Controller uses the configured engine

- **Goal:** the controller, its helper commands and the image job use the engine from configuration, and rootless Podman without linger logs a warning.
- **Requirements:** R3, R7, R10; KTD1, KTD11; AE2, AE3.
- **Dependencies:** U2.
- **Files:** `crates/narsor-controller/src/local.rs`, `crates/narsor-controller/src/local/image_command.rs`, tests in `crates/narsor-controller/src/local.rs` and `crates/narsor-controller/src/local/image_command/tests.rs`.
- **Approach:**
  1. Build the transport once from `config.local_engine()` at controller start (the `Arc<dyn DockerTransport>` near `container_mode`) and in `image_check` and `image_build`.
  2. Give `local docker check` an optional `--engine` that overrides the configured one, for `init` (U5).
  3. Put the linger check in a small function that takes the engine, the effective uid, the user name and a path-exists lookup, and returns the warning text or nothing. Call it at start in Docker mode.
- **Patterns to follow:** `local_setup` mode handling and `docker_check` in `local.rs`.
- **Test scenarios:**
  - The linger function warns for Podman as uid 1000 without the marker. It is silent with the marker, as root, and on Docker (table-driven). Covers AE3.
  - A controller configuration with no engine builds the Docker transport (assert through the transport's reported engine, not internals). Covers AE2.
- **Verification:** the controller tests pass and the `backend_contract::local_docker` suite on `FakeDocker` is unchanged.

### U4. Client matches either engine's daemon

- **Goal:** `narsor-cli image` publishes a local image id when the controller's daemon is this host's Docker or Podman.
- **Requirements:** R3, R6; KTD5, KTD6.
- **Dependencies:** U2 (shares the KTD5 id derivation, exposed from `narsor-docker` or `narsor-shared`).
- **Files:** `crates/narsor-api-client/src/task_image.rs`, `src/cli/commands/image.rs` (constructor only); tests in `crates/narsor-api-client/src/task_image.rs`.
- **Approach:** `LocalDocker` asks both CLIs with the existing 10 s timeout, and a missing program counts as no id. `PublicationTarget::resolve` takes the id list.
- **Patterns to follow:** the existing `PublicationTarget::resolve` tests.
- **Test scenarios:**
  - A capability with a `podman-…` id that is among the local ids resolves to Local, and one with an id that is not resolves to Registry.
  - No local ids and a Docker capability resolve to Registry.
- **Verification:** the api-client tests pass.

### U5. `init` detects and writes the engine

- **Goal:** `narsor-cli init` writes `controller.local.engine` for the Docker work mode after checking which engines answer.
- **Requirements:** R2, R7; KTD4, KTD11.
- **Dependencies:** U3 (`local docker check --engine`).
- **Files:** `src/cli/init.rs` and its test module.
- **Approach:**
  1. Run the check closure for Docker and for Podman.
  2. A new `--docker-engine <docker|podman>` flag selects the engine explicitly.
  3. With both ready, the prompt preselects Docker, and a non-interactive run takes Docker (R2).
  4. With only one ready, take that one.
  5. With neither ready, keep today's "not ready" behaviour with Docker written.
  6. Print the linger warning when Podman is chosen.
  7. Update the help text and the mode descriptions that say "needs rootful Docker".
- **Patterns to follow:** `confirm_docker`, `select_local_mode`, and the `docker_ready` test closures.
- **Test scenarios:**
  - Only Podman ready: `podman` is written (table-driven with the next three rows).
  - Both ready, non-interactive: `docker` is written.
  - Both ready with `--docker-engine podman`: `podman` is written.
  - Neither ready: `docker` is written and a warning is printed.
- **Verification:** the init tests pass, and a written file holds `controller.local.engine`.

### U6. Documentation

- **Goal:** operators can set up Podman from the docs, and no doc still says Podman is unsupported.
- **Requirements:** R11.
- **Dependencies:** U1–U5.
- **Files:** `docs/user/local-docker.md`, `docs/install/linux.md`, `docs/user/configuration.md`, `docs/dev/architecture.md` (D81 amendment note).
- **Approach:** follow `docs/dev/writing-docs.md`. Give Podman one setup section in `local-docker.md` with the minimum version, `loginctl enable-linger`, `skopeo` for the base check, and why Podman avoids the `docker` group. Add the setting row to `configuration.md`. Append "Amended by the Podman engine" to D81, which names KTD3, KTD5 and KTD6 and removes Podman from the rejected list.
- **Test expectation:** the `docs_links` test passes. There is no behaviour change.
- **Verification:** `grep -ri "podman is not supported\|Podman are not supported" docs/` finds nothing.

---

## Verification Contract

| Check | Command or method | Proves |
|---|---|---|
| Workspace tests | `cargo test --workspace` | U1–U6, including `docs_links` and the `FakeDocker` contract suite |
| Build | `cargo build --workspace --bins` | the binaries link with the new transport constructor |
| Real Podman (optional, manual) | the `#[ignore]`d Podman test in `narsor-docker` on a Podman ≥ 4.4 host with SELinux enforcing | AE1, AE5, KTD12, and the network and skopeo assumptions |

---

## Definition of Done

- Every unit's test scenarios exist and pass under `cargo test --workspace`.
- A configuration without `controller.local.engine` behaves exactly as before (AE2), and the existing Docker tests are unchanged except for constructor calls.
- No caller builds `DockerCli` without an engine, and no message hard-codes `docker` where the engine's program runs.
- The docs no longer say that Podman is unsupported.
- Code from abandoned approaches is removed from the diff.
