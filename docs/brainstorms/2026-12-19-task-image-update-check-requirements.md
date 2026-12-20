---
date: 2026-12-19
topic: task-image-update-check
---

# Task image update check and publication

## Summary

Narsor checks on the user's computer whether the task image is current: new
component versions, a new base image, changed scripts. The TUI and the local
`narsor-web` show what changed and offer **Build / Skip these versions /
Later**. A one-shot `narsor-controller` does the check and the build in both
work modes. The result is **published** to the instance through the server
API. `runtime.yaml` leaves the instance's catalog ConfigMap. The runtime
bundle comes from the Narsor version of the instance.

---

## Problem Frame

The task image is defined in `{catalog}/runtime/runtime.yaml` (`task_image`:
a base and components with `install` and `version` scripts). How it stays
current depends on the work mode (`docs/user/local-docker.md`, "Updates";
`docs/user/catalogue.md`, "Task image and digests"):

- **Local Docker mode:** the local controller checks the `version` scripts
  and the base every `controller.local.docker.update_interval` (24 h) and
  rebuilds by itself, without the user knowing.
- **Kubernetes instance:** nothing is checked. The user runs
  `narsor-cli image build --push`, which records `task_image.built` in the
  local `runtime.yaml`, and then copies `runtime.yaml` into the
  `narsor-catalog` ConfigMap with `kubectl`. A new upstream version of a
  component, or a changed script, is not detected: the `fingerprint` covers
  only the YAML text.

The user owns their instance and its catalog (`docs/install/kubernetes.md`,
"Roles"), so the user owns the task image too. Today they get no signal that
it is outdated, and publishing it takes two manual steps and `kubectl`.

`runtime.yaml` in the ConfigMap also holds `bundle`, the image with
`narsor-runner`. The bundle belongs to the Narsor version of the instance,
not to the user's environment. It is written to `runtime.yaml` only when the
instance is first installed (`docs/operations/instance-chart.md`, line 321).
After each Narsor update the user must change it by hand
(`docs/operations/updates.md`, "Kubernetes: publish the runner in the runtime
bundle first").

---

## Actors

- A1. User (instance owner): defines the task image on their computer,
  decides when to build and publish, and refreshes the environment of their
  tasks.
- A2. One-shot `narsor-controller` on the user's computer: checks versions,
  builds, pushes and publishes, then exits.
- A3. Frontends (`narsor-cli`, `narsor` TUI, local `narsor-web`): start A2,
  show its result, and offer the actions.
- A4. Instance (server and its controller, local or Kubernetes): stores the
  published image record and runs tasks on it. It never builds and never
  runs component scripts.
- A5. Narsor administrator: sets the Narsor version of an instance. With
  this change the same step also sets the bundle.

---

## Key Flows

- F1. Periodic check and build
  - **Trigger:** the TUI or a local `narsor-web` starts, or runs, and the
    last check is older than the check interval (24 h by default).
  - **Actors:** A1, A2, A3, A4
  - **Steps:** A3 starts A2 in check mode in the background. A2 runs the
    `version` scripts, reads the base digest, compares both with the data
    of the last build, and writes the result to the local state. A3 shows
    the changes and the three choices. On **Build**, A3 starts A2 in build
    mode: it builds, pushes (Kubernetes) and publishes to A4. A3 then lists
    the stopped tasks that still use the old image and offers **Refresh
    environment** for them.
  - **Outcome:** new tasks run on the new image. Existing tasks keep their
    image until refreshed.
  - **Covered by:** R1, R4, R5, R6, R7, R10, R11, R12, R13, R15, R16

- F2. Manual check
  - **Trigger:** A1 runs the check command in the CLI, or chooses **Check
    now** in the settings of the TUI or the web.
  - **Actors:** A1, A2, A3
  - **Steps:** as F1, but the interval is ignored.
  - **Outcome:** as F1.
  - **Covered by:** R5

- F3. First use of a new instance
  - **Trigger:** A1 creates a task on an instance with no published image.
  - **Actors:** A1, A3, A4
  - **Steps:** the task waits with a message that no task image is
    published. A3 shows the state "not built" and offers **Build** (or
    **Publish** for a ready image).
  - **Outcome:** after the publication the task can start.
  - **Covered by:** R12, R14

---

## Requirements

**One mechanism, one place in code**
- R1. The check, the build and the publication work the same way in the
  local Docker mode and on Kubernetes: the same check, the same result
  format, the same publication.
- R2. Only `narsor-controller`, started as a one-shot process (it does the
  work, writes the result and exits, as `narsor-controller local secret set`
  does today), runs the `version` scripts and builds. `narsor-cli`, the TUI
  and `narsor-web` start it and read its result. They have no copy of the
  logic.
- R3. The `frontend` installation role installs `narsor-controller` too
  (`docs/install/linux.md`, roles table).

**When the check runs**
- R4. The TUI checks at start, and a local `narsor-web` checks at start and
  then periodically. Both do it in the background, without blocking the
  program, at most once per check interval. The interval defaults to 24 h,
  is set in the configuration, and can turn the automatic check off.
- R5. A manual check is always available: a CLI command, and a **Check
  now** option in the settings of the TUI and the web. It ignores the
  interval.
- R6. `narsor-web` has an explicit setting that turns the image check on or
  off. It is on by default. An operator who runs `narsor-web` next to a
  server turns it off.
- R7. The local controller no longer checks or rebuilds the task image by
  itself. `controller.local.docker.update_interval` becomes the check
  interval of R4.

**What the check finds**
- R8. The check reports, per item:
  - a component whose `version` output differs from the output recorded at
    the last build;
  - a new base image, when the base is named by a tag;
  - a component whose `install` or `version` script text changed (local
    file or catalog set);
  - a definition that changed, or no published image.
- R9. Versions are compared as text, after trimming. Any difference is a new
  version, a lower one included.
- R10. A `version` script that fails or runs longer than 60 s gives an
  "unknown" version and a warning that names the component. It does not
  count as a change.
- R11. Without a reachable Docker daemon the check still compares the
  component versions. It skips the base check, and the frontends show
  "Docker is not available" instead of **Build**.

**Proposal, build and publication**
- R12. Nothing is built or published without the user's confirmation, in
  both modes, the first image included. Until the first publication a new
  task waits with a message that names the missing image.
- R13. The proposal lists the changes and offers **Build**, **Skip these
  versions** (the proposal comes back only for a newer version than the
  skipped one) and **Later** (it comes back at the next check).
- R14. A task image without components (a ready image, for example a team's
  own image) is treated as a build result: the build step only resolves its
  digest, and the proposal reads **Publish new version**. The rest of the
  path is shared.
- R15. **Build** means build, push and publish, in one step:
  - local mode: the image is built in the local Docker and published to the
    local server;
  - Kubernetes: the image is built with the user's Docker, pushed with the
    user's `docker login` to the same registry prefix as the last build, and
    published to the instance through the server API.
- R16. After a publication, the frontends list the stopped tasks that use an
  older image and offer **Refresh environment** for them. Running tasks are
  not touched. Existing tasks keep their image until refreshed.

**Where the data lives**
- R17. `runtime.yaml` is no longer a key of the `narsor-catalog` ConfigMap
  and the instance does not read it. The image definition (base, components,
  scripts) lives only on the user's computer. Profiles, workflows,
  automations, queues and `catalog-sets.yaml` stay in the ConfigMap.
- R18. The instance knows only the published record: the task image by
  digest (or by local image id in the local mode), the tool images, and the
  secret mapping of the image. The controller assembles the environment of a
  task from this record and from the bundle of R19.
- R19. The runtime bundle comes from the Narsor version of the instance
  (`runtime` in the release's `images.json`). The step that sets the Narsor
  version of an instance (for example `narsor-admin install` and `upgrade`)
  sets the bundle too. The user never sets it. The local mode keeps mounting
  the host's runner.
- R20. The data of the last build (component versions, base digest, a hash
  of the script texts, UID:GID, registry prefix) and the check state (time,
  findings, skipped versions) are kept in one local state file on the user's
  computer. The CLI, the TUI and the web share it, with a lock so that two
  programs do not check at the same time. It is not part of the catalog.

**Image contract**
- R21. A task image must have an entry for the task user in `/etc/passwd`
  (and its group). The runner checks this at start as part of the base image
  contract and reports `base_image_contract` otherwise. The build adds the
  entry when it is missing, so an image with at least one component always
  meets it.

**Update of existing instances**
- R22. No migration. After the update the instance ignores the `runtime.yaml`
  key of its ConfigMap, and new tasks wait until the user publishes an image.
  `docs/operations/updates.md` describes the update, its order and what the
  user does.

---

## Acceptance Examples

- AE1. **Covers R8, R9, R13, R15.** Given an image built with `glab` at
  `1.52.0`, when the `version` script of `glab` prints `1.53.0`, the TUI
  shows `glab 1.52.0 → 1.53.0` with **Build / Skip these versions / Later**.
  On **Build** a new image is built, pushed and published, and the next new
  task runs on it.
- AE2. **Covers R13.** Given the user chose **Skip these versions** for
  `glab 1.53.0`, when later checks still find `1.53.0`, no proposal is
  shown. When a check finds `1.54.0`, the proposal shows again.
- AE3. **Covers R10.** Given the `version` script of `claude-code` exits
  with an error, the result shows `claude-code: unknown` with a warning, and
  this alone does not cause a proposal.
- AE4. **Covers R11.** Given no Docker daemon answers, the check still
  reports `glab 1.52.0 → 1.53.0`, does not report the base, and the TUI
  shows "Docker is not available" instead of **Build**.
- AE5. **Covers R4, R20.** Given the TUI checked 2 hours ago, when the user
  starts a local `narsor-web`, it does not run the check again and shows the
  TUI's result.
- AE6. **Covers R12, F3.** Given a new instance with no published image,
  when the user creates a task, the task does not start, and its problem
  says that no task image is published.
- AE7. **Covers R14.** Given `task_image` has only
  `base: registry.acme.com/team/dev:2026` and the tag now points to a new
  digest, the proposal reads **Publish new version**. Publishing builds
  nothing and sends the new digest to the instance.
- AE8. **Covers R21.** Given a ready image without an entry for uid 1000,
  when a task starts, the runner stops it with `base_image_contract` that
  names the missing user entry.
- AE9. **Covers R19.** Given an instance on 1.5.0, when the administrator
  upgrades it to 1.6.0, new tasks (and refreshed ones) run the 1.6.0 runner
  without any action of the user.
- AE10. **Covers R16.** Given two stopped tasks and one running task on the
  old image, after a publication the TUI offers **Refresh environment** for
  the two stopped tasks only.

---

## Success Criteria

- A user learns within a day that a component of their task image has a new
  version, and gets a current image on their instance with one confirmation,
  without `kubectl` and without editing `runtime.yaml` by hand.
- A Narsor update of an instance needs no action of the user for the runner.
- The local Docker mode and Kubernetes behave the same from the user's view:
  same check, same proposal, same publication.
- A planner can write the plan without deciding product behavior: every
  open point below is technical.

---

## Scope Boundaries

- Version check on the instance side (the server or an observer worker
  running the `version` scripts).
- Image build inside the cluster (kaniko, BuildKit).
- A sandbox for the `version` scripts. They run as the user with the user's
  `HOME`; the risk was assessed as low.
- Removing the whole catalog ConfigMap. Only the `runtime.yaml` key goes.
- A default task image for a new user (for example `narsor-task-base`).
- Automatic builds without confirmation, in any mode.
- Changes to how the runner reaches the task Pod (the bundle stays one image
  with only `narsor-runner`, copied by an init container).

---

## Key Decisions

- Check on the client, not in the instance: the scripts live only on the
  user's computer, and the instance does not need any change to run them.
  The result format must allow an instance-side check later.
- `narsor-controller` owns image logic, as a one-shot process: the
  controller already owns image building in the local mode, and one-shot
  subcommands already exist. Frontends stay thin.
- Confirmation before every build, the local mode included: one rule for
  both modes. Cost: a local user who never opens the TUI or the web gets no
  updates until they run the check command.
- Publication through the server API in both modes, instead of the
  controller writing the ConfigMap: the controller is the only reader of the
  record, the controller has no ConfigMap rights today
  (`deploy/helm/narsor-instance/templates/rbac-controller.yaml`), and the
  user does not need `kubectl`.
- Bundle from the Narsor version, not from a user file: runner, controller
  and server must speak the same protocol. Installing the runner in the
  user's image was rejected: every Narsor update would force every user to
  rebuild.
- A ready image is a build result: one publication path for every image.
- `/etc/passwd` entry as part of the image contract: an init container cannot
  write it into the user image (separate file systems, no root in the main
  container), so the build adds it, and the runner checks it.
- Text comparison of versions: the same as the local controller today; a
  `version` script may print any identifier.
- No migration of existing instances: the same choice as the recent removal
  of workflow schema v1.

---

## Dependencies / Assumptions

- `narsor-controller` gains one-shot check, build and publish subcommands.
  The pattern exists (`narsor-controller local secret set`, called from
  `src/cli/commands/secret.rs`).
- The server API gains an operation to publish the image record, and
  `/controller/v1` (`docs/dev/components.md`) delivers it to the controller.
- Assumption (unverified): reading a registry digest without pulling the
  image works with the user's Docker for every supported registry.
- Assumption (unverified): `os.userInfo()` in Node.js and similar calls in
  harness tools fail without an `/etc/passwd` entry, which motivates R21.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R18][Technical] Format and storage of the published record on the
  server, and how `/controller/v1` delivers it. How `environment_identity`
  and the sealed environment of a task change.
- [Affects R19][Technical] Where the controller gets the bundle reference
  (its configuration or an environment variable), and how each install path
  sets it: `narsor-admin`, the plain manifests in `deploy/kubernetes/`, and a
  network server (`docs/install/server.md`).
- [Affects R15, R18][Technical] The local mode: a local image id as the
  published reference, and how the controller's image garbage collection
  decides which images are still in use.
- [Affects R18][Technical] Components with `home` (host files copied into
  the private HOME): how the published record carries them for the local
  mode, and that Kubernetes still refuses them.
- [Affects R8][Needs research] Base digest without a pull, and multi-arch
  images: the index digest versus a platform manifest digest.
- [Affects R5][Technical] Exit codes of the CLI check command for CI.
- [Affects R6, R15][Technical] Protection of the `narsor-web` endpoint that
  starts a build (loopback, session token, `Host`/`Origin` checks of D36 in
  `docs/dev/architecture.md`).
- [Affects R2, R7][Technical] What happens to `narsor-cli image build`,
  `narsor-cli image refresh`, `controller.local.catalog` and the name and
  section of the interval setting.
- [Affects R22][Technical] The list of documents to update:
  `docs/user/local-docker.md`, `docs/user/catalogue.md`,
  `docs/operations/container-images.md`,
  `docs/operations/instance-chart.md`, `docs/install/kubernetes.md`,
  `docs/install/linux.md`, `docs/operations/updates.md`.
