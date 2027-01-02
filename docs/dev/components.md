# Components and dependencies

This document maps the crates of the workspace, the dependencies between
them at build time, and the processes they become at runtime. For the
decisions behind this structure, see `architecture.md`.

## Crates

| Crate | Responsibility |
|---|---|
| `narsor` (root, `src/`) | The `narsor` (TUI) and `narsor-cli` binaries and the client library they share. `TuiStatePaths` (`src/tui/paths.rs`): the TUI log in `state/narsor/`. |
| `narsor-protocol` | Wire types shared by clients and services: REST API, events, controller protocol, panel forms. |
| `narsor-shared` | Small contracts shared by the processes: API errors, configuration, `RunPaths` (`run_paths.rs`: the rendezvous directory `state/run/`, created `0700` by `RunPaths::prepare`), and private state files with their lock (`private_files.rs`). |
| `narsor-api-client` | HTTP/SSE client transport; discovers a running `narsor-server` in `state/run/` or launches one. |
| `narsor-controller-runtime` | Lifecycle helpers shared by the local and the Kubernetes controller; `WakeSignal`/`WakeListener`, which carry a workload event to the controller loop; `environment/`: the assembly of a task's execution environment from the server's answer for the active catalogue version (`ActiveRuntime`): the profile and the task image record (checked again before use, against the controller's `ImageCapability`) and, on Kubernetes, the runtime bundle of `NARSOR_RUNTIME_BUNDLE`; image resolution and secret references. No controller reads a profile or a runtime definition from a directory. `component_start.rs`: the files and `start` scripts of components, fetched by content hash and checked. `automation_worker.rs`: keeps one automation worker for each wanted automation runtime (`RuntimeKey`), each with the wanted identity (image, secrets, component files, the names of the secrets its scripts may see), and removes a worker that is no longer wanted. |
| `narsor-controller-client` | The client side of the controller protocol: `ControllerClient`, `RunnerClient`, the wire types, proof-of-possession signing, and the adapter to `narsor-controller-runtime`. |
| `narsor-model` | The model layer: domain types, workflow definitions (schema, loading, templates, validation) and shared configuration. No I/O beyond reading workflow files. |
| `narsor-store` | File-backed storage primitives: `ServerStatePaths` (`state/narsor-server/`; engine stores take it as a parameter, only `narsor-server` constructs it), the task-storage `StatePaths` (execution entries only), atomic writes, file locks, the execution store, event logs and conversation records, the owner's durable server settings (`agent-harness.json`, `task-egress/settings.json`), and the blocked attempts of the task egress filters (`task-egress/attempts.json`: merged per task, target, port and check, kept 7 days after the last attempt, at most 200 records per task and 5000 in all). |
| `narsor-catalog` | The catalogue: the workflow resolver, the repository registry, the automations and queues (`automations/`), the profiles (`profiles/`), the shared catalog sets (`sets/`: the git fetch, the copy store with its generations and the sync of one set, which also copies the runtime files that the set file names in `runtimes`) and the `git` command that they and the task workspaces run (`git/`); `git/owner.rs` is git with the owner's own access, for a set fetch on the owner's computer. `layout.rs`: the paths a catalogue may hold. `validate.rs`: the strict check of a complete catalogue, with the file and the source of every problem. It also refuses a set copy that does not come from its registration, and a set copy with an invalid task egress allowlist entry in its `set.json`. `manifest.rs`: the content and the digests of a catalogue version. `worker_definition.rs`: the identity of what the automation worker runs from, made by the controller and the server alike. |
| `narsor-catalog-client` | The approval of a catalogue on the owner's computer, one state machine for `narsor-cli`, the TUI and `narsor-web` (`CatalogueClient`): collects the owner's folder, composes it with the fetched sets and the approved versions of what is left out, validates and compares the staged directory, keeps the consents of this computer, merges the version of another computer, and sends one commit. `CatalogueStatePaths` (`state.rs`): `state/narsor-catalogue/<instance id>/`. `images/`: when a runtime needs an image, and the `ImageEngine` that makes it (`LocalEngine`: `docker` or `podman` of this computer; the setting `client.image.engine`). `owner_folder.rs`, `example.rs`: the edits of the folder that a client offers (`OwnerFolder`: a repository, the example catalogue). `note.rs`: whether the folder has changes without an approval, for the creation of a task. `sources.rs`: each source alone (the own catalogue, each set, each approved set that is no longer registered) with its configuration, its state whatever the selection takes, and one mark. `secrets.rs`: which secrets need a value, and where to store it. `set_editor.rs`: the editor of one catalog set for `narsor-cli catalog set`, the TUI (`N`, `E`) and the web UI: the form (`SetForm`), its checks (each refusal names its field), the read of the set file into a scratch folder after the consent of a check, the slots and the secrets of the set with their state (never a value), and the save; a save needs a read of the same values and the `SetStamp` of `catalog-sets.yaml` from the open (it refuses a file that changed since). `registrations_text.rs`: changes one entry of `catalog-sets.yaml` as text, so the comments and the other sets stay. `local_files.rs`: the owner's local files in the slots of set components, read only here at a proposal or an approval and put into the component's `files/`. `signals.rs`: a client ends its builds, scripts and git before it ends after INT, TERM or HUP. `shown.rs`: `Shown`, the only type of text that it gives to a display; it makes control, bidi and invisible characters visible. |
| `narsor-exec` | The execution layer: the Engine that runs a workflow, the conductor, task workspaces, task definitions, and the API projections of an execution. Re-exports the workflow sources, the repository registry and the catalog sets of `narsor-catalog` under its old module paths. |
| `narsor-engine` | The control plane: orchestration, controller protocol service, auth, observers, materials, and launch resolution (the sealed task definition; the environment is the controller's). `catalogue.rs`: the catalogue snapshot that each operation takes once and reads from. Re-exports `narsor-exec`, `narsor-model`, the automations of `narsor-catalog`, `narsor-store` (as `persistence`) and `narsor-controller-client` under its old module paths. |
| `narsor-server` | The daemon (control plane): the API server, its lifecycle and the child processes it supervises. It passes the state and work roots to the local controller. `catalogue/`: the store of the approved catalogue versions in `state/narsor-server/catalogue/`; the pointer file `active.json` activates one version and holds the history of all. The server reads catalogue files only from there. Without a version it refuses a new task and holds the others. |
| `narsor-runner` | The isolated task runner: the Engine run against one portable task storage. It also serves the operation socket of the conductor chat (`runner/operations.rs`), writes `runner-state.json` (`runner/runner_state.rs`) and is the MCP helper of the chat (`narsor-runner conductor-tools`, `conductor_tools.rs`). |
| `narsor-controller` | The environment controller process: `narsor-controller local` and `narsor-controller kubernetes`. Local: `ControllerStatePaths`/`ControllerWorkPaths` (`local/paths.rs`, `narsor-controller-local/` below the roots it is given) and the wake sources (SIGCHLD of its runners, `docker events`). Kubernetes: the watch of its managed Pods. Helper commands on the computer of the controller: `local secret set` (for the platform administrator; `narsor-cli secret` goes through the server), `local docker check`. `secret()` of each backend stores, removes and lists the owner's secrets that the server hands it (`local/backend.rs`: the token store; `kubernetes/secrets.rs`: a JSON merge patch of one key). |
| `narsor-docker` | The `docker` CLI behind the `DockerTransport` trait (with push and the registry digest of a tag), its in-memory fake for tests, and the build of a runtime image (`task_image.rs`: Dockerfile, build context, `version` scripts, the record of the image). Used by `narsor-catalog-client` and by the local controller's Docker mode (pull, run, garbage collection). |
| `narsor-observer-worker` | The observer worker: claims the due runs of the catalogue's automations (`in`, `check`, `out`) and executes their scripts. In a container or a Pod it also hands the secrets of `runtime-automation` to every script (`deliveries.rs`) and runs the `start` scripts of its components once, before the first script. |
| `narsor-egress-filter` | The egress filter of a Kubernetes task Pod. `init` (the `egress-init` init container) renders the nftables ruleset (`nft.rs`) and applies it with `nft -f -` (`init.rs`). `policy.rs` is the pure decision core: one attempt (DNS, TLS, HTTP, TCP) against the allowlist, with the Narsor server as an implicit entry, and the IPs that the filter resolved (`resolved.rs`). `run` (the `egress-filter` sidecar, `sidecar.rs`) wires the inputs around it: `transparent.rs` takes the redirected TCP on `127.0.0.1:15001` (`SO_ORIGINAL_DST`, a bounded read of the first bytes through `tls_sni.rs` and `http_host.rs`, then a splice to the address that the policy names); `dns.rs` answers the task's queries on `127.0.0.1:15053` (UDP and TCP, forwarded to the Pod's upstream resolver only for listed names and their search expansions) and makes the filter's own lookups with the search list of `/etc/resolv.conf`; `allowlist_file.rs` reads the mounted allowlist file every 5 s and keeps the last good one; `report.rs` merges blocked attempts per target, port and kind and sends them to `POST /egress-filter/v1/attempts` in batches. The upstream resolver, the connect and the report sender are traits, so the tests use in-memory doubles. |
| `narsor-auth` | Authentication rules shared by `narsor-server` and `narsor-gateway`: the OIDC access-token verifier (`oidc.rs`) and the TLS-terminating proxy rule (`proxy.rs`). Feature `test-support`: an in-process OIDC issuer for tests. |
| `narsor-gateway` | The multi-user platform's entry: routes `/u/<user>/…` to the user's instance, counts its connections, puts idle instances to sleep and wakes them through their Deployments (`supervisor.rs`, `kube.rs`), and proxies without buffering (`proxy.rs`). Optionally signs users in on a login host as a confidential OIDC client (`login/`). |
| `narsor-admin` | The platform administrator's tool: adds, lists, removes and upgrades the instances of a Kubernetes cluster through the `helm` and `kubectl` command-line tools (`cluster.rs` is that boundary; `cluster/fake.rs` is the in-memory fake for tests). It applies the operator's site profile (`config.rs`: namespace mode `create` or `existing`, namespace labels and annotations, task StorageClass, manifests directory) and keeps the instance registry with each instance's namespace, mode and accepted outcomes with the accepted state. `commands/doctor.rs` checks the configuration rules of the controller's `backend.yaml` and the cluster contract's outcomes in two phases around an install held at 0 replicas, with server-side dry-runs as the controller's service account against the task Pod of `task_pod.rs` (with the two egress filter init containers) and its forbidden variants, and a dry-run delete of the site NetworkPolicy `narsor-site-task-egress` impersonating each subject of `owner.kubeSubjects`. It impersonates the service account, or, when the cluster refuses that and `allow_probe_pod` is set, runs the probe Pod of `probe_pod.rs` (its program is `probe_pod.sh`); see [Administering Narsor on Kubernetes](../operations/narsor-admin.md#narsor-admin-doctor-user). |
| `narsor-web` | The browser interface: serves the single-page application and proxies `/control/v1` to a `narsor-server`. `WebStatePaths` (`paths.rs`): the session files in `state/narsor-web/`. `catalog.rs`: the approval of the catalogue with `narsor-catalog-client`, its local routes `/gateway/v1/catalog…` (a check of one source with `?source=`, a read and an approval of one source with `only`) and the periodic check (only in the `server` token mode). `gateway.rs`: the proxy, which passes no route that changes the catalogue on the server. The set editor routes (`/gateway/v1/catalog/sets/open`, `read`, `consent`, `save`) are local, like the others; `PUT /gateway/v1/catalog/secrets/{runtime}/{name}` sends the value of a secret to the instance with the owner's own connection (the same write as `narsor-cli secret set`, with a body limit of its own); the proxy still passes no secret write. |

## Build-time dependencies

Taken from the `[dependencies]` sections of the `Cargo.toml` files. An arrow
means "depends on". Every crate except `narsor-protocol` also depends on
`narsor-protocol` directly; those edges are left out for readability.

```mermaid
graph TD
  narsor["narsor (TUI + CLI)"] --> api[narsor-api-client]
  web[narsor-web] --> api
  narsor --> catclient
  web --> catclient
  obs[narsor-observer-worker] --> api
  obs --> model
  obs --> shared
  egress[narsor-egress-filter] --> model
  admin[narsor-admin] --> shared
  gateway[narsor-gateway] --> auth[narsor-auth]
  gateway --> shared
  engine --> auth
  server --> auth
  auth --> shared
  server[narsor-server] --> api
  server --> engine[narsor-engine]
  server --> cr[narsor-controller-runtime]
  server --> catalog
  runner[narsor-runner] --> exec[narsor-exec]
  runner --> cc[narsor-controller-client]
  runner --> shared
  ctrl[narsor-controller] --> cc
  ctrl --> cr
  ctrl --> model
  ctrl --> docker[narsor-docker]
  ctrl --> catclient
  docker --> model
  docker --> shared
  engine --> exec
  engine --> cc
  engine --> cr
  engine --> catalog[narsor-catalog]
  exec --> catalog
  cr --> catalog
  catclient[narsor-catalog-client] --> api
  catclient --> catalog
  catclient --> docker
  catclient --> model
  catclient --> shared
  catalog --> store[narsor-store]
  catalog --> model
  catalog --> shared
  exec --> store
  exec --> model[narsor-model]
  store --> model
  store --> shared
  cc --> model
  cc --> shared
  cc --> cr
  model --> shared[narsor-shared]
  ctrl --> shared
  api --> shared
  cr --> shared
  cr --> model
  web --> shared
  narsor --> shared
  server --> shared
  shared --> protocol[narsor-protocol]
```

| Crate | Depends on |
|---|---|
| `narsor` (root) | api-client, catalog-client, model, protocol, shared |
| `narsor-web` | api-client, catalog-client, protocol, shared |
| `narsor-observer-worker` | api-client, model, protocol, shared |
| `narsor-egress-filter` | model |
| `narsor-admin` | protocol, shared |
| `narsor-gateway` | auth, protocol, shared |
| `narsor-auth` | protocol, shared |
| `narsor-server` | api-client, auth, catalog, engine, controller-runtime, protocol, shared |
| `narsor-runner` | exec, controller-client, protocol, shared |
| `narsor-controller` | model, docker, catalog-client, controller-client, controller-runtime, protocol, shared |
| `narsor-docker` | model, protocol, shared |
| `narsor-engine` | auth, catalog, exec, model, store, controller-client, controller-runtime, protocol |
| `narsor-exec` | catalog, model, store, protocol, shared |
| `narsor-catalog` | model, store, protocol, shared |
| `narsor-catalog-client` | api-client, catalog, docker, model, protocol, shared |
| `narsor-controller-client` | model, controller-runtime, protocol, shared |
| `narsor-store` | model, protocol, shared |
| `narsor-model` | protocol, shared |
| `narsor-api-client` | protocol, shared |
| `narsor-controller-runtime` | catalog, model, protocol, shared |
| `narsor-shared` | protocol |
| `narsor-protocol` | — |

Rules this graph keeps:

- Clients (`narsor`, `narsor-web`, `narsor-observer-worker`) do not depend on
  `narsor-engine`. They reach the engine only through `narsor-api-client`.
- Only `narsor-server` links `narsor-engine` (the control plane).
  `narsor-runner` links only the execution layer (`narsor-exec`) and the
  protocol client (`narsor-controller-client`). `narsor-controller` links
  neither: it needs the domain types (`narsor-model`), configuration
  and Git rules (`narsor-shared`), the controller crates, `narsor-docker`,
  and `narsor-catalog-client` only to read which images an approval that was
  not sent still needs.
- `narsor-catalog` links no engine, no control plane and no controller, so a
  client can use the same rules as the server.
- `narsor-protocol` has no workspace dependencies.

The root package lists every crate under `[dev-dependencies]`. Only the
integration tests in `tests/` use them, so the graph does not show them.

## Runtime processes

Which process starts which, and how the processes talk to each other.
Solid arrows are process starts; dashed arrows are HTTP calls.

```mermaid
graph TD
  browser([Browser]) -. "HTTP: SPA + session token" .-> web[narsor-web]
  tui["narsor / narsor-cli"] -. "REST + SSE /control/v1" .-> server
  web -. "REST + SSE /control/v1 (proxy)" .-> server
  tui -- "launches when not running (re-exec + setsid)" --> server
  web -- "launches when not running" --> server

  server[["narsor-server (daemon, control plane)"]]
  server -- "starts, enrolls, supervises" --> local[narsor-controller local]
  server -- "starts, supervises (when no controller runs it)" --> obs[narsor-observer-worker]
  local -- "one container (Docker mode)" --> obs
  k8s -- "one Pod" --> obs

  local -. "/controller/v1: enroll, lease, heartbeat, commands, acks, reports" .-> server
  k8s[narsor-controller kubernetes] -. "/controller/v1" .-> server

  local -- "one process per task" --> runner[narsor-runner]
  k8s -- "Kubernetes API: one Pod + one PVC per task,<br/>one ConfigMap per component with files,<br/>the task egress allowlist ConfigMap" --> pod["Pod: narsor-runner"]
  runner -. "/runner/v1: poll, renew, snapshots, usage, materials" .-> server
  pod -. "/runner/v1" .-> server

  runner -- "workflow actions" --> agent["agent harness (claude), action scripts, git"]
  runner -- "conductor chat turn" --> chatagent["conductor harness (claude, codex)"]
  chatagent -- "starts as MCP server" --> helper["narsor-runner conductor-tools"]
  helper -. "operation socket (Unix)" .-> runner
  pod -- "workflow actions" --> agent

  obs -. "/observer/v1/worker: claim, result" .-> server
  obs -- "runs" --> script[automation script]
  script -. "polls" .-> ext([Jira / GitHub / GitLab])
  script -- "calls" --> cli2[narsor-cli]
  cli2 -. "/observer/v1/runs: tasks, decide" .-> server
```

| From | To | Kind | Channel |
|---|---|---|---|
| `narsor`, `narsor-cli`, `narsor-web` | `narsor-server` | Discover the daemon; launch it when it is not running | process (`api-client/src/api/launch.rs`) |
| `narsor`, `narsor-cli`, `narsor-web` | `narsor-server` | Owner operations and the event stream | REST + SSE, `/control/v1` |
| Browser | `narsor-web` | Application files and the API proxy | HTTP, loopback only |
| `narsor-server` | `narsor-controller local` | Start as a child with the state and work roots (`--state-root`, `--work-root`), a short-lived enrollment code, the server's configuration file (or `--no-config`) the directory of the automations' secrets (`--automation-secrets-dir`) and only its `NARSOR_GLOBAL__*` / `NARSOR_CONTROLLER__*` variables; enroll, supervise | process (`server/src/local_controller.rs`, `shared/src/config/local_controller.rs`) |
| `narsor-cli` | `narsor-server`, `narsor-web`, `narsor`, `narsor-runner`, `narsor-controller` | `config show`: run each sibling binary with `--check-config` and merge the JSON reports | process (`src/cli/commands/config.rs`) |
| `narsor-server` | `narsor-observer-worker` | Start and supervise when `server.observer.enabled` is `true` and no controller runs the worker | process (`server/src/observer_worker.rs`) |
| `narsor-controller` (local Docker mode, kubernetes) | `narsor-observer-worker` | Keep one worker from the approved image of `runtime-automation`, with its secrets and component files, while the heartbeat answer asks for it; one credential per incarnation | `docker` CLI, Kubernetes API (`controller-runtime/src/automation_worker.rs`, `automation_worker.rs` of each backend) |
| `narsor-controller` (local, kubernetes) | `narsor-server` | Enroll, lease, heartbeat (with the image capability: `none`, `docker`, `registry`; and, in the local Docker mode, `docker_answers` from the `docker-check` thread, sent at once on a change; whether it can run the automation workers and why one does not run, for each runtime; the answer names the workers it must run), commands, acks, reports; request the credential of each automation worker (with the set of a set's worker) with the identity of its definition (the server gives scripts of an approved catalogue version only to a worker with the definition of that version); read the profile, the image and the component manifests of the active catalogue version for the task at every working start (those of the runner runtime chosen for the task; a question without a task adds the start manifests of every set runtime, for the component copies), and each component file by its hash; read the effective task egress allowlist (the own entries and the set entries, without the set prefix) when the heartbeat answer names a revision other than the one written last, and have the backend write it (Kubernetes: the ConfigMap `narsor-task-egress-allowlist`; a failed read or write is tried again at the next heartbeat) | HTTP, `/controller/v1` (`GET /controller/v1/runtime`, `GET /controller/v1/component-files/{sha256}`, `GET /controller/v1/task-egress`) |
| `narsor-controller` (local, kubernetes) | `narsor-server` | Claim the owner's secret operations when a commands answer sets `secret_requests`, run each on its backend and send the outcome (a store label, the stored names, or a refusal with the `kubectl` command); the queue is in the server's memory only | REST, `POST /controller/v1/secret-requests/claim`, `POST /controller/v1/secret-requests/{id}/result` (`controller-runtime/src/controller.rs`) |
| `narsor-controller local` | `narsor-runner` | One runner per task: a host process, or a container in the Docker work mode | process (`narsor-controller/src/local/process.rs`), `docker` CLI (`narsor-controller/src/local/container/`, `narsor-docker`) |
| `narsor-cli`, `narsor`, `narsor-web` | `docker` or `podman` of the user's computer | Read the digest of the base, build the images of an approval, push them with the user's login | process (`narsor-catalog-client/src/images/local.rs`, `narsor-docker`) |
| a client of the owner (`narsor-api-client`; no program of Narsor does it now) | `narsor-server` | Read the state of a runtime's image | REST, `GET /control/v1/task-image` (`runtime-runner`) and `GET /control/v1/automation-image` (`runtime-automation`) |
| a client of the owner (`narsor-api-client`) | `narsor-server` | Read the task egress settings (on or off, required by `server.task_egress.required`, where the filter applies from the controller's last image capability, the own entries and the entries of the active catalogue's sets) and replace the own settings with the revision they are based on. Only with the owner's credential and only on the public listener | REST, `GET` and `PUT /control/v1/task-egress` |
| a client of the owner (`narsor-api-client`) | `narsor-server` | Read the blocked attempts of the instance, or of one task (`?task=<id>`), each with its task, target, port, check, count and first and last time. Only with the owner's credential and only on the public listener | REST, `GET /control/v1/task-egress/attempts` |
| `narsor-cli` (`narsor-api-client`) | `narsor-server` | Store, remove and list the owner's secrets (`secret set`, `remove`, `list`). The value is only in the body of the `PUT`. The server writes the automations' directory of a local backend itself and hands every other operation to the controller that holds the lease; it answers when that controller reports the outcome, or `504` after 30 s. Only with the owner's credential and only on the public listener | REST, `PUT` and `DELETE /control/v1/secrets/{runtime}/{name}`, `GET /control/v1/secrets` (`server/src/controller_protocol/secrets_http.rs`) |
| a client of the owner (`narsor-api-client`) | `narsor-server` | Read the approved catalogue (status, history, the files of the active and the previous version), approve a new version, activate the previous one again. Only with the owner's credential and only on the public listener; a commit has at most 32 MiB of files in a body of at most 48 MiB | REST, `/control/v1/catalogue` |
| `narsor-cli` | `kubectl` | `harness-profile edit --secret <name>`: read the profile Secret, write it back (on stdin) with the user's kube credentials | `kubectl` CLI (`src/cli/harness_profile/kubectl.rs`) |
| `narsor-controller kubernetes` | Kubernetes | One Pod (command `narsor-runner`) and one PVC per task; when the server issued a filter credential with the Pod's runner or reader credential, the Pod also gets the init container `egress-init` (image `NARSOR_EGRESS_INIT_IMAGE`, UID 0, the only container with an added capability: `NET_ADMIN`) and the native sidecar `egress-filter` (image `NARSOR_EGRESS_FILTER_IMAGE`, UID 65532, read-only root file system), before `runtime-bundle`; the sidecar alone mounts the allowlist ConfigMap and the filter credential's key of the launch Secret, and the runner mounts only its own key; without either image, or without a digest, the launch is refused; one immutable ConfigMap for the files of each component; one mutable ConfigMap `narsor-task-egress-allowlist` (key `allowlist.json`: the entries, the server host and port from the runner's control-plane URL, the revision), created when absent and replaced when it differs, the only ConfigMap that the Role lets it read and change by name; a JSON merge patch of one key of the task Secret (`task_secret`) or of `narsor-observer-secrets` for the owner's secret operations, the only Secrets that the Role lets it patch by name (it creates one that is missing); it has no `get` or `list` on Secrets, and keeps only the key names of the patch answer | Kubernetes API (`controller/src/kubernetes/manifest.rs`, `component_copies.rs`, `task_egress.rs`) |
| `narsor-runner` | `narsor-server` | Poll, renew, snapshots, usage, materials | HTTP, `/runner/v1` ([runner report contract](runner-report-contract.md)) |
| `narsor-egress-filter` (`run`, in a Kubernetes task Pod) | `narsor-server` | Report the blocked attempts of its task in batches, with the filter credential (`nsf.{task}.{secret}`) that the server issues with the Pod's runner or reader credential when the filter is on. The credential opens this route only, files the attempts under its own task only, and ends with that incarnation or reader session. Allowed connections are not reported | HTTP, `POST /egress-filter/v1/attempts` (internal and public listener) |
| `narsor-runner` | agent harness, scripts, git | Execute workflow actions | process (`engine/src/engine/actions/`) |
| `narsor-runner` | conductor harness (`claude-code`, `codex`) | One chat turn: a session in `conductor-work/` with the opening prompt or the operator's text | process (`narsor-exec/src/conductor/invoke.rs`, `chat_mode.rs`) |
| conductor harness | `narsor-runner conductor-tools` | Start the MCP helper for one turn. Its socket path and token come from the MCP configuration, not from the conductor's environment | stdio JSON-RPC (`narsor-runner/src/conductor_tools.rs`) |
| `narsor-runner conductor-tools` | `narsor-runner` (same task) | Pass each tool call as one request line; get one reply line | Unix socket `operations.sock`, mode 0600 (`narsor-protocol/src/conductor_ops.rs`, `runner/operations.rs`) |
| `narsor-gateway` | `narsor-server` (each instance) | Forward owner traffic to the public port (prefix stripped, unbuffered); ask `GET /internal/v1/sleep-status` (gateway secret) and `GET /internal/v1/ready` on the internal port | HTTP (`narsor-gateway/src/proxy.rs`, `instance_api.rs`) |
| `narsor-cli`, `narsor` (the TUI's sign-in window) | `narsor-gateway` (login host) | Start a login, redeem its one-time code, refresh and revoke tokens | HTTP (`narsor-api-client/src/api/login/gateway.rs`, `narsor-gateway/src/login/routes.rs`) |
| `narsor-gateway` | Identity provider | Discovery; with a login host also the token and revocation endpoints, with the client secret | HTTPS (`narsor-auth/src/oidc.rs`, `narsor-gateway/src/login/provider.rs`) |
| `narsor-gateway` | Kubernetes | Read the registry `narsor-instances`; per instance read the Deployments, scale them through `deployments/scale`, read and write `narsor-gateway-state`, read `narsor-gateway-secret` | Kubernetes API (`narsor-gateway/src/kube.rs`) |
| `narsor-cli`, `narsor`, `narsor-web` | git host of a catalog set | Fetch a registered set (one commit with `git fetch` over `https` or SSH, with the user's own git access) | `git` process (`narsor-catalog/src/sets/fetch.rs`) |
| `narsor-observer-worker` | `narsor-server` | Claim due runs (the server holds the claim up to 25 s), report results | HTTP, `/observer/v1/worker` |
| Automation script (`check` only) | `narsor-cli` → `narsor-server` | Create tasks (`task create`, as the owner does); answer the decision gate of its queue entry (`task decide`, `POST /observer/v1/runs/{run}/decide`) | process, then HTTP `/observer/v1/runs` |

Properties of the runtime:

- `narsor-server` is the only hub. Every other process talks to it over
  HTTP. The server does not call controllers or runners; they pull work
  from it (poll, commands).
- A server has exactly one controller (`server.controller: local |
  external`). The local controller works like the Kubernetes controller: a
  separate process that enrolls through the same `/controller/v1` protocol.
  Only the lease holder acts on tasks.
- Each binary reads only `global` and its own sections of the configuration
  file (`narsor-shared`, `config/scope.rs`): `narsor-server` the `server`
  section, `narsor-controller local` the `controller` section,
  `narsor-runner` the `runner` section, `narsor` the `tui` section,
  `narsor-web` the `web` section, and the clients also `server.state` for
  daemon discovery. An error in one section stops only the programs that
  read it. See `docs/user/configuration.md`.
- Each binary writes state only below `state/<binary>/` and work only below
  `work/<binary>/`, through its own path type built from the roots (D82).
  The server and its clients meet in `state/run/` (discovery, autostart
  lock and log). A program that needs another one to act on its files
  starts it with the roots (`--state-root`, `--work-root`) instead of
  spelling its directory; the controller hands a runner the paths of one
  task. `tests/integration/state_ownership.rs` checks which crate
  constructs which path type and where the raw roots are read.
- Controller commands carry no launch spec, only its digest. The controller
  fetches the spec when it creates a workload or starts a reader
  (`GET /controller/v1/tasks/{id}/launch-spec`), the working runner on its
  first start (`GET /runner/v1/launch-spec`); both accept it only when its
  recomputed digest matches. The spec the server seals is the task
  definition; at a task's first start the controller assembles the
  environment (`narsor-controller-runtime`, `environment/`), seals it with
  its own digest and reports it, and the server stores it as the pinned
  environment, which later starts re-check. The runner verifies both digests
  (`--launch-digest`, `--environment-digest`). An environment that cannot be
  assembled stops the task at start with an environment problem (D97). After
  a full read the controller reads only the commands that changed; a
  workload event (runner exit, Docker event, Pod change) wakes it at once,
  but only to observe again (D82).
- Automations and queues are files of the active catalogue version
  (`automations/`, `queues/`), read by `narsor-engine` (`automations/`) at
  every load, with no cache. Their scheduling lives in the control plane only
  (`observers/` and `controller_protocol/service/observers/`), per (queue,
  automation) pair, with the runtime state in
  `{state}/narsor-server/observer-queues/automations/{queue}/{automation}/`. A runner
  reports the step and the rendered `params` of a waiting `decision` gate in
  its snapshot (`gate_watch`); the control plane takes the queue, choices
  and variables from that gate in the task's pinned definition and starts
  no episode for a step without `watch` there (D96). The control plane keeps one queue entry per wait episode
  in `{state}/narsor-server/observer-queues/entries/`, runs the `in` scripts when the
  episode begins, holds every exit on the task record until the `out`
  scripts ended, and then removes the entry. A runner gets an automation's
  answer as a queued input, as a person's answer; a held exit reaches it at
  its next poll. The runner protocol has no event delivery (D77, D78).
- Only the client of the owner fetches a shared catalog set
  (`narsor-catalog-client`, with `sets/` of `narsor-catalog`): it copies the
  listed items into a new generation below
  `{state}/narsor-catalogue/<instance>/fetched/`, and an approval sends them.
  The server runs no git for a set. Every reader reads the copy in the active
  version as files, with qualified names `<prefix>/<name>`.
- The conductor chat has a local channel inside one task. The helper is the
  `narsor-runner` binary run with the subcommand `conductor-tools` (it finds
  itself with `current_exe`), so no extra binary has to sit beside the runner.
  The helper takes no decision. The runner checks the token of the turn and
  the live state, and runs the operation in its drive loop. The socket is in
  `narsor/operations.sock`. When that path is longer than 100 bytes, it is
  in `$XDG_RUNTIME_DIR/narsor-<uid>/` (or the temp directory), named after a
  digest of the storage root. The helper is not a network hop: nothing leaves
  the task's host or Pod.
- Task storage is split in a readable and an internal part. The readable part
  is `state/executions/{id}/` (it holds `runner-state.json` and the chat
  history), `materials/`, `outbox/` and `workspace/`. The internal part is
  `narsor/`: the conductor's `state.json`, `title.json` and `annotations/`
  (`narsor/conductor/{id}/`), the checkpoints (`narsor/checkpoints/{id}/`),
  `pending-edits.json` (queued variable edits), the socket, the MCP config
  files of Claude runs (`mcp-config/`), and `push-mirrors/<repo>.git` (bare
  repositories that the runner pushes from). `conductor-work/` is the
  conductor's own writable directory, one per task. `home/` is the private
  HOME. At start-up the runner moves the internal files of an old layout out
  of the execution directories (`ExecutionStore::migrate_internal_layout`),
  before it restores the conductor. The move is idempotent.
  `TaskStorage::foreign_entries` and `prepare` know `conductor-work/`.
- A pending variable edit and a step-profile edit go through one lock per
  execution (`task_edits.rs`). A variable edit during a pass is a persisted
  `pending-edits.json`. The pass merges it at the next step boundary, and a
  new pass merges one that a stopped runner left before its first state.
- Only `narsor-runner` executes workflows. The daemon drives no execution
  and reads no task storage: `/control/v1/executions` lists the executions
  from the task records, and an execution's events and conversation come
  from its task's runner or a read-only runner (D63), for every controller
  alike (U8). The same relay serves the conductor's state, the execution
  details (`execution-details`) and the complete execution state
  (`execution-state`: the context, the step locals and the conductor's
  state, each section read and reported on its own); the server cleans what
  the runner uploads and keeps none of it.
