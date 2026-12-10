# Administering Narsor on Kubernetes with `narsor-admin`

`narsor-admin` is the Narsor administrator's tool. It adds a user's
instance with one command that ends with a URL and a claim code, lists and
removes instances, and upgrades the whole fleet to a new release. It needs
no `kubectl exec` and no owner token. It runs the `helm` and `kubectl`
command-line tools with your kubeconfig.

For what the charts install, see
[Installing the Kubernetes backend](remote-backends.md#5-installing-the-kubernetes-backend).

## Roles

The Narsor **administrator** installs and keeps the platform; the **user**
(a developer) configures and uses their own instance.

| The user, with the built-in `admin` role bound in their namespace | The administrator (protects the cluster and shared cost) |
| --- | --- |
| Secrets: Git tokens, harness profile, any secret their images need | the Namespace object and its labels (Pod Security `restricted`, `narsor.dev/admission`) |
| the catalogue: `runtime.yaml`, profiles, workflows, automations, queues, repositories | `ResourceQuota` and `LimitRange` — the cost ceiling |
| backend limits and task resources, within the quota | the shared admission policies, the gateway, the Ingress |
| the admission parameters `narsor-admission` (allowed registries and secrets) | blocking task traffic to other in-cluster services, if the organisation wants it |
| images, `imagePullSecret`s, restarts, logs | the Narsor version and fleet updates |

A **cluster administrator** installs the platform chart once. The **Narsor
administrator** runs `narsor-admin`; this needs no cluster-administrator
rights, and adding a user needs no cluster administrator.

## Prerequisites

- The platform chart `deploy/helm/narsor-platform` is installed once by a
  cluster administrator (see
  [The platform](remote-backends.md#53-the-platform-cluster-administrator-once)).
- `helm` 3.8 or newer and `kubectl` are on `PATH`. `narsor-admin` checks
  both at start.
- The release's images, by digest: a release tag (`v1.4.0`, whose
  `images.json` is downloaded) or an `images.json` file (see
  [Container images](installation.md#container-images)).

### The rights the Narsor administrator needs

- create and delete Namespaces (cluster scope);
- every namespaced right in `narsor-system` and in the instance namespaces
  `narsor-u-*`, including `secrets` and `pods/portforward`. The chart binds
  the user to the ClusterRole `admin`, so you need at least that, and the
  right to bind it (`bind` on `clusterroles/admin`, or the role itself).

A plain-Kubernetes example (bind it to your administrator group):

```yaml
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata:
  name: narsor-administrator
rules:
  - apiGroups: [""]
    resources: [namespaces]
    verbs: [get, list, watch, create, update, patch, delete]
---
# In narsor-system and in every narsor-u-* namespace (narsor-admin creates
# them, so grant this cluster-wide or through your namespace automation):
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRoleBinding
metadata:
  name: narsor-administrators
roleRef: {apiGroup: rbac.authorization.k8s.io, kind: ClusterRole, name: narsor-administrator}
subjects:
  - {apiGroup: rbac.authorization.k8s.io, kind: Group, name: narsor-admins}
---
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
project that holds `narsor-system` and every Narsor namespace. Put new
namespaces into that project at creation with
`values.namespaceAnnotations: {field.cattle.io/projectId: "<cluster-id>:<project-id>"}`
in `admin.yaml`. Users are not members of the project; each is bound only
in their own namespace.

## `admin.yaml`

`narsor-admin` reads `--config <file>`, else `$NARSOR_ADMIN_CONFIG`, else
`~/.config/narsor/admin.yaml` (`$XDG_CONFIG_HOME/narsor/admin.yaml`). An
unknown key is refused.

```yaml
kube_context: prod            # optional; default: the kubeconfig's current context
system_namespace: narsor-system   # where the Helm releases live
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
network_policies_enforced: false   # set true once you confirmed the network plugin enforces them
ready_timeout_secs: 300       # how long `instance add` waits for the controller
gateway:                      # optional: `upgrade --all` also moves this release (see gateway.md)
  chart: oci://registry.example.com/charts/narsor-gateway   # or a local path
  # release: narsor-gateway   # the default
  # chart_version: 1.4.0
values:                       # extra chart values for every instance
  server:
    trustedProxies: [10.42.0.0/16]
  quota:
    hard: {requests.cpu: "8"}
```

`values` are chart values of `deploy/helm/narsor-instance` (see the table
in [An instance](remote-backends.md#54-an-instance-narsor-administrator-per-user)).
`narsor-admin` owns these keys and overwrites them: `user`, `namespace`,
`images.*`, `oidc.*`, `seed`, `owner.kubeSubjects`,
`bootstrapEnrollment.secretName` and `gateway.namespace` (=
`system_namespace`). Per-user values are not supported yet: every instance
gets the same `values`.

## Commands

### `narsor-admin instance add <user> --subject <kind:name>... [--images <file|tag>] [--adopt]`

```console
$ narsor-admin instance add alice --subject User:alice@example.com --images v1.4.0
Instance narsor-u-alice is ready.
URL:        https://narsor.example.com/u/alice
Claim code: nsc-3f9c…
Send the user these commands:
  export NARSOR_SERVER=https://narsor.example.com/u/alice
  narsor-cli auth login
  narsor-cli auth claim nsc-3f9c…
Warning: NetworkPolicies are only a default: confirm that the cluster's network plugin enforces them (set network_policies_enforced: true)
```

`<user>` is 1 to 44 lower-case letters, digits and `-`. `--subject` is
`User:<name>`, `Group:<name>` or `ServiceAccount:<namespace>/<name>`
(repeatable); each gets the ClusterRole `admin` in the namespace. In order,
`add`:

1. refuses a registry entry that points the user to another namespace.
   When the release is already installed, it skips steps 2–4 and does not
   change the chart (only `upgrade` does), so a rerun after a failed
   registry, rollout or wait step finishes the instance;
2. refuses a Namespace or a Secret of the instance that narsor-admin did not
   create (they carry no label `app.kubernetes.io/created-by: narsor-admin`),
   unless you pass `--adopt`: then the Namespace is taken over and such
   Secrets are kept as they are. This check runs only before the chart is
   installed;
3. creates the Namespace `narsor-u-<user>` with its labels and Helm's
   adoption metadata, the Secrets `narsor-bootstrap-enrollment` (key `code`)
   and `narsor-gateway-secret` (key `secret`), and the admission parameters
   `narsor-admission` — before the chart, because the shared admission
   bindings deny every Pod and PVC of a labelled namespace without them;
4. runs `helm upgrade --install narsor-u-<user>` in `system_namespace`;
5. adds the user to the registry ConfigMap `narsor-instances`;
6. waits for the server, then until the controller holds its lease;
7. prints the URL and the claim code.

If it stops halfway (a Helm timeout, a lost connection), run the same
command again: it keeps the Secrets it made, so the bootstrap code stays the
one the server registered.

### `narsor-admin instance list`

```console
$ narsor-admin instance list
USER   NAMESPACE       VERSION  STATE   CLAIMED  NEXT-WAKE
alice  narsor-u-alice  1.4.0    asleep  yes      2026-12-10T08:00:00Z
bob    narsor-u-bob    1.4.0    awake   no       -
```

STATE is `asleep` when the server is scaled to zero, else `busy` or `idle`
when the gateway reports it, `awake` without a gateway, and `unknown` when
the server does not answer. CLAIMED is `?` when the server cannot be asked.
NEXT-WAKE comes from the gateway's state.

### `narsor-admin instance claim-code <user>`

Prints the claim code of an unclaimed instance, or
`alice has claimed the instance; no claim code is left`.

### `narsor-admin instance remove <user> [--yes]`

Lists the data that goes with the instance (its volumes and Secrets) and
asks you to type the user name. Without a terminal, `--yes` is required.
It removes the registry entry first (so the gateway stops routing), then
uninstalls the release and deletes the namespace. A rerun finishes a half
removal.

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
