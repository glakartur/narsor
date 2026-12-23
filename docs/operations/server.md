# The control plane: modes and controllers

This page is the reference for the operator of a Narsor control plane
(`narsor-server`): its two modes, the network-mode settings, its one
controller, controller identities, and an external local controller on
another computer. The installation steps are in
[Install a network server](../install/server.md) and
[Install on Kubernetes](../install/kubernetes.md); how the parts fit is in
[Choose a setup](../install/README.md#how-the-parts-fit).

## Modes: trusted and network

The mode is a setting, never inferred (`narsor-cli config show` lists it). A
configuration that does not hold up stops the daemon with a message naming
every problem.

| | `trusted` (default) | `network` |
| --- | --- | --- |
| For | one person on one machine | a shared, reachable control plane |
| Listens on | loopback only; a wildcard, IPv4-mapped or non-loopback bind is refused | any address, behind a TLS-terminating proxy |
| Users prove | the random per-process token in the `0600` discovery file `{state}/run/daemon.json` | an OIDC access token of the configured issuer and audience |
| Owner | the local token holder | one OIDC identity `(issuer, subject)`, or each token that matches an `every_request` owner rule |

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
  owner_claim: sub                   # optional: the claim of the owner rule
  owner_value: ""                    # optional: the owner rule's value (not with owner_subject)
  owner_match: first_binding         # optional: first_binding | every_request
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
`(iss, sub)`, except with an `every_request` owner rule (see
[The owner](#the-owner)).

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

### The owner

In network mode one identity owns the installation. There are three ways
to choose it:

| Setting | The owner is | Claim code |
| --- | --- | --- |
| `owner_subject: <sub>` | the identity with this `sub`, bound at start | no |
| `owner_value: <value>` (an **owner rule**) | a token whose claim `owner_claim` is exactly `<value>` | no |
| neither | the first token that presents the claim code | yes: printed at start, stored `0600` at `{state}/narsor-server/auth/claim-code`, new at every restart |

`owner_subject` and `owner_value` together are refused. `owner_claim: sub`
with `first_binding` is the same as `owner_subject`. The claim is atomic:
every other identity gets `403` on every owner route. In v1 the owner is
also the operator (controller enrollment and revocation). Users claim the
installation in the sign-in step, see
[Sign in and claim](../user/connecting.md#sign-in-and-claim).

`owner_match` sets how an owner rule applies:

| `owner_match` | The owner is | The provider later gives the value to another person |
| --- | --- | --- |
| `first_binding` (default) | the first token that matches; the server records its `(iss, sub)` | nothing changes |
| `every_request` | every token that matches, at each request and when the gateway wakes the instance | that person gets the installation and its tasks |

Rules for the claim of an owner rule:

* It must be in the **access token**, not only in the ID token. Some
  providers need a scope or a mapper. `narsor-cli auth whoami` shows
  `(not in your token)` when the claim is missing.
* The issuer must verify it, or the user must not be able to change it.
  `sub` is the safe default. `email` matches only with
  `email_verified: true`. A claim that the user can edit gives the
  installation to anyone who sets that value.
* Do not change `owner_match` later: the tasks of one mode belong to
  another owner than the tasks of the other mode, and become unreachable.

On Kubernetes, `narsor-admin instance add --owner` sets the owner rule for
each instance (see [`owner`](narsor-admin.md#owner)).

## One controller per server

The daemon serves the control plane and runs no workflow itself. A server
has exactly one controller, which runs all its tasks. The setting
`server.controller` says which one:

| `server.controller` | Trusted mode | Network mode |
| --- | --- | --- |
| `local` | the built-in value: the server starts its own local controller | the server starts its own local controller, in the Docker work mode by default (below) |
| `external` | refused | a controller enrolls from outside: the Kubernetes controller of an instance, or a local controller on another computer ([An external local controller](#an-external-local-controller)) |
| not set | `local` | refused: the server does not start and names the setting |

The installer writes `local` for the `server` role; the instance chart
writes `external`. With `external`, tasks show `controller offline` until
the controller enrolls and holds the lease.

## The server's own local controller

The local controller is `narsor-controller local`, a separate process that
enrolls and talks `/controller/v1` over HTTP, like every controller. With
`server.controller: local` the daemon starts it as its child with the state
and work roots (`--state-root`, `--work-root`) and supervises it.

The controller assembles each task's environment from the server's
catalogue directory (`server.catalog`), unless `controller.local.catalog`
names another one. Its work mode depends on the server's mode:

* **Trusted server:** the `process` mode by default
  (`controller.local.mode`); `docker` is allowed.
* **Network server:** the `docker` mode by default. The server gives its
  controller a listener of its own on `127.0.0.1` (a port the system
  chooses, with only the controller, runner and observer worker routes), so the controller
  trusts it as a local daemon. The `process` mode needs the consent
  `controller.local.insecure_process_mode: true`: a task then runs as the
  server's account and can read the server's state, other tasks and the
  automation secrets. Without the consent the server refuses to start and
  names the setting.

At every start the daemon passes a short-lived enrollment code, which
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
on `PATH`. With `server.controller: external` the daemon starts no local
controller. The owner API is the same whichever controller runs the tasks.

## Controller identities

Each controller has its own identity. A controller
enrolls once with a one-time code that the owner creates
(`narsor-cli controller enroll-code`, shown once, valid 15 minutes
by default). On its first start it generates an Ed25519 key, redeems the
code by proving possession of it, and writes its credential
`nsk.<controller-id>.<seed>` with mode `0600` to its state directory. Later
starts load the file and ignore any code still in the environment. The code
reaches the controller only as `NARSOR_ENROLLMENT_CODE` or in a file named
by `--enrollment-code-file`; `--enrollment-code <code>` is refused, because
every user of the machine can read a process's arguments.

```mermaid
sequenceDiagram
    participant O as owner (narsor-cli)
    participant S as narsor-server
    participant C as narsor-controller
    O->>S: controller enroll-code
    S-->>O: one-time code (shown once, 15 min)
    O->>C: NARSOR_ENROLLMENT_CODE (environment or file)
    C->>C: generate an Ed25519 key
    C->>S: redeem the code, prove the key
    S-->>C: controller id
    C->>C: write nsk.<id>.<seed> (0600)
    loop every request
        C->>S: signed request (method, path, body, time, nonce)
    end
```

`narsor-cli controller list` shows which identity holds the server's
lease. Only the lease holder acts on tasks: when several identities are
enrolled, the others wait. How to enroll the controller of a Kubernetes
instance is in
[The instance chart](instance-chart.md#enroll-the-controller-by-hand); of a
computer, in [An external local controller](#an-external-local-controller).

Every controller request is signed (method, path, query, body, timestamp,
nonce); the control plane and the controller clocks must agree within
**±60 seconds**.

### Rotation and compromise

* **Rotation.** The controller can replace its key
  (`POST /controller/v1/key`, signed with the old key and proven by the new
  one); the old key stops working at once. Re-enrolling with a new code and
  revoking the old identity is equally valid.
* **Revocation.** `narsor-cli controller revoke <controller-id>` ends the
  identity and fences its lease immediately; queued tasks show
  `controller offline` until another controller holds the lease.

**If a controller is compromised:**

1. Revoke its identity: `narsor-cli controller revoke <id>`.
2. Rotate every Secret of the namespace that task Pods may mount: every
   Secret, unless the cluster's admission policy restricts them — a
   controller can create Pods, and Pod creation is a secret-injection
   capability even without `get secret`.
3. Rotate the controller's Kubernetes service-account token (delete the
   Pod / token Secret so a new projected token is issued) and review the
   namespace's audit log.
4. Enroll a fresh controller.

## The launch spec

A task's launch spec has two parts, each sealed by a digest:

* **The task definition** (workflow, inputs, repositories, workspace,
  title, ticket, and the profile and harness requests by name) comes only
  from the owner's catalogue and requests. The server seals it when the task
  is created.
* **The environment** (image, runtime bundle, profile, secret names)
  is assembled by the controller from its own configuration and the
  published task image at the task's first start (see [The catalogue](../user/catalogue.md#who-reads-what)).
  The controller seals it with its own digest and reports it; the server
  stores it as the task's pinned environment. Later starts use it again,
  and the controller checks it with its own rules each time. Only
  `narsor-cli task refresh-env` makes the controller assemble it again.

A problem with the environment (a missing image digest, a missing secret,
an unknown profile) stops the task at its start with an "environment
problem" event that names what is missing.

The server writes launch spec version 5. A stored task with version 4 (a task
of a workflow in an older form) is listed, archived and shows its history,
but the runner and the controller refuse to start or resume it: archive the
task and create it again (see
[Updates](updates.md#update-that-removes-workflow-schema-v1)).

Neither a controller nor a runner can change the definition, and no runner
can change the environment. No launch spec is mounted into a workload: the
launch Secret on Kubernetes and the local workload directory hold only the
runner credential. The controller passes the digests in the runner's
arguments (`--launch-digest` for the definition, `--environment-digest` for
the environment). On its first start the working runner fetches the spec
with its credential (`GET /runner/v1/launch-spec`; refused to a reader
credential and to the credential of a launch a later start or resume
superseded), recomputes the digests and starts only when they equal its
arguments; otherwise it reports the problem `launch_spec_invalid` and
initializes nothing. Later starts and the reader use the copy on task
storage. A runner that cannot reach the control plane on its first start
retries, then reports the problem.

## An external local controller

A network server can run its tasks on another computer — a laptop, a
workstation — instead of its own host. Set `server.controller: external`
and start `narsor-controller local` on that computer by hand. It is the
server's one controller: the server then starts no controller of its own,
and every task runs on that computer. The controller only opens outbound
connections, so the computer needs no open port.

**Read this first:** the Docker work mode is refused for a controller with
a control plane beyond its machine, so the runner runs every task as the
computer's user, without a container. Whoever controls the server can then
run any program on that computer and read every file its user can read. Use
it only with a server you control, and keep the computer's user free of
what tasks must not see.

The setup steps (set the controller, create the code, start the
controller) are in
[Install a network server](../install/server.md#5-optional-run-the-tasks-on-another-computer).
The rest of this section describes what the controller allows.

**Its own catalogue and secrets.** The controller assembles each task's
environment from its own configuration and the task image that the owner
published: the profiles of `controller.local.catalog` (required: without
it every task stops at start with a problem that names the setting), and
the secrets of its own token store (`narsor-controller local secret set
<name> --runtime runner` on that computer, value from standard input). A task that needs a secret the store does not hold stops at
start. The controller checks the published record again before it uses
it, and accepts no `home` source from a server beyond this machine. The
controller also records each environment it assembles, and
refuses an environment the server presents for a task that it did not
assemble itself.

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
* a Git workspace is cloned only from an `https://` or SSH remote (see
  [Remotes](../user/catalogue.md#remotes)), and only from an address that
  [Repository addresses](#repository-addresses) allows. The clone uses none
  of your own git setup, also with `--accept-host-home`: no `~/.gitconfig`
  or system configuration, no credential helper, SSH key, SSH config or
  agent, no askpass helper. Only the `git_credential` of the repository,
  from the controller's token store, is used. SSH checks the host keys that
  the controller records (see
  [SSH host keys](../user/catalogue.md#ssh-host-keys)), and git follows no
  HTTP redirect;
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
usual search) for its own settings (the HOME settings,
`controller.local.catalog`, `controller.local.workspace_roots`,
`controller.local.remote_repositories`): a flag wins over a
`NARSOR_CONTROLLER__LOCAL__*` variable, which wins over the file.
`--no-config` reads no file; the `NARSOR_GLOBAL__*` and
`NARSOR_CONTROLLER__*` variables still apply. The local controller that a
server starts reads the file that won the server's own search
(or none) and gets only the server's `NARSOR_GLOBAL__*` and
`NARSOR_CONTROLLER__*` variables; the server checks the controller's
sections before it starts and refuses to start on their errors.

**Losing the computer.** Revoke its identity at once:
`narsor-cli controller list`, then `narsor-cli controller revoke <id>`. The
tasks show `controller offline` until another controller holds the lease.

**Manual test.** Against a network server with `server.controller:
external`: start the controller as above, check `narsor-cli controller list`
(it holds the lease), create a task and watch it run in the TUI.

Before this mode is released, a security specialist reviews these
checks (R16, R17).

### Repository addresses

A controller that serves a control plane beyond this machine clones a
repository only from an address that you allow on this computer. The
setting `controller.local.remote_repositories` chooses how. Set it on this
computer: the flag `--remote-repositories` wins over
`NARSOR_CONTROLLER__LOCAL__REMOTE_REPOSITORIES`, which wins over the
configuration file. The server cannot change it. The controller prints the
mode at start.

| Mode | What a task does |
| --- | --- |
| `approve` (default) | Waits until each repository address it clones is approved on this computer. |
| `trust` | Clones every address that the server sends, from any host this computer can reach. |

Both modes keep the other checks of this section: the clone uses none of
your git setup, the task inherits none of your logins, and your HOME and
harness logins need `--accept-host-home`.

```mermaid
flowchart LR
    spec["launch spec<br/>from the server"] --> form{"https:// or SSH?"}
    form -- no --> refused["the task stops"]
    form -- yes --> mode{"mode"}
    mode -- trust --> clone["host keys, clone"]
    mode -- approve --> ok{"address<br/>approved?"}
    ok -- yes --> clone
    ok -- no --> wait["the task waits;<br/>address listed as waiting"]
    wait -- "you approve it" --> clone
    class clone focal
    class form,mode,ok,wait narsor
    class spec,refused ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

Approve, list and withdraw the addresses on this computer:

```console
$ narsor-cli repository-address list
$ narsor-cli repository-address approve 'https://git.example.com/team/api.git'
$ narsor-cli repository-address withdraw 'https://git.example.com/team/api.git'
```

| Where | What you see when a task waits |
| --- | --- |
| The controller's standard error, once for each new address | `narsor-controller: a task needs repository address '<address>' (<host and port>), which is not approved on this computer; the task waits. Approve it with: narsor-cli repository-address approve '<address>'` |
| The task's status detail | `waiting for approval of '<address>' on the controller's computer` |
| `narsor-cli repository-address list` | The approved addresses and the waiting ones, each with its host and port. |

* An address is the exact text that git gets. Any other text is another
  address: a trailing `/`, another case, or `ssh://` for an approved
  `https://` address. Approve the address as the controller prints it.
* In the `approve` mode, an `https://` address with a user name or a
  password in it (`https://user@host/…`) is refused, and the task stops.
* A waiting task is not lost: the controller checks again every 10 s and
  starts the task within seconds of the approval. Every launch checks again,
  so after `withdraw` the next launch of that address waits.
* The controller records the SSH host key of an address only after the
  address is approved.
* The approvals are in
  `{state_root}/narsor-controller-local/repository-addresses.json` (`0600`).
  It keeps the newest 100 waiting addresses. No server or API call writes
  it. `narsor-cli repository-address --state-root DIRECTORY …` names the
  controller's state root (default: that of a controller started by hand,
  `$XDG_STATE_HOME/narsor`).
