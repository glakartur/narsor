---
date: 2026-12-16
topic: doctor-probe-pod-without-impersonation
---

# Check the Cluster Contract When Impersonation Is Refused

## Summary

When the cluster refuses impersonation and `admin.yaml` permits it, `narsor-admin doctor` and `instance add` run the three controller checks from a short-lived probe Pod in the instance namespace. An acceptance covers only the state that the operator saw: an accepted `unverified` outcome does not cover a later `not delivered`. The documentation describes the Rancher limit and the new setting.

---

## Problem Frame

`narsor-admin` checks `no-privileged-pods`, `no-host-path` and `controller-protected` with requests that impersonate the `narsor-controller` service account. An administrator who reaches the cluster through Rancher as a Project Owner gets this answer to each request:

```text
Error from server (Forbidden): not allowed to impersonate service account
```

`kubectl auth can-i impersonate serviceaccounts/narsor-controller` answers `yes` for the same person. The public Rancher source explains the difference: the Rancher proxy returns this message, and it checks the `impersonate` right in the Rancher management cluster, not in the cluster that holds the namespace. A Project Owner has the right only in the second one. The message is in Rancher v2.10.0, v2.11.0 and v2.12.0, and not in v2.8.0 and v2.9.0.

The effects:

- `instance add` holds the instance at 0 replicas although the Kyverno policy works.
- The operator must use `--accept` for three outcomes of every instance. The registry records only a name and a time, so a check that could not run looks the same as missing protection.
- After the acceptance, `narsor-admin` does not stop when the protection really goes away.
- The installation guide says that a Project Owner has all the necessary rights.

The operator proved by hand that the same checks work without impersonation. A Pod with the `narsor-controller` service account sent server-side dry-run requests: the control Pod was accepted, and Kyverno denied the three forbidden requests.

---

## Key Flow

- F1. Check with a probe Pod
  - **Trigger:** `doctor` or `instance add` reaches the three controller checks.
  - **Steps:** `narsor-admin` tries impersonation. The cluster refuses it. `narsor-admin` reads the setting, says that it creates a Pod, creates it, reads the answers and deletes it.
  - **Outcome:** Each outcome has a finding based on the answers, and no probe Pod remains.
  - **Failure path:** If the setting is off, or the Pod cannot start or answer, the outcomes are `unverified` with the reason.
  - **Covered by:** R1-R11

---

## Requirements

**When the probe Pod is used**

- R1. `doctor` and `instance add` try impersonation first. They use a probe Pod only when the cluster refuses the impersonation itself.
- R2. A setting in `admin.yaml` permits the probe Pod for all instances. It is off by default. There is no command-line option.
- R3. When impersonation is refused and the setting is off, the three outcomes are `unverified`, nothing is created, and the message names the setting.
- R4. Before `narsor-admin` creates the probe Pod, it prints that it creates a Pod, its name and its namespace.

**The probe Pod**

- R5. The probe Pod runs in the instance namespace as the `narsor-controller` service account and sends only server-side dry-run requests and reads. It never changes a cluster object.
- R6. The probe Pod is not privileged, has no `hostPath` volume or host namespaces, runs as non-root, and has requests and limits for CPU and memory.
- R7. The probe Pod uses a digest-pinned image of the release that the instance runs or installs. The operator does not supply an image.
- R8. `narsor-admin` deletes the probe Pod after success, after an error and after a timeout. If the deletion fails, it says so and names the Pod.
- R9. The probe Pod has its own time limit, so it stops when `narsor-admin` is killed. The next run that uses a probe Pod for the instance removes a Pod that remained.

**Findings**

- R10. The probe Pod runs the same checks with the same rules as impersonation. `delivered` needs an accepted control request, where the check has one, and a denial of the forbidden request by admission. An accepted forbidden request is `not delivered`. A refusal for another reason is `unverified`.
- R11. When the probe Pod is refused, does not start, or does not answer in time, the three outcomes are `unverified` with the reason, for example a quota that does not admit the Pod.

**Acceptances**

- R12. The registry records, for each accepted outcome, whether it was `not delivered` or `unverified` at the time of acceptance.
- R13. An acceptance of `unverified` covers only `unverified`. An acceptance of `not delivered` covers both states.
- R14. An acceptance without a recorded state, from 0.60.0 or earlier, counts as an acceptance of `unverified`.
- R15. `doctor`, `instance add` and `instance list` show the accepted state. The message that stops a command separates `not delivered` outcomes from `unverified` ones.

**Documentation**

- R16. The installation guide, the cluster contract and the `narsor-admin` reference describe the Rancher limit, why `kubectl auth can-i` does not show it, the setting, and what the probe Pod does. They no longer say that a Project Owner always has the necessary rights or that `doctor` never creates an object.
- R17. The `rancher-kyverno` profile shows the setting.
- R18. The update guide warns that `doctor` can fail after the update for an outcome that is `not delivered` and was accepted earlier, and gives the command that accepts it again.

---

## Acceptance Examples

- AE1. **Covers R1, R2, R10.** Given refused impersonation, the setting on and a working Kyverno policy, when `instance add` runs without `--accept`, the three outcomes are `delivered` and the instance starts.
- AE2. **Covers R10.** Given the same cluster without the Kyverno policy, the three outcomes are `not delivered`.
- AE3. **Covers R3.** Given refused impersonation and the setting off, when `doctor` runs, the three outcomes are `unverified`, the message names the setting, and no Pod is created.
- AE4. **Covers R1.** Given working impersonation and the setting on, when `doctor` runs, no Pod is created and the result is the same as today.
- AE5. **Covers R8, R11.** Given a probe Pod that does not answer in time, when the timeout ends, the Pod is deleted and the three outcomes are `unverified`.
- AE6. **Covers R10, R11.** Given a quota that refuses the probe Pod or the control request, the outcomes that depend on it are `unverified` and the message contains the quota refusal.
- AE7. **Covers R13.** Given `no-host-path` accepted as `unverified`, when `doctor` finds `not delivered`, it exits non-zero and names the outcome.
- AE8. **Covers R14.** Given an acceptance from 0.60.0, an `unverified` outcome passes and a `not delivered` outcome stops the command until it is accepted again.
- AE9. **Covers R9.** Given a probe Pod that remained after `narsor-admin` was killed, when the next check with a probe Pod ends, no probe Pod remains.

---

## Success Criteria

- A Project Owner behind Rancher installs an instance with a working Kyverno policy and no `--accept`.
- When the policy is removed later, the next `doctor` run fails, also for an instance that used the workaround.
- `ce-plan` can start without a new decision on consent, the meaning of an acceptance, or old registry entries.

---

## Scope Boundaries

- Acceptances in `admin.yaml` that all instances share are a separate task. The probe Pod removes the main reason to repeat `--accept`.
- `narsor-admin` does not change Rancher settings and does not use a service-account token through the Rancher proxy.
- No new outcomes, and no change to what the existing outcomes require.
- `upgrade` does not start to check the contract.

---

## Key Decisions

- **A setting, not an option:** the cause applies to the whole cluster, so one decision covers the fleet. The setting keeps the consent explicit, because `doctor` creates nothing today.
- **Impersonation stays first:** clusters that permit it see no change and no Pod.
- **A Pod, not a token from the administrator's machine:** Rancher refuses service-account tokens unless its administrator enables `ClusterProxyConfig`, which a Project Owner cannot rely on.
- **An acceptance covers what the operator saw:** otherwise an acceptance of a check that could not run hides a later loss of protection.
- **Old acceptances count as `unverified`:** this is the safer reading. The cost is a possible new failure after the update.

---

## Dependencies / Assumptions

- The administrator can create, read and delete Pods and read their output in the instance namespace. The documented rights include Pods.
- The Rancher findings come from its public source, not from a test on the reporter's cluster. The Rancher version there is not known.
- The probe Pod uses namespace quota. During `instance add` the server and the controller are at 0 replicas, which leaves room. On a running instance with a small quota, the checks can be `unverified`.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R2][Technical] The name of the setting and its place in `admin.yaml`.
- [Affects R5, R7][Technical] The image and the program that send the requests. The manual test used the server image, which contains `curl`.
- [Affects R6][Technical] The size of the probe Pod, its labels, and whether the controller ignores a Pod that it did not create.
- [Affects R1][Technical] How to recognize a refusal of impersonation, from Rancher and from the Kubernetes API server.
- [Affects R12, R14][Technical] The registry format, and what an older `narsor-admin` does with a new entry.
- [Affects R10][Needs research] Confirm the result on a Rancher cluster. A kind cluster can refuse impersonation by RBAC, but it does not have the Rancher proxy.
