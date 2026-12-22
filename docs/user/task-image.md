# The task image: check, build and publish

Every task that runs in an image (the local Docker mode, Kubernetes) runs in
the **published task image** of its server, and so do the scripts of the
[automations](automations.md). You define the image on your
own computer, in `{catalog}/runtime/runtime.yaml` (see
[The task image](local-docker.md#the-task-image) for its keys). Narsor
checks on your computer whether the image is current, shows what changed,
and builds and publishes it only after you confirm.

A controller in the local process mode runs no image: then nothing is
checked, built or published.

## How it works

```mermaid
flowchart LR
    def["runtime/runtime.yaml<br/>on your computer"] --> check["narsor-controller<br/>local image check"]
    check --> state["state file<br/>{state}/narsor-image/"]
    state --> ui["narsor-cli, TUI, narsor-web:<br/>the proposal"]
    ui -- "Build" --> build["narsor-controller<br/>local image build<br/>(build, push)"]
    build --> ui2["the client publishes<br/>PUT /control/v1/task-image"]
    ui2 --> server["server: the published record"]
    server --> ctl["controller: new tasks<br/>run the published image"]
    class def,state ext
    class check,build,ui,ui2,ctl narsor
    class server focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

| Part | What it does |
| --- | --- |
| `narsor-controller local image check` and `build`, on your computer | Run the `version` scripts, read the digest of the base, build the image and push it. They write the result to the state file and exit. |
| `narsor-cli`, the TUI, `narsor-web` | Start the one-shot controller, show its result, and publish a build through the server. |
| The server | Stores the published record. Holds new tasks while no image is published. |
| The controller of the instance | Runs new tasks on the published image. It never builds an image and never runs a component script. |

The clients start `narsor-controller` from the directory of their own
binary. The roles `local`, `frontend` and `server` install it (see
[Choose a role](../install/linux.md#2-choose-a-role)). Without it the TUI
shows nothing about the task image, and `narsor-cli image check` and
`build` fail with an error.

## Where a build goes

The controller of the instance reports what image it can run. The client
compares that report with its own Docker daemon and chooses the target:

| The controller | Target | What a build does |
| --- | --- | --- |
| Local, process mode | none | Nothing. No check runs. |
| Local, Docker mode, on the Docker daemon of your computer | this computer's Docker | Builds in your Docker and publishes the local image id. No push. |
| Local, Docker mode, on another Docker daemon (a network server, a controller on another host) | a registry | Builds, pushes and publishes the digest. |
| Kubernetes | a registry | Builds for `run_as_user:run_as_group` of `backend.yaml`, pushes and publishes the digest. |
| Local, Docker mode, and its Docker does not answer | none | Nothing. The build is refused with `Docker on the controller does not answer; start Docker there and try again.` (see [When Docker does not answer](local-docker.md#when-docker-does-not-answer)). |
| Not connected yet | unknown | Nothing. Start the controller, wait until it connects, and try again. |

For a registry target, the registry prefix is, in this order: `--push
<PREFIX>` of `narsor-cli image build`, the prefix of the last pushed build,
then the setting `client.image.registry`. The image is
`<PREFIX>/narsor-task-image`, pushed with your own `docker login`. A prefix
with credentials (`user:password@`) is refused. When the admission policy of
your cluster allows images only from some registries, use one of them:
Narsor has no registry allowlist.

A component with `home` copies host files into the private HOME. Only a
local Docker-mode controller on your own Docker daemon accepts it. A build
for a registry target refuses it before the push.

## When the check runs

| Client | When it checks |
| --- | --- |
| `narsor` (TUI) | At start, in the background. |
| `narsor-web` | At start and then periodically, in the background, when `web.image_check` is `true` (see [The task image in the browser](web.md#the-task-image)). |
| `narsor-cli image check` | When you run it. |

An automatic check runs at most once per `client.image.check_interval`
(default `24h`; `off` turns the automatic check off). A manual check runs
always: `narsor-cli image check --force`, or **Check now** in the TUI and
the web. The clients share one state file, with a lock: when the TUI
checked two hours ago, `narsor-web` shows that result and does not check
again. A second check waits for the first one.

## What the check finds

The check compares the definition on your computer with the published
record of the server:

| The check shows | Why |
| --- | --- |
| `glab 1.52.0 → 1.53.0` | The `version` script prints another value than the published one. Values are compared as text, after trimming: a lower value is a change too. |
| `glab: its scripts changed` | The text of an `install` or `version` script changed (a local file or a catalog set). |
| `base debian:trixie-slim sha256:… → sha256:…` | The tag of `base` points to a new digest. A base named by digest is not checked. |
| `the task image definition changed` | Another part of `task_image` changed, for example a new component or a secret. |
| `no task image is published yet` | The server has no published image. |

Warnings do not cause a proposal:

| Warning | What to do |
| --- | --- |
| `claude-code: version unknown (…)` | The `version` script failed or ran longer than 60 s. Fix the script. |
| `team-glab: its version script changed in a catalog set and was not run` | An automatic check does not run a changed script of a [catalog set](catalogue.md#catalog-sets). Run `narsor-cli image check --force` or **Check now**: it runs the script and accepts its text. |
| `Docker is not available` | The base was not checked, and nothing can be built on this computer. Start Docker, then check again. |

The `version` scripts of your own catalogue run without a question, as
your user, with only `PATH`, `HOME` and `LANG`.

## The proposal

Nothing is built or published without your confirmation, the first image
included.

| Choice (TUI, web) | Command | What it does |
| --- | --- | --- |
| **Build** | `narsor-cli image build` | Builds the image, pushes it when the target is a registry, and publishes it. |
| **Publish new version** | `narsor-cli image build` | For an image without components (a ready image): builds nothing, resolves the digest of `base` and publishes it. |
| **Skip these versions** | `narsor-cli image skip` | Hides exactly the proposed values. Any other value shows the proposal again. |
| **Later** | — | Closes the proposal. It comes back at the next check. |
| **Check now** | `narsor-cli image check --force` | Checks now, whatever the interval says. |
| **Publish** | `narsor-cli image publish` | Sends a build that waits for publication. |

```console
$ narsor-cli image check
Published task image: registry.example/team/narsor-task-image@sha256:… (generation 3, 2026-12-18 09:12 UTC)
Target: a registry the controller pulls from (task user 1000:1000)
Last check: 2026-12-19 08:00 UTC
Changes:
  glab 1.52.0 → 1.53.0
Next: narsor-cli image build (or narsor-cli image skip to hide these versions)
$ narsor-cli image build
Built registry.example/team/narsor-task-image@sha256:…
Published registry.example/team/narsor-task-image@sha256:… (generation 4). New tasks use it.
These stopped tasks run an older image. Refresh the environment of each to use the new one:
  narsor-cli task refresh-env 7f3c9a21  # Fix the login form
```

The options and exit codes of the commands are in
[`image`](cli.md#image).

## After a publication

- New tasks run on the new image. Tasks that waited for an image start.
- The scripts of the automations run on the new image. A script that runs at
  that moment is stopped and runs again later.
- A running task keeps its image. A stopped task keeps its image until you
  refresh its environment. The CLI lists the stopped tasks on an older
  image with their `narsor-cli task refresh-env` commands. The TUI and the
  web offer **Refresh environment** for them (see
  [Refresh the environment of a task](local-docker.md#refresh-the-environment-of-a-task)).
- A build that was not published (the server did not answer, the TUI was
  closed) waits in the state file. The next start of the TUI or `narsor-web`
  publishes it, or run `narsor-cli image publish`.
- A publication is refused when another image was published after the
  build started, for example from your other computer. The client then
  drops the build: check again and build from the current image.

## A new instance

A new instance has no published image. A task you create waits in the
queue with `waiting for a task image to be published (narsor-cli image build)`.
Build and publish the first image:

```console
$ narsor-cli image build --push registry.example/team   # a registry target
$ narsor-cli image build                                # this computer's Docker
```

The task then starts without another action.

## Problems at task start

The controller checks the published record again before it uses it. A task
stops at its start with a problem when:

| Problem | What to do |
| --- | --- |
| The published image is a local image of another Docker daemon (or a Kubernetes controller gets a local image) | Build again with `narsor-cli image build --push <PREFIX>`. |
| The image was built for another task user than the controller runs | Build again with `narsor-cli image build`: the build takes the user from the controller. |
| A component has `home`, and the controller runs on Kubernetes | Install the files in the image, or deliver them as a secret file. |
| A `home` source of the record is not in the `runtime.yaml` of the local controller's computer | Publish an image built from that definition, then run `narsor-cli task refresh-env <task>`. |
| The local image of the record is not in the Docker daemon any more | Build and publish again, then run `narsor-cli task refresh-env <task>`. |

Every secret that `task_image.secrets` or a component names must be in the
token store (local) or in the task Secret (Kubernetes); see
[Secrets](catalogue.md#secrets).

## The state file

The check state is on your computer, not in the catalogue:

```text
{state}/narsor-image/      0700
    state.json             0600: the last check, the skipped versions, the
                           accepted set scripts, a build that waits, the
                           registry prefix of the last build
    state.lock             held for a whole check or build
    baseline.json          the published record the check compares with
```

`{state}` is the state root (`server.state`, see
[The on-disk layout](configuration.md#the-on-disk-layout)). Every check
compares with the record of the server, so two computers of the same owner
show the same proposal.
