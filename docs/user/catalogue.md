# The catalogue: profiles, task images and secrets

The catalogue is the directory (`server.catalog`) where the owner of a
control plane defines what tasks run with: profiles, the task image,
repositories, workflows, automations and queues. On your own computer it is
a directory; on a Kubernetes instance it is the ConfigMap `narsor-catalog`
(see [below](#the-catalogue-in-a-configmap)).

Workflows are described in [Workflows](workflows.md), automations and
queues in [Automations and queues](automations.md), and the task image of the
Docker work mode in [Local tasks in Docker](local-docker.md#the-task-image).

## Who reads what

A server has exactly one controller (`server.controller`, see
[Configuration](configuration.md)). The catalogue has two readers:

* **The server** reads the workflows, the repositories, the automations and
  the queues. When a task is **created**, it seals the task definition
  (the workflow, the inputs, the repositories, the workspace, the title and
  the ticket, and the profile and harness the owner asks for, by name) with
  a digest. It also fetches the registered
  [catalog sets](#catalog-sets) into `{catalog}/sets/` and reads their items
  as it reads the local ones.
* **The controller** reads `runtime/runtime.yaml` and the profiles. At the
  first start of a task it assembles the task's **environment** from them
  (the images, the runtime bundle, the tools, the profile and the secret
  names), seals it with its own digest and reports it to the server. The
  server stores this pinned environment and does not interpret it. Later
  starts use the same environment.

The controller reads its own copy of the catalogue: the local controller
that a server starts reads the server's catalogue directory (or
`controller.local.catalog`); the Kubernetes controller reads the ConfigMap
`narsor-catalog`, mounted read-only at `catalog_dir` of its `backend.yaml`
(default `/etc/narsor/catalog`).

Because the controller assembles the environment, a problem with it (an
image without a digest, a missing secret, an unknown profile) does not
refuse `task create`. The task stops at its first start and shows the
problem, which names what is missing. Fix the catalogue or the secret, then
start the task again.

The environment of a task is assembled again only when the owner refreshes
it (`narsor-cli task refresh-env <task>`): the controller assembles it at the
next start, and the task's events record "environment refreshed" (with the
old and new identity and the difference) or "environment unchanged". The
workflow, the inputs and the workspace do not change (see
[Refresh the environment of a task](local-docker.md#refresh-the-environment-of-a-task)).

```mermaid
flowchart LR
    subgraph cat["catalogue"]
        wf["workflows/, repositories/"]
        pr["profiles/"]
        rt["runtime/runtime.yaml"]
    end
    create(["task create"]) --> def["task definition<br/>sealed by the server"]
    wf -- "read at creation" --> def
    def --> ctl["controller<br/>first start"]
    pr & rt -- "read at the first start" --> ctl
    ctl --> env["environment<br/>sealed by the controller,<br/>pinned by the server"]
    refresh(["task refresh-env"]) -. "assemble again<br/>at the next start" .-> ctl
    def & env --> run["runner<br/>verifies both digests"]
    aut["automations/, queues/"] -- "read at every run,<br/>never sealed" --> obs["observer worker"]
    class def,env focal
    class ctl,run,obs narsor
    class create,refresh ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

## What is where

| What | File | Read by |
| --- | --- | --- |
| Workflows | `{catalog}/workflows/{name}.yaml` | the server, at creation |
| Repositories | `{catalog}/repositories/{id}.yaml` | the server, at creation |
| Profiles | `{catalog}/profiles/{id}.yaml` | the controller, at the first start |
| Runtime bundle and tool images | `{catalog}/runtime/runtime.yaml` | the controller, at the first start |
| Task image | `{catalog}/runtime/runtime.yaml`, key `task_image`; its scripts in `{catalog}/runtime/components/` | the controller, at the first start |
| Default profile | setting `server.defaults.profile` (default `default`) | the server, at creation |
| Automations and queues | `{catalog}/automations/{name}/` (`automation.yaml`, `check.sh`, optional `in.sh`, `out.sh`), `{catalog}/queues/{name}.yaml` | the server, at every run; not sealed into a task (see [Automations and queues](automations.md#2-the-catalogue-files)) |
| Catalog sets | registration `{catalog}/catalog-sets.yaml`; copies in `{catalog}/sets/{prefix}/` | the server: a git fetch of each set once a day, a local check of the registration every 15 min; the copies as the local items (see [Catalog sets](#catalog-sets)) |

An old `{catalog}/backends/` directory is ignored.

The task resources and the slots are not in the catalogue. The number of
tasks that run at once is the server setting `server.max_concurrent_tasks`;
the slot-release and usage-wait periods are server settings too
(`server.slot_release_grace_secs` and the others; see
[Configuration](configuration.md) and
[Slots and the queue](tasks.md#slots-and-the-queue)). The Kubernetes
controller has its own settings file, `backend.yaml`, with the default and
the largest task resources; see
[The instance chart](../operations/instance-chart.md#user-owned-objects).

## Profile

```yaml
# {catalog}/profiles/default.yaml
version: 3                 # bump on every change: it is part of the environment identity
harness: claude-code       # optional
settings: {}               # allowed settings
skills: []
tools: [gh]                # tool images from runtime/runtime.yaml
secrets:                   # each with its delivery: env or file (exactly one)
  - { name: github-token, env: GH_TOKEN, tool: gh }   # tool is optional
```

## Runtime catalogue

```yaml
# {catalog}/runtime/runtime.yaml
bundle: ghcr.io/OWNER/narsor-runtime@sha256:<64 hex>   # "runtime" in the release's images.json
tools:
  gh: registry.example/tools/gh@sha256:<64 hex>        # tool images are your own
```

Every release publishes the bundle and the other Narsor images and lists
them by digest in `images.json` (see
[Container images](../operations/container-images.md)).

## Task image and digests

Every task that runs in an image (Kubernetes, local Docker mode) runs in the
`task_image` of `runtime/runtime.yaml`. A workflow and a repository do not
choose an image, and a workflow state cannot set its own `image`. The
controller checks the image at the first start of the task:

* without `components`: the task runs in `task_image.base`;
* with `components`: the task runs in the **built task image**. The
  Kubernetes controller builds nothing: build the image on your own computer
  or in CI with `narsor-cli image build --push <registry-prefix>`, which
  pushes it and records it in `runtime.yaml` as `task_image.built` (see
  [The same image on Kubernetes](local-docker.md#the-same-image-on-kubernetes)).

Every secret of the task image (`task_image.secrets` and each component's
`secrets`) is a task secret, see [Secrets](#secrets). On Kubernetes:

```mermaid
flowchart TD
    q0{"runtime.yaml<br/>has task_image?"} -- no --> e0["stops at start:<br/>no task image"]
    q0 -- yes --> q3{"task_image<br/>has components?"}
    q3 -- no --> i3["task_image.base"]
    q3 -- yes --> q4{"task_image.built<br/>matches the definition?"}
    q4 -- yes --> i4["task_image.built"]
    q4 -- "no record" --> e1["stops at start:<br/>never built"]
    q4 -- "other fingerprint" --> e2["stops at start:<br/>built from another definition"]
    class i3,i4 narsor
    class e0,e1,e2 ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

The task stops at its first start with a problem when:

| Problem | What to do |
| --- | --- |
| `runtime.yaml` has no `task_image` | Add `task_image` to `runtime/runtime.yaml`. |
| The image has components, but no `built` record | Build the image and update the catalogue. |
| The `built` record was made from another `base` or other components (its `fingerprint` does not match) | Build again and update the catalogue. |
| A component has `home` | Install the files in the image or deliver them as a secret file: there is no host to copy files from. |

```yaml
# {catalog}/runtime/runtime.yaml
task_image:
  base: ghcr.io/acme/dev@sha256:<64 hex>
  components:
    - { name: glab, install: components/glab/install.sh }
  # written by `narsor-cli image build --push registry.example/team`
  built: { image: "registry.example/team/narsor-task-image@sha256:<64 hex>", fingerprint: "<64 hex>" }
```

```yaml
# {catalog}/repositories/api.yaml (narsor-cli repo add …, then edit)
remote: https://github.com/acme/api.git
git_credential: github-token     # optional: the name of the secret used for the clone
```

A repository file refuses a key that it does not know, for example
`base_image`.

**A tag needs a digest.** On Kubernetes the images of `runtime.yaml` (the
bundle, the tools and `task_image.built`, or `task_image.base` without
components) must be pinned: a reference without `@sha256:…` stops the task
at its first start with "pin it as 'name@sha256:…'". Write images by
digest. The local Docker mode is different: it lets `docker` pull a tag of
`task_image.base` itself.

Digests are recorded in the task's pinned environment
(`ResolvedEnvironment`); a later change of any component affects only tasks
that start for the first time afterwards and tasks whose environment the
owner refreshes. Two tasks with the same images, bundle, tools, profile and
harness have the same `environment_identity`. The harness recorded there is
the task's fallback, not a pin: a running task follows the installation's
default harness (see
[The agent harness](tasks.md#the-agent-harness-and-the-conductor)).

## The catalogue in a ConfigMap

When the control plane runs in a Pod, the catalogue can come from one
ConfigMap, `narsor-catalog`, copied into `server.catalog` by the instance
chart's init container (`deploy/helm/narsor-instance/files/catalog-init.sh`)
at every start of the Pod. The chart seeds the ConfigMap once; after that it
belongs to the user, and no upgrade replaces it. Edit it with `kubectl`.

The two readers see an edit at different times:

* **The server** reads its copy, made at the start of its Pod. Apply an
  edit of a workflow, an automation or a queue with
  `kubectl rollout restart deploy/narsor-server`.
* **The Kubernetes controller** mounts the ConfigMap read-only at
  `catalog_dir` (default `/etc/narsor/catalog`) and reads `runtime.yaml` and
  the `profile-{id}.yaml` keys directly, with no cache. The kubelet updates
  the mounted files after a short delay, so an edit reaches the next
  environment the controller assembles without a restart.

A ConfigMap key cannot hold `/`, so the key names the target file:

| ConfigMap key | Catalogue file |
| --- | --- |
| `profile-{id}.yaml` | `profiles/{id}.yaml` |
| `workflow-{name}.yaml` | `workflows/{name}.yaml` |
| `automation-{name}--{file}` | `automations/{name}/{file}`, where `{file}` is `automation.yaml`, `check.sh`, `in.sh` or `out.sh` |
| `queue-{name}.yaml` | `queues/{name}.yaml` |
| `runtime.yaml` | `runtime/runtime.yaml` |
| `catalog-sets.yaml` | `catalog-sets.yaml` (the [catalog sets](#catalog-sets)) |
| any other key | the same name at the catalogue root |

A key that starts with `backend-` is ignored. The init script splits an
automation key at its last `--`: the file names have no `--`, so an automation name may have one. It empties
`automations/` and `queues/` before the copy, so an automation or a queue
removed from the ConfigMap is gone after the next start. It never touches
`repositories/`: the repository registry that `narsor-cli repo add` writes
stays on the server's volume. It never touches `sets/` either: the copies of
the [catalog sets](#catalog-sets) stay on the server's volume and survive a
restart. The ConfigMap does not carry
component scripts, and needs none: a global task image with components
needs its `built` record (see above), and the scripts stay on the machine
that runs `narsor-cli image build`. A queue is used
only when every automation it names is complete; the problems are shown in
the queue views (`narsor-cli queue list`). To add the example catalogue
([`examples/catalog/`](../../examples/catalog/)), add one key per file
with that scheme, for example
`kubectl -n narsor-u-alice create configmap narsor-catalog --from-file=queue-<name>.yaml=<file> … --dry-run=client -o yaml | kubectl apply -f -`
(keep the seeded keys).

The values of the automations' secrets are not in the ConfigMap: see
[Secrets of automations](#secrets-of-automations).

## Secrets

A task secret is declared **by name** in the catalogue, with how the runner
receives it:

* in a profile (`secrets` of `profiles/{id}.yaml`);
* in `runtime.yaml` (`task_image.secrets` and each component's `secrets`);
* as a repository's `git_credential` (delivered to git only, for the clone).

The value never is in the catalogue. The controller that runs the task
finds it by its name:

| Controller | Where the values are |
| --- | --- |
| local | its **token store**, written with `narsor-cli secret set <name>` (see [Tokens](local-docker.md#tokens)). The Docker work mode mounts the values a task needs into the container. |
| Kubernetes | one Secret of the task namespace, `task_secret` of `backend.yaml` (default `narsor-task-secrets`): each key is a secret name. |

Rules:

* The control plane stores **references only** (`name`, `tool`, `key`,
  `delivery`); no API response, event, log or launch spec carries a value.
* Delivery is either an environment variable of the runner process
  (`env: NAME`; `PATH`, `HOME`, `USER`, `SHELL` are reserved) or a file under
  the task's private `$HOME` (`file: relative/path`), exactly one. Two
  secrets cannot have the same delivery target.
* A missing value stops the task at its start with a problem that names the
  secret. On a local controller the message gives the
  `narsor-cli secret set <name>` command to run.
* On Kubernetes the chart does not create the task Secret. Create it with
  one key for each secret name that `runtime.yaml` or a profile declares:

  ```bash
  kubectl -n narsor-u-alice create secret generic narsor-task-secrets \
    --from-literal=github-token=<token>
  ```

  Each task Pod mounts only the keys its environment declares, read-only
  and as optional items. The runner checks every declared secret before any
  work and reports the missing one. Add a key later with
  `kubectl -n narsor-u-alice edit secret narsor-task-secrets` (or delete and
  create it again); the next start of the task uses it.
* The Kubernetes controller can *create* only its per-incarnation launch
  Secrets and can neither read nor list Secrets. Which secret names a task
  uses comes only from the owner's catalogue; Narsor has no allowlist of
  Secrets. A cluster that must restrict which Secrets task Pods mount does
  so with its own admission policy.
* Secrets are mounted read-only and recreated on every start; they are
  never copied into the workspace, the task storage or the control plane.
  Their validity and rotation are the owner's and the tool provider's
  responsibility.
* An external local controller of a network server (see
  [An external local controller](../operations/server.md#an-external-local-controller))
  uses only the secrets in its own token store, and only the profiles in
  its own catalogue.

### Secrets of automations

Automation secrets are a separate scope. The secrets of the catalogue's
[automations](automations.md) are not task secrets: a task or a profile
cannot use them, and an automation cannot use a task secret. An automation names its secrets in `automation.yaml`
(`secrets: [{name, env}]`). The values are files in the secrets directory
of the observer worker (`server.observer.secrets_dir`), one flat directory with
one file for each name, readable by the server's user only (see
[The observer worker](../operations/observer-worker.md#secrets)). For each run the
worker gives the script only the secrets its automation declares, as
environment variables, and masks their values in the logs it reports.

The fetch token of a catalog set is a file of the same directory. Only the
server reads it, for the fetch (see
[Secrets and credentials](#secrets-and-credentials)).

## Catalog sets

A **catalog set** is a group of catalogue items that a team keeps in a git
repository. Many instances can use one set. A set can hold workflows,
automations, queues, repositories and task-image components. The server
fetches each registered set, keeps a copy and updates it every day. The
items of a set have the names `<prefix>/<name>`, for example `team/review`.

```mermaid
flowchart LR
    reg["{catalog}/catalog-sets.yaml<br/>prefix, url, ref, file"] -- "local check<br/>every 15 min<br/>or Check now" --> loop["server"]
    repo["git repository<br/>set file + items"] -- "git fetch once a day<br/>(shallow, over https;<br/>1 h after a failure,<br/>or Update now)" --> loop
    loop -- "copy the listed items,<br/>swap the link" --> copy["{catalog}/sets/&lt;prefix&gt;"]
    loop -- "problem:<br/>keep the previous copy" --> status["set status"]
    copy --> use["team/review, team/api,<br/>team/ci-green, …"]
    local["local items<br/>review, api, …"] --> use
    class loop narsor
    class copy,use focal
    class repo,reg,local,status ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

### Register a set

The owner registers the sets of an instance in `{catalog}/catalog-sets.yaml`.
On Kubernetes this file is the ConfigMap key `catalog-sets.yaml` (see
[The catalogue in a ConfigMap](#the-catalogue-in-a-configmap)). A change of
the key applies at the next start of the server Pod.

```yaml
# {catalog}/catalog-sets.yaml
sets:
  - prefix: team
    url: https://git.example.com/team/narsor-catalog.git
    ref: v1.4.0                  # optional: the default branch when unset
    file: narsor-set.yaml
    secret: team-catalog-token   # optional
    credentials: [gitlab-token]  # optional
```

| Field | Meaning |
| --- | --- |
| `prefix` | Required. The first part of the names of the set's items. 1–32 characters of `[a-z0-9-]`, starting with a letter or a digit. Unique in the file. |
| `url` | Required. The repository. `https` only. A host on this machine or on its private network is refused. |
| `ref` | A branch, a tag or a full commit id. Without it, the default branch. A commit id needs a git host that allows a fetch of a reachable commit (GitHub and GitLab do). |
| `file` | Required. The path of the set file in the repository. |
| `secret` | The name of a file in the server's secrets directory. Its content is the HTTPS token for the fetch. See [Secrets and credentials](#secrets-and-credentials). |
| `credentials` | The task secrets that the set's repositories may name as `git_credential`. |

The catalogue root must be writable by the server: the copies are in
`{catalog}/sets/`. An example with comments is
[`examples/catalog/catalog-sets.yaml.example`](../../examples/catalog/catalog-sets.yaml.example).

### The set file

The set file is in the set repository. It lists the items by their path
from the repository root.

```yaml
# narsor-set.yaml in the set repository
version: 1                                   # optional, the only version
name: Team tools                             # required
description: Shared review flow
workflows: [workflows/review.yaml]           # files; name: the file stem
automations: [automations/ci-green]          # folders; name: the folder name
queues: [queues/merge-requests.yaml]         # files
repositories: [repositories/api.yaml]        # files
components: [components/glab]                # folders
```

The server copies only the listed items. A set with a problem is not
copied. The previous copy stays in use, and the set status shows the
problem. Only when you change the `url` of a prefix, the server removes the
copy of the old repository before it fetches the new one: the
registration, with its `credentials`, never applies to the items of
another repository. Problems are:

| Problem | Example |
| --- | --- |
| The set file | An unknown key, no `name`, a `version` other than `1`, a name listed twice. |
| A listed path | Missing, outside the repository, in `.git`, a file where a folder is expected (or the reverse), a symbolic link in a copied folder. |
| A limit | More than 1000 files or 20 MiB copied, a fetched tree over 100 MiB, a git command over 120 s. |
| The fetch | The host refuses the URL or the token, the ref does not exist, the secret file is missing. |

### Names

Every set item has a qualified name `<prefix>/<name>`. A local name never
holds `/`, so a set item never replaces a local item.

| Item | Qualified name | Where you use it |
| --- | --- | --- |
| Workflow | `team/review` | `narsor-cli task create team/review`, the workflow lists |
| Repository | `team/api` | `--repository code=team/api` |
| Automation | `team/ci-green` | the queue lists, the run input `automation` |
| Queue | `team/merge-requests` | `watch.queue`, `narsor-cli queue list` |
| Component | `team/glab` | `install: { set: team/glab/install.sh }` in `runtime.yaml` |

A reference to a workflow, repository, automation or queue is either
qualified (`team/api`) or plain (`api`). The server looks it up by where it
is written:

* **In a set** `team`: a set queue that names an automation, a set
  workflow's `watch.queue` and its repositories in `globals.workspaces`, and a task that a run of a set
  automation creates (the workflow and the repositories). The instance
  owner chooses the prefix when they register the set, so the set author
  cannot know it: a set uses plain names only.
* **In the local catalogue**: the same references in local items, and a
  task that a run of a local automation creates (its script is catalogue
  content too). A set item needs its qualified name here.
* **In a request**: a task that you create (`narsor-cli task create`, the
  API, the browser interface).

| You write | In the set `team` | In the local catalogue | In a request |
| --- | --- | --- | --- |
| `team/api`, `ops/api` | Refused: a set uses plain names only. | Used as written. | Used as written. |
| `api` | `team/api` when the set lists `api` (also when that item has a problem: then you see its problem). Otherwise the local `api`. Other sets are not searched. | The local `api`. When there is none but a set has `api`, the reference is refused with the qualified names to use, for example `team/api`. | The local `api`. When there is none: the item of the one set that has `api`. When two or more sets have it, the request is refused with the qualified names to choose from, for example `ops/api, team/api`. |

When a plain name matches nothing, you get the usual "not found" error.

A task keeps the workflow and the repositories that the server found when
it created the task.

A set repository checks out in the folder of its workspace name, as every
repository: `--repository code=team/api` is in `workspace/code/`. Set repositories are read-only. A write of a
set repository (for example `narsor-cli repo add team/api` or
`repo remove team/api`) is refused with HTTP 409 `repository_in_set`. Change
the repository entry in the set repository.

### Updates and status

The server gets a set from git **once a day**. Every 15 min it does only a
local check: it reads `catalog-sets.yaml` and the status of each set. Git
runs only for a set that is due. A set is due when:

* the set has no copy;
* its registration changed;
* 24 h passed after the last success, or 1 h after the last failure;
* the owner asked for an update.

The local check also removes the copy of a set that is no longer
registered. A change of `catalog-sets.yaml` applies at the next check, at
most 15 min later. To apply it at once, the owner asks for a check
(**Check now**). A check does not get the other sets from git.

A sleeping instance updates its sets when it wakes. A running update keeps
the instance awake. An update swaps the whole copy at once. A task that
already uses a set workflow keeps the definition it sealed at creation.

| Where | What |
| --- | --- |
| [`narsor-cli catalog-set list`](cli.md#catalog-set) | Each set: commit, last and next attempt, problems. |
| [`narsor-cli catalog-set update [<prefix>]`](cli.md#catalog-set) | Get one set or all sets from git now (owner). |
| [`narsor-cli catalog-set check`](cli.md#catalog-set) | Do the local check of `catalog-sets.yaml` now (owner). |
| The **Catalog sets** page of the [browser interface](web.md#catalog-sets) | The same list, with **Update now** and **Check now**. |

### Secrets and credentials

| Secret | Where the value is | Who uses it |
| --- | --- | --- |
| The fetch token (`secret`) | A file of the server's secrets directory, `server.observer.secrets_dir`. On Kubernetes, a key of the Secret `narsor-observer-secrets`. | The server, for the fetch only. |
| The secrets of a set automation | The same directory, as for a local automation (see [Secrets of automations](#secrets-of-automations)). | The observer worker. |
| A set repository's `git_credential` | The task secrets (see [Secrets](#secrets)). | The task, for the clone. |

* A set automation that declares the fetch token of any registered set is
  refused. A set cannot read the token that fetches a set.
* A set repository can name only the credentials of its `credentials` list.
  A repository that names another credential is not usable.

### Trust

Anyone who can push to the tracked ref changes, within a day, the workflows
that drive your agents and the automation scripts that run with your
automation secrets. Protect the ref in the set repository. To control when
a change arrives, pin a tag or a commit in `ref`.

### Components

A set component is a folder of scripts for the task image. Name a script in
the local `runtime/runtime.yaml`, for `install` or for `version`:

```yaml
task_image:
  components:
    - { name: glab, install: { set: team/glab/install.sh } }
```

The script is read from `{catalog}/sets/team/components/glab/`. Only a
reader of a catalogue with the `sets` folder finds it:

| Reader | Set components |
| --- | --- |
| The local controller, without `controller.local.catalog` | Read from the server's catalogue. |
| The local controller with `controller.local.catalog` | Read from `sets/` of that catalogue. The server does not write copies there. |
| `narsor-cli image build` | Read from `sets/` of its catalogue: use it on the computer of a local server. |
| The Kubernetes controller | Not read: its catalogue is the ConfigMap. The copies stay on the server volume, so a Kubernetes instance cannot use set components. |

The fingerprint of a built image does not include the script text. After
the set changes a script, build the image again (`narsor-cli image build`),
or change the output of the component's `version` script.
