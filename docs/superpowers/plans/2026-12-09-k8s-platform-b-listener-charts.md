# K8s platform, plan B: internal listener, Helm charts, shared admission bindings — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A cluster administrator installs `narsor-platform` once, and a
Narsor administrator installs one user's instance with one
`helm install` of `narsor-instance`. The instance's controller and runners
reach their server through an in-namespace Service on a second, internal
listener. No Caddy sidecar is needed, and nothing per user is
cluster-scoped.

**Architecture:** `narsor-server` gets an optional second listener
(`server.internal.bind`). When it is set, the public listener serves the
owner and auth routes behind the trusted-proxy check, **and** the
controller and runner routes (`/controller/v1`, `/runner/v1`), so that a
controller outside the cluster — a computer as a backend,
remote-backends.md §14 — still reaches its control plane through the
gateway. The internal listener serves the controller, runner and observer
routes (`/controller/v1`, `/runner/v1`, `/observer/v1`) and `GET
/internal/v1/ready`, and it has no proxy check. The observer and
`/internal/v1/*` routes are never on the public listener.
Two Helm charts replace the `sed`-based procedure:
`deploy/helm/narsor-platform` holds the three admission policies, shared
bindings, the StorageClass and the StorageClass read binding.
`deploy/helm/narsor-instance` holds everything in one user namespace.
Objects that the user owns are seeded once and kept. Chart assertions run
`helm template` from Rust integration tests. A kind script runs the whole
flow on a real cluster.

**Tech Stack:** Rust 2021 (axum 0.8, tokio), Helm 3 (≥ 3.14), Kubernetes
≥ 1.30, Bash, kind.

**Spec:** `docs/superpowers/specs/2026-12-08-k8s-multi-user-platform-design.md`
(sections "Roles", "Two listeners", "Cross-namespace calls", "Default
NetworkPolicies", "Part 1 — charts and shared admission bindings"). This is
plan B of six (A images, B internal listener and charts, C `narsor-admin`
and bootstrap enrollment, D `auth login`, E harness profile edit and image
build, F gateway and sleep).

**Depends on plan A (implemented):** the images `server`, `controller`,
`runtime` and `task-base` from `dist/images/Dockerfile`. The server image
runs as uid/gid 65532 and has `sh`, `cp`, `install` and `curl`. Its
binaries are in `/opt/narsor/bin`. `dist/images/build.sh <release-dir>
<registry-prefix> <tag> [--push]` prints `<component> <name>@sha256:<hex>`
lines.

**Hand-offs to later plans (do not build them here):**
- Plan C mounts the Secret `bootstrapEnrollment.secretName` into the server
  as `server.bootstrap_enrollment.code_file`. Plan C also writes the
  `narsor-instances` registry and drives install and upgrade. In plan B,
  the controller already reads its enrollment code from that Secret (key
  `code`), and the administrator fills the Secret by hand, as today.
- Plan E removes `edit-claude-profile` and changes the controller's
  profile-Secret rule. Plan B copies today's controller Role unchanged.
- Plan F adds `/internal/v1/sleep-status` to `api/routes/internal.rs`
  (created here), the Secret `narsor-gateway-secret` and its Role rule.
  Plan F also adds the gateway chart. Plan B already renders the gateway's
  scale RoleBinding and the gateway peer in the NetworkPolicies.

## Global Constraints

- Everything in English (AGENTS.md). Commit format:
  `<gitmoji> [NARSOR] <type>(<scope>): <summary>`. Commit steps run only
  when Artur has asked for commits in this execution. Otherwise, only stage
  the files.
- Run `cargo test --workspace` before you report a task as done.
- Universal product: no IdP, registry, distribution, ingress, CNI or
  provisioner is assumed. Every such choice is a value with a default, or
  the chart fails with a message that names the value.
- Kubernetes ≥ 1.30 (ValidatingAdmissionPolicy v1). Every namespace has PSA
  `restricted` (`pod-security.kubernetes.io/enforce: restricted`,
  `enforce-version: latest`). Every container in a chart passes the
  `restricted` profile.
- Every image is referenced by digest (`<name>@sha256:<64 hex>`).
- The admission policy rules (CEL) are not changed. Only the bindings
  change.
- The user has the built-in `admin` ClusterRole in their namespace
  `narsor-u-<user>`. The administrator owns the Namespace object and its
  labels, the ResourceQuota, the LimitRange, the shared policies and the
  Narsor version.
- User-owned objects (`narsor-catalog`, `narsor-admission`,
  `narsor-controller-config`) are rendered only when `seed: true` and no
  object of that name exists yet (`lookup`). They always carry
  `helm.sh/resource-policy: keep`.
- The observer worker on Kubernetes runs with
  `server.observer.insecure_same_user: true`. This is a known limitation,
  documented with its risk.
- The contract names are fixed: `server.internal.bind`, `GET
  /internal/v1/ready`, the Service `narsor-server` with the ports `public`
  (8080) and `internal` (8081), the controller URL
  `http://narsor-server.<ns>.svc:8081`, and the instance values listed in
  Task 4.

## Review Focus

1. A Narsor administrator runs `helm upgrade` (with `seed: false`, or again
   with `seed: true`) after the user edited the catalogue, `narsor-admission`
   or `backend.yaml`. The user's edits must survive, and nothing may be
   deleted. Pinned by Task 4's seed table, and by the edit-then-upgrade step
   of Task 5's smoke script.
2. A pod in another namespace sends a request for an observer or
   `/internal/v1/*` route to the public port, or for an owner route to the
   internal port. The answer must be `404`. A controller or runner route on
   the public port is served (out-of-cluster controllers, §14) and keeps
   its own signature/credential gate. Pinned by Task 2's routing table.
3. The server binds its internal listener on `0.0.0.0:8081` and no
   `server.observer.server_url` is set. The observer worker must get
   `http://127.0.0.1:8081`, not an unspecified address. Pinned by Task 2's
   `worker_url` table.
4. The user deletes their `narsor-admission` ConfigMap. Their controller's
   Pod and PVC creations must then be denied, not admitted without checks.
   Pinned by Task 3's binding assertions (`parameterNotFoundAction: Deny`,
   no namespace selector) and by Task 5's smoke step.
5. The images come from a registry other than the example ones. The first
   task must still pass admission, because the default allowed registries
   include the registries of the runtime and task-base images. Pinned by
   Task 4's admission-agreement test.

---

### Task 1: Setting `server.internal.bind`

**Files:**
- Modify: `crates/narsor-shared/src/config/settings.rs`. Add the variant
  after `ServerBind` (`:285`), add it to `ALL` (`:374`), to `key()`
  (`:426`), to the `return None` arm of `former_key()` (`:462`), to the
  not-sensitive list (`:557`) and to the empty-text arm of `built_in()`
  (`:625`).
- Modify: `crates/narsor-shared/src/config/file.rs:632`. Validate the new
  key with `parse_bind`, as `ServerBind` is validated.
- Modify: `crates/narsor-engine/src/auth/settings.rs`. Change
  `SecuritySettings` (`:43`), `from_config` (`:80`), `trusted_plan`
  (`:148`), `network_plan` (`:201`), `NetworkPlan` (`:324`) and the tests
  module (`:508`).
- Modify: `docs/user/configuration.md`. Add a row to the settings table
  after `server.bind` (`:159`), and the row `server.internal.bind | (new) |
  server` to the old-names table (`:314`).

**Interfaces:**
- Produces: `SettingKey::ServerInternalBind` with the path
  `"server.internal.bind"` and the variable `NARSOR_SERVER__INTERNAL__BIND`.
  The built-in value is empty text, which means not set.
- Produces: `SecuritySettings { internal_bind: Option<String>, .. }`. Empty
  text becomes `None`.
- Produces: `NetworkPlan { internal_bind: Option<SocketAddr>, .. }`.

- [ ] **Step 1: Write the failing test** in the tests module of
  `crates/narsor-engine/src/auth/settings.rs`. Extend `network()` with
  `bind: "0.0.0.0:8080"` and `internal_bind: None`:

```rust
#[test]
fn the_internal_listener_is_network_only_and_needs_its_own_port() {
    // (mode settings, internal bind, Ok(expected) or Err(substring))
    for (settings, internal, expected) in [
        (network(), Some("0.0.0.0:8081"), Ok(Some("0.0.0.0:8081"))),
        (network(), None, Ok(None)),
        (network(), Some("0.0.0.0:8080"), Err("server.internal.bind")),
        (network(), Some("no-port"), Err("server.internal.bind")),
        (trusted("127.0.0.1:0"), Some("127.0.0.1:8081"), Err("server.internal.bind")),
    ] {
        let settings = SecuritySettings { internal_bind: internal.map(str::to_string), ..settings };
        match (settings.validate(), expected) {
            (Ok(SecurityPlan::Network(plan)), Ok(want)) =>
                assert_eq!(plan.internal_bind, want.map(|a| a.parse().unwrap())),
            (Err(error), Err(named)) => assert!(error.to_string().contains(named), "{error}"),
            (other, want) => panic!("{internal:?}: {other:?}, expected {want:?}"),
        }
    }
}
```

- [ ] **Step 2: Run it.** Run `cargo test -p narsor-engine
  the_internal_listener_is_network_only`. Expected: the build fails because
  `internal_bind` is not a field.

- [ ] **Step 3: Implement the setting.**
  - Add the `SettingKey` variant and its entries in `narsor-shared`.
  - Read the value in `from_config` with
    `config.text(SettingKey::ServerInternalBind).filter(|t| !t.trim().is_empty())`.
  - In `trusted_plan`, add `(ServerInternalBind, internal_bind.is_some())`
    to `network_only`.
  - In `network_plan`, resolve the value with `resolve_bind` and keep the
    first address. If the port is not 0 and is the same as the port of
    `server.bind`, add the problem "server.internal.bind must name another
    port than server.bind".

- [ ] **Step 4: Run the test and the config suites.** Run `cargo test -p
  narsor-engine auth::settings`, then `cargo test --test integration
  config_`. Expected: PASS. `with_nothing_anywhere_every_scoped_setting_is_built_in`
  (`tests/integration/config_resolve.rs:260`) also covers the new key.

- [ ] **Step 5: Commit.** `✨ [NARSOR] feat(config): server.internal.bind setting`

### Task 2: The internal listener and the routing split

**Files:**
- Create: `crates/narsor-server/src/api/routes/internal.rs`
- Modify: `crates/narsor-server/src/api/routes.rs:54,89-136`
- Modify: `crates/narsor-server/src/api.rs:112-194` (`ApiHandle`),
  `:277-296` (`ServerSecurity`), `:321-383` (`serve`)
- Modify: `crates/narsor-server/src/runtime.rs:182` (log the internal
  address), `:355-375` (`observer_worker_settings`), `:436-475`
  (`server_security`)
- Modify: `crates/narsor-server/src/observer_worker.rs:103-155` (`observer_plan`)
- Modify: `crates/narsor-server/src/settings.rs:53`
- Create: `tests/integration/server_listeners.rs`. Register it in
  `tests/integration/main.rs`.
- Modify: `tests/integration/server_config.rs:90-115`
- Modify: `crates/narsor-server/src/auth_gate.rs:1-3`. Update the module
  doc: the trusted-proxy policy covers the public listener only.

**Interfaces:**
- Consumes: `NetworkPlan::internal_bind` (Task 1).
- Produces:
  - `pub const READY_PATH: &str = "/internal/v1/ready";` and `pub fn
    routes<S: Clone + Send + Sync + 'static>() -> Router<S>` in
    `api/routes/internal.rs`. `GET /internal/v1/ready` answers `200` with
    no body and no authentication. Plan F adds its sleep-status route to
    this file.
  - `pub fn public_router(auth: OwnerAuth, catalog_dir: PathBuf, services:
    ApiServices, control: Option<Arc<ProtocolService>>) -> Router`. It
    serves the owner routes behind `require_owner`, `gate::auth_routes`,
    and the controller and runner routes (not the observer routes) for
    out-of-cluster controllers (remote-backends.md §14).
  - `pub fn internal_router(control: Option<Arc<ProtocolService>>) ->
    Router`. It serves the controller, observer and runner routes (when
    there is a control plane), plus `internal::routes()`.
  - `router(auth, catalog_dir, services)` keeps its signature. It serves
    one listener as today: `public_router` merged with the machine routes,
    without `/internal/v1/ready`.
  - `ServerSecurity::Network { bind, internal_bind: Option<SocketAddr>,
    auth, proxy, cors }`.
  - `ApiHandle::internal_addr(&self) -> Option<SocketAddr>`.
  - `fn worker_url(configured: Option<String>, public: SocketAddr, internal:
    Option<SocketAddr>) -> String` in `runtime.rs`. The precedence is: the
    configured URL, then the internal address, then the public address. An
    unspecified IP (`0.0.0.0`, `::`) becomes the loopback address of the
    same family.
  - `observer_plan(config: &Resolved, needs_url: bool)`. `configure` passes
    `network && internal_bind.is_none()`.

- [ ] **Step 1: Write the failing routing test** in
  `tests/integration/server_listeners.rs`.
  - Build a `ProtocolService` as `tests/integration/branches.rs:238-252`
    does.
  - Build `NetworkAuth::new(OidcVerifier::new(OidcSettings::new("https://issuer.example",
    "narsor")).unwrap(), OwnerStore::open(&ServerStatePaths::new(&state),
    "https://issuer.example", None).unwrap().0)`.
  - Call `serve` with `bind` and `internal_bind` both `127.0.0.1:0`,
    trusted proxy `127.0.0.1/32`, and deny-all CORS.
  - Send the requests with `reqwest`. Add `reqwest` from
    `Cargo.toml:96` to the root dev-dependencies if it is not there.

```rust
#[tokio::test]
async fn each_listener_serves_only_its_own_routes() {
    let server = network_server(Some(loopback0())).await;
    let public = server.addr();
    let internal = server.internal_addr().expect("an internal listener");
    // (listener, method, path, send X-Forwarded-Proto: https, expected status or "served")
    for (addr, method, path, proxied, expected) in [
        (public, "GET", "/internal/v1/ready", true, Status(404)),
        (public, "POST", "/controller/v1/heartbeat", true, Status(404)),
        (public, "GET", "/runner/v1/poll", true, Status(404)),
        (public, "POST", "/observer/v1/worker/claim", true, Status(404)),
        (public, "GET", "/auth/v1/whoami", true, Status(401)),
        (public, "GET", "/auth/v1/whoami", false, Status(403)), // proxy check stays
        (internal, "GET", "/internal/v1/ready", false, Status(200)),
        (internal, "POST", "/controller/v1/heartbeat", false, Served), // its own gate: not 403/404
        (internal, "GET", "/runner/v1/poll", false, Served),
        (internal, "POST", "/observer/v1/worker/claim", false, Served),
        (internal, "GET", "/control/v1/tasks", false, Status(404)),
        (internal, "GET", "/auth/v1/whoami", false, Status(404)),
    ] { /* send; assert */ }
}

#[tokio::test]
async fn without_an_internal_listener_one_listener_serves_everything_behind_the_proxy_check() {
    let server = network_server(None).await;
    assert_eq!(server.internal_addr(), None);
    // POST /controller/v1/heartbeat: proxied -> Served, unproxied -> 403;
    // GET /internal/v1/ready proxied -> 404
}
```

  `Served` means the status is neither `403` nor `404`.

- [ ] **Step 2: Write the failing `worker_url` test** in the tests module of
  `crates/narsor-server/src/runtime.rs:636`:

```rust
#[test]
fn the_observer_worker_gets_a_reachable_url() {
    let public: SocketAddr = "127.0.0.1:4000".parse().unwrap();
    for (configured, internal, want) in [
        (Some("https://narsor.example"), Some("0.0.0.0:8081"), "https://narsor.example"),
        (None, Some("0.0.0.0:8081"), "http://127.0.0.1:8081"),
        (None, Some("[::]:8081"), "http://[::1]:8081"),
        (None, Some("10.1.2.3:8081"), "http://10.1.2.3:8081"),
        (None, None, "http://127.0.0.1:4000"),
    ] {
        assert_eq!(worker_url(configured.map(Into::into), public, internal.map(|a| a.parse().unwrap())), want);
    }
}
```

- [ ] **Step 3: Extend the observer config test.** In
  `an_observer_worker_that_could_not_run_is_refused_before_anything_starts`,
  add a passing case to the same file:
  `an_observer_worker_needs_no_url_when_the_internal_listener_serves_it`.
  It uses network mode with a full OIDC/TLS configuration,
  `internal: { bind: 127.0.0.1:8081 }` and `observer: { enabled: true,
  insecure_same_user: true }`. It asserts that `server_problems(&[])` is
  empty.

- [ ] **Step 4: Run the tests.** Run `cargo test --test integration
  server_listeners server_config` and `cargo test -p narsor-server
  the_observer_worker_gets`. Expected: FAIL (compile errors).

- [ ] **Step 5: Implement the split.**
  - Add `internal.rs` and the two router functions.
  - In `serve`, bind the internal listener only for `Network` with
    `internal_bind: Some`. The internal app has no `require_trusted_proxy`
    layer and no CORS layer.
  - Replace the single `Notify` with `tokio::sync::watch::channel(false)`.
    Both serving tasks shut down gracefully on `changed()`.
    `stop_accepting` sends `true`, and `wait_drained` joins both tasks.
  - In `server_security`, pass `network.internal_bind` through.
    `observer_worker_settings` uses `worker_url`.

- [ ] **Step 6: Run the tests.** Same commands as Step 4. Expected: PASS.
  Then run `cargo test --workspace`. Expected: PASS.

- [ ] **Step 7: Add the architecture decision.** Add the row `D91` to
  `docs/dev/architecture.md` after `D90`, titled "Two listeners in network
  mode". It says what each listener serves, why the internal one has no
  proxy check (signed controller requests, per-task runner credentials,
  the observer worker key and run tokens), and that `/internal/v1/*`
  exists only on the internal listener.

- [ ] **Step 8: Commit.** `✨ [NARSOR] feat(server): internal listener for controllers, runners and the observer worker`

### Task 3: The `narsor-platform` chart and shared bindings

**Files:**
- Create: `deploy/helm/narsor-platform/Chart.yaml` (`apiVersion: v2`,
  `name: narsor-platform`, `version: 0.1.0`, `kubeVersion: ">=1.30.0-0"`)
- Create: `deploy/helm/narsor-platform/values.yaml`
- Create: `deploy/helm/narsor-platform/templates/admission-policies.yaml`.
  It is plain YAML with no template directive: three policies and three
  bindings.
- Create: `deploy/helm/narsor-platform/templates/storage-class.yaml`
- Create: `deploy/helm/narsor-platform/templates/storageclass-reader.yaml`
- Modify: `deploy/kubernetes/admission-policy.yaml`. Its bindings become
  the shared bindings, byte-identical to the chart's. Its
  `narsor-admission` ConfigMap stays.
- Modify: `deploy/kubernetes/controller-rbac.yaml:84-96`. The
  ClusterRoleBinding becomes the shared one (see below).
- Modify: `deploy/kubernetes/namespaces.yaml:7-9`. Update the comment: the
  bindings are shared.
- Modify: `tests/integration/kubernetes_adapter.rs:2253-2400`
  (`the_admission_policy_covers_the_pod_contract`). Update the binding
  assertions and the doc comment.
- Modify: `tests/integration/deploy_manifests.rs`. Add the consistency
  test.
- Create: `tests/integration/helm_charts.rs` (register it in `main.rs`)
  and `tests/fixtures/helm/instance-values.yaml` (used in Task 4).
- Modify: `.github/workflows/ci.yml`. Add a step after "Test workspace"
  that installs Helm with `azure/setup-helm`, pinned by commit SHA (the
  executor looks up the SHA of tag `v4`) and with `version: v3.16.4`. The
  step then runs `cargo test --locked --test integration helm_charts --
  --ignored`.

**Interfaces:**
- Produces (cluster-scoped, fixed names, nothing per user):
  - The `ValidatingAdmissionPolicy` objects `narsor-task-pods`,
    `narsor-task-storage` and `narsor-controller-delete-guard`, with the
    rules unchanged.
  - The `ValidatingAdmissionPolicyBinding` objects with the same names.
    Each has `validationActions: [Deny]`. The first two have `paramRef: {
    name: narsor-admission, parameterNotFoundAction: Deny }` with no
    `namespace`. None has `matchResources`.
  - `ClusterRole narsor-controller-storageclasses`: `get` on
    `storage.k8s.io/storageclasses`.
  - `ClusterRoleBinding narsor-controller-storageclasses` to the Group
    `system:serviceaccounts`.
  - Optional `StorageClass {{ storageClass.name }}` with `reclaimPolicy:
    Delete`.
- Platform values: `storageClass.create` (true), `storageClass.name`
  (`narsor-delete`), `storageClass.provisioner` (`""`; the chart fails when
  `create` is true and the provisioner is empty),
  `storageClass.volumeBindingMode` (`WaitForFirstConsumer`),
  `storageClass.parameters` (`{}`).
- Test helper for Task 4: `fn helm_template(chart: &str, release_namespace:
  &str, sets: &[(&str, &str)]) -> Result<Vec<serde_json::Value>, String>`.
  It runs `helm template t deploy/helm/<chart> -n <ns> --set-string k=v …`
  (the instance chart also gets `-f tests/fixtures/helm/instance-values.yaml`),
  and returns the documents, or helm's stderr.

- [ ] **Step 1: Write the failing consistency test** in
  `tests/integration/deploy_manifests.rs`:
  `the_platform_chart_carries_the_reference_admission_policies`. It parses
  both files with `serde_yaml`. It asserts that the
  `ValidatingAdmissionPolicy` and `ValidatingAdmissionPolicyBinding`
  documents of `deploy/helm/narsor-platform/templates/admission-policies.yaml`
  are equal, as JSON values in the same order, to those of
  `deploy/kubernetes/admission-policy.yaml`. It also asserts that the
  chart file contains no `{{`.

- [ ] **Step 2: Change the binding assertions** in
  `the_admission_policy_covers_the_pod_contract`. For the two
  parameterized bindings, assert that `paramRef.namespace` is null,
  `parameterNotFoundAction == "Deny"` and `matchResources` is null. For
  the delete-guard binding, assert that `matchResources` is null. Delete
  the namespace-selector assertions (`:2302-2307`, `:2348-2352`). The
  match-condition assertion on `request.userInfo.username` stays: it is
  now the only scoping.

- [ ] **Step 3: Write the failing chart tests** in
  `tests/integration/helm_charts.rs`. Each test has `#[ignore = "needs
  helm on PATH; CI runs it"]`.
  - `the_platform_chart_binds_every_namespace_with_one_binding_per_policy`:
    with `storageClass.provisioner=rancher.io/local-path`, assert three
    bindings as described above; only the cluster-scoped kinds listed
    above; one StorageClass with `reclaimPolicy: Delete` and the given
    provisioner; and the ClusterRoleBinding subject `{kind: Group, name:
    system:serviceaccounts}` with role rules exactly `[get storageclasses]`.
  - `the_platform_storage_class_follows_its_values` (table):
    `create=false` renders no StorageClass;
    `create=true, provisioner=""` makes helm fail with stderr containing
    `storageClass.provisioner`.
  - `both_charts_pass_helm_lint`: `helm lint deploy/helm/narsor-platform
    --set storageClass.provisioner=x` succeeds. Task 4 adds the instance
    chart to this test.

- [ ] **Step 4: Run them.** Run `cargo test --test integration
  deploy_manifests kubernetes_adapter::the_admission` and `cargo test
  --test integration helm_charts -- --ignored`. Expected: FAIL.

- [ ] **Step 5: Write the chart and change the reference manifests.** Copy
  the three policies verbatim from `deploy/kubernetes/admission-policy.yaml`.
  Replace each comment "Per-user bindings …" with "One shared binding;
  the policy matches only the requesting namespace's narsor-controller".
  Above the ClusterRoleBinding, add a comment that the group includes
  every ServiceAccount. Task Pods mount no token (admission rule), so the
  task account cannot use the grant.

- [ ] **Step 6: Run the tests.** Same commands as Step 4. Expected: PASS.

- [ ] **Step 7: Commit.** `✨ [NARSOR] feat(deploy): narsor-platform chart with shared admission bindings`

### Task 4: The `narsor-instance` chart

**Files:**
- Create: `deploy/helm/narsor-instance/Chart.yaml` (`name:
  narsor-instance`, `version: 0.1.0`, `kubeVersion: ">=1.30.0-0"`)
- Create: `deploy/helm/narsor-instance/values.yaml`
- Create: `deploy/helm/narsor-instance/files/catalog-init.sh`
- Create under `deploy/helm/narsor-instance/templates/`:
  `_helpers.tpl`, `namespace.yaml`, `rbac-controller.yaml`,
  `serviceaccount-task.yaml`, `rbac-owner.yaml`, `rbac-gateway.yaml`,
  `admission-params.yaml`, `controller.yaml`, `server.yaml`,
  `catalog.yaml`, `quota.yaml`, `limitrange.yaml`, `networkpolicies.yaml`
- Modify: `tests/integration/helm_charts.rs` and
  `tests/fixtures/helm/instance-values.yaml`. The fixture has `user:
  alice`, four digest images under `registry.example/narsor/`,
  `oidc.issuer: https://issuer.example`, `oidc.audience: narsor-api`,
  `server.trustedProxies: [10.42.0.0/16]`, `seed: true` and
  `owner.kubeSubjects: [{kind: User, name: alice@example.com, apiGroup:
  rbac.authorization.k8s.io}]`.

**Interfaces:**
- Consumes: `server.internal.bind` (Task 1), `/internal/v1/ready` (Task 2),
  and the platform's StorageClass and policies (Task 3).
- Produces the values below. The contract names are fixed. The other names
  are plan B's.

| Value | Default | Use |
| --- | --- | --- |
| `user` | required; `^[a-z0-9]([-a-z0-9]*[a-z0-9])?$`, ≤ 54 chars | namespace suffix |
| `namespace` | `narsor-u-<user>` | every object; the chart fails when it equals `.Release.Namespace` |
| `namespaceLabels`, `namespaceAnnotations` | `{}` | added to the Namespace; the PSA labels cannot be overridden |
| `images.server`, `.controller`, `.runtime`, `.taskBase` | required; `^[a-z0-9.:/_-]+@sha256:[0-9a-f]{64}$` | Deployments; `runtime.yaml` |
| `oidc.issuer`, `oidc.audience` | required | `server.oidc.*` |
| `server.trustedProxies` | required, non-empty list | `server.tls.trusted_proxies` (the pod CIDR of the gateway or ingress controller) |
| `server.ownerSubject` | `""` | `server.owner_subject` when set |
| `server.publicPort`, `server.internalPort` | `8080`, `8081` | binds, container ports, Service |
| `server.resources`, `controller.resources` | requests `50m/128Mi`, limit `1Gi`; requests `50m/64Mi`, limit `256Mi` | containers |
| `server.extraContainers`, `server.extraVolumes` | `[]` | appended to the server Pod (the kind smoke test adds its OIDC issuer) |
| `persistence.storageClassName` | `""` (cluster default) | server and controller state PVCs |
| `persistence.serverSize`, `persistence.controllerSize` | `1Gi`, `16Mi` | PVCs |
| `storageClass` | `narsor-delete` | task PVCs: `backend.yaml` and `narsor-admission` |
| `backend.id` | `k8s` | catalogue `backend-<id>.yaml`, `server.defaults.backend` |
| `backend.maxConcurrentTasks`, `.defaultResources`, `.maxResources`, `.storageMib`, `.harnesses`, `.startTimeoutSecs` | `2`, `{1000m, 2048Mi}`, `{2000m, 4096Mi}`, `10240`, `[claude-code]`, `900` | seed `backend.yaml` and the catalogue backend |
| `backend.allowedRegistries` | `[]` | added to the registry prefixes of `images.runtime` and `images.taskBase` (text up to and including the last `/` before `@`) |
| `backend.allowedSecrets`, `backend.profileSecret` | `[]`, `""` | seed `backend.yaml` and `narsor-admission` |
| `catalog.files` | `{}` | extra keys of the seed catalogue (key scheme as in `files/catalog-init.sh`) |
| `seed` | `true` | user-owned objects, see Global Constraints |
| `owner.kubeSubjects` | `[]` | RoleBinding `narsor-owner` to ClusterRole `admin`; no binding when empty |
| `bootstrapEnrollment.secretName` | `narsor-bootstrap-enrollment` | controller `NARSOR_ENROLLMENT_CODE` from key `code`, `optional: true` |
| `gateway.namespace`, `gateway.serviceAccount` | `narsor-system`, `narsor-gateway` | gateway RoleBinding subject; NetworkPolicy peer |
| `gateway.podLabels` | `{app.kubernetes.io/name: narsor-gateway}` | NetworkPolicy peer |
| `quota.enabled`, `quota.hard` | `true`; `requests.cpu: "4"`, `requests.memory: 8Gi`, `requests.storage: 200Gi`, `persistentvolumeclaims: "20"`, `pods: "20"` | ResourceQuota `narsor-quota` |
| `limitRange.enabled`, `limitRange.defaultRequest`, `limitRange.default` | `true`; `100m/128Mi`; `1/1Gi` | LimitRange `narsor-limits` (type Container) |
| `networkPolicies.enabled` | `true` | the three policies below |
| `networkPolicies.publicFrom` | `[]` = the gateway peer | NetworkPolicyPeers allowed to the public port (before plan F: the ingress controller) |
| `networkPolicies.taskEgress.blockedCidrs` | `[10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10]` | `except` of the task egress `0.0.0.0/0` rule |
| `networkPolicies.taskEgress.extraTo` | `[]` | extra egress rules for tasks (internal Git hosts) |
| `networkPolicies.dnsNamespace` | `kube-system` | task DNS egress, ports 53 UDP and TCP |

- The rendered objects. All are in `namespace` except the Namespace itself.
  - `Namespace` with the PSA labels plus `namespaceLabels`, and the
    annotations `namespaceAnnotations` and `helm.sh/resource-policy: keep`.
  - `ServiceAccount narsor-controller`, `Role narsor-controller` and
    `RoleBinding narsor-controller`, as in
    `deploy/kubernetes/controller-rbac.yaml:22-79`.
  - `ServiceAccount narsor-task` (`automountServiceAccountToken: false`).
  - `RoleBinding narsor-owner` (ClusterRole `admin`).
  - `Role narsor-gateway`: `deployments/scale` get, patch and update;
    `deployments` get, both `resourceNames: [narsor-server,
    narsor-controller]`; `configmaps` get, patch and update with
    `resourceNames: [narsor-gateway-state]`; `services` and `endpoints`
    get. (Changed after review: no `patch` on `deployments`; the gateway's
    state lives in the seeded and kept ConfigMap `narsor-gateway-state`,
    keys `owner-iss`, `owner-sub`, `wake-at`.) Also `RoleBinding
    narsor-gateway` to `gateway.serviceAccount` in `gateway.namespace`.
  - Seeded and kept: `ConfigMap narsor-admission`, `ConfigMap
    narsor-controller-config` (`backend.yaml`, with `namespace` set to the
    instance namespace) and `ConfigMap narsor-catalog` (`backend-<id>.yaml`,
    `profile-default.yaml`, `runtime.yaml` with `bundle: <images.runtime>`
    and `task_image.base: <images.taskBase>`, plus `catalog.files`).
  - `PersistentVolumeClaim narsor-controller-state` and `Deployment
    narsor-controller`, as in `deploy/kubernetes/controller.yaml:76-170`.
    The image and resources come from the values.
    `NARSOR_CONTROL_PLANE=http://narsor-server.<ns>.svc:<internalPort>`.
    There is no `NARSOR_PROFILE_EDIT_DIR`.
  - `ConfigMap narsor-server-config`, owned by the chart and rendered on
    every upgrade. It holds `config.yaml`: `global.root: /var/lib/narsor`;
    `server.catalog/state/work`; `mode: network`; `bind:
    0.0.0.0:<publicPort>`; `internal.bind: 0.0.0.0:<internalPort>`; `oidc`;
    `tls: {termination: proxy, trusted_proxies}`; `defaults.backend`;
    `observer: {enabled: true, insecure_same_user: true, secrets_dir:
    /run/narsor/observer-secrets}`. There is no `server_url`: the worker
    uses the internal listener (Task 2).
  - `PersistentVolumeClaim narsor-server-data`.
  - `Deployment narsor-server`, built from the kind manifest without the
    `proxy` and `oidc` containers:
    - **no `spec.replicas`** (the Deployment default is 1; plans C and F
      require this: a rendered value would make `helm upgrade` wake a
      sleeping instance through Helm's three-way merge — the same holds
      for `narsor-controller`), `Recreate`,
      `automountServiceAccountToken: false`, and the pod security context
      from the kind manifest. The chart test asserts that neither
      Deployment renders `spec.replicas`.
    - The annotation `checksum/config` is the sha256 of
      `narsor-server-config`.
    - The init container `catalog` runs `sh -ec` with
      `.Files.Get "files/catalog-init.sh"`.
    - The container `server` runs `/opt/narsor/bin/narsor-server --config
      /etc/narsor/config.yaml`, with the ports `public` and `internal` and
      a `readinessProbe` `httpGet /internal/v1/ready` on port `internal`.
    - The volumes `data`, `config`, `catalog`, `observer-secrets` (Secret
      `narsor-observer-secrets`, optional, `defaultMode: 0440`), `run`
      (memory) and `tmp`, plus `server.extraVolumes`.
  - `Service narsor-server`, `ClusterIP`, with the ports `public` and
    `internal`.
  - Optional: `ResourceQuota narsor-quota` and `LimitRange narsor-limits`.
  - When `networkPolicies.enabled` is true, three NetworkPolicies:
    - `narsor-server-public`: the server Pods, ingress on `public` only
      from `publicFrom`, or from the gateway peer (`namespaceSelector
      kubernetes.io/metadata.name: <gateway.namespace>` plus `podSelector
      <gateway.podLabels>`).
    - `narsor-server-internal`: the server Pods, ingress on `internal` from
      `podSelector: {}` (same namespace) and from the gateway peer.
    - `narsor-task-egress`: the Pods with `app.kubernetes.io/managed-by:
      narsor` and `narsor.dev/component In [workload, reader]`, with
      `policyTypes: [Egress]`. Egress is allowed to the server Pods on
      `internal`, to DNS in `dnsNamespace`, to `0.0.0.0/0` except
      `blockedCidrs`, and to `extraTo`.

- [ ] **Step 1: Write the failing catalogue-script test** (not ignored: it
  needs only `sh`). In `helm_charts.rs`, write
  `the_catalog_copy_maps_every_key_and_leaves_the_repositories_alone`.
  - Run `sh deploy/helm/narsor-instance/files/catalog-init.sh` with
    `NARSOR_SEED=<tmp>/seed` and `NARSOR_ROOT=<tmp>/root` (the script
    defaults them to `/seed` and `/var/lib/narsor`). The seed holds
    `backend-k8s.yaml`, `profile-default.yaml`,
    `workflow-w.yaml`, `automation-a--b--check.sh`, `queue-q.yaml`,
    `runtime.yaml` and `notes.txt`.
  - The root already holds `catalog/automations/old/automation.yaml`,
    `catalog/queues/old.yaml` and `catalog/repositories/api.yaml`.
  - Assert these files exist: `backends/k8s.yaml`, `profiles/default.yaml`,
    `workflows/w.yaml`, `automations/a--b/check.sh`, `queues/q.yaml`,
    `runtime/runtime.yaml` and `notes.txt`. Assert that `automations/old`
    and `queues/old.yaml` are gone. Assert that `repositories/api.yaml` is
    unchanged. Assert that `state/` and `work/` exist.

- [ ] **Step 2: Write the failing chart tests** (`#[ignore = "needs helm"]`),
  each with `helm_template("narsor-instance", "narsor-system", …)`:
  - `the_instance_chart_renders_one_locked_down_instance`:
    - Every namespaced document is in `narsor-u-alice`. The only
      cluster-scoped document is the Namespace, with
      `pod-security.kubernetes.io/enforce: restricted` and the keep
      annotation.
    - The Service ports are `{public: 8080, internal: 8081}`.
    - The controller's `NARSOR_CONTROL_PLANE` is
      `http://narsor-server.narsor-u-alice.svc:8081`.
    - The controller's `NARSOR_ENROLLMENT_CODE` comes from
      `secretKeyRef {name: narsor-bootstrap-enrollment, key: code,
      optional: true}`.
    - Parse the server `config.yaml`: `server.internal.bind ==
      "0.0.0.0:8081"`, `server.observer.insecure_same_user == true`, and
      there is no `server.observer.server_url`.
    - The readiness probe path is `/internal/v1/ready`.
    - No container is named `proxy`. Every image contains `@sha256:`.
      Every container has `allowPrivilegeEscalation: false` and drops
      `ALL`.
    - `narsor-owner` binds ClusterRole `admin` to the fixture's subject.
    - The `narsor-gateway` Role rules are exactly the set listed above.
      Its binding subject is `ServiceAccount narsor-gateway` in
      `narsor-system`.
    - Every other RoleBinding refers to a `Role`.
    - The `narsor-task` account is in no binding.
  - `the_seeded_admission_parameters_agree_with_the_controller_configuration`:
    reuse the agreement assertions of
    `tests/integration/kubernetes_adapter.rs:2355-2400`
    (`KubernetesBackendConfig::problems()` is empty, and the service
    account, storage class, registries and secrets agree). Also assert
    that `allowedRegistries` contains `registry.example/narsor/` without
    any value set (Review Focus 5).
  - `user_owned_objects_are_seeded_once_and_kept` (table over `seed`):
    `true` renders `narsor-catalog`, `narsor-admission` and
    `narsor-controller-config`, each with `helm.sh/resource-policy: keep`.
    `false` renders none of them, but still renders `narsor-server-config`
    and both Deployments.
  - `optional_objects_follow_their_switches` (table): `quota.enabled=false`
    renders no ResourceQuota. `limitRange.enabled=false` renders no
    LimitRange. `networkPolicies.enabled=false` renders no
    NetworkPolicy. `owner.kubeSubjects=null` renders no `narsor-owner`.
    `networkPolicies.publicFrom[0].namespaceSelector.matchLabels.x=y`
    replaces the gateway peer on `narsor-server-public` only. With the
    defaults, `narsor-task-egress` excludes `10.0.0.0/8`.
  - `the_instance_chart_refuses_what_it_cannot_install` (table; helm
    fails, and stderr names the value):
    - `images.server=registry.example/narsor/server:1.0` → `images.server`
    - `user=Alice` → `user`
    - `user=` with 55 × `a` → `user`
    - `oidc.issuer=` → `oidc.issuer`
    - `server.trustedProxies=null` → `server.trustedProxies`
    - release namespace `narsor-u-alice` → `namespace`
  - Add `helm lint deploy/helm/narsor-instance -f
    tests/fixtures/helm/instance-values.yaml` to `both_charts_pass_helm_lint`.

- [ ] **Step 3: Run them.** Run `cargo test --test integration
  helm_charts -- --include-ignored`. Expected: FAIL (no chart, no
  script).

- [ ] **Step 4: Write `files/catalog-init.sh`.** It is the kind init script
  with these changes:
  - `NARSOR_SEED` and `NARSOR_ROOT` are parameters.
  - `runtime.yaml` goes to `runtime/runtime.yaml`, as the table in
    `docs/operations/remote-backends.md` says.
  - The observer-secret copy stays.
  - It never touches `repositories/`.

- [ ] **Step 5: Write the chart.** Put these helpers in `_helpers.tpl`:
  - `narsor-instance.namespace`
  - `narsor-instance.validate`: every `fail` in the refusal table, called
    from `namespace.yaml`
  - `narsor-instance.registryPrefix` (an image reference to its prefix)
  - `narsor-instance.seeded` (dict with `root` and `name`). It returns
    `"true"` when `seed` is true and `lookup "v1" "ConfigMap" <ns> <name>`
    is empty.
  - `narsor-instance.labels`

  Every seeded template is wrapped in the `seeded` check.

- [ ] **Step 6: Run the tests.** Same command as Step 3. Expected: PASS.
  Then run `cargo test --workspace`. Expected: PASS.

- [ ] **Step 7: Commit.** `✨ [NARSOR] feat(deploy): narsor-instance chart`

### Task 5: kind smoke test of the charts

**Files:**
- Create: `deploy/kind/smoke-charts.sh`
- Create: `deploy/kind/dev-oidc.py`. Copy it from the untracked
  `/home/artur/Projekty/narsor/deploy/kind/dev-oidc.py`. Read the whole
  file first, and keep it as it is.
- Create: `deploy/kind/dev-oidc.Dockerfile`: the pinned
  `debian:trixie-slim` digest from `dist/images/Dockerfile`, plus
  `python3` and `python3-cryptography`, `USER 65532`, and `dev-oidc.py` in
  `/opt/dev-oidc/`.
- Do not bring the rest of the untracked `deploy/kind/` (`server.yaml`,
  `server.sh`, `Caddyfile`, `images.Dockerfile`, Polish `setup.sh`) into
  the branch. The charts replace it.

**Interfaces:**
- Consumes: both charts, `dist/package-linux.sh`, `dist/images/build.sh`,
  and the admin route `POST /control/v1/backends/{id}/enrollments` →
  `{"enrollment_code": …}`, and `GET /control/v1/controllers` →
  `{"controllers": [{"holds_lease": bool, …}]}`
  (`crates/narsor-protocol/src/controller/enrollment.rs:84-120`).
- Produces: `deploy/kind/smoke-charts.sh [--keep]`. It exits 0 only when
  every check passes. The variables are `NARSOR_KIND_CLUSTER` (default
  `narsor-charts`), `NARSOR_KIND_REGISTRY` (default `localhost:5001`) and
  `NARSOR_RELEASE_DIR` (default: build with `dist/package-linux.sh`).

- [ ] **Step 1: Write the script.** It does these steps in this order:
  1. Create the kind cluster with the kind local-registry recipe (registry
     container `kind-registry` on `NARSOR_KIND_REGISTRY`, a
     `containerdConfigPatches` mirror, `docker network connect kind`, and
     the `local-registry-hosting` ConfigMap), unless it exists.
  2. Run `dist/images/build.sh <release> <registry>/narsor smoke --push`.
     Build and push `dev-oidc` and get its digest.
  3. Run `helm upgrade --install narsor-platform
     deploy/helm/narsor-platform -n narsor-system --create-namespace
     --set storageClass.provisioner=rancher.io/local-path`.
  4. For the users `alice` and `bob`, run `helm upgrade --install
     narsor-<user> deploy/helm/narsor-instance -n narsor-system` with the
     image digests, `oidc.issuer=http://127.0.0.1:5556`,
     `oidc.audience=narsor-api`, `server.ownerSubject=kind-owner` and
     `server.trustedProxies={127.0.0.1/32}`. The `server.extraContainers`
     and `server.extraVolumes` values add a restricted-compliant
     `dev-oidc` sidecar that reads the Secret `narsor-dev-oidc`. Then
     create that Secret from a key generated on the workstation (as
     `server.sh` does).
  5. `kubectl rollout status deploy/narsor-server`. Check readiness inside
     the Pod: `kubectl exec deploy/narsor-server -c server -- curl -fsS
     http://127.0.0.1:8081/internal/v1/ready`.
  6. Port-forward the public port. Mint a token with `dev-oidc.py mint`.
     Get an enrollment code with `curl -H 'X-Forwarded-Proto: https'`.
     Create `narsor-bootstrap-enrollment`. Run `kubectl rollout restart
     deploy/narsor-controller`. Poll `GET /control/v1/controllers` for 60
     s, until `holds_lease` is true. This proves that the controller
     reached `narsor-server.<ns>.svc:8081`.
  7. Check the public port: the same `GET /control/v1/controllers` without
     `X-Forwarded-Proto` gives `403`, and `GET /internal/v1/ready` through
     the port-forward gives `404`.
  8. Check the shared bindings. Run `kubectl -n narsor-u-bob run probe
     --image=busybox --restart=Never
     --as=system:serviceaccount:narsor-u-bob:narsor-controller`. It must
     be denied by `narsor-task-pods`. Delete `narsor-admission` in bob,
     run the same command, and expect a denial that names the missing
     parameter.
  9. Check that the seed is kept. `kubectl patch configmap narsor-catalog
     -n narsor-u-alice` with a new key `notes.txt`. Then run `helm upgrade
     narsor-alice … --reuse-values --set seed=false`. The key must still
     be there. Run the upgrade again with `seed=true`: the key must still
     be there.
  10. Unless `--keep` is given, delete the cluster.

- [ ] **Step 2: Run it.** Run `bash deploy/kind/smoke-charts.sh`.
  Expected: every check reports `ok`, and the exit status is 0. If a
  check fails, fix the chart (Task 3 or Task 4), and add its condition to
  the matching `helm_charts` test when `helm template` can show it.

- [ ] **Step 3: Commit.** `✅ [NARSOR] test(deploy): kind smoke test of the Helm charts`

### Task 6: Documentation

**Files:**
- Modify: `docs/operations/remote-backends.md`
  - §3 "The catalogue in a ConfigMap" (`:315-344`): the chart's init
    script, the ConfigMap is seeded once and then owned by the user,
    `repositories/` stays on the volume, and `kubectl rollout restart
    deploy/narsor-server` applies an edit.
  - §5 (`:384-568`): rewrite it, see Step 1.
  - §6 (`:570-606`): the Secret is `narsor-bootstrap-enrollment`, the
    control plane URL is the internal Service URL, and plan C will make
    this step automatic.
  - §12 (`:1044-1074`): add `deploy/kind/smoke-charts.sh`.
  - §13 (`:1076-1097`): replace "Narsor does not isolate task egress" with
    the default NetworkPolicies and their limits. Add the observer
    same-user limitation and the plain HTTP on the internal port.
- Modify: `deploy/kubernetes/controller.yaml:5-7`. The comment says: in a
  cluster with the chart, the URL is
  `http://narsor-server.<ns>.svc:8081`.
- Modify: `docs/operations/installation.md` near `:440`. Link the charts
  as the Kubernetes installation path.

- [ ] **Step 1: Rewrite §5 "Installing on Kubernetes".** Use these
  subsections:
  1. Requirements: Kubernetes ≥ 1.30, Helm ≥ 3.14, a provisioner or an
     existing class with `reclaimPolicy: Delete`, and a CNI that enforces
     NetworkPolicies (otherwise only the authorization in "Cross-namespace
     calls" protects the internal port).
  2. Roles: the table from the spec's "Roles" section, and what each role
     installs.
  3. The platform (cluster administrator, once): the `helm install`
     command and the platform values table. Shared bindings: one per
     policy, with the parameters taken from the requesting namespace. A
     namespace without `narsor-admission` is denied.
  4. An instance (Narsor administrator): the `helm install narsor-<user> …
     -n narsor-system` command with the required values, and the values
     table from Task 4. Explain why the release lives outside the user
     namespace: the chart owns the Namespace object, which is kept on
     uninstall. Delete the namespace explicitly to remove the data.
  5. Two listeners: what each port serves, the Service, the observer
     worker's internal URL, and that `server.tls.trusted_proxies` is the
     pod CIDR of the gateway (plan F) or of the ingress controller until
     then.
  6. User-owned objects: seed and keep, and what the user edits with
     `kubectl` (catalogue, `narsor-admission`, `backend.yaml`, Secrets).
     Keep `backend.yaml` and `narsor-admission` in step (keep today's
     table). Keep the `claude_profile_*` and `harness_home` text.
  7. Upgrades: first the server with `helm upgrade --reuse-values --set
     images.server=…`, `rollout status`, then the controller with
     `images.controller`, `images.runtime` and `images.taskBase`. The
     control plane goes before the controllers. Use `seed=false` on every
     upgrade.
  8. Plain manifests: `deploy/kubernetes/` is the reference the charts are
     tested against. It uses the same shared bindings. Remove every
     per-instance binding name from the text.

- [ ] **Step 2: Check the links.** Run `cargo test --test integration
  docs_links`. Expected: PASS.

- [ ] **Step 3: Commit.** `📝 [NARSOR] docs(deploy): install Narsor on Kubernetes with Helm`

---

## Self-review

- **Spec coverage:**
  - Two listeners: Tasks 1 and 2.
  - Cross-namespace calls: Task 2. The internal port has no owner routes,
    and the machine routes keep their own gates. The gateway secret is
    plan F.
  - Default NetworkPolicies: Task 4.
  - Platform chart (shared bindings without `paramRef.namespace` and
    without a selector, optional StorageClass, read binding): Task 3.
  - Instance chart (namespace, RBAC, `admin` binding, gateway binding,
    controller, server, PVCs, Service, seeded user objects,
    quota/LimitRange, labels/annotations, digests): Task 4.
  - Catalogue copy at start that does not undo user edits: Task 4. The
    user edits the ConfigMap, and the copy keeps running.
  - Observer in the same-user mode: Tasks 2 and 4.
  - Chart tests and the kind smoke test: Tasks 3, 4 and 5.
  - §5 docs: Task 6.
  - Enrollment stays manual: Tasks 4 and 5.
- **Types:** `internal_bind` is `Option<String>` in `SecuritySettings` and
  `Option<SocketAddr>` in `NetworkPlan` and `ServerSecurity::Network`.
  `READY_PATH`, `public_router`, `internal_router`, `worker_url` and
  `helm_template` are defined once and used with the same signatures.
- **Proportion:** there is no function body except the test tables. The
  charts are specified by their objects and values, not by YAML.

## Ruling added after review (Artur, 2026-12-09)

The public listener keeps serving `/controller/v1` and `/runner/v1` when
the internal listener is on. Reason: a computer as a backend
(remote-backends.md §14) runs `narsor-controller local` and its runners
outside the cluster; they reach the control plane only through the public
URL. Those routes have their own authentication (controller signature,
per-incarnation runner credential), so serving them on both listeners adds
no owner-route exposure. Task 2's routing table must list them as served
on both ports, and `/observer/v1/*` and `/internal/v1/*` as internal only.
