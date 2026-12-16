---
title: "feat: Check the cluster contract from a probe Pod when impersonation is refused"
type: feat
status: completed
date: 2026-12-16
origin: docs/brainstorms/2026-12-16-doctor-probe-pod-without-impersonation-requirements.md
---

# feat: Check the cluster contract from a probe Pod when impersonation is refused

## Summary

`narsor-admin` puts one seam between the rules of the three controller checks and the source of the answers. The first source impersonates the controller, as today. The second source is a short-lived Pod that runs a fixed `curl` script in the server image of the release. The registry stores the accepted state next to the time, and one function decides whether an acceptance covers a finding.

---

## Problem Frame

The Rancher proxy refuses impersonation for a Project Owner, so three hardening outcomes cannot be verified there through impersonation. Operators accept them, and the acceptance then also hides a real loss of protection (see origin).

---

## Assumptions

*This plan was authored without synchronous user confirmation. The items below are agent inferences that should be reviewed.*

- **Setting:** `allow_probe_pod: true` at the top level of `admin.yaml`, default `false`.
- **Time limit:** 180 seconds for `narsor-admin` to wait, and the same `activeDeadlineSeconds` on the Pod. The first use on a node can include an image pull.
- **Size:** requests 50m CPU / 32Mi, limits 100m CPU / 64Mi. The `rancher-kyverno` profile leaves 250m CPU and 256Mi next to the server, the controller and the largest task.
- **Two simultaneous checks of one instance:** the second removes the Pod of the first, and the first reports `unverified`. R9 and AE9 need the removal of every remaining probe Pod, so this is accepted.
- **An acceptance that already covers the finding stays as it is**, also when `--accept` names the outcome again. Otherwise a repeated command would make a `not delivered` acceptance narrower.
- **`--accept` keeps its form.** It accepts the state that this run finds, and the report names the state. When it makes an `unverified` acceptance wider, `instance add` prints a notice.
- **An unknown recorded state** (from a later release) counts as `unverified`, the narrowest state.

---

## Requirements

R1-R18 of the origin document apply unchanged and keep their IDs:

- R1-R3: source selection and the setting (U3)
- R4-R9, R11: the probe Pod and its lifecycle (U2, U3)
- R10: one set of rules for both sources (U2, U3)
- R12-R15: acceptances (U1)
- R16-R18: documentation (U5)

**Origin flows:** F1 (check with a probe Pod)
**Origin acceptance examples:** AE1-AE6, AE9 (U3), AE7, AE8 (U1)

---

## Scope Boundaries

- No acceptances in `admin.yaml` that all instances share.
- No change to Rancher settings, and no service-account token through the Rancher proxy.
- No new outcomes, and no change to what the existing outcomes require.
- `upgrade` does not check the contract.
- The probe Pod does not get a label of the controller to pass a NetworkPolicy. When a policy blocks its way to the API server, the outcomes are `unverified` with that reason.

### Deferred to Follow-Up Work

- A test on a real Rancher cluster: a person with access must do it. The kind test covers the refusal by RBAC.

---

## Context & Research

### Relevant Code and Patterns

- `crates/narsor-admin/src/commands/doctor.rs`: `post_install`, `host_access`, `controller_protected`, `denial`, `refused_by_admission`, `verdict`, `print_report`.
- `crates/narsor-admin/src/task_pod.rs`: the control Pod and its forbidden variants.
- `crates/narsor-admin/src/cluster.rs`, `cluster/cli.rs`, `cluster/fake.rs`: the boundary to `kubectl` and its in-memory fake. `rollout_status` is the pattern for a wait behind the boundary.
- `crates/narsor-admin/src/cluster/cli.rs`: `registry_entries` reads the acceptances as outcome → time. A value of another type makes today's reader drop the whole list.
- `dist/images/Dockerfile`: the server image has `sh`, `curl`, `jq` and coreutils, as uid 65532. The controller image has no HTTP client.
- `crates/narsor-controller/src/kubernetes/watch.rs`: the controller watches only `app.kubernetes.io/managed-by=narsor`.

### Institutional Learnings

- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`: use a non-empty fixture that the old code wrote.
- `docs/solutions/architecture-patterns/auto-resume-policy-for-lost-workloads-2026-10-11.md`: "cannot tell" is not evidence; prove ownership before a cleanup.
- `docs/solutions/design-patterns/offer-and-consumer-must-share-one-predicate-comment-after-loss-2026-11-22.md`: one predicate for "this acceptance covers this finding".

---

## Key Technical Decisions

- **Server image and a shell script, not a new subcommand.** `doctor` must work for instances that run an earlier release. Their server images already have the tools; a new subcommand would be absent.
- **The image comes from the Helm release values** (`images.server`), not from the Deployment. The instance owner can change the Deployment, but not the release in the system namespace. The existing digest check applies to it.
- **The Pod sends all four requests, and `narsor-admin` applies the rules afterwards.** The script has no rules. It prints the HTTP status and the unchanged message of each answer, so `refused_by_admission` decides for both sources.
- **No `can-i` in the Pod.** The API server authorizes a dry-run as a real request. An RBAC refusal of the control is already `unverified`.
- **`dryRun=All` is a constant part of each URL that can write**, and the requests are a fixed list. The DELETE has no body: the API server ignores the URL options of a DELETE with a body. The service account can really create Pods and delete the PVC, so this is a property of the program, not a barrier. A test runs the script against a substitute `curl` and checks every request.
- **The refusal is recognized once, on the first impersonated call.** The text is `not allowed to impersonate` (Rancher) or `cannot impersonate` (Kubernetes API server). Each other error keeps today's result and creates no Pod.
- **Cleanup.** Before the create, one delete by the label `narsor.dev/doctor-probe: "true"` removes remaining Pods. After every create attempt, one delete by the name of this run's Pod follows, so it cannot remove the Pod of another run. Both have a time limit of 30 seconds. If the first delete fails, no Pod is created and the outcomes are `unverified`; if the last one fails, a warning names the Pod and the findings stay.
- **The result is not proof against the instance owner.** A person who can change Pods in the namespace can alter the probe Pod or its output. The same person can remove a namespaced policy after any check. The documentation says this.
- **The registry value becomes an object with time and state.** An older `narsor-admin` reads such a list as "accepts nothing", so it stops instead of hiding a loss. A second annotation was rejected: an older version can leave it stale. A suffix in the time text was rejected: an older version would then let the acceptance cover both states.

---

## Open Questions

### Resolved During Planning

- Name and place of the setting, image, program, size, labels, refusal texts, registry format: see the decisions and assumptions above.
- Does the controller ignore the Pod? Yes. It watches a label that the probe Pod does not have.
- Does a Kyverno rule for the controller refuse the probe Pod itself? No. The administrator creates the Pod; the rules act on requests of the `narsor-controller` service account.

### Deferred to Implementation

- The exact wording of the messages.
- Confirmation on Rancher (see Deferred to Follow-Up Work).

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for review, not implementation specification. The implementing agent should treat it as context, not code to reproduce.*

```mermaid
flowchart TD
    start["post-install checks"] --> cani{"first impersonated call<br/>(can-i create pods)"}
    cani -- "answer or other error" --> imp["source: impersonation<br/>(as today)"]
    cani -- "impersonation refused" --> set{"allow_probe_pod?"}
    set -- "no" --> unv["3 outcomes unverified,<br/>names the setting"]
    set -- "yes" --> img["image from the release values"]
    img --> clean["delete remaining probe Pods<br/>by label"]
    clean --> say["print Pod name and namespace"]
    say --> run["create, wait, read the log"]
    run --> del["delete by name;<br/>warn when it fails"]
    del --> src["source: answers of the Pod"]
    run -. "no answers: reason" .-> unv2["3 outcomes unverified"]
    imp --> rules["one set of rules"]
    src --> rules
```

| Acceptance \ finding | `unverified` | `not delivered` |
| --- | --- | --- |
| none | stops | stops |
| `unverified`, or no recorded state | passes | stops |
| `not delivered` | passes | passes |

---

## Implementation Units

### U1. Acceptances record the accepted state

**Goal:** An acceptance covers only the state that the operator saw.

**Requirements:** R12-R15, AE7, AE8

**Dependencies:** None

**Files:**
- Modify: `crates/narsor-admin/src/cluster.rs`
- Modify: `crates/narsor-admin/src/cluster/cli.rs` (with its tests)
- Modify: `crates/narsor-admin/src/commands/doctor.rs`
- Modify: `crates/narsor-admin/src/commands/add.rs`
- Modify: `crates/narsor-admin/src/commands/list.rs`
- Test: `crates/narsor-admin/src/commands/tests.rs`

**Approach:**
- A registry acceptance holds a time and a state. The reader takes the old text value and the new object; a value it cannot read drops only that outcome.
- `verdict` gets the earlier acceptances and the outcomes of `--accept`. It returns the blocking outcomes with their state and the acceptances to record.
- The stop message lists `not delivered` and `unverified` outcomes in separate groups.
- A run that stops records nothing, so its report shows only the recorded acceptances, and the stop message asks for all `--accept` options in one command.
- An acceptance of an outcome that is now `delivered` is dropped by `instance add`, as today.
- The report names the accepted state, also when the acceptance does not cover the finding. `instance list` shows `outcome:state`.

**Patterns to follow:** `registry_entries` and its test in `cluster/cli.rs`.

**Test scenarios:**
- Happy path: the 0.60.0 annotation `{"no-privileged-pods":"2026-12-12T10:00:00Z"}` reads as `unverified` with its time; a new entry survives write and read.
- Covers AE7, AE8. Table over acceptance and finding as in the matrix above: exit state and named outcome.
- Edge case: `--accept` for a finding that an earlier acceptance covers keeps the earlier state and time; a wider acceptance records the new state and time.
- Happy path: `instance list` and the report show the state; the stop message separates both groups.

**Verification:** An `unverified` acceptance never lets a `not delivered` finding pass, in `doctor` and in `instance add`.

### U2. The probe Pod: manifest, script and answers

**Goal:** A Pod manifest and a parser that turn four requests into four answers.

**Requirements:** R5-R7, R9, R10

**Dependencies:** None

**Files:**
- Create: `crates/narsor-admin/src/probe_pod.rs`
- Create: `crates/narsor-admin/src/probe_pod.sh`
- Modify: `crates/narsor-admin/src/lib.rs`
- Modify: `crates/narsor-admin/src/images.rs` (share the digest check)
- Test: `crates/narsor-admin/src/probe_pod.rs`

**Approach:**
- The Pod: `narsor-controller` service account, the restricted security context, read-only root file system, one container with requests and limits, `restartPolicy: Never`, the time limit, a short termination period, and the labels `part-of`, `created-by` and the probe label. It has no `managed-by: narsor` and no `app.kubernetes.io/name`.
- The manifests of the control and the variants reach the script as environment values.
- The script reads the mounted token, gives it to `curl` on stdin and never prints it. Each request has a limit of 10 seconds. It tries again for about 30 seconds while the API server is not reachable, because the network rules of a new Pod can take seconds.
- One output line for each request: name, HTTP status, encoded answer. The parser reads the message of the Kubernetes `Status`. A missing or unreadable line is an error for that request, not an answer.

**Test scenarios:**
- Happy path: the script with a substitute `curl` sends exactly four requests; every one has `dryRun=All`, the DELETE has no body, and the token is in no argument and not in the output.
- Integration: the output of the script with status 201 and 403 answers parses into accepted and refused with the unchanged message.
- Error path: no connection gives the reason; a cut output gives an error for the missing answers.
- Security: the manifest has the required fields of R6 and does not match the selectors of task Pods.

**Verification:** The script and the parser agree without a cluster, and no path sends a request without dry-run.

### U3. Select the source and run the probe Pod

**Goal:** `doctor` and `instance add` use the probe Pod when impersonation is refused and the setting permits it.

**Requirements:** R1-R4, R8-R11, F1, AE1-AE6, AE9

**Dependencies:** U1, U2

**Files:**
- Modify: `crates/narsor-admin/src/config.rs`
- Modify: `crates/narsor-admin/src/cluster.rs`, `crates/narsor-admin/src/cluster/cli.rs`, `crates/narsor-admin/src/cluster/fake.rs`
- Modify: `crates/narsor-admin/src/commands/doctor.rs`, `crates/narsor-admin/src/commands/add.rs`, `crates/narsor-admin/src/commands/remove.rs`
- Modify: `crates/narsor-admin/src/main.rs` (only passes the configuration to `doctor`; no new option)
- Test: `crates/narsor-admin/src/commands/tests.rs`

**Approach:**
- The boundary gets three calls: create a Pod, wait for its end and return its log, delete Pods by label or name. The wait returns the reason of a Pod that does not end (not scheduled, image not pulled, time limit).
- The log has a size limit.
- `instance remove` in the `existing` mode also deletes remaining probe Pods by label: the time limit does not stop a Pod that no node accepted.
- The fake cluster answers the probe Pod with the same admission rules as an impersonated request, so both sources are compared on one contract.
- The state PVC check and the order of the rules stay as they are.

**Test scenarios:**
- Covers AE1, AE2. Refused impersonation, setting on: with the policy the three outcomes are `delivered` and the instance starts; without it they are `not delivered`.
- Covers AE3. Setting off: `unverified`, the message names `allow_probe_pod`, no Pod is created.
- Covers AE4. Working impersonation, setting on: no Pod is created.
- Covers AE5. The Pod does not end: it is deleted, the outcomes are `unverified` with the reason.
- Covers AE6. A quota refuses the Pod, and a quota refuses the control: the outcomes are `unverified` and the message has the quota text.
- Covers AE9. A remaining Pod is gone after the next check.
- Error path: the first delete fails: no Pod is created, `unverified`. The last delete fails: a warning names the Pod and the findings stay.
- Edge case: another error of the first call (connection lost) creates no Pod.

**Verification:** After each of these runs no probe Pod remains in the fake cluster, except where the deletion fails.

### U4. Kind smoke test

**Goal:** The probe Pod works against a real API server and real admission rules.

**Requirements:** R1, R5, R8, R10

**Dependencies:** U3

**Files:**
- Modify: `tests/kind/narsor-admin.sh`
- Modify: `docs/dev/building-and-testing.md`

**Approach:** Add a kubeconfig user with the administrator's rights but without `impersonate`. Run `doctor` as this user with the setting off and on, then without the admission bindings. The test is manual, as today.

**Test scenarios:**
- Integration: setting off gives three `unverified` outcomes; setting on gives three `delivered` outcomes and no remaining Pod; without the bindings the outcomes are `not delivered`, and the state PVC still exists.

**Verification:** The script passes on a kind cluster, or the report says that it was not run.

### U5. Documentation and profile

**Goal:** An operator behind Rancher finds the limit, the setting and the effect of the update.

**Requirements:** R16-R18

**Dependencies:** U1, U3

**Files:**
- Modify: `docs/install/kubernetes.md`, `docs/operations/cluster-contract.md`, `docs/operations/narsor-admin.md`, `docs/operations/updates.md`
- Modify: `docs/dev/architecture.md` (D95), `docs/dev/components.md`
- Modify: `deploy/site-profiles/rancher-kyverno/admin.yaml`, `deploy/site-profiles/README.md`
- Test: `crates/narsor-admin/src/config.rs` (the profile loads with the setting)

**Approach:**
- R16: explain why `kubectl auth can-i` answers `yes`, name the setting, and describe the probe Pod.
- R18: `doctor` can fail after the update for an outcome that is `not delivered` and was accepted earlier. This always applies to an accepted `task-egress-limited` without a NetworkPolicy. Give the `--accept` command, and say that the instance must be awake.
- Say that the Rancher finding comes from its public source and is not tested on a Rancher cluster.
- The update guide also says: an older `narsor-admin` refuses an `admin.yaml` with the new setting and reads new acceptances as none, so update every copy first.
- Say that the limit "dry-run only" is a property of the program.

**Test scenarios:**
- Happy path: the `rancher-kyverno` profile loads with the setting on, and the `vanilla` profile with the setting off.

**Verification:** No page says that a Project Owner always has the rights, or that `doctor` never creates an object.

---

## System-Wide Impact

- **Interaction graph:** the gateway reads only `data` of the registry, so the new annotation format does not affect it. The controller does not see the probe Pod.
- **Error propagation:** every failure of the probe becomes an `unverified` reason. Only a failure to write to the terminal stops the command before the create.
- **State lifecycle risks:** after a kill, the time limit stops a Pod that runs. A Pod that no node accepted waits until the next probe or `instance remove` deletes it.
- **Unchanged invariants:** outcomes, exit codes and messages with working impersonation, apart from the accepted state.

---

## Risks & Dependencies

| Risk | Mitigation |
|------|------------|
| A request without dry-run deletes the state PVC | Constant URLs; a test of every request of the script; the kind test checks that the PVC still exists |
| A NetworkPolicy or a small quota blocks the Pod | `unverified` with the reason, never `delivered` |
| Rancher changes its text | The outcomes are `unverified` as today, and no Pod is created |
| `doctor` fails after the update for an instance with an old acceptance of a `not delivered` outcome | Intended; the update guide gives the command |

---

## Documentation / Operational Notes

- Rollback to an earlier `narsor-admin`: remove the setting, and accept the outcomes again where necessary.

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-16-doctor-probe-pod-without-impersonation-requirements.md](../brainstorms/2026-12-16-doctor-probe-pod-without-impersonation-requirements.md)
- Related decisions: D94, D95, D96 in `docs/dev/architecture.md`
- Related PR: #224
