# The runtime images: check, build and publish

An instance has two **runtimes**. Each is a base image and a list of
components, and has its own image, secrets and publication:

| Runtime | `--runtime` | Definition on your computer | Who uses the published image | Name in the TUI and the web |
| --- | --- | --- | --- | --- |
| `runtime-runner` | `runner` | `{catalog}/runtime/runtime-runner.yaml` | Every task that runs in an image (the local Docker mode, Kubernetes). It is the **task image**. | *Runner image* |
| `runtime-automation` | `automation` | `{catalog}/runtime/runtime-automation.yaml` | The scripts of the [automations](automations.md), in the same work modes. | *Automation image* |

The keys of the files are in
[The runtime definitions](local-docker.md#the-runtime-definitions). Narsor
checks on your computer whether each image is current, shows what changed,
and builds and publishes it only after you confirm.

The runtimes are independent. A check, a build, a skip or a publication of
one does not change the other. An instance without automations does not need
`runtime-automation`: without the file and without a published image, the
clients show nothing to do for it.

A controller in the local process mode runs no image: then nothing is
checked, built or published.

## How it works

The flow is the same for each runtime:

```mermaid
flowchart LR
    def["runtime-runner.yaml or<br/>runtime-automation.yaml,<br/>components/<br/>on your computer"] --> check["narsor-controller<br/>local image check"]
    check --> state["state file of the runtime<br/>{state}/narsor-image/"]
    state --> ui["narsor-cli, TUI, narsor-web:<br/>the proposal"]
    ui -- "Build" --> build["narsor-controller<br/>local image build<br/>(build, push)"]
    build --> ui2["the client publishes"]
    ui2 --> server["server: one published<br/>record for each runtime"]
    server -- "runner" --> ctl["controller: new tasks<br/>run the published image"]
    server -- "automation" --> worker["controller: the automation<br/>worker runs the published image"]
    class def,state ext
    class check,build,ui,ui2,ctl,worker narsor
    class server focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

| Part | What it does |
| --- | --- |
| `narsor-controller local image check` and `build`, on your computer | Run the `version` scripts, read the digest of the base, build the image and push it. They write the result to the state file and exit. |
| `narsor-cli`, the TUI, `narsor-web` | Start the one-shot controller, show its result, and publish a build through the server. |
| The server | Stores one published record for each runtime. Holds new tasks while no image of `runtime-runner` is published, and automation scripts while none of `runtime-automation` is. |
| The controller of the instance | Runs new tasks and the automation worker on the published images. It never builds an image and never runs a component script. |

The clients start `narsor-controller` from the directory of their own
binary. The roles `local`, `frontend` and `server` install it (see
[Choose a role](../install/linux.md#2-choose-a-role)). Without it the TUI
shows nothing about the images, and `narsor-cli image check` and
`build` fail with an error.

## Where a build goes

The controller of the instance reports what image it can run. The client
compares that report with its own Docker daemon and chooses the target. The
target is the same for both runtimes:

| The controller | Target | What a build does |
| --- | --- | --- |
| Local, process mode | none | Nothing. No check runs. |
| Local, Docker mode, on the Docker daemon of your computer | this computer's Docker | Builds in your Docker and publishes the local image id. No push. |
| Local, Docker mode, on another Docker daemon (a network server, a controller on another host) | a registry | Builds, pushes and publishes the digest. |
| Kubernetes | a registry | Builds for `run_as_user:run_as_group` of `backend.yaml`, pushes and publishes the digest. |
| Local, Docker mode, and its Docker does not answer | none | An image build is refused with `Docker on the controller does not answer; start Docker there and try again.` (see [When Docker does not answer](local-docker.md#when-docker-does-not-answer)). A change that [needs no image build](#changes-without-an-image-build) is published. |
| Not connected yet | unknown | Nothing. Start the controller, wait until it connects, and try again. |

For a registry target, the registry prefix is, in this order: `--push
<PREFIX>` of `narsor-cli image build`, the prefix of the last pushed build
of this runtime, then the setting `client.image.registry`. The image is
`<PREFIX>/narsor-task-image` for both runtimes, pushed with your own
`docker login`. A prefix with credentials (`user:password@`) is refused.
When the admission policy of your cluster allows images only from some
registries, use one of them: Narsor has no registry allowlist.

A component with `home` copies host files into HOME. Only a
local Docker-mode controller on your own Docker daemon accepts it. A build
for a registry target refuses it before the push.

## Changes without an image build

A build keeps the published image when nothing in the image changes: the
same base, task user, install and version scripts, versions and order. Then
it only publishes a new record. Such changes are:

- a component that has only secrets is added or removed;
- the `secrets` of a component change;
- the `home` of a component changes.

The change still needs a publication, with the same command or button. It
needs no `docker` on your computer. When Docker is not available and the
base is a tag, the published digest of the base stays, and the check says
that the base was not checked.

## When the check runs

| Client | When it checks |
| --- | --- |
| `narsor` (TUI) | At start, in the background, each runtime. |
| `narsor-web` | At start and then periodically, in the background, each runtime, when `web.image_check` is `true` (see [The runtime images in the browser](web.md#the-runtime-images)). |
| `narsor-cli image check` | When you run it: both runtimes, or the one of `--runtime`. |

An automatic check runs at most once per `client.image.check_interval`
(default `24h`; `off` turns the automatic check off), and at once when
another image was published since the last check. A manual check runs
always: `narsor-cli image check --force`, or **Check now** in the TUI and
the web. The clients share one state file for each runtime, with a lock:
when the TUI checked two hours ago, `narsor-web` shows that result and does
not check again. A second check of the same runtime waits for the first one.

## What the check finds

The check compares the definition on your computer with the published
record of the server:

| The check shows | Why |
| --- | --- |
| `glab 1.52.0 → 1.53.0` | The `version` script prints another value than the published one. Values are compared as text, after trimming: a lower value is a change too. |
| `glab: its scripts changed` | The text of an `install` or `version` script changed (a local file or a catalog set). |
| `glab: secrets changed: new gitlab-token (env GITLAB_TOKEN)` | The component gets other secrets than the published ones. A changed variable or file is a removed and a new secret. |
| `base debian:trixie-slim sha256:… → sha256:…` | The tag of `base` points to a new digest. A base named by digest is not checked. |
| `the definition changed` | Another part of the definition changed, for example the order of the components. |
| `no image is published yet` | The server has no published image of this runtime. |

Warnings do not cause a proposal:

| Warning | What to do |
| --- | --- |
| `claude-code: version unknown (…)` | The `version` script failed or ran longer than 60 s. Fix the script. |
| `team/glab: its version script changed in a catalog set and was not run. …` | Do a manual check. See [Changes of catalog sets](#changes-of-catalog-sets). |
| `team/glab: the catalog set asks for gitlab-token (env GITLAB_TOKEN). …` | Decide if the component may get the secret, then do a manual check. See [Changes of catalog sets](#changes-of-catalog-sets). |
| `Docker is not available: …` | The base was not checked. An image cannot be built on this computer. Start Docker, then check again. |

The `version` scripts of your own catalogue run without a question, as
your user, with only `PATH`, `HOME` and `LANG`.

### Changes of catalog sets

Your runtime file has only the name of a set component, and other people
can push a new script or a new secret into it. Therefore you must accept
these changes of a [catalog set](catalogue.md#catalog-sets):

| Change in the set | An automatic check | A manual check |
| --- | --- | --- |
| A `version` script | Does not run it, and warns. | Runs it and accepts its text. |
| A new secret, or another variable or file for it | Shows it, and does not accept it. A build is refused until you accept. | Shows it and **accepts** it. |

A manual check is `narsor-cli image check --runtime <runtime> --force`, or
**Check now** in the TUI and the web. Read what it shows before you build.
A build accepts no new secret. It runs changed `version` scripts.

## The proposal

Nothing is built or published without your confirmation, the first image
included. Every proposal, build and problem names its runtime.

| Choice (TUI, web) | Command | What it does |
| --- | --- | --- |
| **Build** | `narsor-cli image build --runtime <runtime>` | Builds the image, pushes it when the target is a registry, and publishes it. |
| **Publish new version** | the same | Shown when [no image build is necessary](#changes-without-an-image-build), or when no component has an install script (a ready image). Publishes the change. For a ready image it resolves the digest of `base`. |
| **Skip these versions** | `narsor-cli image skip --runtime <runtime>` | Hides exactly the proposed versions and base digest. Any other value shows the proposal again. A change of scripts or secrets cannot be hidden. |
| **Later** | — | Closes the proposal. It comes back at the next check. |
| **Check now** | `narsor-cli image check --runtime <runtime> --force` | Checks now, whatever the interval says, and accepts [changes of catalog sets](#changes-of-catalog-sets). |
| **Publish** | `narsor-cli image publish --runtime <runtime>` | Sends a build that waits for publication. |

```console
$ narsor-cli image check --runtime runner
runtime-runner: published registry.example/team/narsor-task-image@sha256:… (generation 3, 2026-12-18 09:12 UTC)
Target: a registry the controller pulls from (task user 1000:1000)
Last check: 2026-12-19 08:00 UTC
Changes of runtime-runner:
  glab 1.52.0 → 1.53.0
Next: narsor-cli image build --runtime runner (or narsor-cli image skip --runtime runner to hide these versions)
$ narsor-cli image build --runtime runner
Built runtime-runner: registry.example/team/narsor-task-image@sha256:…
Published runtime-runner: registry.example/team/narsor-task-image@sha256:… (generation 4). New tasks use it.
These stopped tasks still use the older runtime. Refresh the environment of each to use the new one:
  narsor-cli task refresh-env 7f3c9a21  # Fix the login form
```

The options and exit codes of the commands are in
[`image`](cli.md#image).

## After a publication

| Published | What happens |
| --- | --- |
| `runtime-runner` | New tasks run on the new image. Tasks that waited for an image start. The automation worker is not touched. |
| `runtime-automation` | The controller replaces the automation worker, also when only secrets or host files changed. A script that runs at that moment is lost. This is not a failure (see [Runs lost with their worker](automations.md#8-states-failures-and-changes)). No task changes. |

- A running task keeps its image and its secrets. A stopped task keeps them
  until you refresh its environment. The CLI lists the stopped tasks that
  have an older image, or other component secrets or host files than the
  published ones, with their `narsor-cli task refresh-env` commands. The TUI
  and the web offer **Refresh environment** for them (see
  [Refresh the environment of a task](local-docker.md#refresh-the-environment-of-a-task)).
- A build that was not published (the server did not answer, the TUI was
  closed) waits in the state file. The next start of the TUI or `narsor-web`
  publishes it, or run `narsor-cli image publish --runtime <runtime>`.
- A publication is refused when another image of the same runtime was
  published after the build started, for example from your other computer.
  The client then drops the build: check again and build from the current
  image.
- A publication is also refused when the server finds the record not valid,
  for example because a set component asks for the secret that fetches a
  catalog set. The client shows the reason and drops the build: correct the
  cause and build again.

## A new instance

A new instance has no published image. A task you create waits in the
queue with
`waiting for a task image to be published (narsor-cli image build --runtime runner)`.
Build and publish the first image:

```console
$ narsor-cli image build --runtime runner --push registry.example/team   # a registry target
$ narsor-cli image build --runtime runner                                # this computer's Docker
```

The task then starts without another action. If the instance has
automations, build and publish `--runtime automation` too. Until then their
queues wait and show the reason, and nothing counts as a failure.

## Problems at task start

The controller checks the published record of `runtime-runner` again before
it uses it. A task stops at its start with a problem when:

| Problem | What to do |
| --- | --- |
| The published image is a local image of another Docker daemon (or a Kubernetes controller gets a local image) | Build again with `narsor-cli image build --runtime runner --push <PREFIX>`. |
| The image was built for another task user than the controller runs | Build again with `narsor-cli image build --runtime runner`: the build takes the user from the controller. |
| A component has `home`, and the controller runs on Kubernetes | Install the files in the image, or deliver them as a secret file. |
| A `home` source of the record is not in the `runtime-runner` definition of the local controller's computer | Publish an image built from that definition, then run `narsor-cli task refresh-env <task>`. |
| The local image of the record is not in the Docker daemon any more | Build and publish again, then run `narsor-cli task refresh-env <task>`. |
| The profile of the task names `tools` | Add each tool as a component of `runtime-runner`, and delete `tools` from the profile. |

Every secret that a component of `runtime-runner` names must have a value
for the tasks: in the token store (local) or in the task Secret
(Kubernetes); see [Secrets](catalogue.md#secrets).

The problems of `runtime-automation` show in the queue views: see
[Where the worker runs](../operations/observer-worker.md#where-the-worker-runs).

## The state file

The check state is on your computer, not in the catalogue. Each runtime has
its own:

```text
{state}/narsor-image/      0700: runtime-runner
    state.json             0600: the last check, the skipped versions, the
                           accepted scripts and secrets of catalog sets, a
                           build that waits, the registry prefix of the last
                           build
    state.lock             held for a whole check or build
    baseline.json          the published record the check compares with
    automation/            0700: runtime-automation, the same files
```

`{state}` is the state root (`server.state`, see
[The on-disk layout](configuration.md#the-on-disk-layout)). Every check
compares with the record of the server, so two computers of the same owner
show the same proposal.
