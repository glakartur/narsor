---
title: Secrets Stored Through the Server - Plan
type: feat
date: 2027-01-02
topic: secret-store-through-server
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Secrets Stored Through the Server - Plan

## Goal Capsule

- **Objective:** The owner gives a secret to the instance that their client
  uses, local or on Kubernetes, with one Narsor command. A task that starts
  afterwards gets the value. Nothing is written on the client computer.
- **Means:** `narsor-cli secret set/remove/list` talk to the server's owner
  API. The server sends the value to the store of its backend. On Kubernetes
  the controller writes one key of a namespace Secret.
- **Product authority:** GitHub issue #320 and the scope dialogue with the
  person on 2027-01-02. The catalogue form of #322 is not active scope.
- **Authority order:** Product Contract R-IDs win on behaviour; KTDs win on mechanism within them; a unit overrides neither.
- **Execution profile:** one pull request, on branch `narsor/320-20270102-043237`; Deep plan with 13 units (U1-U13) in dependency order.
- **Stop conditions:** stop and ask when a Kubernetes API behaviour (an empty merge patch, the 403 texts, admission of a PATCH) shows that R9, R10 or R13 cannot hold as written; do not weaken R5 to make a test pass.
- **Who finishes:** `ce-work` implements and verifies locally; a person reviews and merges the PR.
- **Product Contract preservation:** Product Contract unchanged; the two "Deferred to Planning" questions are answered in KTD2 and KTD9.
- **Open blockers:** none.

## Product Contract

### Summary

`narsor-cli secret` always goes to the server that the client uses. The
server stores the value where its backend reads it:
- On Kubernetes, the controller writes a key of `narsor-task-secrets` or
  `narsor-observer-secrets` with a narrow `patch` permission.
- On the local and Docker backends, the value goes to the same token store
  and automations directory as today.

The owner can also remove a value and list which declared secrets have a
value.

### Problem Frame

`narsor-cli secret set` always runs the `narsor-controller` installed next to
it and writes the local state directory
(`src/cli/commands/secret.rs`). With a remote server, the value goes to a
place that the instance never reads, and the command still reports success.
The TUI then says that the secret has no value. On Kubernetes the owner must
know the Secret name and use `kubectl`, because the controller has only
`create` on Secrets (`deploy/kubernetes/controller-rbac.yaml`).

### Actors

- A1. Owner of the instance. Stores, removes and lists secrets.
- A2. Platform administrator. Installs the RBAC and can turn off the
  controller's Secret permission.
- A3. Controller on Kubernetes. Writes keys of the two Secrets.
- A4. Server. Checks the owner and sends the value to the backend's store.

### Key Decisions

- **Kubernetes values stay in the namespace Secrets, and the controller gets
  `patch` on them.** Existing Secrets made with `kubectl`, Vault or External
  Secrets keep working, and no migration is needed. (session-settled:
  user-directed — chosen over a token store on the controller's PVC with
  per-Pod launch Secrets, and over storage on the server: the controller sees
  the values in both Kubernetes options, and this one is smaller and keeps the
  cluster tooling.) Governs R8, R9, R10.
- **The controller can see the values, and the documentation says so.** A
  `patch` response returns the whole Secret, so RBAC cannot make a true
  write-only right. (session-settled: user-approved — the person accepted
  that "no read verb" is the real guarantee.) Governs R11, R19.
- **No encryption by Narsor.** The value must be plain text in the task Pod,
  so a key held by the controller protects nothing that etcd encryption at
  rest does not already protect. (session-settled: user-directed — chosen
  over controller-side encryption.) Governs R19, R20.
- **One path for every instance.** The CLI never writes locally and never
  runs `narsor-controller` for a secret. The local daemon is reached through
  the server, with the usual autostart. (session-settled: user-directed —
  chosen over keeping the direct local call for a local instance.) Governs
  R1, R2, R7.
- **The permission is on by default.** One Helm value, and a marked block in
  the plain manifests, turn it off. (session-settled: user-approved — chosen
  over off by default.) Governs R12, R13.

### Requirements

**Commands**

- R1. `narsor-cli secret set <NAME> --runtime <runner|automation>` reads the
  value from stdin and sends it to the server that the client uses. It
  reports success only after the backend's store has the value.
- R2. `narsor-cli secret remove <NAME> --runtime <runner|automation>` removes
  the value from the same store. Removing a value that does not exist is not
  an error.
- R3. `narsor-cli secret list [--json]` (also bare `narsor-cli secret`) shows,
  for each secret that the active catalogue declares, its runtime, whether it
  has a value, and where the value is kept. It shows names only.
- R4. Only the owner of the instance can set, remove or list secrets. Any
  other caller is refused, and nothing changes.
- R5. The value never appears on a command line, in output, in a log, in an
  event, in a task record, in a controller command that is stored on disk,
  or in an error message. This applies on the client, the server and the
  controller.

**Stores by backend**

- R6. On Kubernetes, `--runtime runner` writes the key `<NAME>` of the task
  Secret (`task_secret` of the backend configuration, `narsor-task-secrets`
  by default). `--runtime automation` writes the key `<NAME>` of
  `narsor-observer-secrets`. The controller creates a missing Secret.
- R7. On the local and Docker backends, `--runtime runner` writes the
  controller's token store, and `--runtime automation` writes the server's
  automations directory (`server.observer.secrets_dir`). These are the same
  places as today, so stored values stay valid. This also holds when the
  server runs on another computer.

**Kubernetes permission**

- R8. The controller's Role gets `patch` on `secrets`, limited by
  `resourceNames` to the task Secret and `narsor-observer-secrets`. It gets
  no `get`, `list`, `watch` or `update` on Secrets. The existing `create`
  stays.
- R9. The controller changes a Secret only with a merge patch that sets or
  removes one key, or with an empty patch for R10. It keeps only the key
  names from the response and discards the values.
- R10. The controller finds the key names for R3 from a `patch` response. It
  does not need a read verb.
- R11. A test or a documented `kubectl auth can-i` check shows that the
  controller cannot `get`, `list` or `watch` a Secret.
- R12. The permission is on by default in `deploy/helm/narsor-instance` and
  in `deploy/kubernetes/controller-rbac.yaml`. One Helm value, and a marked
  block in the plain manifests, turn it off.
- R13. When the Kubernetes API refuses the write (permission off or
  missing), the command refuses and writes nothing. It prints the `kubectl`
  command that stores the key, with the namespace, the Secret name and the
  key, and without the value.
- R14. The site profiles under `deploy/site-profiles/` (for example the
  Kyverno policy) allow the controller's `patch` on the two Secrets, or
  their documentation says what the platform administrator must allow.

**Messages**

- R15. The message for a missing secret names `narsor-cli secret set <NAME>
  --runtime <RUNTIME>` as the next step on every backend. This applies in the
  TUI, the web UI, the CLI, the catalogue approval (`SecretNeed.store`) and
  the automation worker hold.
- R16. A message about a missing secret does not tell a Kubernetes owner to
  use `kubectl`, except in the refusal of R13.

**Effect on tasks**

- R17. A task that starts after `secret set`, or after *Refresh environment*
  and a start, gets the new value. Running Pods are not restarted.

**Documentation**

- R18. `docs/user/cli.md`, `docs/user/kubernetes.md`, `docs/user/catalogue.md`
  ("Secrets"), `docs/user/local-docker.md`, `docs/user/configuration.md`,
  `docs/install/kubernetes.md` and `docs/dev/architecture.md` describe the new
  behaviour, with no old description left.
- R19. A new decision in `docs/dev/architecture.md` changes the rule that the
  controller has no access to Secrets. It records the threat model: the
  platform administrator and the controller can see the values, a task Pod
  sees only the keys it declares, and other namespaces see nothing.
- R20. `docs/install/kubernetes.md` recommends that the platform
  administrator turn on etcd encryption at rest, and explains how to turn the
  Secret permission off.

### Acceptance Examples

- AE1. Covers R1, R6, R17. Given a client configured with a remote server on
  Kubernetes, when the owner pipes a value into `narsor-cli secret set
  gitlab-token --runtime runner`, then `narsor-task-secrets` has the key
  `gitlab-token`, no file appears in the client's state directory, and the
  next task start mounts the value.
- AE2. Covers R1, R7. Given a local instance, when the owner runs the same
  command, then the value is in the local controller's token store, as today.
- AE3. Covers R2, R3. Given a stored key, when the owner runs `secret remove`,
  then the key is gone and `secret list` shows the secret without a value.
- AE4. Covers R4. Given a caller that is not the owner, when it calls set,
  remove or list, then it is refused and nothing changes.
- AE5. Covers R13. Given an instance installed with the permission off, when
  the owner runs `secret set`, then the command exits with an error, nothing
  is written, and the output contains `kubectl -n <namespace> ...` with the
  Secret name and the key.
- AE6. Covers R5. Given a test suite that sets a known marker value, then no
  test output, log line, stored command or error contains the marker.

### Scope Boundaries

- **Out:** a form for secret values in the TUI or the web UI. That is #322,
  which reuses this path.
- **Out:** encryption of values by Narsor (see Key Decisions).
- **Out:** restarting running Pods or the automation worker after a change.
- **Out:** reading a value back through Narsor.
- **Out:** #270 (worker runs start scripts while their secrets are missing)
  and #244.
- **Kept as is:** `narsor-controller local secret set`, as a command of the
  controller for administrators. `narsor-cli` no longer calls it.

### Assumptions

- The value passes through the server in memory only. If the server or the
  controller restarts before the store has the value, the command fails, and
  the owner runs it again.
- The list of declared secrets comes from the active catalogue, with the same
  rules as the approval's secret needs
  (`crates/narsor-catalog-client/src/secrets.rs`).
- The owner API and the controller protocol follow the pattern of the task
  egress allowlist (#316).

### Outstanding Questions

- Resolved in planning: the request and command shapes, and how the CLI
  waits for the controller's result (KTD1, KTD2).
- Resolved in planning: `secret list` also shows keys that are stored but
  not declared, marked as such (KTD9).

---

## Planning Contract

### Key Technical Decisions

- KTD1. **Owner API: three routes in `owner_routes()` behind `require_owner` (R1-R4).** They sit in `crates/narsor-server/src/controller_protocol/http.rs` next to `/control/v1/task-egress`, so no task, runner, reader, controller, observer or egress-filter credential passes (the task egress pattern).
  - `PUT /control/v1/secrets/{runtime}/{name}` with the body `{"value": "..."}` stores one value. It answers `200` with `SecretChangeView { runtime, name, store }` only after the store has the value.
  - `DELETE /control/v1/secrets/{runtime}/{name}` removes it. A missing value is `200` too (R2).
  - `GET /control/v1/secrets` returns `SecretsView { backend, stores: [{runtime, store}], stored: [{runtime, name}], problem }`: the key names that the stores hold, with no value (R3, R10). `problem` is set when a store cannot be read (for example the patch right is off); the names of the other store are still returned.
  - `{runtime}` is `runner` or `automation`; `{name}` must pass `is_reference_name` (`crates/narsor-model`), the rule the local token store and the catalogue already use.
  - The web gateway (`crates/narsor-web/src/gateway.rs` `WRITES`) does not proxy these routes. #322 adds them with its form.
- KTD2. **Server to controller: a memory-only request queue, announced in the commands long-poll (R1, R2, R5).** The server never connects to the controller; the controller always pulls (`docs/dev/architecture.md` D82). So:
  - The engine keeps pending secret requests in memory, for the instance, not for a controller id: whichever controller holds the lease when it reads commands may claim them. A request holds an id, the operation (`Set {runtime, name, value}`, `Remove {runtime, name}` or `List`) and a one-shot channel for the outcome. Nothing of it goes to the task records, the event log, the deliveries cursors or any file.
  - `CommandsResponse` (`crates/narsor-protocol/src/controller/runner/commands.rs`) gains `secret_requests: bool` (serde default `false`). Queuing a request sends the change notification that ends the commands long-poll, and every commands read of the lease holder sets the flag while unclaimed requests wait. An incremental read with no task change answers at once, with no commands and the flag set, only for requests queued since that controller's last read; later reads carry the flag but wait as usual, so a controller that ignores the flag (an old one) does not poll in a loop.
  - On the flag the controller calls `POST /controller/v1/secret-requests/claim`. The response carries the claimed requests, values included; the server marks them claimed and never delivers them again. The controller runs each through its backend and sends `POST /controller/v1/secret-requests/{id}/result` with a `SecretOutcome` that carries no value: `Stored {store}`, `Removed {store}`, `Listed {runner, automation}` (key names, each list with its `store`), `Refused {reason, kubectl}` or `Failed {message}`. The `store` label is built by the controller, because only it knows the configured `task_secret` and its token store path (for example `Secret <namespace>/team-secrets`); the server labels only the automation directory it writes itself.
  - Both controller routes sit in `controller_routes`, behind the controller credential. Only the controller that claimed a request may send its result.
  - The owner request waits for the outcome up to 30 s (`SECRET_REQUEST_TIMEOUT`). Then the request is dropped and the owner gets `504 secret_request_timed_out`. For an unclaimed request the text says that no controller took it, so nothing was stored; for a claimed one it says that the value may or may not be stored and names `narsor-cli secret list`. While no controller holds the lease (an autostarted daemon or a woken instance whose controller has not started yet), the request waits in the queue within the same 30 s; `409 controller_unavailable` comes only when the store cannot be chosen (KTD3).
  - Rejected: the 15-second heartbeat (too slow for a command a person waits on), and a second long-poll loop in the controller (a second connection and a loop that must also honour the lease). A controller older than the server ignores the flag; the owner gets the timeout, whose text names an out-of-date controller as one cause.
- KTD3. **The store is chosen from the backend of the target controller (R6, R7).** The engine reads the backend from the stored `image_capability` of the target controller (`target_controller()` in `service/task_image.rs`: the lease holder, else the one enrolled controller, from its credential record, which survives a restart of the controller), with the mapping of `EgressAppliesTo::of` (`crates/narsor-protocol/src/controller/task_egress.rs`): `Registry` is Kubernetes, `None` and `Docker` are local.
  - Kubernetes, both runtimes: a request to the controller (KTD4).
  - Local or Docker, `runner`: a request to the controller, which writes its own token store. The server never writes that directory (KTD7 of the state layout, `tests/integration/state_ownership.rs`).
  - Local or Docker, `automation`: the server writes `server.observer.secrets_dir` itself, the directory it already prepares (`prepare_automation_secrets` in `crates/narsor-server/src/runtime.rs`) and hands to the worker. The engine service gets that directory in its configuration at server start. `List` on a local backend asks the controller for the runner names and reads the automation names from that directory.
  - No controller has ever reported a capability, or an unknown one: `409 controller_unavailable` at once.
- KTD4. **Kubernetes writes are JSON merge patches on one key (R6, R9, R10).** `KubeClient` (`crates/narsor-controller/src/kubernetes/client.rs`) gains `merge_patch(path, body)`, sent with `Content-Type: application/merge-patch+json`; `KubeTransport::send` gets the content type, and `MockCluster` handles PATCH. A new module `crates/narsor-controller/src/kubernetes/secrets.rs` does the three operations on the Secret of the runtime (`task_secret` of the backend configuration, or `narsor-observer-secrets`):
  - Set: patch `{"data": {"<NAME>": "<base64>"}}`. A `404` creates the Secret: `type: Opaque`, not immutable, no owner reference (a Pod owner would let the garbage collector delete it), the labels of the instance, and the one key. A `409` on that create patches once more.
  - Remove: patch `{"data": {"<NAME>": null}}`. A `404` is success.
  - List: patch `{}`. A `404` gives no names.
  - `KubeTransport` returns the response as a `serde_json::Value`. The secret module reduces it to the key names of `data` at once after each call and drops the `Value`; it never logs, stores or returns it (R9).
- KTD5. **A refused write gives a fixed text and a `kubectl` command, never the API's text (R5, R13).** The secret module maps errors itself and does not use the generic `failure()` of `client.rs`, whose `BackendError` carries the API's message:
  - `403` whose Status says `cannot patch` or `cannot create` (RBAC) gives `Refused { reason: permission, kubectl }`. Another `403` (admission) gives `Refused { reason: admission, kubectl }`. `422` (for example an immutable Secret) gives `Refused { reason: invalid, kubectl }`. The Status text decides only the reason, and is then dropped, because an admission webhook may echo request content.
  - `kubectl` is built in the controller, which knows the namespace (`KubernetesBackend::namespace()`) and the Secret name. For set: `kubectl -n <ns> patch secret <secret> --type merge --patch-file /dev/stdin`, with a line that says stdin holds `{"stringData": {"<NAME>": "<value>"}}`, and `kubectl -n <ns> create secret generic <secret> --from-file=<NAME>=/dev/stdin` for a missing Secret, so the owner keeps the value off the disk and off the command line, as with `narsor-cli secret set`. For remove: `kubectl -n <ns> patch secret <secret> --type json -p '[{"op":"remove","path":"/data/<NAME>"}]'`. The value is never in it. The exact wording is settled in U7, and the test asserts the namespace, the Secret name, the key and the absence of the marker.
  - Other failures (`5xx`, timeouts) give `Failed` with the status code only.
- KTD6. **RBAC: one rule with `patch` by name, on by default (R8, R12).** `deploy/kubernetes/controller-rbac.yaml` and `deploy/helm/narsor-instance/templates/rbac-controller.yaml` add a second `secrets` rule: `verbs: ["patch"]`, `resourceNames: [<task secret>, "narsor-observer-secrets"]`. The `create` rule stays; no other verb is added.
  - Chart: the value `controller.secretWrite` (default `true`) renders the rule; `resourceNames` uses `backend.taskSecret`.
  - Plain manifest: the rule sits between `# BEGIN narsor-secret-write` and `# END narsor-secret-write` marker lines with the default name `narsor-task-secrets`; the comment says to delete the block to turn the right off, and to change the name when `task_secret` is changed.
  - A later change of `task_secret` in `backend.yaml` without a new Role gives a `403`, which KTD5 turns into the `kubectl` command; `docs/install/kubernetes.md` says so.
- KTD7. **The value has one wire type with a redacted `Debug` (R5).** `SecretValue` in `crates/narsor-protocol/src/controller/secrets.rs` wraps the string; `Debug` prints `<redacted>` (the `ObserverWorkerRun` pattern in `observer.rs`); it has no `Display`. Every request type that carries it derives nothing that prints it. The owner `PUT` handler reads the body as bytes and deserialises it itself; any parse error is a fixed `400 invalid_secret_request` with no serde text (serde errors may quote input). Limits: the value is UTF-8, not empty after the one trailing newline is removed (the `value_from_input` rule, now applied by the CLI), and at most 256 KiB.
- KTD8. **The file store rules live once, in `narsor-shared` (R7).** The name check, the atomic write (0700 directory, 0600 file), `value_from_input` (one trailing newline removed) and the new `remove` and `names` move from `SecretStore` (`crates/narsor-controller/src/local/container/secrets.rs`) to `crates/narsor-shared/src/secret_files.rs`. The controller's `SecretStore` keeps `read` and `copy_into` and delegates the rest; the server uses the shared store for the automation directory, and the CLI uses `value_from_input`. `narsor-controller local secret set` keeps working on the same store.
- KTD9. **`secret list` joins the declared secrets (client) with the stored names (server) (R3).** The declared secrets come from the active catalogue version with the approval's rules (`reader_of` and the `is_reference_name` filter in `crates/narsor-catalog-client/src/secrets.rs`), so they are computed where those rules already run: a new `declared_secrets()` in `narsor-catalog-client`, which the CLI calls. The CLI prints one row per declared secret (name, runtime, value yes/no, store, the items that declare it) and then the stored names that no item declares, marked `not declared`, so the owner can remove them. With `problem` set, the value column of that runtime says `unknown` and the problem is printed; the command still exits 0. Moving the rules into the engine was rejected: the approval code reads a staged catalogue checkout that the engine does not have, and #322 can move it later if the web form needs it.
- KTD10. **The next-step text is one function per surface, with no backend branch (R15, R16).** Every missing-secret message ends in `` store it with `narsor-cli secret set <NAME> --runtime <RUNTIME>` `` on every backend: `store()` in `crates/narsor-catalog-client/src/secrets.rs` (used by `SecretNeed.store`, the CLI, the TUI and the web UI, which print it as is), `hold_of_worker` in `crates/narsor-engine/src/controller_protocol/service/automation_worker.rs`, `in_secret()` in `crates/narsor-runner/src/runner/secrets.rs`, and the hints in `crates/narsor-catalog-client/src/owner_folder.rs` and `src/cli/init.rs`. The remote-server suffix ("on the computer of the server") goes, because the command now reaches the server from any computer.

### High-Level Technical Design

Set on Kubernetes (list and remove take the same path with another operation):

```mermaid
sequenceDiagram
  participant CLI as narsor-cli
  participant S as Server (owner API, engine)
  participant C as Controller (lease holder)
  participant K as Kubernetes API
  CLI->>S: PUT /control/v1/secrets/runner/NAME {value}
  S->>S: require_owner, check name and value, queue in memory
  S-->>C: commands long-poll ends, secret_requests = true
  C->>S: POST /controller/v1/secret-requests/claim
  S-->>C: [{id, Set runner NAME value}]
  C->>K: PATCH secrets/narsor-task-secrets (merge, one key)
  alt 404
    C->>K: POST secrets (Opaque, one key)
  end
  K-->>C: Secret (values ignored, key names kept)
  C->>S: POST /controller/v1/secret-requests/{id}/result Stored
  S-->>CLI: 200 {runtime, name, store}
  Note over S,C: 403 gives Refused with the kubectl command, no value. No outcome in 30 s gives 504.
```

Where each operation goes (KTD3):

| Backend of the target controller | `--runtime runner` | `--runtime automation` |
| --- | --- | --- |
| Kubernetes (`Registry`) | controller patches `task_secret` | controller patches `narsor-observer-secrets` |
| Local or Docker (`None`, `Docker`) | controller writes its token store | server writes `server.observer.secrets_dir` |
| No capability ever reported | `409 controller_unavailable` | `409 controller_unavailable` |

Lifecycle of one queued request (memory only):

```mermaid
stateDiagram-v2
  [*] --> Queued: owner PUT/DELETE/GET
  Queued --> Claimed: controller claim
  Queued --> Dropped: 30 s, nothing done
  Claimed --> Answered: controller result
  Claimed --> Dropped: 30 s, outcome unknown (504)
  Answered --> [*]
  Dropped --> [*]
```

### Assumptions

These were open points that the scope left to the planner. No person answered them in this run.

- The owner request waits at most 30 s for the controller. Not taken: a job id with polling by the CLI (more protocol and stored state, for an operation that takes a second).
- A controller learns of requests from a flag in the commands response (KTD2). Not taken: the heartbeat (up to 15 s of delay) and a second long-poll loop (a second connection and a lease check in a second place).
- The maximum value is 256 KiB. Not taken: the 1 MiB limit of a whole Secret, which would let one key fill the task Secret. A certificate chain or a kubeconfig fits in 256 KiB.
- `secret list` shows stored names that no item declares, marked `not declared` (KTD9). Not taken: hiding them, because then the owner cannot find a leftover key to remove.
- The declared secrets are computed on the client by `narsor-catalog-client` (KTD9). Not taken: computing them in the engine, which needs a move of the catalogue facts code.
- `secret set` and `secret remove` take any valid name, declared or not, so the owner can store a value before the approval that declares it. Not taken: refusing undeclared names, which would make the approval's "store it" hint impossible to follow before the approval.
- With the permission off, `secret list` exits 0 with the value column `unknown` and the reason. Only set and remove exit with an error (R13).
- The Helm value is `controller.secretWrite`, and the plain manifest markers are `# BEGIN narsor-secret-write` and `# END narsor-secret-write`.
- No audit event is written for a secret change. A name-only event is not forbidden by R5, but the scope does not ask for it.

### Risks & Dependencies

| Risk | Mitigation |
| --- | --- |
| The API server answers `415` to a merge patch sent as `application/json` | KTD4 sets `application/merge-patch+json`; the `MockCluster` test asserts the header; the kind smoke check (U8) runs a real patch. |
| An empty merge patch is refused or needs `get` on some cluster | U8's kind check runs `secret list` against a real API server. Stop condition if it fails. |
| External Secrets or Vault manage the Secret and overwrite a key that Narsor wrote | `docs/user/kubernetes.md` says to store the value in that tool instead, and that Narsor's write is overwritten at its next sync. |
| The owner changes `task_secret` and the Role still names the old Secret | The refusal prints the `kubectl` command (KTD5); `docs/install/kubernetes.md` says to render the Role again. |
| The server Pod copies `narsor-observer-secrets` only at its start (`files/observer-secrets.sh`) | The worker Pod mounts the Secret itself and the kubelet refreshes it. U3 checks what on Kubernetes reads the server copy; if something does, the docs say it sees the new value after a server restart (restarts are out of scope). |
| A controller older than the server | The owner gets the timeout, whose text names an old controller; `docs/operations/updates.md` says to update the controller with the server. |

### System-Wide Impact

- **Access boundary:** the controller gets a write right on two Secrets, and through the patch response it can see their values (R19). D117 records it.
- **Protocol:** a new field in `CommandsResponse` and two controller routes. Old controllers ignore the field.
- **Stored data:** none new. The stores and their formats stay as they are, so stored values stay valid (R7).
- **Surfaces:** CLI, TUI, web UI, approval and automation hold texts change (R15). The TUI and web UI only print server or client strings, so they change with no code of their own.

### Sources & Research

- Pattern: the task egress allowlist, commit `421f48ae` and `docs/plans/2027-01-01-1335-feat-task-egress-allowlist-plan.md` (owner routes, controller routes, `MockCluster` tests, RBAC by name).
- `docs/solutions/conventions/test-network-features-through-trait-seams-not-tcp-servers-2026-10-31.md`: test the CLI through a fake API trait (`EgressApi` pattern) and the Kubernetes code through `KubeTransport`.
- `docs/solutions/conventions/single-integration-test-crate-and-lean-target-2026-11-01.md`: new integration tests are modules of `tests/integration/`.
- `docs/solutions/design-patterns/offer-and-consumer-must-share-one-predicate-comment-after-loss-2026-11-22.md`: the backend choice of KTD3 is one function used by set, remove and list.
- Current CLI: `src/cli/commands/secret.rs` runs the local `narsor-controller local secret set`.

---

## Implementation Units

### Unit Index

| U-ID | Title | Key files | Depends on |
| --- | --- | --- | --- |
| U1 | Protocol types | `crates/narsor-protocol/src/controller/secrets.rs`, `runner/commands.rs` | - |
| U2 | Shared file store | `crates/narsor-shared/src/secret_files.rs`, controller `secrets.rs` | - |
| U3 | Engine request queue and owner service | `crates/narsor-engine/src/controller_protocol/service/secrets.rs` | U1, U2 |
| U4 | Server routes | `crates/narsor-server/src/controller_protocol/http.rs`, `secrets_http.rs` | U3 |
| U5 | Controller client and runtime | `crates/narsor-controller-client/src/client.rs`, `crates/narsor-controller-runtime/src/controller.rs` | U1, U4 |
| U6 | Local backend | `crates/narsor-controller/src/local*` | U2, U5 |
| U7 | Kubernetes backend | `crates/narsor-controller/src/kubernetes/secrets.rs`, `client.rs` | U5 |
| U8 | RBAC, chart, site profiles, kind check | `deploy/...`, `tests/integration/deploy_manifests.rs` | U7 |
| U9 | Declared secrets in the catalogue client | `crates/narsor-catalog-client/src/secrets.rs` | - |
| U10 | CLI | `src/cli/commands/secret.rs`, `src/cli/mod.rs`, `narsor-api-client` | U4, U9 |
| U11 | Missing-secret messages | catalog-client, engine, runner, CLI texts | U10 |
| U12 | Value leak test | `tests/integration/secret_store.rs` | U3-U7, U10 |
| U13 | Documentation | `docs/...` | U1-U12 |

### U1. Protocol types

- **Goal:** the wire types of the owner API and of the controller requests exist, and the value cannot be printed (KTD1, KTD2, KTD7).
- **Requirements:** R1-R3, R5, R9.
- **Dependencies:** none.
- **Files:**
  - create `crates/narsor-protocol/src/controller/secrets.rs` (`SecretValue`, `SetSecretRequest`, `SecretChangeView`, `SecretsView`, `SecretStoreView`, `SecretRequest`, `SecretOp`, `SecretOutcome`, `SecretRefusal`, error code constants such as `controller_unavailable`, `secret_request_timed_out`, `invalid_secret_request`, `secret_refused`, the size limit);
  - modify `crates/narsor-protocol/src/controller.rs` (module and re-exports);
  - modify `crates/narsor-protocol/src/controller/runner/commands.rs` (`CommandsResponse.secret_requests`);
  - tests in `crates/narsor-protocol/src/controller/tests.rs`.
- **Approach:** `SecretValue` serialises as a plain JSON string; its `Debug` is `<redacted>`; it has no `Display`. `secret_requests` uses `#[serde(default, skip_serializing_if = ...)]`, so old and new peers read each other.
- **Patterns to follow:** `crates/narsor-protocol/src/controller/task_egress.rs`; the redacted `Debug` of `ObserverWorkerRun` in `observer.rs`.
- **Test scenarios:**
  - `tests.rs`: `a_secret_value_never_shows_in_debug_output` - `format!("{:?}")` of a `SecretRequest` with the value `MARKER-1f2e` and of `SetSecretRequest` contains `<redacted>` and not the marker.
  - `tests.rs`: `a_commands_response_without_the_secret_flag_reads_as_no_requests` - JSON of the old shape deserialises with `secret_requests == false`, and a response with `false` serialises without the field.
- **Verification:** the crate compiles for the server, the controller and the CLI; the two tests pass.

### U2. Shared file store

- **Goal:** the server and the local controller use one set of rules to set, remove and list files in a secrets directory (KTD8).
- **Requirements:** R2, R3, R7.
- **Dependencies:** none.
- **Files:**
  - create `crates/narsor-shared/src/secret_files.rs` (name check with `is_reference_name`, atomic write, `remove`, `names`, directory preparation for the automation directory);
  - modify `crates/narsor-shared/src/lib.rs`;
  - modify `crates/narsor-controller/src/local/container/secrets.rs` (delegate; keep `read` and `copy_into`; `narsor-controller local secret set` calls the shared `value_from_input`).
- **Approach:** move the code; keep the directory modes and the "directory of another user is refused" rule. `names` returns only regular files whose names pass the name check, sorted. `remove` of a missing file succeeds.
- **Patterns to follow:** the existing tests in `secrets.rs` (`a_stored_value_reads_back_from_private_files`).
- **Test scenarios:**
  - `secret_files.rs`: `set_remove_and_names_work_on_private_files` - set `a` and `b`, remove `a`, remove `a` again (no error); `names` is `["b"]`; the file mode is 0600 and the directory 0700.
  - `secret_files.rs`: `names_skip_files_that_cannot_be_secret_names` - a file `.tmp-x` and a subdirectory in the directory are not listed.
  - The existing tests in `crates/narsor-controller/src/local/container/secrets.rs` and `tests/integration/secret_store.rs` (`a_configured_directory_gets_the_value_and_keeps_its_mode`, `a_directory_of_another_user_is_refused_by_its_name`) still pass.
- **Verification:** `narsor-controller local secret set` writes the same files as before.

### U3. Engine request queue and owner service

- **Goal:** the engine takes a set, remove or list from the owner, sends it to the right store and answers with the outcome (KTD2, KTD3).
- **Requirements:** R1-R3, R5-R7.
- **Dependencies:** U1, U2.
- **Files:**
  - create `crates/narsor-engine/src/controller_protocol/service/secrets.rs` (queue per controller id, `set_secret`, `remove_secret`, `list_secrets`, `claim_secret_requests`, `finish_secret_request`, the backend choice as one function);
  - modify `crates/narsor-engine/src/controller_protocol/service/runner_channel/controller_commands.rs` (`read_commands` sets `secret_requests` and answers at once when requests wait);
  - modify the `ProtocolService` configuration (the automation secrets directory) and `crates/narsor-server/src/runtime.rs`, which passes the directory it prepares;
  - tests in the same module (`service/secrets.rs` test module).
- **Approach:**
  - The queue is a `Mutex<HashMap<ControllerId, ...>>` with one-shot senders; queuing sends the change notification used by `wait_for_or_until`.
  - A request whose owner call gave up (timeout, client gone) is removed; a later result for it is answered `404` and ignored.
  - The local automation path writes through `secret_files` and answers without the controller.
  - No log line, error or `ProtocolError` includes a `SecretValue`; outcomes are logged by runtime and name only.
  - Check what on Kubernetes reads the server's copy of `narsor-observer-secrets` (Risks) and record the finding in U13.
- **Patterns to follow:** `service/task_egress.rs` (service shape, errors); `wait_for_commands` and `long_poll.rs` (notification and wait).
- **Test scenarios:**
  - `a_set_on_kubernetes_waits_for_the_controller_and_returns_its_outcome` - holder with `Registry`; `set_secret` is pending; a commands read of the holder has `secret_requests: true`; claim returns the request with the value; `finish` with `Stored { store: "Secret ns/team-secrets" }` completes the owner call with that store label.
  - `a_waiting_commands_long_poll_ends_when_a_secret_request_is_queued` - an incremental `wait_for_commands` with `wait_secs: 20` returns within a second after `set_secret` starts, with no commands and the flag set.
  - `a_claimed_request_is_not_delivered_twice` - a second claim returns nothing.
  - `an_automation_secret_on_a_local_backend_is_written_by_the_server` - holder with `Docker`; `set_secret(automation, "tok")` writes the file in the configured directory and queues nothing; `list_secrets` returns it with the runner names from the controller.
  - `a_request_queued_before_a_controller_holds_the_lease_completes_when_one_claims_it` - enrolled Kubernetes controller without a lease; `set_secret` waits; the controller takes the lease 1 s later, claims and finishes; the owner call succeeds.
  - `no_reported_capability_gives_controller_unavailable` - no controller has ever reported a capability; nothing is queued; error code `controller_unavailable`.
  - `a_controller_that_ignores_the_flag_is_not_answered_at_once_twice` - after the first early answer for a request, the next incremental read of the same controller waits for its `wait_secs`.
  - `an_unanswered_request_times_out_and_is_dropped` - with a short test timeout, an unclaimed request gives the timeout error and a later claim returns nothing; both give `secret_request_timed_out`, the unclaimed one with the "nothing was stored" text and the claimed one with the "may or may not be stored" text.
  - `only_the_claiming_controller_may_finish_a_request` - a result from another controller id is refused and the owner call still waits.
- **Verification:** set, remove and list reach the right store for each row of the KTD3 table.

### U4. Server routes

- **Goal:** the owner routes and the two controller routes exist, with the gates and error mapping (KTD1, KTD2, KTD7).
- **Requirements:** R1-R5.
- **Dependencies:** U3.
- **Files:**
  - modify `crates/narsor-server/src/controller_protocol/http.rs` (`owner_routes`: `PUT`/`DELETE /control/v1/secrets/{runtime}/{name}`, `GET /control/v1/secrets`; `controller_routes`: `POST /controller/v1/secret-requests/claim`, `POST /controller/v1/secret-requests/{id}/result`);
  - create `crates/narsor-server/src/controller_protocol/secrets_http.rs` (test module, like `task_egress_http.rs`);
  - modify `tests/integration/server_listeners.rs` (rows for the new routes).
- **Approach:** the `PUT` handler takes the body as bytes, checks the size before parsing, and maps every parse error to `400 invalid_secret_request` without serde text (KTD7). `Refused` maps to `409 secret_refused` with `{code, message, kubectl}`; `Failed` to `502` with its message. The handlers run async (they wait for the controller), not in `blocking`.
- **Patterns to follow:** `put_task_egress` and `get_controller_task_egress` in `http.rs`; the credential matrix of `task_egress_http.rs`.
- **Test scenarios:**
  - Covers AE4. `secrets_http.rs`: `only_the_owner_login_sets_removes_and_lists_secrets` - PUT, DELETE and GET with a runner, reader, controller, observer-run, observer-worker and egress-filter credential give 401; no request is queued and the automation directory stays empty; the same calls with the owner token succeed.
  - `secrets_http.rs`: `a_network_mode_caller_that_is_not_the_owner_is_refused` - OIDC login of another user gives 403 and nothing changes.
  - `secrets_http.rs`: `a_malformed_body_is_refused_without_quoting_it` - body `{"value": 42, "x": "MARKER-1f2e"}` and a body over 256 KiB give 400 `invalid_secret_request`; the response body does not contain the marker.
  - `secrets_http.rs`: `an_invalid_name_or_runtime_is_refused` - `/control/v1/secrets/runner/a%2Fb` and `/control/v1/secrets/other/x` give 400.
  - `secrets_http.rs`: `a_refusal_returns_the_kubectl_command_as_409` - a fake controller answers `Refused`; the owner gets 409 `secret_refused` with the `kubectl` field.
  - `secrets_http.rs`: `the_controller_routes_refuse_the_owner_and_task_credentials` - claim and result with the owner token or a runner credential give 401.
  - Rows in `server_listeners.rs` `each_listener_serves_only_its_own_routes` for the five routes.
- **Verification:** the listener test and the credential matrix pass.

### U5. Controller client and runtime

- **Goal:** a controller that sees the flag claims the requests, runs them through its backend and reports each outcome (KTD2).
- **Requirements:** R1-R3, R5, R17.
- **Dependencies:** U1, U4.
- **Files:**
  - modify `crates/narsor-controller-client/src/client.rs` (`claim_secret_requests`, `send_secret_result`) and `src/controller_runtime.rs` (trait adapter);
  - modify `crates/narsor-controller-runtime/src/backend.rs` (`Backend::secret(op) -> SecretOutcome`, default `Failed` "this controller cannot store secrets");
  - modify `crates/narsor-controller-runtime/src/controller.rs` (after applying a commands response with the flag, and only while it holds the lease, claim and run);
  - modify `crates/narsor-controller-runtime/src/testkit.rs` (fake link and backend support).
- **Approach:** the controller runs requests in claim order, one at a time, and sends each result before the next. A failed result send is logged by id and dropped (the owner gets the timeout). The value is passed to the backend and dropped after the call; no `tracing` field carries it.
- **Patterns to follow:** `keep_task_egress` in `controller.rs` and its test `the_controller_fetches_the_allowlist_only_when_its_revision_changes`.
- **Test scenarios:**
  - `controller.rs` tests: `a_flagged_commands_response_makes_the_controller_claim_and_answer_each_request` - the fake link returns the flag and two requests; the fake backend sees `Set` then `List` in order; the link receives two results with the backend's outcomes.
  - `controller.rs` tests: `a_controller_in_standby_does_not_claim_secret_requests` - without the lease, no claim call.
  - `controller.rs` tests: `a_backend_without_secret_support_answers_failed` - the default backend gives `Failed`, which reaches the link.
- **Verification:** runtime tests pass for both the Kubernetes and local backend builds.

### U6. Local backend

- **Goal:** the local controller sets, removes and lists runner secrets in its token store (R7, AE2).
- **Requirements:** R1-R3, R7.
- **Dependencies:** U2, U5.
- **Files:**
  - modify `crates/narsor-controller/src/local.rs` or the `LocalBackend` module (implement `Backend::secret` with `SecretStore::of(&ControllerStatePaths)`);
  - tests next to the local backend tests in `crates/narsor-controller/src/local/`.
- **Approach:** `Set`/`Remove` of `runner` use the token store; `List` returns the runner names and an empty automation list (the server reads the automation directory, KTD3). An `automation` operation, which the server never sends to a local controller, answers `Failed`. The store is the same for the process and Docker modes.
- **Test scenarios:**
  - Covers AE2. `a_local_controller_stores_removes_and_lists_runner_secrets_in_its_token_store` - `Set runner gh` writes `{state}/narsor-controller-local/secrets/gh`; `List` returns `["gh"]`; `Remove` deletes the file; a second `Remove` is `Removed`.
  - `an_automation_operation_is_not_done_by_the_local_controller` - `Set automation x` gives `Failed` and writes nothing.
- **Verification:** the file layout matches `crates/narsor-shared/src/task_secrets.rs`.

### U7. Kubernetes backend

- **Goal:** the Kubernetes controller sets, removes and lists one key of the two Secrets with merge patches, and turns a refusal into the `kubectl` command (KTD4, KTD5).
- **Requirements:** R5, R6, R9, R10, R13.
- **Dependencies:** U5.
- **Files:**
  - modify `crates/narsor-controller/src/kubernetes/client.rs` (`merge_patch`, content type in `KubeTransport::send` and `HttpTransport::exchange`);
  - create `crates/narsor-controller/src/kubernetes/secrets.rs`;
  - modify `crates/narsor-controller/src/kubernetes/mod.rs` (`Backend::secret`);
  - modify `tests/integration/kubernetes_support/mod.rs` (`MockCluster`: PATCH on `secrets/<name>` for the two names, a switch `refuse_secret_patch` that answers an RBAC 403, a switch for an admission 403, and recording of the content type);
  - tests in `tests/integration/kubernetes_adapter.rs`.
- **Approach:** per KTD4 and KTD5. Check that no `tracing` call in the transport logs a request body at any level; if one does, skip it for Secret paths.
- **Patterns to follow:** `crates/narsor-controller/src/kubernetes/task_egress.rs`; `removal_commands_name_the_namespace_and_the_resource` for the hint text.
- **Test scenarios:**
  - Covers AE1 (controller part). `kubernetes_adapter.rs`: `a_runner_secret_is_one_merge_patch_on_the_task_secret` - `Set runner gitlab-token` sends one PATCH to `secrets/narsor-task-secrets` with `application/merge-patch+json` and a body with only that key; the outcome is `Stored`.
  - `kubernetes_adapter.rs`: `a_missing_secret_is_created_opaque_with_the_one_key` - PATCH answers 404; the controller POSTs a Secret of type `Opaque`, not immutable, with no owner reference and the one key.
  - `kubernetes_adapter.rs`: `an_automation_secret_goes_to_the_observer_secret` - the PATCH goes to `secrets/narsor-observer-secrets`; a configured `task_secret: team-secrets` moves runner writes to `secrets/team-secrets`.
  - Covers AE3 (controller part). `kubernetes_adapter.rs`: `remove_sets_the_key_to_null_and_list_reads_only_names` - remove sends `{"data":{"gitlab-token":null}}`; list sends `{}` against a seeded Secret with keys `a`, `b` and returns `["a","b"]`; a 404 on remove is `Removed` and on list gives no names.
  - Covers AE5 (controller part). `kubernetes_adapter.rs`: `a_refused_patch_gives_the_kubectl_command_without_the_value` - with `refuse_secret_patch`, `Set runner gh` with the value `MARKER-1f2e` gives `Refused { reason: permission }`; `kubectl` contains `kubectl -n <namespace>`, `narsor-task-secrets` and `gh`, and not the marker; no POST follows.
  - `kubernetes_adapter.rs`: `an_admission_refusal_is_reported_without_the_api_text` - an admission 403 whose Status message contains the marker gives `Refused { reason: admission }`, and no outcome field contains the marker.
- **Verification:** `MockCluster` records no GET, LIST or WATCH on `secrets`.

### U8. RBAC, chart, site profiles, kind check

- **Goal:** the controller's Role grants `patch` on the two Secrets by name, on by default and removable, and the site profiles still admit the writes (KTD6).
- **Requirements:** R8, R11, R12, R14.
- **Dependencies:** U7.
- **Files:**
  - modify `deploy/kubernetes/controller-rbac.yaml` (marked block, header comment);
  - modify `deploy/helm/narsor-instance/templates/rbac-controller.yaml` and `values.yaml` (`controller.secretWrite: true`);
  - modify `deploy/site-profiles/rancher-kyverno/manifests/kyverno-policy.yaml` (`controller-creates-only-opaque-secrets`: message and comment say it also covers the patches of the two Secrets; the rule itself already admits a patch of an Opaque Secret);
  - modify `tests/kind/policies/narsor-admission.yaml` (`narsor-launch-secrets` message and comment; keep it equal to the example in `docs/operations/cluster-contract.md`);
  - modify `deploy/kind/smoke-charts.sh` (`auth can-i` checks as the controller account);
  - tests in `tests/integration/deploy_manifests.rs` and `tests/integration/kubernetes_adapter.rs` (`controller_rbac_is_namespaced_and_minimal`).
- **Approach:** keep the verb and name checks of the chart on `yaml_documents`, which always runs (`helm_template` skips when `helm` is not on PATH, as in CI): the templated task Secret entry reads as the `x` stand-in, and the test checks the template text for `.Values.backend.taskSecret`. Use `helm_template` only for the extra `controller.secretWrite: false` and `backend.taskSecret` cases.
- **Test scenarios:**
  - `deploy_manifests.rs`: rewrite `the_controller_can_neither_read_nor_update_a_secret` as `the_controller_may_only_create_secrets_and_patch_the_two_by_name` - in both manifests the `secrets` rules are exactly `create` (no names) and `patch` with `resourceNames` `narsor-task-secrets` and `narsor-observer-secrets`; no rule on `secrets` has `get`, `list`, `watch`, `update`, `delete` or `*` (R11).
  - `deploy_manifests.rs`: `the_secret_patch_rule_goes_with_secret_write_off` - `helm_template` with `controller.secretWrite: false` has only the `create` rule; with `backend.taskSecret: team-secrets` the names are `team-secrets` and `narsor-observer-secrets`.
  - `deploy_manifests.rs`: `the_plain_manifest_marks_the_secret_write_block` - the rule lies between the two marker lines, and deleting the block between the marker lines leaves valid YAML with only the `create` rule.
  - Update `kubernetes_adapter.rs` `controller_rbac_is_namespaced_and_minimal` to the new rule.
  - `deploy/kind/smoke-charts.sh` (manual, kind): `kubectl auth can-i get|list|watch secrets --as system:serviceaccount:<ns>:narsor-controller` answers `no`; `auth can-i patch secrets/narsor-task-secrets` answers `yes`; a `narsor-cli secret set`, `list` and `remove` against the kind instance pass, and the key is in the Secret (AE1, AE3 in a real cluster).
- **Verification:** the Kyverno CLI tests in `deploy/site-profiles/rancher-kyverno/tests` still pass (manual, where the CLI exists).

### U9. Declared secrets in the catalogue client

- **Goal:** the CLI can get the declared secrets of the active catalogue with the approval's rules (KTD9).
- **Requirements:** R3.
- **Dependencies:** none.
- **Files:**
  - modify `crates/narsor-catalog-client/src/secrets.rs` (`declared_secrets(facts, target) -> Vec<DeclaredSecret { name, runtime, items }>`, sharing `reader_of` and the name filter with `needs()`);
  - modify `crates/narsor-catalog-client/src/client.rs` (a public method that loads the active version's facts, as `approve` does, and returns `declared_secrets`; like the approval, it stages the catalogue version in the client's catalogue state, which holds no secret value).
- **Test scenarios:**
  - `secrets.rs` tests: `declared_secrets_follow_the_approval_rules` - a runtime component secret, an automation secret and a repository credential give runner, automation and runner entries with their items; a name that fails `is_reference_name` is left out; with `ImageCapability::None` runner secrets are left out (process mode delivers none).
- **Verification:** `needs()` and `declared_secrets()` use the same `reader_of`; the existing approval tests pass.

### U10. CLI

- **Goal:** `narsor-cli secret set`, `remove` and `list` go to the server that the client uses and never run `narsor-controller` (R1-R3, KTD9).
- **Requirements:** R1-R5, R13.
- **Dependencies:** U4, U9.
- **Files:**
  - modify `src/cli/mod.rs` (`Command::Secret { command: Option<SecretCommand> }`; `Set`, `Remove`, `List { json }`; bare `secret` is `List`; dispatch through `crate::api::connect` like `egress`);
  - rewrite `src/cli/commands/secret.rs` (a `SecretApi` trait implemented by `ApiClient`, as `EgressApi`; read stdin up to the limit plus one byte; `value_from_input`; the terminal prompt; output and errors);
  - move `controller_program` and `CONTROLLER_BINARY`, still used by `src/cli/commands/ssh_host_key.rs` and `src/cli/init.rs`, to a small module of their own;
  - modify `crates/narsor-api-client/src/api/client.rs` (`control_secrets`, `control_set_secret`, `control_remove_secret`, each with a per-request timeout `SECRET_REQUEST_CALL_TIMEOUT` of 40 s, the `OBSERVER_CLAIM_TIMEOUT` pattern, because the default 800 ms local and 10 s remote timeouts end the call before the server's 30 s wait and hide its 504 text);
  - tests: create `tests/integration/cli_secret.rs`; modify `tests/integration/secret_store.rs`, `tests/integration/cli_english_sweep.rs`.
- **Approach:**
  - Set prints `Stored secret '<NAME>' for the tasks|automations in <store>.` and notes that a task gets it at its next start (R17).
  - `409 secret_refused` prints the reason and the `kubectl` field, exits with the failure code, and says nothing was stored.
  - `409 controller_unavailable` and `504` print their texts and exit with the failure code.
  - `list --json` prints `{declared: [...], undeclared: [...], problems: [...]}` through `task_text::safe_json_output`.
  - The value is never in an argument, an error or the output.
- **Patterns to follow:** `src/cli/egress.rs` (`operate`, `with_wake_notice`, `remote::failure`); the tests in `tests/integration/cli_task_egress.rs`.
- **Test scenarios:**
  - Covers AE1 (client part). `cli_secret.rs`: `set_sends_stdin_to_the_server_and_writes_no_file` - with a fake `SecretApi` and a temporary state directory, `set gitlab-token --runtime runner` with stdin `v\n` sends the value `v` once; no file appears below the client's state directory; no `narsor-controller` is run (the sibling lookup is not reached).
  - Covers AE3 (client part). `cli_secret.rs`: `list_shows_declared_secrets_with_value_state_and_undeclared_names` - declared `gh` (stored) and `npm` (not stored), stored `old` not declared; the output has `gh yes`, `npm no` and `old` under `not declared`; `--json` has the same content and no value field.
  - Covers AE5 (client part). `cli_secret.rs`: `a_refused_write_prints_the_kubectl_command_and_fails` - the fake answers `secret_refused` with a `kubectl` text; stderr contains it; the exit code is the failure code; the output says nothing was stored.
  - `cli_secret.rs`: `an_empty_or_oversized_value_is_refused_before_the_server_is_called` - empty stdin and 256 KiB plus one byte give a usage error and no API call.
  - `cli_secret.rs`: `bare_secret_lists` - `narsor-cli secret` runs the list.
  - `narsor-api-client` test: `secret_calls_wait_longer_than_the_server` - a local `ApiClient` against a test server that answers the set route after 2 s reports success, not a timeout.
  - `secret_store.rs`: keep `secret_set_without_a_runtime_is_a_usage_error_that_names_both`; replace the tests that ran `narsor-controller local secret set` through the CLI with a test of the daemon path: `a_local_instance_stores_a_runner_secret_in_the_controller_token_store` (process lifecycle, `#[ignore]` like the others that start the daemon) - `narsor-cli secret set` against an autostarted local daemon writes the token store file (AE2), and `--runtime automation` writes `server.observer.secrets_dir`.
  - `cli_english_sweep.rs`: a row `the_secret_texts_are_english`.
- **Verification:** `narsor-cli secret --help` lists set, remove and list; no code path of `secret` runs `narsor-controller`.

### U11. Missing-secret messages

- **Goal:** every missing-secret message names `narsor-cli secret set <NAME> --runtime <RUNTIME>` and none tells a Kubernetes owner to use `kubectl` (KTD10).
- **Requirements:** R15, R16.
- **Dependencies:** U10.
- **Files:**
  - modify `crates/narsor-catalog-client/src/secrets.rs` (`store()` without the backend branch and without the remote suffix);
  - modify `crates/narsor-engine/src/controller_protocol/service/automation_worker.rs` (`hold_of_worker`; remove `KUBERNETES_SECRET` if unused);
  - modify `crates/narsor-runner/src/runner/secrets.rs` (`in_secret()`: `store it with narsor-cli secret set <KEY> --runtime runner, then start the task again`);
  - modify `crates/narsor-catalog-client/src/owner_folder.rs` (add `<NAME> --runtime <RUNTIME>` where the name is known) and check `src/cli/init.rs` lines with `secret set`;
  - tests: `tests/integration/cli_catalog.rs`, `crates/narsor-engine/src/.../observers/tests.rs`, `crates/narsor-runner/src/runner/secrets.rs` tests.
- **Test scenarios:**
  - Covers R15. `cli_catalog.rs`: extend `a_secret_without_a_value_is_named_with_the_place_to_store_it` into a table over local, remote and Kubernetes targets - each `SecretNeed.store` is `narsor-cli secret set <name> --runtime <runtime> < file`, and none contains `kubectl`, `add the key` or `on the computer of the server`.
  - `observers/tests.rs`: update `a_run_waits_for_what_the_worker_lacks_and_starts_once_it_has_it` - on a Kubernetes controller the hold says `narsor-cli secret set <name> --runtime automation` and not `narsor-observer-secrets`.
  - `narsor-runner` `secrets.rs` tests: `a_key_missing_from_the_task_secret_names_the_cli_command` - the error for an unmounted key ends with the `narsor-cli secret set <key> --runtime runner` step.
- **Verification:** a search of the code for `add the key '` and for missing-secret texts with `kubectl` finds none.

### U12. Value leak test

- **Goal:** one test proves that a known marker value leaves no trace on the client, the server or the controller (AE6).
- **Requirements:** R5.
- **Dependencies:** U3-U7, U10.
- **Files:**
  - create the test in `tests/integration/secret_store.rs` (or a new module `tests/integration/secret_leak.rs` registered in the integration crate).
- **Approach:** run an in-process server with a temporary state root, a controller runtime on `MockCluster` and the CLI operation through the real `ApiClient`, with a `tracing` subscriber at `TRACE` that writes to a buffer.
- **Test scenarios:**
  - Covers AE6. `a_secret_value_is_in_no_log_record_file_or_error` - the marker `MARKER-7c1d-secret` is set, listed and removed, once with a success and once with `refuse_secret_patch`. Then the marker is in none of: the captured log buffer, the CLI output and error texts, the owner API response bodies, any file below the server and controller state roots (task records, event log, stored commands), and the `MockCluster` record outside the PATCH body itself.
- **Verification:** the test fails when a `tracing` call in the path is changed to print the request.

### U13. Documentation

- **Goal:** the documents describe the new path, the RBAC right and its switch, and the threat model, with no old description left (R18-R20).
- **Requirements:** R18, R19, R20.
- **Dependencies:** U1-U12.
- **Files and changes:**

| Document | Section | Change |
| --- | --- | --- |
| `docs/user/cli.md` | `### secret set` | Becomes `### secret` with set, remove, list; remove "works only next to the local daemon"; refusal and `kubectl` output; exit codes. |
| `docs/user/kubernetes.md` | `## What you configure` | `narsor-cli secret set` writes the keys; where each runtime's key goes; External Secrets or Vault note (Risks). |
| `docs/user/catalogue.md` | `## Secrets` | Replace `kubectl create/edit secret` and "controller can only create" with `narsor-cli secret set`; link the CLI reference. |
| `docs/user/local-docker.md` | `## Setup`, `### Refresh the environment of a task`, `## Tokens`, `### Claude Code` | The commands go through the daemon, also from another computer with a remote server. |
| `docs/user/automations.md` | `## 10. Secrets` | `--runtime automation` on every backend. |
| `docs/user/configuration.md` | `server.observer.secrets_dir`, on-disk layout, "Delegation instead of shared paths" | The server writes the automation directory; the CLI no longer runs the controller. |
| `docs/install/kubernetes.md` | `## Roles`, `## 10. Hand the instance over`, new section "The controller's right on Secrets" | The `patch` right and its names; how to turn it off (`controller.secretWrite: false`, the marked block); a changed `task_secret` needs the Role again; the `kubectl auth can-i` check of R11; the recommendation to turn on etcd encryption at rest (R20). |
| `docs/operations/instance-chart.md` | `### The task Secret`, values table | Remove "no right to read the Secret" wording that no longer holds; add `controller.secretWrite`. |
| `docs/operations/observer-worker.md` | message table, `## Secrets`, `### Secrets on Kubernetes` | New hold text; `narsor-cli secret set --runtime automation` instead of `kubectl create secret`; the U3 finding on the server copy. |
| `docs/operations/server.md` | `## An external local controller` | `narsor-controller local secret set` stays an administrator command; owners use `narsor-cli secret`. In Docker mode the controller must start with `--automation-secrets-dir` equal to the server's `server.observer.secrets_dir`, because `secret set --runtime automation` writes that directory. |
| `docs/operations/cluster-contract.md` | `### The controller makes only Secrets of the type Opaque` | The rule also covers the patches of the two Secrets; the VAP example stays equal to `tests/kind/policies/narsor-admission.yaml`. |
| `docs/operations/updates.md` | new section | Update the controller with the server (new protocol field and routes); the Role gains `patch` on the next chart upgrade or re-apply; an old controller gives the timeout. |
| `docs/dev/components.md` | line on `local secret set` | `narsor-cli` no longer calls it. |
| `docs/dev/architecture.md` | new D117; D97 | D117: the owner path through the server, the memory-only queue, the `patch` right by name, the threat model of R19, no encryption by Narsor. D97's "needs no right to read Secrets" becomes a pointer to D117. |

- **Approach:** follow `docs/dev/writing-docs.md`: one place per topic (the CLI reference owns the command, `docs/install/kubernetes.md` owns the right), tables for messages.
- **Test expectation:** the `docs_links` test (`tests/integration/docs_links.rs`) passes; a search of `docs/user`, `docs/install` and `docs/operations` for `kubectl create secret generic narsor-task-secrets`, `kubectl create secret generic narsor-observer-secrets`, `edit secret narsor-task-secrets`, "works only next to the local daemon" and "can only create" finds no old instruction.
- **Verification:** every row of the table is done.

---

## Verification Contract

| Gate | Command or check | Applies to |
| --- | --- | --- |
| Workspace tests (CI) | `cargo test --workspace --locked` | all units |
| Formatting | `cargo fmt --all -- --check` | all Rust units |
| Process lifecycle tests | `cargo test --workspace -- --include-ignored` (the local daemon test of U10) | U6, U10 |
| Docs links | `cargo test --test integration docs_links` | U13 |
| Kyverno CLI | `kyverno test deploy/site-profiles/rancher-kyverno/tests` (manual, where the CLI is installed) | U8 |
| Cluster smoke | `deploy/kind/smoke-charts.sh` with the new `auth can-i` and secret checks (manual, kind) | U7, U8 |

Requirements and examples map to units: R1-R3 → U3, U4, U6, U7, U10 (AE1 → U7, U10 and the U8 kind check; AE2 → U6, U10; AE3 → U7, U10); R4 → U4 (AE4); R5 → U1, U4, U7, U12 (AE6); R6, R9, R10 → U7; R7 → U2, U3, U6; R8, R11, R12, R14 → U8; R13 → U7, U10 (AE5); R15, R16 → U11; R17 → U10, U13; R18-R20 → U13.

## Definition of Done

- Every unit's test scenarios exist and pass; `cargo test --workspace` passes.
- Every R1-R20 is covered by a unit, and AE1-AE6 by a named test or the kind check.
- No owner secret route accepts a non-owner credential; no controller secret route accepts a non-controller credential.
- No code path of `narsor-cli secret` runs `narsor-controller` or writes a secret value on the client; `secret list` may stage the active catalogue version in the client's catalogue state, as the approval does.
- Both manifests grant no `get`, `list`, `watch` or `update` on `secrets`.
- The documents of U13 are updated and the stale-text search is clean.
- No experimental or abandoned code remains in the diff.

## Scope Boundaries (planning)

### Deferred to Follow-Up Work

- The TUI and web UI form for values (#322), which adds the routes to the web gateway and may move the declared-secret rules to the server.
- Using the server's stored names for `SecretNeed.is_missing` on Kubernetes and for remote servers, so the approval knows which secrets already have a value.
- A `narsor-admin doctor` check that the controller cannot `get`, `list` or `watch` Secrets and can patch the two names.

### Considered and not built

- A capability flag in the heartbeat for controllers that support secret requests: an old controller already gives a timeout whose text names the cause; revisit if mixed versions become common.
- Zeroising the value in memory: the value lives for one request in processes that already hold credentials; revisit if a memory-dump threat is in scope.
- An audit event for secret changes: not asked for; revisit if the owner needs a change history.
- A retry of a claimed request after a controller restart: the owner gets the timeout and runs the command again (Product Contract assumption).
