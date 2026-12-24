---
title: "feat: Approve the catalogue from the user's computer"
type: feat
status: completed
date: 2026-12-23
origin: docs/brainstorms/2026-12-23-approve-catalogue-from-laptop-requirements.md
---

# feat: Approve the catalogue from the user's computer

## Summary

The client puts the owner's folder and the fetched sets together in one staged directory. It validates, shows, builds and sends exactly that directory. The server stores it as a numbered version and activates the files and the image records that the version defines with one atomic write. Two new crates make this possible, because the necessary validation is in crates that clients do not link today.

Based on `main` at `a9488b14` (includes Podman, #262).

## Confirmed decisions

The first version of the requirements did not settle these points. The owner of the project confirmed each one on 2026-12-23. The origin document has the changes of C1 and C2.

- **C1. No backward compatibility.** Every installation starts on a clean system. There is no import of an old catalogue, state or image record. The server reads no workflows from `~/.config/narsor/workflows`. R17 and AE10 of the origin no longer apply.
- **C2. Component files and a `start` script replace `home`.** A component can have a `files/` folder, for example with an `AGENTS.md`, and a `start` script. Narsor mounts the files read-only in a fixed directory. The script decides what to do with them: copy, replace, merge or skip. No controller reads a file of its host any more, so there is no consent for host files. This replaces `home`.
- **C3. Tool versions after a changed `version` script.** The approval covers the script text. The client runs the script after the approval, builds with its result and reports the version. There is no second question.
- **C4. A task created before an activation and started after it.** It keeps its pinned workflow and repositories. It gets the profile and the image of the version that is active at its first start. This is the behavior of today.
- **C5. A client closed during a build.** The build stops and nothing is sent. If the build had finished, the next start offers to send that same approved version. It never sends without an action of the owner.
- **C6. No `--yes` flag.** `narsor-cli catalog approve` needs a terminal, so a script does not approve by accident. This is not a protection against a program that runs as the owner: such a program can already read the token of a local server.
- **C7. The removal is part of this change.** The code that serves only an external local controller is removed in this change (U12).
- **C8. Set components may have `files` and `start`.** The owner confirmed this with the knowledge that a `start` script can read every secret of its container. The approval shows a warning.
- **C9. For automations, `start` runs only when the worker's process or Pod starts.** An automation script can therefore change a file in HOME for the scripts after it, until the worker starts again.

## Problem frame

The parts of one catalogue are in several places, each with its own procedure. Set components cannot be built without a local server, and set scripts change without the owner. See the origin document.

## Requirements

R1-R30, F1-F4 and the AE numbers are those of the origin (it has no AE5). R17 and AE10 are dropped (C1).

- One source and one action (R1-R4, R24, R25, R27, R29): U1-U6, U8-U10, U12, U13
- Read and approve (R5-R8, R22, R23, R28): U1, U6-U10
- Activation (R9-R12, R21): U3-U5, U7, U8
- Component files and `start` scripts (R30): U1, U5, U6
- More than one computer (R13-R15, R26): U3, U4, U6
- Installation (R16, R18): U3, U4, U8-U11, U13
- Image work (R19, R20): U5, U7, U11

## Scope boundaries

All boundaries of the origin apply. In particular: no automatic activation, no selection of single files, no editor or git commands for the folder, no tool declarations for scripts, no new secret store on Kubernetes, no image build in the cluster, no ready images in a set, no change to `backend.yaml` except the removal of `catalog_dir`, no prepared catalogue from the administrator.

## Key technical decisions

- **KTD1. New crate `narsor-catalog`.** It holds the workflow resolver, the repository registry, the automation catalog, the set rules and the git fetch. It depends only on `narsor-model`, `narsor-store`, `narsor-shared` and `narsor-protocol`. `narsor-exec`, `narsor-engine` and `narsor-controller-runtime` depend on it. Client and server thus use one validator.
- **KTD2. New crate `narsor-catalog-client`.** It holds the approval flow for the CLI, the TUI and `narsor-web`. It is not in `narsor-api-client`, because that would bring Docker into the server and the observer worker.
- **KTD3. One pointer file activates a version.** A version is an immutable directory with a manifest: number, file hashes, set repositories and commits, image records. `active.json` names it and is replaced atomically. This removes the two separate image generations. An image record is optional: it is absent when the combination does not define that runtime, or when the controller runs no images (process mode). Such an approval needs no container engine and runs no `version` script.
- **KTD4. One snapshot for each operation.** A shared handle returns an `Arc` snapshot of a version: directory, manifest and image records. All catalogue reads are methods of the snapshot. Each operation takes one snapshot at its start and passes it down, and the `Arc` keeps that version from removal. The catalogue methods of `LaunchResolver` that resolve on each call go away, because one task creation calls them several times.
- **KTD5. One commit request, safe to repeat.** It has the manifest and all files, and its own body limit (the default is 2 MB; one set can have 20 MiB). The server and the client use the same limit for the total size. The expected version is the number together with the manifest digest, so a server restored from a copy does not accept an old base. The server keeps the number and digest of every version in its history, also after the files are removed, and returns this list in the status. A commit is a repeat only if its expected version and its content digest both equal those stored with a version. The server then answers with success, the existing number and the active version. If these two differ, the client says that a newer version is active and does not report the approval as active.
- **KTD6. The server makes an instance id.** Nothing identifies an instance today, and an address can change. Local state (base version, consents, skips, registry prefix, unsent build) is stored for each instance id. The server is not trusted here: the client accepts only a fixed id format. When a known id has a new address, the client shows both addresses and asks before it uses the stored state.
- **KTD7. Consent is by content hash and only on this computer.** The order is always show, agree, run. Today a manual check runs a changed script first. The hash covers all files of the component, because a script can read them. A downloaded or merged set registration (repository or `ref`) also needs consent before the first fetch, also in the background. Otherwise a server could make the client open any repository that the owner can reach. The client checks the consent records of this computer before any script runs or any git process starts, independently of the differences from the active version. This includes downloaded, merged and restored content and the approved versions of sources that are left out: content from the server shows no difference, but the owner may never have seen it.
- **KTD8. One controller answer has the profile, the image and the component files.** It comes from one version and names it. The controller gets the files by content hash. If a hash is no longer available, it asks for a new answer and does not fail the task.
- **KTD9. The server holds automation claims until the worker has the active definition.** The definition is the image, the component secrets, the component files and the `start` scripts. The controller sends this identity when it requests the credential of a worker. The server compares it at each claim, also at the end of a long poll, with the same snapshot that gives the script. Without this, the old worker can run a new script after an activation, against R9. The rule does not apply to a worker that the server starts as its own child process.
- **KTD10. Background git never asks and stays limited.** The client uses the owner's git configuration and SSH agent, with terminal and askpass prompts off, SSH in batch mode and a time limit. It appends batch mode to the owner's effective SSH command (`GIT_SSH_COMMAND`, `core.sshCommand`, `GIT_SSH`, `ssh`) and does not replace that command. If access needs a prompt, the client names the set and the reason. A manual check in the CLI may ask. A set fetch permits only `https` and `ssh`, and runs no hooks, no submodules and no checkout filters such as git-lfs. The branch list of a set repository keeps the pinned access of today, with a private HOME and the client's own known-hosts file, because the set author wrote that address.
- **KTD11. Component files and the `start` script.** Both come from the active version. The controller checks their hashes and keeps one copy for each component. Locally this is a directory below its own work root. On Kubernetes it is an immutable ConfigMap. No task, Pod or volume owns the copy. A component is valid with at least one of `install`, a secret, `files` or `start`.
  - *Outside the sealed environment:* the files and scripts are not part of the pinned environment or the launch spec, because an existing task must get the current ones. The controller asks for them at every working start, also with a pinned environment, and gives them to the backend in a separate field. The launch record keeps the version number and the hashes.
  - *Same view in every mode:* a ConfigMap has flat keys, shows files as links and loses the executable bit. The ConfigMap therefore has generated keys, and the mount maps them to the paths. The runner or the worker first makes a plain private copy with the correct paths and modes. The variable names this copy, never the mount.
  - *Volume type:* a `projected` volume with `configMap` sources. The documented admission policy of the cluster refuses a plain `configMap` volume.
  - *Life of the copy:* after an activation the controller first creates the new copy. It removes a copy only when the active version does not define it and no Pod or container still uses it.
  - *When the script runs:* at every working start of a task's runner, before any work, and at the start of the process or Pod of the automation worker, not before each automation script (C9). Only inside a container. In process mode and in a read-only reader no script runs, as components have no effect there today; the approval says so. The scripts run in the order of `components`.
  - *What it gets:* the user of the task or of the worker (not root), the private HOME, a clean environment and the directory of its files in one variable. The time limit is 60 s. Narsor stops the complete process group before any work.
  - *What it can read:* **every secret of its container.** No variable gives it a secret, but it runs as the same user as the task or the worker. In the automation worker it can read all automation secrets. The approval says this next to each new or changed `start` script. The reported output has secret values masked.
  - *Rules for the script:* it must give the same result when it runs again, because HOME stays between the starts of a task. If the files are gone, the variable names no directory and the script can skip. If the component leaves the runtime, its script does not run and the files that it copied before stay in HOME.
  - *Failure:* the task stops before any work, or the automations are held. The problem names the component and shows the end of the output.
  - *Existing tasks:* a task that has started keeps its workflow and image; one that has not started follows C4. At the next start a task gets the current files and script of each component that is in its image and in the active version.
  - *Older image:* a new script can need a tool that the older image of a task does not have. The task then stops, and the problem says that the script is newer than the image and names the refresh of the environment. If the image is current, it names the restore of the previous version. Before the approval, the client says that a changed script also runs in existing tasks.
  - *Sets:* a set component may have `files` and `start`. This is more trust than its `install` script has, because `install` runs in the build without secrets. It is permitted, and the approval shows the warning above (C8).
  - *Limits:* 512 KiB for each component, because a ConfigMap holds at most 1 MiB. A credential stays a `file` secret and never goes into the catalogue.
  - *Permissions:* the controller needs `list`, `create` and `delete` for ConfigMaps. Kubernetes cannot limit them by name. The ConfigMaps have a fixed name prefix and the managed-by label, and the controller lists and deletes only these. The example admission policies get the same limit.

## Assumptions

The document review found these gaps on 2026-12-23. The origin does not settle them, and the owner has not confirmed them.

- **S1. Selection.** The approval lists each source and each item with new upstream versions, all selected. A changed selection builds, validates and compares the combination again before the confirmation. In the CLI, `--without <source|item>` leaves one out. `approve` refuses a set that was never fetched and names `approve --sets`.
- **S2. Conflicts.** After a refused approval the client offers a merge. An item that both sides changed becomes an open conflict: the client shows base, own and other text and does not change the own file. An approval is refused while a conflict is open. The owner closes each one with an explicit action (`catalog resolve <item>`). The base version advances when all are closed.
- **S3. Consent.** An item without consent has the state "waits for consent", visible in the status of every client. `check` and `approve` list it with its text and ask. A background check never asks. A refusal keeps the approved version in use.
- **S4. Unsent version.** The actions are send, discard and later. The client shows the instance, base version, build time and differences. `catalog status` reports it and `approve` offers it first. A send always sends the approved content, also when the folder has changed since, and the client says so. If the active version has moved past the base, the client does not offer the send and gives the reason.
- **S5. Job.** One approval job has a step, an output tail, a cancel action until the send starts, and a result. In the web UI the job belongs to the `narsor-web` process: it continues after a page reload or a closed tab, and a new page shows it again.
- **S6. TUI and web.** Both have the states "no approved catalogue", "no folder" (create the example or download) and "restore previous". Restore shows the differences and asks first. It is not offered without a previous version.
- **S7. New address of a known instance.** Until the owner answers, no background check runs and no stored state is used.

## Flow

1. Collect: folder + fetched sets + approved versions of the sources that are left out → staged directory.
2. Validate the staged directory, compare it with the active version, and show the differences. Separately, list each script and registration that this computer has no consent for (KTD7).
3. The owner approves. The client records the consents.
4. Run `version` scripts, build only changed images, push if there is a registry.
5. Send one commit with the manifest, the files and the expected version.
6. The server validates again, writes the version, and replaces `active.json`.

A failure in steps 1-5, or a refusal in step 6, leaves the previous version active.

## Implementation units

The units are commits on one branch. They are delivered together, as the origin requires. Each commit builds and passes `cargo test --workspace`. Old write paths therefore stay until U13, after all clients use the new ones.

### U1. Shared catalogue crate and strict validation
- **Goal:** Clients can validate a complete combination. **Requirements:** R6, R25. **Dependencies:** none.
- **Files:** create `crates/narsor-catalog/`; move from `crates/narsor-exec/src/{workflows,registry,catalog_sets}/`, the git helpers that they use from `crates/narsor-exec/src/workspace/`, `crates/narsor-engine/src/automations/catalog.rs`, and the definition types that it needs from `crates/narsor-engine/src/observers/{model,schedule_expr}.rs`; to prevent dependency cycles, also `EXTENSIONS` from `crates/narsor-controller-runtime/src/environment/catalog.rs`, `script_digest`, `ObserverError` and `AutomationKey` from the observers, and `WorkspaceError` and `GitAccess` from `crates/narsor-exec/src/workspace/provisioner.rs`; move profile validation from `crates/narsor-controller-runtime/src/environment/`; `crates/narsor-model/src/domain/runtime_catalog.rs`; test in `tests/integration/{workflows,registry,automations_catalog}.rs`.
- **Approach:** Move first, with no change of behavior and with re-exports under the old paths. The runtime records and the store of the observers stay in `narsor-engine`. Then add one function that checks a directory and returns every problem with file, item and source. An unknown name is an error here; the resolver of today returns it as written. The check permits only paths of the catalogue layout and refuses every path segment `.git`, in any letter case.
- **Execution note:** The existing tests must pass after the move, before the new check is added.
- **Test scenarios:** A valid folder with a set and with a component that has only `files` and `start` gives no problem. One table-driven test: unknown queue, automation or repository, invalid YAML, a component file outside its folder, a `start` script that does not exist, a repository not in `credentials`; each names the file and the source.
- **Verification:** No client links `narsor-exec` or `narsor-engine`.

### U2. Fetch sets with the owner's git access
- **Goal:** The client fetches sets without a server. **Requirements:** R3, R4, R25. **Dependencies:** U1.
- **Files:** `crates/narsor-catalog/src/sets/`, `crates/narsor-catalog/src/git/`; test in `tests/integration/catalog_sets.rs`.
- **Approach:** Keep the copy rules and limits (1000 files, 20 MiB, no links). Add an owner access mode as in KTD10. Check the raw remote text before git starts. Record repository and commit with each copy, so that validation can detect a changed registration.
- **Test scenarios:** A real bare repository gives the listed files and the commit. A repository that needs a password ends with a reason and no prompt. A link or a path outside the repository is refused. With a user configuration that has a hook and a filter, neither runs. A copy from a different repository than the registration is refused. A `core.sshCommand` of the owner is still used in a background fetch.
- **Verification:** A fetch works on a computer without `narsor-server`.

### U3. Version store and active catalogue on the server
- **Goal:** The server stores versions and reads only the active one. **Requirements:** R2, R9, R10, R13, R16, R21. **Dependencies:** U1.
- **Files:** create `crates/narsor-server/src/catalogue/`; `crates/narsor-server/src/{runtime,api}.rs`, `crates/narsor-server/src/api/routes.rs`, `crates/narsor-engine/src/{launch.rs,environment/resolver.rs}`, `crates/narsor-server/src/api/routes/control.rs`, `crates/narsor-server/src/controller_protocol/http.rs`, `crates/narsor-engine/src/controller_protocol/service/{tasks,observers,runner_channel,sleep.rs,task_image.rs,automation_worker.rs,scheduling/limit_stop.rs}`, `crates/narsor-store/src/{paths,atomic}.rs`; test in `tests/integration/catalogue_versions.rs`.
- **Approach:** Keep the active and the previous version. Write and sync the files before the pointer. Do not remove a version that an operation still reads.
- **Until U13:** without an active version, the handle gives a snapshot of `server.catalog` and the old image records. U13 removes this.
- **Test scenarios:** A crash before the pointer write leaves the old version. An operation that started before an activation reads only the old version. Covers AE2: a saved workflow changes no new task before the approval.
- **Verification:** All catalogue readers get a snapshot; none has a path of its own. The only exception is the old writers (set loop, repository `POST` and `DELETE`, image `PUT`), until U13.

### U4. Approval routes and claims
- **Goal:** A client can approve, read and restore a version. **Requirements:** R2, R9-R14, R21, R26. **Dependencies:** U3.
- **Files:** `crates/narsor-protocol/src/controller/`, `crates/narsor-server/src/api/routes/control.rs`, `crates/narsor-engine/src/controller_protocol/service/{automation_worker.rs,observers/}`, `crates/narsor-api-client/src/api/client.rs`; test in `tests/integration/catalogue_versions.rs`.
- **Approach:** Routes: status, download, commit, activate previous. All refusals come before the first write. Activating the previous version makes a new version number.
- **Also:** hold claims (KTD9). The write routes accept only the owner and exist only on the public listener. Controller, runner and observer credentials must not reach them; extend the table-driven route test to all three.
- **Test scenarios:** Covers AE7: a commit with an old expected version is refused and names the newer one. A manifest path with `..`, a wrong hash or a missing file is refused, and the active version stays. After an activation that changes the automation image, or only a `start` script, the old worker gets no claim and the new one does. The same commit sent twice gives one version and two successful answers. An approval of X, a restore and a new approval of X give three versions. A late retry after a newer activation names the active version. Controller, runner and observer credentials cannot download the catalogue. Activating the previous version restores its files and images.
- **Verification:** A test client can approve a complete combination.

### U5. Controllers use the approved version
- **Goal:** Profiles, images and component files come from the server. **Requirements:** R11, R27, R29, R30. **Dependencies:** U4.
- **Files:** `crates/narsor-controller-runtime/src/{controller,backend,automation_worker}.rs`, `crates/narsor-controller-runtime/src/environment/`, `crates/narsor-controller-client/src/`, `crates/narsor-model/src/domain/{runtime_catalog,environment}.rs`, `crates/narsor-runner/src/runner/`, `crates/narsor-observer-worker/src/deliveries.rs`, `crates/narsor-controller/src/{local.rs,local/backend.rs,local/container/,kubernetes/}`, `deploy/kubernetes/{controller,controller-rbac}.yaml`, `deploy/helm/narsor-instance/templates/{controller,rbac-controller}.yaml`, `deploy/kind/smoke-charts.sh`; test in `tests/integration/{refresh_environment,kubernetes_adapter,deploy_manifests}.rs` and next to `local.rs`.
- **Approach:** One request gives the profile and the runner image (KTD8). If the server does not answer, the controller tries again and does not fail the task. Remove `catalog_dir` from `backend.yaml` and `controller.local.catalog`. In the same commit, remove the controller's `narsor-catalog` mount from the manifests and add the ConfigMap rights, because `backend.yaml` refuses unknown fields. The controller sends the definition identity of KTD9 with each request for a worker credential.
- **R29:** Refuse a non-loopback address directly after `check_transport`, for both control-plane addresses, in process and Docker mode, before enrollment.
- **Component files and `start`:** Keep, mount and run them as in KTD11. They belong to the definition of a runtime, so a change in a component of `runtime-automation` replaces the worker (R11), but builds no image. Remove `home`, `check_home_sources` and the home sources of the runner and the worker completely: only components use them.
- **Test scenarios:** A remote address stops the start with the reason, before any request. A task uses the profile of the active version. A `start` script with `cp -r` copies an `AGENTS.md`, a file in a subfolder and an executable file into HOME, with the same result in the local Docker mode and in a Pod, for a task and for an automation. A script that fails or takes too long stops the task before any work and names the component. The copy of a component stays after the last task that used it is deleted. Covers AE13: after an approval of a changed `AGENTS.md`, no image is built and an existing task has the new text at its next start. A new script that needs a missing tool stops a task with an older image, and the task starts after a refresh of its environment. After an activation without the files, the copy stays while a running Pod uses it and goes away after that Pod ends; the next script runs without a directory. A read-only reader runs no script. The Pod has only the volume types of the cluster contract. A file with a wrong hash stops the start.
- **Verification:** No controller reads a profile from a directory or a ConfigMap.

### U12. Remove the support for an external local controller
- **Goal:** No code for a setup that R29 forbids. **Requirements:** R29. **Dependencies:** U5.
- **Files:** `crates/narsor-controller/src/{local.rs,local/untrusted.rs,local/address_approvals.rs,local/backend.rs}`, `crates/narsor-shared/src/config/{settings,local_controller}.rs`, `src/cli/commands/repository_address.rs`, `src/cli/mod.rs`; `docs/operations/{server,updates}.md`, `docs/user/configuration.md`; test in `tests/integration/{backend_contract,config_show}.rs`.
- **Approach:** Remove the remote rules, the address approvals and their commands, `controller.local.remote_repositories`, `--accept-host-home`, `--allow-env` and the remote-only launch checks. First list what Docker mode and Kubernetes share, and keep it: SSH host keys, the pinned git access of the runner, and `server.controller: external`.
- **Test scenarios:** Docker mode still refuses an unknown SSH host key. The Kubernetes adapter tests pass without changes. A removed setting is reported as unknown.
- **Verification:** `ControlPlanePlace::Remote` leads only to the refusal.

### U6. Client: folder, differences, consent and merge
- **Goal:** One implementation of the approval before the build. **Requirements:** R1, R5-R7, R12-R15, R22-R26, R30. **Dependencies:** U2, U4.
- **Files:** create `crates/narsor-catalog-client/`; `crates/narsor-shared/src/{task_image_state.rs,config/}` (per-instance state, new `client.catalog` setting that replaces `server.catalog`); test in `tests/integration/catalogue_approval.rs`.
- **Approach:** Narrow traits for the server and the container engine; tests use real git repositories. The state is `0600` and locked. It keeps the base version's files for a three-way merge. An unknown base shows all differences and says so.
- **Differences:** by source, with script texts, tools, the component files and `start` scripts, new or changed secrets, components that no runtime names, and the need for a build. A set and its registration are one source.
- **Safe display:** All text from a file, a set, a server or git goes through one function in this crate that shows control characters, carriage returns and bidi characters as visible text. Otherwise a script could hide its own lines from the owner. This is a new function that removes nothing. Do not reuse `sanitize` from `src/tui/scroll.rs`: it drops text after an escape sequence, newlines included.
- **Folder rules:** The collection does not follow a symbolic link out of the folder and refuses it with the file and the reason (R26).
- **Server history:** If the base (number and digest) is not in the server's history, the client treats it as unknown, says that the server has an older or different history, and writes nothing to the folder.
- **Image capability:** A missing image record, or one that the present controller cannot run, is a difference that needs a build, also without a change in the folder. If no controller has reported, the client refuses the approval and says so.
- **States:** Selection, conflicts, consent, unsent version and job as in S1-S5, in this crate, so that all clients behave the same. `server.catalog` stays next to `client.catalog` until U13.
- **Restore:** The client that restores records the new version as the base of the folder and does not merge. The folder does not change, and its differences are own changes.
- **Test scenarios:** Covers AE3: only `team` is approved, and the unfinished workflow stays out. Covers AE6: a changed `version` script does not run before the approval. Covers AE7: items changed only by the other computer arrive, own changes stay, and an item changed on both sides is listed and not overwritten. Covers AE8: after a download, no script runs and no git process starts for a registration before consent. After a restore, the folder is byte for byte the same and an approval is not refused. A set script with an escape sequence, a carriage return and a bidi character shows all its lines. A known secret that a new component gets is shown. A download path outside the folder, or with a `.git` segment, is refused. A link in `files/` that points outside the folder is refused and nothing is sent. An unterminated escape sequence hides no later line. On a new computer, after a download and an approval with one set left out, no script of that set ran before the owner agreed. With base v7 and a server restored to v5, the folder stays byte for byte the same. After a change from process mode to Docker, an approval without folder changes builds the images.
- **Verification:** The approved digest is the digest of the staged directory.

### U7. Client: check, build and push images
- **Goal:** Images without `narsor-controller`. **Requirements:** R7-R11, R19, R20, R22. **Dependencies:** U5, U6.
- **Files:** create `crates/narsor-catalog-client/src/images/` from the logic of `crates/narsor-controller/src/local/image_command.rs` and `crates/narsor-api-client/src/task_image.rs` (both stay until U13, because the old clients use them); `crates/narsor-docker/src/{docker,task_image}.rs`, `crates/narsor-controller/src/local/container/image.rs`; test in `tests/integration/{catalogue_images,state_ownership}.rs`.
- **Approach:** Build from the staged directory only. Both images belong to one unsent version. The new code does not read the state of the controller. New upstream versions stay a separate item for each runtime, with skip.
- **Engine:** Match the controller's daemon id against Docker and Podman, as today. For a registry build use a new client setting, else detect the engine as `narsor-cli init` does. A controller with another daemon needs a registry.
- **Cancel:** The build, pull, push and `version` calls block today and cannot be stopped. They get a cancellation token that their wait loop checks. The client sets it on cancel, quit and the signals INT, TERM and HUP, and waits for the end. After these, no process of the group remains. After SIGKILL only the end of the direct child is guaranteed (Linux, with the thread rule of `crates/narsor-server/src/child_process.rs`). The directory of an interrupted build is removed at once or at the next start. A finished unsent version is stored in another place and stays until it is sent or replaced (C5).
- **Old images:** Images get a label with the instance id. Keep the images of tasks, of an unsent build and of both kept versions for as long as they exist, also after the 7 days of today. The controller learns the id and the kept images from the server, and the images of an unsent build from the client's state on this computer, as `published_images` does today. If either is not available, remove nothing. A check that skips a `version` script without consent says that the version cannot be read, and why (R7).
- **Test scenarios:** Covers AE4: a failed build sends nothing. A change of only a workflow builds nothing. A change of only the automation runtime builds one image. A cancelled client leaves no process and no unsent version. After a killed client nothing is sent, and the next start removes the directory of the interrupted build. The image of an unsent build that is older than 7 days stays. An approval for a process-mode controller succeeds without a container engine. The image of the previous version stays after 7 days; an image that nothing names is removed. A finished build whose send fails can be sent again without a new build.
- **Verification:** An image can be built and pushed without `narsor-controller`.

### U8. `narsor-cli`
- **Goal:** All actions in the terminal. **Requirements:** R12, R16, R18, R21, R23, R24, R28. **Dependencies:** U7.
- **Files:** create `src/cli/catalog.rs`; change `src/cli/{mod,init,task_registry}.rs`; replace `src/cli/catalog_set.rs` and `src/cli/commands/image.rs`; test in `tests/integration/cli_catalog.rs`.
- **Approach:** `catalog status`, `diff`, `check` (fetches sets), `approve` (own folder, no fetch, one confirmation), `approve --sets`, `download`, `resolve` and `restore`, with S1-S4. The creation of a task shows a note when the folder has changes without an approval (R23). `repo add` and `repo remove` edit the folder and say that an approval is necessary. Follow the trait pattern of `catalog_set.rs`.
- **Test scenarios:** `approve` shows the differences, asks once and does not fetch. Without a terminal it refuses. Covers AE9: a missing secret is named with the place to store it. Covers AE11: without a folder, an example is offered and the approval is named as the next step.
- **Verification:** The instance, folder and base version are visible before each confirmation.

### U9. TUI
- **Goal:** Proposals and approval in the TUI. **Requirements:** R4, R5, R16, R18, R21, R23, R24. **Dependencies:** U7.
- **Files:** `src/tui/task_app/{task_image,actions,background,repositories,view_menu}.rs`, `src/tui/task_app/new_task/mod.rs`; test in `tests/integration/{tui_state,tui_render}.rs`.
- **Approach:** One keyed background job for each action. The confirmation carries the digest that the owner saw. It closes only when that content changes, and it gives the reason. Quitting during a build asks first. The new-task form lists the branches of a set repository through the client. The actions that add and remove a repository edit the folder, say that an approval is necessary, and are not offered without a folder. States as in S1-S6.
- **Test scenarios:** A changed folder shows a note at start and in the new-task form. A background refresh does not close an unchanged confirmation. A second approval cannot start while one runs. With an old check, a start triggers one background check. Covers AE12: while no client runs, a new set version does not change the active version.
- **Verification:** A slow git host does not block a key press.

### U10. `narsor-web`
- **Goal:** The same actions in a local web UI. **Requirements:** R4, R5, R16, R18, R23, R24. **Dependencies:** U7.
- **Files:** replace `crates/narsor-web/src/task_image.rs`; `crates/narsor-web/src/gateway.rs`, `crates/narsor-web/ui/js/ui/{task_image,sets,settings,newtask}.js`, `crates/narsor-web/ui/js/api.js`; test in `crates/narsor-web/ui-tests/` and `tests/integration/web_ui.rs`.
- **Approach:** Local routes below `/gateway/v1/catalog`. `passthrough` mode shows the running version only and runs no check. The proxy does not forward the write routes, so the browser cannot bypass the local flow. The new routes use the existing Host and Origin check and also require the session token, as the present image routes do. States as in S1-S6. In `passthrough` mode the branch of a set repository is a text field.
- **Test scenarios:** An approval with an old digest is refused. A request without the session token gets 401 and starts no job. A new page shows the running job. In `passthrough` mode there is no approval route and no button. Script text is shown as text, not as HTML.
- **Verification:** Cargo tests and `node --test` both pass; the first does not run the second.

### U13. Remove the old write paths
- **Goal:** The approval is the only write. **Requirements:** R2, R3, R16, R18. **Dependencies:** U8-U10.
- **Files:** delete `crates/narsor-server/src/catalog_sets.rs`, `crates/narsor-controller/src/local/image_command.rs`, `crates/narsor-api-client/src/task_image.rs`; `crates/narsor-server/src/{runtime.rs,internal_status.rs,api/routes/control.rs}`, `crates/narsor-engine/src/controller_protocol/service/task_image.rs`, `crates/narsor-api-client/src/api/client.rs`, `crates/narsor-shared/src/config/`; test in `tests/integration/{catalogue_versions,catalog_sets}.rs`.
- **Approach:** Remove the set loop with its routes, its own host keys and busy signal, the one-shot image command with `--definition` and separate publication, both image `PUT` routes, repository `POST` and `DELETE`, the setting `server.catalog` and the temporary source of U3, and the search in `~/.config/narsor/workflows` (C1). The server keeps the branch list for repositories that are not from a set. Without an active version the server refuses a new task with a clear reason, and an existing task waits.
- **Test scenarios:** A new server says that it has no catalogue and names the approval. The removed routes answer as unknown.
- **Verification:** The server reads catalogue files only from its version store, and no route changes a single item. `narsor-controller` has no image command.

### U11. Deployment, installation and documents
- **Goal:** No ConfigMap `narsor-catalog`, and one documented procedure. **Requirements:** R16, R19. **Dependencies:** U12, U13.
- **Files:** `deploy/helm/narsor-instance/` (also `templates/rbac-controller.yaml`), `deploy/kubernetes/controller-rbac.yaml`, `deploy/kind/`, `deploy/kubernetes/controller.yaml`, `dist/install.sh`, `crates/narsor-admin/src/{task_pod.rs,cluster/fake.rs,commands/tests.rs}`; `docs/user/{catalogue,task-image,kubernetes,configuration}.md`, `docs/operations/{server,cluster-contract,observer-worker}.md`, `docs/user/local-docker.md`, `deploy/site-profiles/rancher-kyverno/manifests/kyverno-policy.yaml`, `docs/install/`, `docs/dev/{architecture,components}.md`; test in `tests/integration/{deploy_manifests,docs_links,state_ownership}.rs`.
- **Approach:** Remove the ConfigMap `narsor-catalog` and the init step of the server, but keep the step that prepares the observer secrets. Extend the admission rules for ConfigMaps (KTD11). The Pod of the `narsor-admin doctor` dry-run gets a `projected` ConfigMap volume, and the cluster contract names this volume type. Name the size limit that an ingress must permit (KTD5). The `frontend` role no longer installs `narsor-controller`. Record the decisions from D106 and mark D97, D100, D102 and D103 where they change.
- **Test scenarios:** The rendered chart has no `narsor-catalog` and still has the observer secrets. Covers AE1: on kind, a laptop without a server approves a component `team/glab`, and the cluster has no secret for the set.
- **Verification:** `cargo test --workspace` and the kind smoke test pass.

## Installation

All programs come from one release and are installed on a clean system. There is no mixed-version support and no order of update.

## Risks

- **The code move in U1 is large.** Do it as a move without other changes, and check it before the next unit.
- **The client runs code from a git repository.** A security specialist must review U2, U4-U7, U10 and U12 before release.

## Left for the implementation

- Exact names of types, routes and messages.
- The exact limit for the total size of a catalogue.

## Sources

- Origin document, and D82, D97, D100, D102-D104 in `docs/dev/architecture.md`.
- `docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md`
- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`
- `docs/solutions/ui-bugs/tui-confirmation-popup-closed-by-background-refresh-2026-10-26.md`
- `docs/plans/2026-12-23-1533-feat-podman-engine-plan.md`
