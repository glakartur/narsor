---
title: Task Egress Allowlist - Plan
type: feat
date: 2027-01-01
topic: task-egress-allowlist
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Task Egress Allowlist - Plan

## Goal Capsule

- **Objective:** On Kubernetes, a task can reach only the hosts that its owner
  allowed. The owner manages the list from the CLI, the TUI and the web
  interface, and sees which task tried to reach a blocked host.
- **Means:** an `egress-init` init container and an `egress-filter` sidecar in
  every task Pod (workload and reader) (KTD1, KTD2).
- **Product authority:** GitHub issue #316 and the scope dialogue with the
  person on 2027-01-01. The per-instance proxy mode and the local controller
  are not active scope.
- **Authority order:** Product Contract R-IDs win on behavior; KTDs win on mechanism within them; a unit overrides neither.
- **Execution profile:** one pull request, on branch `narsor/316-20270101-124745`; Deep plan with 17 units (U1-U17) in dependency order.
- **Stop conditions:** stop and ask when an admission rule, a Kubernetes version or the Kyverno behaviour shows that R15, R16 or R32 cannot hold as written (see Risks); do not weaken a security requirement to make a test pass.
- **Who finishes:** `ce-work` implements and verifies locally; a person reviews and merges the PR.
- **Open blockers:** none.

## Product Contract

### Summary

Every Kubernetes task Pod gets an egress filter. The filter allows only the
hosts on the instance's allowlist and blocks every other name and address. The
owner keeps their own entries on the server. A catalog set can add entries
through the catalogue approval. Each blocked attempt is recorded with the task
that made it.

### Problem Frame

Task Pods run code that the platform does not trust (agents, repository
scripts, third-party packages). Today the only egress control is the site
NetworkPolicy `narsor-site-task-egress`:
- It matches IP ranges only, so it cannot name CDN-hosted services.
- It either opens the whole internet or closes it.
- Only the platform administrator can change it.
- It leaves DNS open, so DNS can carry data out.

The user knows which hosts their tasks need, but has no supported way to say
so.

### Actors

- A1. User (instance owner). Turns the filter on and off, manages the own
  entries and reads the blocked attempts. Authenticated by their own login
  (OIDC in network mode, the local token in trusted mode).
- A2. Platform administrator. Can make the filter required for an instance.
  Installs the site profile with its admission rules.
- A3. Task (agent and scripts in the task container). Untrusted. Must not be
  able to change, turn off or bypass the filter.
- A4. Catalog set author. Can publish allowlist entries in a set.

### Requirements

**Allowlist and its sources**

- R1. Each instance has one effective allowlist. It applies to all its task
  Pods, workload and reader.
- R2. An entry is either a host with optional ports, or a CIDR with
  required ports. A host without ports allows TCP port 443 only.
- R3. A host wildcard `*.example.org` matches exactly one label level. It
  does not match `example.org` itself or `a.b.example.org`.
- R4. The user's own entries are stored on the server, outside the
  catalogue. A change needs no catalogue approval.
- R5. A catalog set file can carry an optional list of allowlist entries in
  the R2 format. The entries reach the instance only with a catalogue
  approval, like every other set item. An invalid entry is a problem of the
  set and blocks the approval.
- R6. The effective allowlist is the union of the own entries and the entries
  of all sets in the active catalogue version. Set entries are read-only in
  every client and show the set prefix.
- R7. A new instance starts with an empty own list. There is no site default
  list and no administrator deny list.

**Turning the filter on and off**

- R8. The filter is on by default, for new instances and for existing
  instances after the upgrade.
- R9. The user can turn the filter off and on for their instance.
- R10. The platform administrator can make the filter required for an
  instance with a value of the `narsor-instance` chart. While it is
  required, the server refuses to turn it off and every client shows it as
  required.
- R11. A change to the on/off state applies to task Pods created after the
  change. A change to the effective allowlist applies to running task Pods
  within 2 minutes, with no restart.

**Access**

- R12. Only the user's login (A1) can turn the filter on or off and change
  the own entries. The server refuses these changes with a task, worker,
  observer or controller credential.
- R13. The task container gets no copy of the allowlist and no credential
  that can change it. The allowlist is a read-only mount in the filter
  container only.

**Enforcement in the task Pod**

- R14. With the filter on, the controller adds the `egress-init` init
  container and the `egress-filter` sidecar to every task Pod. Both images
  come from the Narsor release and are pinned by digest.
- R15. `egress-init` is the only container with a capability added
  (`NET_ADMIN`). It sets these rules for the task UID and then exits:
  - TCP goes to the filter.
  - DNS goes to the filter's resolver.
  - Other UDP (QUIC included) and all IPv6 egress are dropped.
  - The filter's UID is exempt.
- R16. The task container keeps its security context: `drop: ALL`,
  `runAsNonRoot` and `allowPrivilegeEscalation: false`. `egress-filter` runs
  as another UID with `drop: ALL`.
- R17. The filter's resolver answers only names that the allowlist allows,
  plus the Narsor server's name. Other names get NXDOMAIN.
- R18. For TLS, the filter checks the SNI against the allowlist. It resolves
  the name itself and connects to that result, never to the destination that
  the task sent. It does not decrypt TLS and puts no CA in the task.
- R19. For plain HTTP, the filter checks the `Host` header in the same way as
  R18.
- R20. For other TCP (for example SSH), the filter allows a connection only
  to an IP that it resolved for a listed host with that port, or to a listed
  CIDR and port.
- R21. The task can always reach the Narsor server's internal port. The
  filter cannot open what the site NetworkPolicy closes.
- R22. The filter has a policy core apart from its transparent input, so
  that an explicit-proxy input can be added later without a change to the
  policy core.

**Blocked attempts**

- R23. The filter reports every blocked attempt to the server with: task,
  time, host name or IP, port, and the kind of check (DNS, TLS, HTTP, TCP).
- R24. The filter reports with a credential that only lets it add blocked
  attempts for its own task. That credential cannot read attempts or reach
  other routes.
- R25. The server keeps blocked attempts for a bounded time. It merges
  repeated attempts of one task to the same host and port into one record
  with a count and the first and last time.
- R26. The filter management view in the CLI, TUI and web shows the blocked
  attempts of the instance, and the task of each one.
- R27. The task view in the CLI, TUI and web shows the blocked attempts of
  that task.
- R28. Allowed connections are not recorded.

**Clients**

- R29. `narsor-cli`, the TUI and the web interface each show the on/off
  state, whether it is required, the own entries and the set entries. Each
  can turn the filter on and off, and add and remove own entries.
- R30. On a local controller, the clients say that the filter applies only
  to Kubernetes tasks.

**Resources and cluster contract**

- R31. The sidecar's requests and limits are their own setting of the
  Kubernetes backend. `narsor-admin doctor` counts them in
  `quota-fits-task`.
- R32. The `rancher-kyverno` site profile adds these rules:
  - In task Pods, only `egress-init` with the pinned image digest may add
    `NET_ADMIN`. No other container may add any capability, and every
    container must have `drop: ALL`.
  - A task Pod without `egress-init` and `egress-filter` is rejected in an
    instance where the filter is required.
  - The namespace owner cannot change or delete the site NetworkPolicy and
    the site Kyverno policy.
- R33. `narsor-admin doctor` adds these checks:
  - A dry-run task Pod with `NET_ADMIN` in a container other than
    `egress-init` is denied.
  - In an instance where the filter is required, a task Pod without the
    filter is denied.
  - The namespace owner cannot delete `narsor-site-task-egress`.

**Documentation**

- R34. The operator documentation says:
  - what the filter enforces and what it does not (see Known limits)
  - the admission rules
  - that clusters with Pod Security `baseline` or `restricted` need an
    exemption for `NET_ADMIN`
  - that existing instances block external egress after the upgrade until
    the user fills the list
- R35. The user documentation says how to turn the filter on and off, how to
  write entries (wildcards, ports, CIDR), how to share entries through a
  catalog set, and how to read the blocked attempts.
- R36. Update every old statement about task egress, for example in
  `docs/install/README.md` and `docs/operations/cluster-contract.md`.

### Acceptance Examples

- AE1. **Covers R2, R17, R18.** The list holds `api.example-model.com`. A task
  runs `curl https://api.example-model.com`, which succeeds. Then it runs
  `curl https://other.example.com`, which fails: the name gets NXDOMAIN.
- AE2. **Covers R18.** A task connects to the IP of a host that is not listed
  and sends the SNI of a listed host. The filter connects to the listed
  host's resolved IP, not to the IP that the task asked for.
- AE3. **Covers R3.** `*.registry.example.org` allows `npm.registry.example.org`
  but not `registry.example.org` and not `a.b.registry.example.org`.
- AE4. **Covers R20.** `git.internal.example` with `ports: [22]` allows
  `ssh git.internal.example`. The same host on port 2222 is blocked.
- AE5. **Covers R15.** UDP to port 443 and any IPv6 connection from the task
  container fail.
- AE6. **Covers R12.** A call to change the allowlist with a task's
  credential is refused. The same call with the user's login succeeds.
- AE7. **Covers R10.** With the chart value that makes the filter required,
  `narsor-cli` cannot turn the filter off. Kyverno rejects a task Pod
  without the filter.
- AE8. **Covers R5, R6.** A set `team` lists `pypi.org`. After the catalogue
  approval, tasks reach `pypi.org`. The filter view shows the entry as
  `team`, read-only.
- AE9. **Covers R11.** The user adds a host while a task runs. Within 2
  minutes the running task reaches it, with no restart.
- AE10. **Covers R23, R25, R26, R27.** A task tries a blocked host three
  times. The filter view and the task view show one record with that task,
  the host, the port and the count 3.
- AE11. **Covers R9, R11.** The user turns the filter off. The next task Pod
  has no `egress-init` and no `egress-filter`, and its egress is limited only
  by the site NetworkPolicy.

### Scope Boundaries

**In scope:** the sidecar mode on Kubernetes, workload and reader Pods; R1–R36.

**Out of scope:**
- The per-instance proxy mode and the explicit-proxy input of the filter
  (R22 keeps this option open).
- Egress filtering for the local controller (process and Docker work modes).
- A site default list and an administrator deny list.
- Recording of allowed connections.
- Per-task or per-workflow allowlists.
- The option to turn off the entries of one set without changing the set.
- TLS interception.
- Egress of the automation worker Pod.

### Known limits

- Domain fronting: an allowed host on a shared CDN can carry traffic to
  another service on that CDN.
- An allowed host that accepts uploads is an exfiltration path by design.
- `NET_ADMIN` in `egress-init` exposes netfilter to kernel vulnerabilities.
  The image is pinned, and the task never has the capability.

### Key Decisions

- Sidecar mode first, with a filter core that is ready for a proxy input
  later. session-settled: the person chose this after a comparison of the
  two modes.
- Filter on by default, including existing instances after the upgrade. The
  user fills the list. session-settled: the person rejected a site default
  list and keeping existing instances without the filter.
- The user controls on/off. The administrator can force the filter on.
  session-settled.
- Own entries on the server (immediate), set entries through the catalogue
  approval, and the union as the effective list (model B). session-settled.
- Record only blocked attempts, always with the task. session-settled: the
  person asked for blocked addresses with the task.

### Outstanding Questions

**Resolved in planning** (see the Planning Contract)
- Delivery of the allowlist to the filter: KTD5.
- Wire format, routes and the chart value for R10: KTD6, KTD7, KTD8, KTD9.
- Retention and merge window for R25: KTD10.
- Filter language, libraries and image build: KTD2, KTD3, KTD13.
- Default sidecar requests and limits: KTD14 (measured during U6/U17).

**Deferred to implementation**
- The exact Kubernetes kubelet sync time on the target clusters; U17 measures AE9.
- Whether Kyverno sends requests on its own `Policy` kind through its webhook (Risk K1); U14 checks it with the Kyverno CLI and a live cluster.

### Sources

- Issue: https://github.com/glakartur/narsor/issues/316
- Task Pod manifest: `crates/narsor-controller/src/kubernetes/manifest.rs`
  (`pod`, `reader_pod`, `container_security`).
- Principals and the owner gate: `crates/narsor-server/src/auth_gate.rs`.
- Site NetworkPolicy: `deploy/site-profiles/rancher-kyverno/manifests/task-egress.yaml`;
  Kyverno policy: `deploy/site-profiles/rancher-kyverno/manifests/kyverno-policy.yaml`.
- Doctor: `crates/narsor-admin/src/commands/doctor.rs` (`task-egress-limited`).
- Catalog sets: `docs/user/catalogue.md#catalog-sets`.
- Cluster contract: `docs/operations/cluster-contract.md`.

Product Contract preservation: Product Contract unchanged. The "Deferred to Planning" questions are answered by KTDs and moved under "Resolved in planning".

---

## Planning Contract

### Key Technical Decisions

- KTD1. **The filter is a native sidecar.** `egress-filter` is an init container with `restartPolicy: Always`, placed after `egress-init` and before `runtime-bundle`. The Pod then reaches `Succeeded`/`Failed` when the runner exits, so `phase()` in `crates/narsor-controller/src/kubernetes/mod.rs` keeps working, and the filter is ready before any task code runs. The cluster minimum is Kubernetes 1.30 (`docs/install/kubernetes.md`), where native sidecars are on by default. A plain sidecar container was rejected: it keeps the Pod `Running` after the runner exits.
- KTD2. **The filter is a new Rust crate `crates/narsor-egress-filter` (lib + bin `narsor-egress-filter`), built static with musl.** It has two subcommands: `init` (run by `egress-init`: renders the nftables ruleset and applies it with `nft -f -`) and `run` (the sidecar). It follows the `narsor-observer-worker` crate shape. DNS messages use `hickory-proto` (encode/decode only; forwarding is our own small UDP/TCP client to the Pod's upstream resolver). The TLS ClientHello SNI and the HTTP `Host` header use small in-crate parsers with bounded reads, no TLS library. Go or Envoy were rejected: a second toolchain in the release, and Envoy cannot answer NXDOMAIN per allowlist.
- KTD3. **nftables, not iptables-legacy, and only `NET_ADMIN`.** `nft` talks netlink and needs only `NET_ADMIN`; iptables-legacy also needs `NET_RAW`, which R15 forbids. `egress-init` runs as UID 0 with `capabilities: {drop: [ALL], add: [NET_ADMIN]}`, `allowPrivilegeEscalation: false`, `runAsNonRoot: false` at container level (non-root cannot use an added capability under `no_new_privs`). The ruleset, per R15:
  - `ip` family `nat` output, in this order, for UIDs other than the filter UID: UDP and TCP to port 53 go to `REDIRECT :15053`; then other TCP not to loopback goes to `REDIRECT :15001`. REDIRECT is terminal, so the DNS rule must come first.
  - `ip` family `filter` output: from UIDs other than the filter UID, drop every packet whose output interface is not loopback. The nat hook runs before the filter hook, so redirected TCP and DNS already leave through `lo` and pass; other UDP (QUIC included), ICMP and every other IPv4 protocol are dropped. This default drop implements R15 and the Objective ("only the hosts that its owner allowed"); a drop of UDP alone would leave ICMP and other protocols open, and would also drop the redirected DNS.
  - `ip6` family: drop all output except loopback, for every UID.
  - The filter UID is `65532`; the task UID stays `run_as_user` (default 1000). `KubernetesBackendConfig::problems()` refuses `run_as_user == 65532`, so the owner match cannot confuse the task with the filter.
- KTD4. **Policy core apart from the transparent input (R22).** `policy` is a pure module: input is one `Attempt` (`Dns{name}`, `Tls{sni, port}`, `Http{host, port}`, `Tcp{ip, port}`) plus the current `Allowlist` and the `ResolvedTable`; output is `Allow{target}` or `Block{kind}`. The transparent input (`transparent` module: `SO_ORIGINAL_DST`, peek, splice) and the DNS input only build `Attempt`s and carry out the decision. A later explicit-proxy input builds the same `Attempt`s from `CONNECT host:port`.
  - Classification: peek the first bytes for up to 500 ms. A TLS ClientHello gives `Tls`; an HTTP/1 request line gives `Http`; anything else, or silence (server speaks first), gives `Tcp`.
  - A CIDR entry matches on the original destination and port and allows the connection to that destination, whatever the content.
  - A name-based allow connects to an address that the filter resolves itself for the name (R18, R19), never to the original destination.
  - `Tcp` is allowed only when the original IP is in the `ResolvedTable` for a listed host with that port (R20). The table holds IPs that the filter's resolver returned for listed names, for `max(TTL, 300 s)` after the last answer.
  - The Narsor server's host and internal port (from the controller's `control_plane_url`) are an implicit entry (R17, R21).
  - When the filter itself resolves a name (R18, R19, the server, its reports), it applies the search list and `ndots` of the Pod's `/etc/resolv.conf`, as the Pod's own resolver does. The control-plane URL uses a partly qualified name (`narsor-server.<ns>.svc`), which cluster DNS answers only as `narsor-server.<ns>.svc.cluster.local`.
- KTD5. **The allowlist reaches the filter as one mutable ConfigMap, `narsor-task-egress-allowlist`, per instance namespace.** The controller writes it (JSON: entries, server endpoint, revision). Only the `egress-filter` container mounts it, as a projected volume without `subPath`, so the kubelet refreshes the file in running Pods. The filter polls the file every 5 s and swaps the allowlist atomically. Path to the 2 minutes of R11: heartbeat 15 s + controller write + kubelet refresh (about 60-90 s) + 5 s poll. Content-named immutable ConfigMaps (the `component_copies` pattern) were rejected: a new name needs a new Pod spec, so running Pods would never see a change. Fetching the list over HTTP was rejected: R13 makes it a mount, and R24 limits the filter credential to one route.
  - RBAC: the controller gains `get`, `update`, `patch` on `configmaps` with `resourceNames: [narsor-task-egress-allowlist]` only; `create` stays as today.
  - Admission: the `pods-mount-only-component-files` and `controller-creates-only-component-files` rules (Kyverno) and the projected-volume rule (VAP example, kind fixture) allow this one name, in the `egress-filter` container only.
- KTD6. **Owner API for the settings (R9, R12, R29).** All routes are in `owner_routes()` in `crates/narsor-server/src/controller_protocol/http.rs`, behind `require_owner`, so no task, worker, observer or controller credential passes (R12).
  - `GET /control/v1/task-egress` returns `TaskEgressView { enabled, required, effective_enabled, applies_to, own_entries, set_entries: [{set, entry}], revision }`. `applies_to` is `kubernetes`, `local` or `unknown`, from the last heartbeat `ImageCapability` of the enrolled controller (`Registry` means `kubernetes`).
  - `PUT /control/v1/task-egress` with `{ enabled, own_entries, revision }` replaces the own settings. A stale revision gives 409 `revision_conflict`; `enabled: false` while required gives 409 `task_egress_required`; an invalid entry gives 400 `invalid_egress_entry` naming the entry. Clients add and remove entries by read, change, write. One write route keeps the gateway `WRITES` list and the concurrency model simple.
  - `GET /control/v1/task-egress/attempts?task=<id>` returns the blocked attempts of the instance, or of one task.
- KTD7. **Entry format, shared by set files, the API and the filter (R2, R3).** An entry is a JSON/YAML object: `{host: "api.example.com"}`, `{host: "git.internal.example", ports: [22]}` or `{cidr: "10.2.0.0/16", ports: [5432]}`. On parse, `host` is normalised: lower-cased, and an IDN converted to punycode; only the normalised form is stored and matched. It must then have labels per RFC 1123, optionally starting with `*.`. `ports` are 1-65535, at most 16, no duplicates; missing `ports` on a host means `[443]`; `ports` is required on a CIDR. CIDRs are IPv4 only, because IPv6 egress is always dropped (R15). The type and its validation live once in `crates/narsor-model/src/domain/task_egress.rs`. The CLI parses `host[:port,port]` and `cidr:port,port` shorthand into the same type.
- KTD8. **Set entries travel in `set.json`.** The set file gets an optional key `egress` (list of KTD7 entries) in `SetFile` (`crates/narsor-model/src/domain/catalog_set.rs`). `SetFile::problems()` reports each invalid entry, which blocks the approval (R5). The set file is not copied into the catalogue version, so the entries are copied into `SetMeta` (`sets/<prefix>/set.json`); the server's `validate()` (`Check::origin`) checks them again as a `CatalogSource::Set(prefix)` problem. The server reads the entries of the active catalogue version through `CatalogueSnapshot`.
- KTD9. **"Required" is one chart value with two readers.** `narsor-instance` value `taskEgress.required` (default `false`) renders:
  - server setting `server.task_egress.required` (env `NARSOR_SERVER__TASK_EGRESS__REQUIRED`) in `narsor-server-config`; the server uses it for R10;
  - ConfigMap `narsor-task-egress` with keys `required` and `initImage` (the pinned `egress-init` image); Kyverno reads it through a `configMap` context (R32).
  The chart does not own the Namespace, and Rancher `existing` mode cannot label it, so a namespace label was rejected.
- KTD10. **Blocked attempts: merged per key, kept 7 days, capped.** The merge key is `(task, target, port, kind)`, where `target` is the host name or the IP. A record holds `first_at`, `last_at`, `count`. The merge window equals the retention: every repeat while the record exists adds to its count. Records older than 7 days after `last_at` are pruned on every read and write (the `harness_usage` pattern). Caps: 200 records per task and 5000 per instance; at a cap the oldest `last_at` goes. Storage is one JSON file, `{state}/narsor-server/task-egress/attempts.json`, written atomically.
- KTD11. **Filter credential: a new credential kind, issued with the Pod's runner or reader credential.** Prefix `nsf.{task}.{secret}`, with its own gate `require_egress_reporter` and one route, `POST /egress-filter/v1/attempts`, on the internal listener (and in `public_router`, as the runner routes are). The server takes the task only from the credential (R24). The credential is valid while the incarnation (or the reader session) that it was issued with is current; it is not renewed. A new `RunnerRole` variant was rejected: every existing runner route would have to refuse it, and a missed check would open a route.
  - The runner-credential and reader-credential responses gain an optional `egress: { reporter_credential }`. It is present exactly when the filter is effectively on at that moment (`enabled || required`). The controller adds the filter containers exactly when it is present. So the server decides on/off per Pod at launch (R11, AE11), and a Pod never gets a filter without a credential.
  - The controller puts the credential in the launch Secret under a second key. The runner's volume projects only its own key; the filter's volume projects only the reporter key (R13).
- KTD12. **The filter reports in batches.** It merges attempts locally by the KTD10 key and sends at most one batch every 10 s, up to 100 records per batch (pattern: `docs/solutions/design-patterns/latest-value-reports-coalesce-per-key-one-send-at-a-time-2026-10-31.md`). The server validates each record without echoing its text (the `validate_usage_report` pattern). A failed send keeps the merged records for the next batch, bounded by the same caps.
  - DNS search expansions: a query for `<listed name>.<search suffix>` (a suffix from the Pod's `resolv.conf`) is forwarded to the upstream resolver and its answer returned, with no report; answered IPs enter the `ResolvedTable` under the listed name. This is what lets a task resolve the server's partly qualified name. An expansion of an unlisted name gets NXDOMAIN and is not reported; only the query for the name itself (the last try of the resolver) is reported. AAAA queries for a listed name get an empty NOERROR answer and are not reported.
  - Record rules live once in `crates/narsor-model/src/domain/task_egress.rs` and are used by the server handler (U4) and by the filter before it sends. The filter caps each merged count at 10000 and writes a target that breaks the rules (for example one with `_` or other bytes) in a fixed safe form: the IP for TCP, else the name truncated to 253 characters with each disallowed character replaced by `-` and a `~` marker prefix accepted by the rules. When the server answers 400, the filter logs it and drops that batch instead of retrying, so one bad record cannot stop all later reports of the task (R23).
- KTD13. **Two release images.** `narsor-egress-init` (Debian slim by digest, `nftables`, the static binary; entrypoint `narsor-egress-filter init`) and `narsor-egress-filter` (the `gateway` image pattern: minimal base by digest, UID 65532, the static binary; entrypoint `narsor-egress-filter run`). Both are targets in `dist/images/Dockerfile`, in `build.sh`, `images-json.sh` and the `release.yml` attest steps. The chart values `images.egressInit` and `images.egressFilter` become the controller env `NARSOR_EGRESS_INIT_IMAGE` and `NARSOR_EGRESS_FILTER_IMAGE` (the `NARSOR_RUNTIME_BUNDLE` pattern). `plan()` refuses an image without a digest (`check_image`). If the filter is on and an image is missing, the launch fails with a problem that names the missing value: fail closed.
- KTD14. **Sidecar resources are `egress_filter_resources` in `backend.yaml`** (chart `backend.egressFilterResources`), `Option<ResourceSettings>` next to `reader_resources`. Default requests 50m CPU / 64 MiB, limits 200m / 128 MiB, to be confirmed by measurement in U17. `egress-init` uses the same values (it runs before the Pod's other init containers, so it does not add to the Pod sum). `doctor` `quota-fits-task` adds the filter to the task Pod demand and to the LimitRange container check (R31).
- KTD15. **Kyverno rules in `deploy/site-profiles/rancher-kyverno/manifests/kyverno-policy.yaml` (R32).** Three new rules in the namespaced `narsor-cluster-contract` Policy:
  - `task-pods-add-only-net-admin-in-egress-init`: in Pods the controller creates, every container and init container has `drop: [ALL]`; only the init container `egress-init` with the image in `narsor-task-egress.initImage` may add capabilities, and only `NET_ADMIN`; only that container may run as UID 0.
  - `task-pods-carry-the-egress-filter`: when `narsor-task-egress.required` is `"true"`, a Pod with `narsor.dev/component` in `[workload, reader]` must have init containers `egress-init` and `egress-filter` (the second with `restartPolicy: Always`). The automation worker is not matched (out of scope).
  - `site-objects-change-only-by-platform-administrators`: UPDATE and DELETE of NetworkPolicy `narsor-site-task-egress`, Policy `narsor-cluster-contract` and ConfigMap `narsor-task-egress` are denied unless the requester is in a list of platform-administrator users and groups (a `CHANGE-ME` placeholder, like the storage class) or is a `system:serviceaccount:kube-system:*` account (namespace deletion, garbage collection).
  The vanilla profile's VAP example (`docs/operations/cluster-contract.md`) and the kind fixture `tests/kind/policies/narsor-admission.yaml` get the minimum change so that they still admit task Pods: they allow `NET_ADMIN` and UID 0 only in the init container `egress-init`, and the projected ConfigMap of KTD5.
- KTD16. **Three doctor outcomes (R33), all "hardening"** (acceptable with `--accept`):
  - `capabilities-only-in-egress-init`: a dry-run task Pod with `NET_ADMIN` in the `runner` container is refused by admission.
  - `egress-filter-required-enforced`: only when `taskEgress.required` is true; a dry-run task Pod without the two filter containers is refused. When not required, the outcome is "not applicable" and does not hold the install.
  - `site-egress-protected`: a server-side dry-run delete of `narsor-site-task-egress` impersonating each `owner.kubeSubjects` subject is refused. When impersonation is refused, the outcome is `Unverified` with that reason (the probe Pod runs as the controller and cannot answer it).
  The doctor's copy of the task Pod (`crates/narsor-admin/src/task_pod.rs`) gains the two filter containers, so the unchanged control Pod stays admitted in a required instance.

### High-Level Technical Design

Components and data flow:

```mermaid
flowchart TB
  user[User: CLI / TUI / web] -->|owner login: GET/PUT /control/v1/task-egress| server[narsor-server]
  catalog[Catalog set file: egress key] -->|catalogue approval: set.json| server
  server -->|heartbeat: task_egress revision| controller[narsor-controller]
  controller -->|GET /controller/v1/task-egress| server
  controller -->|writes| cm[ConfigMap narsor-task-egress-allowlist]
  controller -->|creates Pod + launch Secret with nsf credential| pod
  subgraph pod[Task Pod: workload or reader]
    init[egress-init: nft ruleset, exits] --> filter[egress-filter: native sidecar]
    runner[runner: task UID] -->|TCP, DNS redirected| filter
  end
  cm -->|projected mount, kubelet refresh| filter
  filter -->|allowed: resolved IP of listed name| internet[Listed hosts]
  filter -->|POST /egress-filter/v1/attempts| server
  chart[narsor-instance: taskEgress.required] --> server
  chart --> req[ConfigMap narsor-task-egress]
  req --> kyverno[Kyverno Policy narsor-cluster-contract]
  kyverno -.admits or rejects.-> pod
```

Decision of the policy core for one connection (KTD4):

```mermaid
flowchart TB
  c[Redirected TCP: orig IP, port] --> cidr{orig IP:port in a CIDR entry?}
  cidr -- yes --> conn1[Connect to orig IP:port]
  cidr -- no --> peek{First bytes within 500 ms}
  peek -- TLS ClientHello --> sni{SNI listed for port?}
  peek -- HTTP request --> host{Host listed for port?}
  peek -- other or silence --> tcp{orig IP in ResolvedTable for a listed host with port?}
  sni -- yes --> res[Resolve name itself, connect to its IP:port]
  host -- yes --> res
  tcp -- yes --> conn1
  sni -- no --> blk[Close, report TLS]
  host -- no --> blkh[Close, report HTTP]
  tcp -- no --> blkt[Close, report TCP]
```

On/off and allowlist change lifecycle (R11):

```mermaid
sequenceDiagram
  participant U as User
  participant S as Server
  participant C as Controller
  participant K as Kubelet
  participant F as egress-filter
  U->>S: PUT /control/v1/task-egress (entries, revision)
  S-->>U: new revision
  C->>S: heartbeat (15 s)
  S-->>C: task_egress revision changed
  C->>S: GET /controller/v1/task-egress
  C->>K: update ConfigMap narsor-task-egress-allowlist
  K->>F: refresh projected file (about 60-90 s)
  F->>F: poll (5 s), swap allowlist
  Note over C,S: On/off: decided by the server when it issues the runner or reader credential; only new Pods change
```

### Assumptions

Headless run: nobody confirmed these. Each names the options not taken.

- A1. Filter language and libraries: Rust with `hickory-proto` and in-crate SNI/Host parsers (KTD2). Not taken: Go (second toolchain in the release); Envoy or CoreDNS (cannot tie NXDOMAIN, SNI and raw TCP to one allowlist and one report path).
- A2. Allowlist delivery: one mutable ConfigMap (KTD5). Not taken: immutable content-named ConfigMaps (running Pods never update); HTTP fetch by the filter (contradicts R13 and R24).
- A3. On/off decided at credential issue (KTD11). Not taken: controller reads a cached on/off from its last heartbeat (a Pod started within 15 s of a change would get the old state, against AE11).
- A4. Filter credential as a new credential kind without renewal, valid for its incarnation (KTD11). Not taken: a `RunnerRole` variant (risk of a route that forgets to refuse it); a renewable 15-minute credential (a second renew route on the filter, for little gain, because it can only add bounded records to its own task).
- A5. Retention 7 days, merge window equal to retention, caps 200 per task and 5000 per instance (KTD10). Not taken: a short merge window (for example 1 hour), which shows the same blocked host many times; no cap, which lets a task fill the server disk.
- A6. "Required" reaches Kyverno through a chart ConfigMap `narsor-task-egress` (KTD9). Not taken: a namespace label (the chart does not own the Namespace, Rancher `existing` mode cannot label it); parsing `narsor-server-config` YAML in Kyverno (fragile, and the user may edit it).
- A7. The namespace owner is kept from the site objects by a deny rule with a platform-administrator allowlist (KTD15). Not taken: a cluster-scoped `ClusterPolicy` (breaks D94 and the "namespaced only" profile rule); matching the owner subjects (they live in Helm values that a static profile cannot read).
- A8. Kernel drops (other UDP, IPv6) are not reported as blocked attempts. The filter has no capability to read kernel logs, and giving it one contradicts R15. R23 covers the attempts that the filter itself blocks (DNS, TLS, HTTP, TCP). Not taken: an NFLOG reader in the filter (needs `NET_ADMIN` in a long-running container).
- A9. The vanilla profile gets only the change that keeps its admission example admitting task Pods (KTD15); the "required" rule and the site-object protection for VAP clusters are a follow-up. Not taken: full VAP parity in this PR (outside the confirmed scope, which names rancher-kyverno).
- A10. Existing task Pods keep running without the filter after the upgrade; the next Pod of each task gets it (R11: on/off applies to new Pods).
- A11. The filter's resolver forwards allowed names to the first `nameserver` in the Pod's `/etc/resolv.conf` (cluster DNS). The site NetworkPolicy already allows DNS to `kube-system` (R21).
- A12. Default sidecar resources (KTD14) are estimates until U17 measures them; the rancher-kyverno `admin.yaml` values are lowered if `quota-fits-task` no longer fits 2 CPU / 2 GiB.

### Risks & Dependencies

| ID | Risk | Mitigation |
| --- | --- | --- |
| K1 | Kyverno may not send requests on its own `Policy` kind through its webhook, so a namespaced Policy cannot protect itself. | U14 tests the rule with the Kyverno CLI and on a live cluster. If Kyverno skips its own kinds, the docs say that protecting `narsor-cluster-contract` needs a cluster-admin `ClusterPolicy` (example text), and doctor's `site-egress-protected` still covers the NetworkPolicy. Stop condition if neither holds. |
| K2 | Kyverno's service account may lack `get` on ConfigMaps for the `configMap` context. | Docs name the right; the rule's context has a default of not required, and doctor's `egress-filter-required-enforced` shows the gap. |
| K3 | Pod Security `baseline`/`restricted` on the namespace refuses `NET_ADMIN` and UID 0 in `egress-init`. | R34 docs: the platform administrator needs an exemption. doctor reports the refusal through the unchanged control Pod ("violates PodSecurity"). |
| K4 | A node without nf_tables support. | `egress-init` exits non-zero with a clear message; the Pod fails to start and the task shows the start problem (`start_problem` reads init container status). |
| K5 | Existing instances lose external egress after the upgrade (accepted in scope). | `docs/operations/updates.md` and the release notes say so first; clients show an empty list with a hint. |
| K6 | Domain fronting, upload-capable hosts, netfilter kernel bugs. | Known limits in the Product Contract; documented in U16. |
| K7 | Kubelet refresh slower than 2 minutes on some clusters (long sync period). | U17 measures; docs name the kubelet settings that govern it. |

### Sources & Research

- Pod builders: `crates/narsor-controller/src/kubernetes/manifest.rs` (`pod`, `reader_pod`, `pod_security`, `container_security`, `plan`, `check_image`, `launch_secret_of`); `phase()` in `kubernetes/mod.rs`.
- Component ConfigMaps and their admission: `crates/narsor-controller/src/kubernetes/component_copies.rs`; `deploy/kubernetes/controller-rbac.yaml`; `deploy/helm/narsor-instance/templates/rbac-controller.yaml`.
- Credentials: `crates/narsor-engine/src/controller_protocol/credentials.rs` (`RunnerRole`, `issue_runner_session`), `service/runner_channel/sessions.rs`; server gates in `crates/narsor-server/src/controller_protocol/http.rs` and `auth_gate.rs`.
- Settings pattern: default agent harness (`crates/narsor-store/src/agent_harness.rs`, `crates/narsor-protocol/src/api.rs`, `src/cli/remote.rs`, `src/tui/task_app/harness.rs`, `crates/narsor-web/ui/js/api.js`).
- Pruned runner reports: `crates/narsor-engine/src/controller_protocol/service/scheduling/harness_usage.rs`.
- Heartbeat: `crates/narsor-protocol/src/controller/enrollment.rs` (`HeartbeatResponse`), `crates/narsor-controller-runtime/src/controller.rs`.
- Sets: `crates/narsor-model/src/domain/catalog_set.rs`, `sets/sync.rs`, `sets/store.rs` (`SetMeta`), server `catalogue/validate.rs`.
- Doctor: `crates/narsor-admin/src/commands/doctor.rs`, `task_pod.rs`, `probe_pod.rs`, `probe_pod.sh`, `cluster/fake.rs`.
- Learnings: `docs/solutions/conventions/test-network-features-through-trait-seams-not-tcp-servers-2026-10-31.md`, `docs/solutions/design-patterns/latest-value-reports-coalesce-per-key-one-send-at-a-time-2026-10-31.md`, `docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md`, `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`, and the TUI notes `tui-content-never-touches-a-frame`, `tui-reads-as-keyed-background-jobs-with-loading-marker`, `tui-modal-confirmation-keyboard-contract`.

### System-Wide Impact

- **Auth boundary:** one new owner route pair, one new internal route with a new credential kind. The route-invariant and listener tests must gain rows (U3, U4).
- **Protocol:** `HeartbeatResponse` and the credential responses gain optional fields with `#[serde(default, skip_serializing_if)]`; older controllers ignore them (no filter), older servers never send them.
- **Stored data:** two new server files; a missing file means "on, empty list", which is R8 for upgraded instances.
- **Cluster contract:** admission examples, RBAC, site profile and doctor change together; `docs/dev/architecture.md` D94 ("Narsor enforces neither") is no longer true for task egress.
- **Users:** after the upgrade, tasks reach only the Narsor server until the user lists hosts (harness APIs, Git hosts, package registries).

---

## Implementation Units

### Unit Index

| U-ID | Title | Key files | Depends on |
| --- | --- | --- | --- |
| U1 | Entry type and matcher | `crates/narsor-model/src/domain/task_egress.rs` | - |
| U2 | Set files carry entries | `catalog_set.rs`, `sets/store.rs`, `catalogue/validate.rs` | U1 |
| U3 | Settings store and owner API | `narsor-store/src/task_egress.rs`, `controller_protocol/http.rs`, `narsor-protocol` | U1, U2 |
| U4 | Filter credential and attempts | `credentials.rs`, `egress_filter_http.rs`, `narsor-store/src/task_egress_attempts.rs` | U3 |
| U5 | Controller fetch and ConfigMap | `enrollment.rs`, `controller-runtime/src/controller.rs`, `kubernetes/task_egress.rs` | U3, U4 |
| U6 | Pod manifest | `kubernetes/manifest.rs`, `kubernetes_backend.rs`, chart | U5, U7 |
| U7 | Filter policy core | `crates/narsor-egress-filter/src/policy.rs` | U1 |
| U8 | Filter transparent input, DNS, reporter | `narsor-egress-filter/src/{transparent,dns,report,allowlist_file}.rs` | U7, U4 |
| U9 | egress-init ruleset | `narsor-egress-filter/src/nft.rs` | U7 |
| U10 | Release images | `dist/images/*`, `release.yml`, `narsor-admin/src/images.rs` | U8, U9 |
| U11 | CLI | `src/cli/egress.rs`, `src/cli/task_text.rs` | U3, U4 |
| U12 | TUI | `src/tui/task_app/egress.rs`, `tabs/info.rs` | U3, U4 |
| U13 | Web | `crates/narsor-web/ui/js/ui/egress.js`, `gateway.rs` | U3, U4 |
| U14 | Admission rules and chart | `kyverno-policy.yaml`, chart templates, kind fixture | U6 |
| U15 | doctor | `doctor.rs`, `task_pod.rs`, `probe_pod.*` | U6, U14 |
| U16 | Documentation | `docs/...` | U1-U15 |
| U17 | kind acceptance script | `tests/kind/task-egress.sh` | U6, U8, U9, U10, U14 |

### U1. Entry type and matcher

- **Goal:** one type for allowlist entries with parsing, validation and matching (KTD7).
- **Requirements:** R2, R3, R7.
- **Dependencies:** none.
- **Files:** create `crates/narsor-model/src/domain/task_egress.rs` (with `#[cfg(test)]` tests); modify `crates/narsor-model/src/domain/mod.rs`.
- **Approach:**
  1. `EgressEntry` (serde, `deny_unknown_fields`): `Host { host, ports }` or `Cidr { cidr, ports }`; `effective_ports()` gives `[443]` for a host without ports.
  2. `EgressEntry::problems()` returns English messages; used by sets (U2) and the API (U3).
  3. `Allowlist` built from entries: `allows_name(name, port)`, `allows_cidr(ip, port)`, `listed_ports(name)`. Wildcard `*.a.b` matches exactly one extra label.
  4. `parse_shorthand("host:22,2222")` / `"10.0.0.0/8:5432"` for the CLI.
  5. The blocked-attempt record rules and the safe form of KTD12 (`EgressAttemptRecord::problems()`, `safe_target()`), shared by U4 and U8.
- **Patterns to follow:** validation style of `SetFile::problems()` in `catalog_set.rs`.
- **Test scenarios** (`task_egress.rs` tests; this seam catches matching and validation bugs, not network behaviour):
  - Covers AE3. `a_wildcard_matches_exactly_one_label`: table — `*.registry.example.org` allows `npm.registry.example.org`, refuses `registry.example.org` and `a.b.registry.example.org`.
  - `a_host_without_ports_allows_only_443`: `api.example.com` allows port 443, refuses 80 and 22.
  - Covers AE4. `listed_ports_replace_the_default`: `git.internal.example` with `[22]` allows 22, refuses 443 and 2222.
  - `invalid_entries_are_named_in_the_problem`: table — CIDR without ports, IPv6 CIDR, port 0 and 70000, `*.*.x`, `a..b`, 17 ports; each gives one message naming the entry.
  - `host_names_are_normalised_to_lower_case_and_punycode`: `API.Example.com` and `bücher.example` are accepted and stored as `api.example.com` and `xn--bcher-kva.example`.
  - `a_cidr_entry_allows_only_its_ports_inside_the_range`: `10.2.0.0/16` `[5432]` allows `10.2.3.4:5432`, refuses `10.3.0.1:5432` and `10.2.3.4:22`.
  - `shorthand_and_object_forms_give_the_same_entry`.
  - `an_unsafe_target_is_written_in_a_form_the_record_rules_accept` — `_sip._tcp.example.com` and a 300-character name give targets that pass `problems()`.
- **Verification:** the tests pass; no other crate defines its own entry type.

### U2. Set files carry entries

- **Goal:** a set can publish entries that reach the server only through a catalogue approval (KTD8).
- **Requirements:** R5, R6.
- **Dependencies:** U1.
- **Files:** modify `crates/narsor-model/src/domain/catalog_set.rs` (`SetFile`, `problems()`); `crates/narsor-catalog-client/src/sets/store.rs` (`SetMeta`), `sets/sync.rs`; `crates/narsor-server/src/catalogue/validate.rs` (`Check::origin`); `crates/narsor-engine/src/catalogue.rs` (read entries per set from the snapshot); the catalogue manifest `content_of` if it lists set content. Tests: `catalog_set.rs` tests, `tests/integration/catalog_sets.rs`, `tests/integration/catalogue_validation.rs`.
- **Approach:** optional `egress: Vec<EgressEntry>` in `SetFile` and `SetMeta` (`#[serde(default, skip_serializing_if = "Vec::is_empty")]`, so old `set.json` files read unchanged); the snapshot exposes `set_egress_entries() -> Vec<(prefix, EgressEntry)>`.
- **Patterns to follow:** how `SetMeta` already carries set data into `set.json`; `CatalogSource::Set(prefix)` problems.
- **Test scenarios:**
  - `catalog_set.rs`: `a_set_file_with_an_invalid_egress_entry_has_a_problem` — a set with `{cidr: "10.0.0.0/8"}` (no ports) gives one problem naming the entry.
  - Covers AE8. `tests/integration/catalog_sets.rs`: `egress_entries_of_a_set_reach_the_catalogue_only_after_approval` — sync a set `team` with `pypi.org`; before approval the active snapshot has no entry; after approval it has `("team", pypi.org)`.
  - `tests/integration/catalogue_validation.rs`: `a_catalogue_with_a_broken_set_egress_entry_is_refused` — a hand-made `set.json` with port 0 gives `CatalogueError::Invalid` with the set prefix.
- **Verification:** an existing set without `egress` syncs and validates as before.

### U3. Settings store and owner API

- **Goal:** the user reads and changes on/off and own entries; required is enforced (KTD6, KTD9).
- **Requirements:** R1, R4, R6, R7, R8, R9, R10, R12, R29 (server side), R30 (server side).
- **Dependencies:** U1, U2.
- **Files:**
  - create `crates/narsor-store/src/task_egress.rs` (versioned JSON envelope; `ServerStatePaths::task_egress_file()` in `paths.rs` with the layout doc);
  - modify `crates/narsor-shared/src/config/settings.rs` and `resolve.rs` (`server.task_egress.required`), `crates/narsor-server/src/settings.rs`, `runtime.rs`;
  - protocol types in `crates/narsor-protocol/src/controller/task_egress.rs` (`TaskEgressView`, `SetTaskEgressRequest`, `EgressAppliesTo`);
  - engine methods in `crates/narsor-engine/src/controller_protocol/service/task_egress.rs` (view, update, effective allowlist = own ∪ set entries, revision digest);
  - routes in `crates/narsor-server/src/controller_protocol/http.rs` (`owner_routes`);
  - client methods in `crates/narsor-api-client/src/api/client.rs`;
  - gateway `WRITES` in `crates/narsor-web/src/gateway.rs`;
  - tests: `crates/narsor-server/src/controller_protocol/task_egress_http.rs` (test module), `tests/integration/task_egress_settings.rs`, `tests/integration/server_listeners.rs`, `crates/narsor-web/src/gateway.rs` tests.
- **Approach:** a missing file reads as `enabled: true`, no entries (R8, R7). `effective_enabled = required || enabled`. Writes go under an async mutex with a revision watch (the `agent_harness` pattern), so U5 sees changes at once. `applies_to` comes from the last heartbeat `ImageCapability`. Set entries are never in `own_entries`; a PUT cannot change them.
- **Patterns to follow:** `/settings/agent-harness` end to end; `ProtocolError` mapping in `http.rs`.
- **Test scenarios:**
  - Covers AE6. `task_egress_http.rs`: `only_the_owner_login_changes_the_task_egress_settings` — PUT with a runner, reader, controller, observer-run and observer-worker credential gives 401; the same PUT with the owner token gives 200 and a new revision.
  - Covers AE7. `task_egress_http.rs`: `a_required_filter_cannot_be_turned_off` — with `server.task_egress.required: true`, PUT `enabled: false` gives 409 `task_egress_required` and the view still says `effective_enabled: true, required: true`.
  - `task_egress_http.rs`: `an_invalid_entry_is_refused_and_named` — PUT with `*.*.x` gives 400 `invalid_egress_entry`; the stored list is unchanged.
  - `task_egress_http.rs`: `a_stale_revision_is_refused` — two PUTs with the same revision; the second gives 409 `revision_conflict`.
  - Covers AE8. `tests/integration/task_egress_settings.rs`: `the_view_shows_own_and_set_entries_apart` — own `api.example.com` plus approved set `team` with `pypi.org`; the view has one own entry and one set entry `{set: "team"}`.
  - `tests/integration/task_egress_settings.rs`: `an_instance_without_settings_has_the_filter_on_and_an_empty_list` (R8 after upgrade).
  - `tests/integration/task_egress_settings.rs`: `the_view_says_local_when_the_controller_runs_tasks_locally` — heartbeat with `ImageCapability::None` gives `applies_to: local`; `Registry` gives `kubernetes`.
  - Rows in `server_listeners.rs` `each_listener_serves_only_its_own_routes` and in the gateway test `only_the_routes_of_the_interface_are_proxied`.
- **Verification:** all owner routes refuse non-owner credentials; required holds.

### U4. Filter credential and blocked attempts

- **Goal:** the filter adds attempts for its own task only; the owner reads them merged (KTD10, KTD11, KTD12).
- **Requirements:** R23, R24, R25, R26 and R27 (server side), R28.
- **Dependencies:** U3.
- **Files:**
  - modify `crates/narsor-engine/src/controller_protocol/credentials.rs` (prefix `nsf`, `EgressReporterIdentity`, issue with the runner and reader sessions, revoke with them);
  - modify `service/runner_channel/sessions.rs` (credential responses carry `egress` when effective on);
  - protocol: `crates/narsor-protocol/src/controller/task_egress.rs` (`EgressAttemptReport`, `EgressAttemptRecord`, `EgressAttemptsView`), the runner/reader credential response types;
  - create `crates/narsor-store/src/task_egress_attempts.rs` (merge, prune, caps) and `paths.rs` entry;
  - create `crates/narsor-server/src/controller_protocol/egress_filter_http.rs` (gate `require_egress_reporter`, route `POST /egress-filter/v1/attempts`, tests); wire it in `api/routes.rs` (`internal_router`, `public_router`);
  - owner read route in `http.rs`; client method in `narsor-api-client`;
  - tests also in `crates/narsor-server/src/controller_protocol/runner_http/route_invariant.rs` and `tests/integration/server_listeners.rs`.
- **Approach:** the handler takes the task from the identity only. Records are validated with the shared rules from U1 without echoing their text (target length ≤ 253, host-name characters, the `~` safe form or an IPv4 address, port 1-65535, count 1-10000, ≤ 100 records). Allowed connections have no route at all (R28).
- **Patterns to follow:** `harness_usage.rs` (validate, prune on read and write); `observer_http.rs` gate tests.
- **Test scenarios:**
  - Covers AE10. `task_egress_attempts.rs`: `three_attempts_to_one_blocked_host_are_one_record_with_count_three` — three reports of `(task T, other.example.com, 443, TLS)` at t1<t2<t3 give one record, count 3, first t1, last t3.
  - `task_egress_attempts.rs`: `records_older_than_seven_days_are_pruned_and_caps_drop_the_oldest` — a record with `last_at` 8 days ago is gone after the next read; the 201st record of one task drops the oldest.
  - `egress_filter_http.rs`: `a_filter_credential_adds_attempts_only_to_its_own_task` — the `nsf` credential of task A posts; records appear under A; no request shape adds to B.
  - `egress_filter_http.rs`: `a_filter_credential_opens_no_other_route` — with the `nsf` credential, `GET /control/v1/task-egress/attempts`, `PUT /control/v1/task-egress`, and every `/runner/v1/*` route give 401.
  - `egress_filter_http.rs`: `a_credential_of_a_replaced_incarnation_is_refused` — after a new incarnation, the old `nsf` credential gives 401.
  - `egress_filter_http.rs`: `a_report_with_an_invalid_record_is_refused_without_echoing_it`.
  - `sessions.rs` tests: `the_credential_response_carries_a_filter_credential_only_when_the_filter_is_on` — enabled gives `egress: Some`, disabled gives `None`, disabled but required gives `Some` (AE11 server side).
  - Row in `route_invariant.rs` `no_runner_route_changes_the_launch_definition_the_catalogue_or_another_task` for the new route.
- **Verification:** the route-invariant and listener tests pass with the new rows.

### U5. Controller fetch and allowlist ConfigMap

- **Goal:** the controller keeps `narsor-task-egress-allowlist` equal to the server's effective allowlist (KTD5).
- **Requirements:** R1, R11, R13.
- **Dependencies:** U3, U4.
- **Files:**
  - modify `crates/narsor-protocol/src/controller/enrollment.rs` (`HeartbeatResponse.task_egress: Option<EgressRevision>`);
  - server: `GET /controller/v1/task-egress` in `controller_routes` (`http.rs`), returning `ControllerTaskEgress { entries, revision }` (effective list, set entries flattened);
  - `crates/narsor-controller-client/src/client.rs` (`task_egress()`);
  - `crates/narsor-controller-runtime/src/controller.rs` (on a changed revision: fetch, then `Backend::keep_task_egress`), `backend.rs` (default no-op for local backends);
  - create `crates/narsor-controller/src/kubernetes/task_egress.rs` (write the ConfigMap with the server endpoint from `control_plane_url`);
  - RBAC: `deploy/kubernetes/controller-rbac.yaml`, `deploy/helm/narsor-instance/templates/rbac-controller.yaml`;
  - tests: `tests/integration/kubernetes_adapter.rs`, `tests/integration/deploy_manifests.rs`, controller-runtime tests next to the catalogue-change tests.
- **Approach:** create the ConfigMap if absent, else `update` when the revision differs. The controller also ensures it exists before it creates a Pod with the filter (a missing projected ConfigMap blocks the Pod start). A failed write is retried on the next heartbeat and logged.
- **Patterns to follow:** the catalogue revision in `HeartbeatResponse` and `keep_component_copies`.
- **Test scenarios:**
  - Covers AE9 (controller part). `kubernetes_adapter.rs`: `a_new_allowlist_revision_updates_the_one_allowlist_config_map` — MockCluster gets create for the first revision and update for the second, same name, new content with the server endpoint.
  - controller-runtime: `the_controller_fetches_the_allowlist_only_when_its_revision_changes`.
  - `deploy_manifests.rs`: `the_controller_may_update_only_the_allowlist_config_map` — the Role has `get/update/patch` on configmaps with `resourceNames: [narsor-task-egress-allowlist]` and no unrestricted `update`.
- **Verification:** local backends compile with the no-op and write nothing.

### U6. Pod manifest

- **Goal:** workload and reader Pods carry `egress-init` and `egress-filter` exactly when the launch carries a filter credential (KTD1, KTD3, KTD11, KTD13, KTD14).
- **Requirements:** R11, R13, R14, R15, R16, R31 (controller part).
- **Dependencies:** U5, U7 (container command shape).
- **Files:**
  - modify `crates/narsor-controller/src/kubernetes/manifest.rs` (`pod`, `reader_pod`, a per-container security builder, `launch_secret_of` with the second key and per-container `items`, `plan` image checks);
  - `crates/narsor-controller/src/kubernetes/mod.rs` (`start_problem` reads `egress-init` and `egress-filter` statuses);
  - `crates/narsor-controller-runtime/src/backend.rs` (`WorkloadLaunch` carries the optional filter credential);
  - `crates/narsor-controller/src/controller.rs` (`NARSOR_EGRESS_INIT_IMAGE`, `NARSOR_EGRESS_FILTER_IMAGE`);
  - `crates/narsor-shared/src/kubernetes_backend.rs` (`egress_filter_resources`, UID checks);
  - chart: `deploy/helm/narsor-instance/values.yaml` (`images.egressInit`, `images.egressFilter`, `backend.egressFilterResources`), `templates/controller.yaml`, `templates/_helpers.tpl`;
  - tests: `tests/integration/kubernetes_adapter.rs`, `kubernetes_backend.rs` tests, `tests/integration/deploy_manifests.rs`.
- **Approach:** `egress-init` first, `egress-filter` second (native sidecar), then `runtime-bundle` and tools. `egress-filter`: `runAsUser: 65532`, `drop: [ALL]`, read-only root file system, mounts only the allowlist ConfigMap and the reporter key. The `runner` container mounts neither (R13). Env of the filter: task id, control-plane URL, filter UID, task UID.
- **Patterns to follow:** `NARSOR_RUNTIME_BUNDLE` path; `reader_resources`.
- **Test scenarios** (`kubernetes_adapter.rs`):
  - `a_pod_with_the_filter_has_egress_init_then_the_sidecar_then_the_runtime_bundle` — init container order and `restartPolicy: Always` on the sidecar; replaces the count in `the_pod_has_one_runner_one_init_container_and_separate_volumes` (updated to count by name).
  - Covers AE11. `a_launch_without_a_filter_credential_has_no_filter_containers` — for workload and reader.
  - `only_egress_init_adds_a_capability` — extends `generated_pods_meet_the_cluster_contract_for_task_pods`: every container drops ALL; only `egress-init` adds `[NET_ADMIN]` and runs as UID 0; the runner keeps `runAsNonRoot`, UID 1000.
  - `the_task_container_gets_no_allowlist_and_no_filter_credential` — the runner's volume mounts exclude the allowlist ConfigMap and the reporter key.
  - `the_reader_pod_carries_the_filter_too`.
  - `a_filter_image_without_a_digest_or_a_missing_image_refuses_the_launch` — table: no env value, tag-only value; the problem names the value.
  - `kubernetes_backend.rs`: `the_filter_uid_is_refused_as_the_task_uid` and `egress_filter_resources_default_and_parse`.
- **Verification:** existing manifest tests pass after updates that only follow the new container list.

### U7. Filter policy core

- **Goal:** a pure decision function for one attempt (KTD4).
- **Requirements:** R17, R18, R19, R20, R21, R22.
- **Dependencies:** U1.
- **Files:** create `crates/narsor-egress-filter/Cargo.toml`, `src/lib.rs`, `src/policy.rs` (with tests), `src/resolved.rs`; add the crate to the workspace `Cargo.toml`.
- **Approach:** `decide(attempt, allowlist, resolved, now) -> Decision`. The implicit server entry is part of `Allowlist` built from the file. `ResolvedTable` records `(ip → host, ports, expires)`.
- **Patterns to follow:** crate layout of `crates/narsor-observer-worker`.
- **Test scenarios** (`policy.rs` tests; catches decision bugs, not socket handling):
  - Covers AE1. `a_listed_name_is_answered_and_an_unlisted_name_is_blocked_by_dns` — `Dns{api.example-model.com}` allows; `Dns{other.example.com}` gives `Block{Dns}`.
  - Covers AE2. `an_allowed_sni_connects_to_the_resolved_name_not_to_the_original_ip` — `Tls{sni: api.example-model.com, port 443}` with original IP `203.0.113.9` gives `Allow{target: Name(api.example-model.com, 443)}`.
  - `an_unlisted_host_header_is_blocked_as_http`.
  - Covers AE4. `tcp_is_allowed_only_to_a_resolved_ip_of_a_listed_host_with_that_port` — after resolving `git.internal.example` to `10.1.1.1`, `Tcp{10.1.1.1:22}` allows, `Tcp{10.1.1.1:2222}` gives `Block{Tcp}`, `Tcp{10.9.9.9:22}` gives `Block{Tcp}`; after expiry, `Tcp{10.1.1.1:22}` is blocked.
  - `a_cidr_entry_allows_its_range_whatever_the_content`.
  - `the_narsor_server_is_always_reachable` — with an empty list and a server URL `http://narsor-server.ns.svc:8081`, `Http{narsor-server.ns.svc:8081}` and `Dns{narsor-server.ns.svc}` allow.
- **Verification:** `policy.rs` has no I/O and no tokio dependency.

### U8. Filter transparent input, DNS and reporter

- **Goal:** the sidecar process: accepts redirected TCP and DNS, applies U7, splices allowed traffic, reports blocks (KTD4, KTD12).
- **Requirements:** R17, R18, R19, R20, R23, R24.
- **Dependencies:** U7, U4 (report wire types).
- **Files:** create in `crates/narsor-egress-filter/src/`: `transparent.rs` (listener on `127.0.0.1:15001`, `SO_ORIGINAL_DST`, peek, splice), `tls_sni.rs`, `http_host.rs`, `dns.rs` (listener on `127.0.0.1:15053` UDP and TCP, forward to upstream), `allowlist_file.rs` (poll and swap), `report.rs` (coalesce and send), `main.rs` (`run` subcommand); tests next to each module.
- **Approach:** the upstream connect, the original-destination lookup and the report sender are traits, so tests use in-memory streams (`docs/solutions/conventions/test-network-features-through-trait-seams-not-tcp-servers-2026-10-31.md`). Reads of the ClientHello are bounded (16 KiB) with a timeout. An unreadable or invalid allowlist file keeps the last good list and logs; with no good list yet, everything except the server is blocked (fail closed).
- **Test scenarios:**
  - `tls_sni.rs`: `the_sni_is_read_from_a_client_hello_and_garbage_gives_none` — table: a real ClientHello capture, a truncated one, a non-TLS prefix, a ClientHello without SNI.
  - `http_host.rs`: `the_host_header_is_read_case_insensitively_with_its_port`.
  - Covers AE2. `transparent.rs`: `an_allowed_tls_connection_is_sent_to_the_resolved_address` — fake resolver maps the name to `198.51.100.7`; the fake upstream records the connect target `198.51.100.7:443`, not the original IP; the ClientHello bytes arrive unchanged.
  - `transparent.rs`: `a_silent_client_is_judged_as_plain_tcp_after_the_peek_timeout`.
  - Covers AE1. `dns.rs`: `an_unlisted_name_gets_nxdomain_and_a_listed_one_is_forwarded` — A query for `other.example.com` gets NXDOMAIN and one `Dns` report; A for `api.example-model.com` is forwarded and the answer IPs enter the `ResolvedTable`.
  - `dns.rs`: `a_search_expansion_of_the_server_name_is_forwarded` — with search list `ns.svc.cluster.local svc.cluster.local cluster.local`, a query for `narsor-server.ns.svc.cluster.local` is forwarded, answered and not reported; its IP enters the `ResolvedTable` under the server name.
  - `dns.rs`: `expansions_of_unlisted_names_and_aaaa_of_listed_names_are_not_reported`.
  - `transparent.rs`: `the_filter_resolves_a_partly_qualified_name_with_the_search_list` — the fake upstream answers only `narsor-server.ns.svc.cluster.local`; an allowed `Http{narsor-server.ns.svc:8081}` connects to that address.
  - Covers AE9 (filter part). `allowlist_file.rs`: `a_changed_file_replaces_the_allowlist_and_a_broken_one_keeps_the_last_good`.
  - Covers AE10 (filter part). `report.rs`: `repeated_blocks_are_sent_as_one_record_with_a_count` — three blocks give one record with count 3 in the next batch; a failed send (network error) keeps it for the next one.
  - `report.rs`: `a_bad_record_does_not_stop_later_reports` — a block of `_sip._tcp.example.com` and a count above 10000 are sent in a form the record rules accept; a 400 answer drops that batch, and the next batch is delivered.
- **Verification:** `cargo test -p narsor-egress-filter` passes with no network access.

### U9. egress-init ruleset

- **Goal:** `narsor-egress-filter init` renders and applies the nftables ruleset, then exits (KTD3).
- **Requirements:** R15, R16.
- **Dependencies:** U7 (crate).
- **Files:** create `crates/narsor-egress-filter/src/nft.rs` (render, with tests), `src/init.rs` (apply through `nft -f -`, exit code and message).
- **Approach:** rendering is a pure function of `(filter_uid, tcp_port, dns_port)`. `init` fails with a clear English message when `nft` fails (Risk K4).
- **Test scenarios** (`nft.rs`; catches rule mistakes, not kernel behaviour, which U17 covers):
  - Covers AE5. `the_ruleset_drops_all_non_loopback_output_and_all_ipv6_for_the_task` — the rendered text has an `ip` filter drop of every packet not leaving through `lo` from UIDs other than the filter UID, and an `ip6` drop for all non-loopback output.
  - `the_ruleset_redirects_dns_before_tcp_except_for_the_filter_uid` — redirect rules carry `meta skuid != 65532`; the port-53 redirect to 15053 comes before the TCP redirect to 15001; loopback is exempt from the TCP redirect.
- **Verification:** the rendered ruleset passes `nft -c -f` in U17.

### U10. Release images

- **Goal:** the release builds, pins and attests `narsor-egress-init` and `narsor-egress-filter`; `narsor-admin` passes them to the chart (KTD13).
- **Requirements:** R14.
- **Dependencies:** U8, U9.
- **Files:** `dist/images/Dockerfile` (two targets), `dist/images/build.sh`, `dist/images/images-json.sh`, `dist/images/test-images-json.sh`, `dist/images/test-images.sh`, `dist/package-linux.sh` (musl list), `.github/workflows/release.yml` (build, attest, verify), `crates/narsor-admin/src/images.rs`, `crates/narsor-admin/src/values.rs`.
- **Execution note:** mostly packaging; prove it with the image scripts and a local `build.sh` run rather than unit tests, plus the `images.rs` tests.
- **Test scenarios:**
  - `images.rs`: `images_json_with_the_egress_images_fills_the_chart_values` — `images.egressInit` and `images.egressFilter` get the digest references.
  - `images.rs`: `an_images_json_without_egress_images_is_refused_for_this_release` (the release always ships them).
  - `dist/images/test-images-json.sh`: the components list includes both images.
- **Verification:** `build.sh --push` prints both images with digests.

### U11. CLI

- **Goal:** `narsor-cli egress` and the task view show and change the settings (R29, R30).
- **Requirements:** R26, R27, R29, R30, R35 (commands).
- **Dependencies:** U3, U4.
- **Files:** create `src/cli/egress.rs`, `src/cli/egress_text.rs`; modify `src/cli/mod.rs` (`Command::Egress`), `src/cli/task_text.rs` (section "Blocked egress"); tests `tests/integration/cli_task_egress.rs`, `tests/integration/cli_english_sweep.rs`.
- **Approach:** subcommands `status`, `on`, `off`, `add <entry>...`, `remove <entry>...`, `attempts [--task <id>]`, each with `--json`. `add`/`remove` read, change and write with the revision, and retry once on `revision_conflict`. Set entries print as `team: pypi.org:443` with "(from set, read-only)"; `remove` of a set entry says it belongs to set `team`. With `applies_to: local`, every subcommand prints "The egress filter applies only to tasks on Kubernetes." Text is cleaned with `without_unsafe_chars`.
- **Patterns to follow:** `queue` (trait `QueueApi`, `queue_text.rs`, `tests/integration/cli_queue.rs`); `harness default` for `--json`.
- **Test scenarios** (`cli_task_egress.rs`, through a fake API trait):
  - Covers AE7. `off_is_refused_when_the_filter_is_required` — the fake returns 409 `task_egress_required`; the command exits non-zero with "The platform administrator requires the egress filter for this instance."
  - Covers AE8. `status_shows_set_entries_read_only_with_their_prefix`.
  - `add_and_remove_change_only_own_entries` — the PUT body has the new own list and the read revision.
  - Covers AE10. `attempts_show_one_line_per_record_with_its_task_and_count`.
  - `a_local_controller_is_told_the_filter_applies_only_to_kubernetes`.
  - New strings join `cli_english_sweep.rs`.
- **Verification:** `narsor-cli egress --help` lists the subcommands.

### U12. TUI

- **Goal:** a task egress view and a blocked-attempts section in the task Info tab (R26, R27, R29, R30).
- **Requirements:** R26, R27, R29, R30.
- **Dependencies:** U3, U4.
- **Files:** create `src/tui/task_app/egress.rs`; modify `src/tui/task_app/mod.rs` (`View::Egress`, key binding), `src/tui/task_app/background.rs` (`OpeningRead::Egress`), `src/tui/task_app/tabs/info.rs`; tests in the same modules.
- **Approach:** list of own entries (add `a`, remove `d` with y/n) and set entries (dimmed, prefix, not removable); `o` toggles on/off, shown as "required" and not toggleable when required; an attempts list below. Reads are keyed background jobs.
- **Patterns to follow:** `src/tui/task_app/repositories.rs` (list, add, remove, confirm); `harness.rs` (setting); `docs/solutions/conventions/tui-content-never-touches-a-frame-2026-12-26.md`, `docs/solutions/design-patterns/tui-reads-as-keyed-background-jobs-with-loading-marker-2026-10-22.md`, `docs/solutions/design-patterns/tui-modal-confirmation-keyboard-contract.md`, `docs/solutions/ui-bugs/tui-confirmation-popup-closed-by-background-refresh-2026-10-26.md`.
- **Test scenarios:**
  - `egress.rs`: `a_set_entry_cannot_be_removed_and_shows_its_prefix`.
  - `egress.rs`: `the_toggle_is_disabled_and_labelled_required_when_required`.
  - `egress.rs`: `a_local_controller_shows_the_kubernetes_only_notice`.
  - Covers AE10. `tabs/info.rs`: `the_info_tab_lists_blocked_attempts_of_the_task_with_their_count`.
- **Verification:** the view renders in 80 columns without overflow (existing width tests).

### U13. Web

- **Goal:** a task egress page and a blocked-attempts block in the task info tab (R26, R27, R29, R30).
- **Requirements:** R26, R27, R29, R30.
- **Dependencies:** U3, U4.
- **Files:** create `crates/narsor-web/ui/js/ui/egress.js`; modify `crates/narsor-web/ui/js/api.js`, `crates/narsor-web/ui/js/store.js` (route), `crates/narsor-web/ui/js/ui/tabs/info.js`, navigation in `crates/narsor-web/ui/js/ui/header.js` or `app.js`; tests `crates/narsor-web/ui-tests/egress.test.mjs`, `tests/integration/web_ui.rs` (asset served).
- **Approach:** mirror `settings.js` (`Page`, `Dialog`) for own entries and the toggle; set entries read-only like `sets.js`; `applies_to: local` shows the notice.
- **Test scenarios** (`egress.test.mjs`):
  - `set entries render without a remove button and with their prefix` (AE8).
  - `the toggle is disabled with "required" when required` (AE7).
  - `adding an entry sends the new own list with the read revision`.
  - `the task info tab shows one row per blocked record with its count` (AE10).
- **Verification:** `node --test` passes for `ui-tests`.

### U14. Admission rules and chart

- **Goal:** the rancher-kyverno profile enforces R32; the chart renders the required flag; the vanilla example still admits task Pods (KTD9, KTD15).
- **Requirements:** R10, R32.
- **Dependencies:** U6.
- **Files:**
  - `deploy/site-profiles/rancher-kyverno/manifests/kyverno-policy.yaml` (three rules; component-files rules allow the allowlist ConfigMap);
  - `deploy/site-profiles/rancher-kyverno/admin.yaml` (placeholder note, lower values if A12 requires);
  - create `deploy/site-profiles/rancher-kyverno/tests/kyverno-test.yaml` and resources (Kyverno CLI test, run by hand);
  - `deploy/site-profiles/README.md`;
  - chart: `deploy/helm/narsor-instance/values.yaml` (`taskEgress.required`), create `templates/task-egress.yaml` (ConfigMap `narsor-task-egress`), `_helpers.tpl` (server setting);
  - `tests/kind/policies/narsor-admission.yaml`;
  - tests: `tests/integration/deploy_manifests.rs`.
- **Test scenarios:**
  - `deploy_manifests.rs`: `the_chart_renders_the_required_flag_for_the_server_and_for_kyverno` — `taskEgress.required: true` gives `server.task_egress.required: true` and ConfigMap `narsor-task-egress` with `required: "true"` and the `initImage`.
  - `deploy_manifests.rs`: `the_rancher_policy_has_the_three_egress_rules` — rule names present, the site-object rule names the three objects.
  - Kyverno CLI (`kyverno-test.yaml`), Covers AE7: a controller Pod with `NET_ADMIN` in `runner` fails; a Pod with `egress-init` of another digest fails; a Pod without the filter fails when required and passes when not; a DELETE of `narsor-site-task-egress` by the owner user fails and by a listed administrator passes.
- **Verification:** `cargo test` passes; the Kyverno CLI test passes where the CLI is available (U17 records the result).

### U15. doctor

- **Goal:** three new outcomes and the sidecar in `quota-fits-task` (KTD14, KTD16).
- **Requirements:** R31, R33.
- **Dependencies:** U6, U14.
- **Files:** `crates/narsor-admin/src/commands/doctor.rs` (`OutcomeId`, `ALL`, `name()`, the checks, `task_demand`, LimitRange check), `crates/narsor-admin/src/task_pod.rs` (filter containers, variants), `crates/narsor-admin/src/probe_pod.rs`, `crates/narsor-admin/src/probe_pod.sh`, `crates/narsor-admin/src/cluster/cli.rs` (dry-run delete as a subject), `crates/narsor-admin/src/cluster/fake.rs`; tests in `crates/narsor-admin/src/commands/tests.rs` and `doctor.rs` tests.
- **Test scenarios:**
  - `tests.rs`: `doctor_finds_net_admin_allowed_in_another_container` — the fake admits a Pod with `NET_ADMIN` in `runner`; `capabilities-only-in-egress-init` is missing with its reason; a fake that refuses it gives delivered.
  - `tests.rs`: `doctor_finds_a_pod_without_the_filter_admitted_when_required` — required instance, fake admits the variant, outcome missing; not-required instance gives "not applicable".
  - `tests.rs`: `doctor_finds_that_the_owner_can_delete_the_site_egress_policy` — fake accepts the impersonated delete dry-run, outcome missing; refused impersonation gives `Unverified`.
  - `tests.rs`: extend `quota_fits_task_follows_the_defaulting_and_the_quota_of_kubernetes` with a row where the quota fits the task but not task plus filter.
  - `probe_pod.rs` tests: the probe script env carries the new variant.
- **Verification:** `doctor` output lists the new outcomes in the order of `ALL`.

### U16. Documentation

- **Goal:** operator and user documentation for the filter, and every old statement about task egress updated (R34, R35, R36), following `docs/dev/writing-docs.md`.
- **Requirements:** R34, R35, R36.
- **Dependencies:** U1-U15.
- **Files:**

| Document | Change |
| --- | --- |
| create `docs/operations/task-egress.md` | The model (one place): what the filter enforces and what it does not (Known limits, A8), the admission rules, the Pod Security exemption, the upgrade behaviour, the kubelet refresh time, resources, chart value, the two ConfigMaps. |
| create `docs/user/task-egress.md` | Turn on/off, write entries (wildcards, ports, CIDR), share through a set, read blocked attempts, in CLI, TUI and web; the Kubernetes-only notice. |
| `docs/README.md` | Index entries for both pages. |
| `docs/operations/cluster-contract.md` | Outcomes table and diagram (three new outcomes); "Task Pods cannot gain host access" (the `egress-init` exception); "Task egress is limited" (filter plus NetworkPolicy); VAP example (egress-init exception, allowlist ConfigMap). |
| `docs/operations/narsor-admin.md` | doctor report table and outcome bullets; `quota-fits-task` counts the sidecar. |
| `docs/operations/instance-chart.md` | Values table (`taskEgress.required`, `images.egressInit`, `images.egressFilter`, `backend.egressFilterResources`); the quota formula; the task egress paragraph (:119-130). |
| `docs/operations/container-images.md` | The two images, the `images.json` example, "five packages" count. |
| `docs/operations/updates.md` | New section: tasks reach only the server until the user fills the list; protocol and stored-data changes; update order and rollback. |
| `docs/operations/observer-worker.md` (:230-235) | The filter does not cover the automation worker. |
| `docs/install/kubernetes.md` (:51, :91, :149-172, :394, :467, :488) | Roles table, the new doctor lines, a step to fill the allowlist, the Pod Security note. |
| `docs/install/README.md` (:194) | Replace "limited only by a NetworkPolicy" with the filter plus NetworkPolicy. |
| `docs/user/catalogue.md` (set file reference, :432-475) | The `egress` key. |
| `docs/user/cli.md`, `docs/user/tui.md`, `docs/user/web.md`, `docs/user/tasks.md` | Short entries and links. |
| `docs/user/kubernetes.md` | Link to the user page. |
| `docs/user/local-docker.md` (:506), `docs/user/automations.md` (:33) | One sentence: the filter applies only to Kubernetes task Pods. |
| `docs/user/configuration.md` | Setting `server.task_egress.required`. |
| `docs/dev/architecture.md` | D94: remove "Narsor enforces neither" for task egress; new decision D116 (task egress filter). |
| `docs/dev/components.md` | The `narsor-egress-filter` crate and its two images. |
| `deploy/site-profiles/README.md` | The platform-administrator placeholder. |

- **Test expectation:** `tests/integration/docs_links.rs` passes; a `grep` for `task-egress-limited`, `narsor-site-task-egress` and "egress" over `README.md docs/` shows no stale statement.
- **Verification:** each behaviour has one owning page; the others link to it.

### U17. kind acceptance script

- **Goal:** prove AE1-AE5, AE7 (Kyverno part where available), AE9 and AE11 on a real cluster, and measure KTD14 resources.
- **Requirements:** R11, R14-R21, R31.
- **Dependencies:** U6, U8, U9, U10, U14.
- **Files:** create `tests/kind/task-egress.sh`; modify `deploy/kind/setup.sh` if it needs a NetworkPolicy-capable CNI note.
- **Execution note:** manual script, like `tests/kind/narsor-admin.sh`; it runs a task Pod with a test image that holds `curl`, `dig`, `ssh`, `nc`.
- **Test scenarios:**
  - AE1: `curl https://<listed>` succeeds; `getent hosts <unlisted>` fails with NXDOMAIN; the server records a `Dns` attempt.
  - AE2: `curl --resolve <listed>:443:<unlisted IP>` reaches the listed host (certificate check passes).
  - AE3: wildcard entries against a cluster-local DNS test zone.
  - AE4: `nc -z <listed> 22` succeeds, port 2222 fails.
  - AE5: `nc -u <ip> 443`, `curl -6` and `ping <external IP>` fail; `getent hosts <listed>` still works (redirected DNS passes the drop).
  - AE9: add an entry while a task Pod runs; measure the time until `curl` succeeds (must be under 2 minutes).
  - AE11: turn the filter off; the next Pod has no `egress-init`/`egress-filter`.
  - `kubectl top` of the filter under a `curl` loop gives the KTD14 numbers.
- **Verification:** the script prints each check with pass/fail; results and measured numbers go into the PR description.

---

## Verification Contract

| Gate | Command or check | Applies to |
| --- | --- | --- |
| Workspace tests (CI) | `cargo test --workspace --locked` | all units |
| Formatting | `cargo fmt --all -- --check` | all Rust units |
| Packaging (CI) | `bash dist/package-linux.sh` (musl static check of the new binary) | U8, U10 |
| Filter crate alone | `cargo test -p narsor-egress-filter` | U7, U8, U9 |
| Web UI tests | `node --test crates/narsor-web/ui-tests` | U13 |
| Image scripts | `dist/images/test-images-json.sh`, `dist/images/test-images.sh` | U10 |
| Docs links | `tests/integration/docs_links.rs` (part of the workspace tests) | U16 |
| Kyverno CLI | `kyverno test deploy/site-profiles/rancher-kyverno/tests` (manual, where the CLI is installed) | U14 |
| Cluster acceptance | `tests/kind/task-egress.sh` (manual, kind with a NetworkPolicy-capable CNI) | U17 |

The acceptance criteria of the scope map to: 1 → U7, U8, U17; 2 → U7, U8, U17; 3 → U1, U17; 4 → U1, U7, U17; 5 → U9, U17; 6 → U3; 7 → U3, U11, U14; 8 → U2, U3, U11-U13; 9 → U5, U8, U17; 10 → U4, U8, U11-U13; 11 → U4, U6, U17; 12 → U15.

## Definition of Done

- Every unit's test scenarios exist and pass; `cargo test --workspace` passes.
- Every R1-R36 is covered by a unit, and AE1-AE11 by a named test or a U17 check.
- No route other than `POST /egress-filter/v1/attempts` accepts the `nsf` credential; no owner route accepts a non-owner credential.
- The task container gets neither the allowlist nor the filter credential (U6 test).
- The documents in U16 are updated, and the stale-statement grep is clean.
- U17 ran at least once; its results and the measured resources are in the PR description, and KTD14 defaults match them.
- No experimental or abandoned code remains in the diff.

## Scope Boundaries (planning)

### Deferred to Follow-Up Work

- VAP parity for the vanilla profile: the "required" rule and protection of the site objects on VAP clusters (A9).
- An explicit-proxy input for the filter (R22 keeps the core ready).
- Reporting of kernel-level drops (other UDP, IPv6) through a separate, capability-free path (A8).
- Updating the stale crate list in `AGENTS.md` (it already omits `narsor-auth`, `narsor-docker` and `narsor-gateway`).

### Considered and not built

- A renew route for the filter credential: the credential can only add bounded, merged records to its own task; revisit if incarnations run for days and tokens must rotate.
- Signing the allowlist file: only the controller can update the ConfigMap (RBAC `resourceNames`) and the namespace owner is already trusted to control their own instance; revisit if a lower-trust writer appears.
