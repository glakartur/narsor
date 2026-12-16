---
title: "fix: Run in a namespace with a quota and no LimitRange"
type: fix
status: completed
date: 2026-12-16
origin: docs/brainstorms/2026-12-16-quota-without-limitrange-requirements.md
---

# fix: Run in a namespace with a quota and no LimitRange

## Summary

The instance chart gives the `catalog` init container resources, and the `rancher-kyverno` profile adds CPU limits. `quota-fits-task` reads the containers and init containers of the two Deployments as Kubernetes does: it fills missing values first, reports the ones that stay missing, then compares the demand with the quota. The kind smoke test and the documentation cover this kind of namespace.

---

## Problem Frame

Kubernetes refuses a Pod when a quota constrains a compute value that one of its containers lacks. Without a `LimitRange`, the server Pod of an instance always breaks this rule, and `doctor` does not see it (see origin).

---

## Assumptions

*This plan was authored without synchronous user confirmation. The items below are agent inferences that should be reviewed.*

- **Values.** `catalog`: requests 50m / 64Mi, limits 250m / 128Mi. Profile CPU limits: server 500m, controller 250m. Documented gateway CPU limit: 500m.
- **Spare CPU in the profile.** The sum is 1750m of 2 CPU. The other 250m is the size of one reader Pod (`READER_CPU` of the controller). Memory leaves 256 MiB (2048 - 1792 MiB), less than the 512 MiB of a reader Pod; that is so today.
- **A rerun of `instance add` applies `admin.yaml` while the instance is held** (U5). The origin does not ask for it, but without it the fix that the new message asks for never reaches the cluster.
- **One message names every missing value**, so that an operator fixes them in one pass. Missing values are reported before a quota that is too small.
- **Gateway headroom.** The gateway keeps its rolling update. The documentation asks for quota room for two gateway Pods.

---

## Requirements

R1-R13 of the origin document apply unchanged and keep their IDs:

- R1-R5: charts and profile (U1)
- R6-R10: the `quota-fits-task` check (U2)
- R11-R13: documentation (U4; the profile comment of R13 in U1)
- Success criterion "kind smoke test": U3
- Success criterion "an operator installs with the profile": also U5

**Origin acceptance examples:** AE1 (R1, R4), AE2, AE3 (R7), AE4 (R8, R9), AE5 (R8), AE6 (R6), AE7 (R10)

---

## Scope Boundaries

- No default CPU limit for the server, the controller or the gateway in the charts.
- `doctor` does not check the gateway or its namespace.
- `doctor` does not count what other Pods in the namespace already use.
- No change to the resources of task Pods.
- Narsor does not create a `LimitRange` for the `rancher-kyverno` profile.
- Deferred: the seeded `backend.yaml` is never overwritten, so a changed `backend.maxResources` in `admin.yaml` does not reach a held instance. That is so today.
- `doctor` continues to ignore the scopes of a quota, Pod-level resources and init containers that keep running (sidecars). The chart uses none of them.

---

## Context & Research

### Relevant Code and Patterns

- `crates/narsor-admin/src/commands/doctor.rs`: `check_configuration`, `pod_demand`, `quota_fits_task`. `CheckedConfig.workloads` holds a sum that no longer knows which container lacks a value.
- `crates/narsor-admin/src/cluster/fake.rs`: `FakeContract` drives the `doctor` tests. It has quotas but answers no LimitRanges, and its Deployments have no container names.
- `deploy/helm/narsor-gateway/templates/deployment.yaml`: the nil-safe read of a value that an older release does not have.
- `tests/integration/deploy_manifests.rs`: checks of the files under `deploy/` without Helm, part of CI.
- `deploy/kind/smoke-charts.sh`: the operator-run chart test.

### External References

Behavior of Kubernetes that the check follows:

- The API server copies a container's limit to a missing request before admission. The template of a Deployment keeps the missing request, so `doctor` must do the copy.
- The `LimitRange` admission then fills what is still missing: `default` to limits, `defaultRequest` to requests, in containers and init containers.
- The API server fills `default` and `defaultRequest` of a stored `LimitRange` from its other fields, so `doctor` can read the two fields as they are.
- The quota admission checks each container and each init container for each compute key of a quota. `cpu` means `requests.cpu` and `memory` means `requests.memory`.

---

## Key Technical Decisions

- **Keep the Pod specs in `CheckedConfig`, not their sum.** LimitRanges are known only when the outcome is checked.
- **Order of filling: own value, then own limit (for a request), then the first LimitRange default of type `Container`.** This is the order of Kubernetes.
- **The chart template has its own fallback for `catalog`.** `helm upgrade --reuse-values`, which `docs/operations/instance-chart.md` documents, does not bring new chart defaults. Without a fallback the template fails or renders no resources. The fallback fills each missing field. A test in CI compares it with `values.yaml`; the smoke test compares the two renderings.
- **A value that is present but not readable is not missing.** It counts as zero, as today.

---

## Open Questions

### Resolved During Planning

- Exact values: see Assumptions.
- Headroom for the gateway: yes. The default strategy starts the new Pod before it stops the old one.

### Deferred to Implementation

- Confirmation on kind that the released chart fails as described (first step of U3). The quota admission acts on the Pod object, so no Narsor image is necessary. `helm` is not installed on the development machine; a downloaded binary is enough.

---

## Implementation Units

### U1. Resources in the chart and the profile

**Goal:** Every container of the instance has the four values with the `rancher-kyverno` profile.

**Requirements:** R1-R5, R13, AE1

**Dependencies:** None

**Files:**
- Modify: `deploy/helm/narsor-instance/values.yaml`
- Modify: `deploy/helm/narsor-instance/templates/server.yaml`
- Modify: `deploy/site-profiles/rancher-kyverno/admin.yaml`
- Test: `tests/integration/deploy_manifests.rs`

**Approach:** Add `server.catalogInit.resources` and read it nil-safe with the fallback. Add the two CPU limits to the profile; Helm merges them with the chart's other values. Correct the comment that says Rancher sets a `LimitRange`.

**Test scenarios:**
- Covers AE1. The chart values merged with the profile's `values` give the server, the controller and `catalog` all four values.
- `catalog` does not exceed the server for any value that the server sets, with the chart defaults and with the profile.
- The server, the controller and the profile's largest task fit into 2 CPU and 2 GiB, for requests and for limits.
- The fallback of the template equals `server.catalogInit.resources` of `values.yaml`.

**Verification:** The rendered chart has the values with the profile, with the defaults and without the `catalogInit` key.

### U2. Missing values and init containers in `quota-fits-task`

**Goal:** The check reports what the quota admission would refuse.

**Requirements:** R6-R10, AE2-AE7

**Dependencies:** None

**Files:**
- Modify: `crates/narsor-admin/src/commands/doctor.rs`
- Modify: `crates/narsor-admin/src/cluster/fake.rs`
- Test: `crates/narsor-admin/src/commands/tests.rs`, `crates/narsor-admin/src/commands/doctor.rs`

**Approach:** Read each container into four optional values, fill them from the LimitRanges, collect the missing ones that a quota constrains, then compute the demand of each Pod as the larger of the container sum and the largest init container. The fake gets LimitRanges and a way to set the resources of the server's containers, and its Deployments get names and an init container in the chart's shape.

**Execution note:** Write the failing `doctor` tests first.

**Test scenarios:**
- Covers AE2. Quota on `limits.cpu`, server without a CPU limit: not delivered; the message names `narsor-server`, `server`, `limits.cpu`.
- Covers AE3. The same with only `catalog` without the limit: the message names the container `catalog` and not the container `server`.
- Covers AE4. The same with a LimitRange default: delivered when the demand fits; not delivered with the quota's name when it does not.
- Covers AE5. Quota on `requests.cpu`, a CPU limit and no request: not missing, and the limit counts in the demand.
- Covers AE6. A small init container does not change the demand; a large one is the demand.
- Covers AE7. Quota on requests only: a missing limit is not reported.

**Verification:** The existing `doctor` and `instance add` tests pass without changed assertions.

### U3. Smoke test in a namespace with a quota and no LimitRange

**Goal:** A person can prove on kind that the three Deployments start.

**Requirements:** R1, R4, R5, R12, second success criterion

**Dependencies:** U1

**Files:**
- Modify: `deploy/kind/smoke-charts.sh`

**Approach:** Add a namespace with the four-value quota of 2 CPU and 2 GiB and install an instance with the `values` of the `rancher-kyverno` profile, read from the profile file. Before the fix, confirm on kind that the quota refuses the server Pod of the released chart. The development OIDC container (`server.extraContainers`) needs its own values: 50m / 64Mi requests, 100m / 128Mi limits. Create the bootstrap enrollment Secret before the chart, because a controller without a code exits. Give the gateway a namespace with the same kind of quota and the documented CPU limit. Wait for the three rollouts and check that the controller holds without a restart. Compare the rendering with and without `server.catalogInit`.

**Test expectation:** none -- the script is the test.

**Verification:** The script passes on kind, or the report says which part did not run.

### U4. Documentation

**Goal:** An operator installs into such a namespace from the documentation only.

**Requirements:** R11, R12

**Dependencies:** U1, U2

**Files:**
- Modify: `docs/install/kubernetes.md` (step 6, step 7 and "Fit the tasks into the quota")
- Modify: `docs/operations/cluster-contract.md`, `docs/operations/narsor-admin.md`
- Modify: `docs/operations/instance-chart.md`, `docs/operations/gateway.md`
- Modify: `docs/operations/updates.md`, `deploy/site-profiles/README.md`

**Approach:** Describe the rule of Kubernetes once, in the cluster contract, and link to it. State the gateway values and the room for two Pods. In the updates page, say that `doctor` can now report an instance that it reported as delivered before, and that an existing profile copy needs the CPU limits.

**Test expectation:** none -- documentation.

**Verification:** The values in the documentation match the chart and the profile; links resolve.

### U5. A rerun of `instance add` applies a corrected `admin.yaml`

**Goal:** The configuration that `instance add` checks is the one it starts.

**Requirements:** first success criterion; R7

**Dependencies:** U2

**Files:**
- Modify: `crates/narsor-admin/src/commands/add.rs`
- Modify: `docs/operations/narsor-admin.md`, `docs/install/kubernetes.md`
- Test: `crates/narsor-admin/src/commands/tests.rs`

**Approach:** Today a rerun checks a new rendering of `admin.yaml`, skips the install of a deployed release and then releases the hold with the old values. When the release is deployed and still held, run the install step again: it keeps the Namespace and the Secrets. A release that is not held stays unchanged.

**Test scenarios:**
- The first add is held because a quota constrains `limits.cpu` and the server has no limit. After the limit is added to the admin values, the rerun succeeds and the release has the limit.
- An add on a running instance changes nothing (existing test).

**Verification:** The existing rerun tests pass.

---

## System-Wide Impact

- **Error propagation:** `quota-fits-task` is a function outcome. A missing value holds `instance add` at 0 replicas and cannot be accepted. This is correct: the Pod would not start.
- **Upgrade:** `narsor-admin upgrade` renders from `admin.yaml` without old values, so instances get the `catalog` resources. It does not run `doctor`. The CPU limits of the server and the controller arrive only with an updated copy of the profile (U4).
- **Unchanged invariants:** outcome names, exit codes, the LimitRange `max` check and the message of a quota that is too small.

---

## Risks & Dependencies

| Risk | Mitigation |
|------|------------|
| 128Mi is too small for `catalog` | It copies ConfigMap and Secret files, each at most 1 MiB, with `sh` and `cp`. The value can be changed. |
| A CPU limit slows the server in the profile | Only the profile sets it, and the comment says when to raise it. |
| The values in the template and in `values.yaml` drift apart | A test in CI compares them. |

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-16-quota-without-limitrange-requirements.md](../brainstorms/2026-12-16-quota-without-limitrange-requirements.md)
- Kubernetes: [Resource quotas](https://kubernetes.io/docs/concepts/policy/resource-quotas/), [Limit ranges](https://kubernetes.io/docs/concepts/policy/limit-range/)
