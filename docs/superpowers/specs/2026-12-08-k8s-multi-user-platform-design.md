# Multi-user Narsor platform on Kubernetes — design

Date: 2026-12-08. Status: approved and implemented (plans A–F,
`docs/superpowers/plans/2026-12-09-k8s-platform-*.md`). Updated 2026-12-10
to match what was built; see "As built" below.

## Intent

Narsor works for one person. Today a Kubernetes installation of one
person's Narsor is a manual procedure (`docs/operations/remote-backends.md`
§5–6, `deploy/kubernetes/`, the test-only `deploy/kind/`): namespace
renaming with `sed`, per-instance cluster-scoped objects, an enrollment code
carried by hand, an OIDC token helper, a TLS proxy.

We want a platform on one shared cluster where:

1. every user gets a namespace with one `narsor-server`, one
   `narsor-controller`, and task Pods the controller creates on demand (this
   part already works);
2. an administrator, not the user, installs a user's instance;
3. the user runs the frontends (TUI, CLI, `narsor-web`) on their own
   computer against their instance;
4. an administrator manages all instances centrally: add a user, remove a
   user, update the fleet;
5. resources cost as little as possible: only parts with work run, and a
   whole idle instance sleeps (scale to zero) and wakes on demand.

Cost means both reserved resources (requests) and used CPU and memory: an
idle Pod still blocks its requests on a node.

## As built (2026-12-10)

The design below holds, with these changes made during implementation and
review. Each is reflected in the sections it touches.

- **Admission bindings select a namespace label.** Shared bindings without a
  selector and with `parameterNotFoundAction: Deny` denied every Pod and PVC
  in every namespace without `narsor-admission`, `kube-system` included (the
  API server reads parameters before `matchConditions`). The two
  parameterized bindings select namespaces labelled
  `narsor.dev/admission: enforce`; the instance chart sets it and a
  namespace `admin` cannot remove it. `narsor-admission` must exist before
  the release's PVCs: `narsor-admin` creates it with the Namespace and the
  Secrets before `helm install`.
- **Task Pods must carry `app.kubernetes.io/managed-by: narsor` and
  `narsor.dev/component`**, enforced by `narsor-task-pods`, because task
  egress isolation selects on them. Task egress always blocks link-local
  (cloud metadata), loopback, `0.0.0.0/8` and multicast, unless an `extraTo`
  rule re-opens them.
- **Host routing is the default:** `https://<user>.<baseDomain>`, one browser
  origin per user, on a base domain dedicated to Narsor. Path routing
  (`/u/<user>/`) shares one origin between users and is for a single user or
  users who trust each other. The gateway refuses service worker scripts and
  strips `Service-Worker-Allowed` and `Set-Cookie` in both modes.
- **Gateway state lives in ConfigMap `narsor-gateway-state`** in the instance
  namespace (`owner-iss`, `owner-sub`, `wake-at`), not in Deployment
  annotations, so the gateway needs no `patch` on Deployments: it has `get`
  on the two Deployments, `get`/`patch`/`update` on their `scale`, the state
  ConfigMap and `get` on `narsor-gateway-secret`, all by name.
- **The public listener also serves `/controller/v1` and `/runner/v1`**, so a
  computer as a backend (`remote-backends.md` §14) still reaches a chart
  instance. Observer and `/internal/v1/*` routes are internal only.
- **Observer automations run with `insecure_same_user: true`** on Kubernetes
  (PSA restricted forbids switching users); a documented limitation.
- **Activity is counted only for requests whose token verifies as the
  owner's**, so scanners and unsigned tabs do not keep an instance awake. An
  unadmitted queued task keeps the instance awake. On sleep the gateway waits
  (up to 30 s) for the controller to stop before stopping the server.
- **PVCs are kept on `helm uninstall`**; user-owned objects are seeded once
  with a lookup guard and `helm.sh/resource-policy: keep`; Deployments render
  no `spec.replicas`.
- **`narsor-admin` refuses to adopt** a Namespace or Secret it did not create
  (`--adopt` overrides) and escapes control characters in everything it prints
  from the cluster.
- **The harness profile edit asks before starting** when the stored profile
  can run programs (hooks, MCP servers, …); `--yes` does not answer that, only
  `--trust-stored-profile` does.
- **`images.json`** has a fifth key, `gateway`, and accepts registries with a
  port.

## Principle: universal and configurable

Narsor is a product for any organisation, not an in-house tool. Nothing in
this design may assume a particular identity provider, image registry,
Kubernetes distribution, ingress implementation, storage provisioner or
cluster management tool. Every such choice is a value with a sensible
default, and the documentation shows worked examples (e.g. Entra ID, Auth0,
CAS, Keycloak; Rancher; a plain cluster) without making any of them
required.

## Goals

- A two-command admin experience: install the platform once, add a user
  with one command that ends with a claim code to hand to the user.
- One command to update every instance to a new release.
- Daily work needs only a URL and the company login; Kubernetes access is
  for configuring one's own instance (see "Roles").
- An idle instance (no task holds a slot, no timer due soon, no client
  connected) holds no Pods and no CPU or memory requests.
- The first request to a sleeping instance wakes it; the user waits, not
  fails.

## Non-goals

- Teams or shared instances: one instance has one owner (unchanged).
- HA of the control plane (unchanged: one writer, one volume).
- A Kubernetes operator with a `NarsorInstance` CRD (considered, rejected
  for now; see Approaches).
- Self-service sign-up by users.
- Node autoscaling: that is the cluster's business; we only make sure idle
  instances release their requests.

## Anti-goals (failure even if it works)

- An instance sleeps while a runner works or while a timer of the control
  plane is due — tasks stall or miss a resume.
- Adding a user needs a cluster administrator every time.
- Day-to-day admin tooling or the gateway needs cluster-admin rights.
- A user can reach another user's instance.
- A part with Kubernetes rights (controller, gateway, `narsor-admin`) runs
  a harness (Claude Code, Codex) or any code that comes from a profile.
- Narsor depends on one harness: no release artifact ships Claude Code.

## Constraints (from the existing code and docs)

- Network mode requires OIDC (`server.oidc.issuer`, `audience`), TLS
  termination at a trusted proxy that sets `X-Forwarded-Proto: https` on
  every hop and does not rewrite path, query or body (controller requests
  are signed), and unbuffered SSE for `/control/v1/events/stream`.
- The owner is the immutable `(iss, sub)`; with no `owner_subject` the
  server prints a one-time claim code.
- Controller enrollment today needs an owner token
  (`narsor-cli controller enroll-code`).
- Controller and control plane clocks must agree within ±60 s.
- The control plane has timers: slot release after a grace period, usage
  wait resume (D88), automatic resume after a lost workload (D58), the
  read-only runner idle removal, and observer automations/queues on cron or
  interval schedules (minimum interval 60 s).
- A running runner reports to the control plane; the control plane must not
  sleep while any task holds a slot.
- Upgrade order: the control plane before the controllers.
- Kubernetes ≥ 1.30 (ValidatingAdmissionPolicy v1).

## Decisions taken with Artur

- **Approach 1** (below): Helm charts plus a small own gateway,
  `narsor-gateway`, plus an admin CLI.
- **One shared ingress** for the platform; every instance has its own URL
  behind it.
- **One OIDC client** for the whole platform (one issuer, one audience).
  Who may use Narsor at all is restricted in the IdP by whatever means it
  offers (e.g. Entra "assignment required" plus a group, Auth0 or Keycloak
  roles). Which instance a person
  may use is enforced by Narsor's owner check (`403` for non-owners).
- The OIDC configuration (issuer, audience, client id for the CLI login) is
  part of the platform installation, not a manual step per user.
- **The Narsor administrator needs only namespace-scoped rights** after a
  one-time platform install by a cluster administrator: create namespaces
  and manage namespaced objects in them. On Rancher that is a Project Owner
  of a Narsor project; on a plain cluster, an equivalent Role or a
  namespace-provisioning tool the organisation already uses. The same split
  is used when the Narsor administrator is a cluster administrator.
- **Trust:** the Narsor administrator can read every user's Secrets
  (harness profile, Git tokens).
- **Roles: the administrator installs, the user configures.** The user is a
  developer and is the master of their own namespace; Narsor restricts them
  only where security or shared cost requires it. See "Roles" below.
- **An open frontend keeps the instance awake** (variant A). The instance
  sleeps only after the last client connection closed and the idle period
  passed. Clients are not changed to mark passive requests.
- Start with a few users.
- **The controller never runs a harness.** `narsor-controller kubernetes
  edit-claude-profile` (runs Claude Code inside the controller Pod through
  `kubectl exec`) is removed. The user edits the harness profile on their
  own computer and writes it to the profile Secret with their namespace
  rights; `narsor-cli harness-profile edit` helps (runs the local harness in
  a temporary configuration directory, shows the same diff and warnings as
  today, then writes the Secret with the user's kube credentials). The
  controller image holds only `narsor-controller` and a CA bundle.
- **No harness in release artifacts.** Neither the runtime bundle nor the
  default task base image contains Claude Code. The user brings a harness
  the same way as in the local Docker mode: a component script in
  `runtime.yaml` → `task_image`.
- **Task images are built outside the cluster from the same `runtime.yaml`
  (variant 3).** `narsor-cli image build --push <registry>` reuses the
  local Docker mode's build (base + component layers), pushes the image to
  a registry the user can write to, and records its digest in the user's
  `runtime.yaml`; the Kubernetes backend then uses that digest, as for any
  image. It runs on the user's computer or in their CI. Building inside the
  cluster (BuildKit/Kaniko) was rejected for now: it needs relaxed Pod
  security and registry write credentials in the cluster. Running the
  scripts at Pod start was rejected: root, slow, not repeatable. On
  Kubernetes a component's `secrets` map to Secrets in the namespace;
  `home` (host files) has no host to copy from and is refused there.

## Roles

The Narsor **administrator** installs and keeps the platform; the
**user** (a developer) configures and uses their own instance.

| The user, with the built-in `admin` role bound in their namespace | The administrator (protects the cluster and shared cost) |
| --- | --- |
| Secrets: Git tokens, harness profile, any secret their images need | the Namespace object and its Pod Security labels (`restricted`) |
| the catalogue: `runtime.yaml`, components, profiles, workflows, automations, queues, repositories | `ResourceQuota` and `LimitRange` (the `admin` role can only read them) — the cost ceiling |
| backend limits and task resources, within the quota | the shared admission policies, the gateway, the Ingress |
| the admission parameters `narsor-admission` (allowed registries and secrets) | blocking task traffic to other in-cluster services, if the organisation wants it (see below) |
| images, `imagePullSecret`s, restarts, logs | the Narsor version and fleet updates |

- The admission policy protects the user's secrets from their own
  controller if it is compromised; it does not protect the cluster from the
  user. So its parameters are the user's.
- **Task egress.** The `admin` role may edit NetworkPolicies, so a
  namespace-level egress block does not bind the user. An organisation that
  must keep agents away from other teams' services enforces that at cluster
  level (AdminNetworkPolicy, Calico or Cilium cluster-wide policies). The
  instance chart's default NetworkPolicies stay as a sensible default.
- **Namespace per user is enough.** On a plain cluster: the namespace and a
  RoleBinding to `admin`. On Rancher: all Narsor namespaces may share one
  project owned by the Narsor administrator; users are not members of that
  project, only bound in their own namespace.
- A user can break only their own instance (e.g. delete the gateway's
  RoleBinding and lose sleep/wake). That is their responsibility.
- **Upgrades must not overwrite user configuration.** The catalogue
  ConfigMap, `narsor-admission` and the backend configuration are created by
  the chart on install only and never replaced by `helm upgrade`
  (`helm.sh/resource-policy: keep` plus a `lookup` guard, or kept outside
  the release — builder's call). The catalogue is no longer copied over the
  server's catalogue at every start if that would undo user edits
  (builder's call how: the user edits the ConfigMap and the copy keeps
  running, or the server reads it directly).

## Approaches considered

1. **Helm charts + own `narsor-gateway` + `narsor-admin` — chosen.** One
   small Rust component that knows Narsor's notion of "idle" and its timers
   and checks the owner before it wakes an instance. Cost: we maintain a
   reverse proxy with SSE support.
2. **Helm + KEDA + KEDA HTTP Add-on.** Wake on request for free, but KEDA
   does not know Narsor's timers (wake at time T still needs own code), does
   not check the token's owner, judges idleness by HTTP traffic (it could put
   the control plane to sleep while a runner works) and adds two external
   components. Rejected.
3. **Operator with a `NarsorInstance` CRD.** Most declarative and central,
   but the most code (controller, CRD, CRD version migrations); too much for
   a few users. The gateway already does part of an operator's job (scale,
   observe instances), so it can grow into one later.

## Design

### Overview

```text
 user's computer                     shared cluster
 ─────────────────                   ──────────────────────────────────────────────
 narsor / narsor-cli ──HTTPS──▶ Ingress (TLS) ─▶ narsor-gateway (namespace narsor-system)
 narsor-web (local)                                   │ route by instance, check owner,
                                                      │ wake (scale 0→1), wait for ready
                                                      ▼
                                   namespace narsor-u-<user>
                                     narsor-server   (Deployment, 0|1, state PVC)
                                     narsor-controller (Deployment, 0|1, state PVC)
                                     task Pods + PVCs (created by the controller)
```

Controllers and runners reach their server through the in-namespace
Service, not through the ingress (today `deploy/kubernetes/controller.yaml`
points the controller at the public URL; the chart changes that). They never
wake the server (they only exist while it is awake, see "Sleep and wake").

**Two listeners (server change, my call).** In network mode the server today
answers `403` to every request whose peer is not in
`server.tls.trusted_proxies` or lacks `X-Forwarded-Proto: https`
(`crates/narsor-server/src/auth_gate.rs`), so a plain in-cluster call fails.
The server gets a second, **internal listener**:

- *public listener* — owner API (`/control/v1`, `/auth/v1`), reached only
  through the gateway. `trusted_proxies` is the cluster's pod CIDR (the
  gateway's Pod IP changes on restart), and a NetworkPolicy in the instance
  namespace allows this port only from the gateway Pods in `narsor-system`;
- *internal listener* — `/controller/v1` and `/runner/v1` (already
  authenticated by their own signed credentials, so they do not depend on
  the proxy check) plus the new internal endpoints below (sleep status,
  readiness, owner identity). A NetworkPolicy allows it from the instance
  namespace (controller, runners) and from the gateway only; the Service the
  gateway publishes never exposes it.

This replaces the Caddy sidecar that `deploy/kind/` uses.

**Cross-namespace calls (my call).** A pod in another namespace (another
user's task, any workload of the cluster) that reaches the internal port
gets nowhere: `/controller/v1` needs the instance's controller signature,
`/runner/v1` a runner credential this server issued for one task and one
incarnation, and the owner API is not on that port. The gateway-only
endpoints (sleep status, owner identity) require a **per-instance gateway
secret**: `narsor-admin` generates it into a Secret in the instance
namespace, the server mounts it, and the gateway reads it through a Role
limited to that Secret by `resourceNames`. Readiness alone needs no secret.

**Default NetworkPolicies (values, can be turned off or extended):**

- the public port accepts only the gateway Pods;
- the internal port accepts only Pods of the instance namespace and the
  gateway;
- **task Pods egress** only to their server's internal port, to cluster DNS
  and to addresses outside the cluster (Git hosts, model APIs); no other
  in-cluster address. An agent runs arbitrary code, and today the docs say
  Narsor does not isolate task egress. The cluster's pod and service ranges
  and any allowed internal services are values.

NetworkPolicies work only when the cluster's network plugin enforces them;
without one, protection rests on the authorization above. The docs say so,
and `narsor-admin` warns when it cannot confirm enforcement. In-cluster
traffic on the internal port is plain HTTP; TLS on that port (or a service
mesh with mTLS) is a later option.

### Part 1 — charts and shared admission bindings

**Chart `narsor-platform`** (installed once by a cluster administrator):

- the three `ValidatingAdmissionPolicy` objects (unchanged rules);
- **one shared binding per policy** instead of one per namespace: no
  `paramRef.namespace` (the API server takes the `narsor-admission`
  ConfigMap from the namespace of the request), `parameterNotFoundAction:
  Deny`, and a namespace selector on the label
  `narsor.dev/admission: enforce` (see "As built": without it the Deny
  bindings blocked every namespace). The policies match only requests by
  `system:serviceaccount:<ns>:narsor-controller`, so a labelled namespace
  that lacks its ConfigMap is denied, not let through;
- the StorageClass `narsor-delete` (`reclaimPolicy: Delete`), with the
  provisioner as a value — or none, when the cluster already has a class
  with `reclaimPolicy: Delete` (its name is a value);
- one ClusterRoleBinding granting `get` on `storageclasses` to the
  controllers (decision for the builder: bind the group
  `system:serviceaccounts` or a fixed list; read-only, low risk);
- nothing per user.

**Chart `narsor-gateway`** (installed by the Narsor administrator into the
namespace `narsor-system`, among the Narsor namespaces, upgraded with the
fleet by `narsor-admin upgrade`): the gateway Deployment, its Service and,
optionally, the shared Ingress (class, host, TLS secret or cert-manager
issuer are values; an organisation can instead route its own Ingress,
Gateway API route or load balancer to the gateway Service). It finds instances in a ConfigMap `narsor-instances` in
`narsor-system`, which `narsor-admin` maintains (user → namespace); it never
lists namespaces, so it needs no cluster-scoped RBAC.

The cluster administrator also provides a DNS name and a TLS certificate
for the ingress (or cert-manager) if the cluster has none.

**Chart `narsor-instance`** (installed per user by the Narsor
administrator, into a namespace among the Narsor namespaces):

- `namespaces.yaml`, `workload-serviceaccount.yaml`, `controller-rbac.yaml`
  (without the ClusterRoleBinding), the `narsor-admission` ConfigMap, the
  controller Deployment and backend config, the server Deployment, PVC,
  Service and catalogue ConfigMap (from `deploy/kind/server.yaml`, without
  the kind-only parts);
- a `ResourceQuota` and `LimitRange` for the namespace, each optional
  (values): some platforms (e.g. Rancher project quotas) manage them
  themselves and would overwrite or conflict with chart objects;
- extra namespace labels and annotations (values), e.g. a Rancher project
  id, so the namespace lands where the platform expects it;
- a RoleBinding that lets the gateway's ServiceAccount `get`, `patch` and
  `update` `deployments/scale` and `get` Deployments, Services and Endpoints
  in this namespace;
- every image by digest;
- values: user id (namespace suffix and URL path), OIDC issuer/audience
  (inherited from platform-wide admin config), backend limits and default
  resources, storage sizes, catalogue content.

`deploy/kubernetes/` stays as the plain-manifest reference; the charts
become the documented installation path. Per-instance cluster-scoped binding
names disappear from the docs.

### Part 2 — `narsor-admin`

A new binary (or `narsor-cli admin` subcommand group — builder's call) that
the Narsor administrator runs with kube credentials limited to the Narsor
project. It wraps Helm (shells out to `helm`, a documented dependency) and
keeps a small platform config (`~/.config/narsor/admin.yaml`: kube context,
base domain, OIDC values, release image digests, default quota).

- `narsor-admin instance add <user> --subject <kube user or group>`:
  creates the namespace (with the configured labels and annotations), the
  quota, a RoleBinding of the user to the built-in `admin` role, generates a **bootstrap enrollment
  secret** (below), installs `narsor-instance`, waits until the controller
  holds its lease, reads the claim code from the server, and prints the
  user's URL and claim code with the two commands the user runs.
- `narsor-admin instance list`: user, release, awake/asleep, slots held,
  next wake time, owner claimed or not.
- `narsor-admin instance remove <user>`: uninstalls and deletes the
  namespace after a confirmation that names the data that goes with it.
- `narsor-admin upgrade [--all | <user>…] --release <version>`: `helm
  upgrade` per instance. A sleeping instance is upgraded without waking it
  (its Deployments' templates change; the new version runs at its next
  wake). An awake instance is upgraded server first, then controller, as the
  docs require.

**Bootstrap enrollment (server change).** The admin cannot run `controller
enroll-code` before the user has claimed the instance. My call: the server
gets a setting `server.bootstrap_enrollment` naming a backend, a controller
name and a file with a one-time code; at start in network mode, when no
controller identity of that backend exists, the server registers that code
as a normal enrollment code (same expiry rules, spent on first use). The
same Secret is mounted into the controller as its enrollment code file.
After the first successful enrollment the file is ignored, as the
controller already ignores its code. The server already makes enrollment
codes internally without an owner token for the built-in `local` backend
(`create_builtin_local_enrollment` in
`crates/narsor-engine/src/controller_protocol/service/enrollment/codes.rs`);
bootstrap enrollment extends that path to a named backend. The rest of enrollment is unchanged.

### Part 3 — `narsor-cli auth login`

The CLI, TUI and `narsor-web` read tokens from a file, a command or a fixed
value; there is no login. Add `narsor-cli auth login`, provider-neutral
standard OIDC:

- authorization code flow with PKCE and a loopback redirect (works with
  every common provider); device code only when the issuer's discovery
  document lists a `device_authorization_endpoint`;
- configuration: issuer, client id, scopes, and extra authorization request
  parameters. Providers differ exactly here: Entra ID needs a scope of an
  exposed API (`api://…/.default`-style) to issue an access token for it,
  Auth0 needs an `audience` parameter, others (CAS, Keycloak) need only the
  right scopes. The server's `audience` stays a free value;
- a refreshable token stored in the user's cache directory with mode
  `0600`; that store becomes the default token source when no other is
  configured;
- the client settings come from the instance: a new unauthenticated
  endpoint publishes issuer, client id, scopes and extra parameters, so the
  user needs only the instance URL (the admin config holds them once);
- tests against a fake issuer; `docs/operations/` gets worked examples for
  Entra ID, Auth0, CAS and Keycloak.

`narsor-cli auth claim <code>` stays as is. The OIDC client is a public client registered once by the admin.

The user's whole setup becomes:

```bash
export NARSOR_SERVER=https://<user>.narsor.example.com   # host routing (default)
narsor-cli auth login
narsor-cli auth claim <code>     # once
narsor                            # TUI
```

(Builder's call: a `narsor-cli config` entry instead of the environment
variable.)

### Part 4 — `narsor-gateway` and sleep/wake

**Routing.** One Deployment in `narsor-system` behind the shared Ingress.
In host mode (the default) it maps `<user>.<baseDomain>` to the Service of
`narsor-u-<user>`; in path mode it maps `/u/<user>/…` and strips the prefix.
Host mode gives every user an origin of their own and needs a wildcard DNS
record and certificate for a base domain dedicated to Narsor; path mode
shares one origin and suits only users who trust each other. It is
the trusted proxy of every instance's server: it sets/forwards
`X-Forwarded-Proto: https`, passes `Authorization` unchanged, does not
buffer SSE.

**Wake on request.** When the target instance is asleep, the gateway first
validates the bearer token (same issuer/audience/JWKS rules as the server)
and compares `(iss, sub)` with the instance owner, which it reads from a new
internal endpoint of the server before it puts the instance to sleep and
keeps in the ConfigMap `narsor-gateway-state` of the instance namespace
(not the namespace object: that would need cluster-scoped RBAC). Today no endpoint shows the owner's
`(iss, sub)` to anyone but the owner. Only the owner — or anyone, for an
instance not yet claimed, so the claim can happen — wakes it. Waking means
scaling the server Deployment to 1, then the controller Deployment to 1.
The gateway holds the request until the server's new internal readiness
endpoint answers (there is no health route today), up to about 60 s;
after that it answers `503` with `Retry-After`, and clients retry. Clients
show "Waking the instance…" instead of a connection error (small client
change).

**When an instance may sleep.** A new server endpoint, reachable only from
inside the cluster (not through the gateway's public route), returns:

- `busy` while any task holds a slot (Provisioning, Running,
  PauseRequested, Interrupted, Unknown, Archiving, an admitted Queued task),
  while an answer or operator command waits for a runner, while a
  read-only runner is alive, or while an observer run is claimed or its
  script runs (`narsor-observer-worker` runs in the server Pod);
- otherwise `idle_until: <T>` — the earliest due time of every timer: slot
  release deadlines, usage-wait resumes, automatic-resume backoffs, observer
  schedule ticks (`always` mode and queues with waiting entries), or `none`.

The gateway counts open client connections per instance (SSE streams
included — variant A) and the time of the last client request. It puts an
instance to sleep when: the server says idle, no client connection is open,
the last client request is older than the idle period (value, default 15
min), and `T` is further away than a minimum sleep window (value, default
10 min). It scales the controller to 0 first (it releases its lease on
`SIGTERM`), then the server. It wakes the instance at `T` minus a start
margin (value, default 2 min).

**An unclaimed instance never sleeps (my call).** The server makes a new
claim code on every start and a restart invalidates the old one
(`crates/narsor-engine/src/auth/owner.rs`), so a sleep would kill the code
`narsor-admin` printed. `narsor-admin instance list` shows unclaimed
instances so the admin can follow up; `narsor-admin instance claim-code
<user>` reads the current code again.

A user with an automation that runs every few minutes therefore never
sleeps; that is correct, and `narsor-admin instance list` shows the next
wake time so the admin can see why.

**Gateway state.** The gateway keeps nothing it cannot rebuild: the sleep
state is the Deployments' replica count, the owner and next wake time are
in `narsor-gateway-state`, written at sleep time. After a restart it reads
them back. The gateway must run as one replica (its connection counts are
in memory).

**Resources while awake.** Server and controller get small requests
(values) — they mostly wait on the network. Task Pods keep their per-task
resources from the backend's `default_resources`/`max_resources`; the
namespace quota caps one user's total.

### Part 0 — images

Today no images are published: a release is a Linux archive
(`narsor-linux-x86_64-gnu.tar.gz`); only the test-only
`deploy/kind/images.Dockerfile` builds images, into a local registry.

- **Production Dockerfiles** in the repository (`dist/images/` or similar,
  builder's call) build from the release archive: `narsor-server` (server,
  observer worker, CLI, `curl`, `jq` for automation scripts),
  `narsor-controller` (controller and a CA bundle, nothing else),
  `narsor-runtime` (the runner bundle), `narsor-gateway`, and a default
  task base image (`git`, CA bundle, uid 1000, no harness).
- **The release workflow publishes them to GitHub Container Registry** and
  publishes `images.json` with every image's digest as a release asset.
- **Every image reference is configurable.** The charts take registry and
  digest per image; `narsor-admin` takes the image set from a release's
  `images.json` or from a local file, so an organisation can mirror the
  images to its own registry or build its own from the same Dockerfiles.
  Digests remain mandatory on Kubernetes.
- **A statically linked runner (musl).** The runner runs inside the task's
  base image; today the binaries need glibc 2.39 or newer, which excludes
  many base images (Ubuntu 22.04 has 2.35). The bundle contract already
  says "statically linked or carrying its own loader".
- **No harness images are published** (see the decisions above); the
  example catalogue's `claude-code` component shows how to bring one.
- Builder's call: whether to add arm64 images now (the release is x86_64
  only).

### Rollout order

Each part delivers something usable:

0. Images and `images.json` from the release workflow.
1. Charts and shared bindings (platform installable; instances installed
   with Helm by hand).
2. `narsor-admin` and bootstrap enrollment (one-command user add, fleet
   upgrade).
3. `narsor-cli auth login` (user setup without a token helper).
E. `narsor-cli image build --push` and `narsor-cli harness-profile edit`;
   removal of `edit-claude-profile` from the controller.
4. `narsor-gateway`, the sleep endpoint, the "waking" client message (cost
   savings). Before part 4, the shared Ingress routes directly to each
   server Service, and instances never sleep.

## Left to the builder

- Chart layout, value names, chart repository and versioning scheme.
- Binary vs subcommand for `narsor-admin`; Helm via CLI vs Helm SDK.
- Path prefix vs subdomain routing.
- Default values for quota, idle period, minimum sleep window and start
  margin.
- Exact client UX of the "waking" state in TUI, CLI and web.
- Tests: per AGENTS.md — the sleep-decision function (table-driven), the
  owner check before wake, bootstrap enrollment, a kind smoke test for the
  whole flow.
