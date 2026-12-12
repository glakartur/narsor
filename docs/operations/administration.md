# Administering Narsor on Kubernetes with `narsor-admin`

`narsor-admin` is the Narsor administrator's tool. It adds a user's
instance with one command that ends with a URL and a claim code, checks the
instance namespace against the [cluster contract](cluster-contract.md),
lists and removes instances, and upgrades the whole fleet to a new release.
It needs no `kubectl exec`, no owner token and no cluster-scoped write in
the `existing` namespace mode. It runs the `helm` and `kubectl`
command-line tools with your kubeconfig.

For what the charts install, see
[Installing the Kubernetes backend](remote-backends.md#5-installing-the-kubernetes-backend).

## Roles

The Narsor **administrator** installs and keeps the instances; the **user**
(a developer) configures and uses their own instance.

| The user, with the built-in `admin` role bound in their namespace | The administrator (protects the cluster and shared cost) |
| --- | --- |
| Secrets: Git tokens, harness profile, any secret their images need | the instance namespace and its labels and annotations (or the platform, in the `existing` namespace mode) |
| the catalogue: `runtime.yaml`, profiles, workflows, automations, queues, repositories | `ResourceQuota` and `LimitRange`, the cost ceiling (or the platform's quotas) |
| backend limits and task resources, within the quota | the site profile: its admission rules, its task egress NetworkPolicy, its quota objects |
| images, `imagePullSecret`s, restarts, logs | the gateway, the Ingress, the Narsor version and fleet updates |

A **cluster administrator** delivers the cluster-scoped part of the
[cluster contract](cluster-contract.md) (the task StorageClass and, on
clusters without a namespaced policy engine, the admission policies). The
**Narsor administrator** runs `narsor-admin` with namespace-level rights;
adding a user needs no cluster administrator.

## Prerequisites

- The cluster delivers the [cluster contract](cluster-contract.md).
  `narsor-admin doctor` reports which outcomes it delivers.
- A site profile: your `admin.yaml` and its `manifests/` directory, copied
  from one of the [example site profiles](../../deploy/site-profiles/README.md).
- `helm` 3.8 or newer and `kubectl` are on `PATH`. `narsor-admin` checks
  both at start.
- The release's images, by digest: a release tag (`v1.4.0`, whose
  `images.json` is downloaded) or an `images.json` file (see
  [Container images](installation.md#container-images)).

### The rights the Narsor administrator needs

In the system namespace (`narsor-system`) and in every instance namespace,
you need the built-in `admin` role, or the same rights. `narsor-admin`
uses these namespaced rights:

- Secrets, ConfigMaps, Deployments, Services, PVCs, Roles, RoleBindings,
  NetworkPolicies, Pods and `pods/portforward`. The chart binds each
  `--subject` to the ClusterRole `admin` in the instance namespace; you can
  make that binding when you hold the `admin` role there.
- `impersonate` on `serviceaccounts`. `doctor` runs its dry-runs as the
  namespace's `narsor-controller` service account. The built-in `admin`
  and `edit` roles grant it in their namespace.
- The kinds in your site profile's `manifests/` directory. A Kyverno
  `Policy` needs a role that Kyverno grants; check it with
  `kubectl auth can-i create policies.kyverno.io -n NAMESPACE`.

Outside the namespaces, `narsor-admin` only reads:

- `get` on StorageClasses, for the outcome `task-storage-deletes`;
- `get` on the instance Namespace, to find it and its labels.

`narsor-admin` writes nothing cluster-scoped, with one exception: in the
`create` namespace mode it creates the instance Namespace and deletes it
with the instance, so it needs `create` and `delete` on Namespaces. In the
`existing` mode it never writes or deletes a Namespace.

A plain-Kubernetes example for the `create` mode (bind it to your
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

On **Rancher**, make the Narsor administrator the Project Owner of one
project that holds `narsor-system` and every Narsor namespace, and use the
`existing` namespace mode: the project creates each instance namespace.
Users are not members of the project; each is bound only in their own
namespace. See [Quick start: Narsor on a Rancher project](rancher-quickstart.md).

## `admin.yaml`

`narsor-admin` reads `--config <file>`, else `$NARSOR_ADMIN_CONFIG`, else
`~/.config/narsor/admin.yaml` (`$XDG_CONFIG_HOME/narsor/admin.yaml`). An
unknown key is refused. `admin.yaml` and its `manifests` directory are your
site profile.

```yaml
kube_context: prod            # optional; default: the kubeconfig's current context
system_namespace: narsor-system   # where the Helm releases and the registry live
chart: oci://registry.example.com/charts/narsor-instance   # or a local path; required
chart_version: 1.4.0          # optional; passed as --version
instance_url: https://{user}.narsor.example.com              # required; must contain {user}
                              # (the gateway's host mode; path mode: https://narsor.example.com/u/{user})
oidc:                         # required: the identity provider every instance trusts
  issuer: https://issuer.example.com
  audience: narsor-api
  # Optional, for clients' login (passed as oidc.clientId, .clientScopes,
  # .clientExtraParams, .clientRedirectUri when set; see oidc-login.md):
  # client_id: narsor-cli
  # client_scopes: [openid, offline_access]
  # client_extra_params: {audience: narsor-api}
  # client_redirect_uri: http://127.0.0.1/callback
images: v1.4.0                # optional default of `instance add --images`
release_images_url: https://github.com/glakartur/narsor/releases/download/{tag}/images.json
namespace:                    # the instance namespace
  mode: create                # create (the default) | existing
  labels:                     # written only in the create mode
    narsor.dev/policy: enforce
  annotations: {}             # written only in the create mode
task_storage_class: narsor-delete   # optional; the chart value storageClass
manifests: manifests          # optional; applied to every instance namespace
ready_timeout_secs: 300       # how long `instance add` waits for the controller
gateway:                      # optional: `upgrade --all` also moves this release (see gateway.md)
  chart: oci://registry.example.com/charts/narsor-gateway   # or a local path
  # release: narsor-gateway   # the default
  # chart_version: 1.4.0
values:                       # extra chart values for every instance
  server:
    trustedProxies: [10.42.0.0/16]
```

### Site profile keys

These keys tell `narsor-admin` how the cluster delivers the contract:

- `namespace.mode`: `create` or `existing`. With `create`, `narsor-admin` creates the instance namespace, writes
  `namespace.labels`, `namespace.annotations` and the label
  `app.kubernetes.io/created-by: narsor-admin` on it, and deletes it with
  the instance. With `existing`, the platform (for example a Rancher project)
  creates the namespace. `narsor-admin` refuses an absent namespace and
  never writes or deletes the Namespace object; set its labels and
  annotations where you create it.
- `namespace.labels`, `namespace.annotations`: the metadata of a namespace `narsor-admin` creates, for example the label
  your admission policy bindings select or the annotations your platform
  requires.
- `task_storage_class`: the StorageClass of task storage, passed as the chart value
  `storageClass`. It must have `reclaimPolicy: Delete` (outcome
  `task-storage-deletes`). Without it the chart's default applies.
- `manifests`: a directory of namespaced manifests (admission policies of a namespaced
  engine, the task egress NetworkPolicy, quota objects). `narsor-admin`
  applies it to each instance namespace with
  `kubectl apply -n <namespace> -f <directory>` before the chart. A relative
  path is relative to `admin.yaml`. The manifests carry no
  `metadata.namespace`.

`admin.yaml` no longer accepts `network_policies_enforced`: `narsor-admin`
refuses a file that names it and tells you to delete it. The site profile's
NetworkPolicy and `doctor` replace it.

### Chart values

`values` are chart values of `deploy/helm/narsor-instance` (see the table
in [An instance](remote-backends.md#54-an-instance-narsor-administrator-per-user)).
`narsor-admin` owns these keys and overwrites them: `user`, `namespace`,
`images.*`, `oidc.*`, `seed`, `held`, `owner.kubeSubjects`,
`bootstrapEnrollment.secretName`, `gateway.namespace` (=
`system_namespace`) and, when `task_storage_class` is set, `storageClass`.
Per-user values are not supported yet: every instance gets the same
`values`.

## The instance registry

`narsor-admin` records each instance in the ConfigMap `narsor-instances`
in `system_namespace`:

- `data`: user name → instance namespace. The gateway reads only this.
- the annotation `narsor.dev/namespace-mode.<user>`: `existing` for an
  instance in a platform namespace. Without it the instance is in the
  `create` mode.
- the annotation `narsor.dev/accepted-outcomes.<user>`: a JSON map of the
  hardening outcomes the operator accepted, outcome → time of acceptance
  (RFC 3339). Without it the instance accepts nothing.

`remove`, `upgrade`, `doctor` and `claim-code` take the namespace and its
mode from the registry.

## Commands

### `narsor-admin instance add <user> --subject <kind:name>... [--namespace <namespace>] [--images <file|tag>] [--adopt] [--accept <outcome>]...`

```console
$ narsor-admin instance add alice --subject User:alice@example.com --images v1.4.0
Cluster contract of narsor-u-alice:
  task-storage-deletes   function   delivered
  quota-fits-task        function   delivered
  no-privileged-pods     hardening  delivered
  no-host-path           hardening  delivered
  controller-protected   hardening  delivered
  task-egress-limited    hardening  delivered
Instance narsor-u-alice is ready.
URL:        https://alice.narsor.example.com
Claim code: nsc-3f9c…
Send the user these commands:
  export NARSOR_SERVER=https://alice.narsor.example.com
  narsor-cli auth login
  narsor-cli auth claim nsc-3f9c…
```

`<user>` is 1 to 44 lower-case letters, digits and `-`; the Helm release
is `narsor-u-<user>`. The options are:

- `--subject`: `User:<name>`, `Group:<name>` or `ServiceAccount:<namespace>/<name>`
  (repeatable); each gets the ClusterRole `admin` in the namespace.
- `--namespace`: the instance namespace. Default: the namespace in the registry, else
  `narsor-u-<user>`. `add` refuses a namespace other than the registered
  one, and the system namespace.
- `--images`: an `images.json` file or a release tag. Default: `images` in
  `admin.yaml`.
- `--adopt`: install into a Namespace (in the `create` mode) and keep Secrets that
  `narsor-admin` did not create. In the `create` mode, `add` refuses `--adopt`
  with a namespace other than `narsor-u-<user>`: `instance remove` deletes the
  namespace.
- `--accept`: a hardening outcome of the cluster contract that the cluster does not
  deliver and that you accept (repeatable), for example
  `--accept task-egress-limited`. `add` refuses a name that is not an
  outcome. An outcome needed to function cannot be accepted.

`add` checks the cluster contract in two phases around an install held at
0 replicas. Only when every outcome is delivered or accepted do the server
and the controller start. In order, `add`:

1. **Checks before the install.** It renders the chart with
   `helm template` and reads `backend.yaml` and the catalogue's largest
   allowed task (`limits.max_resources`) from the rendered ConfigMaps. It
   runs the backend configuration rules; a broken rule stops the command.
   It checks `task-storage-deletes`. When that outcome is not delivered,
   `add` prints the report and stops: nothing was written.
2. **Installs, held.** It skips this step when the release is already
   installed, and does not change the chart (only `upgrade` does). It
   refuses an absent namespace in the `existing` mode, and in the `create`
   mode a Namespace or a Secret of the instance that `narsor-admin` did not
   create (no label `app.kubernetes.io/created-by: narsor-admin`), unless
   you pass `--adopt`. In the `create` mode it creates the Namespace with
   the profile's labels and annotations. It applies the `manifests`
   directory, creates the Secrets `narsor-bootstrap-enrollment` (key
   `code`) and `narsor-gateway-secret` (key `secret`), and runs
   `helm upgrade --install narsor-u-<user>` in `system_namespace` with the
   server and the controller at 0 replicas.
3. **Checks after the install.** It checks `quota-fits-task`,
   `no-privileged-pods`, `no-host-path`, `controller-protected` and
   `task-egress-limited`, which need the controller's service account, its
   Role, its state PVC and the profile's manifests. It prints one line per
   outcome: `delivered`, `not delivered: <reason>` or
   `unverified: <reason>`, with `(accepted <time>)` for an accepted
   outcome.
4. **Decides.** An outcome that is not delivered or unverified, and not
   accepted, stops the command with a non-zero exit code that names the
   outcomes. The release stays at 0 replicas; a release that already ran
   is not changed.
5. **Starts the instance.** It scales the server and the controller up,
   writes the registry entry (namespace, namespace mode, accepted outcomes
   with the time of first acceptance), waits for the server, then until
   the controller holds its lease, and prints the URL and the claim code.

To go on after a stop, fix the cluster or accept the hardening outcome,
then run the same command again; add `--accept <outcome>` to accept. A
rerun continues where `add` stopped: it keeps the Namespace and the
Secrets it made, so the bootstrap code stays the one the server registers.
An outcome needed to function (`task-storage-deletes`, `quota-fits-task`)
cannot be accepted: fix the cluster.

### `narsor-admin doctor <user>`

Checks an installed instance: the backend configuration and every outcome
of the [cluster contract](cluster-contract.md), with the outcomes the
operator accepted.

```console
$ narsor-admin doctor alice
Cluster contract of narsor-u-alice:
  task-storage-deletes   function   delivered
  quota-fits-task        function   delivered
  no-privileged-pods     hardening  not delivered: a privileged task Pod was accepted (accepted 2026-12-12T10:00:00Z)
  no-host-path           hardening  delivered
  controller-protected   hardening  delivered
  task-egress-limited    hardening  delivered
```

`doctor` takes the namespace from the registry. It reads `backend.yaml`
from the live ConfigMap `narsor-controller-config`, the largest allowed
task and the task base image from the catalogue ConfigMap `narsor-catalog`,
and the resources of the `narsor-server` and `narsor-controller`
Deployments. It runs the backend configuration rules, then the checks of
both phases of `instance add`. It exits with 0 when every outcome is
delivered or accepted; else it exits non-zero and names the outcomes.

The checks run with your rights and change nothing:

- `task-storage-deletes` reads the StorageClass that `backend.yaml` names.
- `quota-fits-task` compares every ResourceQuota and LimitRange of the
  namespace with the server, the controller and the largest task.
- `no-privileged-pods` and `no-host-path` run
  `kubectl create --dry-run=server --as=system:serviceaccount:<namespace>:narsor-controller`
  of the controller's own task Pod: first unchanged (the control), then
  changed only in the forbidden field.
- `controller-protected` runs
  `kubectl delete pvc narsor-controller-state --dry-run=server --as=…`
  against the existing state PVC.
- `task-egress-limited` looks for a NetworkPolicy with `Egress` in its
  `policyTypes` that selects task Pods.

An outcome is unverified when `doctor` cannot decide: it cannot read an
object, cannot impersonate the controller, the controller's Role does not
allow the request, the control Pod is refused too, or a forbidden request
is refused by something other than admission (a quota, a missing object,
schema validation). Unverified counts as not delivered. The
[cluster contract](cluster-contract.md#requirements-and-outcomes) describes
each outcome.

To accept a hardening outcome for an installed instance, run
`narsor-admin instance add <user> --subject <kind:name> --accept <outcome>`.
The release is already installed, so `add` does not change the chart; it
checks the outcomes again and records the acceptance in the registry. Run
it while the instance is awake: `add` ends by waiting for the controller.

### `narsor-admin instance list`

```console
$ narsor-admin instance list
USER   NAMESPACE       VERSION  STATE   CLAIMED  NEXT-WAKE             ACCEPTED
alice  narsor-u-alice  1.4.0    asleep  yes      2026-12-10T08:00:00Z  no-privileged-pods
bob    team-bob        1.4.0    awake   no       -                     -
```

STATE is `asleep` when the server is scaled to zero, else `busy` or `idle`
when the gateway reports it, `awake` without a gateway, and `unknown` when
the server does not answer. CLAIMED is `?` when the server cannot be asked.
NEXT-WAKE comes from the gateway's state. ACCEPTED lists the hardening
outcomes the operator accepted, or `-`.

### `narsor-admin instance claim-code <user>`

Prints the claim code of an unclaimed instance, or
`alice has claimed the instance; no claim code is left`.

### `narsor-admin instance remove <user> [--yes]`

Lists the data that goes with the instance and asks you to type the user
name. Without a terminal, `--yes` is required. What it deletes depends on
the namespace mode in the registry:

- **`create`**: it uninstalls the release and deletes the namespace with
  everything in it.
- **`existing`**: it uninstalls the release, then deletes Narsor's task
  Pods and task Secrets (label `app.kubernetes.io/managed-by: narsor`), the
  Secrets `narsor-admin` created (label
  `app.kubernetes.io/created-by: narsor-admin`) and Narsor's PVCs (label
  `app.kubernetes.io/part-of: narsor` or
  `app.kubernetes.io/managed-by: narsor`). It never deletes the Namespace.
  Objects without these labels stay, for example the ConfigMaps the chart
  keeps on uninstall and Secrets the user made.

The registry entry goes last. A rerun finishes a half removal.

### `narsor-admin upgrade (--all | <user>...) --images <file|tag>`

```console
$ narsor-admin upgrade --all --images v1.5.0
alice: asleep (applied at next wake)
bob: upgraded to 1.5.0
```

`narsor-admin` refuses an `images.json` whose `version` is not the tag you
asked for, or with an image that is not pinned by digest, before it changes
anything. Instances are upgraded one after another; a failure is reported
and the next instance goes on; the command then exits with 1. Every upgrade
renders the chart from `admin.yaml` (no `--reuse-values`) with `seed:
false`, and takes only `user`, `namespace` and `owner` back from the release.

- An **awake** instance is upgraded server first: one Helm revision with the
  new server and the old controller, a wait for the server's rollout, then
  one with the new controller and a wait for its rollout. A rerun when the
  server already runs the new image skips the server's Helm step, but still
  waits for its rollout before the controller. The controller image of the
  first step is the one in the release, not the one in the Deployment.
- A **sleeping** instance gets one Helm revision and no wait. The chart
  renders no `replicas`, so the upgrade does not wake it; the new version
  runs at its next wake.
- With `gateway` in `admin.yaml`, `upgrade --all` then runs
  `helm upgrade <release> <chart> --reuse-values --set-string image=<gateway image>`
  and prints `gateway: upgraded to <version>` (or `gateway: not upgraded`
  when `images.json` names no gateway image). Upgrading single users never
  touches the gateway.

For high-assurance installs, download `images.json`, check it with
`gh attestation verify`, and pass the file instead of a tag.

## What the user receives

The URL and the claim code. The user logs in and claims the instance with
the commands `add` prints; the first identity that presents the code
becomes the owner. An unclaimed instance never sleeps.

## Bootstrap enrollment

The admin cannot create a controller enrollment code before the user owns
the instance, so the server registers a pre-shared one:
`narsor-admin` writes a random code to the Secret
`narsor-bootstrap-enrollment`, the chart mounts it into the server
(`server.bootstrap_enrollment`) and gives it to the controller as
`NARSOR_ENROLLMENT_CODE`. At every start, while the backend has no
controller identity, the server registers the code as a normal enrollment
code for 24 hours; the controller redeems it once. After the first
enrollment the code is ignored, even when that controller is later revoked,
and you can delete the Secret.

## The gateway secret

The internal routes `GET /internal/v1/bootstrap-status` (the claim code and
the controller's state) and `GET /internal/v1/sleep-status` (the gateway's
question whether the instance may sleep) need `Authorization: Bearer <secret>` from the
Secret `narsor-gateway-secret`. `narsor-admin` reaches it through
`kubectl port-forward` to the internal port. To rotate the secret, replace
the Secret's `secret` key: the server reads the file on every request, so no
restart is needed (the kubelet updates the mounted file within a minute).

## Troubleshooting

- **The controller never takes the lease.** `add` names the last state
  (`waiting`, `enrolled`, `not_registered`) and why. See
  `kubectl logs -n narsor-u-<user> deploy/narsor-controller`. The code
  expires 24 hours after the server's last start;
  `kubectl -n narsor-u-<user> rollout restart deploy/narsor-server` re-arms
  it. Then rerun `add`.
- **A lost claim code.** `narsor-admin instance claim-code <user>`. A server
  restart makes a new claim code.
- **`add` refuses a namespace or Secret narsor-admin did not create.**
  Check whose it is; pass `--adopt` only when it is meant for this instance.
- **`add` or `doctor` reports an outcome as not delivered or unverified.**
  The line names the reason. Fix the cluster or the site profile (see
  [Cluster contract](cluster-contract.md)), or accept a hardening outcome
  with `--accept <outcome>`, then rerun `add`. For an unverified outcome,
  check your rights first (see
  [The rights the Narsor administrator needs](#the-rights-the-narsor-administrator-needs)).
- **`narsor-admin` refuses `admin.yaml` because of `network_policies_enforced`.**
  The setting was removed; delete it.
