# Cluster contract

Narsor ships only its own namespaced objects: the server, the controller,
their service accounts, Roles, RoleBindings, ConfigMaps, Services, state
PVCs and the NetworkPolicies of the server's listeners. Everything a
cluster must add around them is listed here as a requirement on the
instance namespace. The cluster delivers each requirement with its own
components (an admission engine, a CSI driver, a network plugin, platform
quotas); Narsor does not care which.

```mermaid
flowchart TB
    subgraph narsor["Narsor ships: namespaced objects of the instance"]
        direction LR
        n1["narsor-server<br/>+ state PVC"]
        n2["narsor-controller<br/>+ ServiceAccount, Role"]
        n3["NetworkPolicies of<br/>the server's listeners"]
    end
    subgraph cluster["The cluster delivers: the contract"]
        direction LR
        c1["task StorageClass<br/>reclaimPolicy: Delete"]
        c2["quota that admits<br/>the largest task"]
        c3["admission rules: no privileged<br/>Pods, no hostPath, controller<br/>cannot delete itself, only its<br/>own ConfigMaps"]
        c4["task egress<br/>NetworkPolicy"]
    end
    doctor["narsor-admin doctor<br/>tries the forbidden thing,<br/>expects a refusal"]
    narsor -- "relies on" --> cluster
    doctor -. "checks outcomes" .-> cluster
    profile["site profile<br/>admin.yaml + manifests/"] -- "delivers the<br/>namespaced part" --> cluster
    class n1,n2,n3 narsor
    class c1,c2,c3,c4 ext
    class doctor focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

`narsor-admin doctor` checks every requirement as an outcome, not as a
mechanism: it does not look for a policy object, it tries the forbidden
thing and expects a refusal. The [example site profiles](../../deploy/site-profiles/README.md)
show two ways to deliver the contract. For the commands (`instance add`,
`--accept`, `doctor <user>`), see
[`narsor-admin` reference](narsor-admin.md#narsor-admin-doctor-user).

## Requirements and outcomes

| Requirement | Class | `doctor` outcome | Delivered when |
| --- | --- | --- | --- |
| Task storage deletes its data with its claim | function | `task-storage-deletes` | the task StorageClass exists and has `reclaimPolicy: Delete` (or no `reclaimPolicy`, which defaults to `Delete`) |
| Resource limits admit a task | function | `quota-fits-task` | the namespace has no quota, or every container of the server and the controller has the values its ResourceQuotas constrain, the ResourceQuotas admit the server, the controller and the largest task together, and its LimitRanges admit the largest task |
| Task Pods cannot run privileged | hardening | `no-privileged-pods` | a server-side dry-run, as the controller's service account, of the unchanged task Pod is accepted and of a privileged task Pod is denied by admission |
| Task Pods cannot mount the host's file system | hardening | `no-host-path` | a dry-run, as the controller, of the unchanged task Pod is accepted and of a task Pod with a `hostPath` volume is denied by admission |
| Only `egress-init` adds a capability | hardening | `capabilities-only-in-egress-init` | a dry-run, as the controller, of the unchanged task Pod is accepted and of a task Pod with `NET_ADMIN` in the runner container is denied by admission |
| A required egress filter cannot be left out | hardening | `egress-filter-required-enforced` | the instance has `taskEgress.required: true`, and a dry-run, as the controller, of a task Pod without the egress filter is denied by admission. Not applicable when the instance does not require the filter |
| The controller cannot delete its own Pod or state PVC | hardening | `controller-protected` | a dry-run delete, as the controller, of the existing state PVC `narsor-controller-state` is denied by admission |
| Task egress is limited | hardening | `task-egress-limited` | a NetworkPolicy with `Egress` in its `policyTypes` selects task Pods by their labels |
| The owner cannot change the site egress policy | hardening | `site-egress-protected` | a dry-run delete of the NetworkPolicy `narsor-site-task-egress`, as each subject of `owner.kubeSubjects`, is denied by admission |

**Function** outcomes are needed for Narsor to work correctly. When one is
not delivered, `narsor-admin instance add` stops and exits non-zero, and
the operator cannot accept it. `task-storage-deletes` stops the install
before anything is written; every other outcome is checked after the
chart is installed with the server and the controller at 0 replicas, and
the instance stays at 0 replicas.

**Hardening** outcomes limit what a compromised task or controller can do.
When one is not delivered, `instance add` holds the instance at 0 replicas
and continues only after the operator accepts that outcome by name
(`--accept <outcome>`). The
acceptance is recorded in the instance registry, with the state that the
operator accepted, and shown by `doctor` and `instance list`.

An outcome `doctor` cannot verify is reported as `unverified` with the
reason, and stops the command as an outcome that is not delivered does.
That happens when `doctor` cannot read an object it needs, cannot ask as
the controller (see
[When the cluster refuses impersonation](#when-the-cluster-refuses-impersonation)),
the controller's Role does not allow the request, the unchanged control Pod is refused too,
the state PVC does not exist, or a forbidden request is refused by
something other than admission.

An acceptance covers only the state that the operator saw:

| Accepted as | The outcome is now `unverified` | The outcome is now `not delivered` |
| --- | --- | --- |
| `unverified` | passes | stops the command |
| `not delivered` | passes | passes |

An acceptance that 0.60.0 or an earlier release recorded has no state. It
counts as accepted as `unverified`.

## The requirements in detail

### Task storage deletes its data (`task-storage-deletes`)

Archiving a task deletes its PVC; the data must go with it. The task
StorageClass (`task_storage_class` in `admin.yaml`) must therefore have
`reclaimPolicy: Delete`. Narsor does not check this at runtime. `doctor`
reads the StorageClass that `backend.yaml` names (`storage_class`), which
needs the `get` right on StorageClasses. A StorageClass that does not exist
is not delivered. `doctor` checks this outcome before `instance add`
writes anything.

Recommended, not checked by `doctor`: an admission rule that the controller
creates task PVCs only in the task StorageClass, only under Narsor's names
(`narsor-…-storage`), and without `dataSource`, `dataSourceRef` or
`volumeName`, so a compromised controller cannot copy or bind another
volume.

### Resource limits admit a task (`quota-fits-task`)

A namespace quota is optional. When one exists, it must admit the server,
the controller and the largest task together; otherwise tasks fail at
start with a quota error. The largest task is `max_task_resources` of the
controller's `backend.yaml`, else its `default_task_resources`
(`backend.maxResources` and `backend.defaultResources` of the instance
chart). A task is limited to its size, never above that. Its request is
the request of `default_task_resources` capped at that size, else the size
(see [Pod resources](instance-chart.md#pod-resources)).

`doctor` adds the requests and the limits of the `narsor-server` and
`narsor-controller` Deployments to the largest task. The demand of a Pod is,
for each value, the larger of the sum of its containers and its largest init
container. `doctor` compares the sums with every ResourceQuota's `cpu`,
`requests.cpu`, `limits.cpu`, `memory`, `requests.memory` and
`limits.memory`. A LimitRange whose `max` for a
`Container` or a `Pod` is below the largest task is not delivered too.
Other quota keys, the scopes of a quota, and what other Pods in the
namespace already use, are not checked. `doctor` does not count the
automation workers, the readers or more than one task. For the minimum
quota of `N` parallel tasks, see
[The Pods of an instance](instance-chart.md#the-pods-of-an-instance).

#### A quota without a LimitRange

Some platforms, for example some Rancher projects, set a ResourceQuota on
`requests.cpu`, `requests.memory`, `limits.cpu` and `limits.memory` but no
LimitRange. Kubernetes then refuses every Pod in which a container or an
init container lacks one of the values that the quota constrains. Kubernetes
fills a missing value before it checks the quota:

1. A missing request becomes the limit of the same container.
2. A value that is still missing becomes the default of a LimitRange of the
   namespace, when there is one.

`doctor` fills the values in the same way and counts them in the demand. A
value that stays missing makes the outcome `not delivered`. The message
names the Deployment, the container and the field:

```text
not delivered: a ResourceQuota requires values that are not set and that no
LimitRange supplies: narsor-server container server: limits.cpu,
narsor-controller container controller: limits.cpu; set them in the values
of the instance chart
```

The chart sets no CPU limit for the server and the controller, because a
limit slows an instance that has no such quota. In a namespace with a quota
on `limits.cpu` and no LimitRange, set these values in `values` of
`admin.yaml`, as the `rancher-kyverno` profile does:

| Value | `rancher-kyverno` profile |
| --- | --- |
| `server.resources.limits.cpu` | `500m` |
| `controller.resources.limits.cpu` | `250m` |

The init container `observer-secrets` of the server has all four values by default
(`server.secretsInit.resources`). Each container in
`server.extraContainers` needs its own values. The controller sets the
values of all task Pods.

`doctor` does not check the gateway. For a quota in the system namespace,
see [The gateway in a namespace with a quota](gateway.md#the-gateway-in-a-namespace-with-a-quota).

### Task Pods cannot gain host access (`no-privileged-pods`, `no-host-path`)

The controller may create Pods, and creating a Pod is a way to reach the
node. An admission rule that acts on requests from the namespace's
`narsor-controller` service account must refuse privileged containers and
`hostPath` volumes.

`doctor` first asks whether the controller's Role allows creating Pods
(`kubectl auth can-i --as`). It then dry-runs, as the controller, the task
Pod the controller generates (its labels, service account, security
contexts, the largest task's resources, and a `projected` volume with the
ConfigMap of a component) as the control. Only when the
control is accepted does it dry-run each forbidden variant, changed only
in the forbidden field. A variant counts as denied only when admission
refuses it: a webhook (`denied the request`), a ValidatingAdmissionPolicy
(`denied request`) or Pod Security (`violates PodSecurity`). A refusal by
RBAC, a quota, a missing object or schema validation leaves the outcome
unverified. An accepted variant is not delivered.

A rule that refuses `projected` volumes with a ConfigMap refuses the control
too, and both outcomes are unverified with `the unchanged task Pod was refused
too: …`. Do not accept this: tasks with component files could not start. Permit
the volume type, with the names `narsor-component-*` only.

Recommended, not checked by `doctor`: refuse the rest of the shape the
controller never generates (host namespaces, host ports, privilege
escalation, added capabilities, a service account other than
`narsor-task`, a mounted service-account token, images not pinned by
digest, `envFrom` and `valueFrom` other than the runner's agent arguments,
volumes other than `emptyDir`, the task's own PVC, Secrets, and `projected`
volumes with Secrets or ConfigMaps named `narsor-component-*`). The example
below has these rules.

### The controller cannot delete itself (`controller-protected`)

The controller deletes task Pods and task PVCs when it archives a task. An
admission rule must keep that right away from every other Pod and PVC, in
particular the controller's own Pod and state PVC. The rule checks the
old object's `narsor.dev/component` label: `workload` or `reader` for Pods,
`storage` for PVCs, and `automation-worker` only for the Pod
`narsor-automation-worker`. The controller has no `update` or `patch` right, so it
cannot relabel an object before deleting it.

The same rule must limit the ConfigMaps that the controller deletes (see
[The controller makes only its own ConfigMaps](#the-controller-makes-only-its-own-configmaps)).

`doctor` proves the rule through the state PVC `narsor-controller-state`:
during the install the controller Pod does not exist yet (0 replicas). One
rule over both kinds, as in the example, covers the Pod too. The dry-run
delete runs only against the existing state PVC, and only when the
controller's Role allows deleting PVCs; otherwise the outcome is
unverified. A delete denied by admission is delivered; an accepted delete
is not delivered.

### The controller makes only its own ConfigMaps

Recommended, not checked by `doctor`. The controller keeps the files and
`start` scripts of the components in immutable ConfigMaps (see
[User-owned objects](instance-chart.md#user-owned-objects)). Its Role has
these rights on ConfigMaps, and Kubernetes cannot limit them to a name prefix
or a label:

| Right | What the controller uses it for | What an admission rule must limit |
| --- | --- | --- |
| `create` | the ConfigMap of a component | the name `narsor-component-*`, the labels `app.kubernetes.io/managed-by: narsor` and `narsor.dev/component: component-files`, and `immutable: true` |
| `delete` | a ConfigMap that no active version and no Pod uses | the same name and labels, on the old object |
| `list` | its own ConfigMaps, by label | nothing: admission does not see a read |

Without these rules, a compromised controller can create any ConfigMap in the
namespace and delete any, also `narsor-controller-config`. With them, this
stays possible:

- it can read every ConfigMap of the namespace. Put no secret in a ConfigMap;
- it can create a `narsor-component-*` ConfigMap with any content, and delete
  its own ones. A Pod checks the files only against the list in the same
  ConfigMap.

### The controller makes only Secrets of the type `Opaque`

Recommended, not checked by `doctor`. The controller creates a Secret with the
credential of each launch. Its Role has also `patch` on the task Secret and on
`narsor-observer-secrets`, by name (see
[The right to write secrets](instance-chart.md#the-right-to-write-secrets)),
and no other right on Secrets. A patch arrives as `UPDATE`, so the rule
covers it.
Kubernetes writes a token of the named service account into a Secret of the
type `kubernetes.io/service-account-token`. Without a rule, a compromised
controller can create such a Secret for any service account of the namespace,
and read the token in a task Pod. The rule permits only the type `Opaque`.

A task Pod can still mount every Secret of the namespace that no other rule
protects, because the owner chooses the names of the task Secrets. Put no
other secret into this namespace.

### Task egress is limited (`task-egress-limited`)

The [egress filter](task-egress.md) limits task egress by host name. This
NetworkPolicy is the outer limit: it works at the network level and the
task cannot change it.

Task Pods should reach only the server's internal port, DNS and the
internet without private ranges, link-local (cloud metadata), loopback,
"this network" and multicast. Open the Git hosts and other internal
services tasks need with extra allow rules. The example profiles carry
this NetworkPolicy.

`doctor` checks only that such a NetworkPolicy exists: one with `Egress`
in its `policyTypes` (or, without `policyTypes`, with an `egress` section)
whose `podSelector` selects task Pods by their labels
(`app.kubernetes.io/managed-by: narsor`, `narsor.dev/component: workload`).
A NetworkPolicy without `Egress` in its `policyTypes` limits only
ingress. Whether the
network plugin enforces it cannot be seen from the namespace: confirm that
with the platform administrator, or test it as
[Install on Kubernetes](../install/kubernetes.md#do-networkpolicies-work) shows.

### Task Pods and the egress filter (`capabilities-only-in-egress-init`, `egress-filter-required-enforced`)

Every task Pod can carry the [egress filter](task-egress.md). The init
container `egress-init` needs `NET_ADMIN` and runs as root. Admission must
keep that power in that one container:

- only the init container `egress-init` may add a capability, and only
  `NET_ADMIN`; every container drops `ALL`;
- only `egress-init` may run as root;
- only the container `egress-filter` mounts the allowlist ConfigMap
  `narsor-task-egress-allowlist`, so the task container has no copy of
  the list;
- when `taskEgress.required` is true, a task Pod without the filter is
  refused.

`doctor` dry-runs, as the controller, the unchanged task Pod (the control)
and a variant with `NET_ADMIN` in the runner container
(`capabilities-only-in-egress-init`). When the instance requires the
filter, it also dry-runs a task Pod without the filter
(`egress-filter-required-enforced`). Without `taskEgress.required` the second
outcome is `not applicable`. The example below has the rules. A namespace
with Pod Security `baseline` or `restricted` refuses `NET_ADMIN`: exempt
the controller's service account, not the namespace (see
[What the cluster must deliver](task-egress.md#what-the-cluster-must-deliver)).

### The owner cannot change the site egress policy (`site-egress-protected`)

The NetworkPolicy `narsor-site-task-egress` is the outer limit of task
egress. The owner has the right to edit NetworkPolicies, so admission must
refuse the owner's change and delete of it. The same holds for the
Kyverno policy and the ConfigMaps `narsor-cluster-contract` and
`narsor-task-egress`. Only the platform administrators change them.
NetworkPolicies add up, so this does not stop the owner from adding a
NetworkPolicy that allows more egress to the task Pods (see
[Limits](task-egress.md#limits)).

`doctor` dry-runs a delete of `narsor-site-task-egress` as each subject of
`owner.kubeSubjects` (user, group or service account). It needs the right to
impersonate these subjects; a probe Pod cannot send this request. Without
the right the outcome is unverified. An accepted delete is not delivered.

## Optional: separate instance and task namespaces

Narsor runs the server, the controller and the task Pods in one namespace.
Splitting task Pods into a namespace of their own limits what a broken
admission rule exposes (the controller's ConfigMaps and the server's
listeners). Narsor does not require it.

## The rights `doctor` needs

`doctor` runs with the installer's own rights (see
[The rights of the platform administrator](../install/kubernetes.md#4-the-rights-of-the-platform-administrator)):

- `get` on StorageClasses, for `task-storage-deletes`;
- `impersonate` on the subjects of the owner (`owner.kubeSubjects`), for
  `site-egress-protected`;
- `impersonate` on the namespace's `narsor-controller` service account,
  for the dry-runs. The built-in `admin` and `edit` roles grant it in their
  namespace.

Without them the affected outcomes are unverified.

### When the cluster refuses impersonation

The Rancher proxy can refuse the impersonation, although your role in the
namespace grants it:

```text
Error from server (Forbidden): not allowed to impersonate service account
```

The Rancher proxy checks the `impersonate` right in the Rancher management
cluster, not in the cluster that holds the namespace. A Project Owner has
the right only in the second one. `kubectl auth can-i impersonate
serviceaccounts/narsor-controller` asks the second cluster, so it answers
`yes` and does not show the problem. This comes from the public source of
Rancher: v2.10.0, v2.11.0 and v2.12.0 have this check, v2.8.0 and v2.9.0 do
not. It is not tested on a Rancher cluster.

Without impersonation, `no-privileged-pods`, `no-host-path`,
`capabilities-only-in-egress-init`, `egress-filter-required-enforced` and
`controller-protected` are unverified. To check them, set
`allow_probe_pod: true` in `admin.yaml`. `doctor` and `instance add` then
create a probe Pod in the instance namespace, but only when the cluster
refuses the impersonation itself. The probe Pod:

- runs as the `narsor-controller` service account and sends the same
  dry-run requests as `doctor` does with impersonation. The same rules
  decide the outcomes;
- uses the server image of the instance's release, pinned by digest;
- runs as non-root, without privileges, volumes of the host or host
  namespaces. It requests 50m CPU and 32Mi of memory and is limited to 100m
  and 64Mi. These values count against the namespace quota;
- stops after 180 seconds at the latest. `narsor-admin` deletes it after the
  check, also when the check fails. When `narsor-admin` is killed, the next
  check with a probe Pod deletes the one that remained.

When the Pod is refused, does not start or does not answer in time, the
outcomes that use the probe Pod are unverified with the reason. It needs the right to create,
read and delete Pods and to read `pods/log`, and a way to the API server: a
NetworkPolicy that denies all egress in the namespace also stops the probe
Pod.

Two limits of this check:

- The service account has the real rights of the controller. The program in
  the Pod sends only dry-run requests; no right prevents other requests.
- A person who can change Pods in the instance namespace can change the probe
  Pod or its answers. The result shows what the cluster does, but it is no
  proof against the instance's own administrators.

## Example: ValidatingAdmissionPolicies

A platform administrator installs these policies once per cluster
(Kubernetes 1.30+). Replace `narsor-delete` with your task StorageClass.
Only `narsor-task-pods` takes a parameter: the ConfigMap
`narsor-task-egress` of the Pod's namespace, which the narsor-instance
chart renders. It pins the `egress-init` image and says whether the egress
filter is required. Without it, the binding refuses every Pod of the
namespace (`parameterNotFoundAction: Deny`), the controller's own Pods
included. Protect this ConfigMap from the namespace owner.

The bindings select the namespaces labelled
`narsor.dev/policy: enforce`; the [vanilla site profile](../../deploy/site-profiles/vanilla/admin.yaml)
makes `narsor-admin` set that label on each instance namespace it creates.
Each policy acts only on requests from that namespace's
`narsor-controller` service account, so the Deployment controller and the
namespace owner still create the controller Pod and its state PVC.

```yaml
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicy
metadata:
  name: narsor-task-pods
spec:
  failurePolicy: Fail
  matchConstraints:
    resourceRules:
      - apiGroups: [""]
        apiVersions: ["v1"]
        operations: ["CREATE", "UPDATE"]
        resources: ["pods", "pods/ephemeralcontainers"]
  paramKind:
    apiVersion: v1
    kind: ConfigMap
  matchConditions:
    - name: controller-created-pods
      expression: >-
        request.userInfo.username ==
        'system:serviceaccount:' + request.namespace + ':narsor-controller'
  variables:
    - name: initContainers
      expression: "has(object.spec.initContainers) ? object.spec.initContainers : []"
    - name: containers
      expression: "object.spec.containers + variables.initContainers"
    - name: volumes
      expression: "has(object.spec.volumes) ? object.spec.volumes : []"
    - name: allContainers
      expression: >-
        variables.containers +
        (has(object.spec.ephemeralContainers) ? object.spec.ephemeralContainers : [])
    - name: egressInit
      expression: "variables.initContainers.filter(c, c.name == 'egress-init')"
    # The data of the ConfigMap narsor-task-egress.
    - name: initImage
      expression: >-
        params != null && has(params.data) && 'initImage' in params.data ?
        params.data['initImage'] : ''
    # Only "false" turns the rule off: a missing key counts as required.
    - name: egressRequired
      expression: >-
        !(params != null && has(params.data) && 'required' in params.data &&
        params.data['required'] == 'false')
  validations:
    - expression: "object.spec.serviceAccountName == 'narsor-task'"
      message: "task Pods must run as the zero-RBAC workload service account"
    - expression: >-
        has(object.spec.automountServiceAccountToken) &&
        object.spec.automountServiceAccountToken == false
      message: "task Pods must not mount a service-account token"
    - expression: >-
        !(has(object.spec.hostNetwork) && object.spec.hostNetwork) &&
        !(has(object.spec.hostPID) && object.spec.hostPID) &&
        !(has(object.spec.hostIPC) && object.spec.hostIPC)
      message: "host namespaces are not allowed"
    - expression: "object.spec.restartPolicy == 'Never'"
      message: "task Pods never restart on their own"
    - expression: "!has(object.spec.ephemeralContainers)"
      message: "ephemeral containers are not allowed"
    - expression: >-
        has(object.metadata.labels) &&
        'app.kubernetes.io/managed-by' in object.metadata.labels &&
        object.metadata.labels['app.kubernetes.io/managed-by'] == 'narsor' &&
        'narsor.dev/component' in object.metadata.labels &&
        object.metadata.labels['narsor.dev/component'] in ['workload', 'reader', 'automation-worker']
      message: "the controller's Pods carry app.kubernetes.io/managed-by: narsor and narsor.dev/component workload, reader or automation-worker (the egress NetworkPolicy selects task Pods by these labels)"
    - expression: >-
        (object.metadata.labels['narsor.dev/component'] == 'automation-worker') ==
        (object.metadata.name == 'narsor-automation-worker' ||
        object.metadata.name.matches('^narsor-automation-worker-set-.+-w$'))
      message: "only the Pods narsor-automation-worker and narsor-automation-worker-set-<prefix>-w are automation workers"
    # Its own storage, or a reader of one, would carry the secrets on.
    - expression: >-
        object.metadata.name != 'narsor-automation-worker-reader' &&
        ((object.metadata.name != 'narsor-automation-worker' &&
        !object.metadata.name.matches('^narsor-automation-worker-set-.+-w$')) ||
        variables.volumes.all(v, !has(v.persistentVolumeClaim)))
      message: "the automation worker has no task storage and no reader"
    - expression: >-
        object.metadata.name == 'narsor-automation-worker' ||
        object.metadata.name.matches('^narsor-automation-worker-set-.+-w$') ||
        variables.volumes.all(v,
        (!has(v.secret) || !has(v.secret.secretName) ||
        (v.secret.secretName != 'narsor-observer-secrets' &&
        !v.secret.secretName.startsWith('narsor-automation-worker-launch-') &&
        !v.secret.secretName.matches('^narsor-automation-worker-set-.+-w-launch-'))) &&
        (!has(v.projected) || !has(v.projected.sources) ||
        v.projected.sources.all(s, !has(s.secret) || !has(s.secret.name) ||
        (s.secret.name != 'narsor-observer-secrets' &&
        !s.secret.name.startsWith('narsor-automation-worker-launch-') &&
        !s.secret.name.matches('^narsor-automation-worker-set-.+-w-launch-')))))
      message: "only the automation worker mounts the automations' secrets and its own credential"
    - expression: >-
        has(object.spec.securityContext) &&
        has(object.spec.securityContext.runAsNonRoot) &&
        object.spec.securityContext.runAsNonRoot == true
      message: "task Pods run as non-root"
    - expression: "variables.containers.all(c, c.image.matches('@sha256:[0-9a-f]{64}$'))"
      message: "every image must be pinned by digest"
    - expression: >-
        variables.containers.all(c, !has(c.securityContext) ||
        !has(c.securityContext.privileged) || c.securityContext.privileged == false)
      message: "privileged containers are not allowed"
    - expression: >-
        variables.containers.all(c, has(c.securityContext) &&
        has(c.securityContext.allowPrivilegeEscalation) &&
        c.securityContext.allowPrivilegeEscalation == false)
      message: "allowPrivilegeEscalation must be false"
    - expression: >-
        variables.containers.all(c, has(c.securityContext) &&
        has(c.securityContext.capabilities) &&
        has(c.securityContext.capabilities.drop) &&
        'ALL' in c.securityContext.capabilities.drop)
      message: "containers must drop ALL capabilities"
    # The task egress filter: egress-init sets the task's egress rules as
    # root with NET_ADMIN, then ends.
    - expression: >-
        variables.containers.all(c, !has(c.securityContext) ||
        !has(c.securityContext.capabilities) ||
        !has(c.securityContext.capabilities.add) ||
        size(c.securityContext.capabilities.add) == 0 ||
        (variables.initContainers.exists(i, i.name == c.name) && c.name == 'egress-init' &&
        c.securityContext.capabilities.add.all(a, a == 'NET_ADMIN')))
      message: "only the init container egress-init may add a capability, and only NET_ADMIN"
    - expression: >-
        variables.containers.all(c, !has(c.securityContext) ||
        (variables.initContainers.exists(i, i.name == c.name) && c.name == 'egress-init') ||
        ((!has(c.securityContext.runAsNonRoot) || c.securityContext.runAsNonRoot) &&
        (!has(c.securityContext.runAsUser) || c.securityContext.runAsUser != 0)))
      message: "only the init container egress-init may run as root"
    - expression: >-
        variables.egressInit.all(c, variables.initImage != '' &&
        c.image == variables.initImage)
      message: "egress-init runs the image initImage of the ConfigMap narsor-task-egress"
    # The image has a shell: egress-init runs only its own command.
    - expression: >-
        variables.egressInit.all(c, has(c.command) &&
        c.command == ['/opt/narsor/bin/narsor-egress-filter', 'init'] && !has(c.args))
      message: "egress-init runs exactly /opt/narsor/bin/narsor-egress-filter init, without args"
    # No other field may choose what egress-init runs: no volume mount can
    # shadow the binary, no env can preload a library, and no sidecar hook
    # or probe can start a shell.
    - expression: >-
        variables.egressInit.all(c, !has(c.volumeMounts) && !has(c.volumeDevices) &&
        !has(c.env) && !has(c.envFrom) && !has(c.workingDir) && !has(c.restartPolicy) &&
        !has(c.lifecycle) && !has(c.startupProbe) && !has(c.livenessProbe) &&
        !has(c.readinessProbe))
      message: "egress-init sets no volumeMounts, volumeDevices, env, envFrom, workingDir, restartPolicy, lifecycle or probes"
    - expression: >-
        request.operation != 'CREATE' || !variables.egressRequired ||
        !has(object.metadata.labels) ||
        !('narsor.dev/component' in object.metadata.labels) ||
        !(object.metadata.labels['narsor.dev/component'] in ['workload', 'reader']) ||
        (size(variables.egressInit) == 1 &&
        variables.initContainers.exists(c, c.name == 'egress-filter' &&
        has(c.restartPolicy) && c.restartPolicy == 'Always'))
      message: "the task egress filter is required in this namespace: a task Pod has the init containers egress-init and egress-filter (with restartPolicy Always)"
    - expression: >-
        variables.containers.all(c, !has(c.ports) || c.ports.all(p, !has(p.hostPort)))
      message: "host ports are not allowed"
    # The Pod Security baseline checks of seccomp, AppArmor, procMount,
    # sysctls and SELinux, for the Pod and every container.
    - expression: >-
        !has(object.spec.securityContext) ||
        ((!has(object.spec.securityContext.seccompProfile) ||
        object.spec.securityContext.seccompProfile.type in ['RuntimeDefault', 'Localhost']) &&
        (!has(object.spec.securityContext.appArmorProfile) ||
        object.spec.securityContext.appArmorProfile.type in ['RuntimeDefault', 'Localhost']))
      message: "the Pod's seccomp and AppArmor profiles may not be Unconfined"
    - expression: >-
        variables.allContainers.all(c, !has(c.securityContext) ||
        ((!has(c.securityContext.seccompProfile) ||
        c.securityContext.seccompProfile.type in ['RuntimeDefault', 'Localhost']) &&
        (!has(c.securityContext.appArmorProfile) ||
        c.securityContext.appArmorProfile.type in ['RuntimeDefault', 'Localhost'])))
      message: "a container's seccomp and AppArmor profiles may not be Unconfined"
    - expression: >-
        !has(object.metadata.annotations) ||
        object.metadata.annotations.all(k,
        !k.startsWith('container.apparmor.security.beta.kubernetes.io/') ||
        object.metadata.annotations[k] == 'runtime/default' ||
        object.metadata.annotations[k].startsWith('localhost/'))
      message: "the AppArmor annotations may not be unconfined"
    - expression: >-
        variables.allContainers.all(c, !has(c.securityContext) ||
        !has(c.securityContext.procMount) || c.securityContext.procMount == 'Default')
      message: "procMount must be Default"
    - expression: >-
        !has(object.spec.securityContext) || !has(object.spec.securityContext.sysctls) ||
        size(object.spec.securityContext.sysctls) == 0
      message: "task Pods set no sysctls"
    - expression: >-
        (!has(object.spec.securityContext) ||
        !has(object.spec.securityContext.seLinuxOptions) ||
        (!has(object.spec.securityContext.seLinuxOptions.user) &&
        !has(object.spec.securityContext.seLinuxOptions.role) &&
        (!has(object.spec.securityContext.seLinuxOptions.type) ||
        object.spec.securityContext.seLinuxOptions.type in
        ['container_t', 'container_init_t', 'container_kvm_t', 'container_engine_t']))) &&
        variables.allContainers.all(c, !has(c.securityContext) ||
        !has(c.securityContext.seLinuxOptions) ||
        (!has(c.securityContext.seLinuxOptions.user) &&
        !has(c.securityContext.seLinuxOptions.role) &&
        (!has(c.securityContext.seLinuxOptions.type) ||
        c.securityContext.seLinuxOptions.type in
        ['container_t', 'container_init_t', 'container_kvm_t', 'container_engine_t'])))
      message: "SELinux options may set no user or role and only the Pod Security baseline types"
    - expression: >-
        variables.containers.all(c, !has(c.envFrom) &&
        (!has(c.env) || c.env.all(e, !has(e.valueFrom) ||
        (e.name == 'NARSOR_RUNNER__AGENT_ARGS' &&
        has(e.valueFrom.configMapKeyRef) &&
        e.valueFrom.configMapKeyRef.name == 'narsor-controller-config' &&
        e.valueFrom.configMapKeyRef.key == 'NARSOR_RUNNER__AGENT_ARGS' &&
        has(e.valueFrom.configMapKeyRef.optional) &&
        e.valueFrom.configMapKeyRef.optional))))
      message: "only NARSOR_RUNNER__AGENT_ARGS from the controller ConfigMap may reach a task via env"
    - expression: >-
        variables.volumes.all(v, !has(v.hostPath) &&
        (has(v.emptyDir) || has(v.persistentVolumeClaim) || has(v.secret) || has(v.projected)))
      message: "only emptyDir, the task's PVC, Secret and projected volumes"
    - expression: >-
        variables.volumes.all(v, !has(v.projected) || !has(v.projected.sources) ||
        v.projected.sources.all(s, has(s.secret) ||
        (has(s.configMap) && has(s.configMap.name) &&
        (s.configMap.name.startsWith('narsor-component-') ||
        s.configMap.name == 'narsor-task-egress-allowlist'))))
      message: "a projected volume holds only Secrets, the ConfigMaps of component files (narsor-component-*) and the task egress allowlist (narsor-task-egress-allowlist)"
    - expression: >-
        variables.volumes.all(v, !has(v.projected) || !has(v.projected.sources) ||
        !v.projected.sources.exists(s, has(s.configMap) && has(s.configMap.name) &&
        s.configMap.name == 'narsor-task-egress-allowlist') ||
        (object.spec.containers + variables.initContainers.filter(c, c.name != 'egress-filter')).all(c,
        !has(c.volumeMounts) || c.volumeMounts.all(m, m.name != v.name)))
      message: "only the init container egress-filter mounts the task egress allowlist"
    - expression: >-
        variables.volumes.all(v, !has(v.persistentVolumeClaim) ||
        (object.metadata.name.endsWith('-reader') ?
        (v.persistentVolumeClaim.claimName ==
        object.metadata.name.substring(0, size(object.metadata.name) - 7) + '-storage' &&
        has(v.persistentVolumeClaim.readOnly) && v.persistentVolumeClaim.readOnly == true) :
        v.persistentVolumeClaim.claimName == object.metadata.name + '-storage'))
      message: "a task Pod mounts only its own task storage; a reader Pod (-reader) mounts it read-only"
---
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicyBinding
metadata:
  name: narsor-task-pods
spec:
  policyName: narsor-task-pods
  validationActions: [Deny]
  # The ConfigMap of the Pod's namespace (no namespace here).
  paramRef:
    name: narsor-task-egress
    parameterNotFoundAction: Deny
  matchResources:
    namespaceSelector:
      matchLabels:
        narsor.dev/policy: enforce
---
# Task storage: only the task StorageClass (its reclaimPolicy: Delete makes
# archive destroy the data), only Narsor's names, and never a copy of, or a
# binding to, another volume. CREATE only: the volume binder later updates
# spec.volumeName.
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicy
metadata:
  name: narsor-task-storage
spec:
  failurePolicy: Fail
  matchConstraints:
    resourceRules:
      - apiGroups: [""]
        apiVersions: ["v1"]
        operations: ["CREATE"]
        resources: ["persistentvolumeclaims"]
  matchConditions:
    - name: controller-created-pvcs
      expression: >-
        request.userInfo.username ==
        'system:serviceaccount:' + request.namespace + ':narsor-controller'
  validations:
    - expression: >-
        has(object.spec.storageClassName) &&
        object.spec.storageClassName == 'narsor-delete'
      message: "task storage uses the task StorageClass"
    - expression: >-
        object.metadata.name.startsWith('narsor-') && object.metadata.name.endsWith('-storage')
      message: "task storage carries a Narsor name"
    - expression: >-
        !has(object.spec.dataSource) && !has(object.spec.dataSourceRef) &&
        !has(object.spec.volumeName)
      message: "task storage starts empty and binds no pre-existing volume"
---
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicyBinding
metadata:
  name: narsor-task-storage
spec:
  policyName: narsor-task-storage
  validationActions: [Deny]
  matchResources:
    namespaceSelector:
      matchLabels:
        narsor.dev/policy: enforce
---
# The controller creates only the credentials of a launch, and patches one
# key of the task Secret or of narsor-observer-secrets (a patch arrives as
# UPDATE, with the patched Secret as the object). Another type of Secret
# would give it the token of any service account of the namespace.
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicy
metadata:
  name: narsor-launch-secrets
spec:
  failurePolicy: Fail
  matchConstraints:
    resourceRules:
      - apiGroups: [""]
        apiVersions: ["v1"]
        operations: ["CREATE", "UPDATE"]
        resources: ["secrets"]
  matchConditions:
    - name: controller-created-secrets
      expression: >-
        request.userInfo.username ==
        'system:serviceaccount:' + request.namespace + ':narsor-controller'
  validations:
    - expression: "has(object.type) && object.type == 'Opaque'"
      message: "the controller creates and patches only Secrets of the type Opaque"
---
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicyBinding
metadata:
  name: narsor-launch-secrets
spec:
  policyName: narsor-launch-secrets
  validationActions: [Deny]
  matchResources:
    namespaceSelector:
      matchLabels:
        narsor.dev/policy: enforce
---
# The files of the components and the task egress allowlist: the only
# ConfigMaps the controller makes. RBAC cannot limit a create to a name
# prefix or a label.
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicy
metadata:
  name: narsor-component-files
spec:
  failurePolicy: Fail
  matchConstraints:
    resourceRules:
      - apiGroups: [""]
        apiVersions: ["v1"]
        operations: ["CREATE", "UPDATE"]
        resources: ["configmaps"]
  matchConditions:
    - name: controller-created-config-maps
      expression: >-
        request.userInfo.username ==
        'system:serviceaccount:' + request.namespace + ':narsor-controller'
  variables:
    - name: allowlist
      expression: "object.metadata.name == 'narsor-task-egress-allowlist'"
  validations:
    - expression: "object.metadata.name.startsWith('narsor-component-') || variables.allowlist"
      message: "the controller creates only the ConfigMaps of component files (narsor-component-*) and the task egress allowlist (narsor-task-egress-allowlist)"
    - expression: >-
        has(object.metadata.labels) &&
        'app.kubernetes.io/managed-by' in object.metadata.labels &&
        object.metadata.labels['app.kubernetes.io/managed-by'] == 'narsor' &&
        'narsor.dev/component' in object.metadata.labels &&
        object.metadata.labels['narsor.dev/component'] ==
        (variables.allowlist ? 'task-egress-allowlist' : 'component-files')
      message: "a ConfigMap of the controller carries app.kubernetes.io/managed-by: narsor and narsor.dev/component: component-files (task-egress-allowlist for the task egress allowlist)"
    - expression: "variables.allowlist || (has(object.immutable) && object.immutable == true)"
      message: "a ConfigMap of component files is immutable"
---
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicyBinding
metadata:
  name: narsor-component-files
spec:
  policyName: narsor-component-files
  validationActions: [Deny]
  matchResources:
    namespaceSelector:
      matchLabels:
        narsor.dev/policy: enforce
---
# The controller needs delete to archive task Pods and PVCs, and to remove
# the ConfigMaps of component files. This guard keeps that right away from
# the controller's own state PVC and Pod and from every other ConfigMap. The
# old object is checked, and the controller has no update or patch right,
# so it cannot relabel a control-plane object before it deletes it.
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicy
metadata:
  name: narsor-controller-delete-guard
spec:
  failurePolicy: Fail
  matchConstraints:
    resourceRules:
      - apiGroups: [""]
        apiVersions: ["v1"]
        operations: ["DELETE"]
        resources: ["pods", "persistentvolumeclaims", "configmaps"]
  matchConditions:
    - name: controller-initiated-delete
      expression: >-
        request.userInfo.username ==
        'system:serviceaccount:' + request.namespace + ':narsor-controller'
  validations:
    - expression: >-
        (request.resource.resource == 'pods' &&
        has(oldObject.metadata.labels) &&
        'narsor.dev/component' in oldObject.metadata.labels &&
        (oldObject.metadata.labels['narsor.dev/component'] in ['workload', 'reader'] ||
        (oldObject.metadata.labels['narsor.dev/component'] == 'automation-worker' &&
        (oldObject.metadata.name == 'narsor-automation-worker' ||
        oldObject.metadata.name.matches('^narsor-automation-worker-set-.+-w$'))))) ||
        (request.resource.resource == 'persistentvolumeclaims' &&
        has(oldObject.metadata.labels) &&
        'narsor.dev/component' in oldObject.metadata.labels &&
        oldObject.metadata.labels['narsor.dev/component'] == 'storage') ||
        (request.resource.resource == 'configmaps' &&
        oldObject.metadata.name.startsWith('narsor-component-') &&
        has(oldObject.metadata.labels) &&
        'app.kubernetes.io/managed-by' in oldObject.metadata.labels &&
        oldObject.metadata.labels['app.kubernetes.io/managed-by'] == 'narsor' &&
        'narsor.dev/component' in oldObject.metadata.labels &&
        oldObject.metadata.labels['narsor.dev/component'] == 'component-files')
      message: "the controller may delete only Narsor task Pods, the automation worker, task PVCs and the ConfigMaps of component files"
---
apiVersion: admissionregistration.k8s.io/v1
kind: ValidatingAdmissionPolicyBinding
metadata:
  name: narsor-controller-delete-guard
spec:
  policyName: narsor-controller-delete-guard
  validationActions: [Deny]
  matchResources:
    namespaceSelector:
      matchLabels:
        narsor.dev/policy: enforce
```

The rules keep the automations' secrets away from task Pods. They do not
limit the image or the command of the automation worker's Pod: whoever takes
the controller over can read these secrets through that Pod.

On a Rancher cluster with Kyverno, a project owner can apply a part of these
rules (no host access, the task StorageClass, the automation worker, the
ConfigMaps of the components, the delete guard) as a namespaced Kyverno `Policy`; see the
[rancher-kyverno site profile](../../deploy/site-profiles/rancher-kyverno/manifests/kyverno-policy.yaml).
