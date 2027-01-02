# The `narsor-instance` chart

The Helm chart `deploy/helm/narsor-instance` installs one Narsor instance
(server and controller) per user, in a namespace of its own,
`narsor-u-<user>` by default. Narsor ships only its own namespaced objects.
Everything a cluster adds around an instance namespace (admission rules,
task storage, quotas, egress control) is the cluster's: the
[cluster contract](cluster-contract.md) lists each requirement.

On a platform with many users, `narsor-admin` installs, checks and upgrades
the chart for you (see [Install on Kubernetes](../install/kubernetes.md)).
One release per user needs no cluster-scoped object per user. This page is
the reference of the chart: its values, the objects it makes, and how to
install, upgrade and enroll one instance by hand.

## Requirements

* Kubernetes **1.30 or newer**;
* Helm **3.8 or newer**;
* a task StorageClass with `reclaimPolicy: Delete`;
* the outcomes of the [cluster contract](cluster-contract.md) the cluster
  must deliver: admission rules for task Pods and for the controller's
  deletes, and optionally a quota and a task egress NetworkPolicy;
* a network plugin that enforces NetworkPolicies. Without one, only the
  authorization of each route protects the server's internal port (see
  [Two listeners](#two-listeners));
* the Narsor images by digest (see
  [Container images](container-images.md)).

## Install one instance by hand

The chart does not create the instance namespace. Create it (with the
labels your admission rules select, for example `narsor.dev/policy:
enforce` for the example policies) or use a namespace the platform owns,
and apply the manifests of your site profile (quota, task egress
NetworkPolicy, namespaced policies) to it:

```bash
kubectl create namespace narsor-u-alice
kubectl label namespace narsor-u-alice narsor.dev/policy=enforce
kubectl apply -n narsor-u-alice -f <your site profile>/manifests/
```

Then install the release:

```bash
helm install narsor-alice deploy/helm/narsor-instance -n narsor-system \
  --set user=alice \
  --set images.server=ghcr.io/OWNER/narsor-server@sha256:… \
  --set images.controller=ghcr.io/OWNER/narsor-controller@sha256:… \
  --set images.runtime=ghcr.io/OWNER/narsor-runtime@sha256:… \
  --set images.egressInit=ghcr.io/OWNER/narsor-egress-init@sha256:… \
  --set images.egressFilter=ghcr.io/OWNER/narsor-egress-filter@sha256:… \
  --set storageClass=narsor-delete \
  --set oidc.issuer=https://issuer.example \
  --set oidc.audience=narsor-api \
  --set 'server.trustedProxies={10.42.0.0/16}' \
  --set 'owner.kubeSubjects[0].kind=User' \
  --set 'owner.kubeSubjects[0].name=alice@example.com' \
  --set 'owner.kubeSubjects[0].apiGroup=rbac.authorization.k8s.io'
```

The release lives **outside** the user namespace (here in `narsor-system`).
The user-owned objects are kept on uninstall
(`helm.sh/resource-policy: keep`), and the chart never deletes the
namespace. A `helm uninstall` therefore removes no data; delete the
namespace explicitly to remove the instance and its volumes. The chart
refuses a release in the instance namespace.

## Values

| Value | Default | Use |
| --- | --- | --- |
| `user` | required; lowercase letters, digits and `-` (not first or last), at most 54 characters | namespace suffix |
| `namespace` | `narsor-u-<user>` | every object; must exist (the chart does not create it) and must not be the release namespace |
| `images.server`, `.controller`, `.runtime` | required, by digest | Deployments; `.runtime` is the runtime bundle of the task Pods, given to the controller as `NARSOR_RUNTIME_BUNDLE` at every install and upgrade |
| `images.egressInit`, `.egressFilter` | by digest; `narsor-admin` sets them from `images.json` | the egress filter of the task Pods, given to the controller as `NARSOR_EGRESS_INIT_IMAGE` and `NARSOR_EGRESS_FILTER_IMAGE` at every install and upgrade. While the filter is on, the controller starts no task Pod without both |
| `taskEgress.required` | `false` | `true`: the user cannot turn the [egress filter](task-egress.md) off, and the admission policy of the `rancher-kyverno` profile refuses a task Pod without it. The chart writes it to `server.task_egress.required` and to the ConfigMap `narsor-task-egress` (with `images.egressInit`) |
| `oidc.issuer`, `oidc.audience` | required | `server.oidc.*` |
| `oidc.clientId`, `oidc.clientScopes`, `oidc.clientExtraParams` (a map), `oidc.clientRedirectUri` | empty (no login configuration) | `server.oidc.client_*`; see [the login configuration](oidc-login.md) |
| `server.trustedProxies` | required, non-empty list | `server.tls.trusted_proxies` |
| `server.ownerSubject` | `""` | `server.owner_subject` when set; the chart refuses it together with `owner.value` |
| `server.publicPort`, `server.internalPort` | `8080`, `8081` | binds, container ports, Service |
| `controller.secretWrite` | `true` | the right of the controller to patch, by name, the task Secret and `narsor-observer-secrets`; `false` turns it off (see [The right to write secrets](#the-right-to-write-secrets)) |
| `server.resources`, `controller.resources` | requests `50m/128Mi`, limit `1Gi`; requests `50m/64Mi`, limit `256Mi` | containers |
| `server.secretsInit.resources` | requests `50m/64Mi`, limits `250m/128Mi` | the init container `observer-secrets` of the server; an absent value gets its default. Keep the values at or below those of the server, so that they add nothing to the quota use |
| `server.extraContainers`, `server.extraVolumes` | `[]` | appended to the server Pod |
| `persistence.storageClassName` | `""` (cluster default) | server and controller state PVCs |
| `persistence.serverSize`, `persistence.controllerSize` | `1Gi`, `16Mi` | PVCs |
| `storageClass` | `narsor-delete` | task PVCs: `storage_class` of the seeded `backend.yaml`; must have `reclaimPolicy: Delete` |
| `backend.maxConcurrentTasks` | `2` | `server.max_concurrent_tasks` of the server configuration |
| `backend.defaultResources` | `{cpuMillicores: 1000, memoryMib: 2048}` | `default_task_resources` of the seeded `backend.yaml`; flat, or `{limits: {…}, requests: {…}}` (see [Pod resources](#pod-resources)) |
| `backend.maxResources` | `{cpuMillicores: 2000, memoryMib: 4096}` | `max_task_resources`; always flat: it caps the size (the limits) of a task |
| `backend.automationWorkerResources`, `backend.readerResources` | unset (the seeded `backend.yaml` has no key) | `automation_worker_resources`, `reader_resources`; flat or nested like `backend.defaultResources` |
| `backend.egressFilterResources` | unset: requests `50m/64Mi`, limits `200m/128Mi` | `egress_filter_resources`: the size of each of the two egress filter containers of a task Pod; flat or nested |
| `backend.storageMib`, `backend.startTimeoutSecs` | `10240`, `900` | `storage_mib`, `start_timeout_secs` of the seeded `backend.yaml` |
| `backend.profileSecret` | `""` | `claude_profile_secret` of the seeded `backend.yaml` |
| `backend.taskSecret` | `narsor-task-secrets` | `task_secret` of the seeded `backend.yaml`; the chart does not create the Secret (see [The task Secret](#the-task-secret)) |
| `seed` | `true` | render the user-owned objects that do not exist yet (below) |
| `owner.kubeSubjects` | `[]` | RoleBinding `narsor-owner` to the ClusterRole `admin`; none when empty |
| `owner.value` | `""` (no owner rule: the server makes a claim code) | `server.owner_value`; `narsor-admin instance add --owner` sets it (see [The owner](server.md#the-owner)) |
| `owner.claim` | `sub` | `server.owner_claim`, only when `owner.value` is set |
| `owner.match` | `first_binding` | `server.owner_match`, only when `owner.value` is set |
| `bootstrapEnrollment.secretName` | `narsor-bootstrap-enrollment` | the controller's `NARSOR_ENROLLMENT_CODE` and the server's `server.bootstrap_enrollment.code_file` (key `code`, optional) |
| `bootstrapEnrollment.name` | `narsor-controller` | `server.bootstrap_enrollment.name` |
| `gateway.namespace`, `gateway.serviceAccount`, `gateway.podLabels` | `narsor-system`, `narsor-gateway`, `{app.kubernetes.io/name: narsor-gateway}` | the gateway's scale RoleBinding and NetworkPolicy peer |
| `networkPolicies.enabled` | `true` | the two NetworkPolicies below |
| `networkPolicies.publicFrom` | `[]` = the gateway | peers allowed to the public port (until the gateway exists: the ingress controller) |

## What the chart creates

The namespace gets the controller's
ServiceAccount, Role and RoleBinding, the task ServiceAccount `narsor-task`
(no token, no RBAC), the server and the controller with their PVCs, the
Service `narsor-server`, the Role `narsor-gateway` (scale the two
Deployments through `deployments/scale`, write its own state ConfigMap
`narsor-gateway-state`, read the Secret `narsor-gateway-secret`; it cannot
change a Pod template),
and the NetworkPolicies of the server's listeners. The server and controller
Pods meet Pod Security `restricted`; the chart does not label the
namespace. The
Deployments render no `replicas`, so an upgrade never wakes a sleeping
instance.

`narsor-server-public` lets only the gateway (or
`publicFrom`) reach the public port; `narsor-server-internal` lets Pods of
the namespace and the gateway reach the internal port. The
[egress filter](task-egress.md) in each task Pod limits task egress by host
name; the chart configures it (images, `taskEgress.required`, resources).
The NetworkPolicy is not part of the chart: the example site profiles carry a `narsor-site-task-egress`
NetworkPolicy that lets task Pods reach the server's internal port, DNS,
and addresses outside the private, link-local, loopback and multicast
ranges, with a commented block to open your Git hosts. The `admin` role may
edit NetworkPolicies, so these bind the user only by default: an
organisation that must keep agents away from other services enforces that
at cluster level (AdminNetworkPolicy, Calico or Cilium cluster-wide
policies).

## Two listeners

The server listens on two ports (`server.bind` and `server.internal.bind`):

```mermaid
flowchart LR
    gw["narsor-gateway<br/>(or the ingress controller)"]
    ext["controller outside<br/>the cluster"]
    subgraph ns["instance namespace"]
        subgraph srv["narsor-server"]
            pub["public :8080<br/>owner, /auth/v1"]
            int["internal :8081<br/>/controller/v1, /runner/v1,<br/>/observer/v1, ready"]
        end
        ctl["narsor-controller"]
        pods["task Pods"]
        obs["Pod narsor-automation-worker<br/>(observer worker)"]
    end
    gw -- "trusted proxy,<br/>X-Forwarded-Proto: https" --> pub
    ext -. "/controller/v1, /runner/v1" .-> pub
    ctl --> int
    pods --> int
    obs --> int
    class pub,int focal
    class ctl,pods,obs narsor
    class gw,ext ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

| Port | Serves | Checks |
| --- | --- | --- |
| `public` (8080) | owner routes, `/auth/v1`, and `/controller/v1`, `/runner/v1` for a controller outside the cluster | the trusted-proxy check (`X-Forwarded-Proto: https` from `server.tls.trusted_proxies`), then each route's own credential |
| `internal` (8081) | `/controller/v1`, `/runner/v1`, `/observer/v1`, `GET /internal/v1/ready` | no proxy check; each route checks its own credential (signed controller requests, per-task runner credentials, the observer worker's credential and run tokens) |

The Service `narsor-server` has both ports. The controller, the task Pods and
the [observer worker](observer-worker.md#where-the-worker-runs)
use `http://narsor-server.<namespace>.svc:8081`; the readiness probe is
`GET /internal/v1/ready`. Set
`server.trustedProxies` to the pod CIDR of the gateway or, until the gateway
exists, of the ingress controller. On a multi-user platform owner traffic
reaches the server only through the gateway
([The gateway and sleeping instances](gateway.md)), by default at
`https://<user>.<base-domain>` — one browser origin per user; the
`/u/<user>` path mode shares one origin between users and suits only a
single user or users who trust each other. An Ingress of your own needs the
settings of [the proxy rules](server.md#network-mode): the limit of the request
body, the read timeout and the buffering. An owner route on the internal port, and
an observer or `/internal/v1` route on the public port, answer `404`.

## User-owned objects

The ConfigMap `narsor-controller-config` (`backend.yaml`) is **seeded once and
then owned by the user** (the gateway's `narsor-gateway-state` is seeded and
kept the same way): the chart renders it only when `seed` is true and no object
of that name exists yet, and always with `helm.sh/resource-policy: keep`. An
upgrade never replaces or deletes it. The user edits it with `kubectl`, together
with their Secrets (the task Secret, the Claude profile, observer secrets in
[`narsor-observer-secrets`](observer-worker.md#secrets-on-kubernetes)), and
restarts `deploy/narsor-controller` for a change of `backend.yaml`. A changed
automation secret reaches the scripts without a restart.

The chart has no [catalogue](../user/catalogue.md). The user approves it from
their own computer, and the server keeps the versions on its volume. The runtime
bundle comes from the controller Deployment.

**The task StorageClass.** `storage_class` in `backend.yaml` names the
class of every task PVC. It must have `reclaimPolicy: Delete`, because
archive must destroy the task storage. The choice is made at install and
trusted at runtime: the controller does not read StorageClasses.
`narsor-admin doctor` checks the reclaim policy (outcome
`task-storage-deletes` of the [cluster contract](cluster-contract.md)).

**`backend.yaml` keys:**

| Key | Default | Use |
| --- | --- | --- |
| `storage_class` | required | the task StorageClass (above) |
| `namespace` | the controller's own | namespace of the task objects |
| `storage_mib` | `10240` | size of a task PVC, in MiB |
| `workload_service_account` | `narsor-task` | the zero-RBAC service account of every task Pod |
| `run_as_user`, `run_as_group`, `fs_group` | `1000` | the non-root runner's user and groups |
| `claude_profile_secret` | none | the dedicated Claude Code profile Secret (see [The Claude Code profile](../user/kubernetes.md#the-claude-code-profile)) |
| `start_timeout_secs` | `900` | how long a Pod may take to report ready before it counts as lost |
| `runtime_bundle` | none | the runtime bundle of the task Pods, by digest, for an install without Helm. `NARSOR_RUNTIME_BUNDLE` of the controller (or `--runtime-bundle`) wins over it |
| `task_secret` | `narsor-task-secrets` | the Secret of the task namespace that task credentials come from: each key is a secret name (see [The task Secret](#the-task-secret)) |
| `default_task_resources` | `{cpu_millicores: 1000, memory_mib: 2048}` | the limits of a task whose owner asks for no resources, and, when it has `requests`, the requests of every task (see [Pod resources](#pod-resources)) |
| `max_task_resources` | the limits of `default_task_resources` | the most one task may ask for (its limits); a larger request stops the task at start. Always flat. `narsor-admin doctor` checks the quota against it |
| `automation_worker_resources` | `default_task_resources` | requests and limits of an automation worker Pod and of its init container `runtime-bundle` |
| `reader_resources` | `{cpu_millicores: 250, memory_mib: 512}` | requests and limits of a reader Pod |
| `automation_worker_log` | none | the log level of every automation worker: a `tracing` filter such as `info` or `narsor=debug`, given to the worker Pods as `RUST_LOG`. Without it the worker logs at `info`. A change replaces the worker Pods (see [The worker log](observer-worker.md#the-worker-log)) |

The controller refuses to start when `backend.yaml` has any other key and
names that key. The settings `allowed_registries`, `allowed_secrets`,
`harness_home`, `claude_profile_files` and `catalog_dir` no longer exist:
delete them (see [Updates](updates.md)). The controller parses the file and
refuses an `automation_worker_log` that is not a valid log filter; the other
configuration rules (valid names, non-root ids) run in `narsor-admin
doctor`. A bad value that bypasses `doctor` fails at the Kubernetes API or
the kubelet.

The Claude Code profile Secret (`claude_profile_secret`) and how the user
edits it are described in
[Your instance on Kubernetes](../user/kubernetes.md#the-claude-code-profile).

**The controller's mounts.** The controller Deployment mounts its settings,
the ConfigMap `narsor-controller-config`, read-only at
`/etc/narsor/controller`
(`NARSOR_KUBERNETES_CONFIG=/etc/narsor/controller/backend.yaml`). It mounts no
catalogue: the server gives it the profile, the image and the component
files of the active version.

**The ConfigMaps of the components.** The controller stores the files and
`start` scripts of each component in one immutable ConfigMap
`narsor-component-<hash>`, which the task Pods and the automation worker
mount. It removes one when the active version of the catalogue does not have
it and no Pod uses it. Do not edit or delete these ConfigMaps. The Role of the
controller can list, create and delete ConfigMaps. Kubernetes cannot limit
these rights to a name prefix, so they hold for all ConfigMaps of the
namespace; the controller itself deletes only those with this prefix and its
labels. An admission rule can enforce it: see
[The controller makes only its own ConfigMaps](cluster-contract.md#the-controller-makes-only-its-own-configmaps).

### The task Secret

The chart does not create the task Secret. The first `narsor-cli secret set`
creates it when it is missing. The owner can also create it in the
instance namespace, with one key for each secret name that the approved
`runtime-runner` or a profile declares:

```bash
kubectl -n narsor-u-alice create secret generic narsor-task-secrets \
  --from-literal=github-token=<token>
```

Each task Pod mounts the keys its environment declares as optional items,
so a missing key does not keep the Pod from starting: the runner checks
every declared secret before any work and reports the missing one, and the
task stops with a problem that names it. The controller has no `get`,
`list` or `watch` right on the Secret, but it sees the values in the answer
to a patch (see [The right to write secrets](#the-right-to-write-secrets)).
See [Secrets](../user/catalogue.md#secrets).

### The right to write secrets

The owner stores a value with `narsor-cli secret set` (see
[`secret`](../user/cli.md#secret)). The controller writes the key of a
Kubernetes instance:

```mermaid
flowchart LR
    cli["narsor-cli secret set"] --> server["server<br/>(owner only)"]
    server --> ctl["controller"]
    ctl -- "merge patch of one key" --> task["task Secret<br/>(task_secret)"]
    ctl -- "merge patch of one key" --> obs["narsor-observer-secrets"]
    class cli,server,ctl narsor
    class task,obs focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
```

| Item | Value |
| --- | --- |
| Role of the controller | `patch` on `secrets`, with `resourceNames` set to `backend.taskSecret` and `narsor-observer-secrets`. `create` on `secrets` stays. No `get`, `list`, `watch`, `update` or `delete`. |
| Default | On. `controller.secretWrite: false` turns it off. |
| Plain manifests | Delete the block from `# BEGIN narsor-secret-write` to `# END narsor-secret-write` in `deploy/kubernetes/controller-rbac.yaml`. If `task_secret` names another Secret, change `narsor-task-secrets` in the block. |
| Permission off | `secret set` and `secret remove` exit with an error and store nothing. They print the `kubectl` command with the namespace, the Secret name and the key, without the value. |

The controller sends only merge patches that set or remove one key, or an
empty patch to learn the key names. It keeps only key names from the
answers. Check the Role with `kubectl auth can-i`:

```bash
kubectl -n narsor-u-alice auth can-i get secrets --as system:serviceaccount:narsor-u-alice:narsor-controller   # no
kubectl -n narsor-u-alice auth can-i list secrets --as system:serviceaccount:narsor-u-alice:narsor-controller  # no
```

RBAC has no write-only right: the answer to a patch holds the whole Secret.
So the controller and the platform administrator can see the values. A task
Pod sees only the keys that its definition declares, and other namespaces
see nothing. Narsor does not encrypt the values: turn on
[encryption at rest](https://kubernetes.io/docs/tasks/administer-cluster/encrypt-data/)
for Secrets in the cluster.

## Pod resources

`default_task_resources`, `automation_worker_resources` and
`reader_resources` take one of two shapes:

```yaml
# flat: requests equal limits
reader_resources: { cpu_millicores: 100, memory_mib: 128 }
# nested: requests below limits (requests is optional)
automation_worker_resources:
  limits: { cpu_millicores: 250, memory_mib: 256 }
  requests: { cpu_millicores: 50, memory_mib: 64 }
```

| Pod | Limits | Requests |
| --- | --- | --- |
| Task | the size the user asks for, else the limits of `default_task_resources`; never above `max_task_resources` | the requests of `default_task_resources`, each value capped at the limit of the task; without requests: the limits |
| Automation worker (and its init container) | `automation_worker_resources`, else `default_task_resources` | the same sources; a missing request is the limit |
| Reader | `reader_resources`, else `250m` and `512Mi` | the same sources; a missing request is the limit |
| Egress filter (each of `egress-init` and `egress-filter`, in every task and reader Pod) | `egress_filter_resources`, else `200m` and `128Mi` | the same sources; else `50m` and `64Mi` |

For example, with limits `1000m/2048Mi` and requests `250m/1024Mi` in
`default_task_resources`, a task that asks for nothing gets requests
`250m/1024Mi` and limits `1000m/2048Mi`. A task that asks for `200m/3000Mi`
gets requests `200m/1024Mi` and limits `200m/3000Mi`.

A key with a wrong shape fails with `not a valid backend configuration` and
the reason:

| Reason | Cause |
| --- | --- |
| `unknown field` and the name | a key other than `cpu_millicores`, `memory_mib`, `limits`, `requests` |
| `missing field` and the name | `cpu_millicores` or `memory_mib` is absent |
| ``use either `limits` (and `requests`) or `cpu_millicores` and `memory_mib`, not both`` | the two shapes are mixed |
| `` `requests` needs `limits` `` | `requests` stands without `limits` |

`narsor-admin doctor` fails on a request above its limit and on a zero
value in any of the three keys, and names the key. A Pod whose requests are
below its limits has the QoS class Burstable. Under memory pressure the node
may evict it before a Guaranteed Pod.

A LimitRange with `maxLimitRequestRatio` refuses a container whose limit
divided by its request is above that ratio. Keep each limit within the ratio
of its request, or ask the platform administrator. `doctor` does not check
this: its dry-run task Pod requests its limits.

### The Pods of an instance

| Pod | Count | Resources |
| --- | --- | --- |
| `narsor-server` | 1 | `server.resources`; the init container `observer-secrets` adds nothing (see [Values](#values)) |
| `narsor-controller` | 1 | `controller.resources` |
| Automation worker | one for each set that has automations | `automation_worker_resources` |
| Reader | one for each stopped task that is read | `reader_resources` |
| Task | at most `backend.maxConcurrentTasks` | the task's own (above), and the `egress-filter` sidecar while the filter is on (`egress-init` ends first and adds nothing) |

The namespace quota must admit these Pods when they run together. For `N`
parallel tasks, `W` workers and `R` readers, count requests and limits
apart:

| Quota | Minimum |
| --- | --- |
| `requests.cpu`, `requests.memory` | server + controller + `W` × worker requests + `R` × reader requests + `N` × task requests |
| `limits.cpu`, `limits.memory` | server + controller + `W` × worker limits + `R` × reader limits + `N` × `max_task_resources` |

`doctor` counts only the server, the controller and one largest task (see
[Resource limits admit a task](cluster-contract.md#resource-limits-admit-a-task-quota-fits-task)).
Count the workers and readers yourself. When the quota refuses a Pod at
run time, the user sees the refusal as a rejection of the start.

### Existing instances

`backend.yaml` is seeded once, so an upgrade does not add
`automation_worker_resources`, `reader_resources` or `requests`. The
flat shape stays valid and means requests equal limits. To change the
resources of an existing instance, edit the ConfigMap and restart the
controller:

```bash
kubectl -n narsor-u-alice edit configmap narsor-controller-config
kubectl -n narsor-u-alice rollout restart deploy/narsor-controller
```

## Enroll the controller by hand

`narsor-admin` enrolls the controller for you (see
[Bootstrap enrollment](narsor-admin.md#bootstrap-enrollment)). For an
instance you installed by hand:

1. Check that the server configuration has `server.controller: external`
   (the chart writes it).
2. As the owner, create a one-time code (shown once, expires, default 15 min):

   ```bash
   narsor-cli controller enroll-code --name prod-cluster
   ```

3. Hand it to the controller (first start only). The instance chart's
   controller reads it from the Secret `narsor-bootstrap-enrollment`, key
   `code`. The instance chart's server also reads this Secret
   (`server.bootstrap_enrollment`), so a code you put there is registered
   again at each server start, for up to 24 hours, until the server has a
   controller identity:

   ```bash
   kubectl -n narsor-u-alice create secret generic narsor-bootstrap-enrollment \
     --from-literal=code=<code>
   kubectl -n narsor-u-alice rollout restart deploy/narsor-controller
   ```

   The controller reaches its control plane at the internal Service URL
   `http://narsor-server.<namespace>.svc:8081` ([Two listeners](#two-listeners)). With the plain
   manifests, the Secret is `narsor-controller-enrollment` (see
   `deploy/kubernetes/controller.yaml`).

4. On its first start the controller redeems the code and writes its
   credential to its state volume (see
   [Controller identities](server.md#controller-identities)).
5. Delete the enrollment Secret, then check:

   ```bash
   kubectl -n narsor-u-alice delete secret narsor-bootstrap-enrollment
   narsor-cli controller list        # the identity holds the server's lease
   ```

## Upgrade by hand

Upgrade the control plane before the controllers, and never re-seed:

```bash
helm upgrade narsor-alice deploy/helm/narsor-instance -n narsor-system \
  --reuse-values --set seed=false --set images.server=…@sha256:…
kubectl -n narsor-u-alice rollout status deploy/narsor-server
helm upgrade narsor-alice deploy/helm/narsor-instance -n narsor-system \
  --reuse-values --set seed=false \
  --set images.controller=…@sha256:… \
  --set images.runtime=…@sha256:… \
  --set images.egressInit=…@sha256:… \
  --set images.egressFilter=…@sha256:…
```

`images.runtime` reaches the controller Deployment as
`NARSOR_RUNTIME_BUNDLE` at every upgrade; `images.egressInit` and
`images.egressFilter` reach it as `NARSOR_EGRESS_INIT_IMAGE` and
`NARSOR_EGRESS_FILTER_IMAGE`. New tasks and refreshed tasks run
the runner of the new bundle; the user changes nothing.

The controller runs `narsor-controller kubernetes`; every argument comes
from the environment (`narsor-controller kubernetes --help` lists the
variables). `narsor-controller` without a subcommand is a usage error. The
controller's Role grants `list` and `watch` on pods: the controller watches
its own Pods so that a Pod change wakes it at once.

## Plain manifests

`deploy/kubernetes/` holds one instance's controller side without Helm, in
the namespace `narsor-user`: only namespaced objects. Deliver the
[cluster contract](cluster-contract.md) first, then replace `narsor-user`
with the instance namespace and apply:

```bash
kubectl apply -f deploy/kubernetes/workload-serviceaccount.yaml # narsor-task: no token, no RBAC
kubectl apply -f deploy/kubernetes/controller-rbac.yaml        # the controller's ServiceAccount, Role and RoleBinding
kubectl apply -f deploy/kubernetes/controller.yaml             # backend.yaml, state PVC and Deployment
```

In `controller.yaml`, set the Narsor release images **by digest**: the
controller image, `NARSOR_RUNTIME_BUNDLE` (the `runtime` image of the
release's `images.json`), and `NARSOR_EGRESS_INIT_IMAGE` and
`NARSOR_EGRESS_FILTER_IMAGE` (its `egress-init` and `egress-filter` images).
Set them again at every upgrade. Without the two egress images no task Pod
starts while the filter is on. Also set
`NARSOR_CONTROL_PLANE` (the URL the controller uses) and, when task Pods
reach the control plane under another URL, `NARSOR_RUNNER_CONTROL_PLANE`.
Task Pods need network egress to that URL.
