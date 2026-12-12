---
title: Kubernetes Deployment and Security Policy Redesign - Plan
type: refactor
date: 2026-12-12
topic: k8s-deployment-security-policy
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Kubernetes Deployment and Security Policy Redesign - Plan

## Goal Capsule

- **Objective:** An operator installs Narsor on an existing Kubernetes cluster with only namespace-level rights, using the cluster's own policy, storage and quota components, and the install tells them which security outcomes the cluster does or does not deliver.
- **Means:** Narsor ships only its own namespaced workloads, a cluster contract and example site profiles; `narsor-admin` applies the operator's profile and verifies outcomes with `doctor`; runtime code stops checking install-time facts and relies on the launch-definition invariant for security.
- **Product authority:** Artur (product owner). Decisions below marked `session-settled` were made in the design session of 2026-12-11/12.
- **Open blockers:** none. The questions deferred to planning are resolved in the Planning Contract (KTD7–KTD9) or recorded as assumptions.
- **Execution profile:** one pull request containing U1–U15. Rust workspace; `cargo test --workspace` plus the Helm chart tests CI runs with `--ignored`.
- **Stop conditions:** stop and report if a stored task's launch spec would stop loading or verifying after U6/U7 (KTD3), or if a runner route not covered by U10's table turns out to write launch-definition state.
- **Who finishes:** the implementing agent ships the PR; Artur merges. Verifying the Rancher example profile and `doctor` against the reference Rancher cluster is an operator step after merge.

---

## Product Contract

### Summary

Narsor stops shipping cluster-wide Kubernetes objects and stops verifying cluster facts at runtime. The repository provides Narsor's namespaced workloads, a written cluster contract, example site profiles and an install-time `narsor-admin doctor` that checks outcomes. Security rests on one invariant: nothing a runner sends changes a launch definition; the gate-watch path that breaks it today is fixed. Dead and speculative code found in the review is removed in the same work.

### Problem Frame

The current charts (`narsor-platform`, `narsor-instance`) install a StorageClass, ClusterRole/ClusterRoleBinding, three ValidatingAdmissionPolicies, Pod Security labels, ResourceQuota and LimitRange. On a real shared cluster (a Rancher project on the reference Rancher cluster) a project owner can do none of this: no cluster-scoped writes, PSA labels refused by Rancher, ResourceQuota and LimitRange read-only, Kyverno demanding ABS namespace annotations. The same cluster already delivers the functions through other components (Ceph StorageClasses with `reclaimPolicy: Delete`, Kyverno, Rancher quotas).

The controller also checks things that installation decides: it reads the StorageClass at start, at provision and at every archive, so a missing cluster-scoped read right stops the controller. It re-checks its own generated Pod against a mirror of the admission policy, and it enforces registry and secret allowlists that an administrator cannot fill in sensibly, because images and secrets are chosen per workflow and repository.

A security review found the launch-definition invariant holds for the launch spec, but the runner currently supplies the observer queue of a watched gate, so a task can make the server run any catalogue queue's scripts with that queue's secrets.

### Key Decisions

- **No ready-made cluster-wide Kubernetes definitions in the repository.** Real clusters provide the same functions with different components; the repository cannot predict them. (session-settled: user-directed — chosen over shipping Helm charts with cluster-scoped objects: clusters differ and project owners lack cluster rights.) Governs R1, R2, R3.
- **Install-time facts are decided at install and trusted at runtime.** A chosen value such as the task StorageClass goes into configuration; runtime code does not analyse whether it meets requirements. (session-settled: user-directed — chosen over runtime preflight checks: they need cluster-scoped rights and repeat a one-time decision.) Governs R5, R6, R11, R12.
- **`doctor` verifies outcomes, not mechanisms.** It does not care whether denial comes from VAP, Kyverno or another engine, only that the forbidden object is denied. (session-settled: user-approved — chosen over checking for specific policy objects: the mechanism varies per cluster.) Governs R7, R8.
- **Configuration validation runs only in `doctor`.** Bad values that bypass `doctor` fail safely at the Kubernetes API or kubelet. (session-settled: user-directed — chosen over validating in both `doctor` and the controller: the config is an install decision and the failure modes are safe.) Governs R6, R12.
- **The security foundation is the launch-definition invariant.** The launch spec comes only from the owner's catalogue and owner requests, sealed with a digest; a runner can read it but never change it. (session-settled: user-directed — chosen over controller-side registry and secret allowlists: an administrator cannot know which images and secrets workflows need, so a list either blocks users or restricts nothing.) Governs R14, R17, R18.
- **Registry policy belongs to the cluster.** "Only images from registry X" is an organisation rule enforced by cluster admission, not by Narsor. Governs R14.
- **The runner reports only what the server cannot know.** For a watched gate that is the step and the rendered params; queue, choices and variables come from the pinned definition. (session-settled: user-directed — chosen over checking the runner-reported queue against the definition: the server already has the definition, so the runner has nothing to supply.) Governs R18, R19.
- **All binaries upgrade together.** No compatibility path for the old runner snapshot shape. (session-settled: user-directed — chosen over a transition period accepting both shapes: Narsor binaries ship as one release.) Governs R20.
- **Snapshot disk exhaustion (review finding F1) is accepted.** Its impact stays within the attacking task's own instance. (session-settled: user-directed — chosen over adding per-snapshot and per-task byte caps: not worth the code.)
- **Code simplification is part of this work, not a follow-up.** (session-settled: user-directed — chosen over deferring the review's cheap simplifications: the goal is simpler code.) Governs R21–R25.

### Requirements

**Repository deliverables**

- R1. The repository ships Kubernetes definitions only for Narsor's own namespaced objects (server, controller, gateway, their service accounts, Roles, RoleBindings, ConfigMaps, Services, state PVCs); it ships no StorageClass, ClusterRole, ClusterRoleBinding, admission policy, Namespace labels for Pod Security, ResourceQuota or LimitRange.
- R2. A cluster contract document lists every requirement Narsor places on a namespace (task storage deletes data with its claim, task Pods cannot gain host access, egress control, resource limits, protection of the controller's own Pod and PVC), each marked as needed to function or hardening, each with the outcome `doctor` checks.
- R3. The repository ships example site profiles that operators copy, not install as-is: at least one for a vanilla cluster using ValidatingAdmissionPolicy and one for a Rancher cluster with Kyverno and Rancher quotas, the latter matching the reference Rancher cluster.
- R4. A site profile is operator-owned and holds the values (StorageClass, resources, URLs) and the per-namespace manifests (Namespace with annotations, policies, NetworkPolicy, quota) that `narsor-admin` applies to each instance.

**Installation and doctor**

- R5. `narsor-admin` applies the operator's site profile when it adds an instance and no longer creates admission parameters, Pod Security labels, the `narsor.dev/admission` label or the `network_policies_enforced` setting.
- R6. `narsor-admin doctor` validates the controller backend configuration with the current configuration rules before anything reaches the cluster.
- R7. `doctor` checks outcomes with the installer's own rights: the task StorageClass has `reclaimPolicy: Delete`; the namespace quota fits the largest allowed task; server-side dry-runs, made as the controller's service account, of a privileged Pod, a hostPath Pod and a delete of the controller's state PVC are denied.
- R8. When an outcome marked hardening is not delivered, `doctor` reports it and the install proceeds only with the operator's explicit, recorded consent naming that outcome; an outcome needed to function blocks the install.
- R9. `doctor` runs before `instance add` and also on its own against an existing instance.
- R10. `narsor-admin instance add` supports installing into an existing namespace it did not create, for clusters where the platform (for example a Rancher project) owns namespaces.

**Controller runtime**

- R11. The controller does not read StorageClass objects; the StorageClass reclaim check is removed from controller start, task provisioning and task archive, together with the cluster-scoped read right it needed.
- R12. The controller parses its backend configuration without running the configuration rules; the rules live where `doctor` uses them.
- R13. The controller no longer re-checks its generated Pod against an admission-policy mirror at runtime; a test asserts the generated Pod meets the cluster contract's task-Pod outcomes, and tests that only exercise the mirror against hostile Pods are removed.
- R14. Launch validation keeps only structural checks: a well-formed spec, valid DNS names, secret reference names safe as file names, resources within backend bounds and an http(s) control-plane URL; the `allowed_registries` and `allowed_secrets` settings and their checks are removed.
- R15. The controller keeps refusing to observe or delete a Pod or PVC that carries a task name but was not created for that task.
- R16. Image digest pinning stays, as a reproducibility property of the task environment.

**Launch-definition invariant**

- R17. No runner-facing request changes a task's launch spec, environment, catalogue or another task's objects; a test guards this invariant for every runner route.
- R18. For a watched gate, the runner reports only the gate step and the rendered params; the server takes the queue, choices and variables from the gate's `watch` block and step declarations in the pinned workflow definition of the task's launch spec.
- R19. The server runs queue scripts only when the reported step is a decision gate with a `watch` block in the pinned definition; otherwise it starts no episode.
- R20. Episode start and end detection and the order of `in`, `check` and `out` scripts are unchanged; the runner snapshot drops the queue, choices and variables fields with no compatibility for the old shape.

**Code simplification**

- R21. Per-step images are removed: a workflow that declares a step image is a validation error at load, and the launch spec no longer carries step images.
- R22. Tag-to-digest resolution (`DigestPolicy::Resolve` and the image resolver abstraction) is removed; an image is always a pinned reference.
- R23. On Kubernetes the harness HOME mode is always private; the `harness_home` setting is removed from the Kubernetes backend configuration.
- R24. The Claude profile follows a fixed convention: one Secret mounted as Claude's configuration directory, its keys are file names; the key-to-path mapping setting is removed, and `narsor-cli harness-profile edit` takes the Secret and namespace directly instead of reading the controller's ConfigMap.
- R25. DNS-name validation exists once in a shared crate and is used by the controller, the gateway and the CLI.

### Acceptance Examples

- AE1. **Covers R18, R19.** **Given** a task whose pinned workflow has gate `review` with `watch: {queue: mr-label}`, **when** the runner reports a pending input at step `review` with params `{mr: "42"}`, **then** the server starts an episode on queue `mr-label` with params `{mr: "42"}` and the step's declared choices and variables.
- AE2. **Covers R19.** **Given** the same task, **when** the runner reports a pending input at step `implement`, which has no `watch` block, **then** the server starts no episode and runs no queue script.
- AE3. **Covers R7, R8.** **Given** a namespace where a privileged Pod dry-run as the controller's service account is accepted, **when** the operator runs `doctor`, **then** it reports the missing task-isolation outcome and `instance add` proceeds only after the operator gives consent naming that outcome.
- AE4. **Covers R7, R8.** **Given** a task StorageClass with `reclaimPolicy: Retain`, **when** the operator runs `doctor`, **then** the install is blocked, because archive could not destroy task data.
- AE5. **Covers R10.** **Given** a Rancher project namespace created by the platform with platform-required namespace annotations, **when** the operator adds an instance into it, **then** `narsor-admin` installs Narsor's objects there without creating or relabelling the Namespace.
- AE6. **Covers R12.** **Given** a configuration edited by hand to `run_as_user: 0` after `doctor` passed, **when** the controller starts a task, **then** the kubelet refuses the container because the Pod requires non-root, and no task runs as root.

### Scope Boundaries

- Separating the instance and task workloads into two namespaces is not required; it is documented in the cluster contract as optional damage limitation.
- Narsor does not install or ship an admission engine; protection against a compromised controller comes from the cluster and is checked by `doctor` (R7).
- Snapshot size and history byte caps (review finding F1) are not added.
- Deferred to separate decisions: a cut-off release for legacy workflow state shape, launch spec v4 and storage/config migration shims; removing or replacing the gateway; in-process `config show`; removing the temporary TUI panels; dropping older-client compatibility fields in the protocol.
- Kubernetes isolation of the local Docker backend is not part of this work.

### Dependencies / Assumptions

- The pinned workflow definition is stored in the task's launch spec on the server (decision D48) and is unchanged by environment refresh (D83).
- Narsor binaries (server, controller, runner, CLI, admin, gateway) are released and upgraded together.
- Cluster facts observed on the reference Rancher cluster: project owners have namespace-level rights only; Kyverno requires site-specific annotations on Namespaces; Rancher refuses Pod Security labels without `updatepsa`; all the cluster's Ceph StorageClasses use `reclaimPolicy: Delete`; project quota is 8 CPU / 8000Mi, namespace default 2 CPU / 2048Mi; no container default limits are set.

### Outstanding Questions

**Resolved in planning:** impersonation for dry-runs (KTD7), consent recording (KTD8), default task egress (KTD9). The Kyverno DELETE rule is checked on the cluster by `doctor` itself (U12 note).

**Deferred to implementation (verify on the cluster)**

- Whether the Rancher project-owner identity on the reference Rancher cluster can `get` StorageClasses, `impersonate` the controller service account and create namespaced Kyverno `Policy` objects. Without them `doctor` reports the affected outcomes as unverified, so the gap is visible, not silent.

**Operator action, not code**

- On the reference Rancher cluster, quota and container default limits must be raised or task resources lowered, because a task may request 4096Mi against a 2048Mi namespace default. `doctor` reports this (R7) until the cluster's administrators change it.

### Sources / Research

- Security review of runner routes, credentials, enrollment, OIDC and gateway (2026-12-11): invariant holds for the launch spec; F2 at `crates/narsor-engine/src/orchestration/runner_state.rs` (gate watch sanitised only, ~114; `follow_watched_gate`, ~1036) and `crates/narsor-engine/src/controller_protocol/service/runner_channel/runner_poll.rs` (~121).
- Gate watch built by the runner from the definition: `crates/narsor-exec/src/engine/runner/step/gate_context.rs` (~110), `crates/narsor-protocol/src/controller/runner/gate_watch.rs`.
- StorageClass checks: `crates/narsor-controller/src/kubernetes/mod.rs` (`preflight` ~191, provision ~349, `remove_pvc` ~520), called from `crates/narsor-controller/src/controller.rs` (~284).
- Pod shape mirror and launch validation: `crates/narsor-controller/src/kubernetes/manifest.rs` (`plan` ~419, `check_pod_shape` ~974, `problems` ~233).
- Admin provisioning flow: `docs/operations/administration.md` (`instance add`), `crates/narsor-admin/src/cluster/cli.rs`, `crates/narsor-admin/src/commands/add.rs`.
- Dead features: per-step images refused at `crates/narsor-controller/src/local/container/mod.rs` (~246) and `kubernetes/manifest.rs` (~438); `DigestPolicy::Resolve` wired only with a refusing resolver in `crates/narsor-engine/src/launch.rs` and `crates/narsor-engine/src/environment/image.rs`.
- Duplicated DNS validation: `crates/narsor-gateway/src/kube.rs`, `crates/narsor-controller/src/kubernetes/names.rs`, `src/cli/harness_profile/kubectl.rs`.
- Decisions D48, D78, D81, D83 in `docs/dev/architecture.md`.

**Product Contract preservation:** Product Contract unchanged. Outstanding Questions were resolved in place by planning decisions.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **The Kubernetes backend configuration and its rules move to `narsor-shared`.** `narsor-admin` depends only on `narsor-protocol` and `narsor-shared`, and `narsor-shared` already holds `claude_profile` and `kube_access`. The controller keeps a parse-only call; `doctor` calls the rules. Governs R6, R12.
- KTD2. **Backend configuration keeps `deny_unknown_fields`.** A `backend.yaml` that still names a removed setting (`allowed_registries`, `allowed_secrets`, `harness_home`, `claude_profile_files`) stops the controller at start with the field name, and `doctor` names the removed key and says to delete it. A lenient parse would silently keep an operator believing a registry allowlist still restricts something. The Helm-seeded ConfigMap belongs to the operator after install, so the upgrade note in `docs/operations/updates.md` tells them to remove the keys. Governs R12, R14, R23, R24.
- KTD3. **Stored launch specs keep verifying.** Every stored spec carries `step_images: {}` and, per image, `tag_resolved: false`, and both the environment identity (`ResolvedEnvironment::compute_identity`) and the launch-spec digest (`TaskLaunchSpec::compute_digest`, `crates/narsor-model/src/domain/task.rs`, which embeds `environment` directly) hash those bytes. After the fields leave the Rust types, the serialized form of `ResolvedEnvironment` and `ResolvedImage` still writes the two constants, so identity and digest inputs stay byte-identical. Changing them would make `digest_is_valid` and `check_pinned_digest` refuse every existing task, and storage migration shims are out of scope. Follows `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`. Governs R21, R22.
- KTD4. **The control plane derives the watched gate, not the runner channel.** `ControlPlane::follow_watched_gate` (`crates/narsor-engine/src/orchestration/runner_state.rs`) reads the pinned definition from the task's launch spec only when a snapshot begins an episode, finds the reported step, and builds queue, choices and variables from its `watch` block and declarations. The orchestration tests call `record_runner_snapshot` directly, so the derivation must live there to be covered. The choices/variables projection now in `crates/narsor-exec/src/engine/runner/step/gate_context.rs` moves to `narsor-model` so runner and server share one projection. Governs R18, R19, R20.
- KTD5. **`GateWatch` splits into a runner-reported type and the server's watched gate.** Today one `narsor_protocol::controller::GateWatch` serves the wire snapshot, the persisted `RunnerSnapshot` and `HumanInputRequest`, and the engine's `WatchedGate.watch`. A new runner-reported type holds only `step` and `params` and is used by the wire snapshot, `RunnerSnapshot` and `HumanInputRequest`. The full gate watch with queue, choices and variables exists only inside the server-built `WatchedGate`. The runner-reported type does not refuse unknown fields: on Kubernetes each task's runner comes from the runtime bundle pinned in its launch spec (D83) and changes only on environment refresh, so tasks started before the upgrade keep sending the old fields. The server never reads them, so no code path accepts the old shape's meaning. Governs R18, R20.
  - Conflict call-out on the Key Decision "All binaries upgrade together": released binaries upgrade together, but a running Kubernetes task keeps its pinned runner until its owner refreshes its environment. The plan does not add a compatibility path; it only avoids refusing the whole snapshot of such a task. `docs/operations/updates.md` says so.
- KTD6. **A site profile is the operator's `admin.yaml` plus a manifests directory.** `admin.yaml` already holds instance values and namespace labels. It gains the task StorageClass value, a namespace mode (`create` or `existing`) and a `manifests` directory path. The Namespace's labels and annotations are profile content in `admin.yaml`; `narsor-admin` writes them only in `create` mode. `narsor-admin` applies every manifest in the directory with `kubectl apply -n <namespace>`. The example profiles under `deploy/site-profiles/` are an `admin.yaml` and a `manifests/` folder each. The vanilla example's cluster-scoped ValidatingAdmissionPolicies are not shipped as files (R1): `docs/operations/cluster-contract.md` shows them as example text for a cluster administrator to adapt. A second operator file format would duplicate what `admin.yaml` already carries. Governs R3, R4, R5.
- KTD7. **`doctor` dry-runs impersonate the controller service account and compare against a control.** It runs `kubectl create|delete --dry-run=server --as=system:serviceaccount:<ns>:narsor-controller`. The built-in `admin` and `edit` roles grant `impersonate` on `serviceaccounts` in their namespace. Each forbidden Pod is the controller's own generated task Pod (same labels, resources and service account) changed only in the forbidden field. The unchanged Pod is dry-run first as the control. A forbidden variant counts as denied only when the control was accepted and the variant is refused by admission, not by NotFound, quota or schema validation. The PVC delete runs only against the existing state PVC. When the control is refused, the target is missing, or impersonation is refused, the outcome is unverified with the reason named; unverified is handled as not delivered (R8). A short-lived token path is not built (see Scope Boundaries).
- KTD12. **`doctor` checks outcomes in two phases around a scaled-down install.** The admission and NetworkPolicy outcomes need the controller service account, its Role, the state PVC and the profile manifests to exist, and those come from the install itself. Pre-install, `doctor` runs the configuration rules and `task-storage-deletes`. `instance add` then creates or verifies the namespace, applies the manifests and installs the Helm release with server and controller at 0 replicas. Post-install, `doctor` runs the remaining outcomes. Only when every outcome is delivered or accepted does `add` scale the workloads up and write the registry entry. A blocked verdict leaves the release at 0 replicas and exits non-zero naming the outcomes; rerunning `add` with `--accept` continues. Standalone `doctor <user>` runs both phases against the live instance. Governs R7, R8, R9.
- KTD13. **`doctor` reads configuration from what the cluster will run.** For `instance add` it renders the instance chart with the computed values (`helm template`) and reads `backend.yaml` and the catalogue's maximum task resources from the rendered ConfigMaps. For `doctor <user>` it reads the live controller and catalogue ConfigMaps. Governs R6, R7.
- KTD8. **Operator consent lives in the instance registry entry.** The `narsor-instances` ConfigMap entry for an instance gains a list of accepted outcome IDs with the time of acceptance. `instance add --accept <outcome-id>` records it, a later `doctor` run shows it as accepted, and `instance list` prints it. An entry without the list loads as accepting nothing. Governs R8, R9.
- KTD9. **Example profiles keep blocking private egress ranges by default.** Each example task-egress NetworkPolicy keeps the except-list of today's `narsor-task-egress` template and carries a commented allow block for the operator's Git hosts. A default that opens private ranges would hand tasks the internal network on every copied profile. The Rancher example fills the block with a placeholder CIDR the operator must replace. Governs R3.
- KTD10. **The `narsor-platform` chart is deleted; the instance chart keeps only namespaced Narsor objects.** `namespace.yaml`, `admission-params.yaml`, `quota.yaml` and `limitrange.yaml` leave `deploy/helm/narsor-instance`. In `networkpolicies.yaml` only `narsor-task-egress` moves to the example profiles (KTD9); `narsor-server-public` and `narsor-server-internal` are Narsor's own namespaced objects and stay, because without them any Pod can reach the server listeners. `deploy/kubernetes/admission-policy.yaml`, `namespaces.yaml` and the ClusterRole in `controller-rbac.yaml` go. The kind test environment applies the vanilla example profile plus parameter-free test policies kept as fixtures under `tests/kind/`, so the ignored chart and adapter tests still exercise a cluster that enforces the contract. Governs R1.
- KTD11. **Instance namespace is decoupled from the release name.** `InstanceName` (`crates/narsor-admin/src/names.rs`) keeps the release `narsor-u-<user>` and takes the namespace from `--namespace` or the default of the same name. In `existing` mode `narsor-admin` refuses an absent namespace and never writes the Namespace object. The registry entry records the namespace and its mode, and `remove`, `upgrade`, `status`, `claim-code` and `doctor <user>` take the namespace from it. In `existing` mode `remove` deletes the release and Narsor's PVCs, never the Namespace. Governs R10.

### High-Level Technical Design

Watched gate after the change. The runner supplies only what the server cannot know.

```mermaid
sequenceDiagram
  participant R as Runner
  participant P as runner_poll (record snapshot)
  participant C as ControlPlane.follow_watched_gate
  participant S as Pinned launch spec
  participant O as Observer scripts
  R->>P: snapshot { pending input: step, rendered params }
  P->>C: record_runner_snapshot
  C->>C: begins episode? (rules unchanged)
  alt episode begins
    C->>S: definition().states[step]
    alt decision gate by human with watch block
      S-->>C: queue, declared choices, variables
      C->>O: in / check / out of that queue (order unchanged)
    else no such gate
      C-->>P: no episode, no script
    end
  end
```

Install with a site profile (KTD12). Workloads start only after the post-install verdict.

```mermaid
flowchart TB
  P[admin.yaml + manifests dir] --> R[helm template: rendered backend.yaml and catalogue]
  R --> D1[doctor pre-install: config rules, task-storage-deletes]
  D1 -->|fails| B[block, nothing written]
  D1 -->|passes| N[namespace: create with profile metadata, or verify existing]
  N --> M[kubectl apply -n ns manifests dir]
  M --> H[helm upgrade --install, server and controller at 0 replicas]
  H --> D2[doctor post-install: quota, dry-runs as controller SA, egress]
  D2 --> J{verdict}
  J -->|function outcome missing| S[stay at 0 replicas, exit non-zero]
  J -->|hardening outcome missing, not accepted| S
  J -->|all delivered or accepted| U[scale up, registry entry with namespace, mode, accepted outcomes]
```

Outcome classification per `doctor` check:

| Outcome | Class | Delivered when | Not delivered |
|---|---|---|---|
| `task-storage-deletes` | function | task StorageClass has `reclaimPolicy: Delete` | blocks (AE4) |
| `quota-fits-task` | function | no quota, or quota and LimitRange admit the largest allowed task | blocks |
| `no-privileged-pods` | hardening | dry-run privileged Pod as controller SA denied while RBAC allows create | consent needed (AE3) |
| `no-host-path` | hardening | dry-run hostPath Pod denied likewise | consent needed |
| `controller-protected` | hardening | dry-run delete of the controller state PVC denied while RBAC allows delete | consent needed |
| `task-egress-limited` | hardening | a NetworkPolicy whose `policyTypes` include `Egress` selects task Pods by their labels | consent needed |

Dry-run rows follow KTD7's control rule. `controller-protected` covers R2's controller Pod and PVC item: the cluster contract asks for one delete guard over both, and `doctor` proves it through the PVC because the controller Pod does not exist while replicas are 0. `task-egress-limited` follows R2's egress item, which R7's list omits; it is presence only, because CNI enforcement cannot be observed from the namespace, and the cluster contract says so.

### Assumptions

- The installer can read StorageClass objects and impersonate the controller service account. Not yet confirmed for the Rancher project-owner role on the reference Rancher cluster (see Open Questions); without them the outcomes are unverified and the install blocks or needs consent, so the failure is visible.
- Pipeline run: the scoping synthesis was not confirmed in chat; the inferred choices are KTD6–KTD11.

### Sequencing

U1 and U2 come first because later controller and admin units use the shared DNS check and configuration. U3, U4 and U5 follow U2. U6 has no dependency and U7 follows it. U8 precedes U9 (server derives before runner stops sending). U10 runs after U8/U9. U11 precedes U12 (profiles and kind fixtures replace what charts drop). U13 then U14 (doctor uses the profile and namespace mode). U15 last.

---

## Implementation Units

| U-ID | Title | Key files | Depends on |
|---|---|---|---|
| U1 | Shared DNS-name check | `crates/narsor-shared/src/`, controller `names.rs`, gateway `kube.rs`, CLI `kubectl.rs`, admin `names.rs` | none |
| U2 | Backend config in `narsor-shared`, controller parses only | `crates/narsor-controller/src/kubernetes/manifest.rs`, `controller.rs` | U1 |
| U3 | Structural launch validation, no Pod-shape mirror | `kubernetes/manifest.rs`, `kubernetes/mod.rs` | U2 |
| U4 | Controller stops reading StorageClasses | `kubernetes/mod.rs`, `objects.rs`, `controller.rs` | U2 |
| U5 | Private HOME only, fixed Claude profile | `kubernetes/manifest.rs`, `narsor-shared/src/claude_profile.rs`, `src/cli/harness_profile/` | U2 |
| U6 | Per-step images refused at load | `narsor-model` workflow schema and validation, `narsor-engine/src/launch.rs` | none |
| U7 | Tag-to-digest resolution removed | `narsor-model/src/domain/environment.rs`, `narsor-engine/src/environment/` | U6 |
| U8 | Server derives the watched gate | `orchestration/runner_state.rs`, `runner_poll.rs`, `narsor-model` | none |
| U9 | Runner snapshot drops queue, choices, variables | `gate_context.rs`, protocol `gate_watch.rs`, `runner_snapshot.rs` | U8 |
| U10 | Runner-route invariant guard | `crates/narsor-server/src/controller_protocol/http.rs`, `runner_http.rs` | U8, U9 |
| U11 | Charts and manifests ship only namespaced objects | `deploy/helm/`, `deploy/kubernetes/`, `tests/integration/helm_charts.rs` | U4 |
| U12 | Cluster contract, example site profiles, kind fixtures | `docs/operations/cluster-contract.md`, `deploy/site-profiles/`, `deploy/kind/`, `tests/kind/` | U11 |
| U13 | `narsor-admin` applies the site profile | `crates/narsor-admin/src/commands/`, `cluster.rs`, `names.rs`, `config.rs` | U11, U12 |
| U14 | `narsor-admin doctor` | `crates/narsor-admin/src/commands/doctor.rs`, `cluster.rs`, `cluster/cli.rs`, `cluster/fake.rs` | U2, U13 |
| U15 | Documentation and decisions | `docs/dev/architecture.md`, `docs/operations/*.md` | all |

### U1. Shared DNS-name check

- **Goal:** one DNS label and subdomain check used by controller, gateway, CLI and admin.
- **Requirements:** R25.
- **Dependencies:** none.
- **Files:** new module in `crates/narsor-shared/src/` (exported from `lib.rs`); `crates/narsor-controller/src/kubernetes/names.rs`; `crates/narsor-gateway/src/kube.rs`; `src/cli/harness_profile/kubectl.rs`; `crates/narsor-admin/src/names.rs`; tests in the new module.
- **Approach:** take the controller's `names.rs` version as the reference, delete the three copies and the admin near-copy, and call the shared one. Keep each caller's error text.
- **Patterns to follow:** existing `narsor-shared` modules such as `kube_access.rs`.
- **Test scenarios:**
  - Table: valid label, 63 and 64 characters, uppercase, leading or trailing hyphen, empty, dotted subdomain accepted only by the subdomain check.
- **Verification:** no DNS validation function remains outside `narsor-shared`; existing caller tests pass.

### U2. Backend config in `narsor-shared`, controller parses only

- **Goal:** the controller parses `backend.yaml` without running configuration rules; the rules are callable from `narsor-admin`.
- **Requirements:** R12, R6 (enables). KTD1, KTD2.
- **Dependencies:** U1.
- **Files:** move `KubernetesBackendConfig` and `problems()` from `crates/narsor-controller/src/kubernetes/manifest.rs` to a new `crates/narsor-shared/src/` module; `crates/narsor-controller/src/controller.rs` (`read_backend_config`); `crates/narsor-controller/src/kubernetes/mod.rs` (`checked()`); tests next to the moved rules.
- **Approach:**
  1. Move the struct with `deny_unknown_fields` and its rules; the controller re-exports or imports it.
  2. `read_backend_config` and `checked()` stop calling `problems()`; `checked()` keeps only what parsing needs.
  3. Add a function that returns rule problems for `doctor`, including a named "removed setting" problem when a parse fails on one of the KTD2 keys.
- **Test scenarios:**
  - Covers AE6. A config with `run_as_user: 0` parses in the controller and the generated Pod still sets `runAsNonRoot: true`.
  - The rules report `run_as_user: 0` as a problem.
  - A config naming `allowed_registries` fails to parse and the rules function reports it as a removed setting by name.
- **Verification:** the controller crate has no call to `problems()`.

### U3. Structural launch validation, no Pod-shape mirror

- **Goal:** launch validation keeps only structural checks and the runtime Pod-shape mirror is gone.
- **Requirements:** R13, R14, R15, R16.
- **Dependencies:** U2.
- **Files:** `crates/narsor-controller/src/kubernetes/manifest.rs` (`plan`, `check_image`, `check_pod_shape`, `ShapePolicy`, `shape_policy`, `is_pinned_image`); `crates/narsor-controller/src/kubernetes/mod.rs` (calls at ~327, ~435); `tests/integration/kubernetes_adapter.rs`; the moved config in `narsor-shared` loses `allowed_registries` and `allowed_secrets`.
- **Approach:**
  1. Remove the registry prefix check from `check_image`; keep digest pinning (R16).
  2. Remove the `allowed_secrets` check; keep secret-name and key-form checks.
  3. Remove `check_pod_shape` and its helpers; keep `RUNNER_ARGS_CONFIG_*`.
  4. Leave `check_owner` and its callers untouched (R15).
- **Test scenarios:**
  - One test asserts the generated Pod meets the cluster contract's task-Pod outcomes: not privileged, no hostPath, runs as non-root, no privilege escalation, no host namespaces.
  - The launch table keeps refusing an unpinned image, a non-DNS tool name, an unsafe secret name, out-of-bounds resources and a non-http(s) URL; the "foreign registry" and "unapproved secret" rows are deleted.
  - The hostile-Pod mutation table (`kubernetes_adapter.rs` ~548) is deleted.
  - The existing foreign-Pod owner test (~1460) still passes.
- **Verification:** no `allowed_registries`, `allowed_secrets` or `check_pod_shape` in the workspace.

### U4. Controller stops reading StorageClasses

- **Goal:** the controller starts, provisions and archives without reading StorageClass objects.
- **Requirements:** R11.
- **Dependencies:** U2.
- **Files:** `crates/narsor-controller/src/kubernetes/mod.rs` (`preflight`, `check_storage_class`, `create`, `remove_pvc`); `crates/narsor-controller/src/kubernetes/objects.rs` (`StorageClass`); `crates/narsor-controller/src/controller.rs` (~284); `tests/integration/kubernetes_adapter.rs`; `tests/integration/kubernetes_support/mod.rs`.
- **Approach:** delete `preflight` and `check_storage_class`, the reclaim checks in `create` and `remove_pvc`, and the `remove_pvc` refusal of a PVC with no storage class. Remove the fake's storage classes and `set_reclaim_policy`.
- **Test scenarios:**
  - Archive deletes the task PVC with no StorageClass request in the fake cluster's recorded requests.
  - Delete `a_retaining_storage_class_is_refused`.
- **Verification:** no request to `storageclasses` in controller code.

### U5. Private HOME only, fixed Claude profile

- **Goal:** Kubernetes tasks always use a private HOME, and the Claude profile Secret mounts as Claude's configuration directory by convention.
- **Requirements:** R23, R24. KTD2.
- **Dependencies:** U2.
- **Files:** `crates/narsor-controller/src/kubernetes/manifest.rs` (`harness_home` use ~735, profile mounts ~182/226/283/314); `crates/narsor-shared/src/claude_profile.rs` (`ProfileSecretSettings`, `profile_mappings`); `src/cli/harness_profile/mod.rs`, `src/cli/harness_profile/kubectl.rs`; `tests/integration/harness_profile_edit.rs`; `tests/integration/kubernetes_adapter.rs`.
- **Approach:**
  1. Drop `harness_home` and its rules from the Kubernetes config; the Pod always gets the private HOME. `HarnessHome` stays for the local backend.
  2. Drop the key-to-path mapping; mount the Secret as a directory at Claude's configuration path, keys as file names.
  3. `harness-profile edit` takes `--secret` and `--namespace` and drops `--config-map` and `--backend-config`.
- **Test scenarios:**
  - The generated Pod mounts the profile Secret as one directory volume at Claude's configuration path, with no `items` mapping.
  - The generated Pod always sets the private HOME.
  - `harness-profile edit --secret s --namespace n` edits that Secret through the fake kubectl without reading any ConfigMap.
- **Verification:** no `harness_home` or `claude_profile_files` in Kubernetes code; integration test `harness_profile_edit` passes.

### U6. Per-step images refused at load

- **Goal:** a workflow declaring a step image fails validation at load, and launch specs no longer carry step images.
- **Requirements:** R21. KTD3.
- **Dependencies:** none.
- **Files:** `crates/narsor-model/src/workflow/schema.rs`, `crates/narsor-model/src/workflow/loader.rs`, `crates/narsor-model/src/domain/workflow_definition.rs` (`State.image`, `validate_state_image`); `crates/narsor-model/src/domain/environment.rs` (`ResolvedEnvironment.step_images`, `compute_identity`); `crates/narsor-engine/src/launch.rs` (~907–922); `crates/narsor-protocol/src/controller/task/events.rs` (`EnvironmentDiff.step_images`); `src/cli/task_text.rs` (~1530); `crates/narsor-controller/src/local/container/mod.rs` (~246); `crates/narsor-controller/src/kubernetes/manifest.rs` (~438); tests `tests/integration/schema_loading.rs`, `tests/integration/validation.rs`, `tests/integration/environment.rs`.
- **Approach:**
  1. The schema still parses `image` on a state so the validator can name it; the validator returns an "unsupported step image" error.
  2. Remove `step_images` and `image_for_state`; the serialized `ResolvedEnvironment` still writes `step_images: {}` (KTD3).
  3. Remove the two backend refusals and the diff field.
- **Test scenarios:**
  - Loading a workflow with `image:` on a state fails with an error naming the step.
  - A launch spec fixture stored before the change passes `digest_is_valid()` and `check_pinned_digest` with its old digest after the change.
- **Verification:** no `step_images` field in Rust types; only the serializer writes the constant.

### U7. Tag-to-digest resolution removed

- **Goal:** an image is always a pinned reference; the resolver abstraction is gone.
- **Requirements:** R22, R16. KTD3.
- **Dependencies:** U6 (both edit `ResolvedEnvironment` and its identity).
- **Files:** `crates/narsor-model/src/domain/environment.rs` (`DigestPolicy`, `ImageSpec::resolve`, mapping form, `ResolvedImage.tag_resolved`); delete `crates/narsor-engine/src/environment/image.rs`; `crates/narsor-engine/src/environment/mod.rs`; `crates/narsor-engine/src/launch.rs` (`images`, `with_image_resolver`, `resolve_image`); `crates/narsor-engine/src/environment/resolver.rs` (`LaunchError::UnresolvedImage`); tests `tests/integration/environment.rs`, `tests/integration/registry.rs`, `tests/integration/schema_loading.rs`.
- **Approach:** `ImageSpec` becomes a pinned reference only; the mapping form with `digest_policy` is a parse error. The serialized `ResolvedImage` still writes `tag_resolved: false` (KTD3).
- **Test scenarios:**
  - An image given as a tag without digest is refused at workflow load as an invalid image.
  - The pre-change stored launch spec fixture from U6 still passes `digest_is_valid()` and `check_pinned_digest`.
- **Verification:** no `DigestPolicy`, `ImageResolver` or `tag_resolved` field in Rust types.

### U8. Server derives the watched gate

- **Goal:** queue, choices and variables of a watched gate come from the pinned definition; a step without a `watch` block starts no episode.
- **Requirements:** R18, R19, R20. KTD4.
- **Dependencies:** none.
- **Files:** `crates/narsor-engine/src/orchestration/runner_state.rs` (`follow_watched_gate`, sanitising ~114); `crates/narsor-engine/src/orchestration/model.rs` (`WatchedGate`); `crates/narsor-engine/src/controller_protocol/service/runner_channel/runner_poll.rs` (~105–146); the projection moved from `crates/narsor-exec/src/engine/runner/step/gate_context.rs` into `narsor-model`; tests in `tests/integration/orchestration.rs` (~6185–6510), `tests/integration/gate_support.rs`, `crates/narsor-engine/src/controller_protocol/service/observers/tests.rs`.
- **Approach:**
  1. Move the choices/variables projection into `narsor-model`; the runner keeps calling it until U9.
  2. In `follow_watched_gate`, when an episode begins, read `launch_spec.definition()`, find the state, and require a human decision with `watch`. Otherwise record no episode.
  3. Build `WatchedGate.watch` from the definition plus the runner's step and rendered params; ignore any runner queue. An episode persisted before the upgrade also takes its queue from the definition when its `check` and `out` scripts run, so a runner-chosen queue does not outlive the upgrade.
  4. `runner_poll` keys `entry_scripts` by the derived queue.
  5. Episode start and end rules and script order stay as they are (see `docs/solutions/logic-errors/gate-queue-entries-outlive-runner-problems-and-bad-files-2026-11-18.md`).
- **Execution note:** start with a failing orchestration test where the runner names another catalogue queue.
- **Test scenarios:**
  - Covers AE1. Gate `review` with `watch: {queue: mr-label}`, runner reports step `review` with params `{mr: "42"}`: episode on `mr-label` with those params and the declared choices and variables.
  - Covers AE2. Runner reports step `implement` with no `watch`: no episode, no script entry.
  - A runner-supplied queue name differing from the definition does not change the episode's queue (until U9 removes the field).
  - A task whose launch spec has no definition starts no episode.
  - An open episode persisted with a queue that differs from the definition runs `check` on the definition's queue.
  - `gate_support.rs` builds tasks with `with_definition` and a watched decision; the seven dependent test files pass.
- **Verification:** no server code path reads a queue from a runner snapshot.

### U9. Runner snapshot drops queue, choices, variables

- **Goal:** the runner reports only gate step and rendered params.
- **Requirements:** R20, R18. KTD5.
- **Dependencies:** U8.
- **Files:** `crates/narsor-exec/src/engine/runner/step/gate_context.rs`; `crates/narsor-protocol/src/controller/runner/gate_watch.rs`; `crates/narsor-protocol/src/controller/runner/snapshot.rs`; `crates/narsor-model/src/domain/human_input.rs`; `crates/narsor-model/src/domain/runner_snapshot.rs`; `crates/narsor-runner/src/runner/snapshot.rs`; runner template rendering that copies `queue`; tests in the runner session tests (~4301–4501) and `engine_decision_human.rs` (~412).
- **Approach:** introduce the runner-reported `{step, params}` type and use it in the wire snapshot, `RunnerSnapshot` and `HumanInputRequest`; keep the full gate watch only in `WatchedGate` (KTD5). No `deny_unknown_fields` on the runner-reported type; persisted types load old JSON.
- **Test scenarios:**
  - The serialized snapshot of a pending watched gate has `step` and `params` and no `queue`, `choices` or `variables`.
  - A wire snapshot from an old runner containing `queue`, `choices` and `variables` is accepted, and the episode uses the definition's queue.
  - A persisted `HumanInputRequest` and `WatchedGate` in the old shape still load.
- **Verification:** no `queue` field on any runner-produced type.

### U10. Runner-route invariant guard

- **Goal:** a test proves no runner route changes a task's launch spec, environment, catalogue or another task's objects.
- **Requirements:** R17.
- **Dependencies:** U8, U9.
- **Files:** `crates/narsor-server/src/controller_protocol/runner_http.rs` tests (helpers `send_snapshot_with`, `start_task`, `forged_for`); `crates/narsor-server/src/controller_protocol/http.rs` (`runner_routes`, ~477–555).
- **Approach:** one table-driven test over all 17 runner routes. For each: start two tasks, call the route as task A with a payload that names task B or carries launch-definition fields, then assert task A's launch spec digest and environment identity, the catalogue and task B are unchanged. `runner_usage` updates installation usage and is listed as outside the invariant. axum has no API to list a Router's routes, so `http.rs` gains a crate-visible list of runner (method, path) pairs that `runner_routes` is built from; the guard compares its table against that list.
- **Test scenarios:**
  - The table above, one row per route.
  - The table's route set equals the runner route list.
  - Every listed path answers something other than 404 through the router, and an unlisted runner path answers 404, so list and router cannot drift.
- **Verification:** the test fails when one route is made to write the launch spec (check once by hand while writing it).

### U11. Charts and manifests ship only namespaced objects

- **Goal:** the repository ships no cluster-scoped Kubernetes definitions, and the kind environment still enforces the contract.
- **Requirements:** R1. KTD10.
- **Dependencies:** U4 (the controller no longer needs the StorageClass ClusterRole).
- **Files:** delete `deploy/helm/narsor-platform/`, `deploy/helm/narsor-instance/templates/namespace.yaml`, `admission-params.yaml`, `quota.yaml`, `limitrange.yaml`, `deploy/kubernetes/admission-policy.yaml`, `deploy/kubernetes/namespaces.yaml`; edit `deploy/helm/narsor-instance/templates/networkpolicies.yaml` (drop `narsor-task-egress`), `controller.yaml`, `_helpers.tpl`, `deploy/helm/narsor-instance/values.yaml`, `deploy/kubernetes/controller-rbac.yaml` (drop the ClusterRole and its Binding); `tests/integration/helm_charts.rs`; `tests/integration/deploy_manifests.rs`.
- **Approach:**
  1. Delete the listed files; in the edited files drop only the namespace, quota, limit-range, admission and ClusterRole parts. The seeded `backend.yaml` loses the removed settings.
  2. `helm_charts.rs` asserts that the rendered instance chart contains only namespaced kinds; delete platform, admission and quota assertions.
- **Test scenarios:**
  - Rendering `narsor-instance` with default values yields no Namespace, ClusterRole, ClusterRoleBinding, StorageClass, admission policy, ResourceQuota or LimitRange.
  - The rendered chart still contains `narsor-server-public` and `narsor-server-internal`.
- **Verification:** `cargo test --locked --test integration helm_charts -- --ignored` passes.

### U12. Cluster contract, example site profiles, kind fixtures

- **Goal:** operators have a written contract and two copyable profiles, and the kind environment enforces the contract without shipped cluster-wide files.
- **Requirements:** R2, R3, R4. KTD6, KTD9.
- **Dependencies:** U11.
- **Files:** create `docs/operations/cluster-contract.md`; create `deploy/site-profiles/vanilla/` (`admin.yaml`, `manifests/`) and `deploy/site-profiles/rancher-kyverno/` (`admin.yaml`, `manifests/`); `deploy/site-profiles/README.md`; create `tests/kind/policies/`; `deploy/kind/setup.sh`, `deploy/kind/smoke-charts.sh`; `tests/kind/narsor-admin.sh`; `tests/integration/kubernetes_adapter.rs` (~1043, ~2085 read `admission-policy.yaml`).
- **Approach:**
  1. The contract lists each requirement with class (function or hardening) and the `doctor` outcome ID from the High-Level Technical Design table. Separate instance and task namespaces appear as optional damage limitation.
  2. Vanilla: `manifests/` holds the task-egress NetworkPolicy, ResourceQuota and LimitRange. The contract document shows the ValidatingAdmissionPolicies as example text, rewritten from the deleted `deploy/kubernetes/admission-policy.yaml` without `paramKind`/`paramRef` and without the registry and secret rules (R14). They keep the Pod-shape, task-storage and delete-guard rules, carry the task StorageClass name in the example, and bind through a namespace label that the vanilla `admin.yaml` sets.
  3. Rancher: namespace mode `existing`, platform-required namespace annotations, a namespaced Kyverno `Policy` for task-Pod and controller-PVC outcomes, NetworkPolicy, the cluster's Ceph StorageClass, no quota objects. Whether the Kyverno DELETE rule with `oldObject` matches is proven by `doctor`'s `controller-protected` outcome on the cluster.
  4. Kind: the same parameter-free policies live as test fixtures in `tests/kind/policies/`; `deploy/kind/setup.sh` applies them and uses the vanilla profile. The two adapter tests that read `admission-policy.yaml` read the fixture instead, or are deleted if they only exercised the mirror.
- **Test scenarios:**
  - Every manifest in both `manifests/` folders is a namespaced kind.
  - No kind fixture policy declares `paramKind`.
- **Verification:** the contract lists every outcome ID `doctor` reports; no cluster-scoped kind under `deploy/`.

### U13. `narsor-admin` applies the site profile

- **Goal:** `instance add` applies the operator's profile, can use an existing namespace, and creates no admission artefacts.
- **Requirements:** R5, R10, R4. KTD6, KTD11.
- **Dependencies:** U11, U12.
- **Files:** `crates/narsor-admin/src/config.rs` (namespace mode, manifests dir, task StorageClass; drop `network_policies_enforced`); `crates/narsor-admin/src/names.rs`; `crates/narsor-admin/src/commands/remove.rs`, `upgrade.rs`, `status.rs`, `claim_code.rs` (namespace from the registry entry); `crates/narsor-admin/src/main.rs` (`--namespace`); `crates/narsor-admin/src/commands/add.rs` (`namespace_metadata`, `install`, warning ~82); `crates/narsor-admin/src/cluster.rs` (drop `ensure_admission_params`, `ADMISSION_CONFIGMAP`; add apply-manifests); `crates/narsor-admin/src/cluster/cli.rs`; `crates/narsor-admin/src/cluster/fake.rs`; `crates/narsor-admin/src/commands/tests.rs`.
- **Approach:**
  1. `create` mode: apply the Namespace with the profile's labels and annotations only (no PSA, no `narsor.dev/admission`, no Helm adoption annotations since the chart no longer renders it).
  2. `existing` mode: refuse if the namespace is absent; never write the Namespace.
  3. Apply the manifests directory to the namespace before the Helm release.
  4. Remove `ensure_admission_params` and the `network_policies_enforced` warning.
  5. Record namespace and mode in the registry entry; other commands resolve the namespace from it (KTD11).
- **Test scenarios:**
  - `add` in `create` mode records ops `[Namespace, ApplyManifests, Secret, Secret, Helm, RegistrySet]` (U14 inserts its checks and the scale-up) and the Namespace carries only profile metadata.
  - Covers AE5. `add --namespace team-ns` in `existing` mode with a platform-created namespace records no Namespace op.
  - `existing` mode with an absent namespace fails before any write.
  - An `admin.yaml` naming `network_policies_enforced` is refused as a removed setting.
  - `remove` of an `existing`-mode instance records no Namespace delete and deletes the release and Narsor's PVCs.
  - The vanilla and Rancher example `admin.yaml` files parse.
- **Verification:** no `narsor.dev/admission` or PSA label in the admin crate.

### U14. `narsor-admin doctor`

- **Goal:** `doctor` validates configuration and checks cluster outcomes, and `instance add` installs only on its verdict.
- **Requirements:** R6, R7, R8, R9. KTD1, KTD7, KTD8, KTD12, KTD13.
- **Dependencies:** U2, U13.
- **Files:** create `crates/narsor-admin/src/commands/doctor.rs`; `crates/narsor-admin/src/commands/mod.rs`; `crates/narsor-admin/src/main.rs` (`doctor`, `instance add --accept`); `crates/narsor-admin/src/cluster.rs` (dry-run, can-i, read StorageClass, read quota and LimitRange, list NetworkPolicies, registry consent); `crates/narsor-admin/src/cluster/cli.rs`; `crates/narsor-admin/src/cluster/fake.rs`; `crates/narsor-admin/src/commands/add.rs`; `crates/narsor-admin/src/commands/list.rs`; tests in `crates/narsor-admin/src/commands/tests.rs`.
- **Approach:**
  1. Read configuration per KTD13 and run the shared rules (U2) before any outcome check.
  2. Split `instance add` into the two phases of KTD12; the Helm install sets server and controller replicas to 0 until the verdict.
  3. Outcome checks per the High-Level Technical Design table, with KTD7's control rule.
  4. A function outcome blocks; a hardening outcome blocks unless `--accept <outcome-id>` names it; accepted IDs go into the registry entry (KTD8).
  5. `doctor <user>` runs both phases against an existing instance and shows accepted outcomes; `instance list` prints them.
- **Test scenarios:**
  - Covers AE3. Fake cluster accepts the privileged-Pod dry-run: `doctor` reports `no-privileged-pods`; `add` without `--accept` leaves the release at 0 replicas and writes no registry entry; `add --accept no-privileged-pods` scales up and records the acceptance.
  - Covers AE4. Task StorageClass with `Retain`: `add` is blocked before any write, even with `--accept task-storage-deletes`.
  - The control Pod dry-run is refused (for example by quota): the privileged and hostPath outcomes are reported unverified with the reason, not delivered.
  - Only an ingress-only NetworkPolicy selects task Pods: `task-egress-limited` not delivered.
  - Quota of 2048Mi memory with a largest task of 4096Mi: `quota-fits-task` not delivered.
  - A rendered backend config with `run_as_user: 0`: `doctor` fails on configuration before any outcome check and `add` writes nothing.
  - A registry entry without accepted outcomes loads as accepting nothing.
- **Verification:** `doctor` appears in `narsor-admin --help`; tests pass with `FakeCluster`.

### U15. Documentation and decisions

- **Goal:** operator and developer docs describe the new install and the invariant.
- **Requirements:** R1–R25 (documentation of each).
- **Dependencies:** all units.
- **Files:** `docs/dev/architecture.md` (new decisions from D94 for no cluster-wide objects, outcome-based `doctor`, launch-definition invariant with server-derived gate watch; update D57, D63, D77, D81, D83, D92); `docs/operations/administration.md` (rights incl. `impersonate`, `doctor`, `--namespace`, `--accept`); `docs/operations/rancher-quickstart.md`; `docs/operations/remote-backends.md` (§5.2–5.8); `docs/operations/installation.md`; `docs/operations/updates.md` (removed settings, platform chart removal, running Kubernetes tasks keep their pinned runner until environment refresh, tasks without a pinned definition no longer start observer episodes); `docs/operations/gateway.md`; `docs/dev/components.md`; `docs/dev/workflow-schema.md` (no step images, pinned images only, gate watch); `docs/dev/domain-model.md`; `docs/dev/building-and-testing.md`; `docs/user/cli.md` (`harness-profile edit`); `docs/user/local-docker.md`; `README.md`.
- **Approach:** write English; edit existing Polish history files only where they describe current behavior.
- **Test expectation:** none -- documentation only.
- **Verification:** grep finds no current-behavior mention of `narsor-platform`, `allowed_registries`, `allowed_secrets`, `harness_home`, `claude_profile_files`, `digest_policy`, step `image` or `network_policies_enforced` in `docs/operations`, `docs/dev` or `docs/user`.

---

## Scope Boundaries (planning additions)

Considered and not built:

- A short-lived service-account token fallback for `doctor` when impersonation is refused. Namespace `admin` grants impersonation; an unverified outcome already blocks safely. Evidence of a cluster where admins lack impersonation would change this.
- A check that runner-reported gate params match the declared param keys. Params are rendered from task state the task already controls, so extra keys grant nothing the scripts did not already receive.
- A lenient backend-config parse that ignores removed settings (KTD2).

---

## Verification Contract

| Gate | Command | Proves |
|---|---|---|
| Workspace tests | `cargo test --locked --workspace` | all units |
| Helm charts | `cargo test --locked --test integration helm_charts -- --ignored` | U11 (CI runs it) |
| Build | `cargo build --workspace --bins` | binaries sit together |
| Kind smoke (optional, operator) | `deploy/kind/setup.sh` then `deploy/kind/smoke-charts.sh` | U11–U14 against a real cluster |

---

## Definition of Done

- Every unit's Verification holds and both test commands above pass.
- No cluster-scoped kind exists under `deploy/` (including `deploy/site-profiles`).
- A stored task launch spec from before the change still loads and passes `digest_is_valid` and `check_pinned_digest` (KTD3).
- Docs updated per U15.
- No abandoned or experimental code from discarded approaches remains in the diff.
