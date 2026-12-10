# Remote execution backends — operations guide

This guide is for the person who installs and runs a Narsor control plane
with remote backends (Kubernetes first), and for the developer who uses it
from the CLI and the TUI. It describes what the code in this repository does
today; where something is not supported yet it says so.

Contents:

1. [Architecture](#1-architecture)
2. [Server modes: trusted and network](#2-server-modes-trusted-and-network)
3. [Catalogue: backends, profiles, runtime, repositories](#3-catalogue-backends-profiles-runtime-repositories)
4. [Secrets](#4-secrets)
5. [Installing the Kubernetes backend](#5-installing-the-kubernetes-backend)
6. [Enrolling a controller](#6-enrolling-a-controller)
7. [Controller credentials: rotation and compromise](#7-controller-credentials-rotation-and-compromise)
8. [Image contracts](#8-image-contracts)
9. [Task lifecycle](#9-task-lifecycle)
10. [Scheduling](#10-scheduling)
11. [Using it: CLI and TUI](#11-using-it-cli-and-tui)
12. [Smoke tests](#12-smoke-tests)
13. [Known limitations](#13-known-limitations)
14. [A computer as a backend](#14-a-computer-as-a-backend)

---

## 1. Architecture

```text
 TUI / CLI / Web ──REST + SSE──▶ control plane (narsor-server)
                                    │  owner API      /control/v1, /auth/v1
                                    │  controller API /controller/v1
                                    │  runner API     /runner/v1
                                    │
                                    └─ one durable volume: orchestration records,
                                       event logs, controller identities, owner
 controller (next to the backend) ──outbound HTTPS──▶ control plane
   ├─ narsor-controller local (trusted mode: the daemon's child)
   │    └─ one narsor-runner process per task on this machine
   └─ narsor-controller kubernetes ─▶ native API ─▶ one Pod + one PVC per task
                      init container: copies the runtime bundle to /opt/narsor
                      main container: the repository's base image, runs
                                      /opt/narsor/bin/narsor-runner
                      runner ──outbound HTTPS──▶ control plane (/runner/v1)
```

| Part | Holds | Never holds |
| --- | --- | --- |
| **Control plane** (`narsor-server`) | The authoritative orchestration state: task assignment, desired lifecycle and generation, owner commands, the scheduler's queue, controller leases, the *last observed* runner and backend summaries, a durable per-task event log | Workspace files, raw conversation transcripts, secret values |
| **Controller** (`narsor-controller`) | Its own identity (`nsk.` credential) and the backend's native credentials | Any user token; any task state of its own |
| **Runner** (`narsor-runner`, inside the task Pod) | The task's real work state on **task storage** (the PVC): engine files, workspace, private `$HOME`, conversation records | Anything central — it reports cursors and summaries only |
| **Task storage** | The authoritative work state of one task, surviving pause/resume | It is not a backup; archive deletes it |

Rules that follow from this split:

* Clients talk to the control plane only. No request a client makes carries
  a backend address, a runner endpoint or a backend credential; the control
  plane relays conversation pages and input to the runner.
* Controllers and runners connect **outbound** to the control plane. Nothing
  connects into a task Pod; the controller never uses `exec`, `attach` or
  `port-forward`.
* Losing the control plane does not stop a running task. The runner keeps
  working and reports a later cursor when it can reach the control plane
  again; meanwhile clients see the last known state marked stale.
* The control plane has one writer and one durable volume. No external
  database, queue or object store is needed. Run exactly one control plane
  per state directory.

The daemon serves the control plane and runs no workflow itself. The `local` backend has a controller like every
other backend: `narsor-controller local`, a separate process that enrolls and
talks `/controller/v1` over HTTP. In trusted mode the daemon starts it as its
child with the state and work roots (`--state-root`, `--work-root`) and
supervises it. At every start it passes a short-lived enrollment code, which
the controller uses only when it has no credential of its own (a first start,
or a wiped controller state):

* the daemon becomes discoverable (`{state}/run/daemon.json`) only after this controller
  holds a lease of its own — a newer `epoch` than the one before its start;
  it gives up after 10 s, and the start fails with the last lines the
  controller wrote;
* the controller reads the configuration file that won the daemon's search
  (`--config <file>`, or `--no-config` when none did) and gets only the
  daemon's `NARSOR_GLOBAL__*` and `NARSOR_CONTROLLER__*` variables; the
  enrollment code reaches it only as
  `NARSOR_ENROLLMENT_CODE`, and never reaches a runner;
* its log lines are in the daemon's log, prefixed with `narsor-controller:`;
  `RUST_LOG` follows the daemon's log level;
* a controller that dies is started again (1 s, doubled up to 30 s) with the
  same identity; running tasks keep their runners;
* on stop the daemon sends the controller `SIGTERM`, waits up to 10 s for the
  lease release, then sends `SIGKILL`, and only then closes the API; a
  controller whose daemon was killed stops on its own;
* one controller per credential: it holds `<credential>.lock` beside the
  credential and waits up to 7 s for a predecessor.

`narsor-server`, `narsor-controller` and `narsor-runner` must be installed in
one directory; the daemon looks for the controller only next to itself, never
on `PATH`. In network mode the daemon starts no local controller. Remote tasks
on any backend use the same owner API.

## 2. Server modes: trusted and network

The mode is a setting, never inferred (`narsor-cli config show` lists it). A
configuration that does not hold up stops the daemon with a message naming
every problem.

| | `trusted` (default) | `network` |
| --- | --- | --- |
| For | one person on one machine | a shared, reachable control plane |
| Listens on | loopback only; a wildcard, IPv4-mapped or non-loopback bind is refused | any address, behind a TLS-terminating proxy |
| Users prove | the random per-process token in the `0600` discovery file `{state}/run/daemon.json` | an OIDC access token of the configured issuer and audience |
| Owner | the local token holder | one OIDC identity `(issuer, subject)` |

### Trusted mode

Nothing to configure. `narsor` commands discover the daemon (or start one)
through the discovery file, which must belong to you with mode `0600`.

### Network mode

```yaml
# ~/.config/narsor/config.yaml (or NARSOR_SERVER__<KEY> environment variables,
# e.g. NARSOR_SERVER__OIDC__ISSUER)
server:
  mode: network
  bind: 0.0.0.0:8080                 # what the proxy connects to
  owner_subject: ""                  # optional: bind the owner by config
  cors_allowed_origins: []           # browser origins allowed to call the API
  oidc:
    issuer: https://login.example.com/realms/dev
    audience: narsor-api             # the token's `aud` must contain this
    client_id: narsor-cli            # optional: publish the login configuration
    client_scopes: []                # optional, see oidc-login.md
    client_extra_params: []          # optional, key=value
    client_redirect_uri: ""          # optional, a loopback http:// URI
  tls:
    termination: proxy
    trusted_proxies:                 # IPs or CIDRs of the proxy; never "everything"
      - 10.0.0.12
```

In network mode the server refuses to start without `server.oidc.issuer`,
`server.oidc.audience`, `server.tls.termination: proxy` and
`server.tls.trusted_proxies`, and it reports all the missing ones at once.
In trusted mode leave the `oidc` and `tls` groups out: the server refuses a
setting that it would ignore.

**OIDC.** Tokens are validated against the issuer's discovery document and
JWKS (refreshed on an unknown key id, rate-limited), with exact issuer and
audience, an asymmetric algorithm allow list (no `none`, no HMAC), signature,
`exp`/`nbf` and a 30 s leeway. The owner is identified by the immutable pair
`(iss, sub)` — never by e-mail or name.

**Owner.** Either set `server.owner_subject` (the owner is bound at startup), or
leave it empty: the daemon then prints a one-time **claim code** and stores it
`0600` at `{state}/narsor-server/auth/claim-code`. The first user who presents a valid
token together with the code owns the installation:

```bash
export NARSOR_SERVER=https://narsor.example.com
export NARSOR_TOKEN_FILE=~/.cache/narsor/token     # see "Tokens" below
narsor-cli auth claim <code>
narsor-cli auth whoami
```

The claim is atomic and the code is spent by it; every other identity gets
`403` on every owner route. In v1 the owner is also the operator (controller
enrollment and revocation).

**Trusted proxy and TLS.** In network mode the daemon speaks plain HTTP and
accepts requests only from `server.tls.trusted_proxies`, and only when the proxy says
the client spoke HTTPS. The proxy must:

* terminate TLS and set `X-Forwarded-Proto: https` on **every hop** — with a
  chain of proxies each one appends, and the daemon accepts the request only
  when every listed scheme is `https`;
* not rewrite the path, the query or the body (controller requests are
  signed over method, path with query, and body);
* pass the `Authorization` header unchanged;
* allow long-lived responses without buffering for
  `GET /control/v1/events/stream` (SSE): disable response buffering and use a
  read timeout well above the 15 s keep-alive interval. A stream also ends
  when the token it was opened with expires; clients reconnect with a fresh
  token and resume from their cursor.

**CORS.** Empty `server.cors_allowed_origins` sends no CORS headers at all, so
browsers refuse every cross-origin call. List exact origins
(`https://narsor-web.example.com`) only for a web client you run.

**Tokens for clients.** The CLI and TUI never take a token on the command
line. They read, in this order: `--token-file` / `NARSOR_TOKEN_FILE` (a file
your token helper keeps fresh), `--token-command` / `NARSOR_TOKEN_COMMAND`
(a command printing a token, e.g. `oidc-token narsor`), `NARSOR_TOKEN`
(a fixed token), or the login store that `narsor-cli auth login` writes.
With `server.oidc.client_id` set, the server publishes its login
configuration and a user needs no token helper: see
[the login configuration](oidc-login.md). After a `401` the file or command is read again and the
request retried once; a `403` (not the owner, or not through the proxy) is
never retried. The server URL must be `https://` (plain `http://` is
accepted for a loopback host only).

## 3. Catalogue: backends, profiles, runtime, repositories

Everything below lives under the catalogue directory (`server.catalog`) of the
control plane and is read when a task is **created**: the result is sealed
into the task's launch spec. It is read again for that task only when the
owner refreshes the task's environment (`narsor-cli task refresh-env
<task>`), which seals the environment again under a new generation and
keeps the workflow, inputs and workspace (see
[Updates](updates.md#update-to-the-environment-refresh)).

| What | File |
| --- | --- |
| Backends | `{catalog}/backends/{id}.yaml` |
| Profiles | `{catalog}/profiles/{id}.yaml` |
| Runtime bundle and tool images | `{catalog}/runtime/runtime.yaml` |
| Repository base image (deprecated) | `{catalog}/repositories/{id}.yaml`, key `base_image` |
| Workflow image | workflow `globals.image` |
| Global task image (fallback) | `{catalog}/runtime/runtime.yaml`, key `task_image`; its scripts in `{catalog}/runtime/components/` |
| Default backend / profile | settings `server.defaults.backend` (default `local`), `server.defaults.profile` (default `default`); the owner can override the backend at runtime |
| Automations and queues | `{catalog}/automations/{name}/` (`automation.yaml`, `check.sh`, optional `in.sh`, `out.sh`), `{catalog}/queues/{name}.yaml`; read at every run, not sealed into a task (see [Automations and queues](../user/observers.md#2-the-catalogue-files)) |

### Backend

```yaml
# {catalog}/backends/k8s.yaml
kind: kubernetes            # kubernetes | local | fake
trust_scope: dedicated      # workstation | dedicated | shared
capabilities:
  pause_resume: true
  persistent_storage: true
  archive: true
limits:
  max_concurrent_tasks: 3   # slots; see "Scheduling"
  default_resources: { cpu_millicores: 1000, memory_mib: 2048 }
  max_resources:     { cpu_millicores: 4000, memory_mib: 8192 }
  # optional slot-release periods, in whole seconds (1 to 86400); defaults shown
  slot_release_grace_secs: 300           # wait before a task in a transient state frees its slot
  slot_release_read_extension_secs: 180  # what a read of the task's details adds to that wait
  slot_reader_idle_secs: 120             # idle time after which the read-only runner of a stopped task is removed
  usage_wait_retry_secs: 900            # a task stopped on a harness usage limit without a reset time tries again after this
  usage_wait_margin_secs: 60             # what is added to a reported reset time before the task resumes
harnesses: [claude-code, codex]   # optional allow list
secret_delivery: platform         # none | platform
secrets:
  - name: github-token            # what profiles and repositories refer to
    tool: gh
    key: narsor-github/token      # Kubernetes: <secret-name>/<key> in the task namespace
    delivery: !env GH_TOKEN       # or: !file .config/gh/token  (relative to the private HOME)
```

### Profile

```yaml
# {catalog}/profiles/default.yaml
version: 3                 # bump on every change: it is part of the environment identity
harness: claude-code       # optional
settings: {}               # allowed settings
skills: []
tools: [gh]                # tool images from runtime/runtime.yaml
secrets: [github-token]    # names of backend secrets this profile may use
```

### Runtime catalogue

```yaml
# {catalog}/runtime/runtime.yaml
bundle: ghcr.io/OWNER/narsor-runtime@sha256:<64 hex>   # "runtime" in the release's images.json
tools:
  gh: registry.example/tools/gh@sha256:<64 hex>        # tool images are your own
```

Every release publishes the bundle and the other Narsor images and lists
them by digest in `images.json` (see
[Container images](installation.md#container-images)).

### Task image precedence and digest policy

Every remote task needs a base image; a task without one is refused before
anything is queued. The image of a task is the first of:

1. a step's own `image` (not supported on Kubernetes in v1, see
   [Repository base image](#repository-base-image));
2. the workflow's `globals.image`;
3. the repository's `base_image` — **deprecated**: it still works and logs a
   warning at task creation; move the image to `globals.image` or to the
   global task image;
4. the global `task_image` of `runtime.yaml`: the **built task image** when
   it has `components`, its `base` otherwise. A backend that runs images
   builds nothing: build the image on your own computer or in CI with
   `narsor-cli image build --push <registry-prefix>`, which pushes it and
   records it in `runtime.yaml` as `task_image.built` (see
   [The same image on Kubernetes](../user/local-docker.md#the-same-image-on-kubernetes)).
   Task creation refuses:
   * `task_image_needs_build` — components, but no `built` record;
   * `task_image_stale` — the `built` record was made from another
     `base` or other components (its `fingerprint` does not match): build
     again and update the catalogue;
   * `task_image_home_unsupported` — a component has `home`: there is no
     host to copy files from. Install the files in the image or deliver
     them as a secret file.

   Every secret of the task image (`task_image.secrets` and each
   component's `secrets`) must be a backend secret, see §4.

```yaml
# {catalog}/repositories/api.yaml (narsor-cli repo add …, then edit)
remote: https://github.com/acme/api.git
base_image: ghcr.io/acme/api-dev@sha256:<64 hex>      # deprecated, still read
git_credential: github-token     # optional: backend secret used for the clone

# {catalog}/runtime/runtime.yaml — the last fallback
task_image:
  base: ghcr.io/acme/dev@sha256:<64 hex>
  components:
    - { name: glab, install: components/glab/install.sh }
  # written by `narsor-cli image build --push registry.example/team`
  built: { image: "registry.example/team/narsor-task-image@sha256:<64 hex>", fingerprint: "<64 hex>" }
```

**A tag needs a digest on Kubernetes.** Every image of an image-running
backend goes through the digest policy: the default `pinned` policy refuses
a reference without `@sha256:…`, and `digest_policy: resolve` needs a tag
resolver, which the shipped control plane does not have (it refuses every
tag with "pin the image as 'name@sha256:…'"). Write images by digest. The
local Docker mode is different: it lets `docker` pull a tag of
`task_image.base` itself.

A workflow's `globals.image` overrides the repository image. Digests are
recorded in the task's `ResolvedEnvironment`; a later change of any
component affects only tasks created afterwards and tasks whose environment
the owner refreshes. Two tasks with the same
images, bundle, tools, profile and harness have the same
`environment_identity`. The harness recorded there is the task's fallback, not
a pin: a running task follows the installation's default harness (see
"Scheduling").

### The catalogue in a ConfigMap

When the control plane runs in a Pod, the catalogue can come from one
ConfigMap, `narsor-catalog`, copied into `server.catalog` by the instance
chart's init container (`deploy/helm/narsor-instance/files/catalog-init.sh`)
at every start of the Pod. The chart seeds the ConfigMap once; after that it
belongs to the user, and no upgrade replaces it. Edit it with `kubectl` and
apply the edit with `kubectl rollout restart deploy/narsor-server`. A
ConfigMap key cannot hold `/`, so the key names the target file:

| ConfigMap key | Catalogue file |
| --- | --- |
| `backend-{id}.yaml` | `backends/{id}.yaml` |
| `profile-{id}.yaml` | `profiles/{id}.yaml` |
| `workflow-{name}.yaml` | `workflows/{name}.yaml` |
| `automation-{name}--{file}` | `automations/{name}/{file}`, where `{file}` is `automation.yaml`, `check.sh`, `in.sh` or `out.sh` |
| `queue-{name}.yaml` | `queues/{name}.yaml` |
| `runtime.yaml` | `runtime/runtime.yaml` |
| any other key | the same name at the catalogue root |

The init script splits an automation key at its last `--`: the file names
have no `--`, so an automation name may have one. It empties
`automations/` and `queues/` before the copy, so an automation or a queue
removed from the ConfigMap is gone after the next start. It never touches
`repositories/`: the repository registry that `narsor-cli repo add` writes
stays on the server's volume. The ConfigMap does not carry
component scripts, and needs none: a global task image with components
needs its `built` record (see above), and the scripts stay on the machine
that runs `narsor-cli image build`. A queue is used
only when every automation it names is complete; the problems are shown in
the queue views (`narsor-cli queue list`). To add the example catalogue
([`examples/catalog/`](../../examples/catalog/)), add one key per file
with that scheme, for example
`kubectl -n narsor-u-alice create configmap narsor-catalog --from-file=queue-<name>.yaml=<file> … --dry-run=client -o yaml | kubectl apply -f -`
(keep the seeded keys).

The values of the automations' secrets are not in the ConfigMap: see
"Observer secrets" in §4.

## 4. Secrets

* The control plane stores **references only** (`name`, `tool`, `key`,
  `delivery`); no API response, event, log or launch spec carries a value.
* Delivery is either an environment variable of the runner process
  (`!env NAME`; `PATH`, `HOME`, `USER`, `SHELL` are reserved) or a file under
  the task's private `$HOME` (`!file relative/path`).
* On Kubernetes the values are ordinary Secrets in the user's dedicated
  Narsor namespace (`narsor-user` in the samples). The controller can
  *create* only its per-incarnation launch Secrets and can neither read nor
  list Secrets; which Secrets a task Pod may mount is fixed by the admission
  policy's `allowedSecrets` (`secret-name/key` pairs).
* Secrets are mounted read-only and recreated on every Pod start; they are
  never copied into the workspace, the task storage or the control plane.
  Their validity and rotation are the owner's and the tool provider's
  responsibility.
* **Task image secrets are backend secrets.** On a backend that runs images,
  each name in `task_image.secrets` and in a component's `secrets` of
  `runtime.yaml` must be registered in `backends/<id>.yaml` `secrets`
  (which gives its `key`, `secret-name/key`), and that `secret-name/key`
  must be in `allowed_secrets` and the admission ConfigMap. The delivery
  (`env` or `file`) comes from `runtime.yaml`: the image knows where its
  tool reads the value. A name that the backend does not register refuses
  task creation with `unregistered_secret`, naming the secret and the
  component.

**Observer secrets are a separate scope.** The secrets of the catalogue's
[automations](../user/observers.md) are not backend secrets: a task, a
backend or a profile cannot use them, and an automation cannot use a
backend secret. An automation names its secrets in `automation.yaml`
(`secrets: [{name, env}]`). The values are files in the secrets directory
of the observer worker (`server.observer.secrets_dir`), one flat directory with
one file for each name, readable by the server's user only (see
[installation](installation.md#run-the-observer-worker)). For each run the
worker gives the script only the secrets its automation declares, as
environment variables, and masks their values in the logs it reports.

On Kubernetes, keep the values in one Secret whose keys are the secret
names (`kubectl create secret generic narsor-observer-secrets
--from-file=gitlab-token=…`). Do not point `server.observer.secrets_dir` at the
Secret volume: a Secret volume is open to all users of the Pod, and the
worker refuses such a directory. Copy the files in the init container into
a `0700` directory on an in-memory `emptyDir` (mode `0600` files), and set
`server.observer.secrets_dir` to it, as `deploy/kind/server.yaml` does. Mount the
Secret with `defaultMode: 0440` so the Pod's user reads it through
`fsGroup`. A change of the Secret applies at the next start of the Pod.

## 5. Installing the Kubernetes backend

Two Helm charts install Narsor on Kubernetes: `deploy/helm/narsor-platform`
once per cluster, and `deploy/helm/narsor-instance` once per user. Each user
gets one independent instance (server and controller) in a namespace of
their own, `narsor-u-<user>`.

### 5.1 Requirements

* Kubernetes **1.30 or newer** (ValidatingAdmissionPolicy v1) with Pod
  Security Admission;
* Helm **3.14 or newer**;
* a volume provisioner for the task StorageClass, or an existing class with
  `reclaimPolicy: Delete`;
* a network plugin that enforces NetworkPolicies. Without one, only the
  authorization of each route protects the server's internal port (see
  "Two listeners" below);
* the Narsor images by digest (see
  [Container images](installation.md#container-images)).

### 5.2 Roles

The Narsor **administrator** installs and keeps the platform; the **user**
(a developer) configures and uses their own instance.

| The user, with the built-in `admin` role bound in their namespace | The administrator (protects the cluster and shared cost) |
| --- | --- |
| Secrets: Git tokens, harness profile, any secret their images need | the Namespace object and its labels (Pod Security `restricted`, `narsor.dev/admission`) |
| the catalogue: `runtime.yaml`, profiles, workflows, automations, queues, repositories | `ResourceQuota` and `LimitRange` (the `admin` role can only read them) — the cost ceiling |
| backend limits and task resources, within the quota | the shared admission policies, the gateway, the Ingress |
| the admission parameters `narsor-admission` (allowed registries and secrets) | blocking task traffic to other in-cluster services, if the organisation wants it |
| images, `imagePullSecret`s, restarts, logs | the Narsor version and fleet updates |

A **cluster administrator** installs `narsor-platform` once. The **Narsor
administrator** installs one `narsor-instance` release per user; this needs
no cluster-scoped object per user. The admission policy protects the user's
secrets from their own controller if it is compromised; it does not protect
the cluster from the user, so its parameters are the user's. Do not make
users members of a shared Rancher Project: bind each user only in their own
namespace.

### 5.3 The platform (cluster administrator, once)

```bash
helm install narsor-platform deploy/helm/narsor-platform \
  -n narsor-system --create-namespace \
  --set storageClass.provisioner=<your provisioner, e.g. rancher.io/local-path>
```

| Value | Default | Use |
| --- | --- | --- |
| `storageClass.create` | `true` | create the task StorageClass; `false` when the cluster already has a class with `reclaimPolicy: Delete` |
| `storageClass.name` | `narsor-delete` | the class name (also of an existing class); give it to every instance as `storageClass` |
| `storageClass.provisioner` | `""` | required when `create` is true; the chart fails without it |
| `storageClass.volumeBindingMode` | `WaitForFirstConsumer` | |
| `storageClass.parameters` | `{}` | provisioner parameters |

The chart installs the three `ValidatingAdmissionPolicy` objects
(`narsor-task-pods`, `narsor-task-storage`,
`narsor-controller-delete-guard`) with **one shared binding per policy**,
the optional StorageClass, and the ClusterRole
`narsor-controller-storageclasses` (read the task class only) bound to the
group `system:serviceaccounts`. Task Pods mount no token, so the task
account cannot use that grant.

The two parameterized bindings take their parameters from the namespace of
the request (the ConfigMap `narsor-admission`, no `paramRef.namespace`), and
they cover only the namespaces with the label `narsor.dev/admission:
enforce`, which the instance chart sets on every Narsor namespace. Each
policy is evaluated only for requests made by that namespace's
`narsor-controller` ServiceAccount, so the controller and its state PVC can
share the namespace with tasks without trusting labels that a compromised
controller could omit. **A labelled namespace without `narsor-admission`
is denied** every Pod and PVC creation — the controller's included, and also
the server's and the controller's own Pods: the API server looks up the
parameters before it checks who asks. The label selector is what keeps this
from denying every Pod of the cluster. The delete guard has no parameters
and binds every namespace.

### 5.4 An instance (Narsor administrator, per user)

```bash
helm install narsor-alice deploy/helm/narsor-instance -n narsor-system \
  --set user=alice \
  --set images.server=ghcr.io/OWNER/narsor-server@sha256:… \
  --set images.controller=ghcr.io/OWNER/narsor-controller@sha256:… \
  --set images.runtime=ghcr.io/OWNER/narsor-runtime@sha256:… \
  --set images.taskBase=ghcr.io/OWNER/narsor-task-base@sha256:… \
  --set oidc.issuer=https://issuer.example \
  --set oidc.audience=narsor-api \
  --set 'server.trustedProxies={10.42.0.0/16}' \
  --set 'owner.kubeSubjects[0].kind=User' \
  --set 'owner.kubeSubjects[0].name=alice@example.com' \
  --set 'owner.kubeSubjects[0].apiGroup=rbac.authorization.k8s.io'
```

**Create `narsor-admission` first.** The shared bindings deny every Pod and
PVC in a labelled namespace until the API server has seen that namespace's
`narsor-admission` ConfigMap. When `helm install` creates it together with
the PVCs, a PVC can be denied with "no params found" and the install fails.
Create the namespace (with Helm's adoption metadata, so the release can
take it over) and the ConfigMap before the first install; the chart then
skips the ConfigMap, because it already exists. Or, after such a failure,
run the same `helm upgrade --install` again:

```bash
kubectl create namespace narsor-u-alice
kubectl label namespace narsor-u-alice app.kubernetes.io/managed-by=Helm
kubectl annotate namespace narsor-u-alice \
  meta.helm.sh/release-name=narsor-alice meta.helm.sh/release-namespace=narsor-system
helm template narsor-alice deploy/helm/narsor-instance -n narsor-system <values> \
  --show-only templates/admission-params.yaml | kubectl apply -f -
```

On a platform with many users, `narsor-admin` does all of this, and the
controller's enrollment, for you: see
[Administering Narsor on Kubernetes](administration.md). The manual path
below stays for a single instance.

The release lives **outside** the user namespace (here in `narsor-system`):
the chart owns the Namespace object and keeps it on uninstall
(`helm.sh/resource-policy: keep`), together with the user-owned objects. A
`helm uninstall` therefore removes no data; delete the namespace explicitly
to remove the instance and its volumes. The chart refuses a release in the
instance namespace.

| Value | Default | Use |
| --- | --- | --- |
| `user` | required; lowercase letters, digits and `-` (not first or last), at most 54 characters | namespace suffix |
| `namespace` | `narsor-u-<user>` | every object; must not be the release namespace |
| `namespaceLabels`, `namespaceAnnotations` | `{}` | added to the Namespace; the Pod Security labels and `narsor.dev/admission` cannot be overridden |
| `images.server`, `.controller`, `.runtime`, `.taskBase` | required, by digest | Deployments; `runtime.yaml` |
| `oidc.issuer`, `oidc.audience` | required | `server.oidc.*` |
| `oidc.clientId`, `oidc.clientScopes`, `oidc.clientExtraParams` (a map), `oidc.clientRedirectUri` | empty (no login configuration) | `server.oidc.client_*`; see [the login configuration](oidc-login.md) |
| `server.trustedProxies` | required, non-empty list | `server.tls.trusted_proxies` |
| `server.ownerSubject` | `""` | `server.owner_subject` when set |
| `server.publicPort`, `server.internalPort` | `8080`, `8081` | binds, container ports, Service |
| `server.resources`, `controller.resources` | requests `50m/128Mi`, limit `1Gi`; requests `50m/64Mi`, limit `256Mi` | containers |
| `server.extraContainers`, `server.extraVolumes` | `[]` | appended to the server Pod |
| `persistence.storageClassName` | `""` (cluster default) | server and controller state PVCs |
| `persistence.serverSize`, `persistence.controllerSize` | `1Gi`, `16Mi` | PVCs |
| `storageClass` | `narsor-delete` | task PVCs: `backend.yaml` and `narsor-admission` |
| `backend.id` | `k8s` | catalogue `backend-<id>.yaml`, `server.defaults.backend` |
| `backend.maxConcurrentTasks`, `.defaultResources`, `.maxResources`, `.storageMib`, `.harnesses`, `.startTimeoutSecs` | `2`, `{cpuMillicores: 1000, memoryMib: 2048}`, `{2000, 4096}`, `10240`, `[claude-code]`, `900` | seeded `backend.yaml` and catalogue backend |
| `backend.allowedRegistries` | `[]` | added to the registry prefixes of `images.runtime` and `images.taskBase` |
| `backend.allowedSecrets`, `backend.profileSecret` | `[]`, `""` | seeded `backend.yaml` and `narsor-admission` |
| `catalog.files` | `{}` | extra keys of the seeded catalogue (key scheme in §3) |
| `seed` | `true` | render the user-owned objects that do not exist yet (below) |
| `owner.kubeSubjects` | `[]` | RoleBinding `narsor-owner` to the ClusterRole `admin`; none when empty |
| `bootstrapEnrollment.secretName` | `narsor-bootstrap-enrollment` | the controller's `NARSOR_ENROLLMENT_CODE` and the server's `server.bootstrap_enrollment.code_file` (key `code`, optional) |
| `bootstrapEnrollment.backend`, `bootstrapEnrollment.name` | `""` (= `backend.id`), `narsor-controller` | `server.bootstrap_enrollment.backend` and `.name` |
| `gateway.namespace`, `gateway.serviceAccount`, `gateway.podLabels` | `narsor-system`, `narsor-gateway`, `{app.kubernetes.io/name: narsor-gateway}` | the gateway's scale RoleBinding and NetworkPolicy peer |
| `quota.enabled`, `quota.hard` | `true`; `requests.cpu: 4`, `requests.memory: 8Gi`, `requests.storage: 200Gi`, `persistentvolumeclaims: 20`, `pods: 20` | ResourceQuota `narsor-quota` |
| `limitRange.enabled`, `.defaultRequest`, `.default` | `true`; `100m/128Mi`; `1/1Gi` | LimitRange `narsor-limits` |
| `networkPolicies.enabled` | `true` | the three NetworkPolicies below |
| `networkPolicies.publicFrom` | `[]` = the gateway | peers allowed to the public port (until the gateway exists: the ingress controller) |
| `networkPolicies.taskEgress.blockedCidrs` | the private ranges and `100.64.0.0/10` | not reachable from task Pods, in addition to `169.254.0.0/16` (cloud metadata), `127.0.0.0/8`, `0.0.0.0/8` and `224.0.0.0/4`, which are always blocked unless an `extraTo` rule allows them |
| `networkPolicies.taskEgress.extraTo` | `[]` | extra egress rules for tasks (internal Git hosts); egress rules are a union, so an `ipBlock` here re-opens what the blocked lists close |
| `networkPolicies.dnsNamespace` | `kube-system` | task DNS egress |

The namespace gets Pod Security `restricted`, the controller's
ServiceAccount, Role and RoleBinding, the task ServiceAccount `narsor-task`
(no token, no RBAC), the server and the controller with their PVCs, the
Service `narsor-server`, the Role `narsor-gateway` (scale the two
Deployments through `deployments/scale`, write its own state ConfigMap
`narsor-gateway-state`, read the Secret `narsor-gateway-secret`; it cannot
change a Pod template),
the quota and the LimitRange. The
Deployments render no `replicas`, so an upgrade never wakes a sleeping
instance.

**NetworkPolicies.** `narsor-server-public` lets only the gateway (or
`publicFrom`) reach the public port; `narsor-server-internal` lets Pods of
the namespace and the gateway reach the internal port; `narsor-task-egress`
lets task Pods reach the server's internal port, DNS, and addresses outside
`blockedCidrs`. The `admin` role may edit NetworkPolicies, so these bind the
user only by default: an organisation that must keep agents away from other
services enforces that at cluster level (AdminNetworkPolicy, Calico or
Cilium cluster-wide policies).

### 5.5 Two listeners

The server listens on two ports (`server.bind` and `server.internal.bind`):

| Port | Serves | Checks |
| --- | --- | --- |
| `public` (8080) | owner routes, `/auth/v1`, and `/controller/v1`, `/runner/v1` for controllers outside the cluster (§14) | the trusted-proxy check (`X-Forwarded-Proto: https` from `server.tls.trusted_proxies`), then each route's own credential |
| `internal` (8081) | `/controller/v1`, `/runner/v1`, `/observer/v1`, `GET /internal/v1/ready` | no proxy check; each route checks its own credential (signed controller requests, per-task runner credentials, the observer worker key and run tokens) |

The Service `narsor-server` has both ports. The controller and the task Pods
use `http://narsor-server.<namespace>.svc:8081`; the readiness probe is
`GET /internal/v1/ready`. The observer worker uses
`http://127.0.0.1:8081` (no `server.observer.server_url`). Set
`server.trustedProxies` to the pod CIDR of the gateway or, until the gateway
exists, of the ingress controller. On a multi-user platform owner traffic
reaches the server only through the gateway
([The gateway and sleeping instances](gateway.md)), by default at
`https://<user>.<base-domain>` — one browser origin per user; the
`/u/<user>` path mode shares one origin between users and suits only a
single user or users who trust each other. The Ingress needs no
settings for event streams beyond its own read timeouts and buffering. An owner route on the internal port, and
an observer or `/internal/v1` route on the public port, answer `404`.

### 5.6 User-owned objects

The ConfigMaps `narsor-catalog` (§3), `narsor-admission` and
`narsor-controller-config` (`backend.yaml`) are **seeded once and then owned
by the user** (the gateway's `narsor-gateway-state` is seeded and kept the
same way): the chart renders each only when `seed` is true and no object
of that name exists yet, and always with `helm.sh/resource-policy: keep`. An
upgrade never replaces or deletes them. The user edits them with `kubectl`,
together with their Secrets (Git tokens, the Claude profile, observer
secrets in `narsor-observer-secrets`), and restarts the Deployment that
reads them (`kubectl rollout restart deploy/narsor-server` for the
catalogue, `deploy/narsor-controller` for `backend.yaml`).

**One StorageClass name everywhere.** The dedicated class (by default
`narsor-delete`, from the platform chart) must have `reclaimPolicy: Delete`, because archive must
destroy the task storage. Use the same name in:

* `backend.yaml` → `storage_class` (controller ConfigMap);
* `narsor-admission` ConfigMap → `storageClass`.

The controller checks the class's reclaim policy before it creates or
deletes a PVC; a class that retains data leaves archive visibly failed
rather than claiming success.

**Keep `backend.yaml` and `narsor-admission` in step:**

| backend.yaml | narsor-admission | Note |
| --- | --- | --- |
| `workload_service_account` | `workloadServiceAccount` | `narsor-task` |
| `storage_class` | `storageClass` | reclaimPolicy Delete |
| `allowed_registries` | `allowedRegistries` | comma-separated prefixes, **each ending in `/`** |
| `allowed_secrets` | `allowedSecrets` | `secret-name/key`, matching the backend record's `secrets[].key` |
| `claude_profile_secret` | `profileSecret` | Optional dedicated Claude profile Secret; mounted read-only into every Claude Code runner |
| `claude_profile_files` | — | Optional list of `secret-key=relative/path` mappings for settings, auth, MCP, plugins and skills files (default: the key `settings.json` at `settings.json`) |

Other `backend.yaml` keys: `namespace`, `storage_mib` (PVC size, default
10240), `run_as_user` / `run_as_group` / `fs_group` (default 1000),
`start_timeout_secs` (default 900: how long a Pod may take to report ready
before it counts as lost), `harness_home` (below).

When `claude_profile_secret` is set, every Claude Code runner Pod mounts the
configured files from that dedicated Secret read-only. For example:

```yaml
claude_profile_secret: narsor-claude-profile
claude_profile_files:
  - settings=settings.json
  - auth=.credentials.json
  - mcp=.mcp.json
  - review-skill=skills/review/SKILL.md
```

Each left-hand value is a Kubernetes Secret key; each right-hand value is a
relative path in Claude's configuration directory. Include the
authentication, settings, MCP, plugin and skill files Claude Code needs in
this Secret; do not include task session history.

The mount is the profile's *source*; the task's private
`$HOME/.claude` on the PVC is its *work directory*, exported as
`CLAUDE_CONFIG_DIR`. Before every start of Claude Code the runner merges the
source into the work directory, file by file, against the copy of the
source it saw at the previous start (kept in `narsor/claude-profile/` on the
PVC):

* a file the harness did not change takes the Secret's version, so a new
  OAuth login reaches resumed tasks;
* a file the Secret did not change keeps the harness's version;
* a file changed on both sides: `.credentials.json` is taken from the
  Secret whole; other JSON files (`settings.json`, `.claude.json`, plugin
  registries) are merged key by key, lists such as permission rules are
  united, and a value changed on both sides is the Secret's; any other file
  is the Secret's;
* files the Secret never had (sessions, history, todos) are left alone.

The volume's own entries (`..data`, `..<timestamp>`) are not part of the
profile. Profile files are written readable by their owner only. Nothing is
ever written back: changes a task's harness makes stay in that task.
`harness_home.claude_profile_source` is set from `claude_profile_secret` and
may not be set by hand. Set the same name in the admission ConfigMap's
`profileSecret`. The controller Role does not name it: the controller can
neither read nor update any Secret.

**Editing the profile.** You edit the profile Secret on your own computer
with `narsor-cli harness-profile edit`. It needs `kubectl` with a context
that may get, create and update Secrets and get ConfigMaps in the namespace
(the namespace `admin` role has these rights), and Claude Code (`claude`, or
name it with `--claude-command`). No part of Narsor with Kubernetes rights
runs a harness, and task Pods have no Kubernetes access at all.

```bash
narsor-cli harness-profile edit --namespace narsor-user
```

It reads `claude_profile_secret`, `claude_profile_files` and `namespace`
from `backend.yaml` in the ConfigMap `narsor-controller-config`
(`--config-map`), or from a file (`--backend-config`). The namespace is
`--namespace`, else the configuration's, else that of the kubectl context
(`--context`). The session:

1. reads the Secret (a missing Secret is an empty profile, created when you
   save) and writes each mapped key at its path in a private directory
   under the system's temporary directory (`--session-parent`). When the
   stored profile already makes Claude Code run programs (the warnings of
   step 4), it shows them and asks before Claude Code starts; `--yes` does
   not answer this question, `--trust-stored-profile` does;
2. runs Claude Code in your terminal with that directory as
   `CLAUDE_CONFIG_DIR`, an empty private `HOME` and none of your
   environment but the terminal's (no API key, no kube credentials); make
   your changes and close it;
3. collects the profile files — the mapped paths, plus `settings.json`,
   `settings.local.json`, `.credentials.json`, `.claude.json`, `.mcp.json`,
   `CLAUDE.md`, `skills/`, `agents/`, `commands/`, `output-styles/` and the
   plugin registries; never `projects/`, history, todos, shell snapshots or
   plugin caches;
4. shows a line diff of every changed key, with control characters escaped
   and the login's content hidden, warns about every change but the login
   and a few harmless settings (`model`, `theme`, `outputStyle`, `language`
   and the like) — permissions, hooks, MCP servers, plugins, skills, agents,
   commands, `CLAUDE.md`, mapped scripts — then asks before saving and writes
   the changed keys with `kubectl replace` (or `kubectl create`), keeping
   every other key of the Secret. The Secret goes to `kubectl` on stdin,
   never on its command line. `--yes` skips the question only when there is
   no warning, e.g. to rotate the login.

A profile file with no mapping is reported as not saved: add a
`key=path` entry to `claude_profile_files`, restart the controller (so that
task Pods mount the new key) and edit again. A mapped file you delete stays in the Secret, because task Pods mount
every mapped key. The write carries no `resourceVersion`: when the Secret was
changed outside Narsor meanwhile, the last write wins. Changes made outside
Narsor are accepted as they are. Task Pods take the new profile at their
next start, through the merge above. The session directory, login included,
is removed when the command ends.

**`harness_home`** — which `HOME` and harness configuration the runner gives
every action, passed as `narsor-runner` flags on every Pod start:

```yaml
harness_home:
  mode: private          # default: a private HOME on the task PVC; or: host
  codex_home: /mnt/codex # optional, exported as CODEX_HOME
  claude_config_dir: /mnt/claude  # optional, exported as CLAUDE_CONFIG_DIR
```

`host` is the image's own `HOME`, which is not on the task PVC: a new Pod
starts without the harness sessions of the previous one. A harness directory
must exist in the image or on a mount. Inherited `ANTHROPIC_API_KEY`,
`OPENAI_API_KEY` and `CODEX_API_KEY` never reach a harness unless the task is
given them as `env` secrets. For Claude Code on a subscription, a token from
`claude setup-token` delivered as `!env CLAUDE_CODE_OAUTH_TOKEN` needs no
writable login directory.

### 5.7 Upgrades

Upgrade the control plane before the controllers, and never re-seed:

```bash
helm upgrade narsor-alice deploy/helm/narsor-instance -n narsor-system \
  --reuse-values --set seed=false --set images.server=…@sha256:…
kubectl -n narsor-u-alice rollout status deploy/narsor-server
helm upgrade narsor-alice deploy/helm/narsor-instance -n narsor-system \
  --reuse-values --set seed=false \
  --set images.controller=…@sha256:… \
  --set images.runtime=…@sha256:… --set images.taskBase=…@sha256:…
```

`images.runtime` and `images.taskBase` reach the seeded `runtime.yaml` and
the allowed registries only at the first seed; after that, edit
`narsor-catalog` and `narsor-admission`.

The controller runs `narsor-controller kubernetes`; every argument comes
from the environment (`narsor-controller kubernetes --help` lists the
variables). `narsor-controller` without a subcommand is a usage error. The
controller's Role grants `list` and `watch` on pods: the controller watches
its own Pods so that a Pod change wakes it at once.

### 5.8 Plain manifests

`deploy/kubernetes/` is the reference the charts are tested against: the
same policies and shared bindings (a test keeps
`admission-policy.yaml` identical to the platform chart), and one instance
in the namespace `narsor-user`. To use it without Helm, install the
policies, the shared bindings and `controller-rbac.yaml`'s ClusterRole and
ClusterRoleBinding once per cluster, then per instance replace
`narsor-user` with the instance namespace and apply:

```bash
kubectl apply -f deploy/kubernetes/namespaces.yaml             # with the narsor.dev/admission label
kubectl apply -f deploy/kubernetes/workload-serviceaccount.yaml # narsor-task: no token, no RBAC
kubectl apply -f deploy/kubernetes/controller-rbac.yaml        # namespaced Role; the shared read binding
kubectl apply -f deploy/kubernetes/admission-policy.yaml       # parameters, policies, shared bindings
kubectl apply -f deploy/kubernetes/controller.yaml             # backend config, state PVC and Deployment
```

The admission parameter ConfigMap must exist before anything else is
created in the labelled namespace. In `controller.yaml`, set the Narsor
release image **by digest**, `NARSOR_CONTROL_PLANE` (the URL the controller
uses) and, when task Pods reach the control plane under another URL,
`NARSOR_RUNNER_CONTROL_PLANE`. Task Pods need network egress to that URL.

## 6. Enrolling a controller

Each controller has its own identity scoped to one backend.

1. Register the backend in the catalogue (`{catalog}/backends/k8s.yaml`).
2. As the owner, create a one-time code (shown once, expires, default 15 min):

   ```bash
   narsor-cli controller enroll-code k8s --name prod-cluster
   ```

3. Hand it to the controller (first start only). The instance chart's
   controller reads it from the Secret `narsor-bootstrap-enrollment`, key
   `code`. On a platform, `narsor-admin` makes this step automatic: it
   writes a random code to that Secret, and the server registers it at
   start (`server.bootstrap_enrollment`; see
   [Bootstrap enrollment](administration.md#bootstrap-enrollment)). The
   instance chart's server also reads this Secret, so a code you put there
   by hand is registered again at each server start, for up to 24 hours,
   until a controller of the backend exists:

   ```bash
   kubectl -n narsor-u-alice create secret generic narsor-bootstrap-enrollment \
     --from-literal=code=<code>
   kubectl -n narsor-u-alice rollout restart deploy/narsor-controller
   ```

   The controller reaches its control plane at the internal Service URL
   `http://narsor-server.<namespace>.svc:8081` (§5.5). With the plain
   manifests, the Secret is `narsor-controller-enrollment` (see
   `deploy/kubernetes/controller.yaml`).

4. On its first start the controller generates an Ed25519 key, redeems the
   code by proving possession of it, and writes its credential
   `nsk.<controller-id>.<seed>` with mode `0600` to its state volume. Later
   starts load the file and ignore any code still in the environment.
   The code reaches the controller only as `NARSOR_ENROLLMENT_CODE` or in a
   file named by `--enrollment-code-file`; `--enrollment-code <code>` is
   refused, because every user of the machine can read a process's
   arguments.
5. Delete the enrollment Secret, then check:

   ```bash
   kubectl -n narsor-u-alice delete secret narsor-bootstrap-enrollment
   narsor-cli controller list        # the identity holds the backend's lease
   ```

Every controller request is signed (method, path, query, body, timestamp,
nonce); the control plane and the controller clocks must agree within
**±60 seconds**.

## 7. Controller credentials: rotation and compromise

* **Rotation.** The controller can replace its key
  (`POST /controller/v1/key`, signed with the old key and proven by the new
  one); the old key stops working at once. Re-enrolling with a new code and
  revoking the old identity is equally valid.
* **Revocation.** `narsor-cli controller revoke <controller-id>` ends the
  identity and fences its lease immediately; queued tasks of that backend
  show `controller offline` until another controller holds the lease.

**If a controller is compromised:**

1. Revoke its identity: `narsor-cli controller revoke <id>`.
2. Rotate every Secret the admission policy lets task Pods mount
   (`allowedSecrets`) — a controller can create Pods, and Pod creation is a
   secret-injection capability even without `get secret`.
3. Rotate the controller's Kubernetes service-account token (delete the
   Pod / token Secret so a new projected token is issued) and review the
   namespace's audit log.
4. Enroll a fresh controller (section 6).

## 8. Image contracts

### Runtime bundle image

The bundle image (`runtime.yaml` → `bundle`) carries what Narsor runs in a
task under `/narsor`: at least `/narsor/bin/narsor-runner`. The init container
runs `cp -a /narsor/. /opt/narsor/` as the backend's `run_as_user`, so the
image needs `cp` and the payload must be self-contained (statically linked or
carrying its own loader and libraries). Tool images are copied the same way
under `/opt/narsor-tools`.

The published bundle (`narsor-runtime`) holds a **statically linked** runner
(musl) and nothing else — no harness. Because the runner brings no libc
dependency, any task base image that meets the contract below works, whether
it uses glibc of any version or musl (Alpine). A harness (Claude Code, Codex,
…) is not part of any published image; bring it in the task base image or as
a tool image of your own.

### Repository base image

The main container runs the task's image (see the precedence in §3) with its command replaced
by `/opt/narsor/bin/narsor-runner`. The runner checks the contract before any
work and reports a readable `base_image_contract` problem otherwise:

* supported platform and architecture, `/bin/sh` and basic tools;
* `git` and a CA bundle (`/etc/ssl/certs/ca-certificates.crt` or equivalent);
* runs as **non-root** — by default uid/gid 1000 (`run_as_user`,
  `run_as_group`, `fs_group`);
* a writable mounted `$HOME` (the runner sets a private HOME on task storage
  unless `harness_home.mode` is `host`);
* the start command can be overridden.

Task start never installs packages and never logs in interactively.

**Fixed `PATH`.** Kubernetes cannot append to an image's own `PATH`, so the
main container's `PATH` is spelled out: the runtime bundle and tool
directories first, then
`/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`. Tools an image
installs elsewhere (e.g. `/opt/conda/bin`) are not on `PATH` unless the
workflow uses absolute paths.

**Per-step images** (a state's own `image`) are not supported on the
Kubernetes backend in v1: one task runs in one container on one image.

## 9. Task lifecycle

```text
(runner state; the owner's `state` is computed from it and the execution, §10)
Queued ─▶ Provisioning ─▶ Running ─▶ PauseRequested ─▶ Stopped ─▶ (resume) Provisioning
                             │
                             └─▶ Interrupted / Unknown ─▶ (resume or start) Provisioning
                                   Unknown ─▶ (loss confirmed) Interrupted ─▶ (automatic resume) Provisioning
any state ─▶ Archiving ─▶ Archived
```

* **Pause** (the owner's, or the slot-release policy's, §10) asks the runner for a safe point; only after it acknowledges does
  the controller delete the Pod. The PVC — workspace, engine state, private
  `$HOME`, the harness the runner last switched to — stays.
* **Resume** creates a new Pod on the same PVC; nothing is cloned again.
* **Interrupted / Unknown**: the workload disappeared (a Pod that failed or
  was deleted, or Pod phase `Unknown`). Neither Kubernetes nor the controller
  restarts the Pod; the control plane **resumes an `Interrupted` task on its
  own** (D58): a new Pod on the same PVC, up to 5 consecutive attempts after
  0 s, 30 s, 2 min, 10 min and 30 min. A loss counts as consecutive when the
  runner was ready for less than 10 minutes (or never, e.g. a refused
  launch); a loss found after the controller restarted (a newer lease epoch)
  uses up no attempt — at most 5 of those in a row, after which a controller
  that keeps restarting has its losses counted like any other. Each resume leaves an `AutoResumed` event; when the
  attempts run out the task stays `Interrupted` with "could not resume
  automatically: …" and an `AutoResumeExhausted` event. Still waiting for the
  owner (`resume`, `start` or `archive`): a task lost while pausing, a task
  whose attempts are exhausted (an owner `resume`/`start` resets the count),
  and an `Unknown` task — it turns `Interrupted` only once the controller
  confirms the Pod is gone or terminated while the PVC is present; a Pod in
  phase `Unknown`, one still being deleted or a missing PVC keep it
  `Unknown`. Resumes need the backend's controller online.
  On the `local` backend a runner is marked with `NARSOR_LOCAL_WORKLOAD_UID`;
  before a resume the backend kills what is left of a dead runner's process
  group, but only while a live member of the group still carries that mark.
* **Upgrading to automatic resume**: upgrade the control plane (the daemon)
  first, then the controllers. An older control plane refuses a newer
  controller's `LossConfirmed`; the controller says so once per task in its
  log and the task stays `Unknown` until its owner acts. An older controller
  never sends it, so its `Unknown` tasks wait for the owner as before.
  Clients (CLI, TUI) built before this version cannot decode the new events
  (`AutoResumed`, `AutoResumeExhausted`) and observations (`LossConfirmed`)
  in the history and the event stream, so upgrade them together with the
  server; clients of this version and later read anything newer as
  "unrecognised" and keep going.
* **Archive** stops everything and deletes the Pod **and the PVC**. It wins
  over every other state and cannot be undone; there is no automatic
  retention cleanup.
* **Reading a stopped task (D63).** While a task is stopped (paused by the
  owner or freed by the slot policy) or interrupted, its conversation,
  events and conductor are read by a **read-only runner** (`narsor-runner
  --read-only`), on every backend. The control plane does not read the task's
  storage itself. Opening the task's details leases a reader on the task's
  record (`reader_lease`). The controller sees `reader_needed` in the
  desired state of the task and starts the reader as a workload of its own:
  on Kubernetes a second Pod `narsor-<key>-<hash>-reader` with the task's
  PVC mounted `readOnly`; on `local` a second process. The reader takes the
  storage lock like a working runner, writes nothing to the storage, and
  has its own credential (role `reader`, token prefix `nsrr.`, file
  `reader-session.json`) that the control plane refuses for every write. It
  takes no slot. Each read moves the lease later. After
  `slot_reader_idle_secs` without a read the control plane ends the lease and
  the controller removes the reader. Until the reader connects, a read
  answers `reader_starting` (a conversation page: `409
  conversation_reader_starting`). The TUI then shows "wczytywanie…" and asks
  again every 2 seconds. Any other reason (for example an archived task, or
  `Unknown`, whose runner may still hold the storage) is shown with the last
  snapshot and is not asked again in a loop.
* **Reader and work never run together.** Before the controller starts,
  provisions or archives a task, it removes the reader and waits for
  the confirmation. The command that resumes or archives the task ends the
  lease in the same record update. The storage lock is the second guard: a
  reader that finds the storage busy stops and reports it. If a reader cannot
  start (for example the admission policy refuses the Pod), the reason is in
  the **controller's log** only. The control plane answers `reader_starting`
  for as long as the lease lasts.
* Observations that are no longer current are shown as stale with their age,
  never turned into another state.

## 10. Scheduling

The slot-release periods (`slot_release_grace_secs`,
`slot_release_read_extension_secs`, `slot_reader_idle_secs`) are settings of
`limits`. Omit them to get 300 s, 180 s and 120 s. The third one,
`slot_reader_idle_secs`, is how long the read-only runner of a stopped task
(section 9) may idle before the control plane ends its lease and the
controller removes it. Each must be a whole number
from 1 to 86400; a negative or non-numeric value makes the backend file
unreadable, and 0 or more than 86400 makes the backend unusable with a clear
message. The control plane reads them again at every decision, so a change
applies without a restart.

* `server.max_concurrent_tasks` in the daemon configuration is one global task
  budget shared by every backend (default `1`; `none` is unlimited). A slot
  is held by work, not by a live process alone. Slots are held by tasks in
  `Provisioning`, `Running`, `PauseRequested`, `Interrupted`, `Unknown`,
  `Archiving`, and by an admitted `Queued` task. `Stopped` and `Archived` hold
  none. An interrupted task still blocks a slot until it is resumed
  (automatically or by the owner) or archived. The task list shows whether a
  task holds a slot (`holds_slot`), and the `slots N/M` counter counts only
  those that do.
* **Who frees a slot.** Only the control plane decides, from the execution
  state in the runner's last snapshot. A task that **completed or was
  cancelled** frees its slot at once. A task that waits for its owner (**input
  needed**) or **failed** frees it after the wait `slot_release_grace_secs`;
  opening the task's details moves that deadline later by
  `slot_release_read_extension_secs`. The control plane does not free a slot
  while an answer or an operator command of the owner waits for the runner.
  Freeing a slot is a pause issued by the policy (idempotency key
  `slot-release:<generation>`): the runner stops at a safe point, the
  controller removes the Pod or process and keeps the storage, and the freed
  slot goes to the next task in the queue. It is not a lost workload, so it
  never starts an automatic resume (D58). The deadline is kept in the task's
  record, so a restart of the daemon neither loses nor shortens it. The
  history shows `SlotReleaseScheduled` and `SlotReleased` (`terminal` or
  `grace_elapsed`).
* **A wait for a harness usage limit (D88).** When an agent step stops
  because the harness subscription has no tokens left (v1: `claude-code`),
  the step is not failed. The runner parks the execution and reports the
  wait; the control plane frees the slot at once (`SlotReleased` with the
  reason `usage_limit`), shows the task as `Paused` with the reason "usage
  limit of <harness> — resumes at HH:MM", and plans the resume: the reported
  reset time plus `usage_wait_margin_secs`, or the report time plus
  `usage_wait_retry_secs` when the harness gave no reset time
  (`UsageWaitScheduled`). At that time it resumes the task as a policy
  command (idempotency key `usage-resume:<generation>`, `UsageWaitResumed`);
  on a full backend the task waits in the queue at its own position. The
  step goes on in the same agent session. If it stops on the limit again,
  it waits again. The plan is kept in the task's record, so a restart of the
  daemon does not lose it. Automatic resume after a lost runner skips a
  waiting task. `narsor-cli task resume` resumes at once; `narsor-cli task
  pause` removes the planned resume, and the task then waits for its owner.
  The two settings are read again at every decision; each must be a whole
  number from 1 to 86400.
* **What the owner sees.** The control plane computes one `state` for each
  task: `Queued`, `Running`, `HumanNeeded`, `Paused`, `Finished`, `Error` or
  `Archived`. A task stopped to free its slot keeps the state of its work
  (for example `Finished`); `Paused` means the owner's own pause or a wait
  for a harness usage limit (D88), and `pause_reason` tells them apart. The
  runner and its resources are a separate field, `runner_state` (older
  versions called it `lifecycle`, and `Stopped` was `Paused`; both old names
  are still read).
* Every task that is not archived has a position (`rank`) in its backend's
  queue. The server computes it from the task's position key and sets the
  order of the list by it. The clients (CLI, TUI, Web UI) show tasks in that
  order and do not show the number. An archived task has `rank` 0. A new
  task joins the end; waiting tasks are admitted in that order.
  A queued task is reordered with `narsor-cli task move <task>
  --before <other> | --after <other> | --top | --bottom`, only while it is
  queued and conditional on its generation. Only a move changes the order: a
  resume, an answer, a comment, an operator command or a limit stop leaves
  the task where it was. Admitted and finished tasks keep their place in the
  list. Nothing running is ever preempted. Tasks stored by an older version
  get position keys in their current order the first time the control plane
  reads them (see [Updates](updates.md)).
* `interrupt`, `transition` and `restart-step` are operator commands for the
  runner of a `Running` task (`POST /control/v1/tasks/:id/operator-commands`).
  They are queued as events (`OperatorCommandQueued`), handed to the runner by
  its poll until it acknowledges, carried out by the runner under the Engine's
  own claim on the execution, and settled with `OperatorCommandResolved`
  (applied, or rejected with the reason). A command for a task that is not
  `Running`, whose runner is silent, or whose generation moved on is refused
  at once. A `transition` names a state a declared transition leads to; an
  override (any state) needs the current state's `allow_manual_override` and a
  `--reason`, which is recorded with the owner in the task's events. The CLI
  waits for the verdict and, past `--wait-secs`, reports the command as
  queued.
* The runner follows the installation's **default agent harness**
  (`narsor-cli harness default`, *Harness* in the TUI view menu), not only the one the task was
  created with: every poll and snapshot answer of the control plane carries
  the default as it applies to the task (`default_harness`), and setting or
  resetting it wakes open long-polls. The harness in the task's
  `ResolvedEnvironment` (`--harness`, else the profile's) is only the
  fallback until the runner has heard a default; the runner keeps the
  harness it last switched to in `narsor/harness.json` on the task storage,
  so a resumed task starts on it. A switch takes effect at a clean boundary:
  an agent action in progress keeps its harness through its retries,
  reprompts and a resumed session, and the next agent action and the next
  conductor invocation take the new one. A `harness:` the workflow names
  itself always wins. When the task's backend does not run the default
  (the catalogue's `harnesses` allow list) or its binary is not on the
  runner's `PATH`, the runner stays on its current harness and reports
  `default_harness_unavailable` (harness, kept, reason) in its snapshot —
  information for the owner, shown in the TUI's details, not a problem and
  not a failure of a step.
* The runner hosts the task's **conductor** when the task's harness can run
  in its environment: the harness binary (`claude`, `codex`, `opencode`) must
  be on the runner's `PATH`, which on Kubernetes means the base image or a
  tool package brings it — the adapter configures nothing for it. The
  conductor runs on the runner's current harness — the installation's
  default as above, from its next invocation on; there is no per-task
  choice. A `SetConductorHarness` operator command is refused by the
  control plane with `400 unsupported_command`, and one queued by an older
  version is settled as rejected by the runner, changing nothing. It
  summarizes `human` gates, rescues a step's missing output label,
  diagnoses a failed step and answers the chat, always read-only. Without a
  usable harness there is no conductor: the runner reports
  `conductor_available = false` with the reason (`narsor-cli task conductor
  history`), a
  failed step waits for the owner as it is, without a diagnosis or
  proposals, and the conductor commands are refused with that reason. The
  conductor's state — chat, proposals, decisions, the diagnosis — is read
  through the control plane from the live runner
  (`GET /control/v1/tasks/:id/conductor`), or, for a stopped task, from its
  read-only runner (D63). A runner restarted on its storage
  answers the chat messages it left unanswered and diagnoses again a failed
  step it had not concluded about.
* A queued task shows why it waits: `waiting for capacity` (position,
  slots in use / limit), `controller offline` (no controller holds the lease),
  `backend unknown`, or `admitted` (starting).
* Resuming a stopped task needs a free slot; on a full backend the task goes
  back to the queue at its own place (state `queued`, no reservation) and
  starts when its turn comes. The command response says `queued_for_slot`. The
  error `backend_at_capacity` no longer applies to a resume.
* A command that needs the runner to work (an answer to an input, an operator
  command, a message to the conductor) sent to a stopped task is stored and
  resumes the task (idempotency key `work-resume:<key of the command>`), so
  the owner does not resume it first. It runs through the queue like any
  resume, and never without a slot. The keys `slot-release:` and
  `work-resume:` (like `auto-resume:`) are reserved: an owner key that starts
  with one is refused with `400 reserved_idempotency_key`.
* Reading the details of a stopped task does not need a slot: a read-only
  runner reads it (section 9, D63) on every backend. Freed slots do not
  change that.
* **Upgrading to the read-only runner (D63)**: upgrade in this order. First
  the control plane (the daemon), then the controllers, then the clients
  (CLI, TUI) together with their server. Apply the changed
  `deploy/kubernetes/admission-policy.yaml` **together with the controller**
  (before or at the same time): it lets a Pod named `...-reader` mount only
  its own task PVC, and only `readOnly`. A new controller without the new
  policy cannot create the reader Pod, and the reads of stopped tasks stay at
  `reader_starting`. An older controller does not start readers. An older
  client does not know `reader_starting` and shows an ordinary
  "unavailable". Two points are not tested on a real cluster: `flock` on a
  read-only PVC (NFS and other real volumes), and the CEL expressions of the
  changed policy.
* The default backend applies to tasks created afterwards only; existing
  tasks never move.

## 11. Using it: CLI and TUI

Without `--server` the commands use the trusted local daemon (started when
none runs). With `--server` (or `NARSOR_SERVER`) they use a remote control
plane and a token (section 2).

```bash
narsor-cli backend default                       # get; also: set <backend>, reset
narsor-cli harness default                       # get; also: set <harness>, reset — new and running tasks
narsor-cli task create implement-feature --input ticket=NAR-1 \
  [--backend k8s] [--profile default] [--harness codex] \
  [--repository code=api --commit code=<sha>] [--workflow-version 1] [--task-id my-id]
narsor-cli task create --file ./workflow.yaml --input name=value   # local daemon only
narsor-cli task list [--archived] [--json]       # the attention mark `?`/`!`, the title; --archived: the history
narsor-cli task show <task> [--json [--drift]]   # title, links, what it waits on, observations; --drift: environment drift in JSON
narsor-cli task pause|resume|start|archive <task> [--expected-generation N]
narsor-cli task move <task> --before <other> | --after <other> | --top | --bottom
narsor-cli task refresh-env <task>               # re-resolve a stopped task's environment from the catalogue
narsor-cli task input <task> --field reason=ok [--artifact name=path] [--variable k=v] \
  [--label approved] [--comment …] [--waiting-id <id>]
narsor-cli task interrupt <task> [--wait-secs N]
narsor-cli task transition <task> <state> [--override --reason <why>] [--wait-secs N]
narsor-cli task restart-step <task> [--note <text>] [--failure-key K] [--wait-secs N]
narsor-cli task conductor chat <task> <text> | history <task> [--after N]
narsor-cli task conductor confirm|reject <task> <proposal>
narsor-cli task conversation <task> [<attempt>] [--from N]
narsor-cli task events <task> [--follow]
narsor-cli task watch [--cursor C]               # every task, reconnecting from the cursor
narsor-cli task workflows                        # the catalogue: source, description, inputs
narsor-cli task validate <path>                  # every violation of a workflow file (local daemon only)
narsor-cli task capabilities                     # what this server offers
narsor-cli task repo list | add <id> --remote <url> | remove <id>
narsor-cli task materials upload <task> <path>... [--id ID] [--label T] [--ttl-secs N]
narsor-cli task materials list|show <task> [<material>]
narsor-cli task materials download <task> <material> <dest-dir> [--force]
narsor-cli task materials delete <task> <material>
narsor-cli auth login [--device] [--no-browser] | logout
narsor-cli auth whoami | claim <code>
narsor-cli controller enroll-code <backend> | list | revoke <id>
narsor                                   # the interface; over --server when given
```

`narsor` is one interface for every backend: it talks to the control plane
only (`/control/v1`) — the local daemon without `--server`, the remote one with
it — and the backend is whatever the configuration names. It opens even when
the server cannot be reached and keeps trying; without a connection the data is
greyed with its age and actions that change state are blocked with the reason.
Every action of
the interface is a `narsor-cli task …` command: `move` (`+` / `-`), `pause` /
`resume`, `interrupt`, `transition` (with `--override` for a reasoned
override), `start`, `archive` (the action panel, `.`), `input` and
`restart-step` (the answer panel), `conductor …` (the *Dyrygent* tab), `create`
(`N`, also `create --file` for a path, with `workflows` and `validate` for the
catalogue and the check), `list --archived` (the *Historia* view), `repo …`
(the *Repozytoria* view) and `capabilities`; besides those, *Harness* in the
view menu is `narsor-cli harness default set` / `reset`, the installation's
default harness the header names. `?` shows the keys, [the TUI guide](../user/tui.md) describes the screens.

### Task materials

A *material* is a one-off, bounded set of regular files attached to a task:
input you hand the agent (a few files, a snapshot of a local folder) and
small documents the task leaves for you. It is a copy, never a live mount of
your machine, and it never becomes a commit in the product repository.

* **Upload.** `narsor-cli task materials upload <task> <path>...` snapshots the
  given files and folders once: each file under its own name, each folder's
  content under the folder's name. Symbolic links are never followed; links,
  sockets, FIFOs, devices and `.git` directories inside a folder are skipped
  and listed on stderr; a link or special file named explicitly is refused.
  Repeat an upload safely with `--id`: the same id with the same files
  answers with the existing material, with other files it is refused.
* **Delivery.** The task's runner learns about the material on its next
  long-poll, downloads manifest and blobs with its own incarnation-bound
  credential, verifies every SHA-256, and writes the files atomically to
  `{task storage}/materials/<material>/` — beside the workspace, never in
  it. The agent finds that directory in `$NARSOR_MATERIALS_DIR`. A material
  uploaded to a queued or paused task waits for the next runner.
* **Documents back.** Every folder the task writes into `$NARSOR_OUTBOX_DIR`
  (`{task storage}/outbox/<name>/`) is published as a material labelled
  `<name>` once no engine step runs, then removed from the outbox. A folder
  the control plane refuses is renamed `<name>.rejected`. Download it with
  `narsor-cli task materials download <task> <material> <dest-dir>`: it writes
  only inside `<dest-dir>`, never through a symbolic link, and refuses to
  overwrite an existing file unless `--force` (which still never replaces a
  link or a directory).
* **Expiry.** A material lives 7 days unless `--ttl-secs` says otherwise
  (at most 30 days), or until you delete it. Deleting or expiring removes
  the control plane's copy; a copy already delivered to task storage stays
  there until the task is archived. Archive removes all of the task's
  materials, and an archived task takes no new ones.

Limits (per material unless stated): 1000 files, 16 MiB per file, 64 MiB in
total (8 MiB for a document the task publishes), 32 materials and 256 MiB per
task. Paths must be normalized relative paths: no absolute paths, `..`, `.`,
empty components, backslashes, colons, control characters or `.git`
components, at most 1024 bytes and 32 levels, and no two paths that differ
only in letter case.

Where the bytes live: at the control plane under `{state}/narsor-server/materials/` (one
directory per task and material, blobs named by their SHA-256), outside task
records, event logs and the SSE stream — events say only
`material <id> uploaded|delivered|published|deleted|expired` with a file
count and a byte total. An upload is staged and renamed into place only when
complete and verified; anything a crash leaves half-done is removed at the
next daemon start.

API (owner, behind the owner gate; another owner's task is a `404`):

| method | path | |
| --- | --- | --- |
| `POST` | `/control/v1/tasks/:task/materials` | upload (`application/vnd.narsor.material-bundle`) |
| `GET` | `/control/v1/tasks/:task/materials` | list |
| `GET` | `/control/v1/tasks/:task/materials/:material` | manifest |
| `GET` | `/control/v1/tasks/:task/materials/:material/blobs/:sha256` | one blob |
| `DELETE` | `/control/v1/tasks/:task/materials/:material` | delete |

Runner (behind the runner credential, its own task only):
`GET /runner/v1/materials/:material`, `GET …/blobs/:sha256`,
`POST …/ack`, and `POST /runner/v1/materials` to publish.

**Launch spec.** No launch spec is mounted into a workload: the launch
Secret on Kubernetes and the local workload directory hold only the runner
credential. The controller passes the spec's content digest in the runner's
arguments (`--launch-digest`). On its first start the working runner fetches
the spec with its credential (`GET /runner/v1/launch-spec`; refused to a
reader credential and to the credential of a launch a later start or resume
superseded), recomputes the content digest and starts only when it equals
`--launch-digest`; otherwise it reports the problem `launch_spec_invalid` and
initializes nothing. Later starts and the reader use the copy on task
storage. A runner that cannot reach the control plane on its first start
retries, then reports the problem.

## 12. Smoke tests

The ordinary test suite needs no cluster. Against a real cluster:

1. **Reachability and StorageClass check** (creates nothing):

   ```bash
   export NARSOR_K8S_SMOKE_API_SERVER=https://<api-server>
   export NARSOR_K8S_SMOKE_NAMESPACE=<disposable namespace>
   export NARSOR_K8S_SMOKE_TOKEN_FILE=<token with the controller's Role>
   export NARSOR_K8S_SMOKE_CA_FILE=<cluster CA PEM>
   export NARSOR_K8S_SMOKE_STORAGE_CLASS=narsor-delete
   cargo test --test integration kubernetes_adapter::live_cluster_smoke -- --ignored
   ```

2. **The Helm charts on kind** (needs docker, kind, kubectl, helm ≥ 3.14,
   python3 with `cryptography`; builds the release and its images):

   ```bash
   deploy/kind/smoke-charts.sh          # --keep leaves the cluster running
   ```

   It creates a kind cluster with a local registry, installs
   `narsor-platform` and two instances, enrolls a controller through the
   internal Service, checks both listeners and the shared admission
   bindings, and checks that the user's edit of the catalogue survives
   `helm upgrade` with `seed=false` and `seed=true`. Each check prints
   `ok`; the script exits non-zero at the first failure.
   `NARSOR_KIND_CLUSTER`, `NARSOR_KIND_REGISTRY` and `NARSOR_RELEASE_DIR`
   change the cluster, the registry and the release archives.

3. **Full cycle, by hand, in a disposable namespace** (before exposing a
   network deployment): install section 5 with the namespace and StorageClass
   names changed, enroll a controller, then

   ```bash
   narsor-cli task create <workflow> --backend <backend> --task-id smoke-1
   narsor-cli task show smoke-1          # Running; one Pod and one PVC labelled for the task
   narsor-cli task pause smoke-1         # Paused; the Pod is gone, the PVC remains
   narsor-cli task resume smoke-1        # Running again on the same PVC
   narsor-cli task archive smoke-1       # Archived; Pod and PVC deleted
   kubectl -n <ns> get pods,pvc -l app.kubernetes.io/managed-by=narsor
   ```

   Also check: a second identity cannot read tasks (`403`), a revoked
   controller is fenced, and a non-proxied or non-https request is refused.
   Delete only resources labelled for the test, then the namespace.

## 13. Known limitations

* One control plane per installation; no HA, no teams — one owner, who is
  also the operator.
* Kubernetes is the only adapter for remote clusters; `fake` exists for
  tests. The `local` backend runs tasks as host processes or, in the Docker
  work mode, in local containers (see
  [Local tasks in Docker](../user/local-docker.md)). There are no cloud
  adapters.
* No per-step images on Kubernetes; a fixed `PATH` in the main container.
* Task egress: the instance chart's default NetworkPolicies let task Pods
  reach only the server's internal port, DNS and addresses outside the
  private, link-local and loopback ranges. They work only when the
  network plugin enforces NetworkPolicies, and the user (role `admin`) may
  edit them; an organisation that must keep agents away from other
  services enforces that at cluster level.
* The internal port of the server speaks plain HTTP inside the cluster;
  NetworkPolicies and each route's own credential protect it. TLS on that
  port (or a service mesh with mTLS) is a later option.
* The observer worker on Kubernetes runs with
  `server.observer.insecure_same_user: true`: automation scripts run as the
  server's own user, in the server's container, and can read what the
  server can read (its state, the owner records, the observer secrets).
  Only the owner's catalogue decides which scripts run.
* No workspace revisions, local download/upload of a workspace, or central
  replication of task storage. Task storage is not a backup.
* Task materials are one-off copies, bounded in size (section 11); there is
  no synchronization, and no removal of a copy already delivered to task
  storage short of archiving the task.
* No automatic retention cleanup — an owner decision by design. Automatic
  resume after workload loss is bounded (section 9) and not configurable per
  task, workflow or backend.
* OIDC device-code login is not built in: use a token helper that writes a
  file or prints a token.

## 14. A computer as a backend

A network control plane can run tasks on a computer — a laptop, a
workstation — with `narsor-controller local` started there by hand. The
controller only opens outbound connections, so the computer needs no open
port. **Read this first:** the runner runs every task as the computer's user,
without a container. Whoever controls the server can then run any program on
that computer and read every file its user can read. Use it only with a
server you control, and keep the computer's user free of what tasks must not
see.

For a dedicated Linux VM, the Release installer can write the network-mode
server configuration and workstation backend entry. It prints separate
commands for `narsor-server` and the controller, but installs no systemd unit
or Kubernetes resources. See [Linux installation and server
operation](installation.md) for role selection and the generated setup.

1. Register the backend under its own id, never `local` (a network server
   refuses `backends/local.yaml` at start; that id belongs to a trusted
   daemon). The trust scope must be `workstation`:

   ```yaml
   # {catalog}/backends/laptop.yaml
   kind: local
   trust_scope: workstation
   limits:
     max_concurrent_tasks: 1
     default_resources: { cpu_millicores: 1000, memory_mib: 2048 }
   ```

2. As the owner, create a code. The server refuses it without the explicit
   consent (`400 workstation_risk_not_accepted`); the CLI prints the risk:

   ```bash
   narsor-cli controller enroll-code laptop --accept-workstation-risk
   ```

3. On the computer, with `narsor-controller` and `narsor-runner` in one
   directory, start the controller. The code goes in the environment or in a
   file, never on the command line:

   ```bash
   NARSOR_ENROLLMENT_CODE=<code> narsor-controller local \
     --control-plane https://narsor.example \
     --work-root ~/narsor-laptop
   ```

   The controller keeps its files in a directory of its own below two
   roots: task storages and runner directories in
   `<work root>/narsor-controller-local/` (`--work-root`, required), its
   credential (`0600`) and records in
   `<state root>/narsor-controller-local/` (`--state-root`, by default
   `$XDG_STATE_HOME/narsor`). The former `--storage` and `--credential-file`
   are refused with the flag that replaces them; a controller whose
   credential is gone needs a new enrollment code. At start the controller
   prints the server's address, the backend it serves and a warning.

**Transport.** Beyond loopback (a loopback IP address or exactly
`localhost`; no DNS) the controller accepts only `https://`, checks the
server's certificate against the system's certificate store and follows no
redirect. There is no option to turn the check off: to use a private CA, add
it to the system store. `--runner-control-plane` follows the same rule, and
a runner follows no redirect either.
(Debug builds accept plain `http://` beyond loopback, for tests only.)

**What the server may ask for.** A control plane beyond loopback is not
trusted, so the controller checks every launch spec before anything of the
task is created:

* tasks get a private HOME on task storage. `--home host` (or `controller.local.home:
  host` in the configuration, or `NARSOR_CONTROLLER__LOCAL__HOME=host`) needs
  `--accept-host-home`: tasks would then see your SSH keys, tokens and
  harness logins. `--codex-home`, `--claude-config-dir` and
  `--claude-profile-source` point at your own harness logins, so they need
  `--accept-host-home` too; without it the configuration file's
  `controller.local.codex_home`, `controller.local.claude_config_dir` and
  `controller.local.claude_profile_source` are not used;
* with a private HOME the runner and everything it starts inherit none of
  your logins from the controller's environment: no `CODEX_HOME`,
  `CLAUDE_CONFIG_DIR`, `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_AUTH_TOKEN`,
  `GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN`,
  `GITHUB_ENTERPRISE_TOKEN`, `GH_CONFIG_DIR`, `GITLAB_TOKEN`, `GL_TOKEN`,
  `GLAB_TOKEN`, `GLAB_CONFIG_DIR`, `SSH_AUTH_SOCK`, `SSH_ASKPASS`, `GIT_ASKPASS`,
  `GIT_SSH`, `GIT_SSH_COMMAND`, `XDG_CONFIG_HOME` and no `GIT_CONFIG*`
  variable;
* a local workspace directory must lie inside the controller's work
  directory, `<work root>/narsor-controller-local/`;
* a Git workspace is cloned over `https://` only — never a path, a
  `file://`, `ssh://` or `git@host:` remote, nor a host on this computer or
  a private network (`localhost`, a loopback, private, link-local or
  carrier-grade NAT address; a name is not resolved). With a private HOME
  the clone also uses none of your own git setup: no `~/.gitconfig` or
  system configuration, no credential helper, SSH key or agent, no askpass
  helper. Only the credential the repository is pinned to is used, and git
  follows no HTTP redirect, so a public host cannot send the clone on to a
  private network;
* a secret goes only into a variable a supported harness or tool reads
  (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `CODEX_API_KEY`,
  `CLAUDE_CODE_OAUTH_TOKEN`, `GH_TOKEN`, `GITHUB_TOKEN`); allow another one
  with `--allow-env NAME`. A secret file stays inside the private HOME;
* the runner program is always the `narsor-runner` beside the controller.

These checks keep the server from choosing what the runner touches. They do
not keep a task's own code — what its harness runs — from reading the user's
files.

**Configuration.** Started by hand, the controller reads the `global` and
`controller` sections of the Narsor configuration file (`--config`, else the
usual search) for the HOME settings only: a flag wins over a
`NARSOR_CONTROLLER__LOCAL__*` variable, which wins over the file.
`--no-config` reads no file; the `NARSOR_GLOBAL__*` and
`NARSOR_CONTROLLER__*` variables still apply. The local controller that a
trusted-mode server starts reads the file that won the server's own search
(or none) and gets only the server's `NARSOR_GLOBAL__*` and
`NARSOR_CONTROLLER__*` variables; the server checks the controller's
sections before it starts and refuses to start on their errors.

**Losing the computer.** Revoke its identity at once:
`narsor-cli controller list`, then `narsor-cli controller revoke <id>`. Its
tasks show `controller offline` until another controller holds the backend.

**Manual test.** Against a network server with backend `laptop`: start the
controller as above, check `narsor-cli controller list` (it holds the lease),
create a task with `--backend laptop` and watch it run in the TUI next to the
tasks of the other backends.

Before this mode is released, a security specialist reviews the checks above
(R16, R17).
