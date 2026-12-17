# `narsor-admin` reference

`narsor-admin` is the Narsor administrator's tool for a multi-user
Kubernetes platform. It adds a user's instance with one command that ends
with a URL and a claim code (or, with `--owner`, a URL and the owner
value), checks the instance namespace against the
[cluster contract](cluster-contract.md), lists and removes instances, and
upgrades the whole fleet to a new release. It needs no `kubectl exec`, no
owner token and no cluster-scoped write in the `existing` namespace mode.
It runs the `helm` and `kubectl` command-line tools with your kubeconfig.

To set up a platform for the first time, follow
[Install on Kubernetes](../install/kubernetes.md). This page is the
reference for the configuration file and the commands.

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
allow_probe_pod: false        # optional; true permits the probe Pod of `doctor` and `instance add`
ready_timeout_secs: 300       # how long `instance add` waits for the controller
gateway:                      # optional: `upgrade --all` also moves this release (see gateway.md)
  chart: oci://registry.example.com/charts/narsor-gateway   # or a local path
  # release: narsor-gateway   # the default
  # chart_version: 1.4.0
owner:                        # optional: the owner rule of `instance add --owner`
  claim: sub                  # the token claim compared with the owner value; default sub
  match: first_binding        # first_binding (the default) | every_request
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
- `allow_probe_pod`: permits `doctor` and `instance add` to create a
  short-lived Pod in the instance namespace when the cluster refuses to
  impersonate the controller, as Rancher does for a Project Owner. It applies
  to all instances and is off by default. See
  [When the cluster refuses impersonation](cluster-contract.md#when-the-cluster-refuses-impersonation).

### `owner`

`owner` applies to `instance add --owner <value>`. An instance with an
owner value has no claim code: a token whose claim `owner.claim` holds the
value owns it.

- `owner.claim`: the token claim compared with the owner value. Default:
  `sub`. The claim must be in the access token of the platform issuer.
  Use a claim that the issuer verifies or that the user cannot change; `sub`
  is the safe default. The claim `email` matches only when the token also
  has `email_verified: true`.
- `owner.match`: how the value applies. `first_binding` (the default): the
  first token that matches becomes the owner, and from then on only that
  identity (`iss`, `sub`) counts. `every_request`: the server compares the
  claim at every request, and the gateway compares it when it wakes the
  instance. The instance goes with the claim value: whoever gets the value
  at the provider later also gets the instance and its tasks.

The owner value is a value of `owner.claim`, as the issuer writes it into
the access token; for `sub`, the user's subject. The comparison is exact
(upper and lower case, no spaces removed). The user finds it with
`narsor-cli auth whoami`: the `Identity: <sub> at <issuer>` line for `sub`,
the `Owner claim: <claim> = <value>` line for another claim. When the
line shows `(not in your token)`, configure the provider to put the claim
into the access token.

**The owner settings are pinned for each instance.** `instance add` writes
the claim, the mode and the value into the chart values of the release
(`owner.claim`, `owner.match`, `owner.value`). A later change of `owner` in
`admin.yaml` applies only to new instances; `upgrade` keeps the pinned
settings and prints a notice. No command changes or removes the owner value
of an installed instance. To change the value, the claim or the mode, run
`instance remove` and then `instance add`; `remove` deletes the data of the
instance. Do not change `owner.match` of a release by hand: the tasks
recorded for the owner of one mode are not reachable for the owner of the
other mode.

`admin.yaml` no longer accepts `network_policies_enforced`: `narsor-admin`
refuses a file that names it and tells you to delete it. The site profile's
NetworkPolicy and `doctor` replace it.

### Chart values

`values` are chart values of `deploy/helm/narsor-instance` (see the table
in [The instance chart](instance-chart.md#values)).
`narsor-admin` owns these keys and overwrites them: `user`, `namespace`,
`images.*`, `oidc.*`, `seed`, `held`, `owner.kubeSubjects`,
`owner.claim`, `owner.match`, `owner.value`,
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
  hardening outcomes the operator accepted, outcome → `at` (the time of
  acceptance, RFC 3339) and `state` (`unverified` or `not-delivered`).
  Without it the instance accepts nothing. A value that is only a time comes
  from 0.60.0 or earlier and counts as `unverified`.

`remove`, `upgrade`, `doctor` and `claim-code` take the namespace and its
mode from the registry.

## Commands

### `narsor-admin instance add <user> --subject <kind:name>... [--namespace <namespace>] [--owner <value>] [--images <file|tag>] [--adopt] [--accept <outcome>]...`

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
Send the user the URL and the claim code, and these commands (`auth login` asks for the code):
  export NARSOR_SERVER=https://alice.narsor.example.com
  narsor-cli auth login
```

With `--owner`, the end of the output names the owner value and no claim
code:

```console
$ narsor-admin instance add alice --subject User:alice@example.com --owner 2c4e9a71-5b0d-4f7e-9c1a-8d3b6e2f4a10
…
Instance narsor-u-alice is ready.
URL:        https://alice.narsor.example.com
Owner:      2c4e9a71-5b0d-4f7e-9c1a-8d3b6e2f4a10
Send the user these commands:
  export NARSOR_SERVER=https://alice.narsor.example.com
  narsor-cli auth login
```

`<user>` is 1 to 44 lower-case letters, digits and `-`; the Helm release
is `narsor-u-<user>`. In host mode, the name that gives the address of the
gateway's [login host](gateway.md#the-login-host) is refused. `narsor-admin` reads
the login host from the installed gateway release: `gateway.release` of
`admin.yaml`, or `narsor-gateway`. The options are:

- `--subject`: `User:<name>`, `Group:<name>` or `ServiceAccount:<namespace>/<name>`
  (repeatable); each gets the ClusterRole `admin` in the namespace.
- `--namespace`: the instance namespace. Default: the namespace in the registry, else
  `narsor-u-<user>`. `add` refuses a namespace other than the registered
  one, and the system namespace.
- `--owner`: the owner value, a value of the claim `owner.claim` of
  `admin.yaml` (see [`owner`](#owner)). The instance then has no claim code.
  Without it, the server makes a claim code. `add` refuses an empty value.
  `add` pins the value with the claim and the mode of `admin.yaml`. A rerun
  after the instance started does not change it: when `--owner` differs
  from the installed value, `add` prints
  `Notice: --owner differs from the installed owner value (<value>); the owner rule stays as installed.`
- `--images`: an `images.json` file or a release tag. Default: `images` in
  `admin.yaml`.
- `--adopt`: install into a Namespace (in the `create` mode) and keep Secrets that
  `narsor-admin` did not create. In the `create` mode, `add` refuses `--adopt`
  with a namespace other than `narsor-u-<user>`: `instance remove` deletes the
  namespace.
- `--accept`: a hardening outcome of the cluster contract that is not delivered or
  unverified and that you accept (repeatable), for example
  `--accept task-egress-limited`. It accepts the state that this run finds. An
  acceptance as `unverified` does not cover a later `not delivered`; an
  acceptance as `not delivered` covers both. `add` prints a notice when it
  makes an acceptance wider. `add` refuses a name that is not an
  outcome. An outcome needed to function cannot be accepted.

`add` checks the cluster contract in two phases around an install held at
0 replicas. Only when every outcome is delivered or accepted do the server
and the controller start. In order, `add`:

1. **Checks before the install.** It renders the chart with
   `helm template` and reads `backend.yaml` from the rendered ConfigMaps.
   The largest allowed task is `max_task_resources` of `backend.yaml`, else
   `default_task_resources`. It runs the configuration rules of
   `backend.yaml`; a broken rule stops the command.
   It checks `task-storage-deletes`. When that outcome is not delivered,
   `add` prints the report and stops: nothing was written.
2. **Installs, held.** It skips this step when the instance has already
   started, and does not change the chart (only `upgrade` does). While the
   release is still at 0 replicas, a rerun installs it again with the
   current `admin.yaml`. The step refuses an absent namespace in the `existing` mode, and in the `create`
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
   `unverified: <reason>`, with `(accepted as <state> <time>)` for an
   accepted outcome.
4. **Decides.** An outcome that is not delivered or unverified, and not
   accepted, stops the command with a non-zero exit code that names the
   outcomes, first those that are not delivered, then the unverified ones.
   It records no acceptance, so give all `--accept` options in one command.
   The release stays at 0 replicas; a release that already ran is not
   changed.
5. **Starts the instance.** It scales the server and the controller up,
   writes the registry entry (namespace, namespace mode, accepted outcomes
   with their state and the time of first acceptance), waits for the server, then until
   the controller holds its lease, and prints the URL and the claim code,
   or the owner value.

```mermaid
flowchart TD
    start(["narsor-admin instance add alice"]) --> pre["1. Checks before the install:<br/>render the chart, configuration rules,<br/>task-storage-deletes"]
    pre -- "not delivered" --> stop0["stop: nothing written"]
    pre -- ok --> inst["2. Install, held:<br/>namespace (create mode), manifests/,<br/>Secrets, helm upgrade --install<br/>at 0 replicas"]
    inst --> post["3. Checks after the install:<br/>quota-fits-task, no-privileged-pods,<br/>no-host-path, controller-protected,<br/>task-egress-limited"]
    post --> dec{"4. every outcome delivered<br/>or accepted?"}
    dec -- no --> stop1["stop: instance stays at 0 replicas;<br/>fix or --accept, then run again"]
    dec -- yes --> up["5. Start: scale up, write the registry,<br/>wait for the controller's lease"]
    up --> done(["URL + claim code or owner value"])
    class start,done focal
    class pre,inst,post,up narsor
    class stop0,stop1 ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

To go on after a stop, fix the cluster or accept the hardening outcome,
then run the same command again; add `--accept <outcome>` to accept. A
rerun continues where `add` stopped: it keeps the Namespace and the
Secrets it made, so the bootstrap code stays the one the server registers.
An outcome needed to function (`task-storage-deletes`, `quota-fits-task`)
cannot be accepted: fix the cluster, or the chart values in `admin.yaml`
when `quota-fits-task` names a missing value.

A rerun does not change `backend.yaml`, which the chart writes only once;
the checks after the install read the installed one.
To change the task resources of a held instance, edit the ConfigMap
`narsor-controller-config`.

### `narsor-admin doctor <user>`

Checks an installed instance: the controller's configuration
(`backend.yaml`) and every outcome of the [cluster contract](cluster-contract.md), with the outcomes the
operator accepted.

```console
$ narsor-admin doctor alice
Cluster contract of narsor-u-alice:
  task-storage-deletes   function   delivered
  quota-fits-task        function   delivered
  no-privileged-pods     hardening  not delivered: a privileged task Pod was accepted (accepted as not delivered 2026-12-12T10:00:00Z)
  no-host-path           hardening  delivered
  controller-protected   hardening  delivered
  task-egress-limited    hardening  delivered
```

`doctor` takes the namespace from the registry. It reads `backend.yaml`
from the live ConfigMap `narsor-controller-config` (the largest allowed
task is its `max_task_resources`, else `default_task_resources`), the task
base image from the catalogue ConfigMap `narsor-catalog`, and the resources
of the `narsor-server` and `narsor-controller` Deployments. It runs the
configuration rules of `backend.yaml`, then the checks of
both phases of `instance add`. It exits with 0 when every outcome is
delivered or accepted; else it exits non-zero and names the outcomes. An
outcome that was accepted as `unverified` and is now `not delivered` is
marked `(accepted only as unverified <time>)` and also makes `doctor` fail.

The checks run with your rights and change nothing. With
`allow_probe_pod: true`, and only when the cluster refuses the
impersonation, `doctor` creates a probe Pod and deletes it after the check:

- `task-storage-deletes` reads the StorageClass that `backend.yaml` names.
- `quota-fits-task` compares every ResourceQuota and LimitRange of the
  namespace with the server, the controller and the largest task. It also
  names each container that lacks a value the quota constrains: see
  [A quota without a LimitRange](cluster-contract.md#a-quota-without-a-limitrange).
- `no-privileged-pods` and `no-host-path` run
  `kubectl create --dry-run=server --as=system:serviceaccount:<namespace>:narsor-controller`
  of the controller's own task Pod: first unchanged (the control), then
  changed only in the forbidden field.
- `controller-protected` runs
  `kubectl delete pvc narsor-controller-state --dry-run=server --as=…`
  against the existing state PVC.
- `task-egress-limited` looks for a NetworkPolicy with `Egress` in its
  `policyTypes` that selects task Pods.

With a probe Pod, the report starts with its name:

```console
$ narsor-admin doctor alice
The cluster refuses to impersonate the controller. Creating the probe Pod narsor-doctor-probe-211ed0ee in narsor-u-alice to check the contract; it is deleted after the check.
Cluster contract of narsor-u-alice:
  …
```

When the Pod cannot be deleted, `doctor` prints a warning with its name and
the command that deletes it. Do not run two checks of one instance at the
same time: the second deletes the probe Pod of the first, whose outcomes are
then unverified.

An outcome is unverified when `doctor` cannot decide: it cannot read an
object, cannot ask as the controller, the controller's Role does not
allow the request, the control Pod is refused too, or a forbidden request
is refused by something other than admission (a quota, a missing object,
schema validation). Unverified stops `doctor` as not delivered does. The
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
alice  narsor-u-alice  1.4.0    asleep  yes      2026-12-10T08:00:00Z  no-privileged-pods:not-delivered
bob    team-bob        1.4.0    awake   no       -                     -
```

STATE is `asleep` when the server is scaled to zero, else `busy` or `idle`
when the gateway reports it, `awake` without a gateway, and `unknown` when
the server does not answer. CLAIMED is `yes` when the instance has an
owner, `no` when it waits for its claim code, `not yet bound` when it has a
`first_binding` owner value that no token matched yet, and `?` when the
server cannot be asked. An instance with an `every_request` owner value is
always `yes`.
NEXT-WAKE comes from the gateway's state. ACCEPTED lists the hardening
outcomes the operator accepted, each with the accepted state, or `-`. A warning below the table names an
instance that has the address of the gateway's
[login host](gateway.md#the-login-host).

### `narsor-admin instance claim-code <user>`

Prints the claim code of an unclaimed instance, or
`alice has claimed the instance; no claim code is left`. For an instance
with an owner value it prints
`alice's instance has an owner rule; there is no claim code`. The claim
code changes at every restart of the server: run the command again after a
restart.

### `narsor-admin instance remove <user> [--yes]`

Lists the data that goes with the instance and asks you to type the user
name. Without a terminal, `--yes` is required. What it deletes depends on
the namespace mode in the registry:

- **`create`**: it uninstalls the release and deletes the namespace with
  everything in it.
- **`existing`**: it uninstalls the release, then deletes Narsor's task
  Pods and task Secrets (label `app.kubernetes.io/managed-by: narsor`), the
  probe Pods of `doctor` that remained (label `narsor.dev/doctor-probe`), the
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
So an instance keeps the owner claim, mode and value that `instance add`
pinned. When they differ from `owner` in `admin.yaml`, `upgrade` prints a
notice and changes nothing:

```console
alice: notice: the owner rule stays as installed (claim email, match first_binding); admin.yaml now names claim sub, match every_request, which applies only to new instances
```

An instance installed before owner values has none and gets none.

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

## Bootstrap enrollment

The admin cannot create a controller enrollment code before the user owns
the instance, so the server registers a pre-shared one:
`narsor-admin` writes a random code to the Secret
`narsor-bootstrap-enrollment`, the chart mounts it into the server
(`server.bootstrap_enrollment`) and gives it to the controller as
`NARSOR_ENROLLMENT_CODE`. At every start, while the server has no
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
- **The user is not the owner of an instance with an owner value.**
  `auth login` prints `Owner: no` and, for a claim other than `sub` or with
  `every_request`, the user's own value of the claim. Compare it with the
  value of `instance add` (`helm get values -n <system_namespace>
  narsor-u-<user>`, key `owner.value`). When they differ, or the user's
  value is `(not in your token)`, remove the instance and add it again with
  the right value, or configure the provider to put the claim into the
  access token.
- **`add` refuses a namespace or Secret narsor-admin did not create.**
  Check whose it is; pass `--adopt` only when it is meant for this instance.
- **`add` or `doctor` reports an outcome as not delivered or unverified.**
  The line names the reason. Fix the cluster or the site profile (see
  [Cluster contract](cluster-contract.md)), or accept a hardening outcome
  with `--accept <outcome>`, then rerun `add`. For an unverified outcome,
  check your rights first (see
  [The rights the Narsor administrator needs](../install/kubernetes.md#4-the-rights-of-the-narsor-administrator)).
- **`narsor-admin` refuses `admin.yaml` because of `network_policies_enforced`.**
  The setting was removed; delete it.
