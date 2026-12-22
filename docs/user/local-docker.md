# Local tasks in Docker

By default the local controller of a trusted server runs a task's runner
as a process on your host: it runs as your user, sees your whole file system and, with
`controller.local.home: host`, uses your own HOME and logins. The **Docker
work mode** runs the working runner of each local task in a container on the
local Docker daemon instead. The container has only the task's storage and a
few read-only files mounted, a private HOME, and the tools of the task image
that you build from your definition and publish.

The Docker work mode is a setting of the local controller. Nothing changes
for workflows, the TUI, the CLI or the web interface. The local controller
that a network server starts uses the Docker work mode by default (see
[Configuration](configuration.md)).

## Requirements

- Linux with a **rootful** Docker daemon that your user can reach (`docker
  info` works without `sudo`). Rootless Docker and Podman are not supported:
  the controller refuses to start a task on them.
- A trusted local daemon only. Do not point `DOCKER_HOST` at a remote or
  shared daemon: Narsor mounts host paths into the container by their host
  paths.
- The local Narsor daemon as the control plane (trusted mode). A controller
  that serves a control plane beyond this machine refuses the Docker mode.
- An image base with **glibc 2.39 or newer** on the host's architecture
  (Debian 13 "trixie", Ubuntu 24.04 or newer). The runner binary of the host
  is mounted into the container and runs there.

> **Warning — the `docker` group is root on the host.** A user who can talk
> to the Docker daemon can start a privileged container that mounts `/`. Add
> only users to that group whom you would give `sudo`. Narsor's own
> containers are hardened (see [What a container gets](#what-a-container-gets)),
> but that does not limit what the group itself allows.

## Setup

If you chose the `docker` work mode when you installed Narsor (see
[Local tasks: process or Docker](../install/linux.md#local-tasks-process-or-docker),
or `narsor-cli init --role local --local-mode docker`), steps 1 and 3 are
done: the configuration has `controller.local.mode: docker` and the
catalogue has the example task image. Store the Claude Code token (step 2)
and go on with step 4. Until you publish an image, a new task waits in the
queue.

The steps:

1. Define the task image in the catalogue, `{catalog}/runtime/runtime.yaml`
   (see [The task image](#the-task-image)). The example catalogue has one:
   `examples/catalog/runtime/runtime.yaml` with scripts in
   `examples/catalog/runtime/components/`.
2. Store the tokens the components need (see [Tokens](#tokens)):

   ```console
   $ claude setup-token                     # prints a long-lived token
   $ narsor-cli secret set claude-token     # paste it, then Ctrl-D
   ```

3. Turn the mode on in the configuration file and restart the daemon
   (`narsor-cli daemon stop`; the next client command starts it again):

   ```yaml
   controller:
     local:
       mode: docker
   ```

4. Build and publish the task image (see
   [The task image: check, build and publish](task-image.md)):

   ```console
   $ narsor-cli image build
   ```

5. Create a task as usual. Check the settings with
   `narsor-cli config show`.

In Docker mode the HOME of the tools is always the **private HOME** on task
storage. When `controller.local.home` is not set, Docker mode uses
`private`; an explicit `controller.local.home: host` together with
`mode: docker` is an error, and the daemon does not start.

## The task image

The task image is defined once, on your computer, in
`{catalog}/runtime/runtime.yaml` under `task_image`: a base image, a list of
components installed on it, in order, and optionally secrets for every task
of the image. The scripts it names sit beside it, in
`{catalog}/runtime/components/`. `{catalog}` is `controller.local.catalog`,
else `server.catalog`. No controller reads this file: the clients check and
build the image from it and publish the result (see
[The task image: check, build and publish](task-image.md)). The same
definition serves the local Docker mode and Kubernetes.

The keys `bundle` and `task_image.built` are refused with a message that
says to delete them: the runtime bundle comes from the controller, and a
built image is published through the server.

```yaml
# {catalog}/runtime/runtime.yaml
task_image:
  base: debian:trixie-slim
  secrets:                                   # for every task, no component
    - { name: db-password, env: DATABASE_PASSWORD }
  components:
    - name: base-tools                       # [a-z0-9][a-z0-9-]*, unique
      install: components/base-tools.sh      # relative to the runtime/ directory
    - name: claude-code
      install: components/claude-code/install.sh
      version: components/claude-code/version.sh
      secrets:
        - { name: claude-token, env: CLAUDE_CODE_OAUTH_TOKEN }
      home:
        - { from: ~/.claude/skills, to: .claude/skills }
    - name: hello
      install: { inline: "echo hello > /usr/local/share/hello" }
```

- **`base`** — any image reference. The check reads the digest of a tag
  and proposes a build when the tag moves; a base pinned by digest
  (`debian:trixie-slim@sha256:…`) is not checked. A task image without
  components is a ready image: the build only resolves its digest.
- **`install`** — necessary for every component except
  [`narsor-cli`](#the-narsor-cli-component): a shell script, run with `sh` as root during the build, one
  image layer per component. A bare string is a path relative to the
  directory of `runtime.yaml`, `{catalog}/runtime/` (it must stay inside
  it, also through symbolic links); `{ inline: "…" }` is the
  script text itself; `{ set: <prefix>/<component>/<file> }` is a script of a
  [catalog set](catalogue.md#components). A changed script is a change that
  the check reports. A new build affects only new tasks and tasks whose
  environment you refresh (see "Refresh the environment of a task").
- **`version`** (optional) — a script that prints the version to install. It
  runs **on the host**, not in the image, with only `PATH`, `HOME` and
  `LANG`, for at most 60 s; its output (up to 1 KiB) becomes the build
  argument `NARSOR_<NAME>_VERSION` of the component's layer and the
  `NARSOR_COMPONENT_VERSION` variable of its `install` script. A new version
  is a change that the check reports; the build then rebuilds that layer
  and the ones after it. A component without a `version` script is rebuilt
  only when the base or an earlier layer changes.
- **`secrets`** (optional) — token store entries the component needs, each
  delivered as an environment variable (`env: NAME`) or as a file under the
  private HOME (`file: relative/path`). Names such as `PATH`, `LD_*`,
  `NARSOR_*` and the harness API key variables are refused.
- **`task_image.secrets`** (optional) — token store entries that every
  task of the image receives, independent of the components. Use it for a
  value that no installed tool owns, for example a database password for the
  tests a task runs. The entries have the same form and the same rules as the
  secrets of a component. Two entries may not deliver the same environment
  variable or the same file, at the image level or in a component.
- **`home`** (optional) — host files or directories (`from`, absolute or
  starting with `~`) copied into the private HOME (`to`, relative) at every
  start of the runner. They are mounted read-only; a target is replaced as a
  whole each time. A source that does not exist on the host refuses the
  task. `/` and the Docker socket are refused as sources. The local
  controller accepts a `home` source of the published image only when the
  `runtime.yaml` of its own computer names it, and never for a control
  plane beyond this machine. Kubernetes refuses `home`.

### The narsor-cli component

The scripts of [automations](automations.md) call `narsor-cli`. In the local
Docker mode it must be in the task image. Add a component with this name and
without `install`:

```yaml
  components:
    - name: narsor-cli
```

The build copies `narsor-cli` from the directory of the `narsor-controller`
that builds the image to `/usr/local/bin/`. After an update of Narsor on your
computer, the check shows the new version (`narsor-cli 1.4.0 → 1.5.0`). Until
you build again, the image keeps the old one. The program needs glibc 2.39 or
newer. On Kubernetes the component is not necessary: the runtime bundle has
`narsor-cli`, and tasks and scripts use that one.

### The image contract

**The runner's contract.** The runner checks the image before any work, as
on Kubernetes: `/bin/sh`, **`git`** and a **CA bundle** must be present (on
Debian: `apt-get install git ca-certificates`). An image without them fails
the task with a `base_image_contract` problem. A task that clones a
repository over SSH also needs **`ssh`** (Debian: `openssh-client`; see
[Git access](catalogue.md#git-access)). The example's `base-tools`
component installs all three.

The build adds a passwd and group entry for the task user (named `narsor`)
when the base has none, so tools that look up the user work. A ready image
without components must have them itself.

The scripts of the example are a starting point, not a supported
distribution:

- `runtime/components/claude-code/` installs Claude Code system-wide in
  `/usr/local/bin` from the official release bucket (checksum verified) and
  turns its self-update off (`DISABLE_AUTOUPDATER` in
  `/etc/claude-code/managed-settings.json`): the image decides the version.
- `runtime/components/glab/` installs the GitLab CLI from its release
  package.

### Updates

The controller builds no image. A new task runs the task image that the
owner published last. A task keeps the image its environment pins until
`narsor-cli task refresh-env`. A task that pins the sealed definition of an
older Narsor version, and no published image, keeps the image the
controller built for it then. When that image is gone, the task stops with a
problem that says to publish an image and refresh the task's environment.

A **resumed** task runs on the image it last ran on, so a resume never
changes the tools under a running piece of work. A new task gets the
published image. Only a refresh of the task's environment gives an
existing task the new image (see "Refresh the environment of a task").

The clients check the definition for updates and propose a build: see
[The task image: check, build and publish](task-image.md).

When the published image is a registry image that is not in the local
Docker daemon, the controller pulls it in the background, and the task
waits in `Starting`. When the pull fails, the controller tries again:

| The pull fails because… | The controller… | The task… |
|---|---|---|
| the Docker daemon does not answer | pulls again after 60 s, without a limit | waits |
| the registry refuses it (outage, rate limit, `unauthorized`, unknown manifest, …) | pulls again after 15 s, then after a delay that doubles up to 2 minutes, for 15 minutes from the first failure | waits; when the last attempt fails, it ends with a problem that names the image and the registry error |

The controller log shows a warning with the image and the error for every
failed attempt. A failure is not kept: the next start or resume of a task
with that image (by the owner or by the automatic resume) and every new task
with it pull again, with a new 15-minute window. An image that you pull by
hand (`docker pull`) is used at the next check.

Every `docker` call has a deadline: 15 minutes for a pull or a build, 30 s for
the other calls. A call that does not end in time is stopped and counts as a
daemon that does not answer, so the controller tries again later. What a
daemon that does not answer does to tasks is in
[When Docker does not answer](#when-docker-does-not-answer).

### Refresh the environment of a task

A task keeps the environment it was created with. A task without a task
image (for example, one created in the process mode) is refused by the
Docker mode:

```text
the docker work mode needs a task image, and this task has none: publish a
task image (`narsor-cli image build`), then run `narsor-cli task
refresh-env <task>`, or set controller.local.mode to 'process'
```

To fix it, publish a task image, stop the task if it runs, and refresh its
environment:

```console
$ narsor-cli task pause <task>          # only when the task runs
$ narsor-cli task refresh-env <task>
$ narsor-cli task resume <task>
```

The TUI and the web offer the same action as *Refresh environment*. After a
publication they list the stopped tasks on an older image and offer it for
them. Use it also when you publish a new component or secret and want an
existing task to get it.

**What a refresh changes.** The control plane marks the task's pinned
environment for re-assembly and answers that the refresh is requested. At
the next start the controller assembles the environment again from its
current configuration, with the rules of a first start: the published task
image (with its components, tools and secrets), the runtime bundle, the
profile (by the id the task has) and the secret names. The task's
events then record "environment refreshed", with the old and new
environment identity and the difference, or "environment unchanged" when
the configuration gives the same environment. A refreshed task runs the
image that is published at that time, not the image it ran on before.

**What a refresh keeps.** The workflow and its version, the inputs, the
workspace (repositories, branch, commit, git credentials), the resources,
the title and the ticket do not change. The execution continues on the same
task storage from where it stopped.

**When a refresh is refused.**

- The task has a live workload (it runs, starts, is pausing, or the
  controller does not know yet if it still runs): pause it first and wait
  until it stops.
- The task is finished or archived.

A problem of the environment (for example, no published image, or a profile
that no longer exists), or a secret that is not in the token store, does not
refuse the refresh: the next start of the task stops with
the problem, which names it. For a missing secret the message gives the
`narsor-cli secret set <name>` command to run (see "Tokens").

## Tokens

The container never sees your host logins. A component, and a repository's
`git_credential`, gets its secret from the **token store** of the local
controller:

```console
$ narsor-cli secret set gitlab-token < token.txt
$ printf '%s' "$TOKEN" | narsor-cli secret set gitlab-token
```

The value comes from standard input, never from the command line. The store
is `<server.state>/narsor-controller-local/secrets/` (directory `0700`,
files `0600`; `server.state` is the state root, see
[the on-disk layout](configuration.md#the-on-disk-layout)). At each start the controller copies the tokens a task needs into the
task's workload directory and mounts them read-only; the runner delivers each
one as the component asks. A task whose token is missing stops before
anything starts, with the name of the missing entry.

A token delivered as `env` is in the environment of every step of the task,
agent and script steps alike.

### Secrets for every task

A secret that no component owns goes in `task_image.secrets`. For example, a
database password for the integration tests of your tasks:

```console
$ narsor-cli secret set db-password          # paste it, then Ctrl-D
```

```yaml
# {catalog}/runtime/runtime.yaml
task_image:
  base: debian:trixie-slim
  secrets:
    - { name: db-password, env: DATABASE_PASSWORD }
  components:
    - …
```

Each Docker-mode task then has `DATABASE_PASSWORD` in its environment; a
`{ name: …, file: relative/path }` entry puts the value in a file under the
private HOME instead. Like a component secret, the entry must be in the token
store before a task starts, or the task is refused with the name of the
entry and `narsor-cli secret set <name>`.

The scope is **every Docker-mode task**: all workflows and all steps of each
task receive the value. Process-mode tasks do not receive it. Secrets for
selected workflows or steps only are a follow-up
(`docs/follow-ups/2026-11-21-per-workflow-secrets.md`).

### Claude Code

Claude Code in the container logs in with a long-lived OAuth token:

1. On the host, run `claude setup-token` and follow the login.
2. Store the token: `narsor-cli secret set claude-token`.
3. Deliver it in the component: `{ name: claude-token, env:
   CLAUDE_CODE_OAUTH_TOKEN }`.

Limits of such a token: it covers inference only, so **claude.ai connectors**
(the integrations configured in your claude.ai account) are not available in
the container. Add the MCP servers a task needs to the image or to a home
source instead.

> **Licensing.** Using your own subscription with the unmodified Claude Code
> binary is allowed by its terms. Running many unattended tasks in parallel
> for a company, on one person's subscription, may not be: have a licensing
> or legal specialist confirm the use before you rely on it.

## What a container gets

Each working runner is one container, named after its workload and labelled
`io.narsor.managed=true`, `io.narsor.workload=<uid>` and
`io.narsor.task=<task id>`. It is started with:

- `--init`, `--cap-drop ALL`, `--security-opt no-new-privileges`,
  `--pull never`, and your uid and gid (`--user`);
- `--network host` — the runner reaches the local daemon on loopback, and the
  tools have the host's network;
- a runner credential issued when the container starts (an image build can
  take longer than the credential issued at task start lives), in the
  workload directory; the runner fetches the task's launch spec from the
  control plane with it;
- mounts at the **same paths** as on the host: the task storage
  (read-write); the workload directory, the configuration file, the secrets
  directory, local workspace sources and home sources (read-only, home
  sources under `/run/narsor/home/`); the host's runner binary at
  `/opt/narsor/bin/narsor-runner` (read-only). A local workspace source
  or a home source that overlaps a protected directory is refused: the
  whole state root (`server.state`, with the files of every Narsor program)
  and the controller's work directory
  (`<server.work>/narsor-controller-local/`, the storage of every task);
- an environment of `TERM`, `LANG`, `LC_*`, `TZ`, the proxy variables and
  the variables the controller itself sets. Nothing else of your environment
  reaches it.

The read-only runner that reads a stopped task (D63) stays a host process in
both modes; it runs no tools.

One more container, `narsor-automation-worker-<controller id>`, runs the
scripts of the automations when they are on (see
[Where the worker runs](../operations/observer-worker.md#where-the-worker-runs)).

When a task that last ran in a container starts in `process` mode, the
controller logs a warning: the task then runs as a host process with your
HOME settings, and tools installed only in the image are missing.

> **Warning: switching back to `process` mode runs what the agent left.** A
> task that ran in a container wrote its workspace and its private HOME
> without control. In `process` mode the same files are used by a host
> process with your rights: Git hooks (`.git/hooks/*`), Git settings such as
> `core.fsmonitor` or `core.hooksPath`, and Claude Code hooks in
> `.claude/settings.json` then run on your host. Only the log warning above
> guards this. Before you switch the mode, inspect such tasks or archive
> them.

## When Docker does not answer

The controller checks its Docker daemon in the background. A check never
delays a heartbeat.

| When | What the controller does |
|---|---|
| At start, before it connects to the server | Checks once. |
| While Docker does not answer | Checks every 15 s. |
| While Docker answers | Checks every 5 minutes. |
| At each start of a container | Uses the availability check of the start. A failure switches to checks every 15 s at once. |

A check that succeeds reads the daemon id again. The controller therefore
sees a changed daemon (for example after a reset of Docker Desktop or a
switch of the Docker context) without a restart. A check that fails keeps
the last daemon id. Every heartbeat reports whether Docker answers; the
controller sends a change at once.

While the controller reports that Docker does not answer, no task starts and
no task fails:

| Task | What happens |
|---|---|
| A new task | Waits in the queue with `waiting for Docker on the controller`. |
| A `Stopped` task that you resume or start | Goes back to the queue at its own place, with the same reason. |
| An `Interrupted` task with a due automatic resume | Waits. It shows the planned automatic resume, keeps its slot and uses no attempt. |
| An `Interrupted` or `Unknown` task that you resume or start | Goes to the controller. When the controller has read a daemon id since its start, the task waits in `Starting`. When it has not, the start fails once, and the automatic resume takes the task when Docker answers. |
| A task that was admitted or is starting | Waits in `Starting`. |

When Docker answers again, the next heartbeat reports it and every waiting
task starts without an action. **Build** of the task image is refused while
the controller reports that Docker does not answer (see
[Where a build goes](task-image.md#where-a-build-goes)).

## Limits

- **No SSH.** There are no SSH keys in the container and `~/.ssh` is not
  mounted. Clone and push over HTTPS with a token and a credential helper,
  for example `glab auth setup-git` or `gh auth setup-git` with the token
  from the store.
- **Host network.** The container shares the host's network: it can reach
  every service the host can, loopback included. It also shares the
  **abstract Unix sockets** of the host (for example an X11 display at
  `@/tmp/.X11-unix/X0` or a D-Bus session bus on an abstract address). The
  container runs with your uid, so a service that accepts connections by
  peer uid accepts the agent too: it can send keystrokes to your X session
  or ask your session bus to start programs on the host. Do not run Docker
  mode on a machine with such a desktop session if that is not acceptable.
- **Proxy variables are visible.** The proxy variables (`http_proxy`,
  `HTTPS_PROXY`, …) are given to `docker run` as arguments, so other users
  of the host can read them in `ps`, and members of the `docker` group in
  `docker inspect`. Use proxy URLs without credentials
  (`http://proxy:3128`, not `http://user:password@proxy:3128`).
- **No per-step images.** A workflow state cannot set its own `image`: such
  a workflow does not pass validation on any controller. One task runs in one
  container.
- **glibc 2.39 or newer** in the image. When the runner cannot start in the
  image (an old glibc, another architecture), the controller log says so;
  the control plane sees only that the workload exited.
- **Supply chain.** The base tag and the install scripts decide what runs
  with your files. A tag can move, and a script that downloads `latest`
  installs whatever is published at build time. Pin digests and versions
  where it matters, and verify checksums as the example scripts do.

## Cleaning up

The controller removes old task images by itself: at its start and after a
new image is first used, it removes the images that it or
`narsor-controller local image build` built (label `io.narsor.controller`, whose value is the controller id
in `<server.state>/narsor-controller-local/controller-id`; an updated
installation keeps the id of its old directory, so the images it built
before stay its own) that nothing keeps. It keeps the published task image of this computer,
every image a task runs on or last ran on, the images of a definition an
older task asked for within one week, and every image built within one week.
Images of another controller on the same Docker daemon are never removed.

To remove everything Narsor left (stop the daemon first, or running tasks
lose their containers):

```console
$ docker ps -a --filter label=io.narsor.managed -q | xargs -r docker rm -f
$ docker images --filter label=io.narsor.managed -q | xargs -r docker rmi
```

Docker's **build cache** is not removed: it cannot be filtered by label, and
pruning it all would also remove your own build cache. Remove it yourself
when you need the space:

```console
$ docker builder prune
```
