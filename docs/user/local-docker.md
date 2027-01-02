# Local tasks in Docker

By default the local controller of a trusted server runs a task's runner
as a process on your host: it runs as your user, sees your whole file system and, with
`controller.local.home: host`, uses your own HOME and logins. The **Docker
work mode** runs the working runner of each local task in a container on the
local container engine instead: rootful Docker or Podman. The container has only the task's storage and a
few read-only files mounted, a private HOME, and the tools of the task image
that an approval of your catalogue builds.

The Docker work mode is a setting of the local controller. Nothing changes
for workflows, the TUI, the CLI or the web interface. The local controller
that a network server starts uses the Docker work mode by default (see
[Configuration](configuration.md)).

## Requirements

- Linux with one of these container engines, set in
  `controller.local.engine` (see [Configuration](configuration.md)):
  - `docker` (the default): a **rootful** Docker daemon that your user can
    reach (`docker info` works without `sudo`). Rootless Docker is not
    supported: the controller refuses to start a task on it.
  - `podman`: Podman 4.4 or newer, rootless or rootful. See
    [Podman](#podman).
- A trusted local daemon only. Do not point `DOCKER_HOST` at a remote or
  shared daemon: Narsor mounts host paths into the container by their host
  paths.
- A server on the same computer as the control plane. A local controller
  refuses any other server.
- An image base with **glibc 2.39 or newer** on the host's architecture
  (Debian 13 "trixie", Ubuntu 24.04 or newer). The runner binary of the host
  is mounted into the container and runs there.

> **Warning — the `docker` group is root on the host.** A user who can talk
> to the Docker daemon can start a privileged container that mounts `/`. Add
> only users to that group whom you would give `sudo`. Narsor's own
> containers are hardened (see [What a container gets](#what-a-container-gets)),
> but that does not limit what the group itself allows. Rootless Podman
> needs no such group: see [Podman](#podman).

## Podman

With `controller.local.engine: podman` the controller runs the task
containers with the `podman` CLI. Rootless Podman runs them as your user,
without a daemon and without a root-equivalent group. `narsor-cli init`
writes the setting when it finds Podman and no rootful Docker, or when you
pass `--docker-engine podman`.

| Need | Why | What to do |
| --- | --- | --- |
| Podman 4.4 or newer | Older versions lack options the controller uses. An older Podman is refused with both versions in the message. | Install Podman from your distribution (RHEL 8.8 and 9.2 ship 4.4). |
| systemd linger for your user (rootless) | Without it, logging out or stopping your user's session ends the containers, and with them the running tasks. Narsor resumes them, but the work in progress is lost. | `loginctl enable-linger $USER`. `init` and the controller start warn when it is off. |
| `skopeo` | The image check reads the digest of a base image in its registry with `skopeo`. Without it the check warns that the base was not checked. | Install `skopeo` (it comes with `container-tools` on RHEL). |
| `catatonit` | The init process of a container (`--init`). | Installed with the Podman packages of most distributions. |

The container gets the same options as on Docker (see
[What a container gets](#what-a-container-gets)), plus two:

- `--userns=keep-id` (rootless only): your uid and gid are the same in the
  container, so the files a task writes on task storage belong to you.
- `--security-opt label=disable`: no SELinux label separation, as Docker
  runs by default. Without it SELinux on RHEL and Fedora denies the task
  storage mounts.

The controller and `narsor-cli` must run as the same user:
rootless Podman keeps one image store per user. A `docker` command that is
Podman's `podman-docker` shim is refused with `controller.local.engine:
docker`; set `podman` instead.

## Setup

If you chose the `docker` work mode when you installed Narsor (see
[Local tasks: process or Docker](../install/linux.md#local-tasks-process-or-docker),
or `narsor-cli init --role local --local-mode docker`), steps 1 and 3 are
done: the configuration has `controller.local.mode: docker` and the
catalogue has example [runtime definitions](#the-runtime-definitions). Store the Claude Code token (step 2)
and go on with step 4. Until you approve the catalogue, the server refuses a
new task.

The steps:

1. Define the runtime of the tasks in the catalogue,
   `{catalog}/runtime/runtime-runner.yaml` (see
   [The runtime definitions](#the-runtime-definitions)). The example
   catalogue has one: copy `examples/catalog/runtime/` with its
   `components/`.
2. Store the tokens the components need (see [Tokens](#tokens)):

   ```console
   $ claude setup-token                                      # prints a long-lived token
   $ narsor-cli secret set claude-token --runtime runner     # paste it, then Ctrl-D
   ```

3. Turn the mode on in the configuration file and restart the daemon
   (`narsor-cli daemon stop`; the next client command starts it again):

   ```yaml
   controller:
     local:
       mode: docker
   ```

4. Approve the catalogue. This builds the images of the runtimes, also the one
   of the [automations](automations.md) (see [`catalog`](cli.md#catalog)):

   ```console
   $ narsor-cli catalog approve
   ```

5. Create a task as usual. Check the settings with
   `narsor-cli config show`.

In Docker mode the HOME of the tools is always the **private HOME** on task
storage. When `controller.local.home` is not set, Docker mode uses
`private`; an explicit `controller.local.home: host` together with
`mode: docker` is an error, and the daemon does not start.

## The runtime definitions

An instance has two runtimes, each with its own file on your computer:

| File in `{catalog}/runtime/` | Runtime of |
| --- | --- |
| `runtime-runner.yaml` | the tasks: the task image |
| `runtime-automation.yaml` | the scripts of the [automations](automations.md); not necessary without automations |
| `components/<name>/component.yaml` | nothing by itself: a component that one or both files name |

`{catalog}` is your catalogue folder, `client.catalog`. An approval builds the
images from these files (see [The runtime images](task-image.md)). The
same definitions serve the local Docker mode and Kubernetes. A controller
runs only what is approved and never reads these files.

Both runtime files have the same two keys:

```yaml
# {catalog}/runtime/runtime-runner.yaml
base: debian:trixie-slim
components:            # names only, installed in this order
  - base-tools         # components/base-tools/component.yaml
  - claude-code
  - glab
  - team/lint          # a component of the catalog set "team"
```

- **`base`**: any image reference. The check reads the digest of a tag
  and proposes a build when the tag moves. A base pinned by digest
  (`debian:trixie-slim@sha256:…`) is not checked.
- **`components`**: the names of the components. A runtime in which no
  component has an `install` script is a ready image: its base runs as it is.

### The component file

A component is a folder with a `component.yaml`. The name of the folder is
the name of the component. Both runtimes can use the same component.

```yaml
# {catalog}/runtime/components/glab/component.yaml
install: install.sh
version: version.sh
secrets:
  - { name: gitlab-token, env: GITLAB_TOKEN }
start: start.sh
```

A component must have `install`, a secret, `start` or a folder `files`.

| Key | What it is |
| --- | --- |
| `install` | A shell script. It runs with `sh` as root during the build, one image layer for each component. |
| `version` | A script that prints the version to install. It needs `install`. It runs **on the host**, not in the image, with only `PATH`, `HOME` and `LANG`, for at most 60 s. Its output (up to 1 KiB) is `NARSOR_COMPONENT_VERSION` in the `install` script. A new version is a change that the check reports. |
| `secrets` | The secrets that the component needs. `name` is the stored entry. Each has exactly one delivery: `env: NAME` (an environment variable) or `file: relative/path` (a file under the private HOME). |
| `start` | A shell script that runs in the container before its work. See [The start script and its files](#the-start-script-and-its-files). |

The rules:

- A script is a path relative to the folder of the component. It must stay
  inside the folder, also through symbolic links. `{ inline: "…" }` is the
  script text itself.
- Two components of one runtime may not deliver the same variable or the
  same file.
- Names such as `PATH`, `LD_*`, `NARSOR_*` and the harness API key variables
  are refused as `env`. In `runtime-automation`, `env` must also match
  `[A-Z_][A-Z0-9_]*`.
- `narsor-cli` is not a component: Narsor supplies the program to
  automation scripts.
- A component without a `version` script is rebuilt only when its script,
  the base or an earlier layer changes.
- A component of a [catalog set](catalogue.md#components) has the name
  `<prefix>/<name>`.

### A component with only a secret

A value that no installed tool owns is a component without `install`. For
example, a database password for the integration tests of your tasks:

```yaml
# {catalog}/runtime/components/test-database/component.yaml
secrets:
  - { name: db-password, env: DATABASE_PASSWORD }
```

Add `test-database` to `runtime-runner.yaml`, store the value and approve.
Such a change needs [no image build](task-image.md#changes-without-an-image-build):

```console
$ narsor-cli secret set db-password --runtime runner     # paste it, then Ctrl-D
$ narsor-cli catalog approve
```

Every task that runs in an image then has the variable, in all workflows
and all steps. Process-mode tasks do not get it. Secrets for selected
workflows or steps only are a follow-up
(`docs/follow-ups/2026-11-21-per-workflow-secrets.md`).

### The start script and its files

A component can bring files, for example an `AGENTS.md` or skills, in its
folder `files/`, and a `start` script that puts them in their place:

```sh
# {catalog}/runtime/components/team-rules/start.sh
cp -r "$NARSOR_COMPONENT_FILES/." "$HOME/"
```

They are not in the image, so a change of them builds no image. A component
of a set can also get personal files from your computer (see
[Local files of a set component](catalogue.md#local-files-of-a-set-component)).

| Question | Answer |
| --- | --- |
| Which version? | Always the approved, active version of the catalogue, also for a task that exists already. A catalogue without an approved version gives no `start` scripts and no files. |
| When does it run? | For a task: at every start, before the clone and any other work. For automations: once, before the first script of a new worker. In the order of `components`. |
| Where? | Only in a container or a Pod. The process mode and a read-only view of a task run no `start` script. |
| What does it get? | The private HOME (also the working directory), the `PATH` of the image and `NARSOR_COMPONENT_FILES`: a private copy of `files/` with its folders and executable files. Without files that directory does not exist. No secret is in a variable. |
| Limits | 60 s for each script; 512 KiB for the script and the files of one component. Every process that the script started is stopped when it ends. |

When a script fails or takes too long, the task stops before any work, or the
automations wait. The problem names the component, shows the end of the
output (known secrets are masked) and says what to do:

- **The script is newer than the image of the task:** refresh the
  environment of the task, so that it gets the current image.
- **Otherwise:** restore the previous version of the catalogue.

> **Warning:** do not put a credential in `files/`. Every task that uses the
> component can read it, and Narsor does not mask it. Use `secrets`.

### The image contract

**The runner's contract.** It applies to the image of `runtime-runner`. The
runner checks the image before any work, as on Kubernetes: `/bin/sh`, **`git`** and a **CA bundle** must be present (on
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
- `runtime/components/base-tools/` installs Git, certificates, OpenSSH, curl
  and jq.

### Updates

The controller builds no image. A new task runs the task image of the
active version of the catalogue. A task keeps the image its environment pins until
`narsor-cli task refresh-env`. A task that pins the sealed definition of an
older Narsor version, and no task image, keeps the image the
controller built for it then. When that image is gone, the task stops with a
problem that says to approve a catalogue with an image and refresh the task's environment.

A **resumed** task runs on the image it last ran on, so a resume never
changes the tools under a running piece of work. Only a refresh of the task's environment gives an
existing task the new image (see "Refresh the environment of a task").

How you look for new versions and approve them is in
[The runtime images](task-image.md).

When the image is a registry image that is not in the local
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
the docker work mode needs a task image, and this task has none: approve a
catalogue with a task image (`narsor-cli catalog approve`), then run
`narsor-cli task refresh-env <task>`, or set controller.local.mode to 'process'
```

To fix it, approve a catalogue with a task image, stop the task if it runs, and
refresh its environment:

```console
$ narsor-cli task pause <task>          # only when the task runs
$ narsor-cli task refresh-env <task>
$ narsor-cli task resume <task>
```

The TUI and the web offer the same action as *Refresh environment*. After an
approval, refresh the tasks that need the new image. Use it also when you approve a new component or secret and want an
existing task to get it.

**What a refresh changes.** The control plane marks the task's pinned
environment for re-assembly and answers that the refresh is requested. At
the next start the controller assembles the environment again from its
current configuration, with the rules of a first start: the approved task
image (with its components and secrets), the runtime bundle, the
profile (by the id the task has) and the secret names. The task's
events then record "environment refreshed", with the old and new
environment identity and the difference, or "environment unchanged" when
the configuration gives the same environment. A refreshed task runs the
image that is approved at that time, not the image it ran on before.

**What a refresh keeps.** The workflow and its version, the inputs, the
workspace (repositories, branch, commit, git credentials), the resources,
the title and the ticket do not change. The execution continues on the same
task storage from where it stopped.

**When a refresh is refused.**

- The task has a live workload (it runs, starts, is pausing, or the
  controller does not know yet if it still runs): pause it first and wait
  until it stops.
- The task is finished or archived.

A problem of the environment (for example, no task image, or a profile
that no longer exists), or a secret that is not in the token store, does not
refuse the refresh: the next start of the task stops with
the problem, which names it. For a missing secret the message gives the
`narsor-cli secret set <name> --runtime runner` command to run (see "Tokens").

## Tokens

A container never sees your host logins. The components of a runtime, and a
repository's `git_credential`, get their secrets from a store on the
computer of the local controller. Each runtime has **its own values**:

| `--runtime` | Who gets the values | Directory |
| --- | --- | --- |
| `runner` | the tasks: components of `runtime-runner`, profiles, `git_credential` | the **token store**, `<server.state>/narsor-controller-local/secrets/` |
| `automation` | the automation scripts: components of `runtime-automation`, `automation.yaml` | `server.observer.secrets_dir`, else `<server.state>/narsor-automation-secrets/` |

```console
$ narsor-cli secret set gitlab-token --runtime runner < token.txt
$ printf '%s' "$TOKEN" | narsor-cli secret set gitlab-token --runtime automation
$ narsor-cli secret list
```

The command goes to the server that the client uses, and the server writes
the store (`runner`: through the controller). It writes no file on the
computer of the client. See [`secret`](cli.md#secret).

A name that both runtimes use needs two values. Use two different tokens,
each with only the rights that its runtime needs.

The value comes from standard input, never from the command line. The
directories have the mode `0700` and the files `0600` (`server.state` is the
state root, see [the on-disk layout](configuration.md#the-on-disk-layout)).
A directory that belongs to another user is refused. It must belong to the
user that runs the server (`automation`) or the local controller (`runner`).

At each start the controller copies the tokens a task needs into the task's
workload directory and mounts them read-only. The runner delivers each one as
the component asks. A task whose token is missing stops before anything
starts, with the name of the missing entry. A token delivered as `env` is in
the environment of every step of the task, agent and script steps alike.

How automation scripts get their values is in
[Secrets of the observer worker](../operations/observer-worker.md#secrets).

### Claude Code

Claude Code in the container logs in with a long-lived OAuth token:

1. On the host, run `claude setup-token` and follow the login.
2. Store the token: `narsor-cli secret set claude-token --runtime runner`.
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
scripts of the automations when they are on (one more for each catalog set with
its own automation runtime) (see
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
task starts without an action. An approval that builds an image is refused while
the controller reports that Docker does not answer (see
[Where a build goes](task-image.md#where-a-build-goes)).

## Limits

- **No SSH keys of yours.** `~/.ssh` is not mounted. A repository's
  `git_credential` (a token, or an SSH key) is the task's git access to that
  repository, for the clone and for every later fetch and push (see
  [The task's own git](catalogue.md#the-tasks-own-git)).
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

The controller removes old images by itself: at its start, when another version
of the catalogue becomes active, and then once an hour. It looks only at images that an approval built for this instance
(label `io.narsor.instance`). It keeps, for both runtimes, the image of the
active version, the images of a version that you approved on this computer and
that was not sent yet, every image a task runs on or last ran on, the images of a
definition an older task asked for within one week, and every image built within
one week. Images of another instance are never removed.

It never removes an image of an older Narsor version, which has only the label
`io.narsor.controller`. Remove those yourself (see
[Updates](../operations/updates.md#update-to-the-approved-catalogue-only)).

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
