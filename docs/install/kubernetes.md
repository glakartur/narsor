# Install on Kubernetes

This guide takes a platform administrator from an empty cluster (or a
Rancher project) to a first working user instance on a multi-user
platform:

- each user gets an **instance** of their own: a server and a controller
  in a namespace of the user, installed with one `narsor-admin` command;
- task runners start as Pods only when a task needs them;
- one **gateway** routes `https://<user>.<domain>` to the instances, and
  puts an idle instance to sleep and wakes it on demand;
- users keep the TUI, CLI or browser interface on their own computer and
  sign in with OIDC.

```mermaid
flowchart TB
    user["user's computer<br/>narsor · narsor-cli · narsor-web"]
    admin["platform administrator<br/>narsor-admin"]
    idp["OIDC identity provider"]
    subgraph cluster["Kubernetes cluster"]
        ing["Ingress *.narsor.example.com"]
        subgraph sys["namespace narsor-system"]
            gw["narsor-gateway<br/>routing, sleep and wake"]
            reg[("ConfigMap narsor-instances<br/>user → namespace")]
        end
        subgraph ns["namespace narsor-u-alice — one per user"]
            srv["narsor-server"]
            ctl["narsor-controller"]
            pods["task Pods + PVCs<br/>only while tasks run"]
        end
    end
    user -- "HTTPS + OIDC token" --> ing --> gw
    user -. "auth login" .-> idp
    gw -- "public port" --> srv
    gw -- "scales server and<br/>controller to 0 / 1" --> ns
    gw --> reg
    ctl -- "creates, deletes" --> pods
    ctl -. "internal port" .-> srv
    pods -. "internal port" .-> srv
    admin -- "helm, kubectl" --> ns
    admin --> reg
    class gw,srv focal
    class ctl,pods narsor
    class user,idp,admin,ing ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

Narsor ships only namespaced objects. What the cluster must add around an
instance namespace (admission rules, task storage, quotas, egress control)
is the [cluster contract](../operations/cluster-contract.md), and
`narsor-admin` checks it before an instance starts. A **site profile**
tells `narsor-admin` how your cluster delivers it. The repository has two
[example site profiles](../../deploy/site-profiles/README.md); this guide
shows both where they differ:

| | `vanilla` | `rancher-kyverno` |
| --- | --- | --- |
| Cluster | plain Kubernetes 1.30+ | a Rancher project on a cluster with Kyverno |
| Your rights | namespace `admin`, plus create and delete Namespaces | Project Owner only |
| Instance namespace | `narsor-admin` creates it | you create it in the project |
| Admission rules | ValidatingAdmissionPolicies the platform administrator installs | a namespaced Kyverno `Policy` in the profile's `manifests/` |
| Quota | `ResourceQuota` and `LimitRange` in `manifests/` | Rancher project quotas |

The examples use these placeholder values. Replace them with yours:

| Placeholder | Meaning |
| --- | --- |
| `narsor.example.com` | a domain only for Narsor; every user gets `<user>.narsor.example.com` |
| `10.42.0.0/16` | the Pod network of the cluster |
| `narsor-delete` | the task StorageClass you choose in step 2 |
| `alice`, `alice@example.com` | the Narsor user name and the user's identity in the cluster |
| `c-xxxxx:p-yyyyy`, `rancher.example.com` | Rancher only: the project ID (cluster ID : project ID) and the address of Rancher |

## Roles

The **platform administrator** runs the cluster, gives each user a
namespace and sets its `ResourceQuota` and `LimitRange`. The **user** (a
developer) owns their instance and its tasks, and manages the namespace,
`backend.yaml` and the work on tasks. Some organisations give the
cluster-scoped objects (the task StorageClass and, on clusters without a
namespaced policy engine, the admission policies) to a separate team; the
platform administrator then asks that team for them. Adding a user needs
no cluster-scoped right.

| The user, with the built-in `admin` role bound in their namespace | The platform administrator (protects the cluster and shared cost) |
| --- | --- |
| Secrets: the task Secret `narsor-task-secrets` (Git tokens, any secret their images or profiles need), harness profile | the instance namespace and its labels and annotations (or the platform, in the `existing` namespace mode) |
| the catalogue: profiles, workflows, automations, queues, repositories; the images of the tasks and of the automation scripts, which they approve from their own computer | `ResourceQuota` and `LimitRange`, the cost ceiling (or the platform's quotas) |
| task, automation worker and reader resources (`backend.yaml` of the controller), within the quota | the site profile: its admission rules, its task egress NetworkPolicy, its quota objects |
| images, `imagePullSecret`s, restarts, logs | the gateway, the Ingress, the Narsor version (with it the runtime bundle of the task Pods) and fleet updates |

Which images and which Secrets a task may use is not a Narsor setting: the
launch spec comes only from the owner's catalogue and the image that
the owner approved. An organisation rule
such as "only images from registry X" belongs to the cluster's admission
policy. Do not make users members of a shared Rancher project: bind each
user only in their own namespace.

## 1. Prepare your computer

You need `kubectl`, `helm` 3.8 or newer, `jq`, a checkout of this
repository at the release's tag (for the charts and the site profiles),
and `narsor-admin`:

```bash
curl -fsSL https://github.com/glakartur/narsor/releases/latest/download/install.sh |
  bash -s -- --role admin
```

The release's images are listed by digest in its `images.json`; you pass
the release tag (for example `v1.4.0`) to `narsor-admin`, which downloads
it. To mirror the images to your own registry or to build them, see
[Container images](../operations/container-images.md), and pass your own
`images.json` file instead of the tag.

On Rancher, get the kubeconfig: open the cluster, click **Download
KubeConfig** and save the file as `~/.kube/config`.

## 2. Look at the cluster

```bash
# The "Server Version" must be 1.30 or newer.
kubectl version

# The Pod network (for trustedProxies). All podCIDRs are in one range,
# for example 10.42.x.0/24 -> 10.42.0.0/16.
kubectl get nodes -o jsonpath='{range .items[*]}{.spec.podCIDR}{"\n"}{end}'

# The task StorageClass: choose one whose RECLAIMPOLICY is Delete.
# Archiving a task deletes its volume; Delete makes the data go too.
kubectl get storageclass
```

On Rancher, also find the project ID from any namespace that is already in
your project:

```bash
kubectl get ns <a-namespace-of-your-project> \
  -o jsonpath='{.metadata.annotations.field\.cattle\.io/projectId}'
```

Some platforms refuse a Namespace without certain annotations (for
example a contact or a cost centre). Add them to every namespace you create
in this guide, and list them in `namespace.annotations` of your site
profile (step 7).

### Do NetworkPolicies work?

`narsor-admin doctor` checks that a NetworkPolicy limits task egress, but
it cannot see whether the network plugin enforces it. This test takes
about a minute (add your platform's namespace annotations):

```bash
kubectl create namespace np-test
kubectl -n np-test run web --image=nginx --port=80 --labels=app=web
kubectl -n np-test expose pod web --port=80
kubectl -n np-test apply -f - <<'YAML'
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: deny-all}
spec: {podSelector: {}, policyTypes: [Ingress]}
YAML
kubectl -n np-test run probe --rm -it --image=busybox --restart=Never -- wget -T 3 -qO- web
kubectl delete ns np-test
```

- `wget` stops with a timeout: NetworkPolicies work.
- `wget` prints the page: the network plugin does not enforce
  NetworkPolicies, and task egress is not limited even when `doctor`
  reports `task-egress-limited` as delivered. Ask the platform administrator for a network plugin that enforces them.

## 3. Ask for what you cannot do yourself

Send one message to the team that owns the cluster-scoped objects (often
you, sometimes a separate team) with what you cannot do yourself:

1. A wildcard DNS record `*.narsor.example.com` to the address of the
   cluster's ingress, and a wildcard certificate for it as the TLS Secret
   `narsor-wildcard-tls` in the namespace `narsor-system`. Use a domain only
   for Narsor (see [Host or path routing](../operations/gateway.md#host-or-path-routing)).
2. **vanilla:** the cluster-scoped part of the cluster contract: the task
   StorageClass with `reclaimPolicy: Delete`, and the
   [example ValidatingAdmissionPolicies](../operations/cluster-contract.md#example-validatingadmissionpolicies)
   adapted to it. Also the rights of the next step.
3. **rancher-kyverno:** the right to create Kyverno policies in your
   namespaces, when you do not have it. Check it in any namespace of your
   project:
   ```bash
   kubectl auth can-i create policies.kyverno.io -n <a-namespace-of-your-project>
   ```
4. **Task egress filter:** when the cluster enforces Pod Security
   `baseline` or `restricted`, an exemption for the user
   `system:serviceaccount:<instance namespace>:narsor-controller`, not for
   the instance namespace. The init container `egress-init` adds
   `NET_ADMIN` (see [The task egress filter](../operations/task-egress.md#what-the-cluster-must-deliver)).
5. Optional: a larger namespace quota (see
   [Fit the tasks into the quota](#fit-the-tasks-into-the-quota)).

## 4. The rights of the platform administrator

In the system namespace (`narsor-system`) and in every instance namespace,
you need the built-in `admin` role, or the same rights. `narsor-admin`
uses these namespaced rights:

- Secrets, ConfigMaps, Deployments, Services, PVCs, Roles, RoleBindings,
  NetworkPolicies, Pods, `pods/log` and `pods/portforward`. The chart binds each
  `--subject` to the ClusterRole `admin` in the instance namespace; you can
  make that binding when you hold the `admin` role there.
- `impersonate` on `serviceaccounts`. `doctor` runs its dry-runs as the
  namespace's `narsor-controller` service account. The built-in `admin`
  and `edit` roles grant it in their namespace. Rancher can refuse it
  nevertheless, see below.
- `impersonate` on the subjects of the owner (`owner.kubeSubjects`), for the
  outcome `site-egress-protected`.
- The kinds in your site profile's `manifests/` directory. A Kyverno
  `Policy` needs a role that Kyverno grants.

Outside the namespaces, `narsor-admin` only reads:

- `get` on StorageClasses, for the outcome `task-storage-deletes`;
- `get` on the instance Namespace, to find it and its labels.

`narsor-admin` writes nothing cluster-scoped, with one exception: in the
`create` namespace mode it creates the instance Namespace and deletes it
with the instance, so it needs `create` and `delete` on Namespaces. In the
`existing` mode it never writes or deletes a Namespace.

**rancher-kyverno:** as the Project Owner of the project that holds
`narsor-system` and every Narsor namespace, you have these rights, but
some Rancher versions refuse your impersonation. The Rancher proxy checks
the `impersonate` right in the Rancher management cluster, where a Project
Owner does not have it, and answers `not allowed to impersonate service
account`. `kubectl auth can-i` answers `yes`, because it asks the other
cluster. To see the real answer, use a namespace that has a service account:

```bash
kubectl get pods -n <a-namespace-of-your-project> \
    --as=system:serviceaccount:<a-namespace-of-your-project>:default
```

`not allowed to impersonate` is the refusal. Another `Forbidden` message only
says that the service account may not list Pods: the impersonation works.

For such a cluster the profile sets `allow_probe_pod: true`. `doctor` and
`instance add` then check the contract from a short-lived Pod in the
instance namespace. See
[When the cluster refuses impersonation](../operations/cluster-contract.md#when-the-cluster-refuses-impersonation).

**vanilla:** an example for the `create` mode (bind it to your
administrator group):

```yaml
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata:
  name: narsor-administrator
rules:
  - apiGroups: [""]
    resources: [namespaces]
    verbs: [get, create, delete]   # only get in the existing mode
  - apiGroups: [storage.k8s.io]
    resources: [storageclasses]
    verbs: [get]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRoleBinding
metadata:
  name: narsor-administrators
roleRef: {apiGroup: rbac.authorization.k8s.io, kind: ClusterRole, name: narsor-administrator}
subjects:
  - {apiGroup: rbac.authorization.k8s.io, kind: Group, name: narsor-admins}
---
# In narsor-system and in every instance namespace. In the create mode
# narsor-admin creates the namespaces, so grant this through your namespace
# automation.
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata:
  name: narsor-administrators
  namespace: narsor-system
roleRef: {apiGroup: rbac.authorization.k8s.io, kind: ClusterRole, name: admin}
subjects:
  - {apiGroup: rbac.authorization.k8s.io, kind: Group, name: narsor-admins}
```

## 5. Register the OIDC client

Register one public client for the whole platform as
[Login configuration](../operations/oidc-login.md) describes, with the
redirect URI `http://127.0.0.1/callback`. For Microsoft Entra ID:

1. In the app registration, add the platform **Mobile and desktop
   applications**.
2. In the manifest, set `requestedAccessTokenVersion: 2`.
3. In the manifest, add the redirect URI `http://127.0.0.1/callback` (the
   portal does not accept it).
4. The audience is the application (client) ID.

Write down the issuer, the audience and the client ID.

## 6. Install the gateway

Create the system namespace (on Rancher: in your project, with the
annotation `field.cattle.io/projectId: c-xxxxx:p-yyyyy` and the annotations
your platform requires), then install the gateway once per cluster:

```bash
kubectl create namespace narsor-system

helm upgrade --install narsor-gateway deploy/helm/narsor-gateway -n narsor-system \
  --set image=<the "gateway" image of images.json> \
  --set oidc.issuer=<issuer> --set oidc.audience=<audience> \
  --set 'trustedProxies={10.42.0.0/16}' \
  --set routing.baseDomain=narsor.example.com \
  --set ingress.enabled=true --set ingress.className=nginx \
  --set ingress.tls.secretName=narsor-wildcard-tls
```

If the system namespace has a quota on `limits.cpu` and no LimitRange, add
`--set resources.limits.cpu=500m`. See
[The gateway in a namespace with a quota](../operations/gateway.md#the-gateway-in-a-namespace-with-a-quota).

`nginx` is the ingress class of RKE2 and of most Rancher clusters;
`kubectl get ingressclass` shows yours. The chart permits request bodies of
48 MiB on ingress-nginx, which an approval of a catalogue needs. On another
controller, or with a proxy before it, set this limit yourself (see
[Ingress examples](../operations/gateway.md#ingress-examples)). Run exactly one
gateway replica.
All values, the routing modes and Ingress examples are in
[The gateway and sleeping instances](../operations/gateway.md).

When your identity provider offers only confidential clients, also set
`oidc.clientId` and the `login` values: see
[Login through the gateway](../operations/oidc-login.md#4-login-through-the-gateway-confidential-client).
The wildcard record and certificate of step 3 cover a login host such as
`auth.narsor.example.com`.

## 7. Make your site profile

Copy one example profile to the default configuration directory of
`narsor-admin`:

```bash
mkdir -p ~/.config/narsor
cp -r deploy/site-profiles/rancher-kyverno/. ~/.config/narsor/   # or vanilla/
```

`~/.config/narsor/` now holds `admin.yaml` and `manifests/`. In
`admin.yaml`, set your values. For the `rancher-kyverno` profile:

```yaml
chart: /path/to/narsor/deploy/helm/narsor-instance
instance_url: https://{user}.narsor.example.com
oidc:
  issuer: <issuer>
  audience: <audience>
  client_id: <client ID>
  client_scopes: [openid, offline_access]
  client_redirect_uri: http://127.0.0.1/callback
images: v1.4.0                                 # or the path of your images.json
namespace:
  mode: existing                               # vanilla: create, with labels
  annotations: {}                              # what each namespace carries
task_storage_class: narsor-delete
manifests: manifests
allow_probe_pod: true                          # vanilla: leave it out
gateway:
  chart: /path/to/narsor/deploy/helm/narsor-gateway
owner:                                         # optional; the default is sub, first_binding
  claim: sub
  match: first_binding
values:
  server:
    trustedProxies: [10.42.0.0/16]
    resources: {limits: {cpu: 500m}}           # for a quota on limits.cpu
  controller:
    resources: {limits: {cpu: 250m}}
  backend:                    # seeds backend.yaml; maxConcurrentTasks sets server.max_concurrent_tasks
    maxConcurrentTasks: 1
    defaultResources: {cpuMillicores: 500, memoryMib: 512}
    maxResources: {cpuMillicores: 1000, memoryMib: 512}
```

Every key is described in [`admin.yaml`](../operations/narsor-admin.md#adminyaml).
Decide `owner` before you add the first user: each instance keeps the
owner settings it was added with (see
[Hand the instance over](#10-hand-the-instance-over)).
With `mode: existing`, `narsor-admin` never creates, changes or deletes a
namespace. With `mode: create` (vanilla), it creates each instance
namespace with `namespace.labels`, for example `narsor.dev/policy: enforce`,
which the example admission policies select.

Then edit the manifests:

- **rancher-kyverno:** in `manifests/kyverno-policy.yaml`, replace the
  StorageClass placeholder with your task StorageClass, and the two
  `CHANGE-ME` subjects of the rule
  `site-objects-change-only-by-platform-administrators` with the users and
  groups of the platform administrators, including whoever runs
  `narsor-admin` (see the
  [site profiles README](../../deploy/site-profiles/README.md#placeholders-in-manifests)).
- **vanilla:** in `manifests/quota.yaml` and `manifests/limitrange.yaml`,
  set your cost ceiling.
- In `manifests/task-egress.yaml`, replace the placeholder CIDR
  `192.0.2.10/32` with your Git hosts, or delete that rule.

`narsor-admin` applies `manifests/` to each instance namespace before the
chart. The rules for the directory are in the
[site profiles README](../../deploy/site-profiles/README.md#rules-for-manifests).

### Fit the tasks into the quota

The server, the controller and the largest task must fit into the
namespace quota together. A Rancher project gives each namespace a default
quota (for example 2 CPU and 2048Mi of memory), so the `rancher-kyverno`
profile limits a task to 1 CPU and 512Mi and runs one task at a time.

A task may need more. Then ask the platform administrator to raise the
namespace quota, and raise `backend.maxResources` (`max_task_resources` of
the seeded `backend.yaml`) after they do; or lower
the task resources further. `narsor-admin doctor` reports the outcome
`quota-fits-task` and names the quota that is too small.

Each task Pod also holds the `egress-filter` sidecar (default 50m CPU and
64Mi, see [Resources](../operations/task-egress.md#resources)).
`quota-fits-task` counts it with the largest task.

The automation workers and the readers also count against the quota, and
`doctor` does not count them (see
[The Pods of an instance](../operations/instance-chart.md#the-pods-of-an-instance)).

Some Rancher projects set a quota but no LimitRange. Kubernetes then refuses
a Pod when one of its containers lacks a value that the quota constrains.
The `rancher-kyverno` profile sets the CPU limits of the server and the
controller for this reason; keep them, or add them to the `values` of your
own profile. `quota-fits-task` names each container and value that is
missing. See
[A quota without a LimitRange](../operations/cluster-contract.md#a-quota-without-a-limitrange).

## 8. Create the user's namespace (`existing` mode only)

In the `existing` mode the platform owns the namespaces, so create each
instance namespace first. The default name is `narsor-u-<user>`:

```bash
kubectl apply -f - <<'YAML'
apiVersion: v1
kind: Namespace
metadata:
  name: narsor-u-alice
  annotations:
    field.cattle.io/projectId: c-xxxxx:p-yyyyy
    # and the annotations your platform requires
YAML
```

On Rancher you can also create it in the UI: **Projects/Namespaces →
Create Namespace** in your project. To use another name, pass it to
`instance add` with `--namespace`.

## 9. Add the first user

```bash
narsor-admin instance add alice --subject User:alice@example.com
```

On Rancher the subject is the user's Rancher ID: **Users & Authentication →
Users**, column **ID** (for example `User:u-abcde`).

`add` checks the configuration and the StorageClass, installs the instance
with the server and the controller at 0 replicas, checks the rest of the
[cluster contract](../operations/cluster-contract.md) and prints a report:

```console
Cluster contract of narsor-u-alice:
  task-storage-deletes   function   delivered
  quota-fits-task        function   delivered
  no-privileged-pods     hardening  delivered
  no-host-path           hardening  delivered
  capabilities-only-in-egress-init  hardening  delivered
  egress-filter-required-enforced   hardening  not applicable: the instance does not require the egress filter (taskEgress.required)
  controller-protected   hardening  delivered
  task-egress-limited    hardening  delivered
  site-egress-protected  hardening  delivered
Instance narsor-u-alice is ready.
URL:        https://alice.narsor.example.com
Claim code: nsc-3f9c…
Send the user the URL and the claim code, and this command (`auth login` asks for the code and saves the URL):
  narsor-cli auth login --server https://alice.narsor.example.com
```

When you know the user's owner value, add `--owner <value>`: the output
then shows `Owner: <value>` in place of the claim code (see
[Hand the instance over](#10-hand-the-instance-over)).

When an outcome is not delivered or unverified, `add` stops with the
instance at 0 replicas and names the outcomes:

- `task-storage-deletes` or `quota-fits-task`: Narsor needs these to work.
  Fix the StorageClass or the quota, or set the values that
  `quota-fits-task` names in `admin.yaml`. Then run the same command again.
- A hardening outcome: fix the cluster or the profile and run the same
  command again, or accept the outcome:
  ```bash
  narsor-admin instance add alice --subject User:alice@example.com --accept task-egress-limited
  ```
  The registry records the acceptance and its state; `doctor` and
  `instance list` show it. An outcome that you accept as `unverified` stops
  `doctor` later when it is `not delivered`.
- `no-privileged-pods`, `no-host-path`, `capabilities-only-in-egress-init`,
  `egress-filter-required-enforced` and `controller-protected` are all
  unverified with `not allowed to impersonate`: do not accept them. Set
  `allow_probe_pod: true` and run the same command again.

What each step of `add` does, and what to do when it stops, is in
[`narsor-admin` reference](../operations/narsor-admin.md#narsor-admin-instance-add-user---subject-kindname---namespace-namespace---owner-value---images-filetag---adopt---accept-outcome).

## 10. Hand the instance over

```mermaid
flowchart LR
    q{"Do you know the user's<br/>owner value?"}
    q -- yes --> withowner["instance add …<br/>--owner &lt;value&gt;"] --> url["send the URL"]
    q -- no --> plain["instance add …"] --> code["send the URL<br/>and the claim code"]
    url --> login(["user: narsor-cli auth login<br/>Owner: yes"])
    code --> login
    class login focal
    class withowner,plain narsor
    class url,code ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

In both paths the user runs only `narsor-cli auth login --server <URL>`,
which also saves the URL (see [Connect to a server](../user/connecting.md)).

- **Owner value.** The value of the claim `owner.claim` (default `sub`) in
  the user's token. The user finds it as
  [Your owner value](../user/connecting.md#your-owner-value) shows. The
  claim must be safe and in the access token: see
  [The owner](../operations/server.md#the-owner). `instance list` shows
  `not yet bound` until the first sign-in of the user, for a claim other
  than `sub`.
- **Claim code.** The first identity that presents it owns the instance,
  so send it through a channel that only the user reads. It changes at
  every restart of the server: get the current one with
  `narsor-admin instance claim-code <user>`. An instance without an owner
  never sleeps.
- **A wrong owner value** cannot be changed: run `instance remove` and
  `instance add` (see [`owner`](../operations/narsor-admin.md#owner)).

The owner stores secret values with `narsor-cli secret set`. The controller
writes them with `patch` on the task Secret and on `narsor-observer-secrets`
(by name; no `get` or `list` right, but the answer to a patch holds the
values, so the controller can see them). To turn this off, set
`controller.secretWrite: false` (see
[The right to write secrets](../operations/instance-chart.md#the-right-to-write-secrets)).
Narsor does not encrypt Secrets: turn on encryption at rest (etcd) in the
cluster.

The user configures the instance as
[Your instance on Kubernetes](../user/kubernetes.md) describes (including
`kubectl` access to their namespace). The chart does not create the task
Secret `narsor-task-secrets`: the user stores the secrets their
tasks need with `narsor-cli secret set` (see [Secrets](../user/catalogue.md#secrets)).

The task egress filter is on, and its list is empty: tasks reach no
external host until the user adds entries (see
[Task egress](../user/kubernetes.md#task-egress)). Tell the user. To
make the filter required, see
[On, off and required](../operations/task-egress.md#on-off-and-required).

The instance has no catalogue and refuses a new task. The user ends the
installation with [the first approval](README.md#the-first-approval) on their
own computer. Tell them a registry that the cluster can pull from, and that
your admission rules permit.

The platform is installed. Day-to-day work (more users, `doctor`,
upgrades, removal) is in the [`narsor-admin` reference](../operations/narsor-admin.md).

## Without `narsor-admin`

To install a single instance with Helm by hand, or without Helm, see
[The instance chart](../operations/instance-chart.md).
