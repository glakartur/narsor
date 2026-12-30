# The runtime images

An instance has two **runtimes**. Each is a base image and a list of
components, and has its own image and secrets. A [catalog set](catalogue.md#runtimes-of-a-set)
can bring its own two (`team/runtime-runner`, `team/runtime-automation`):

| Runtime | `--runtime` | Definition in your catalogue folder | Who uses the image |
| --- | --- | --- | --- |
| `runtime-runner` (yours) | `runner` | `{catalog}/runtime/runtime-runner.yaml` | Every task that runs in an image (the local Docker mode, Kubernetes). It is the **task image**. |
| `runtime-automation` (yours) | `automation` | `{catalog}/runtime/runtime-automation.yaml` | The scripts of the [automations](automations.md), in the same work modes. |

The images are a part of the approved catalogue. An approval builds the images
that must change on your computer and activates them together with the other
changes. Nothing is built or activated before you agree. The controller of the
instance builds no image.

| Topic | Page |
| --- | --- |
| The keys of the definitions and the components | [The runtime definitions](local-docker.md#the-runtime-definitions) |
| Approve, look for new versions, skip them | [`narsor-cli catalog`](cli.md#catalog), [*Catalogue*](tui.md#the-catalogue) in the TUI, [the Catalogue page](web.md#the-catalogue-page) |
| The question before a script runs on your computer | [Consent](cli.md#consent) |

A task and a script use the runtime of their set, else the owner's: see
[Runtimes of a set](catalogue.md#runtimes-of-a-set). An approval builds or
keeps one image for each runtime that has a definition.

An instance without automations does not need `runtime-automation`. In the local
process mode nothing runs in an image, and an approval builds none.

## How it works

```mermaid
flowchart LR
    def["your catalogue folder<br/>runtime/"] --> approve["approval on<br/>your computer:<br/>build, push"]
    approve --> version["active version<br/>on the server:<br/>catalogue + one image<br/>for each runtime"]
    version -- "runtime-runner" --> tasks["new tasks"]
    version -- "runtime-automation" --> worker["automation scripts"]
    class def ext
    class approve,tasks,worker narsor
    class version focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

## Where a build goes

The controller of the instance reports which images it can run. The approval
compares this with the container engine of your computer:

| The controller | What an approval does |
| --- | --- |
| Local, process mode | Builds no image. |
| Local, Docker mode, on the container engine of your computer | Builds in that engine. The version names the local image id. No push. |
| Local, Docker mode, on another computer | Builds for a registry, pushes, and names the image by its tag and digest. |
| Kubernetes | The same, for the user and the group `run_as_user:run_as_group` of `backend.yaml`. |
| Local, Docker mode, and its engine does not answer | Is refused: start the engine there (see [When Docker does not answer](local-docker.md#when-docker-does-not-answer)). |
| No controller has reported yet | Is refused: start the controller, and wait until it connects. |

For a registry, set `client.image.registry`. Without it, an approval uses the
prefix of the last push to the same instance. The push uses your own
`docker login` or `podman login`. `client.image.engine` chooses the engine that
builds for a registry. See [the settings](configuration.md#the-settings).

When the admission policy of your cluster allows images only from some
registries, use one of them.

### The image names in a registry

Each runtime has its own repository below the registry prefix. The tag shows
the origin (`local` for your own runtimes, the set prefix for a set), the
build hash and the image id. The repository shows the runtime kind. The digest pins the image.

| Runtime | Repository | Reference |
| --- | --- | --- |
| `runtime-runner` (yours) | `narsor-runner-image` | `<prefix>/narsor-runner-image:local-<hash12>-<id12>@sha256:<digest>` |
| `runtime-automation` (yours) | `narsor-automation-image` | `<prefix>/narsor-automation-image:local-<hash12>-<id12>@sha256:<digest>` |
| A runtime of a set, for example `team/runner` | the repository of its kind | `<prefix>/narsor-runner-image:team-<hash12>-<id12>@sha256:<digest>` |

The registry prefix must make a valid reference with both names. Kubernetes
Pods use the reference as it is. A reference without a digest is refused. The
repository names are fixed.

## When an image is built

| Change | Image |
| --- | --- |
| The active version has no image of the runtime | built |
| Another `base` | built |
| A component with a script is added, removed or moved, or its `install` or `version` script changed | built |
| A new version of a tool or of the base, found by a check | built, except when you skip it or leave it out |
| The tasks run as another user, or the controller cannot run the present image | built |
| The image is in a repository that is not the one of its kind (for example `<prefix>/narsor-task-image`, from before each kind had its own repository) | built, also without a change; the reason is `the image is in an old repository` |
| Anything else | [stays](#changes-without-an-image-build) |

### Changes without an image build

An approval keeps the present image when the change is not in the image:

- a component that has only secrets is added or removed;
- the `secrets` of a component change;
- `files/` or the `start` script of a component change (see
  [The start script and its files](local-docker.md#the-start-script-and-its-files));
- a mapped local file of a set component changes (see
  [Local files of a set component](catalogue.md#local-files-of-a-set-component)).

## After an approval

| Changed | What happens |
| --- | --- |
| The image of `runtime-runner` (also `team/runtime-runner`) | New tasks of that runtime run on it. Tasks that waited for an image start. |
| `runtime-automation` (also `team/runtime-automation`): the image, or the secrets, the files or a `start` script of a component | The controller replaces the automation worker of that runtime. A script that runs at that moment is lost, which is not a failure (see [Runs lost with their worker](automations.md#8-states-failures-and-changes)). |

A task that exists already keeps its image until you refresh its environment.
It is outdated when its runtime has a newer image, and the refresh moves it to
that image (see
[Refresh the environment of a task](local-docker.md#refresh-the-environment-of-a-task)).

## A new instance

A new instance has no approved catalogue. It refuses a new task and names the
command. The steps are in
[The first approval](../install/README.md#the-first-approval).

| Reason of a waiting task | What to do |
| --- | --- |
| `waiting for an approved catalogue (narsor-cli catalog approve)` | Approve a catalogue. |
| `waiting for a catalogue with a task image (narsor-cli catalog approve)` | Add `runtime/runtime-runner.yaml` to your folder, then approve. |

The task then starts without another action. Queues of automations wait in the
same way for `runtime-automation`, and nothing counts as a failure.

## Problems at task start

The controller checks the image of `runtime-runner` again before it uses it. A
task stops at its start with a problem when:

| Problem | What to do |
| --- | --- |
| The image is a local image of another Docker daemon (or a Kubernetes controller gets a local image) | Set `client.image.registry` and run `narsor-cli catalog approve`. |
| The image was built for another task user than the controller runs | Run `narsor-cli catalog approve`: the build takes the user from the controller. |
| The `start` script of a component failed (`component '<name>': …`) | The problem shows the end of its output. When it says that the script is newer than the image of the task, run `narsor-cli task refresh-env <task>`. Otherwise restore the previous version of the catalogue, or correct the script (see [The start script and its files](local-docker.md#the-start-script-and-its-files)). |
| The local image is not in the Docker daemon any more | Run `narsor-cli catalog approve` on the computer of that Docker daemon: it sees that the image is gone and builds it again. Then run `narsor-cli task refresh-env <task>`. |
| The profile of the task names `tools` | Add each tool as a component of `runtime-runner`, and delete `tools` from the profile. |

Every secret that a component of `runtime-runner` names must have a value
for the tasks: in the token store (local) or in the task Secret
(Kubernetes); see [Secrets](catalogue.md#secrets).

The problems of `runtime-automation` show in the queue views: see
[Where the worker runs](../operations/observer-worker.md#where-the-worker-runs).
