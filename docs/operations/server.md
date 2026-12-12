# The control plane: modes, controllers and backends

This page is the reference for the operator of a Narsor control plane
(`narsor-server`): its two modes, the network-mode settings, controller
identities, and a computer used as a backend. The installation steps are in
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
export NARSOR_TOKEN_FILE=~/.cache/narsor/token     # see Tokens for clients below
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

## The local controller of a trusted server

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

## Controller identities

Each controller has its own identity scoped to one backend. A controller
enrolls once with a one-time code that the owner creates
(`narsor-cli controller enroll-code <backend>`, shown once, valid 15 minutes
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
    O->>S: controller enroll-code <backend>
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

`narsor-cli controller list` shows which identity holds each backend's
lease. How to enroll the controller of a Kubernetes instance is in
[The instance chart](instance-chart.md#enroll-the-controller-by-hand); of a
computer, in [A computer as a backend](#a-computer-as-a-backend).

Every controller request is signed (method, path, query, body, timestamp,
nonce); the control plane and the controller clocks must agree within
**±60 seconds**.

### Rotation and compromise

* **Rotation.** The controller can replace its key
  (`POST /controller/v1/key`, signed with the old key and proven by the new
  one); the old key stops working at once. Re-enrolling with a new code and
  revoking the old identity is equally valid.
* **Revocation.** `narsor-cli controller revoke <controller-id>` ends the
  identity and fences its lease immediately; queued tasks of that backend
  show `controller offline` until another controller holds the lease.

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

The launch spec of a task (workflow, images, secrets by reference,
profile) comes only from the owner's catalogue and requests, sealed by a
digest when the task is created. Neither a controller nor a runner can
change it.

No launch spec is mounted into a workload: the launch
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

## A computer as a backend

A network control plane can run tasks on a computer — a laptop, a
workstation — with `narsor-controller local` started there by hand. The
controller only opens outbound connections, so the computer needs no open
port. **Read this first:** the runner runs every task as the computer's user,
without a container. Whoever controls the server can then run any program on
that computer and read every file its user can read. Use it only with a
server you control, and keep the computer's user free of what tasks must not
see.

The setup steps (register the backend, create the code, start the
controller) are in
[Install a network server](../install/server.md#4-connect-a-workstation-controller).
The rest of this section describes what the controller allows.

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

Before this mode is released, a security specialist reviews these
checks (R16, R17).
