---
title: Separate resources for the automation worker and the reader, and requests below limits - Plan
type: feat
date: 2026-12-30
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
issue: https://github.com/glakartur/narsor/issues/303
---

# Separate resources for the automation worker and the reader, and requests below limits - Plan

## Goal Capsule

- **Objective:** On a Kubernetes instance with a ResourceQuota, the user sizes the automation worker and the reader separately from tasks and can make Pods request less than their limit, so technical Pods stop taking the quota a task needs.
- **Means:** optional resource keys in `backend.yaml` with a `limits` / `requests` shape, resolved by `narsor-shared` and applied by the Kubernetes controller to every Pod it makes (KTD1–KTD4), seeded by the instance chart (KTD6), and described in the operator documentation with one role vocabulary.
- **Product authority:** issue #303 and the scoping dialogue of 2026-12-30. The Product Contract below wins on behaviour; the Planning Contract wins on mechanism. `narsor-admin doctor` is not active scope.
- **Execution profile:** one pull request with U1–U5, in dependency order. No unit needs a deploy or a separate approver.
- **Stop conditions:** stop and ask when a change would touch the server API, the task model, the launch spec digest or `narsor-admin doctor` code; when the task request cannot be computed without data that the controller does not have at launch; or when the chart cannot tell the nested shape from the flat shape after Helm merges the values.
- **Open blockers:** none.
- **Product Contract preservation:** Product Contract unchanged.

---

## Product Contract

### Summary

`backend.yaml` gets optional resources for the automation worker and the reader. Worker, reader and task resources can carry requests below limits. The instance chart seeds the new keys. The operator documentation lists the technical Pods of an instance with a minimum-quota formula, and the documentation uses one role vocabulary: platform administrator and user.

### Problem Frame

The automation worker Pod and its `runtime-bundle` init container take `default_task_resources` (`crates/narsor-controller/src/kubernetes/automation_worker.rs`). The reader has fixed 250m / 512Mi (`READER_CPU`, `READER_MEMORY` in `crates/narsor-controller/src/kubernetes/manifest.rs`). Every Pod sets requests = limits. A worker runs all the time and uses about 16Mi, but it holds a task-sized share of the quota, so a task can be refused while no task runs. Today the only workaround is a mutating admission policy that depends on labels and container names.

### Roles

- **Platform administrator:** runs the Kubernetes cluster, gives each user a namespace and sets its limits (ResourceQuota, LimitRange).
- **User:** one person who owns the instance and its tasks. Manages their namespace, the configuration of the environment (including `backend.yaml`) and the work on tasks.

### Key Decisions

- **Requests below limits also for tasks, not only for the worker and the reader.** (session-settled: user-directed — chosen over worker/reader only and over requests = limits: the user wants one model for all Pods.) Governs R3, R5.
- **Task requests come only from `backend.yaml`. The task API does not change.** (session-settled: user-directed — chosen over a per-task request in the server API: no change to the API, stored tasks or clients.) Governs R5.
- **`narsor-admin doctor` does not change.** (session-settled: user-directed — chosen over counting worker + reader + one task and over the full `maxConcurrentTasks` formula: the user owns and changes concurrency and task size, so whoever runs doctor cannot know them; the formula goes to the documentation.) Governs R10.
- **One role vocabulary across the documentation.** (session-settled: user-directed — chosen over keeping "Narsor administrator" / "cluster administrator" with a glossary and over a separate issue: agents and readers confused the roles.) Governs R11, R12.

### Requirements

**Configuration (`backend.yaml`)**

- R1. `backend.yaml` accepts optional `automation_worker_resources` and `reader_resources`. Without a key, the worker keeps `default_task_resources` and the reader keeps 250m / 512Mi.
- R2. The worker resources apply to the worker container and to its `runtime-bundle` init container.
- R3. `automation_worker_resources`, `reader_resources` and `default_task_resources` accept the nested shape `{ limits: {cpu_millicores, memory_mib}, requests: {cpu_millicores, memory_mib} }`, where `requests` is optional and defaults to the limits. The current flat shape `{cpu_millicores, memory_mib}` stays valid and means requests = limits.
- R4. The configuration rules (`KubernetesBackendConfig::problems`) report a request above its limit and a zero request or limit.

**Task Pods**

- R5. A task Pod's limit is the task size as today: the size the user asked for, else the `default_task_resources` limits. Each request is the configured `default_task_resources` request, capped at the task's limit. Without configured requests, requests = limits.
- R6. `max_task_resources` keeps its flat shape and still caps the task size, which is the limit.

**Chart (`narsor-instance`)**

- R7. The chart values `backend.automationWorkerResources` and `backend.readerResources` seed `automation_worker_resources` and `reader_resources`. When unset (the default), the seeded `backend.yaml` has no key.
- R8. `backend.defaultResources` accepts the nested `limits` / `requests` shape in camelCase, and the current flat shape keeps working.

**Documentation**

- R9. The operator documentation (`docs/operations/instance-chart.md` and the cluster contract) describes the new keys and the chart values. It also says that existing instances get them only when the user edits `narsor-controller-config` and restarts the controller, because the chart seeds `backend.yaml` only once.
- R10. The operator documentation lists the technical Pods of an instance (server, controller, automation worker per set with automations, reader, task Pods) with their resources. It gives a minimum-quota formula, separately for `requests.*` and `limits.*`, for N parallel tasks. It says that `doctor`'s `quota-fits-task` counts only the server, the controller and one largest task.
- R11. The "Roles" section of `docs/install/kubernetes.md` is the one description of the roles (see Roles above). The terms "Narsor administrator" and "cluster administrator" are replaced by "platform administrator" in `docs/install/`, `docs/operations/` and `docs/dev/domain-model.md`. One sentence says that some organisations give the cluster-scoped objects (task StorageClass, admission policies) to a separate team.
- R12. `AGENTS.md` has one line that points to the "Roles" section.

### Acceptance Examples

- AE1. Covers R1, R2. Given `automation_worker_resources: { limits: {cpu_millicores: 250, memory_mib: 256}, requests: {cpu_millicores: 50, memory_mib: 64} }`, the worker Pod's container and init container have requests 50m / 64Mi and limits 250m / 256Mi.
- AE2. Covers R1. Given a `backend.yaml` without the new keys, the worker Pod has requests = limits = `default_task_resources` and the reader Pod has 250m / 512Mi, as before.
- AE3. Covers R1, R3. Given `reader_resources: { cpu_millicores: 100, memory_mib: 128 }` (flat), the reader Pod has requests = limits = 100m / 128Mi.
- AE4. Covers R5. Given `default_task_resources: { limits: {1000, 2048}, requests: {250, 1024} }`: a task that asks for nothing gets requests 250m / 1024Mi and limits 1000m / 2048Mi. A task that asks for 200m / 3000Mi gets requests 200m / 1024Mi and limits 200m / 3000Mi.
- AE5. Covers R4. Given a request above its limit in any of the three keys, `config_problems` reports it.
- AE6. Covers R7, R8. `helm template` with `backend.automationWorkerResources` and `backend.readerResources` set renders them in the seeded `backend.yaml`. Without them, it renders no such keys.
- AE7. Covers R9–R12. `cargo test --workspace` passes, including the `docs_links` test.

### Scope Boundaries

- Out: changes to `narsor-admin doctor`, including `quota-fits-task`.
- Out: per-task requests in the server API, the task model or the clients.
- Out: nested shape for `max_task_resources`.
- Out: automatic migration of an existing `backend.yaml` at upgrade.
- Out: new chart defaults that make the worker or the reader smaller.
- Out: the local (non-Kubernetes) backend.

### Assumptions

- The worker's resources are per worker Pod. Each set with automations has its own worker, and the formula in R10 counts one worker per such set.
- A task Pod with requests below limits gets QoS class `Burstable` and can be evicted before `Guaranteed` Pods when the node runs out of memory. R10 documents this.
- `doctor` code does not change, but it already fails on every rule of `config_problems`, so it also reports the new rules of R4.
- A quota refusal at runtime already reaches the user as a rejection (`crates/narsor-controller/src/kubernetes/client.rs`), so no new runtime report is needed.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **One resource type with an optional `requests`, read from either shape.** `TaskResourceSettings` (`crates/narsor-shared/src/kubernetes_backend.rs`) stays the flat amount `{cpu_millicores, memory_mib}` and stays the type of `max_task_resources` (R6). A new type holds `limits` (an amount) and `requests` (an optional amount). It deserializes from the nested shape or from the flat shape, where the flat shape fills `limits` and leaves `requests` empty (R3). It serializes back in the shape it was read from, so a flat file stays flat. `default_task_resources`, `automation_worker_resources` and `reader_resources` use this type. Both shape structs keep `deny_unknown_fields`, so a typo inside a key still fails to parse. Rationale: `KubernetesBackendConfig::max_task_resources()` keeps its return type, so `narsor-admin doctor` (`crates/narsor-admin/src/commands/doctor.rs`, `largest_task`) compiles unchanged and keeps reading the task limit.
- KTD2. **`KubernetesBackendConfig` owns the resolution; Pod builders only render.** Three methods resolve a requests/limits pair:
  1. the worker: `automation_worker_resources`, else the whole `default_task_resources` (its limits and its requests, if any) (R1);
  2. the reader: `reader_resources`, else 250m / 512Mi with requests = limits (R1);
  3. the task request for a task limit: per value, the `default_task_resources` request capped at the task limit; without configured requests, the task limit itself (R5).

  A missing `requests` always means requests = limits. Rationale: these rules are pure and are tested in one table next to the parsing. The `READER_CPU` / `READER_MEMORY` constants of `crates/narsor-controller/src/kubernetes/manifest.rs` move into this default.
- KTD3. **The task request is computed at launch in `manifest::plan`, not stored.** `plan` already resolves the task limit (from `task_resources` for a controller spec, from `spec.resources` for an old spec). It then asks the configuration for the request and puts both pairs into `LaunchPlan`. The launch spec, its digest, the environment identity, the server API and the stored task do not change (Key Decision "Task requests come only from `backend.yaml`", R5). Consequence: a change of the default request reaches a task at its next Pod start, not a running Pod.
- KTD4. **One renderer for a container's `resources`.** One helper in `manifest.rs` turns a requests/limits pair into the `{requests, limits}` JSON. The task Pod, the reader Pod and the worker Pod (`crates/narsor-controller/src/kubernetes/automation_worker.rs`) use it. Every init container of a Pod gets the same pair as its main container, as today: the task Pod's `runtime-bundle` and tool init containers, the reader's init containers, and the worker's `runtime-bundle` (R2).
- KTD5. **Rules per key, messages that name the key.** `KubernetesBackendConfig::problems` checks each of the three keys: a zero limit, a zero request, and a request above its limit, for CPU and memory (R4). Each message starts with the key name, for example `reader_resources: the CPU request must not be above the CPU limit`. The rule "`default_task_resources` must not be above `max_task_resources`" compares the limits. There is no rule between the default request and `max_task_resources`: the request is capped at the task limit anyway (KTD2).
- KTD6. **The chart renders either shape through one helper; `limits` decides.** A helper in `deploy/helm/narsor-instance/templates/_helpers.tpl` renders a resource value as the nested shape when it has `limits`, else as the flat shape (R7, R8). Helm merges a user's map into the chart's default map, so a user who sets `backend.defaultResources: {limits: …, requests: …}` gets a map that still holds the default `cpuMillicores` and `memoryMib`. The helper ignores those flat keys when `limits` is present. A value with `requests` and no `limits` makes the chart fail with a message that names the value, because the requests would otherwise disappear without a word. `backend.automationWorkerResources` and `backend.readerResources` default to `{}`. An empty map renders no key.
- KTD7. **`doctor` stays as it is.** `quota-fits-task` keeps adding the largest task limit to both the requests and the limits of the server and the controller (Key Decision "`narsor-admin doctor` does not change", R10). With requests below limits this over-counts the requests, which is the safe direction. The documentation says what it counts and gives the full formula.

### High-Level Technical Design

How each Pod gets its resources:

```mermaid
flowchart TB
  yaml["backend.yaml"] --> cfg["KubernetesBackendConfig (narsor-shared)"]
  cfg -->|"automation_worker_resources, else default_task_resources"| worker["worker Pod: container + runtime-bundle init"]
  cfg -->|"reader_resources, else 250m / 512Mi"| reader["reader Pod: container + init containers"]
  cfg -->|"default limits, max limits"| size["task limit: asked size, else default limit; at most max"]
  size --> req["task request: default request capped at task limit; none configured: = task limit"]
  cfg --> req
  size --> task["task Pod: runner + all init containers"]
  req --> task
```

AE4 as a table, with `default_task_resources: {limits: {1000, 2048}, requests: {250, 1024}}`:

| Task asks | Limit | Request |
| --- | --- | --- |
| nothing | 1000m / 2048Mi | 250m / 1024Mi |
| 200m / 3000Mi | 200m / 3000Mi | min(250, 200) = 200m / min(1024, 3000) = 1024Mi |
| nothing, and no `requests` configured | 1000m / 2048Mi | 1000m / 2048Mi |

### Technical Pods and the minimum quota (content for U4)

U4 writes this into the cluster contract. The values are the current chart defaults.

| Pod | How many | Requests | Limits |
| --- | --- | --- | --- |
| `narsor-server` (with the init container `observer-secrets`) | 1 | `server.resources.requests`: 50m / 128Mi | `server.resources.limits`: 1Gi of memory, no CPU limit |
| `narsor-controller` | 1 | `controller.resources.requests`: 50m / 64Mi | `controller.resources.limits`: 256Mi of memory, no CPU limit |
| automation worker (`narsor-automation-worker`, `narsor-automation-worker-set-<prefix>-w`) | W: one for the owner's `runtime-automation`, plus one per catalog set with its own automation runtime | `automation_worker_resources`, else `default_task_resources` | the same keys |
| reader (`…-reader`) | R: one per stopped task that someone reads at that moment; 0 when nobody reads | `reader_resources`, else 250m / 512Mi | the same keys |
| task Pod | N: at most `backend.maxConcurrentTasks` | the `default_task_resources` request, capped at the task limit | the task size, at most `max_task_resources` |

For each of `cpu` and `memory`:

```text
requests.<r> >= server + controller + W × worker request + R × reader request + N × task request
limits.<r>   >= server + controller + W × worker limit   + R × reader limit   + N × max_task_resources
```

The task request in the formula is the `default_task_resources` request, or the `max_task_resources` limit when no requests are configured. The worst case for `limits` is N tasks of the largest size.

### Assumptions

- **The worker count is one per automation runtime, not only one per set.** The scope says "one worker Pod per set with automations". `docs/operations/observer-worker.md` says the instance has one worker for the owner's `runtime-automation` plus one per catalog set with its own automation runtime. The formula counts both. Not taken: counting only set workers, because it leaves out the owner's worker that always runs.
- **Without `automation_worker_resources`, the worker takes `default_task_resources` whole, requests included.** The scope says "worker = default_task_resources". AE2 covers only the case without configured requests. Not taken: worker takes only the default limits with requests = limits, because it would make the default requests apply to tasks but not to the worker, which the scope does not ask for.
- **The tool init containers of a task Pod get the task's requests/limits pair.** They share the main container's `resources` today, and the Pod's effective request is the larger of the sum of its containers and its largest init container. Not taken: requests = limits for tool init containers, because it would make the task Pod request its full limit again and remove the gain of R5.
- **The chart accepts both shapes for the two new values too.** The scope names the two shapes only for `backend.defaultResources`. One helper for all three values is less code than two rules. Not taken: nested-only for the new values, because a flat value would then render a broken key.
- **The chart refuses `requests` without `limits`.** Not taken: rendering the flat default limits with the user's requests, because a user who sets only requests has not chosen the limits. This is a render-time refusal only; it changes no stored data.
- **The serialized shape follows the read shape.** `KubernetesBackendConfig` derives `Serialize`. No production code writes `backend.yaml`, so the choice only keeps a round trip stable. Not taken: always nested, because it would change the text of a flat file read and written back.
- **`docs/user/kubernetes.md` gets the role term too.** Its first line says "the Narsor administrator". R11 names `docs/install/`, `docs/operations/` and `docs/dev/domain-model.md`, but `docs/dev/writing-docs.md` requires that every old description is updated. Only the role words change on that page. Not taken: leaving the page alone, because it would keep two names for one role.
- **`docs/dev/domain-model.md` has no hit today.** A search finds no "Narsor administrator" or "cluster administrator" there. U5 checks it again and changes nothing when there is still no hit.
- **The decision log stays.** `docs/dev/architecture.md` (D94) says "cluster administrator". Decision records are history, as AGENTS.md treats old documents, so U5 does not edit them.
- **Changed resources reach a worker or reader when its Pod is created again.** The user restarts the controller after editing `backend.yaml` (`kubectl rollout restart deploy/narsor-controller`). The worker Pods have an owner reference to the controller Pod, so a rollout removes them and the new controller creates them with the new values. A running task Pod keeps its resources until its next start (KTD3). U4 says so in the migration note.

### Risks

| Risk | Mitigation |
| --- | --- |
| A namespace LimitRange with `maxLimitRequestRatio` refuses a Pod whose limit is much larger than its request. | U4 documents it next to the formula: keep the ratio within the LimitRange, or ask the platform administrator. The quota refusal already reaches the user as a rejection (`crates/narsor-controller/src/kubernetes/client.rs`). |
| Pods with requests below limits are QoS `Burstable` and can be evicted before `Guaranteed` Pods when a node runs out of memory. | U4 documents it. An evicted task Pod is replaced automatically, as today (`an_evicted_pod_is_replaced_automatically`). |
| A rollback to an older controller with a nested key or a new key in `backend.yaml` stops the controller at start (`deny_unknown_fields`). | U4 adds the rollback step to `docs/operations/updates.md`: go back to the flat shape and delete the two keys before the downgrade. |
| An untagged two-shape parser gives a vague parse error ("did not match any variant"). | The error still names the key path, and `config_problems` shows it as `not a valid backend configuration: …`. The implementer may write a custom deserializer if the message names neither shape; that choice is local to U1. |

### Sequencing

U1 first (the type and rules everything else reads). U2 and U3 depend on U1 and do not depend on each other. U4 describes the behaviour of U1–U3. U5 is independent and can land at any point in the same PR.

---

## Implementation Units

### U1. Resource shapes, resolution and rules in `backend.yaml`

- **Goal:** `backend.yaml` reads the two new keys and both shapes, resolves the requests/limits pair of each Pod kind, and reports bad values.
- **Requirements:** R1, R3, R4, R5, R6; AE3 (parsing), AE4 (rule), AE5.
- **Dependencies:** none.
- **Files:**
  - `crates/narsor-shared/src/kubernetes_backend.rs` (type, fields, `new`, resolution methods, `problems`, module tests)
- **Approach:**
  1. Add the type of KTD1 and use it for `default_task_resources`; add `automation_worker_resources` and `reader_resources` as optional fields that are not serialized when absent.
  2. Keep `max_task_resources: Option<TaskResourceSettings>`; `max_task_resources()` falls back to the `default_task_resources` limits.
  3. Add the three resolution methods of KTD2.
  4. Extend `problems` with the rules of KTD5, and make the existing default-vs-max rule compare limits.
  5. Update the doc comments of the fields and the YAML example at the top of the struct.
- **Patterns to follow:** the table-driven tests `the_rules_name_each_unsafe_value` and `a_removed_setting_is_named_and_another_parse_failure_is_not` in the same file; `#[serde(default, skip_serializing_if = "Option::is_none")]` on the other optional fields.
- **Test scenarios** (module `tests` of `kubernetes_backend.rs`; this seam catches parsing and rule mistakes, not how a Pod renders them):
  - `resource_keys_take_the_flat_and_the_nested_shape`, table over the three keys:
    - flat `reader_resources: {cpu_millicores: 100, memory_mib: 128}` resolves to requests = limits = 100 / 128 (Covers AE3);
    - nested with `requests` resolves to those requests and limits;
    - nested without `requests` resolves to requests = limits;
    - an unknown key inside `limits` fails to parse with `not a valid backend configuration`.
  - `without_their_keys_the_worker_takes_the_task_default_and_the_reader_its_fixed_size`:
    - no new keys and a flat default → worker requests = limits = 1000 / 2048, reader requests = limits = 250 / 512 (Covers AE2);
    - no worker key and a nested default with requests 250 / 1024 → the worker gets those requests and the default limits.
  - `the_task_request_is_the_default_request_capped_at_the_task_limit`, table with the AE4 default (Covers AE4):
    - task limit 1000 / 2048 → request 250 / 1024;
    - task limit 200 / 3000 → request 200 / 1024;
    - default without `requests`, task limit 1500 / 3072 → request 1500 / 3072.
  - `the_rules_name_each_unsafe_value`: add rows for a CPU request above its limit in each of the three keys (Covers AE5), a memory request above its limit, a zero request in `automation_worker_resources`, and a zero limit in `reader_resources`; each row checks that a problem names the key.
  - `a_valid_configuration_has_no_problems`: add a configuration with all three keys in the nested shape and requests at or below limits; it has no problems.
- **Verification:** the module tests pass; `narsor-admin` and `narsor-controller` compile with no change to `doctor.rs`.

### U2. The controller applies the resources to every Pod

- **Goal:** worker, reader and task Pods carry the resolved requests and limits on every container and init container.
- **Requirements:** R1, R2, R5; AE1, AE2, AE3, AE4.
- **Dependencies:** U1.
- **Files:**
  - `crates/narsor-controller/src/kubernetes/manifest.rs` (`environment_config`, `LaunchPlan`, `plan`, `pod`, `reader_pod`, the renderer of KTD4; remove `READER_CPU` / `READER_MEMORY`)
  - `crates/narsor-controller/src/kubernetes/automation_worker.rs` (`pod`, module tests)
  - `tests/integration/kubernetes_adapter.rs` (reader and task Pod tests)
- **Approach:**
  1. `environment_config` passes the `default_task_resources` limits and `max_task_resources()` to `ResourceLimits`, as today.
  2. `plan` keeps the task limit it resolves and adds the request from the configuration (KTD3). `LaunchPlan` carries both pairs in place of the single `cpu` / `memory` strings.
  3. `pod` and `reader_pod` render through the KTD4 helper; the reader takes the configuration's reader pair.
  4. `automation_worker::pod` takes the configuration's worker pair for the container and the `runtime-bundle` init container.
- **Patterns to follow:** `generated_pod_with(&config, spec)` and `controller_spec()` / `assembling_config()` in `tests/integration/kubernetes_adapter.rs`; the `pod(...)` helper of the module tests in `automation_worker.rs`.
- **Test scenarios:**
  - `automation_worker.rs` module tests: `the_worker_pod_and_its_bundle_init_container_take_the_worker_resources`, two cases (this seam catches the worker Pod shape, not admission):
    - `automation_worker_resources` limits 250 / 256, requests 50 / 64 → the container and the `runtime-bundle` init container have requests `50m` / `64Mi` and limits `250m` / `256Mi` (Covers AE1);
    - no worker key → both have requests = limits = `1000m` / `2048Mi` (Covers AE2).
  - `tests/integration/kubernetes_adapter.rs`: `the_reader_pod_takes_reader_resources_or_its_fixed_size`, two cases, checking every container and init container of `reader_pod`:
    - flat `reader_resources` 100 / 128 → requests = limits = `100m` / `128Mi` (Covers AE3);
    - no key → requests = limits = `250m` / `512Mi` (Covers AE2).
  - `tests/integration/kubernetes_adapter.rs`: `a_task_pod_requests_the_default_request_capped_at_its_limit`, with `default_task_resources` limits 1000 / 2048, requests 250 / 1024, and `max_task_resources` 2000 / 4096 (Covers AE4):
    - a controller spec that asks nothing → runner, `runtime-bundle` and tool init containers have requests `250m` / `1024Mi` and limits `1000m` / `2048Mi`;
    - a controller spec whose environment request asks 200 / 3000 → requests `200m` / `1024Mi`, limits `200m` / `3000Mi`.
  - The existing assertions on `limits` in `the_pod_has_one_runner_one_init_container_and_separate_volumes` and `a_profile_secret_mounts_only_its_key_of_the_task_secret_as_an_optional_item` stay; add one assertion there that requests equal limits when no requests are configured.
- **Verification:** the new tests pass and the existing Kubernetes adapter tests pass unchanged apart from the added assertion.

### U3. The instance chart seeds the new keys and both shapes

- **Goal:** the chart renders `automation_worker_resources` and `reader_resources` only when set, and renders `default_task_resources` in the shape the value has.
- **Requirements:** R7, R8; AE6.
- **Dependencies:** U1 (the rendered `backend.yaml` must parse and pass `config_problems`).
- **Files:**
  - `deploy/helm/narsor-instance/values.yaml` (`backend.automationWorkerResources: {}`, `backend.readerResources: {}`, comments that show both shapes)
  - `deploy/helm/narsor-instance/templates/_helpers.tpl` (the helper of KTD6)
  - `deploy/helm/narsor-instance/templates/controller.yaml` (the seeded `backend.yaml`)
  - `tests/integration/deploy_manifests.rs` (chart test)
- **Approach:**
  1. Write the helper of KTD6: camelCase in, snake_case out (`cpuMillicores` → `cpu_millicores`, `memoryMib` → `memory_mib`), nested when `limits` is set, `fail` on `requests` without `limits`.
  2. Render `default_task_resources` through the helper; render the two new keys only when their value is non-empty. `max_task_resources` keeps its flat line (R6).
  3. Leave `deploy/kubernetes/controller.yaml` and the site profiles flat: they stay valid.
- **Patterns to follow:** `helm_template`, `chart_values` and `merge` in `tests/integration/deploy_manifests.rs`; `the_chart_takes_the_runtime_bundle_of_the_release_and_holds_no_catalogue` for parsing rendered documents.
- **Test scenarios** (`tests/integration/deploy_manifests.rs`; the test skips without `helm` on `PATH`, as its neighbours do; this seam catches the template, not a running controller):
  - `the_chart_seeds_worker_and_reader_resources_only_when_set`, three renders; each parses the `backend.yaml` of the ConfigMap `narsor-controller-config` as `KubernetesBackendConfig` and checks that `config_problems` is empty:
    - with `backend.automationWorkerResources: {limits: {cpuMillicores: 250, memoryMib: 256}, requests: {cpuMillicores: 50, memoryMib: 64}}` and flat `backend.readerResources: {cpuMillicores: 100, memoryMib: 128}` → both keys parse to those values (Covers AE6);
    - with the default values → the rendered text has neither `automation_worker_resources` nor `reader_resources` (Covers AE6);
    - with `backend.defaultResources: {limits: {cpuMillicores: 1000, memoryMib: 2048}, requests: {cpuMillicores: 250, memoryMib: 1024}}` merged over the chart default → `default_task_resources` parses with those limits and requests.
  - `the_chart_refuses_requests_without_limits`: `backend.readerResources: {requests: {cpuMillicores: 50, memoryMib: 64}}` → `helm template` fails and the message names `backend.readerResources`.
  - The existing `the_controller_mounts_its_settings_and_no_catalogue` keeps checking that the plain manifest's `backend.yaml` has no problems.
- **Verification:** the chart tests pass with `helm` on `PATH`; `deploy/kind/smoke-charts.sh` still finds `default_task_resources:` and `max_task_resources:` in the rendered chart.

### U4. Operator documentation: keys, migration, technical Pods and the quota

- **Goal:** an operator or user can set the new keys, migrate an existing instance, and size a quota for N parallel tasks.
- **Requirements:** R9, R10; AE7.
- **Dependencies:** U1, U2, U3 (the documentation describes their behaviour).
- **Files:**
  - `docs/operations/instance-chart.md`
  - `docs/operations/cluster-contract.md`
  - `docs/operations/updates.md`
  - `docs/operations/narsor-admin.md`
  - `docs/install/kubernetes.md`
- **Approach:** follow `docs/dev/writing-docs.md`. One place per topic:
  1. `docs/operations/instance-chart.md`, section "Values": the row of `backend.defaultResources` shows both shapes; add rows for `backend.automationWorkerResources` and `backend.readerResources` (default unset, no key in `backend.yaml`).
  2. Same page, "`backend.yaml` keys": rows for `automation_worker_resources` and `reader_resources`; the row of `default_task_resources` shows the nested shape, the task request rule (link to R5's place in the cluster contract) and that the flat shape means requests = limits; `max_task_resources` stays flat.
  3. Same page, "User-owned objects": one short paragraph, the migration. The chart seeds `backend.yaml` once, so an existing instance gets the new keys only when the user edits `narsor-controller-config` and restarts the controller. Running task Pods keep their resources until their next start.
  4. `docs/operations/cluster-contract.md`, section "Resource limits admit a task (`quota-fits-task`)": replace "a task requests and is limited to its size, never above that" with the R5 rule. Add a subsection "The Pods of an instance and the quota" with the table and the two formulas of "Technical Pods and the minimum quota" above. Add three short notes: `doctor`'s `quota-fits-task` counts only the server, the controller and one largest task, and counts that task's limit as its request; Pods with requests below limits are QoS `Burstable` and can be evicted first under node memory pressure; a LimitRange `maxLimitRequestRatio` can refuse such Pods.
  5. `docs/operations/updates.md`: a new top section "Update to separate resources for the automation worker and the reader" with "What changes", "After the update" (the migration of step 3, with a link) and "Rollback" (an older controller refuses the nested shape and the two keys: go back to the flat shape and delete them before the downgrade).
  6. `docs/operations/narsor-admin.md`: where it says the largest task is `max_task_resources`, else `default_task_resources`, say "else the `default_task_resources` limits".
  7. `docs/install/kubernetes.md`, "Fit the tasks into the quota": one sentence that the automation workers and the readers also count, with a link to the new cluster-contract subsection. The Roles table row "task resources (`backend.yaml` of the controller), within the quota" also names the worker and reader resources.
- **Test expectation:** none beyond the `docs_links` test (`tests/integration/docs_links.rs`), which checks every relative link and anchor. Documentation has no behaviour to test.
- **Verification:** `docs_links` passes; a search for `250m`, `512Mi`, `default_task_resources` and "requests and is limited" in `docs/install/`, `docs/operations/` and `docs/user/` shows no text that contradicts R1–R6.

### U5. One role vocabulary: platform administrator and user

- **Goal:** the documentation names two roles, defined once.
- **Requirements:** R11, R12; AE7.
- **Dependencies:** none (U4 edits some of the same pages; do U5 after U4 in the same branch to avoid two edits of one sentence).
- **Files:**
  - `docs/install/kubernetes.md` (Roles section, the intro, the mermaid label, the admission row of the profile table, step 3, the heading of step 4, the quota section)
  - `docs/operations/cluster-contract.md`, `docs/operations/narsor-admin.md`, `docs/operations/updates.md` (role words, and the two links to the renamed step-4 anchor)
  - `docs/user/kubernetes.md` (role words of the first paragraph; see Assumptions)
  - `docs/dev/domain-model.md` (check only)
  - `AGENTS.md` (one pointer line)
- **Approach:**
  1. Rewrite "Roles" in `docs/install/kubernetes.md` with the two roles of the Product Contract, and the sentence that some organisations give the cluster-scoped objects (task StorageClass, admission policies) to a separate team. The table header uses "The platform administrator".
  2. Replace "Narsor administrator" and "cluster administrator(s)" with "platform administrator" in `docs/install/`, `docs/operations/`, `docs/dev/domain-model.md` and `docs/user/kubernetes.md`. Where a sentence asks the cluster team for a cluster-scoped object, say "the platform administrator, or the team your organisation gives cluster-scoped objects to" only where the Roles sentence does not already cover it; prefer a link to Roles.
  3. Rename "## 4. The rights of the Narsor administrator" to "## 4. The rights of the platform administrator" and update the links in `docs/operations/cluster-contract.md` and `docs/operations/narsor-admin.md` to `#4-the-rights-of-the-platform-administrator`. Rename "## 3. Ask the cluster administrators" so it does not name a third role; no link points to its anchor today.
  4. Add one line to `AGENTS.md`, section "Project": the roles are defined in the Roles section of `docs/install/kubernetes.md`; use those terms.
- **Test expectation:** none beyond `docs_links`, which catches the renamed anchor.
- **Verification:** `docs_links` passes; `grep -rn "Narsor administrator\|cluster administrator" docs/install docs/operations docs/dev/domain-model.md docs/user/kubernetes.md` finds nothing.

---

## Verification Contract

| Gate | Command or check | Proves |
| --- | --- | --- |
| Build | `cargo build --workspace --bins` | the type change compiles everywhere, `doctor.rs` unchanged |
| Tests | `cargo test --locked --workspace` (what CI runs) | U1 and U2 tests, the chart tests of U3 when `helm` is on `PATH`, `docs_links` (AE7) |
| Chart | the U3 tests run, not skipped: `helm` 3.8+ on `PATH` | AE6; the GitHub runner image has `helm` |
| No doctor change | `git diff --stat` shows no change under `crates/narsor-admin/src/` | KTD7, the scope boundary |
| Docs search | the U4 and U5 searches find no contradicting or old text | R9–R11 |

`#[ignore]`d tests (real processes, `claude`, a live cluster) are not needed for this change.

---

## Definition of Done

- U1–U5 are done and their verification holds.
- AE1–AE7 each have a passing test or check named in a unit.
- `crates/narsor-admin/src/`, the server API, the task model and the clients have no change.
- No code or text of abandoned approaches is left in the diff.
- `cargo test --locked --workspace` passes.

---

## Scope Boundaries (planning)

### Deferred to Follow-Up Work

- Role words outside the documentation: `deploy/helm/narsor-gateway/Chart.yaml`, `deploy/helm/narsor-instance/Chart.yaml`, `deploy/site-profiles/README.md`, `deploy/site-profiles/rancher-kyverno/admin.yaml`, `deploy/kind/smoke-charts.sh` still say "Narsor administrator" or "cluster administrator(s)".
- A `doctor` check that counts the workers, the readers and N tasks with their requests (the formula of U4).

### Considered and not built

- A rule that the default request must not be above `max_task_resources`: the request is capped at the task limit (KTD2), so the value can never reach a Pod. Evidence that would change this: a user who reads the uncapped value as a promise.
- A runtime warning when a Pod's requests are below its limits on a LimitRange with `maxLimitRequestRatio`: the Kubernetes refusal already reaches the user as a rejection. Evidence that would change this: refusals that users cannot trace to the ratio.
