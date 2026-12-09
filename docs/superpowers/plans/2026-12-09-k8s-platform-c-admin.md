# K8s platform, plan C: `narsor-admin` and bootstrap enrollment — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Narsor administrator adds a user's instance with one command
that ends with a URL and a claim code, lists and removes instances, and
updates the whole fleet to a new release with one command. No `kubectl exec`
and no owner token are needed.

**Architecture:** The server gets a setting `server.bootstrap_enrollment`.
At start it registers a pre-shared one-time code for one named backend
through the same credential-store path the built-in `local` controller uses.
It ignores the code after that backend has a controller identity. A new
internal endpoint `GET /internal/v1/bootstrap-status` reports the claim code
and the controller state. A per-instance gateway secret protects it. A new
binary `narsor-admin` (crate `crates/narsor-admin`) shells out to `helm` and
`kubectl`. It reaches the internal endpoint through `kubectl port-forward`,
and it keeps the registry ConfigMap `narsor-instances`.

**Tech Stack:** Rust 2021 (clap, serde_yaml, serde_json, reqwest blocking +
rustls, axum on the server), Helm ≥ 3.8 CLI, kubectl CLI, kind for the smoke
test.

**Spec:** `docs/superpowers/specs/2026-12-08-k8s-multi-user-platform-design.md`
("Part 2 — `narsor-admin`", "Bootstrap enrollment", "Roles", "Cross-namespace
calls", "An unclaimed instance never sleeps"). This is plan C of six (A images
— done, B internal listener + charts, C this plan, D `auth login`, E image
build + harness profile, F gateway + sleep).

**Depends on plan A (done):** `images.json` schema 1
(`dist/images/images-json.sh`): `{"schema":1,"version":"<x.y.z>","images":{"server","controller","runtime","task-base"}}`,
every value `<lower-case name>@sha256:<64 hex>`.

**Depends on plan B:**
- the internal listener (`server.internal.bind`), `GET /internal/v1/ready`,
  and the Service `narsor-server` with port `internal` 8081;
- the chart `deploy/helm/narsor-instance/` with values `user`, `namespace`,
  `images.server|controller|runtime|taskBase`, `oidc.issuer`,
  `oidc.audience`, `seed`, `quota.enabled`, `limitRange.enabled`,
  `namespaceLabels`, `namespaceAnnotations`, `owner.kubeSubjects`,
  `bootstrapEnrollment.secretName` (default `narsor-bootstrap-enrollment`),
  `gateway.namespace`, `gateway.serviceAccount`, `networkPolicies.enabled`,
  `server.publicPort`, `server.internalPort`;
- three chart properties this plan relies on. Plan B must keep them; Task 6
  checks them:
  1. the chart renders the `Namespace` object from `.Values.namespace`, and
     every object sets `metadata.namespace` explicitly. Nothing uses
     `.Release.Namespace`, so the release can live in `narsor-system`;
  2. the Deployments `narsor-server` and `narsor-controller` render **no**
     `spec.replicas`. Then `helm upgrade` never wakes a sleeping instance
     (Helm 3's three-way merge would put a rendered `replicas: 1` back);
  3. the server Deployment has a readiness probe on `/internal/v1/ready`.

**Consumed by plan F:** the setting `server.gateway_secret_file`, the
`GatewaySecret` check (Task 3), the Secret `narsor-gateway-secret` (key
`secret`) that `narsor-admin` creates, the registry ConfigMap
`narsor-instances` (owned by `narsor-admin`; the gateway chart must **not**
render it, or a gateway upgrade would empty it), and the module
`narsor_protocol::internal` (F adds `SleepStatus` there). Plan F also adds
the gateway release to `narsor-admin upgrade --all`.

## Global Constraints

- Everything in English (AGENTS.md). Commit format
  `<gitmoji> [NARSOR] <type>(<scope>): <summary>`. Commit steps run only
  when Artur asked for commits in this execution. Otherwise, stage only.
- Run `cargo test --workspace` before you report a task as done.
- Tests: few, behaviour-level, table-driven. Fake only the external
  boundary (`helm`/`kubectl`/the cluster), through the `Cluster` trait of
  Task 5.
- Universal product: no default IdP, registry, distribution or ingress.
  Every such choice is an admin-config value. The one default that names a
  host is the release URL template (`github.com/glakartur/narsor`), which
  is a value.
- Anti-goals from the spec: `narsor-admin` needs no cluster-admin rights
  and runs no harness. Adding a user needs no cluster administrator.
- Bearer secrets never appear in logs, `Debug` output or command lines:
  bootstrap code, gateway secret, claim code. (`narsor-admin` prints the
  claim code to the admin on purpose. It passes secrets to `kubectl` on
  stdin, never in argv.)
- Spec values: enrollment codes are one-time and expire
  (`ProtocolConfig::max_enrollment_ttl` = 24 h,
  `crates/narsor-engine/src/controller_protocol/service.rs:162-164`).
  Upgrade order: control plane before controllers. A sleeping instance is
  upgraded without waking it. An unclaimed instance never sleeps.
- Names: namespace `narsor-u-<user>`, Helm release `narsor-u-<user>` in
  namespace `narsor-system`. `<user>` matches
  `^[a-z0-9]([a-z0-9-]*[a-z0-9])?$` and has at most 44 characters (a Helm
  release name has at most 53).

## Review Focus

1. The controller Pod is not up within the code's lifetime (slow image
   pull, broken backend config) and the server restarts. The same code must
   work again after the restart. Pinned by
   `a_restart_before_enrollment_rearms_the_same_code` (Task 1).
2. A user revokes a compromised controller while the bootstrap Secret is
   still mounted, and the server restarts. The old code must not enroll a
   new identity. Pinned by the `revoked` row of
   `bootstrap_is_ignored_once_the_backend_has_a_controller` (Task 1).
3. `instance add` fails halfway (Helm timeout, lost connection) and the
   admin runs it again. It must continue and keep the Secrets it already
   made. A new bootstrap code would no longer match the one the server
   registered. Pinned by `a_rerun_add_keeps_existing_secrets` (Task 7).
4. `upgrade --all` meets a sleeping instance. It must not wake it, and an
   awake instance gets its server before its controller. Pinned by
   `upgrade_steps` (Task 8) and the replica check in the kind smoke test
   (Task 10).
5. `--images v1.4.0` serves an `images.json` whose `version` is another
   version, or with a tag instead of a digest. `narsor-admin` must refuse
   it before it changes anything. Pinned by `image_sets_are_refused` (Task 6).

---

### Task 1: Bootstrap enrollment in the engine

**Files:**
- Modify: `crates/narsor-engine/src/controller_protocol/credentials.rs:428-455`
  (split `write_enrollment` so that it can store a given code), `:377`
  (add the new method next to `create_enrollment`)
- Modify: `crates/narsor-engine/src/controller_protocol/service/enrollment/codes.rs`
  (add `register_bootstrap_enrollment` next to
  `create_builtin_local_enrollment`, `:40-61`)
- Modify: `crates/narsor-engine/src/controller_protocol/mod.rs` (re-export
  `BootstrapOutcome` next to the other `pub use`s, `:101`; this is an
  engine type, not a wire type)
- Create: `tests/integration/bootstrap_enrollment.rs`; declare it in
  `tests/integration/main.rs`

**Interfaces:**
- Produces:
  - `CredentialStore::register_enrollment_code(&self, backend_id: &BackendId, name: Option<String>, code: &str, ttl: chrono::Duration) -> Result<RegisteredCode>`
    with `pub enum RegisteredCode { Registered(EnrollmentRecord), AlreadyRedeemed, Malformed }`.
    The enrollment id is the token id of `code` (`token_id(ENROLLMENT_PREFIX, …)`,
    `credentials.rs:136`). The method accepts only
    `is_plain_id(id)` (`:865`) and a secret of ≥ 32 ASCII alphanumerics.
    It runs under `lock_enrollments`. A record with that id that is already
    redeemed gives `AlreadyRedeemed`. An unredeemed one is overwritten with
    a fresh `expires_at`. `create_enrollment` and
    `create_enrollment_replacing_expired` keep their behaviour and share
    the record writer.
  - `ProtocolService::register_bootstrap_enrollment(&self, backend_id: &str, name: Option<String>, code: &str) -> ProtocolResult<BootstrapOutcome>`
    with
    `pub enum BootstrapOutcome { Registered { expires_at: DateTime<Utc> }, ControllerExists, AlreadyRedeemed, BackendMissing }`.
    The checks run in this order:
    1. id `local` or unparsable: `ProtocolError::bad_request("invalid_bootstrap_backend", …)`;
    2. the backend has any controller record, revoked or not
       (`self.credentials.controllers()`): `ControllerExists`;
    3. no backend record (`self.launch.backend_record`, as in
       `create_enrollment`, `codes.rs:18-22`): `BackendMissing`;
    4. otherwise register with
       `ttl = self.config.max_enrollment_ttl`. `Malformed` becomes
       `bad_request("invalid_bootstrap_code", …)`.
  - The rationale for the TTL in a doc comment: the code is pre-shared
    through a Secret, not shown to a person, so the longest allowed lifetime
    applies.

- [ ] **Step 1: Write the failing tests** in
  `tests/integration/bootstrap_enrollment.rs`. Build the service like
  `tests/integration/backend_contract_support/mod.rs:225-245`
  (`seeded_resolver`, `EnvironmentCatalog::save_backend(backend("k8s"))`,
  `ControlPlane::with_clock` with a `ShiftedClock`). Enroll with
  `narsor_engine::auth::pop::signed_enrollment_request(code, &ControllerKey::generate())`.
  Use `const CODE: &str = "nse.enr-0123456789abcdef0123456789abcdef.<64 hex>"`.
  - `a_bootstrap_code_enrolls_one_controller_of_its_backend`: the outcome
    is `Registered`. `service.enroll(..)` succeeds. The record's
    `backend_id == "k8s"` and `name == Some("narsor-controller")`. A second
    `enroll` with the same code and a new key is `Unauthorized`.
  - `bootstrap_is_ignored_once_the_backend_has_a_controller`: a table of
    rows `bootstrap-redeemed`, `owner-enrolled` (a controller from
    `create_enrollment`), `revoked` (that controller revoked). Each row
    calls register again: the outcome is `ControllerExists`, and an enroll
    with `CODE` and a new key fails.
  - `a_restart_before_enrollment_rearms_the_same_code`: register, then
    `clock.advance(25h)`, check that enroll fails, then register again
    (`Registered`), and then enroll succeeds.
  - `bootstrap_inputs_are_refused`: a table:
    - backend `local`: `invalid_bootstrap_backend`;
    - backend `missing`: `BackendMissing`;
    - codes `""`, `"abc"`, `"nse.enr-x.short"`, `"nsr.enr-x.<64 hex>"`,
      `"nse.enr/x.<64 hex>"`: `invalid_bootstrap_code`.
- [ ] **Step 2: Run** `cargo test --test integration bootstrap_enrollment`.
  Expected: FAIL to compile (`register_bootstrap_enrollment` missing).
- [ ] **Step 3: Implement** the two methods as specified above.
- [ ] **Step 4: Run** the same command and the existing
  `a_new_builtin_code_deletes_the_expired_unused_ones`
  (`credentials.rs:891`). Expected: PASS.
- [ ] **Step 5: Commit** — `✨ [NARSOR] feat(engine): bootstrap enrollment with a pre-shared code`.

### Task 2: Server settings and the start-up registration

**Files:**
- Modify: `crates/narsor-shared/src/config/settings.rs`: enum (`:249`),
  `ALL` (`:345`, length 36 → 40), `key`, `former_key` (`None`),
  `is_sensitive` (false: these are paths and names, not secrets),
  `built_in` (empty text)
- Modify: `crates/narsor-server/src/settings.rs:19-83` (new fields and
  checks)
- Create: `crates/narsor-server/src/bootstrap.rs` (declare it in
  `crates/narsor-server/src/lib.rs`)
- Modify: `crates/narsor-server/src/runtime.rs:109-180` (call it after
  `let control = Arc::new(service);`)
- Modify: `tests/integration/server_config.rs` (table test)
- Modify: `docs/user/configuration.md` (the settings table `:150-175`; the
  former-key table `:300-335` with "(new)")

**Interfaces:**
- Produces settings: `SettingKey::BootstrapEnrollmentBackend`
  (`server.bootstrap_enrollment.backend`), `BootstrapEnrollmentName`
  (`server.bootstrap_enrollment.name`), `BootstrapEnrollmentCodeFile`
  (`server.bootstrap_enrollment.code_file`), `GatewaySecretFile`
  (`server.gateway_secret_file`). These are the contract's
  `server.bootstrap_enrollment = {backend, name, code_file}` as a group of
  three leaves, which `SettingKey::is_group` already supports. The
  environment variables are derived (`NARSOR_SERVER__BOOTSTRAP_ENROLLMENT__CODE_FILE`).
  Plans B and F add keys to the same enum. Whoever merges later updates
  `ALL`'s length.
- Produces `pub struct BootstrapPlan { pub backend: String, pub name: Option<String>, pub code_file: PathBuf }`
  and `pub fn bootstrap_plan(config: &Resolved, network: bool) -> Result<Option<BootstrapPlan>, Vec<Problem>>`
  in `bootstrap.rs`. The rules (each one gives a `Problem::at`):
  - no key set: `Ok(None)`;
  - any key set in trusted mode: a problem at `…backend` ("only in network
    mode; a trusted server enrolls its own local controller");
  - `backend` without `code_file`, or `code_file`/`name` without
    `backend`: a problem at the missing key;
  - `backend` = `local`: a problem.
- `ServerSettings` (`settings.rs:20`) gains `pub bootstrap: Option<BootstrapPlan>`
  and `pub gateway_secret_file: Option<PathBuf>`.
- Produces `pub fn register(control: &ProtocolService, plan: &BootstrapPlan) -> BootstrapReport`
  and `#[derive(Clone)] pub struct BootstrapReport { pub backend: String, pub registered: Option<BootstrapOutcome>, pub problem: Option<String> }`.
  `register` asks the service first. With `ControllerExists`, it does
  **not** read the file. It reads the file only when registration is
  needed: use `register_bootstrap_enrollment`'s order, so add the
  read-only check `ProtocolService::backend_has_controller(&self, backend: &BackendId) -> ProtocolResult<bool>`
  in `codes.rs`, which `register_bootstrap_enrollment` also uses. If the
  file is unreadable or empty, `problem = Some(…)`, it logs a warning, and
  the server still starts. The user may have deleted the Secret after
  enrollment. Every outcome is logged at `info`. The code is never logged.

- [ ] **Step 1: Write the failing test**
  `bootstrap_settings_are_checked_together` in
  `tests/integration/server_config.rs`. Use the `server_problems` helper
  (`:42`) with a network-mode base file. A table of
  (settings → problem paths):
  - `{backend: k8s, code_file: /x}` → none;
  - `{backend: k8s}` → `[server.bootstrap_enrollment.code_file]`;
  - `{code_file: /x}` → `[server.bootstrap_enrollment.backend]`;
  - `{name: n}` → `[server.bootstrap_enrollment.backend]`;
  - `{backend: local, code_file: /x}` → `[server.bootstrap_enrollment.backend]`;
  - the trusted-mode file with `{backend: k8s, code_file: /x}` →
    `[server.bootstrap_enrollment.backend]`.
- [ ] **Step 2: Run** `cargo test --test integration server_config`.
  Expected: FAIL.
- [ ] **Step 3: Add the settings and `bootstrap_plan`**, and wire them into
  `configure`.
- [ ] **Step 4: Call `register`** in `run_daemon` before
  `crate::api::serve`, only when `settings.bootstrap` is `Some`. Keep the
  `BootstrapReport` for Task 3.
- [ ] **Step 5: Run** `cargo test --test integration server_config config_resolve config_show`
  and `cargo test -p narsor-shared`. Expected: PASS. The `SettingKey::ALL`
  sweeps (`tests/integration/config_resolve.rs:265`, `src/cli/init.rs:882`)
  cover the new keys.
- [ ] **Step 6: Update `docs/user/configuration.md`**: four rows, each with
  one line on what it does.
- [ ] **Step 7: Commit** — `✨ [NARSOR] feat(server): server.bootstrap_enrollment and server.gateway_secret_file`.

### Task 3: Gateway-secret check and `GET /internal/v1/bootstrap-status`

**Files:**
- Create: `crates/narsor-protocol/src/internal.rs` (declare `pub mod internal;`
  in `crates/narsor-protocol/src/lib.rs`)
- Create: `crates/narsor-server/src/gateway_secret.rs`
- Create: `crates/narsor-server/src/internal_status.rs`
- Modify: `crates/narsor-engine/src/auth/owner.rs:159-162, 260-290, 343-358`
  (keep the pending code in memory)
- Modify: `crates/narsor-server/src/runtime.rs` (build the state, then
  merge the routes into plan B's internal router)
- Create: `tests/integration/internal_status.rs` (declare it in `main.rs`)

**Interfaces:**
- Produces in `narsor_protocol::internal`:
  ```rust
  pub struct BootstrapStatus { pub claimed: bool, pub claim_code: Option<String>, pub controller: Option<BootstrapControllerStatus> }
  pub struct BootstrapControllerStatus { pub backend: String, pub state: BootstrapState, pub detail: Option<String> }
  #[serde(rename_all = "snake_case")]
  pub enum BootstrapState { Ready, Enrolled, Waiting, NotRegistered }
  ```
  The states mean:
  - `Ready`: an unrevoked identity of the backend holds the lease
    (`ControllerView::holds_lease`,
    `crates/narsor-engine/src/controller_protocol/service/enrollment/controllers.rs:102-120`);
  - `Enrolled`: an identity exists, but no lease;
  - `Waiting`: the code is registered and not redeemed;
  - `NotRegistered`: the outcome was `BackendMissing` or the file was
    unreadable. `detail` says which.
  `controller` is `None` without `server.bootstrap_enrollment`.
- Produces `OwnerStore::pending_claim_code(&self) -> Option<ClaimCode>`:
  `Some` only while unclaimed. `issue_claim` keeps the code in
  `OwnerState`, and `claim`/`rebind` clear it.
- Produces in `gateway_secret.rs`:
  `#[derive(Clone)] pub struct GatewaySecret { file: Option<PathBuf> }`,
  `GatewaySecret::new(file: Option<PathBuf>)`, and the middleware
  `pub async fn require_gateway_secret(State(secret): State<Arc<GatewaySecret>>, request: Request, next: Next) -> Response`.
  The responses are:
  - no file configured: `404` (the route does not exist for anyone);
  - file unreadable or empty: `503`;
  - `Authorization: Bearer <s>` missing or different: `401`
    (`narsor_engine::controller_protocol::credentials::constant_time_eq`);
  - otherwise: `next`.
  The file is read **on every request**, so a rotated Secret takes effect
  without a restart. This is the same rule as the controller's token file,
  `crates/narsor-controller/src/kubernetes/client.rs:16-19`. `Debug`
  shows only the path. Plan F puts `/internal/v1/sleep-status` behind the
  same layer.
- Produces in `internal_status.rs`:
  `pub struct InternalStatusState { pub control: Arc<ProtocolService>, pub auth: Arc<NetworkAuth>, pub bootstrap: Option<BootstrapReport> }`
  and `pub fn routes(state: InternalStatusState, secret: Arc<GatewaySecret>) -> axum::Router`,
  which serves `GET /internal/v1/bootstrap-status` → `Json<BootstrapStatus>`.
  `runtime.rs` merges this router into the internal listener's router that
  plan B creates. This endpoint is never on the public listener.

- [ ] **Step 1: Write the failing tests** in
  `tests/integration/internal_status.rs`. Serve `routes(..)` on an
  ephemeral port, as `gate_support` serves its routers. The owner store
  is opened unclaimed in a temp state dir (`OwnerStore::open(paths, issuer, None)`).
  The backend `k8s` is registered as in Task 1.
  - `the_bootstrap_status_needs_the_gateway_secret`: a table of
    (secret file, header) → status:
    - (none, any) → 404;
    - (file "s3cret", none) → 401;
    - (file, "Bearer wrong") → 401;
    - (file, "Bearer s3cret") → 200;
    - (an empty file, "Bearer ") → 503.
  - `the_bootstrap_status_follows_claim_and_enrollment`: before
    anything, the status is `claimed=false`, `claim_code` equals the code
    `OwnerStore::open` returned, and `controller.state = waiting`. After
    the controller enrolls and takes the lease (`ProtocolService::acquire_lease`
    as the contract harness does), the state is `ready`. After
    `owners().claim(identity, code)`, the status is `claimed=true` and
    `claim_code=None`.
- [ ] **Step 2: Run** `cargo test --test integration internal_status`.
  Expected: FAIL to compile.
- [ ] **Step 3: Implement** the protocol types, `pending_claim_code`,
  `GatewaySecret` and `routes`. Wire them in `runtime.rs` (network mode
  only).
- [ ] **Step 4: Run** the new tests and `cargo test -p narsor-engine auth`.
  Expected: PASS.
- [ ] **Step 5: Commit** — `✨ [NARSOR] feat(server): internal bootstrap status behind the gateway secret`.

### Task 4: The instance chart uses the bootstrap and gateway Secrets

Plan B owns the chart. This task adds only the mounts and environment for
the two Secrets.

**Files:**
- Modify: `deploy/helm/narsor-instance/values.yaml` (under
  `bootstrapEnrollment`: add `backend`, which defaults to the backend id
  that plan B's seeded catalogue declares, and `name`, default
  `narsor-controller`)
- Modify: `deploy/helm/narsor-instance/templates/` server and controller
  Deployment templates (plan B's file names)
- Modify: `tests/integration/deploy_manifests.rs` (or plan B's chart render
  test, whichever renders the chart)

**Interfaces:**
- Consumes: Task 2's environment variables. The Secrets are created by
  Task 7, outside the chart: `<bootstrapEnrollment.secretName>` with key
  `code`, and `narsor-gateway-secret` with key `secret`.
- Produces in the server container:
  - volume `bootstrap-enrollment` (Secret `bootstrapEnrollment.secretName`,
    `optional: true`, `items: [{key: code, path: code}]`) mounted read-only
    at `/var/run/narsor/bootstrap`;
  - volume `gateway-secret` (Secret `narsor-gateway-secret`,
    `optional: true`) at `/var/run/narsor/gateway`;
  - env `NARSOR_SERVER__BOOTSTRAP_ENROLLMENT__BACKEND`, `…__NAME`,
    `…__CODE_FILE=/var/run/narsor/bootstrap/code`, and
    `NARSOR_SERVER__GATEWAY_SECRET_FILE=/var/run/narsor/gateway/secret`.
- Produces in the controller container: env `NARSOR_ENROLLMENT_CODE` from
  `secretKeyRef {name: <secretName>, key: code, optional: true}`. This is
  the pattern of `deploy/kubernetes/controller.yaml:114-119`. It is not
  `--enrollment-code-file`, which fails at start when the file is missing
  (`crates/narsor-controller/src/controller.rs:171-173, 204-215`), and the
  user may delete the Secret after enrollment.

- [ ] **Step 1: Write the failing test**
  `the_instance_chart_hands_the_bootstrap_code_to_server_and_controller`.
  Run `helm template` with `bootstrapEnrollment.secretName=boot` and check:
  - the server has the four env variables and both volumes, `optional: true`;
  - the controller's `NARSOR_ENROLLMENT_CODE` refers to `boot`/`code`;
  - neither Deployment renders `spec.replicas` (plan B's property 2,
    pinned here because Task 8 relies on it);
  - every rendered object has `metadata.namespace` = the `namespace` value
    (property 1).
  If `helm` is not on `PATH`, the test is skipped with a message, as the
  existing optional-tool tests are.
- [ ] **Step 2: Run it.** Expected: FAIL.
- [ ] **Step 3: Edit the templates and values.**
- [ ] **Step 4: Run it.** Expected: PASS.
- [ ] **Step 5: Commit** — `🔧 [NARSOR] feat(chart): bootstrap enrollment and gateway secret in the instance chart`.

### Task 5: `narsor-admin` crate skeleton, config, names and images

Ruling: a separate binary, not a `narsor-cli admin` group. It has another
audience (the platform admin, not the instance owner), other external tools
(`helm`, `kubectl`) and other credentials (kube rights over many
namespaces). Developers' installs do not need it.

Ruling: Helm and kube access go through the **`helm` and `kubectl` CLIs**.
They are not the Helm SDK (there is none in Rust), and they are not `kube`
+ `k8s-openapi`. With the CLIs, `narsor-admin` reads the admin's kubeconfig
with every auth plugin (exec, OIDC, Rancher tokens) exactly as `helm`
does. It needs no generated API surface; the controller also avoids that
for compile time (`crates/narsor-controller/src/kubernetes/client.rs:3-14`).
`kubectl port-forward` reaches the internal port without `exec` and without
a NetworkPolicy exception: the kubelet connects inside the Pod's network
namespace. Cost: two documented external tools. The output parsing is
limited to `-o json` and one `port-forward` line.

**Files:**
- Create: `crates/narsor-admin/Cargo.toml` (deps: `narsor-protocol`,
  `narsor-shared`, `clap` derive+env, `serde`, `serde_json`,
  `serde_yaml`, `thiserror`, `uuid` v4, `reqwest` 0.13 with
  `default-features = false, features = ["json", "blocking", "rustls"]`)
- Create: `crates/narsor-admin/src/main.rs`, `lib.rs`, `config.rs`,
  `names.rs`, `images.rs`, `secrets.rs`, `values.rs`
- Modify: `Cargo.toml:21-37` (workspace member), `Cargo.lock`
- Modify: `crates/narsor-shared/src/config/cascade.rs:268` (make
  `user_config_dir` `pub` and re-export it from `config::mod`)

**Interfaces:**
- `config.rs`: `AdminConfig::load(path: Option<&Path>) -> Result<AdminConfig, AdminError>`.
  It reads `--config`, then `NARSOR_ADMIN_CONFIG`, then
  `user_config_dir()/admin.yaml`. Unknown keys are refused
  (`deny_unknown_fields`). The fields are:
  ```yaml
  kube_context: prod            # optional; default: kubeconfig's current context
  system_namespace: narsor-system
  chart: oci://registry.example.com/charts/narsor-instance   # or a local path; required
  chart_version: 1.4.0          # optional; passed as --version
  instance_url: https://narsor.example.com/u/{user}           # required; {user} required
  oidc: { issuer: …, audience: … }                            # required
  # plan D: client values published by /auth/v1/client-config; passed to the
  # chart as oidc.clientId, oidc.clientScopes, oidc.clientExtraParams,
  # oidc.clientRedirectUri (all optional until plan D lands)
  #   client_id: …, client_scopes: [openid, offline_access],
  #   client_extra_params: ["audience=…"], client_redirect_uri: …
  images: v1.4.0                # optional default for `instance add --images`
  release_images_url: https://github.com/glakartur/narsor/releases/download/{tag}/images.json
  network_policies_enforced: false   # the admin confirms the CNI enforces them
  ready_timeout_secs: 300
  values: {}                    # extra chart values for every instance (quota, labels, …)
  ```
- `names.rs`: `pub struct InstanceName { user, namespace, release }` and
  `InstanceName::new(user: &str) -> Result<Self, AdminError>` (the rule in
  Global Constraints).
- `images.rs`:
  - `pub enum ImagesSource { File(PathBuf), Tag(String) }` with
    `ImagesSource::parse(arg: &str) -> Result<Self, AdminError>`: an
    existing file wins; otherwise the argument must match
    `^v\d+\.\d+\.\d+([-+][0-9A-Za-z.-]+)?$`;
  - `pub struct ImageSet { pub version: String, pub server, controller, runtime, task_base: String, pub extra: BTreeMap<String, String> }`;
  - `ImageSet::parse(json: &str, expected_tag: Option<&str>) -> Result<Self, AdminError>`;
  - `ImageSet::load(source: &ImagesSource, url_template: &str) -> Result<Self, AdminError>`
    (a blocking GET for a tag; `{tag}` is replaced).
- `secrets.rs`: `bootstrap_code() -> String`
  (`nse.enr-<32 hex>.<64 hex>`, from three `Uuid::new_v4().simple()`) and
  `gateway_secret() -> String` (64 hex).
- `values.rs`:
  `instance_values(config: &AdminConfig, name: &InstanceName, subjects: &[Subject], images: &ImageSet, seed: bool) -> serde_json::Value`.
  It deep-merges `config.values` first. Then the keys `narsor-admin` owns
  win: `user`, `namespace`, `images.*` (`task-base` → `taskBase`),
  `oidc.*`, `seed`, `owner.kubeSubjects`,
  `bootstrapEnrollment.secretName = "narsor-bootstrap-enrollment"`, and
  `gateway.namespace = system_namespace`.
  `Subject::parse("User:alice" | "Group:devs" | "ServiceAccount:ns/name")`
  produces an RBAC subject object (kind matched case-insensitively).

- [ ] **Step 1: Write the failing unit tests** (in each module's
  `#[cfg(test)]`):
  - `instance_names` (table):
    - `alice` → `narsor-u-alice` / `narsor-u-alice`;
    - refused: `Alice`, `-a`, `a-`, `a_b`, `""`, and a 45-character name.
  - `image_sets_are_refused` (table, each with the problem named):
    - schema 2;
    - a missing `controller`;
    - `ghcr.io/x/narsor-server:1.4.0` (a tag, no digest);
    - an upper-case name;
    - `version` 1.3.0 with expected tag `v1.4.0`.
    A valid set with an extra `gateway` is accepted and kept in `extra`.
  - `images_source_parse`: an existing temp file → `File`; `v1.4.0` →
    `Tag`; `1.4.0` (not a file) → error.
  - `bootstrap_code_has_the_enrollment_format`: matches
    `^nse\.enr-[0-9a-f]{32}\.[0-9a-f]{64}$`; two calls differ.
  - `admin_values_cannot_override_owned_keys`: `config.values` sets
    `quota.enabled: true`, `user: mallory` and `seed: false`. The result
    keeps `quota.enabled: true`, `user: alice` and `seed: true`. It has
    `images.taskBase` and `owner.kubeSubjects[0] == {kind: Group, name: devs, apiGroup: rbac.authorization.k8s.io}`.
  - `admin_config_requires_the_user_placeholder`: an `instance_url`
    without `{user}` is refused, and so is an unknown key.
- [ ] **Step 2: Run** `cargo test -p narsor-admin`. Expected: FAIL.
- [ ] **Step 3: Implement.** `main.rs` has only `--version` and the clap
  tree with empty command bodies (`instance add|list|remove|claim-code`,
  `upgrade`). Errors go to stderr and give exit code 1.
- [ ] **Step 4: Run** `cargo test -p narsor-admin`. Expected: PASS.
- [ ] **Step 5: Commit** — `✨ [NARSOR] feat(admin): narsor-admin crate, admin config and images.json`.

### Task 6: The `Cluster` boundary (`helm` + `kubectl`)

**Files:**
- Create: `crates/narsor-admin/src/cluster.rs` (trait + types),
  `crates/narsor-admin/src/cluster/cli.rs` (the CLI implementation),
  `crates/narsor-admin/src/cluster/fake.rs` (`#[cfg(test)]` in-memory fake)

**Interfaces:**
- Produces the trait. All methods are synchronous and return
  `Result<_, AdminError>`:
  ```rust
  pub trait Cluster {
      fn release(&self, release: &str) -> Result<Option<Release>>;            // helm status -o json
      fn release_values(&self, release: &str) -> Result<serde_json::Value>;   // helm get values -o json
      fn helm_upgrade(&self, release: &str, values: &serde_json::Value, description: &str, install: bool) -> Result<()>;
      fn helm_uninstall(&self, release: &str) -> Result<()>;
      fn ensure_namespace(&self, name: &InstanceName, labels: &BTreeMap<String,String>, annotations: &BTreeMap<String,String>) -> Result<()>;
      fn create_secret_if_absent(&self, namespace: &str, secret: &str, key: &str, value: &str) -> Result<bool>;
      fn read_secret(&self, namespace: &str, secret: &str, key: &str) -> Result<Option<String>>;
      fn deployment(&self, namespace: &str, name: &str) -> Result<Option<Deployment>>;
      fn rollout_status(&self, namespace: &str, name: &str, timeout: Duration) -> Result<()>;
      fn data_summary(&self, namespace: &str) -> Result<Vec<String>>;         // "PVC x (10Gi)", "Secret y"
      fn delete_namespace(&self, namespace: &str) -> Result<()>;
      fn registry(&self) -> Result<BTreeMap<String, String>>;
      fn registry_set(&self, user: &str, namespace: &str) -> Result<()>;
      fn registry_remove(&self, user: &str) -> Result<()>;
      fn internal_get(&self, namespace: &str, path: &str, bearer: &str) -> Result<Option<(u16, String)>>;
      /// The `data` of ConfigMap `narsor-gateway-state` (empty when missing).
      fn gateway_state(&self, namespace: &str) -> Result<BTreeMap<String, String>>;
  }
  pub struct Release { pub status: String, pub description: String }
  pub struct Deployment { pub replicas: i32, pub annotations: BTreeMap<String, String>, pub images: Vec<String> }
  ```
- `CliCluster::new(config: &AdminConfig) -> Result<Self, AdminError>`
  checks that `helm version --template '{{.Version}}'` is ≥ 3.8 and that
  `kubectl version --client -o json` runs. A missing tool is named with an
  install hint. The rules of the implementation are:
  - Helm releases live in `system_namespace`;
  - `--kube-context`/`--context` are added when `kube_context` is set;
  - values go through a `0600` temp file (`-f`), because they contain no
    secrets but can be large;
  - secrets go to `kubectl apply -f -` on stdin;
  - `read_secret` uses `-o go-template='{{index .data "<key>" | base64decode}}'`;
  - `ensure_namespace` runs `kubectl apply` on a Namespace with the
    configured labels and annotations plus the Helm adoption metadata
    (`app.kubernetes.io/managed-by: Helm`, `meta.helm.sh/release-name`,
    `meta.helm.sh/release-namespace`). The chart then adopts it, and the
    Secrets can exist before any Pod starts (Rancher also needs the project
    annotation at creation);
  - together with the Namespace and the Secrets, before `helm install`,
    `narsor-admin` creates the ConfigMap `narsor-admission` (the same data
    the chart would seed, with the chart's keep annotation and the Helm
    adoption metadata) when it does not exist yet. Reason (plan B final
    review): the shared admission bindings deny every Pod and PVC in a
    labelled namespace whose `narsor-admission` the API server's parameter
    cache has not seen yet, so a ConfigMap created by the same
    `helm install` as the PVCs can make the install fail. The chart skips
    rendering it when it exists (its `lookup` guard);
  - the registry is `kubectl patch configmap narsor-instances --type merge`
    (`null` deletes a key). It is created first when it is missing;
  - `internal_get` starts `kubectl port-forward -n <ns> service/narsor-server :<internalPort> --address 127.0.0.1`,
    reads the local port from the first stdout line, makes one blocking
    GET with a 10 s timeout, and kills the child. `None` means the Service
    has no ready endpoint.
- Produces the pure helpers `helm_upgrade_args(release, chart, version: Option<&str>, values_file, description, install, ns, context) -> Vec<String>`
  and `parse_forward_port(line: &str) -> Option<u16>`.

- [ ] **Step 1: Write the failing tests**:
  - `helm_upgrade_args` (table):
    - add: contains `upgrade --install`, `--namespace narsor-system`,
      `-f <file>`, `--description narsor 1.4.0`;
    - upgrade: no `--install`;
    - `chart_version` set → `--version 1.4.0`;
    - context set → `--kube-context prod`;
    - never `--reuse-values`. The admin config is the source of truth;
      only `user`, `namespace` and `owner` are taken back from the release.
  - `parse_forward_port`: `"Forwarding from 127.0.0.1:41234 -> 8081"` →
    41234; `"Forwarding from [::1]:41234 -> 8081"` → 41234; `"error"` →
    None.
- [ ] **Step 2: Run** `cargo test -p narsor-admin cluster`. Expected: FAIL.
- [ ] **Step 3: Implement** `CliCluster` and `FakeCluster`. The fake keeps
  releases, namespaces, secrets, deployments (replicas, images) and the
  registry in `RefCell` maps. It records an ordered `Vec<Op>` log
  (`Namespace`, `Secret`, `Helm{install, images}`, `Rollout(name)`,
  `Registry…`, `Uninstall`, `DeleteNamespace`). It can fail the n-th Helm
  call. It answers `internal_get` from a settable `BootstrapStatus`.
- [ ] **Step 4: Run.** Expected: PASS.
- [ ] **Step 5: Commit** — `✨ [NARSOR] feat(admin): helm and kubectl boundary`.

### Task 7: `instance add`, `instance claim-code`, `instance list`, `instance remove`

**Files:**
- Create: `crates/narsor-admin/src/commands/mod.rs`, `add.rs`,
  `claim_code.rs`, `list.rs`, `remove.rs`, `status.rs`
- Modify: `crates/narsor-admin/src/main.rs` (wire the commands)

**Interfaces:**
- `status.rs`: `fetch_bootstrap_status(cluster: &dyn Cluster, name: &InstanceName) -> Result<Option<BootstrapStatus>>`.
  It reads the bearer from Secret `narsor-gateway-secret`/`secret` and
  calls `internal_get(ns, "/internal/v1/bootstrap-status", …)`. It also
  has `fetch_sleep_status(..) -> Result<Option<serde_json::Value>>`, which
  gives `None` on 404 until plan F exists.
- `add::run(cluster: &dyn Cluster, config: &AdminConfig, user: &str, subjects: &[Subject], images: &ImageSet, out: &mut dyn Write) -> Result<()>`.
  It runs in this order:
  1. Refuse when `release()` has status `deployed`, or when the registry
     maps the user to another namespace.
  2. `ensure_namespace`.
  3. `create_secret_if_absent` for the bootstrap code and the gateway
     secret. Existing ones are kept, so a rerun stays consistent.
  4. `helm_upgrade(install=true, seed=true, description="narsor <version>")`.
  5. `registry_set`.
  6. `rollout_status(narsor-server)`.
  7. Poll `fetch_bootstrap_status` every 2 s until `controller.state == ready`
     or until `ready_timeout_secs`. A timeout names the last state and
     `detail` and shows
     `kubectl logs -n <ns> deploy/narsor-controller`.
  8. Print the result:
     ```text
     Instance narsor-u-alice is ready.
     URL:        https://narsor.example.com/u/alice
     Claim code: <code>
     Send the user these commands:
       export NARSOR_SERVER=https://narsor.example.com/u/alice
       narsor-cli auth login
       narsor-cli auth claim <code>
     ```
     When `network_policies_enforced` is false, it adds one warning line:
     "NetworkPolicies are only a default: confirm that the cluster's
     network plugin enforces them (set network_policies_enforced: true)".
- `claim_code::run(..)`: prints the code. With `claimed=true`, it prints
  `alice has claimed the instance; no claim code is left`. When the server
  is asleep, it prints the same text (an unclaimed instance never sleeps).
- `list::run(..)`: one row per registry entry, sorted:
  `USER NAMESPACE VERSION STATE CLAIMED NEXT-WAKE`.
  - VERSION is the Helm release `description` without `narsor `.
  - STATE is `asleep` when `narsor-server` replicas are 0. Otherwise it is
    the sleep-status `state` (`busy`/`idle`), or `awake` before plan F, or
    `unknown` when the call fails.
  - CLAIMED is `yes`/`no`/`?`.
  - NEXT-WAKE is the `wake-at` key of the ConfigMap `narsor-gateway-state`
    (plan B creates it, plan F's gateway writes it) when asleep, the
    sleep-status `until` when idle, or `-`.
  The spec asks for "slots held". The contract's sleep-status has no slot
  count, so STATE shows `busy`. Ruling, see the report.
- `remove::run(.., yes: bool, confirm: &mut dyn BufRead)`:
  1. Print `data_summary` and "Type the user name to confirm".
  2. Abort without changes on a mismatch, or when stdin is not a TTY and
     `--yes` is missing.
  3. Then: `registry_remove` (first, so the gateway stops routing),
     `helm_uninstall`, `delete_namespace` (waits). Each step is skipped
     when its object is already gone, so a rerun finishes a half removal.

- [ ] **Step 1: Write the failing tests** with `FakeCluster`:
  - `add_prepares_secrets_before_the_chart_and_registers_after_it`: the op
    log starts `Namespace, Secret(bootstrap), Secret(gateway), AdmissionParams, Helm{install:true}, Registry(set), Rollout(narsor-server)`.
    The output contains the URL and the fake's claim code.
  - `a_rerun_add_keeps_existing_secrets`: the first Helm call fails, so
    the result is an error and the registry has no entry. A second `add`
    succeeds, and the bootstrap Secret value is the same as after the
    first run.
  - `add_refuses_an_installed_instance`: the release is `deployed`. The
    result is an error that names `upgrade`, and there are no ops.
  - `add_reports_the_last_state_when_the_controller_never_takes_the_lease`:
    the status stays `waiting`, `ready_timeout_secs: 0`. The error contains
    `waiting` and `deploy/narsor-controller`.
  - `remove_needs_the_user_name`: a table:
    - input `bob` → no ops;
    - input `alice` → `Registry(remove), Uninstall, DeleteNamespace` in
      that order;
    - `--yes` → the same ops.
  - `list_shows_sleep_and_claim`: two instances, one with replicas 0 and
    a `wake-at` key in `narsor-gateway-state`, one awake and unclaimed. Their rows are
    `asleep … yes <time>` and `awake … no -`.
- [ ] **Step 2: Run** `cargo test -p narsor-admin commands`. Expected: FAIL.
- [ ] **Step 3: Implement** the four commands and the clap wiring:
  `instance add <user> --subject <kind:name>... [--images <path|tag>]`
  (defaults to `config.images`; an error when neither is set),
  `instance list`, `instance remove <user> [--yes]`,
  `instance claim-code <user>`.
- [ ] **Step 4: Run.** Expected: PASS.
- [ ] **Step 5: Commit** — `✨ [NARSOR] feat(admin): add, list, claim-code and remove instances`.

### Task 8: `upgrade`

**Files:**
- Create: `crates/narsor-admin/src/commands/upgrade.rs`

**Interfaces:**
- `pub enum UpgradeStep { Helm { controller_image: String }, Rollout(&'static str) }`.
- `pub fn upgrade_steps(asleep: bool, current: &Deployment /* narsor-server */, current_controller_image: &str, target: &ImageSet) -> Vec<UpgradeStep>`:
  - asleep → `[Helm{controller: target}]`, and no rollout waits;
  - awake → `[Helm{controller: current_controller_image}, Rollout("narsor-server"), Helm{controller: target}, Rollout("narsor-controller")]`;
  - awake, with the server already on `target.server` (a rerun after a
    failed controller step) → `[Helm{controller: target}, Rollout("narsor-controller")]`.
  Every Helm step sets all the other images to `target` and `seed: false`.
  It takes `user`, `namespace` and `owner` from `release_values`.
- `upgrade::run(cluster, config, selection: Selection, images: &ImageSet, out) -> Result<UpgradeSummary>`,
  where `Selection::All` comes from the registry and `Selection::Users(Vec<String>)`
  must name registry entries. Instances run one after another. A failure
  is reported, and the next instance continues. The command exits with 1
  when any instance failed. The summary lists `upgraded`, `asleep (applied at next wake)`
  and `failed: <reason>`.

- [ ] **Step 1: Write the failing tests**:
  - `upgrade_steps` (table with the three rows above).
  - `upgrade_never_wakes_a_sleeping_instance`: in `FakeCluster`, the
    replicas are 0. The op log has one `Helm{install:false}`, no `Rollout`,
    and replicas are still 0.
  - `upgrade_continues_after_a_failed_instance`: three instances, and the
    2nd Helm call fails. Instances 1 and 3 are upgraded, the summary marks
    instance 2 failed, and the result is an error exit.
  - `upgrade_refuses_unknown_users`: `Users(["nobody"])` gives an error
    before any op.
- [ ] **Step 2: Run** `cargo test -p narsor-admin upgrade`. Expected: FAIL.
- [ ] **Step 3: Implement** it, and wire
  `upgrade (--all | <user>...) --images <path|tag>` (clap: `--all`
  conflicts with users, and one of them is required).
- [ ] **Step 4: Run** `cargo test -p narsor-admin`. Expected: PASS.
- [ ] **Step 5: Commit** — `✨ [NARSOR] feat(admin): fleet upgrade, server before controller, sleeping instances untouched`.

### Task 9: Ship `narsor-admin` in the release

**Files:**
- Modify: `dist/package-linux.sh:9` (`binaries` += `narsor-admin`)
- Modify: `dist/install.sh:33` (`all_binaries`), `:100` (role `admin` in
  `keys`), `:145-157` (`admin) printf '%s\n' narsor-admin ;;`), `:355`
  (accepted archive member)
- Modify: `.github/workflows/ci.yml:47`, `.github/workflows/release.yml:55,62`
  (binary lists)

- [ ] **Step 1: Run** `bash dist/package-linux.sh` and check that the
  archive lists `narsor-admin`, that `manifest.json` names it, and that
  `narsor-admin --version` prints the version.
- [ ] **Step 2: Run** `bash dist/install.sh --help` (or its dry run) and
  check that the role `admin` installs only `narsor-admin`.
- [ ] **Step 3: Check** with `actionlint .github/workflows/ci.yml .github/workflows/release.yml`.
  Expected: no errors.
- [ ] **Step 4: Commit** — `📦 [NARSOR] build(dist): ship narsor-admin`.

### Task 10: Kind smoke test and the administrator's guide

**Files:**
- Create: `tests/kind/narsor-admin.sh` (manual; it is not part of
  `cargo test`)
- Create: `docs/operations/administration.md`
- Modify: `docs/operations/installation.md` (a link from "Container
  images", `:438`), `docs/operations/remote-backends.md` (§5 `:384` and §6
  `:570`: on the platform, the chart and `narsor-admin` replace the manual
  enrollment; the manual path stays for a single instance),
  `docs/dev/components.md` (crate table `:7-25`, dependency table `:68`),
  `docs/dev/building-and-testing.md` (the smoke test), `AGENTS.md` (crate
  list)

**Interfaces:**
- Consumes: a kind cluster with plan B's platform chart, a local registry,
  and an `images.json` from `dist/images/build.sh … --push | images-json.sh`.

- [ ] **Step 1: Write `tests/kind/narsor-admin.sh <images.json>`**. It sets
  `set -euo pipefail`, writes a temp `admin.yaml` (`chart:
  deploy/helm/narsor-instance`, `oidc.issuer: https://issuer.example.invalid`;
  the verifier fetches lazily, so the server starts) and checks:
  1. `narsor-admin instance add smoke --subject User:smoke` prints
     `Claim code: ` and exits 0 within the timeout;
  2. `instance list` shows `smoke`, `awake`, `no`;
  3. `instance claim-code smoke` prints the same code;
  4. the ConfigMap `narsor-instances` has `smoke: narsor-u-smoke`;
  5. after `kubectl scale --replicas=0` of both Deployments,
     `upgrade smoke --images <json>` exits 0, `spec.replicas` of both is
     still 0, and the Helm revision went up by 1;
  6. after scaling back to 1, `upgrade smoke` adds 2 revisions, and the
     server's ReplicaSet became ready before the controller's (compare the
     `creationTimestamp`s);
  7. `instance remove smoke --yes` removes the namespace and the
     registry key.
- [ ] **Step 2: Run it** against kind. Expected: every check passes. If no
  kind cluster is available, say so in the report.
- [ ] **Step 3: Write `docs/operations/administration.md`**:
  - roles (from the spec's "Roles" table);
  - prerequisites: plan B's platform chart is installed once by a cluster
    administrator; `helm` ≥ 3.8 and `kubectl` are installed;
  - the rights the Narsor administrator needs: create and delete
    Namespaces, every namespaced right in `narsor-system` and the instance
    namespaces, including `pods/portforward` and `secrets`. Show a plain
    Role/ClusterRole example and the Rancher Project Owner equivalent
    (with `namespaceAnnotations: {field.cattle.io/projectId: …}`);
  - the full `admin.yaml` reference;
  - each command with sample output;
  - what the user receives;
  - how bootstrap enrollment works, and that the Secret can be deleted
    after the first enrollment;
  - the gateway secret, and how to rotate it (replace the Secret; it is
    read per request);
  - upgrade order and sleeping instances. Per-user chart values beyond
    `values` are not supported yet: all instances share `admin.yaml`;
  - for high-assurance installs, use an `images.json` file verified with
    `gh attestation verify` instead of a tag;
  - troubleshooting: a controller that never takes the lease (logs,
    `kubectl rollout restart deploy/narsor-server` re-arms the code for
    24 h), and a lost claim code (`claim-code`; a server restart makes a
    new one).
- [ ] **Step 4: Run** `cargo test --workspace`
  (`tests/integration/docs_links.rs` checks the new links). Expected: PASS.
- [ ] **Step 5: Commit** — `📝 [NARSOR] docs(admin): administrator's guide and kind smoke test for narsor-admin`.

---

## Self-review

- **Spec coverage:**
  - "Part 2" command list: add (Task 7), list (Task 7), remove with a
    confirmation that names the data (Task 7), upgrade with order and
    sleeping instances (Task 8), and `admin.yaml` (Task 5).
  - Bootstrap enrollment: the setting (Task 2), the one-time code with the
    same expiry rules and spent on first use (Task 1), the same Secret in
    server and controller (Task 4), and the code ignored after enrollment
    (Tasks 1 and 2).
  - The claim code without `exec` (Task 3 + port-forward, Task 6).
  - The per-instance gateway secret (Tasks 3, 4 and 7).
  - images.json from a file or a tag (Task 5).
  - The warning about NetworkPolicy enforcement (Task 7).
  - "The admin config holds the OIDC values once" (Task 5 `oidc`).
  - Plan D's client id is outside this plan (plan D adds it to
    `admin.yaml` if it needs it).
- **Type consistency:** `BootstrapOutcome` (Task 1) is used by
  `BootstrapReport` (Task 2), and `BootstrapReport` by
  `InternalStatusState` (Task 3). `BootstrapStatus` (Task 3) is read by
  `status.rs` (Task 7). `InstanceName`, `ImageSet`, `Subject` and
  `AdminConfig` (Task 5) are used by Tasks 6–8. `Deployment` (Task 6) is
  used by `upgrade_steps` (Task 8).
- **Proportion:** signatures, rules and test tables only. No function
  bodies.
