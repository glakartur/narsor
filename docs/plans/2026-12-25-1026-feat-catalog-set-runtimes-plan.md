---
title: Catalog Sets with Their Own Runtimes - Plan
type: feat
date: 2026-12-25
topic: catalog-set-runtimes
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Catalog Sets with Their Own Runtimes - Plan

## Goal Capsule

- **Objective:** A catalog set that ships its own runtime files works on an instance after approval, with no runtime files written by the owner. Its tasks run in the set's task image, and its automation scripts run in the set's automation image.
- **Means:** Each set can have its own runner runtime and automation runtime, keyed by set prefix and kind (KTD1). Narsor chooses the runtime by the set context, with the order "own set first, else the owner's" that `resolve_reference` already uses for catalog items (KTD5; component names: KTD4).
- **Product authority:** GitHub issue #283 and the owner's answers in the scoping dialogue of 2026-12-25. The Product Contract below wins on behavior; the KTDs win on mechanism.
- **Execution profile:** one pull request, units U1 to U8 in dependency order. Rust workspace; `cargo test --workspace` is the gate.
- **Stop conditions:** stop and report if a stored catalogue version, task record or launch spec of the base commit stops loading or verifying (KTD2, KTD6), or if a set runtime can name a component of another set (R4).
- **Who finishes:** the implementing agent lands all units, the docs (U8) and `docs/operations/updates.md` in the same PR. No push or merge without the owner.
- **Open blockers:** none.

---

## Product Contract

### Summary

A set may contain `runtime/runner.yaml` and `runtime/automations.yaml`. On approval, Narsor builds a task image and an automation image for each set that has these files. Narsor chooses the runtime of a task or a script from the set context of the item that created it, in the order "own set first, else the owner's". A set without runtime files, and every local item, use the owner's runtimes as today.

### Problem Frame

Today an instance has exactly two runtimes, and both are owner files. To use a set, the owner must write `runtime/runtime-runner.yaml` and `runtime/runtime-automation.yaml` by hand and name each component of the set by its prefix. The set author cannot know the prefix. Because of this, `narsor-setup` needs an install script that rewrites component names. A set that is approved without these owner files does nothing useful: its queues wait with `runtime-automation is not published`, and its tasks have no task image.

### Requirements

**Set runtime files**

- R1. A set may contain `runtime/runner.yaml`, `runtime/automations.yaml`, both, or neither. Each path is resolved in the set like the set's other item paths. The set file schema does not change.
- R2. Sync copies the runtime files of a set with the set's items. The catalogue layout accepts them under `sets/<prefix>/runtime/`.
- R3. A set runtime file has the same format as the owner's runtime file of the same kind.
- R4. A set runtime file names components by plain names. Each name resolves by the lookup rule of the set context: the component of its own set if the set has it, else a local component. A qualified name is refused, as in every other set item.
- R5. A set runtime that has a problem (a refused name, a missing component, an invalid file) blocks the approval. The message names the set and the file.

**Which runtime is used**

- R6. A runtime is chosen separately for each kind. The context `InSet(P)` gets the runtime of set P of that kind if P has one, else the owner's runtime of that kind. Any other context gets the owner's runtime.
- R7. A task that a run of an automation creates gets its runner runtime from that automation's context (`run_lookup`). This rule applies to the workflow of the task too: a set automation of P that creates a task with a local workflow gives that task P's runner runtime.
- R8. A task that a person or a client creates gets its runner runtime from the set of its resolved workflow. A workflow `P/x`, or a plain `x` that resolves to `P/x`, gives `InSet(P)`. A local workflow gives the owner's runtime.
- R9. A script of a set automation, or of a set queue's entry or exit, runs in the automation runtime chosen for that set by R6. A local script runs in the owner's automation runtime.
- R10. A task records the runtime that was chosen for it. The task's pinned environment (`environment_identity`), the outdated-image check, admission (a missing task image refuses the task) and `task refresh-env` use that runtime's current image.

**Secrets**

- R11. A task or a script gets exactly the secrets of the components of the runtime chosen for it. The secret store, the commands that set secrets, and the Kubernetes Secrets do not change.

**Images, approval and status**

- R12. An approval builds or keeps one image for each runtime that has a definition: the owner's two runtimes and the runtimes of each set. A runtime whose definition and components did not change keeps its approved image, as today.
- R13. `catalog status`, the image check for new upstream versions, and the upstream choice (`--without <runtime>`) show and accept each runtime by a name that identifies its set, for example `team/runtime-runner`.
- R14. Each automation image that is in use has its own automation worker, with the same replace and hold rules as the single worker today.
- R15. Kubernetes and a registry handle each set image with the same rules as the owner's two images: push by the client, pull by the controller, kept by the server for recent versions.
- R16. The process work mode (no image) does not change.

**Documentation**

- R17. The user documentation for sets, runtimes, the task image and automations describes set runtimes and the choice rule. Earlier descriptions that say or imply that a set does not bring a runtime are updated.

### Key Flows

- F1. **A set installs itself.** **Trigger:** the owner registers set `team` whose repository has both runtime files, then approves. The approval builds `team`'s two images. `team`'s queues and automations run in `team`'s automation image, and their tasks run in `team`'s task image. The owner wrote no runtime file. Covers R1, R2, R6, R7, R9, R12.
- F2. **The owner starts a set workflow.** `narsor-cli task create review …`, where only `team` has `review`, creates a task in `team`'s task image. Covers R8.

### Acceptance Examples

- AE1. **Covers R4, R5.** A set runtime names `rust`. The set has `components/rust`, so the name resolves to `team/rust`. With no set component `rust` but a local `rust`, it resolves to the local component. With neither, the approval is refused and the message names `team` and `runtime/runner.yaml`. A name `other/rust` is refused.
- AE2. **Covers R6.** Set `team` has only `runtime/runner.yaml`. Its tasks use `team`'s task image. Its automation scripts use the owner's automation image.
- AE3. **Covers R7.** A run of automation `team/triage` creates a task with the local workflow `fix`. The task runs in `team`'s task image. A run of a local automation that creates a task with workflow `team/review` runs in the owner's task image.
- AE4. **Covers R8.** A person creates a task for `team/review`: it gets `team`'s task image. A person creates a task for local `fix`: it gets the owner's task image.
- AE5. **Covers R11.** The owner's runtime has a component with secret `A`, and `team`'s runtime has a component with secret `B`. A `team` task gets `B` and not `A`. An owner task gets `A` and not `B`.
- AE6. **Covers R12, R13.** A second approval in which only `team`'s runner file changed builds only `team`'s task image. `catalog status` shows a "new image" line for `team/runtime-runner` only.
- AE7. **Covers R10.** After an approval with a new `team` task image, a `team` task shows as outdated. `task refresh-env` moves it to `team`'s new image, not to the owner's image.
- AE8. **Covers R6.** A set without runtime files behaves as today: its items use the owner's runtimes.

### Scope Boundaries

- No change by the owner to a set's runtime: no override, no added component, and no switch to turn it off. The owner can supply a component through the local fallback in R4.
- No separate secret store for each set.
- A set runtime cannot name a component of another set. There are still no dependencies between sets.
- No choice of an image by repository, queue or step. A repository from a set does not change the runtime of a task.
- No change to the set file schema and no change to profiles.
- The `narsor-setup` repository and its install script are not changed here.

#### Considered and not built

- **A server guard against an old controller that runs a set task in the owner's image.** An old controller sends no task id in its runtime query (KTD7), so it gets the owner's image. The update order in `docs/operations/updates.md` (U8) puts controllers with the server, as for every protocol change. Build a guard only if an instance is found to run mixed versions for longer than one update.
- **A runtime re-choice on `task refresh-env` when a set gains a runtime later.** The task keeps its recorded runtime (KTD6). Re-choose only if owners ask to move old tasks of a set into a set image that came after them.

- **A proposal view of the local components that a set runtime resolves to.** Through the local fallback of R4, a set runtime can name an owner's local component and so get its secrets. The owner's approval of the set change is the gate. Add the view if owners approve set updates without reading their runtime files.

#### Deferred to Follow-Up Work

- Remove the component-name rewrite from the `narsor-setup` install script once this ships (other repository).
- A per-set view of automation-worker state in the web UI and the TUI (today they show one worker).

### Key Decisions

- **One image pair for each set, not a merge into the instance images.** (session-settled: user-directed — chosen over merging set runtimes into the instance's two images and over doing that merge first with per-set images as a follow-up: the issue's goal is that a set's tasks run in the set's own runtime.) This reverses the boundaries "No choice of an image by repository, workflow or step" and "Two runtimes, not a general set of named images" in `docs/brainstorms/2026-12-22-runner-and-automation-runtimes-requirements.md`. It also reverses "A set does not bring or merge `runtime.yaml`" in `docs/brainstorms/2026-12-19-shared-catalog-sets-requirements.md`. Governs R1, R12, R14.
- **The context of the item that created the task chooses the runtime, by the existing lookup order.** (session-settled: user-directed — chosen over "the workflow chooses the task image" and over "a set repository forces the set image": runtime choice reuses the set context and the order "own set first, else local" that item lookup already uses.) Governs R6, R7, R9.
- **A person's or a client's request uses the set of the resolved workflow.** (session-settled: user-approved — chosen over "always the owner's runtime for a request".) Governs R8.
- **No owner override in this work.** (session-settled: user-approved — chosen over a switch in `catalog-sets.yaml` and over components added by the owner.) Governs R4.
- **Secrets follow the chosen runtime, and storage does not change.** (session-settled: user-directed — chosen over per-set secret stores: only the way a runtime is chosen changes.) Governs R11.
- **Fixed paths in the set, and the set file does not change.** (session-settled: user-approved — chosen over a `runtimes:` key in the set file.) Governs R1.
- **Set runtime components resolve as "own set first, else local".** This follows from the lookup rule. Another set's component is refused. Governs R4.

### Dependencies / Assumptions

- The task records its chosen runtime when it is created (R10). If the set later loses that runtime file, a refresh applies R6 again and gets the owner's runtime.
- When a runtime file of a set is removed, its items fall back to the owner's runtime at the next approval.
- One automation worker for each automation image costs one container or Pod for each set that has `runtime/automations.yaml`. This is accepted.

### Sources / Research

- `crates/narsor-shared/src/qualified_name.rs` — `Lookup`, `resolve_reference`, `split_qualified`, `set_prefix_problem` (`MAX_SET_PREFIX_LEN = 32`).
- `crates/narsor-engine/src/controller_protocol/service/tasks/create.rs` — `create_task_from`, `run_lookup`, `resolve_launch_names`, `create_sealed_task` (local API, spec already sealed).
- `crates/narsor-catalog/src/layout.rs` — `place_of` refuses `sets/<p>/runtime/…` today (test `only_a_path_of_the_layout_has_a_place`).
- `crates/narsor-catalog/src/sets/sync.rs` — `copy_items`, `listed_path` (paths relative to the checkout root), `is_inside_checkout`, `Budget`.
- `crates/narsor-model/src/domain/runtime_catalog.rs` — `RuntimeFile`, `load_runtime`, `check_runtime_file`, `read_runtime_file`, `old_format_problem`. Component names are taken literally today.
- `crates/narsor-catalog/src/validate.rs` — `runtimes()`, `components()`, `ValidationProblem` (`"{file} ({source}): {reason}"`).
- `crates/narsor-protocol/src/controller/catalogue.rs` — `CatalogueContent.images: BTreeMap<RuntimeKind, TaskImageRecord>`, `deny_unknown_fields`. `crates/narsor-server/src/catalogue/store.rs` re-checks `version_id` from the re-serialized manifest.
- `crates/narsor-catalog-client/src/{facts.rs,draft.rs,images/mod.rs,images/local.rs,state.rs,secrets.rs,choice.rs,overview.rs,client.rs}` — every image map and choice is keyed by `RuntimeKind`.
- `crates/narsor-protocol/src/controller/enrollment.rs` — `ActiveRuntimeQuery`, `ActiveRuntime`, `WantedAutomationWorker`, `HeartbeatRequest`/`HeartbeatResponse`.
- `crates/narsor-engine/src/controller_protocol/service/{task_image.rs,automation_worker.rs,observers/schedule.rs,observers/hooks.rs}` and `crates/narsor-engine/src/controller_protocol/credentials.rs` — one runner image, one wanted worker, one worker session, unfiltered claims.
- `crates/narsor-engine/src/orchestration/model.rs` — `TaskRecord`, `SchedulingPolicy.task_image_missing`; `crates/narsor-engine/src/scheduling/limit_stop.rs` fills it.
- `crates/narsor-controller-runtime/src/controller.rs` — `active_start`, `launch_start`, `assemble_if_missing`, `ActiveStart::of` (`image_outdated`), the component-copy keeper at the `ActiveRuntimeQuery::default()` call.
- `crates/narsor-controller-runtime/src/automation_worker.rs`, `backend.rs` — one `AutomationWorker`, singleton backend methods.
- `crates/narsor-controller/src/kubernetes/automation_worker.rs` (`POD = "narsor-automation-worker"`, `SECRETS = "narsor-observer-secrets"`), `crates/narsor-controller/src/local/container/automation_worker.rs`.
- `deploy/site-profiles/rancher-kyverno/manifests/kyverno-policy.yaml` and `docs/operations/cluster-contract.md` — admission policies that name the worker Pod exactly; `tests/integration/deploy_manifests.rs::the_documented_admission_policies_are_the_tested_ones` ties them together.
- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md` — stored bytes that a hash covers must stay byte-identical; `deny_unknown_fields` request types refuse old or new fields.
- `docs/plans/2026-12-22-002-feat-runner-and-automation-runtimes-plan.md`, `docs/plans/2026-12-25-0416-feat-catalog-sets-keyed-by-prefix-plan.md`.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **A runtime key `RuntimeKey { set: Option<prefix>, kind: RuntimeKind }` in `narsor-protocol`, written as one string.** The owner's keys are written as today's `RuntimeKind` wire values (`runner`, `automation`); a set's key is `<prefix>/<kind>` (`team/runner`). Its name for people is the definition name, qualified for a set: `runtime-runner`, `team/runtime-runner`. Its order is owner first (runner, then automation), then sets by prefix, so a map of owner keys serializes exactly as a `RuntimeKind` map does. Chosen over a second `set_images` map, which doubles every image code path, and over struct-shaped map keys, which JSON maps cannot hold. Governs the mechanism of R12, R13.
- KTD2. **One image map keyed by `RuntimeKey` everywhere an image map exists today.** This covers `CatalogueContent.images`, client `state.json` (`upstream`, `skipped`), `unsent.json`, `Built.images`, `Facts.runtimes`, `Situation.gone_images`, `ImageView` and `Choice::Upstream`. A manifest or state file of the base commit re-serializes byte for byte, so `version_id`, `content_digest` and old client files stay valid. A server of the base commit refuses a manifest with a set key (`deny_unknown_fields` and the key parse): the server updates before clients approve a set with runtimes (U8, `updates.md`).
- KTD3. **Set runtime files live at fixed paths, read like listed items.** `sets/<p>/runtime/runner.yaml` holds the runner runtime and `sets/<p>/runtime/automations.yaml` the automation runtime. Sync reads them relative to the checkout root with the checks of `listed_path` (inside the checkout, not in `.git`, a file) and copies a present file to the generation's `runtime/` folder. An absent file is no problem. The layout item is `ItemKind::Runtime` named `<p>/runtime-runner` or `<p>/runtime-automation`. The `runtime.yaml` old-format check is not applied in a set. Implements R1, R2.
- KTD4. **`load_runtime` takes the runtime's source; a set resolves component names through `resolve_reference`.** The owner's runtime keeps literal names, so `team/glab` in an owner file still works. A set P's runtime resolves each name with `resolve_reference(Component, name, Lookup::InSet(P), has, sets)`, where `has` checks `sets/P/components/<name>/` (the store's `has_file_item` is false for folder kinds, so it needs its own closure). `resolve_reference` already refuses a qualified name in a set. The resolved name (`team/rust` or `rust`) goes into the `RuntimeDefinition`, so component folders, secrets and start manifests follow `component_dir` unchanged. A failed resolution is a `ValidationProblem` on `sets/<p>/runtime/runner.yaml` with source `set '<p>'`. Implements R3, R4, R5.
- KTD5. **One choice function on the catalogue version: `runtime_for(kind, set: Option<&str>) -> RuntimeKey`.** It returns `(P, kind)` when the version has an approved image for that key, else the owner's key of that kind. A `Lookup::InSet(P)` gives `Some(P)`; `LocalCatalog` and `Request` give `None`. Task creation, the runtime answer to a controller, admission, the task summary and worker routing all call it, so the fallback of R6 lives in one place. Implements R6.
- KTD6. **The task records its runner runtime on `TaskRecord.runtime: Option<String>` (set prefix; `None` is the owner).** The field has `#[serde(default, skip_serializing_if = "Option::is_none")]` and stays outside `TaskLaunchSpec` and `ResolvedEnvironment`, so the launch digest, the request digest, `environment_identity` and the sealed local-API path stay valid. It is set at creation to the set of `runtime_for(Runner, context)`: `run_lookup` of the provenance for an automation run (R7), else the prefix of the resolved workflow id (R8). At use, KTD5 applies again to the recorded prefix, so a set that lost its runtime falls back to the owner's. Chosen over a field in the launch spec (breaks the digest of the sealed local-API spec) and over choosing anew at each use (R10 asks for a record).
- KTD7. **The controller asks for the runtime of one task: `ActiveRuntimeQuery.task: Option<TaskId>`.** The server answers `image` and `start[Runner]` of that task's runtime and names it in a new `ActiveRuntime.runtime: Option<String>`. A query without a task gets the owner's image as today, plus a new `set_start: BTreeMap<String, BTreeMap<RuntimeKind, Vec<ComponentStartManifest>>>` so the component-copy keeper keeps the copies of set runtimes. All new fields are `default`/`skip_serializing_if`. `active_start` takes the task id at both call sites (`assemble_if_missing`, `launch_start`), so `image_outdated` and refresh use the task's image. Implements R10, R11 (assembly reads the secrets from the answered record).
- KTD8. **Admission tests each task against its own runtime.** `SchedulingPolicy.task_image_missing: bool` becomes the set of runner keys without an image, and `hold_reason` tests the task's `runtime_for(Runner, task.runtime)`. An owner without `runtime-runner.yaml` no longer holds the tasks of a set that has one (F1). Implements R10.
- KTD9. **One automation worker for each automation image, keyed by `RuntimeKey`.**
  1. The server wants one worker for the owner's automation image and one for each set with an automation image. `HeartbeatResponse.automation_worker` stays the owner's; a new `set_automation_workers: BTreeMap<String, WantedAutomationWorker>` holds the others. `HeartbeatRequest` reports the same way.
  2. Worker sessions, `WorkerGate`, `WorkerClaim` and holds are kept per key. A worker's claim returns only runs and queue hooks whose `runtime_for(Automation, prefix of the automation or queue)` is its key.
  3. The controller keeps one `AutomationWorker` per key with today's lifecycle; backend worker methods take the key.
  4. The Kubernetes Pod of a set worker is `narsor-automation-worker-set-<prefix>-w` (at most 63 characters). The `-set-` part keeps it apart from `narsor-automation-worker-reader` and `narsor-automation-worker-launch-*`. The fixed `-w` end keeps the name valid for a prefix that ends in `-` (`set_prefix_problem` allows it). The local container name gets the same suffix. The admission policies (`kyverno-policy.yaml`, `docs/operations/cluster-contract.md`) change in three places: the worker-name precondition of `automation-secrets-only-in-the-worker` also accepts `narsor-automation-worker-set-*`; the protected secret list also holds `narsor-automation-worker-set-*-launch-*` (the launch secret of a set worker); the exact-name check of `controller-deletes-only-task-pods` also accepts `narsor-automation-worker-set-*`.
  5. Every worker reads the one `narsor-observer-secrets` Secret, but sees only the keys its scripts need: the component secrets of its runtime and the own secrets of the automations and queues it runs. On Kubernetes the projected volume lists those keys (`items`, as task Pods do in `crates/narsor-controller/src/kubernetes/manifest.rs`); a local container worker gets a secrets folder that holds only those files. Scripts run as the worker's user, so a mount of the whole Secret would give a set script the owner's secrets (R11).
  6. Authentication of a worker bearer gives its key. The result and ended routes of a run refuse a run whose key is not the worker's, with the same predicate as hold and claim, so a set script that reads its worker's credential cannot report on an owner run.

  Implements R9, R11, R14, R15.
- KTD10. **The process mode keeps one server-run worker that claims every run.** Process controllers never ask for an image, and `WorkerSite::Server` gets no runtime today. Implements R16.
- KTD11. **People see a runtime by its name.** `catalog status`, the proposal's `Images:` lines, the web catalogue page and `--without` use `runtime-runner` and `team/runtime-runner`. `Choice` parses `<prefix>/runtime-runner` and `<prefix>/runtime-automation` as upstream choices; a set prefix cannot contain `/`, so no set name collides. Implements R13.

### High-Level Technical Design

The runtime choice (KTD5) and where each consumer applies it:

```mermaid
flowchart TB
  subgraph creation[Task creation]
    A1[automation run of P/x] -->|run_lookup: InSet P| C
    A2[local automation run] -->|LocalCatalog| C
    P1[person or client: workflow P/w] -->|InSet P| C
    P2[person or client: local workflow] -->|none| C
    C{runtime_for Runner, set}
    C -->|P has runner image| R1[TaskRecord.runtime = P]
    C -->|else| R0[TaskRecord.runtime = none]
  end
  R1 --> U[at use: runtime_for Runner, recorded set]
  R0 --> U
  U --> Q[ActiveRuntime for the task: image + start]
  U --> AD[admission: hold when that key has no image]
  U --> SU[task summary: task_image]
  subgraph scripts[Scripts]
    S1[run or hook of P/x] --> SC{runtime_for Automation, P}
    S2[local run or hook] --> SO[owner automation key]
    SC -->|P has automation image| W1[worker narsor-automation-worker-set-P]
    SC -->|else| W0[worker narsor-automation-worker]
    SO --> W0
  end
```

The keys and where they travel (KTD1, KTD2, KTD7, KTD9):

```mermaid
flowchart TB
  F[set repo: runtime/runner.yaml, runtime/automations.yaml] -->|sync, KTD3| G[sets/P/runtime/ in the catalogue]
  G -->|load_runtime with set source, KTD4| D[Facts.runtimes keyed by RuntimeKey]
  D -->|need: build or keep| I[CatalogueContent.images keyed by RuntimeKey]
  I -->|approval| S[server: catalogue version]
  S -->|ActiveRuntime for task| CT[controller: task assembly and outdated check]
  S -->|automation_worker + set_automation_workers| CW[controller: one worker per key]
  S -->|kept images, key-agnostic| K[image collection]
```

### Assumptions

- **The upstream choice of R13 is the `--without <runtime>` value of `catalog diff` and `catalog approve`.** The scope names `--upstream`, but no such flag exists; `Choice::Upstream` is parsed from `--without`. Not taken: adding a new `--upstream` flag, which no requirement asks for.
- **The owner's lines in `catalog status` and in a proposal change from `runner` to `runtime-runner`** (KTD11), so every runtime has one name in every place. Not taken: keeping the short `runner` for the owner and a long name for sets, which gives one runtime two names.
- **A runtime is "chosen" by image presence in the active version, not by file presence** (KTD5). An approval always builds an image for each definition (R12), so both give the same answer after an approval. Image presence also covers the fallback when a set loses its file. Not taken: looking up definition files at each use.
- **The recorded runtime of a task does not change on `task refresh-env`** (KTD6); only the fallback of KTD5 applies. Not taken: re-choosing at refresh, which changes the image of old tasks when a set adds a runtime later.
- **A task that the local API creates from a sealed spec gets the set of its spec's `workflow_id`** through `split_qualified`. The client resolves the workflow name before it seals the spec. If the implementer finds that the sealed id can be plain for a set workflow, resolve it with `Lookup::Request` as `resolve_launch_names` does. Not taken: treating every sealed task as an owner task, which breaks R8 for that path.
- **A set with `runtime/automations.yaml` but no automations or queues still gets a worker** (R14 counts images, and the scope accepts one worker per set with the file). Not taken: starting a worker only for sets with scripts, which adds a second rule.
- **The published-image control routes (`/control/v1/task-image`, `/control/v1/automation-image`) stay owner-only.** No requirement names them, and the gateway and server target use the owner's image. Not taken: adding set keys to these routes.

### Sequencing

```mermaid
flowchart TB
  U1[U1 RuntimeKey and wire fields] --> U2[U2 layout and sync]
  U1 --> U3[U3 set runtime loading and validation]
  U2 --> U3
  U3 --> U4[U4 client images, status, choices]
  U3 --> U5[U5 server catalogue version and runtime_for]
  U5 --> U6[U6 task runtime record, runtime answer, admission]
  U5 --> U7[U7 one worker per automation image]
  U4 --> U8[U8 docs and update notes]
  U6 --> U8
  U7 --> U8
```

### Risks

| Risk | Mitigation |
|---|---|
| A stored manifest, task or client file of the base commit stops loading or verifying. | KTD1 order and string form keep owner keys byte-identical; new fields are `default`/`skip_serializing_if`; U1 and U6 add old-shape load tests. |
| A script reads or acts on another runtime's secrets or runs. | KTD9 items 5 and 6: each worker sees only its own keys, and one predicate guards hold, claim, result and ended; U7 tests the mounted keys and the refused result. |
| An old controller runs set tasks in the owner's image. | Update order in `updates.md` (U8); listed under "Considered and not built". |
| Kyverno or the documented admission policy blocks the new worker Pods. | U7 updates `kyverno-policy.yaml` and `cluster-contract.md` together; `deploy_manifests.rs` keeps them equal. |

---

## Implementation Units

### U1. Runtime key and protocol fields

**Goal:** add `RuntimeKey` and the new optional wire fields, with every old shape still readable and byte-identical.

**Requirements:** R12, R13, R10 (wire part), R14 (wire part); KTD1, KTD2, KTD7, KTD9.

**Dependencies:** none.

**Files:**
- `crates/narsor-protocol/src/controller/task_image.rs` (add `RuntimeKey` beside `RuntimeKind`, with `Display` = name, `FromStr`/serde = wire string, `Ord` of KTD1)
- `crates/narsor-protocol/src/controller/catalogue.rs` (`CatalogueContent.images` keyed by `RuntimeKey`)
- `crates/narsor-protocol/src/controller/enrollment.rs` (`ActiveRuntimeQuery.task`, `ActiveRuntime.runtime`, `ActiveRuntime.set_start`, `HeartbeatResponse.set_automation_workers`, `HeartbeatRequest` set worker reports)
- `crates/narsor-catalog/src/manifest.rs` (only if the digest helpers name the key type)
- Tests: `crates/narsor-protocol/src/controller/task_image.rs` (unit tests), `crates/narsor-protocol/src/controller/catalogue.rs` (unit tests)

**Approach:**
1. `RuntimeKey::owner(kind)` and `RuntimeKey::set(prefix, kind)`; the set prefix is checked with `set_prefix_problem` on parse.
2. Change the key type of `CatalogueContent.images`; update its compile-time users to wrap `RuntimeKind` as owner keys, so the build stays green before U4 and U5 use set keys.
3. Add the optional fields with `#[serde(default, skip_serializing_if = …)]`.

**Patterns to follow:** `RuntimeKind` serde and `FromStr` in the same file; optional-field style of `ActiveRuntime`.

**Test scenarios:**
- `task_image.rs`, `a_runtime_key_reads_back_from_its_wire_text_and_shows_its_name`: table of owner runner, owner automation and `team/runner`, asserting wire text (`runner`, `team/runner`), name (`runtime-runner`, `team/runtime-runner`) and parse round trip; `other/x`, `Team/runner` and `a/b/runner` are refused.
- `catalogue.rs`, `a_manifest_of_two_owner_images_serializes_as_before`: a `CatalogueContent` JSON with keys `runner` and `automation` from the base commit parses and re-serializes byte for byte (guards `version_id`, KTD2).
- `catalogue.rs`, `owner_images_come_before_set_images_in_the_written_map`: keys `team/runner`, `automation`, `runner` serialize in the order `runner`, `automation`, `team/runner`.
- `enrollment.rs` (existing test module or new), `a_runtime_query_and_answer_without_the_new_fields_read_as_before`: old `ActiveRuntimeQuery`, `ActiveRuntime` and `HeartbeatResponse` JSON parse with `task = None`, empty `set_start`, empty `set_automation_workers`, and re-serialize without the new keys.

**Verification:** the workspace builds; the protocol tests pass; no existing catalogue-version test changes its expected digest.

### U2. Layout and sync of set runtime files

**Goal:** a set's runtime files are copied by sync and have a place in the catalogue layout.

**Requirements:** R1, R2; KTD3.

**Dependencies:** U1.

**Files:**
- `crates/narsor-shared/src/catalog_paths.rs` (`set_runtime_file(prefix, kind)`, and the set file names `runner.yaml`, `automations.yaml`)
- `crates/narsor-catalog/src/layout.rs` (`place_of`: arm for `[SETS_DIR, p, RUNTIME_DIR, file]`)
- `crates/narsor-catalog/src/sets/sync.rs` (`copy_items`: copy present runtime files after the listed items, within the same `Budget`)
- `crates/narsor-catalog-client/src/draft.rs` / `compose.rs` (only if `Situation::fetched` copies by item kind and must take the `runtime/` folder)
- Tests: `crates/narsor-catalog/src/layout.rs`, `crates/narsor-catalog/src/sets/sync.rs` (unit tests)

**Approach:**
1. Map file name to kind only through `catalog_paths`, so layout and sync share it.
2. In sync, an absent `runtime/runner.yaml` or `runtime/automations.yaml` is skipped silently; a present path that is a folder, leaves the checkout, or is in `.git` is a set problem with the text style of `listed_path` (`runtime: 'runtime/runner.yaml' is not a file`).

**Patterns to follow:** `listed_path`, `copy_file`, existing sync tests with a fake fetcher.

**Test scenarios:**
- `layout.rs`, `only_a_path_of_the_layout_has_a_place` (extend the table): `sets/team/runtime/runner.yaml` is `Runtime` named `team/runtime-runner`; `sets/team/runtime/automations.yaml` is `Runtime` named `team/runtime-automation`; `sets/team/runtime/runtime-runner.yaml` and `sets/team/runtime/other.yaml` are still refused.
- `sync.rs`, `a_sync_copies_the_runtime_files_of_a_set_and_needs_none`: a repository with both files gets both copied to the generation's `runtime/`; a repository with neither syncs as before with no problem. Covers AE8 at the sync level.
- `sync.rs`, `a_runtime_path_that_is_a_folder_or_leaves_the_repository_is_a_set_problem`: `runtime/runner.yaml` as a folder, and as a symlink to a file outside the checkout, each give one set problem and keep the previous copy.

**Verification:** a synced set with runtime files shows the files under `sets/<p>/runtime/` of the composed catalogue.

### U3. Loading and validating set runtimes

**Goal:** a set runtime loads with set-context component names, and every problem blocks the approval with the set and file named.

**Requirements:** R3, R4, R5; KTD4. Covers AE1.

**Dependencies:** U1, U2.

**Files:**
- `crates/narsor-model/src/domain/runtime_catalog.rs` (`load_runtime` and `check_runtime_file` take a runtime source: owner or set P; `RuntimeDefinition` carries its `RuntimeKey`; `RuntimeError` display uses the key name)
- `crates/narsor-catalog/src/validate.rs` (`runtimes()` also loops over the sets present in `sets/` and over both kinds; `components()` unchanged except for resolved names)
- `crates/narsor-server/src/catalogue/staged.rs` (`problems_of_images` and `definition_file` take a `RuntimeKey`)
- `crates/narsor-engine/src/controller_protocol/service/task_image.rs` (`image_problems` takes the kind from the key; the automation fetch-secret rule stays per kind)
- Tests: `crates/narsor-model/src/domain/runtime_catalog.rs` (unit tests), `tests/integration/catalogue_validation.rs`

**Approach:**
1. Owner source: today's literal behavior and old-format check.
2. Set source: resolve names per KTD4 before `component_dir`; skip `old_format_problem`.
3. In `validate.rs`, a set runtime problem goes through `refuse_path` on `sets/<p>/runtime/<file>`, so `ValidationProblem` derives source `set '<p>'` and the item `<p>/runtime-runner` from `place_of`.

**Patterns to follow:** `resolve_reference` use in `crates/narsor-catalog/src/automations/catalog.rs`; the `Catalog` test fixture in `runtime_catalog.rs`.

**Test scenarios:**
- `runtime_catalog.rs`, `a_set_runtime_resolves_a_plain_component_to_its_set_first_then_local`: table — set has `components/rust` → `team/rust`; set lacks it, local has it → `rust`; neither → error naming `rust`. Covers AE1.
- `runtime_catalog.rs`, `a_set_runtime_refuses_a_qualified_component_name`: `other/rust` and `team/rust` written in `sets/team/runtime/runner.yaml` are refused with the "prefix is chosen by the instance" reason. Covers AE1.
- `runtime_catalog.rs`, `an_owner_runtime_still_names_a_set_component_by_its_prefix`: owner file with `team/glab` loads as today.
- `catalogue_validation.rs`, `a_set_runtime_problem_names_the_set_and_its_file` (table): missing component, qualified name, unknown key in the file, bad base reference; each problem's file is `sets/team/runtime/runner.yaml` or `…/automations.yaml` and its source is set `team`. Covers AE1.
- `catalogue_validation.rs`, `a_complete_catalogue_with_a_set_and_a_files_only_component_is_valid` (extend): the set also has both runtime files and the catalogue stays valid.

**Verification:** a draft with a broken set runtime shows the blocker "the catalogue is not valid" with the set-named problem; the server refuses the same commit.

### U4. Client images, status and choices per runtime key

**Goal:** an approval builds or keeps one image per runtime key, and status, proposals, upstream checks and `--without` name each runtime with its set.

**Requirements:** R12, R13, R15; KTD2, KTD11. Covers AE6.

**Dependencies:** U3.

**Files:**
- `crates/narsor-catalog-client/src/facts.rs` (`Facts.runtimes` keyed by `RuntimeKey`; read owner and set runtimes)
- `crates/narsor-catalog-client/src/images/mod.rs`, `images/local.rs` (maps keyed by key; image tag `narsor-task-image:<prefix>-<kind>-<hash>-<uuid>` for a set; build messages use the key name)
- `crates/narsor-catalog-client/src/draft.rs` (`gone_images`, `approved_image`, `upstream`, `draft`, `is_active` by key)
- `crates/narsor-catalog-client/src/state.rs` (`upstream`, `skipped`, `unsent_images` by key)
- `crates/narsor-catalog-client/src/secrets.rs` (`reader_of` maps `sets/<p>/runtime/runner` and `…/automations` items to their kind; the Kubernetes Secret per kind does not change)
- `crates/narsor-catalog-client/src/choice.rs`, `overview.rs` (`ImageView.runtime: RuntimeKey` keeps the wire string; a new `ImageView.name` string carries the name for people)
- `crates/narsor-catalog-client/src/client.rs` (`skip_upstream`, `read_upstream`, build check loop)
- `src/cli/catalog_text.rs`, `src/cli/catalog.rs`, `src/tui/task_app/catalogue.rs`
- `crates/narsor-web/ui/js/ui/catalogue.js` (the image list prints `image.name`)
- Tests: `crates/narsor-web/ui-tests/catalogue.test.mjs`, `crates/narsor-catalog-client/src/choice.rs`, `crates/narsor-catalog-client/src/state.rs` (unit tests), `tests/integration/catalogue_images.rs`, `tests/integration/cli_catalog.rs`

**Approach:**
1. Replace `RuntimeKind` keys by `RuntimeKey` in the files above; `need` stays unchanged per key.
2. `Choice` parses `<prefix>/runtime-runner|runtime-automation` with `split_qualified` (KTD11); the error text names that form.
3. Status line `new image for <name>: <reason>` and proposal lines use the key name.

**Patterns to follow:** existing `need` decisions and `catalogue_images.rs` fixtures with a fake `ImageEngine`.

**Test scenarios:**
- `catalogue_images.rs`, `only_a_runtime_whose_definition_changed_gets_a_new_image` (extend to sets): owner runner, owner automation, `team` runner and `team` automation are approved; then only `sets/team/runtime/runner.yaml` changes; the second draft builds only `team/runner` and keeps the other three records. Covers AE6.
- `catalogue_images.rs`, `a_set_runtime_without_components_is_its_base_image`: a set runner file with only `base` needs no build or registry, as for the owner.
- `cli_catalog.rs`, `catalog_status_names_a_new_set_image_with_its_set`: after the change above, `narsor-cli catalog status` prints exactly one line `new image for team/runtime-runner: …`. Covers AE6.
- `choice.rs`, `every_choice_is_read_back_from_its_text_also_a_set_named_like_another_one` (extend): `team/runtime-runner` and `team/runtime-automation` read back as upstream choices of set keys; `team/runner` and `Team/runtime-runner` are refused.
- `catalogue.test.mjs`, a proposal fixture with an image `team/runtime-runner` renders the line `team/runtime-runner: a new image: …`.
- `state.rs`, `a_state_file_of_the_previous_version_loads_and_writes_the_same_keys`: a `state.json` with `upstream.runner` and `skipped.automation` loads and is written back with the same keys.
- `state.rs`, `a_pending_image_file_of_the_previous_version_loads_and_writes_the_same_keys`: an `unsent.json` with owner `runner` and `automation` images loads, and its request is written back with the same keys.

**Verification:** an approval of a catalogue with one set runtime pushes and records its image under `team/runner` in the manifest; `--without team/runtime-runner` leaves out its upstream versions.

### U5. Server catalogue version and the choice function

**Goal:** the server loads every runtime definition of a version, keeps images of every key, and offers `runtime_for` (KTD5).

**Requirements:** R6, R12, R15; KTD5. Covers AE2, AE8 (choice level).

**Dependencies:** U3.

**Files:**
- `crates/narsor-engine/src/catalogue.rs` (`VersionStart::read` loads owner and set runtimes; `image(key)`, `start_manifests(key)`, `automation_worker_definition(key)`, `runtime_for(kind, set)`; `CatalogueSnapshot` forwards)
- `crates/narsor-server/src/catalogue/store.rs` (check only: `kept_images` already takes every value of `content.images`)
- `crates/narsor-server/src/catalogue.rs` (the target from the owner's runner status stays owner-only)
- Tests: `crates/narsor-engine/src/catalogue.rs` (unit tests), `tests/integration/catalogue_versions.rs`

**Approach:** `runtime_for` returns the set key only when the version has an image for it; the automation-worker definition cache (`OnceLock`) becomes a per-key map.

**Patterns to follow:** current `VersionStart::read` and `image(kind)`.

**Test scenarios:**
- `catalogue.rs`, `the_runtime_of_a_set_context_is_the_sets_own_else_the_owners` (table): set `team` with only a runner image → `runtime_for(Runner, team)` is `team/runner`, `runtime_for(Automation, team)` is `automation`; set `plain` without runtimes → owner keys; `None` → owner keys. Covers AE2, AE8.
- `catalogue_versions.rs`, `the_images_of_the_active_and_the_previous_version_are_kept_or_not_known` (extend): a set image of the previous version stays in `kept_images`, and one of an older version leaves it.

**Verification:** an approved version with set runtimes reports their images through the engine's catalogue API.

### U6. Task runtime record, runtime answer and admission

**Goal:** each task records its runner runtime; its image, components, secrets, outdated check, admission and refresh follow that runtime.

**Requirements:** R7, R8, R10, R11; KTD6, KTD7, KTD8. Covers AE2, AE3, AE4, AE5, AE7, AE8.

**Dependencies:** U5.

**Files:**
- `crates/narsor-engine/src/orchestration/model.rs` (`TaskRecord.runtime`; `SchedulingPolicy` missing-image keys; `hold_reason`)
- `crates/narsor-engine/src/orchestration/control_plane.rs` / `NewTask` (carry the runtime into the record)
- `crates/narsor-engine/src/controller_protocol/service/tasks/create.rs` (`create_task_from` picks the context per KTD6; `create_sealed_task` derives it from the spec's workflow id)
- `crates/narsor-engine/src/scheduling/limit_stop.rs` (fill the missing keys)
- `crates/narsor-engine/src/controller_protocol/service/task_image.rs` (`active_runtime` answers by task; `set_start` without a task; `task_image_missing` per key)
- `crates/narsor-engine/src/controller_protocol/service/tasks/summary.rs` (`task_image` of the task's runtime)
- `crates/narsor-controller-runtime/src/controller.rs` (`active_start` takes the task id at the `assemble_if_missing` and `launch_start` calls; the copy keeper flattens `start` and `set_start`)
- `crates/narsor-controller-runtime/src/testkit.rs` (fake answers by task)
- Tests: `crates/narsor-engine/src/orchestration/model.rs` or the store tests that load records, `tests/integration/task_image_publish.rs`, `tests/integration/refresh_environment.rs`, `crates/narsor-controller-runtime/src/controller.rs` (tests)

**Approach:**
1. Creation: context = `run_lookup(provenance.observer_name)` for an automation run, else the prefix of the resolved `workflow_id`; record `runtime_for(Runner, context)`'s set.
2. Runtime answer: server resolves the task's record with KTD5; an unknown task id gives the owner's image (a task archived between calls).
3. Assembly reads secrets from the answered record (`record_secrets`), so R11 needs no new code in `assemble.rs`.

**Execution note:** start with the old-record load test, since the record is persisted.

**Patterns to follow:** `provenance` field on `TaskRecord`; `QueueReason::TaskImageMissing` flow; tests in `task_image_publish.rs`.

**Test scenarios:**
- Store or model tests, `a_task_record_of_the_previous_version_loads_as_an_owner_task`: a stored record without `runtime` loads with `None`, and saving it writes no `runtime` key.
- `task_image_publish.rs`, `a_task_runs_in_the_image_of_the_runtime_its_creator_chose` (table): automation `team/triage` creates task with local workflow `fix` → `team/runner` image; local automation creates task with `team/review` → owner image; person creates `team/review` → `team` image; person creates local `fix` → owner image; set `plain` without runtimes → owner image. Covers AE3, AE4, AE8.
- `task_image_publish.rs`, `a_task_gets_only_the_secrets_of_its_own_runtime`: owner runner component secret `A`, `team` runner component secret `B`; the `team` task's assembled environment has `B` and not `A`, the owner task has `A` and not `B`. Covers AE5.
- `task_image_publish.rs`, `a_set_task_starts_when_only_the_set_has_a_task_image`: owner has no `runtime-runner.yaml`, `team` has one; a `team` task is admitted and a local task waits with `TaskImageMissing`. Covers F1, AE2.
- `refresh_environment.rs`, `a_refresh_moves_a_set_task_to_its_sets_new_image`: approve a new `team` runner image; the `team` task is outdated, the owner task is not; after `task refresh-env` the `team` task's pinned base image is `team`'s new image. Covers AE7.
- `refresh_environment.rs`, `a_task_of_a_set_that_lost_its_runtime_refreshes_into_the_owners_image`: remove `team`'s runner file, approve, refresh: the task pins the owner's image.
- `controller.rs` tests, `a_task_is_told_that_its_image_is_older_than_the_scripts_until_its_refresh` (extend): the outdated flag compares with the task's own runtime image, not the owner's.

**Verification:** with the integration tests above green, a set task's environment, outdated flag and admission follow its set's image.

### U7. One automation worker per automation image

**Goal:** each automation image in use has its own worker, and each worker runs only the scripts of its runtime.

**Requirements:** R9, R11, R14, R15, R16; KTD9, KTD10. Covers AE2 (script part).

**Dependencies:** U5.

**Files:**
- `crates/narsor-engine/src/controller_protocol/service/automation_worker.rs` (wanted workers per key, `WorkerGate` and `WorkerClaim` per key, holds per key)
- `crates/narsor-engine/src/controller_protocol/credentials.rs` (`ObserverWorkerSession` per key: the key in the session and one file per key)
- `crates/narsor-engine/src/controller_protocol/service/observers/schedule.rs`, `observers/hooks.rs` (claim filter by `runtime_for(Automation, prefix)`)
- `crates/narsor-protocol/src/controller/enrollment.rs` (fields from U1 used here)
- `crates/narsor-controller-runtime/src/automation_worker.rs`, `backend.rs`, `controller.rs` (one worker per key; backend methods take the key)
- `crates/narsor-controller/src/kubernetes/automation_worker.rs` (Pod name per key; the label `narsor.dev/component=automation-worker` stays)
- `crates/narsor-controller/src/local/container/automation_worker.rs` (container name and label per key)
- `crates/narsor-server/src/controller_protocol/observer_http.rs` (worker principal carries its key; result and ended routes check it)
- `deploy/site-profiles/rancher-kyverno/manifests/kyverno-policy.yaml` and `docs/operations/cluster-contract.md` (the policy changes of KTD9 item 4, together, so `deploy_manifests.rs` stays green)
- Tests: `crates/narsor-engine/src/controller_protocol/service/observers/tests.rs`, `crates/narsor-controller-runtime/src/controller.rs` (worker tests), `crates/narsor-controller/src/kubernetes/automation_worker.rs` (tests), `tests/integration/observers_worker.rs`, `tests/integration/queue_hooks.rs`, `tests/integration/deploy_manifests.rs`

**Approach:**
1. Server: for each automation key with an image, build a `WantedAutomationWorker`; the owner's goes into `automation_worker`, the others into `set_automation_workers`.
2. One predicate decides "this run belongs to key K" and both the hold check and the claim use it (see `docs/solutions/design-patterns/offer-and-consumer-must-share-one-predicate-comment-after-loss-2026-11-22.md`).
3. A worker key that is no longer wanted (a set lost its file) is removed by the controller like a replaced worker.
4. `WorkerSite::Server` keeps one worker with no key that claims every run (KTD10).

**Patterns to follow:** today's worker lifecycle table in `crates/narsor-controller-runtime/src/automation_worker.rs`; observer tests with `publish_runtime(RuntimeKind…)`.

**Test scenarios:**
- `observers/tests.rs`, `a_worker_claims_only_the_runs_of_its_own_runtime` (table): owner worker gets runs of a local automation and of set `plain` without an automation image, never of `team/triage`; `team` worker gets `team/triage` and the entry hook of queue `team/inbox`, never a local run. Covers AE2 (script part).
- `observers/tests.rs`, `a_hold_of_one_worker_does_not_hold_the_scripts_of_another`: `team`'s worker lacks a secret; local runs are still claimed by the owner's worker.
- `observers/tests.rs`, `a_set_without_an_automation_runtime_runs_its_scripts_in_the_owners_worker`: set with only `runner.yaml`; its automation run is claimed by the owner worker. Covers AE2.
- `controller.rs` worker tests, `a_worker_per_runtime_is_created_and_one_no_longer_wanted_is_removed`: heartbeat wants owner and `team`; both exist; then `team` leaves the answer; its worker is removed and the owner's stays untouched.
- `controller.rs` worker tests, `a_new_image_replaces_the_worker_only_once_the_old_one_is_gone` (extend): a new `team` image replaces only `team`'s worker.
- `kubernetes/automation_worker.rs` tests, `the_pod_of_a_set_worker_is_named_with_its_set` (table): `team` gives Pod `narsor-automation-worker-set-team-w` with the component label; `team-` and a 32-character prefix give names that are valid DNS labels of at most 63 characters.
- `kubernetes/automation_worker.rs` tests, `a_set_worker_pod_projects_only_the_keys_of_its_runtime`: owner automation component secret `A`, `team` automation component secret `B`; the `team` Pod's projected `narsor-observer-secrets` volume lists `B` and not `A`, the owner Pod's lists `A` and not `B`.
- `observers_worker.rs`, `a_set_script_gets_the_secrets_of_its_runtime_only`: owner automation component secret `A`, `team` automation component secret `B`; a `team` script receives `B` and not `A`, a local script `A` and not `B`, and the `team` worker's secrets folder holds no file for `A`. Covers R11.
- `observers_worker.rs`, `a_worker_cannot_report_the_result_of_another_runtimes_run`: the `team` worker's credential posts a result for an owner run in progress; the server refuses it and the run stays in progress.
- `deploy_manifests.rs`, `the_documented_admission_policies_are_the_tested_ones` (existing): passes with the updated policy in both `kyverno-policy.yaml` and `docs/operations/cluster-contract.md`.

**Verification:** with a `team` automation image approved, two workers run, and every run is claimed by the worker of its runtime.

### U8. Documentation and update notes

**Goal:** every document that describes runtimes, sets, the task image or the automation worker describes set runtimes and the choice rule; the update order is written down.

**Requirements:** R17; R13 (texts); KTD2, KTD7, KTD9 (update order).

**Dependencies:** U4, U6, U7.

**Files (each changes the sentences that assume two owner-only runtimes):**
- `docs/user/catalogue.md` — "What is where" table (add set runtime files), "Task image and digests" (the image of a task's runtime, update the mermaid), "Catalog sets" (a set can bring runtimes), "The set file" (runtime files are at fixed paths, not keys), "Names" (component names in a set runtime resolve own set first, else local), "Updates and status", "Secrets and credentials", "Components".
- `docs/user/task-image.md` — intro "An instance has two runtimes", the runtime table, "How it works", "After an approval", "A new instance", "Problems at task start"; this page owns the choice rule (R6 to R10) with one table.
- `docs/user/automations.md` — tools of the automation image, worker replacement, secrets table.
- `docs/user/local-docker.md` — "The runtime definitions", "Updates", "Refresh the environment of a task", "Tokens".
- `docs/user/cli.md` — `catalog status` and `--without` (set runtime names).
- `docs/user/kubernetes.md` — which runtime's secrets go into `narsor-task-secrets` and `narsor-observer-secrets`.
- `docs/user/web.md` — the catalogue page image list.
- `docs/operations/observer-worker.md` — "Where the worker runs" (one worker per automation image), worker count and names, messages.
- `docs/operations/instance-chart.md` — worker Pod in the diagram, task Secret keys.
- `docs/operations/container-images.md`, `docs/operations/server.md`, `docs/operations/gateway.md` — the image of a task is its runtime's.
- `docs/operations/updates.md` — new section: server and controllers update together before a set with runtimes is approved; rollback refuses manifests with set keys.
- `docs/install/linux.md`, `docs/install/server.md` — one sentence and a link where they describe the runtime files.
- `docs/dev/architecture.md` — D100, D101, D104 and "Task image of a task".
- `docs/dev/components.md` — `narsor-catalog` sync, the worker line, the runtime routes.
- `docs/dev/domain-model.md` — `CatalogSet` row and the generation tree (`runtime/`), `TaskRecord.runtime`.
- `docs/README.md` — index lines about images, if their text changes.

**Approach:** follow `docs/dev/writing-docs.md`: one place per topic (`task-image.md` owns the choice rule, others link), present tense, no "now/new" outside `updates.md`. The secret separation of scripts holds in the image work modes only: in the process mode the server-run worker gets every automation secret (KTD10), and `observer-worker.md` says so.

**Test scenarios:**
- `tests/integration/docs_links.rs`, `relative_links_and_anchors_resolve` (existing): passes after headings and links change.
- `tests/integration/deploy_manifests.rs`, `the_documented_admission_policies_are_the_tested_ones` (existing): passes with the documented policy equal to the deployed one.

**Verification:** `grep` for `two runtimes`, `runtime-runner` and `narsor-automation-worker` in `docs/install`, `docs/user`, `docs/operations` and `docs/dev` finds no sentence that contradicts set runtimes.

---

## Verification Contract

| Gate | Command | Proves |
|---|---|---|
| Workspace tests | `cargo test --workspace --locked` | Every unit's tests, old-shape load tests and docs links |
| Integration subset during work | `cargo test --test integration -- catalogue_ task_image_publish refresh_environment observers_worker queue_hooks deploy_manifests docs_links` | U3, U4, U6, U7, U8 scenarios |
| Build of all binaries | `cargo build --workspace --bins` | CLI, TUI, server and controller compile together |
| Web UI | `node --test crates/narsor-web/ui-tests/*.mjs` (not run by `cargo test`) | the catalogue page shows set runtime names |

`#[ignore]`d tests (real Kubernetes, real `claude`) are not needed for this change.

---

## Definition of Done

- Every AE1 to AE8 is covered by a passing test named in U3 to U7.
- A catalogue version, task record, client `state.json` and `unsent.json` written by the base commit load and verify unchanged (U1, U4, U6 tests).
- A worker never claims a run of another runtime (U7 tests).
- Every document listed in U8 is updated, `docs/operations/updates.md` has the update-order section, and `docs_links` passes.
- `cargo test --workspace` passes.
- No dead code from abandoned approaches remains in the diff; no `RuntimeKind`-keyed image map remains where KTD2 asks for `RuntimeKey`.
