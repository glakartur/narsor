# Configuration

The configuration file, how settings are layered, and where Narsor keeps its data on disk. Architectural background is in [the architecture decisions](../dev/architecture.md).

## Configuration

Every setting has a value built into the binary, so narsor runs with no
configuration at all. What a setting is worth is decided **per setting**, and
the first of these that provides one wins:

| # | Layer | Source shown as |
|---|-------|-----------------|
| 1 | a command-line flag | `flag (--root)` |
| 2 | an environment variable | `env (NARSOR_SERVER__MODE)` |
| 3 | the configuration file | `file (/etc/narsor/config.yaml)` |
| 4 | the value built into the binary | `built-in` |

Per setting, not per file: a file that sets one key does not displace a flag
that sets another. The only setting with a flag is `global.root` (`--root`).

### Where the file is looked for

One file, found by cascade, first hit wins. The files are **not merged** — a
file that loses is shadowed whole:

| # | Where | Source shown as |
|---|-------|-----------------|
| 1 | the path given with `--config` | `flag` |
| 2 | `$XDG_CONFIG_HOME/narsor/config.yaml` (then `.yml`), else `$HOME/.config/narsor/…` | `user` |
| 3 | `/etc/narsor/config.yaml` (then `.yml`) | `system` |

`/etc/narsor/` is the intended mount point of a Kubernetes ConfigMap. The data
directory is deliberately **not** a step of the cascade: the file cannot live
in the directory it configures.

No file in any of those places is a normal, silent state. An **empty** file is
also valid, and means every value is the built-in one — `config show` then
reports that file as the one in force while every source reads `built-in`,
which looks contradictory and is correct.

A candidate that exists but is not a readable file — a directory mounted over
the path, a symbolic link with no target, a mode that denies the read — stops
the start with a message naming the path and the reason. These are the ways a
ConfigMap arrives broken, and running silently on built-in values while a file
sits right there is the failure this layer exists to prevent.

### The tree of sections

The file is a tree. Each top-level key (a **root**) is a section, and each
section belongs to one program:

| Section | Read by |
|---|---|
| `global` | every program |
| `server` | `narsor-server` (the daemon); `server.state` and `server.catalog` also by `narsor-cli`, `narsor` and `narsor-web`; `server.observer.secrets_dir` (`secret set`) also by `narsor-cli` |
| `controller` | `narsor-controller local` |
| `runner` | `narsor-runner` |
| `tui` | `narsor` and `narsor-cli` (which hosts the `tui` command) |
| `web` | `narsor-web` |
| `cli` | `narsor-cli`; it has no settings yet |
| `client` | the clients: `narsor`, `narsor-cli` and `narsor-web` |

**Section ownership.** A program reads `global` and its own sections, and
nothing else, with named exceptions: the clients (`narsor-cli`, `narsor`,
`narsor-web`) read the `client` section, `server.state` (to find the local daemon in `state/run/`) and `server.catalog` (the default of `client.catalog`), `narsor-cli`
reads `server.observer.secrets_dir`
(for `secret set --runtime automation`), and `narsor-cli` reads the whole `tui` section. A program checks only what it reads, so an
error in the `web` section does not stop the server or a runner, and an error
in `global` stops every program. Each setting has exactly one place in the
tree: there is no inheritance between sections. A group of settings that
belongs to one feature (`server.oidc`, `server.tls`, `server.observer`) has
its own level; `server.observer` has an explicit switch, `enabled`.

```yaml
# ~/.config/narsor/config.yaml — every key is optional
global:
  root: /srv/narsor            # the base directory; --root sets it
  log_level: info              # off, error, warn, info, debug, trace; RUST_LOG wins
server:
  catalog: catalog             # relative to global.root: /srv/narsor/catalog
  state: state                 # executions, discovery file, the registry
  work: /var/tmp/narsor        # absolute: used as is
  agent_harness: claude-code   # for an agent action that names none (unless `narsor-cli harness default set` overrides it)
  max_concurrent_tasks: 10     # tasks processed at once across the server; `none` removes the limit; *Limit* in the TUI view menu changes it until the daemon restarts
  local_workspace_roots: []    # host directories a local workspace may come from
  defaults:
    profile: default           # the profile a new task uses when it names none
  mode: network                # trusted (built-in: loopback, local token) or network (OIDC behind a TLS proxy)
  controller: local            # local (the server starts its own controller) or external (one enrolls from outside); network mode needs it
  bind: 0.0.0.0:8080           # what the TLS proxy connects to
  owner_subject: ""
  owner_claim: sub             # the claim of the owner rule; network mode only
  owner_value: ""              # the owner rule's value; empty: no rule (not with owner_subject)
  owner_match: first_binding   # first_binding or every_request
  cors_allowed_origins: []
  oidc:                        # network mode only; trusted mode refuses it
    issuer: https://login.example.com/realms/dev
    audience: narsor-api
  tls:                         # network mode only; trusted mode refuses it
    termination: proxy
    trusted_proxies: [10.0.0.12]
  observer:
    enabled: false             # true runs the automations
    placement: ""              # server or task_image; empty follows the controller
    server_url: ""
    secrets_dir: ""            # empty: narsor-automation-secrets/ in server.state
    script_user: ""
    insecure_same_user: false
controller:
  local:
    home: host                 # host or private: the HOME of local tasks' tools
    codex_home: ""
    claude_config_dir: ""
    claude_profile_source: ""
    mode: process              # process (built-in: on the host) or docker (in a container; needs the local daemon, HOME is private); a network server's own controller: docker
    insecure_process_mode: false   # true lets a network server's own controller run tasks in the process mode
    workspace_roots: []        # not set: server.local_workspace_roots; a list set here counts, even an empty one
    catalog: ""                # where profiles/ and the runtime definitions runtime/ are; empty: server.catalog
    remote_repositories: approve   # with a server on another machine: approve (each repository address on this computer) or trust
runner:
  agent_args:                  # by harness (claude, codex, opencode, copilot); only the running harness's list is added to its command
    claude:                    # one list item is one argument, spaces included; win over Narsor's own values of the same flag
      - --dangerously-skip-permissions
      - --effort
      - high
  conductor:
    model: medium              # the model tier the conductor runs on (small, medium, large, max); empty is the harness's default
    effort: low                # the effort the conductor runs with (low, medium, high, max); empty is the harness's default
tui:
  refresh_interval: 10s        # how often the TUI re-reads the daemon; `none` turns it off
web:
  bind: 127.0.0.1:8484         # loopback only
  upstream: local              # `local` (the local daemon) or the server's URL
  token: server                # `server` (its own token) or `passthrough` (the browser's)
  image_check: true            # narsor-web checks the runtime images for updates; false next to a server
client:
  catalog: catalog             # your catalogue folder on this computer; not set: the folder of server.catalog
  image:
    check_interval: 24h        # how often the clients check each runtime image at most; `off`: only a manual check
    registry: ""               # the registry prefix the runtime images are pushed to, for example registry.example/team
```

> **Warning — an unknown root is ignored.** A top-level key that is not a
> section (a typo such as `sever:`, or a flat key of the old layout such as
> `server_mode:`) is skipped without an error, and every setting it was meant
> to set keeps its built-in value. Inside a section a program reads, an
> unknown key is an error that names its full path (`server.oidc.isuer`).
> Check the file with `narsor-cli config show`: a value you set that shows
> the source `built-in` did not arrive.

`narsor-server`, `narsor-web`, `narsor`, `narsor-cli` and
`narsor-controller local` also write a **warning at start** (not an
error) when the file has a top-level key, or the environment has a variable,
with the name of an old flat setting (see
[the table below](#old-and-new-names)). The warning names each old name and
its new one; the program still starts on the values it found.

### The settings

| Path | Variable | Built-in |
|---|---|---|
| `global.root` | `NARSOR_GLOBAL__ROOT` (flag `--root`) | `./.narsor` |
| `global.log_level` | `NARSOR_GLOBAL__LOG_LEVEL` | `off` |
| `server.catalog` | `NARSOR_SERVER__CATALOG` | `.` (the root) |
| `server.state` | `NARSOR_SERVER__STATE` | `state` (below the root) |
| `server.work` | `NARSOR_SERVER__WORK` | `work` (below the root) |
| `server.agent_harness` | `NARSOR_SERVER__AGENT_HARNESS` | `claude-code` |
| `server.max_concurrent_tasks` | `NARSOR_SERVER__MAX_CONCURRENT_TASKS` | `1` |
| `server.slot_release_grace_secs` | `NARSOR_SERVER__SLOT_RELEASE_GRACE_SECS` | `300`. How long a task that waits for input or failed keeps its slot. A period is 1 to 86400 seconds (a number, or `5m`, `2h`); it is read at start. |
| `server.slot_release_read_extension_secs` | `NARSOR_SERVER__SLOT_RELEASE_READ_EXTENSION_SECS` | `180`. How much a read of the task's details adds to that wait. |
| `server.slot_reader_idle_secs` | `NARSOR_SERVER__SLOT_READER_IDLE_SECS` | `120`. The idle time after which a reader no longer extends the wait. |
| `server.usage_wait_retry_secs` | `NARSOR_SERVER__USAGE_WAIT_RETRY_SECS` | `900`. How long a task that stopped on a usage limit without a reset time waits before it is tried again. |
| `server.usage_wait_margin_secs` | `NARSOR_SERVER__USAGE_WAIT_MARGIN_SECS` | `60`. The margin after a reported usage-limit reset before the task resumes. |
| `server.defaults.profile` | `NARSOR_SERVER__DEFAULTS__PROFILE` | `default` |
| `server.local_workspace_roots` | `NARSOR_SERVER__LOCAL_WORKSPACE_ROOTS` | empty |
| `server.mode` | `NARSOR_SERVER__MODE` | `trusted` |
| `server.controller` | `NARSOR_SERVER__CONTROLLER` (`local` or `external`) | empty: `local` in trusted mode, which refuses `external`; network mode refuses to start without it. `local`: the server starts its own local controller (in network mode on a loopback listener of its own, in the Docker work mode unless `controller.local.mode` says otherwise). `external`: a controller enrolls from outside; tasks wait as "controller offline" until one does. |
| `server.bind` | `NARSOR_SERVER__BIND` | `127.0.0.1:0` |
| `server.internal.bind` | `NARSOR_SERVER__INTERNAL__BIND` | empty (no internal listener; network mode only) |
| `server.owner_subject` | `NARSOR_SERVER__OWNER_SUBJECT` | empty |
| `server.owner_claim` | `NARSOR_SERVER__OWNER_CLAIM` | `sub` (see [The owner](../operations/server.md#the-owner)) |
| `server.owner_value` | `NARSOR_SERVER__OWNER_VALUE` | empty: no owner rule (network mode only; not with `server.owner_subject`) |
| `server.owner_match` | `NARSOR_SERVER__OWNER_MATCH` | `first_binding` (or `every_request`) |
| `server.cors_allowed_origins` | `NARSOR_SERVER__CORS_ALLOWED_ORIGINS` | empty |
| `server.oidc.issuer` | `NARSOR_SERVER__OIDC__ISSUER` | empty |
| `server.oidc.audience` | `NARSOR_SERVER__OIDC__AUDIENCE` | empty |
| `server.oidc.client_id` | `NARSOR_SERVER__OIDC__CLIENT_ID` | empty (no login configuration is published; network mode only). The public OIDC client id `narsor-cli auth login` uses. |
| `server.oidc.client_scopes` | `NARSOR_SERVER__OIDC__CLIENT_SCOPES` | empty (the login asks for `openid offline_access`). A list of scopes. |
| `server.oidc.client_extra_params` | `NARSOR_SERVER__OIDC__CLIENT_EXTRA_PARAMS` | empty. A list of `key=value` authorization parameters (for example `audience=https://narsor.example.com`); a value cannot hold a comma. |
| `server.oidc.client_redirect_uri` | `NARSOR_SERVER__OIDC__CLIENT_REDIRECT_URI` | empty (`http://127.0.0.1/callback` on an ephemeral port). A loopback `http://` URI with a path. |
| `server.tls.termination` | `NARSOR_SERVER__TLS__TERMINATION` | `none` |
| `server.tls.trusted_proxies` | `NARSOR_SERVER__TLS__TRUSTED_PROXIES` | empty |
| `server.bootstrap_enrollment.name` | `NARSOR_SERVER__BOOTSTRAP_ENROLLMENT__NAME` | empty. The name the bootstrap-enrolled controller identity gets. |
| `server.bootstrap_enrollment.code_file` | `NARSOR_SERVER__BOOTSTRAP_ENROLLMENT__CODE_FILE` | empty (no bootstrap enrollment; network mode only). The file with the pre-shared code the server's first controller enrolls with; read at start only while the server has no controller. |
| `server.gateway_secret_file` | `NARSOR_SERVER__GATEWAY_SECRET_FILE` | empty (no internal status routes). The file with the secret the platform gateway and `narsor-admin` send to `/internal/v1/bootstrap-status` and `/internal/v1/sleep-status`; read on every request. |
| `server.observer.enabled` | `NARSOR_SERVER__OBSERVER__ENABLED` (`false` or `true`) | `false` |
| `server.observer.placement` | `NARSOR_SERVER__OBSERVER__PLACEMENT` (`server` or `task_image`) | empty: the controller runs the worker if it can, else the server (see [Where the worker runs](../operations/observer-worker.md#where-the-worker-runs)) |
| `server.observer.server_url` | `NARSOR_SERVER__OBSERVER__SERVER_URL` | empty (the server's own address) |
| `server.observer.secrets_dir` | `NARSOR_SERVER__OBSERVER__SECRETS_DIR` | empty: `narsor-automation-secrets/` in `server.state`. The values of the automations' secrets and the fetch secrets of catalog sets; `narsor-cli secret set <name> --runtime automation` writes there. |
| `server.observer.script_user` | `NARSOR_SERVER__OBSERVER__SCRIPT_USER` | empty |
| `server.observer.insecure_same_user` | `NARSOR_SERVER__OBSERVER__INSECURE_SAME_USER` (`false` or `true`) | `false` |
| `controller.local.home` | `NARSOR_CONTROLLER__LOCAL__HOME` | `host` |
| `controller.local.codex_home` | `NARSOR_CONTROLLER__LOCAL__CODEX_HOME` | empty |
| `controller.local.claude_config_dir` | `NARSOR_CONTROLLER__LOCAL__CLAUDE_CONFIG_DIR` | empty |
| `controller.local.claude_profile_source` | `NARSOR_CONTROLLER__LOCAL__CLAUDE_PROFILE_SOURCE` | empty |
| `controller.local.mode` | `NARSOR_CONTROLLER__LOCAL__MODE` (`process` or `docker`) | `process`; `docker` for the local controller of a network server |
| `controller.local.engine` | `NARSOR_CONTROLLER__LOCAL__ENGINE` (`docker` or `podman`) | `docker`: the container engine of the Docker work mode; see [Podman](local-docker.md#podman) |
| `controller.local.insecure_process_mode` | `NARSOR_CONTROLLER__LOCAL__INSECURE_PROCESS_MODE` (`false` or `true`) | `false`. `true` lets the local controller of a network server run tasks in the `process` work mode: a task then runs as the server's account and can read the server's state, other tasks and the automation secrets. Without it such a server refuses to start. |
| `controller.local.workspace_roots` | `NARSOR_CONTROLLER__LOCAL__WORKSPACE_ROOTS` | empty: a controller the server starts uses `server.local_workspace_roots`. The host directories a task of this controller may use as its workspace. |
| `controller.local.catalog` | `NARSOR_CONTROLLER__LOCAL__CATALOG` | empty: a controller the server starts uses `server.catalog`. The catalogue directory the controller reads `profiles/` from when it assembles a task's environment, and `runtime/runtime-runner.yaml` or `runtime/runtime-automation.yaml` from when it checks a `home` source of a published image. `narsor-controller local image check` and `build` read the runtime definitions there too, else in `server.catalog`. A controller started by hand has no other source: without this setting it cannot assemble an environment, and each task stops at start with a problem that names the setting. |
| `controller.local.remote_repositories` | `NARSOR_CONTROLLER__LOCAL__REMOTE_REPOSITORIES` (`approve` or `trust`; flag `--remote-repositories`) | `approve`. Used only by a controller that serves a server on another machine: `approve` makes a task wait until each repository address it clones is approved on this computer, `trust` clones every address that server sends. See [Repository addresses](../operations/server.md#repository-addresses). |
| `runner.agent_args` | `NARSOR_RUNNER__AGENT_ARGS` (a mapping as YAML text; see below) | empty |
| `runner.conductor.model` | `NARSOR_RUNNER__CONDUCTOR__MODEL` | empty |
| `runner.conductor.effort` | `NARSOR_RUNNER__CONDUCTOR__EFFORT` | empty |
| `tui.refresh_interval` | `NARSOR_TUI__REFRESH_INTERVAL` | `10s` |
| `web.bind` | `NARSOR_WEB__BIND` | `127.0.0.1:8484` |
| `web.upstream` | `NARSOR_WEB__UPSTREAM` | `local`; when not set, `client.server` when that is set. |
| `web.token` | `NARSOR_WEB__TOKEN` | `server` |
| `web.image_check` | `NARSOR_WEB__IMAGE_CHECK` (`false` or `true`) | `true`: `narsor-web` checks the image of each runtime for updates on its own and offers the build. |
| `client.server` | `NARSOR_CLIENT__SERVER` | empty (the local daemon). The server `narsor` and `narsor-cli` use when there is no `--server` or `NARSOR_SERVER`, and `narsor-web` when `web.upstream` is not set. `https://` (plain `http://` only for a loopback host). `narsor-cli auth login --server` saves it; see [Save the server](connecting.md#save-the-server). |
| `client.catalog` | `NARSOR_CLIENT__CATALOG` | not set: the folder of `server.catalog`. Your catalogue folder on this computer, relative to `global.root` or absolute. `narsor`, `narsor-cli` and `narsor-web` compare it with the approved catalogue of the instance. One folder belongs to one instance. |
| `client.image.check_interval` | `NARSOR_CLIENT__IMAGE__CHECK_INTERVAL` | `24h`. How often `narsor`, `narsor-cli` and `narsor-web` check each runtime image for updates at most; `off` turns the automatic check off. |
| `client.image.registry` | `NARSOR_CLIENT__IMAGE__REGISTRY` | empty. The registry prefix (for example `registry.example/team`) the runtime images are pushed to when the instance needs a registry image. No credentials: the push uses your own `docker login`. |

**Environment variables.** The name of a setting's variable is `NARSOR_`
plus the segments of its path in capitals, joined by `__` (two
underscores): `server.oidc.issuer` is `NARSOR_SERVER__OIDC__ISSUER`. A list
is written comma-separated (`NARSOR_SERVER__TLS__TRUSTED_PROXIES=10.0.0.12,10.0.0.13`),
and `runner.agent_args` as YAML text, which can be block YAML on several
lines:

```bash
export NARSOR_RUNNER__AGENT_ARGS='claude:
  - --effort
  - high'
```

A program reads only the variables of its own sections, so a bad
`NARSOR_WEB__BIND` does not stop the server. The file that `narsor-cli init`
writes names the variable of each setting in an `Env:` comment above it
(`# Env: NARSOR_CONTROLLER__LOCAL__HOME`). The `NARSOR_*` variables that are
not settings (`NARSOR_SERVER`, `NARSOR_TOKEN`, `NARSOR_TOKEN_FILE`,
`NARSOR_TOKEN_COMMAND`, `NARSOR_CONTROL_PLANE`, `NARSOR_ENROLLMENT_CODE`, …)
are not part of the tree and keep their names.

The `server.mode`, `server.oidc` and `server.tls` settings are described in
[The control plane](../operations/server.md#network-mode).
In network mode the server needs `server.oidc.issuer`,
`server.oidc.audience`, `server.tls.termination: proxy` and
`server.tls.trusted_proxies`. In trusted mode the server refuses these
settings when they are set, because it would ignore them.

The `web` section is read by `narsor-web`, the server of the
[browser interface](web.md): where it listens (loopback only), the server it
passes the API to (`local` = the local daemon, or the server's URL), and
whose token goes to that server (`server` = its own, `passthrough` = the
browser's). `web.token` is this choice of mode, not a token.

The `server.observer` group enables the observer worker, which runs the
scripts of the catalogue's automations. The server or a controller runs it; see
[Where the worker runs](../operations/observer-worker.md#where-the-worker-runs).
`server.observer.secrets_dir` is one flat directory with one file per secret
name (`{secrets_dir}/{name}`), accessible to its owner only (`0700`). Which
script gets which secret is in
[Secrets](../operations/observer-worker.md#secrets). The automations
and queues themselves are files of the catalogue (`{catalog}/automations/`,
`{catalog}/queues/`), not settings.

The `controller` section holds the HOME settings and the work mode of
`narsor-controller local`. The controller that a trusted-mode server starts reads the same file
that the server found, and gets only the server's `NARSOR_GLOBAL__*` and
`NARSOR_CONTROLLER__*` variables; the server checks the `controller` section
before it starts and refuses to start on its errors.

`controller.local.mode` sets how a local task's runner runs: `process` (a
process on the host) or `docker` (a container on the local container
engine, `controller.local.engine`: rootful Docker or Podman).
The controller reads it when it starts. In Docker mode the HOME of the tools
is always the private HOME on task storage: when `controller.local.home` is
not set, Docker mode uses `private`; an explicitly set
`controller.local.home: host` (or `--home host`) with `mode: docker` stops
the controller and the server. Docker mode needs the local daemon as the
control plane: a controller started by hand for a control plane beyond this
machine refuses to start in Docker mode.
The controller builds no image itself: it runs the images the
owner published (see [The runtime images](task-image.md);
`client.image.check_interval` sets how often a client checks it for
updates). `controller.local.docker.update_interval` is not read; a
configuration that still sets it gets a warning at start that names
`client.image.check_interval`. See [Local tasks in Docker](local-docker.md)
for the definitions of the runtimes, the token store and the limits of
the Docker mode, and
[An external local controller](../operations/server.md#an-external-local-controller)
for a controller started by hand.

The local controller that a **network** server starts runs tasks in the
Docker mode when `controller.local.mode` is not set. The `process` mode
needs the consent `controller.local.insecure_process_mode: true`, because a
task then runs as the server's account and can read the server's state,
other tasks and the automation secrets. Without the consent the server does
not start and names the setting.

For Kubernetes runners, put `NARSOR_RUNNER__AGENT_ARGS` in the controller
ConfigMap (`narsor-controller-config`). The controller forwards this one key
to the runner as an environment variable; it does not parse or rewrite the
mapping. Each list item remains one argument, including items containing
spaces.

An **empty** variable counts as unset, because that is how Kubernetes renders
an unset key of a ConfigMap.

`COPILOT_CLI_PATH` is not a setting either. It names the GitHub Copilot CLI
that the `github-copilot` harness starts; without it the runner uses
`copilot` on `PATH`. See [Agents](agents.md).

`RUST_LOG` beats `NARSOR_GLOBAL__LOG_LEVEL`: it takes full `tracing`
directives such as `narsor::engine=debug`, where the setting takes a bare
level, and the sharper instrument should not lose. `config show` names
whichever one took effect.

`ORCHESTRATOR_ACTION_ID` exists alongside the `NARSOR_` prefix and is **not** a
setting: it is the idempotency key handed to workflow scripts, so it will not
appear in `config show` and it did not change name.

Secrets are not kept in this file and not handled by it (D16): they come from
the environment, or from a mounted `.env`.

### Directories relative to the root

`global.root` (`--root`, built-in `./.narsor`) is the base directory of the
installation. The three directories of the server are resolved against it:

| `server.state` | Result with `global.root: /srv/narsor` |
|---|---|
| not set (built-in `state`) | `/srv/narsor/state` |
| `.` | `/srv/narsor` |
| `/var/lib/narsor-state` | `/var/lib/narsor-state` |

The same rule applies to `server.catalog`, `server.work` and `client.catalog`. A relative value
is joined to the root, an absolute value is used as is. `--root` sets
`global.root` only, so `--root /x` with nothing else puts the catalogue at
`/x`, the state root at `/x/state` and the work root at `/x/work`. The clients resolve `server.state` the same
way to find the local daemon. `config show` shows the joined path; its
source is the source of the directory's own key.

### Removed settings

`server.defaults.backend` and `server.bootstrap_enrollment.backend` are
removed: a server has exactly one controller, and `server.controller` says
which one runs its tasks. A file or a variable that still sets one is not
an error: the server ignores the value silently.

### Old and new names

Before the tree, the file was a flat list of keys and each variable was
`NARSOR_` plus the key in capitals. Those names are **ignored** now: there is
no transition period. See [Updates](../operations/updates.md#update-to-the-hierarchical-configuration-file)
for the upgrade steps.

| New path | Old flat key | Read by |
|---|---|---|
| `global.root` | (new; `--root`) | all |
| `global.log_level` | `log_level` | all (used by `narsor-cli`, `narsor`, `narsor-server`) |
| `server.catalog` | `catalog_dir` | server; cli, tui, web |
| `server.state` | `state_dir` | server; cli, tui, web |
| `server.work` | `work_dir` | server |
| `server.agent_harness` | `agent_harness` | server |
| `server.max_concurrent_tasks` | `max_concurrent_tasks` | server |
| `server.defaults.profile` | `default_profile` | server |
| `server.local_workspace_roots` | `local_workspace_roots` | server |
| `server.mode` | `server_mode` | server |
| `server.bind` | `server_bind` | server |
| `server.internal.bind` | (new) | server |
| `server.oidc.issuer` | `oidc_issuer` | server |
| `server.oidc.audience` | `oidc_audience` | server |
| `server.owner_subject` | `owner_subject` | server |
| `server.owner_claim` | (new) | server |
| `server.owner_value` | (new) | server |
| `server.owner_match` | (new) | server |
| `server.tls.termination` | `tls_termination` | server |
| `server.tls.trusted_proxies` | `trusted_proxies` | server |
| `server.cors_allowed_origins` | `cors_allowed_origins` | server |
| `server.bootstrap_enrollment.name` | (new) | server |
| `server.bootstrap_enrollment.code_file` | (new) | server |
| `server.gateway_secret_file` | (new) | server |
| `server.observer.enabled` | `observer_worker` (`on`/`off`, now `true`/`false`) | server |
| `server.observer.placement` | (new) | server |
| `server.observer.server_url` | `observer_worker_server` | server |
| `server.observer.secrets_dir` | `observer_secrets_dir` | server |
| `server.observer.script_user` | `observer_script_user` | server |
| `server.observer.insecure_same_user` | `observer_insecure_same_user` | server |
| `controller.local.home` | `local_home` | controller |
| `controller.local.codex_home` | `local_codex_home` | controller |
| `controller.local.claude_config_dir` | `local_claude_config_dir` | controller |
| `controller.local.claude_profile_source` | `local_claude_profile_source` | controller |
| `runner.agent_args` | `agent_args` | runner |
| `runner.conductor.model` | `conductor_model` | runner |
| `runner.conductor.effort` | `conductor_effort` | runner |
| `tui.refresh_interval` | `tui_refresh_interval` | tui, cli |
| `web.bind` | `web_bind` | web |
| `web.upstream` | `web_upstream` | web |
| `web.token` | `web_token` | web |
| (removed) | `agent_timeout`, `escalation_threshold` | nobody |

The old variable of each key was `NARSOR_` plus the key in capitals
(`server_mode` was `NARSOR_SERVER_MODE`, now `NARSOR_SERVER__MODE`; the
runner's `NARSOR_AGENT_ARGS` is now `NARSOR_RUNNER__AGENT_ARGS`).
`agent_timeout` and `escalation_threshold` were removed, not moved: nothing
read them.

### Seeing what is in force

```bash
narsor-cli config show                  # a table: setting, value, source, programs
narsor-cli config show --format json    # the same, for a script
```

`config show` lists every setting of every program installed next to
`narsor-cli`. `narsor-cli` checks its own sections itself, and runs every
other program (`narsor-server`, `narsor-web`, `narsor`, `narsor-runner`,
`narsor-controller`) in its **check mode**: the program resolves its own
sections from the same file (`--config` is passed on, and `--root` to the
programs that have it), runs its own rules, prints the result and exits
without starting anything. The table merges the results, grouped by section;
a setting that several programs read with the same value is one row naming
them all. Below the table, each program has a status: `ok`, `errors: N
problem(s)`, `not installed` (not an error) or `failed to run`.

```
SETTING                       VALUE                    SOURCE    READ BY
[global]
global.root                   /srv/narsor              file      narsor-cli, narsor-server, narsor-web, narsor, narsor-runner, narsor-controller
global.log_level              info                     file      narsor-cli, narsor-server, narsor-web, narsor, narsor-runner, narsor-controller
[server]
server.catalog                /srv/narsor              built-in  narsor-cli, narsor-server, narsor-web, narsor
server.state                  /srv/narsor/state        file      narsor-cli, narsor-server, narsor-web, narsor
…
server.mode                   network                  file      narsor-server
server.oidc.issuer            https://idp.example.com  file      narsor-server
server.oidc.audience                                   built-in  narsor-server
                              error: server.mode is 'network' but server.oidc.audience is not set; …
…
[web]
web.bind                      (error)                  -         narsor-web
                              error: Configuration file '/home/you/.config/narsor/config.yaml', key 'web.bind': 'bad' is not host:port (for example 127.0.0.1:7400)
web.upstream                  local                    built-in  narsor-web
web.token                     server                   built-in  narsor-web

file: /home/you/.config/narsor/config.yaml
shadowed: /etc/narsor/config.yaml

BINARY             STATUS
narsor-cli         ok
narsor-server      errors: 3 problem(s)
narsor-web         errors: 1 problem(s)
narsor             ok
narsor-runner      ok
narsor-controller  not installed
```

Every setting is listed, including the ones nobody touched: the question is
what is in force, not what was changed. The JSON output (`version: 2`) has the
settings as a list of rows (`path`, `value`, `source`, `error`, `sensitive`,
`binaries`), the errors that mark no row, and the status of each program.

Each program also accepts the hidden flag `--check-config` and prints its own
check as one JSON document; this is what `config show` runs. It exits 0 when
its sections hold up and 1 when they do not, and starts nothing:

```bash
narsor-server --config /etc/narsor/config.yaml --check-config
```

### When the file does not hold up

Each program checks `global` and its own sections when it starts: values out
of range, an unknown key inside one of its sections, a section or a group
written as a single value, and the rules between settings (network mode
needs `server.oidc.*` and `server.tls.*`, and trusted mode refuses them; the
settings that a [worker of the server's own](../operations/observer-worker.md#enable-the-worker)
needs). A file that exists but is unreadable or
malformed, or a problem in the program's own sections, stops that program
with exit code 1, with every fault reported at once with its full path. The
server runs these checks before it binds its API.

`config show` is the single exception. It still prints the whole table, marks
the keys that did not hold up, and exits 1 — a diagnostic tool that stops
working in the situation it exists for is no tool at all. The exception does
not extend to a `--config` path that is not there: that is a usage error (exit
code 2) for every command including this one.

### Coming from an older checkout

The application used to be called `orchestrator`, and the rename was a clean
cut: the old paths are not read as a fallback. If you have data or workflows
under the old names, move them once:

```bash
mv ./.orchestrator ./.narsor
mv ~/.config/orchestrator ~/.config/narsor
```

### What is a contract

The `NARSOR_` prefix, the cascade paths, the `config show` command and the
shape of its JSON are treated as a contract. The JSON carries a `version`
number so that a later change of shape is a recognisable change rather than a
breakage. The move to the tree of sections broke the names of the settings and
their variables on purpose, and raised the JSON to `version: 2`; see
[Updates](../operations/updates.md#update-to-the-hierarchical-configuration-file).

---

## The on-disk layout

`server.state` and `server.work` are **roots**, not directories of one
program. Each program appends only its own name to them and keeps its files
there: `state/<program>/` and `work/<program>/`. The catalogue
(`server.catalog`, the root by default) holds the workflow definitions, the
repository registry and the other catalogue files. With the built-in values
(`global.root`, `--root`, `./.narsor` by default):

```text
{root}/                              # the catalogue (server.catalog)
├── state/                           # the state root (server.state)
│   ├── run/                         # 0700: the meeting place of the server and its clients
│   │   ├── daemon.json              # discovery: address, token, pid (0600)
│   │   ├── daemon.lock              # autostart lock (+ daemon.lock.guard)
│   │   └── narsor-server.log        # output of a server that a client started
│   ├── narsor-server/               # narsor-server
│   │   ├── auth/                    # installation owner, claim code
│   │   ├── orchestration/           # task records and events, leases, controllers, enrollments
│   │   ├── materials/               # task materials
│   │   ├── observer-queues/         # queue entries, automation state
│   │   ├── catalogue/               # approved catalogue versions, the instance id
│   │   ├── agent-harness.json       # the default harness selection
│   │   ├── task-image.json          # the published record of runtime-runner
│   │   ├── automation-image.json    # the published record of runtime-automation
│   │   └── daemon.instance.lock     # held by the running server
│   ├── narsor-controller-local/     # the local controller (narsor-controller local)
│   │   ├── credential(.lock)        # its identity, written at enrollment
│   │   ├── controller-id            # label of the Docker images it builds
│   │   ├── secrets/                 # token store of the tasks (`secret set --runtime runner`), 0700
│   │   ├── ssh/known_hosts          # SSH host keys of task clones (Docker mode, or a server on another machine)
│   │   ├── repository-addresses.json  # approved and waiting repository addresses (a server on another machine), 0600
│   │   ├── images/                  # task image cache entries of tasks from older versions
│   │   └── tasks/{task_id}.json     # last runner kind and image of a task
│   ├── narsor-automation-secrets/   # secrets of the automations (`secret set --runtime automation`), 0700; server.observer.secrets_dir names another place
│   ├── narsor-catalogue/{instance}/ # the approval of the catalogue on this computer, per instance, 0700
│   ├── narsor-image/                # the check of runtime-runner, shared by the clients (see task-image.md)
│   │   └── automation/              # the check of runtime-automation
│   ├── narsor-web/                  # web-session, web-open.html (0600)
│   └── narsor/                      # the TUI: narsor.log, only with RUST_LOG set
└── work/                            # the work root (server.work)
    └── narsor-controller-local/
        ├── storage/{task_id}/       # task storage
        │   ├── state/               # execution history, written by the runner
        │   └── workspace/           # provisioned after scheduler admission
        ├── workloads/{task_id}/     # one directory per live working runner
        └── readers/{task_id}-reader/  # one directory per live read-only runner
```

`narsor-server` runs no workflow and has no work directory. A hand-started
controller (`narsor-controller local`) takes the roots as flags:
`--state-root` (by default `$XDG_STATE_HOME/narsor`) and `--work-root`.

### `state/run/`: the only shared directory

A program reads and writes only its own directories. `state/run/` is the one
exception: each file there has one writer and named readers.

| File | Writer | Readers |
|---|---|---|
| `daemon.json` | `narsor-server` (atomic, `0600`), deleted when it stops | `narsor-cli`, `narsor`, `narsor-web` (they delete a stale one) |
| `daemon.lock`, `daemon.lock.guard` | the client that starts a server (autostart) | the other clients, which wait for it |
| `narsor-server.log` | created by the client that starts a server; the server writes its output | that client, which shows its end when the start fails |

The server and every client create `state/run/` with mode `0700`, tighten a
wider one of the same user, and refuse a symbolic link or a directory of
another user.

### Delegation instead of shared paths

No program spells another program's directory. When a program needs another
one to act on its files, it starts that program with the **roots**, and the
other program finds its own directory:

- `narsor-server` starts the local controller with `--state-root` and
  `--work-root`;
- `narsor-cli secret set`, `narsor-cli image check` and `image build`, the
  TUI and `narsor-web` run `narsor-controller` with `--state-root`;
- `narsor-server` gives its local controller the automations' secrets
  directory with `--automation-secrets-dir`;
- the controller gives each runner the paths of one task only (workload
  directory, task storage, secrets directory).

This version does not read or move the files of an installation older than
this layout. See
[Updates](../operations/updates.md#update-that-removes-the-version-migrations).

Every write of `state.json` and `context.json` is atomic (temporary file in
the same directory, `fsync`, `rename`), and event numbering increases
monotonically without gaps. An interrupted write leaves the previous version
of the file intact.
