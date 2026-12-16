---
date: 2026-12-16
topic: quota-without-limitrange
---

# Run in a Namespace with a Quota and No LimitRange

## Summary

An instance and the gateway start in a namespace that has a `ResourceQuota` for CPU and memory but no `LimitRange`. `quota-fits-task` reports a container that lacks a value the quota requires, and names it. The documentation describes this kind of cluster.

---

## Problem Frame

Some Rancher projects give a namespace a `ResourceQuota` on `requests.cpu`, `requests.memory`, `limits.cpu` and `limits.memory`, but no `LimitRange`. A project owner cannot create one. Kubernetes then refuses every Pod in which a container, init containers included, lacks one of these values.

In 0.60.0 the instance does not meet this rule:

- The `catalog` init container of the server has no resources, and the chart has no value to set them.
- The server, the controller and the gateway have no CPU limit by default, and the `rancher-kyverno` example profile does not add one.
- `quota-fits-task` reads only the regular containers and counts a missing value as zero. It can report `delivered` for an instance whose server Pod the quota refuses.

Task Pods are not affected: the controller sets the resources of all their containers.

The current workaround is a local change of the chart, repeated at every chart update. The problem was found by reading the chart and the code; it has not been reproduced on a cluster.

---

## Requirements

**Charts and profile**

- R1. The `catalog` init container has default requests and limits for CPU and memory.
- R2. An operator can change these values through the instance chart's values (for example `server.catalogInit.resources`).
- R3. The default requests and limits of `catalog` do not exceed those of the server in the chart defaults and in the `rancher-kyverno` profile, so `catalog` adds nothing to the quota use of the server Pod.
- R4. The `rancher-kyverno` profile sets CPU limits for the server and the controller.
- R5. With the `rancher-kyverno` profile, the requests and the limits of the server, the controller and the largest task fit together into a quota of 2 CPU and 2 GiB.

**The `quota-fits-task` check**

- R6. The demand of a Pod is, for each resource, the larger of the sum of its containers and its largest init container.
- R7. When a quota constrains a value that a container or an init container of the server or the controller lacks, and nothing fills it, the outcome is `not delivered`. The message names the Deployment, the container and the missing field.
- R8. A missing value counts as filled when the namespace's `LimitRange` supplies a default for it, or when it is a request and the container has the matching limit (Kubernetes copies the limit to the request).
- R9. Filled values count in the demand that is compared with the quota.
- R10. A value that no quota of the namespace constrains is not required.

**Documentation**

- R11. The installation guide and the cluster contract describe a quota without a `LimitRange`: what Kubernetes requires, which values to set and what `quota-fits-task` reports.
- R12. The documentation gives a CPU limit for the gateway for a system namespace with such a quota.
- R13. The `rancher-kyverno` profile no longer says that Rancher always sets a `LimitRange`.

---

## Acceptance Examples

- AE1. **Covers R1, R4.** Given the `rancher-kyverno` profile values, when the instance chart is rendered, every container and init container has CPU and memory requests and limits.
- AE2. **Covers R7.** Given a quota on `limits.cpu`, no `LimitRange` and a server container without a CPU limit, when `doctor` runs, `quota-fits-task` is `not delivered` and the message names `narsor-server`, `server` and `limits.cpu`.
- AE3. **Covers R7.** Given the same namespace and only the `catalog` init container without a CPU limit, when `doctor` runs, `quota-fits-task` is `not delivered` and the message names `catalog`.
- AE4. **Covers R8, R9.** Given the same missing limit and a `LimitRange` with a default CPU limit, when `doctor` runs, the default fills the value and counts in the demand. The outcome is `delivered` if the demand fits, and `not delivered` with the too-small quota if it does not.
- AE5. **Covers R8.** Given a quota on `requests.cpu` and a container with a CPU limit but no CPU request, when `doctor` runs, the request counts as equal to the limit and is not reported as missing.
- AE6. **Covers R6.** Given an init container that is smaller than the sum of the containers, the demand does not change. Given a larger one, its value is the demand.
- AE7. **Covers R10.** Given a quota only on requests and containers without a CPU limit, when `doctor` runs, the missing limit is not reported.

---

## Success Criteria

- An operator installs an instance and the gateway into such a namespace with the profile and the documented values, without a local chart change.
- The kind smoke test of the charts proves that the server, the controller and the gateway start in a namespace with the four-value quota and no `LimitRange`. A person runs it; it is not part of CI.
- The `doctor` tests cover a missing limit in a container, a missing limit in an init container and a value filled by a `LimitRange`.
- `ce-plan` can start without a new decision on defaults or on the meaning of a missing value.

---

## Scope Boundaries

- No default CPU limit for the server, the controller or the gateway in the charts.
- `doctor` does not check the gateway or its namespace.
- `doctor` does not count what other Pods in the namespace already use.
- No change to the resources of task Pods.
- Narsor does not create a `LimitRange` for the `rancher-kyverno` profile.

---

## Key Decisions

- **CPU limits in the profile, not in the chart defaults:** a default limit would throttle installations that have no such quota. Only `catalog`, a short copy step, gets limits by default.
- **The check follows Kubernetes defaulting:** it reports only what the cluster would refuse, so a request copied from a limit is not an error.
- **`LimitRange` defaults count in the demand:** Kubernetes charges them to the quota. As a result, `doctor` can report a too-small quota on an instance that it reports as `delivered` today.

---

## Dependencies / Assumptions

- The largest task of the profile uses 1 CPU and 512 MiB. This leaves 1 CPU for the limits of the server and the controller together. The memory limits already fit: 1024 + 256 + 512 = 1792 MiB.
- The smoke test needs `helm` 3.14 or later, `kind`, `kubectl` and `docker`.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R1, R4, R12][Technical] The exact CPU and memory values for `catalog`, the server, the controller and the gateway.
- [Affects R12][Technical] The gateway Deployment sets no update strategy, so an update can run two gateway Pods for a short time. Decide whether the documentation must ask for quota headroom.
- [Affects R7][Needs research] Confirm on kind that 0.60.0 fails as described before the fix.
