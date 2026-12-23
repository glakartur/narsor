# The catalogue: profiles, task images and secrets

The catalogue is the directory (`server.catalog`) where the owner of a
control plane defines what tasks run with: profiles, the runtimes,
repositories, workflows, automations and queues. On your own computer it is
a directory; on a Kubernetes instance it is the ConfigMap `narsor-catalog`
(see [below](#the-catalogue-in-a-configmap)).

Workflows are described in [Workflows](workflows.md), automations and
queues in [Automations and queues](automations.md). The images of the tasks
and of the automation scripts are defined on your own computer and published
to the server: see
[The runtime images: check, build and publish](task-image.md).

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
* **The controller** reads the profiles. At the first start of a task it
  assembles the task's **environment** from them, from the task image that
  the owner published (with its tools and secrets) and from its own runtime
  bundle. It seals the environment with its own digest and reports it to
  the server. The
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
    end
    pub["published task image<br/>(on the server)"]
    create(["task create"]) --> def["task definition<br/>sealed by the server"]
    wf -- "read at creation" --> def
    def --> ctl["controller<br/>first start"]
    pr & pub -- "read at the first start" --> ctl
    ctl --> env["environment<br/>sealed by the controller,<br/>pinned by the server"]
    refresh(["task refresh-env"]) -. "assemble again<br/>at the next start" .-> ctl
    def & env --> run["runner<br/>verifies both digests"]
    aut["automations/, queues/"] -- "read at every run,<br/>never sealed" --> obs["observer worker"]
    class def,env focal
    class ctl,run,obs narsor
    class create,refresh,pub ext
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
| The two runtimes (images of tasks and of automation scripts): the definitions | `{catalog}/runtime/runtime-runner.yaml`, `{catalog}/runtime/runtime-automation.yaml` and `{catalog}/runtime/components/{name}/` on your computer | the clients, when they check and build (see [The runtime images](task-image.md)); a local controller, only to confirm [host files](local-docker.md#host-files) |
| The two runtimes: what runs | one published record for each on the server | the controller: `runtime-runner` at the first start of a task, `runtime-automation` for the automation worker |
| Runtime bundle | not in the catalogue: `NARSOR_RUNTIME_BUNDLE` of the Kubernetes controller, set from the Narsor release; a local controller mounts the runner of its host | the controller, at the first start |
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
secrets:                   # each with its delivery: env or file (exactly one)
  - { name: github-token, env: GH_TOKEN, tool: gh }   # tool is an optional label
```

A profile cannot add tools: the key `tools` is refused. Add each tool as a
component of `runtime-runner` (see
[The component file](local-docker.md#the-component-file)).

## Task image and digests

Every task that runs in an image (Kubernetes, local Docker mode) runs in the
**published task image** of the server. A workflow and a repository do not
choose an image, and a workflow state cannot set its own `image`. You
define the image in `runtime/runtime-runner.yaml` on your computer, and a
client builds and publishes it after you confirm (see
[The runtime images: check, build and publish](task-image.md)). Automation
scripts run in the published image of `runtime-automation`.

```mermaid
flowchart TD
    q0{"Does the controller<br/>run images?"} -- "no (process mode)" --> p0["no task image"]
    q0 -- yes --> q1{"Is a task image<br/>published?"}
    q1 -- no --> w0["the task waits:<br/>task image missing"]
    q1 -- yes --> i0["the published image,<br/>pinned at the first start"]
    class i0 narsor
    class p0,w0 ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

Every secret of a component of `runtime-runner` is a task secret, see [Secrets](#secrets). The problems a task
can stop with at its start are in
[Problems at task start](task-image.md#problems-at-task-start).

```yaml
# {catalog}/repositories/api.yaml (narsor-cli repo add …, then edit)
remote: https://github.com/acme/api.git
git_credential: github-token     # optional: the secret for the clone and the task's own git
```

A repository file refuses a key that it does not know, for example
`base_image`.

**Images by digest.** The published record names the task image by digest
(or, for the local Docker mode, by the local image id). On Kubernetes the runtime bundle must be pinned by digest too.

Digests are recorded in the task's pinned environment
(`ResolvedEnvironment`); a later change of any component affects only tasks
that start for the first time afterwards and tasks whose environment the
owner refreshes. Two tasks with the same image, bundle, profile, secrets and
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
  `catalog_dir` (default `/etc/narsor/catalog`) and reads the
  `profile-{id}.yaml` keys directly, with no cache. The kubelet updates
  the mounted files after a short delay, so an edit reaches the next
  environment the controller assembles without a restart.

A ConfigMap key cannot hold `/`, so the key names the target file:

| ConfigMap key | Catalogue file |
| --- | --- |
| `profile-{id}.yaml` | `profiles/{id}.yaml` |
| `workflow-{name}.yaml` | `workflows/{name}.yaml` |
| `automation-{name}--{file}` | `automations/{name}/{file}`, where `{file}` is `automation.yaml`, `check.sh`, `in.sh` or `out.sh` |
| `queue-{name}.yaml` | `queues/{name}.yaml` |
| `catalog-sets.yaml` | `catalog-sets.yaml` (the [catalog sets](#catalog-sets)) |
| any other key | the same name at the catalogue root |

A key that starts with `backend-` is ignored. The init script splits an
automation key at its last `--`: the file names have no `--`, so an automation name may have one. It empties
`automations/` and `queues/` before the copy, so an automation or a queue
removed from the ConfigMap is gone after the next start. It never touches
`repositories/`: the repository registry that `narsor-cli repo add` writes
stays on the server's volume. It never touches `sets/` either: the copies of
the [catalog sets](#catalog-sets) stay on the server's volume and survive a
restart. The ConfigMap has no runtime file and no component: the
definitions stay on your computer, and the instance reads only the published
records. A `runtime.yaml` key in an older ConfigMap is ignored. A queue is used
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
* in a component of `runtime-runner` (`secrets` of its `component.yaml`),
  which the published record carries; not used in the process mode;
* as a repository's `git_credential` (delivered to git only: for the clone
  and every later git command of the task in that repository; see
  [Git access](#git-access)).

The value never is in the catalogue. The controller that runs the task
finds it by its name:

| Controller | Where the values are |
| --- | --- |
| local | its **token store**, written with `narsor-cli secret set <name> --runtime runner` (see [Tokens](local-docker.md#tokens)). The Docker work mode mounts the values a task needs into the container; the process mode copies them into the runner's private workload folder, which goes with the workload. A secret that is not in the token store stops the launch with a message that names `narsor-cli secret set <name> --runtime runner`. |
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
  `narsor-cli secret set <name> --runtime runner` command to run.
* On Kubernetes the chart does not create the task Secret. Create it with
  one key for each secret name that `runtime-runner` or a profile declares:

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
cannot use them, and an automation cannot use a task secret. Both may use the
same name, for example `gitlab-token`: the values are separate.

A secret of the automations is declared in the `automation.yaml` of one
automation, or in a component of `runtime-automation`. Where the values are
and which script gets them is in
[Secrets of the observer worker](../operations/observer-worker.md#secrets).

The fetch secret of a catalog set is a file of the same directory. The
server reads it for the fetch (see
[Secrets and credentials](#secrets-and-credentials)).

## Git access

The server fetches [catalog sets](#catalog-sets) with git, and a task
clones its repositories with git. Both follow the rules of this section.

### Remotes

A set `url`, the `remote` of a set's repository entry and a repository that
a task clones accept these remotes, to any host: a public host, a host on
your private network and this machine.

| Remote | Example | Accepted |
| --- | --- | --- |
| `https://` URL | `https://git.example.com/team/api.git` | yes |
| SSH URL | `ssh://git@git.example.com:2222/team/api.git` | yes |
| SSH, short form | `git@git.example.com:team/api.git` | yes |
| `http://`, `git://`, `file://` URL | `http://git.example.com/api.git` | no |
| A path on the disk | `/srv/git/api.git`, `../api` | no |
| A transport (`ext::`, `<transport>::`) | `ext::sh -c …` | no |
| A user, host or path that starts with `-` | `ssh://-oProxyCommand=…/x` | no |

git reads the text as written: the scheme is case-sensitive (`HTTPS://` is
refused), and `https:host/x` is the short SSH form to the host `https`.

On a local controller that serves a server on another machine, a task
clones a repository only after you approve its address, unless you trust
that server (see
[Repository addresses](../operations/server.md#repository-addresses)).

### Git secrets

A set's fetch `secret` and a repository's `git_credential` name a secret
for git. Its value says its kind:

| The value | Kind | Remote |
| --- | --- | --- |
| Starts with a private key header (`-----BEGIN OPENSSH PRIVATE KEY-----`, `-----BEGIN RSA PRIVATE KEY-----`, …) | SSH private key, without a passphrase | SSH |
| Exactly two lines, `username=<name>` and `password=<password>` | User name and password | `https://` |
| Any other single line | Token; git gets it with the user name `x-access-token` | `https://` |

```text
username=ci-reader
password=<password>
```

The kind must fit the remote: an SSH key with an `https://` remote, or a
token with an SSH remote, is a problem. A key with a passphrase, a token
with more than one line, and a `username=` line without its `password=`
line are problems too. No problem text shows the value.

> **Warning:** the task can read its mounted `git_credential`, and it can
> fetch and push with it (see [The task's own git](#the-tasks-own-git)).
> Use a token or an SSH key limited to the repository, and protect its base
> branch on the git host.

### The task's own git

A repository's `git_credential` is also the git access of the task to that
repository. Every agent of the task, and the conductor, can run
`git fetch` and `git push` in the repository with it, with no step of the
workflow. No `gh auth setup-git` or `glab auth setup-git` is needed to
push.

| | |
| --- | --- |
| Which repositories | Every repository of the task with a `git_credential`, primary and secondary, and the conductor's clones of it (`repo_clone`). A repository without one is used as before. |
| Which host | Only the host (and port) of the repository's remote. git that asks another host gets nothing from the secret; your own git setup still answers for that host. |
| Your own helpers | For the repository's host, the secret replaces every credential helper of your git configuration, for example the one of `gh auth setup-git`. |
| A changed secret | The next git command uses the new value once it is mounted. |
| A resumed or moved task | Gets the access again at every start, also a task created before this version. |
| The value | Never on task storage: the repository's `.git/config` holds the path of the mounted secret only. An SSH key is copied for one `ssh` run into a private folder in the workload's temporary folder and removed after it. |

The real limit of what a task does in the repository is the scope of the
secret on the git host: Narsor sets no local rule that the agent could not
remove. So:

* give the secret only the repositories the task needs, and the rights it
  needs (write, if the workflow pushes);
* protect the base branch on the git host, for example with merge requests
  or pull requests only;
* keep `GH_TOKEN` or `GITLAB_TOKEN` (a profile or `runtime-runner` secret
  with `env` delivery) only for what needs the forge API, such as opening a
  merge request or reading CI.

An SSH key needs OpenSSH 8.4 or later in the task image. The task's ssh
reads, for the repository's host, the key and the recorded host keys
first, and then your own `~/.ssh/config`.

### SSH host keys

The first connection to an SSH host records the host's key (trust on first
use). Later connections check the key. When the host shows another key,
the fetch or the clone stops with a problem that names the host and the
command that forgets the recorded key. Forget the key only when you know
why it changed; the next connection then records the new key.

| Git runs on | Recorded in | Forget a key |
| --- | --- | --- |
| The server, for a set fetch and for the branch list of a set repository | `{state}/narsor-server/catalog-sets/known_hosts`; on Kubernetes on the server volume | `narsor-cli catalog-set forget-host-key <host>` (owner) |
| A task of a local controller in the Docker work mode, or of a local controller that serves a server on another machine | `{state_root}/narsor-controller-local/ssh/known_hosts` on the controller's computer | `narsor-cli ssh-host-key forget <host>` on that computer |
| A task of a Kubernetes controller | `/var/lib/narsor-controller/ssh/known_hosts` on the controller's state volume `narsor-controller-state` | `kubectl -n <namespace> exec deploy/narsor-controller -- narsor-controller kubernetes ssh-host-key forget <host>` |
| A task of a local controller in the process work mode that serves the server of its own machine | your own SSH setup: `~/.ssh/known_hosts`, your SSH config and agent | your own `ssh-keygen -R <host>` |

`<host>` is the host as the problem names it: `git.example.com`, or
`'[git.example.com]:2222'` for a port other than 22.

For a task, the controller records the keys of the task's SSH hosts before
the task starts (`ssh-keyscan`), and the task checks them strictly. So:

* the controller must reach the SSH host too; on Kubernetes the controller
  Pod needs that network access, not only the task Pod;
* the task waits while the controller records a key; if the host does not
  answer, the task status shows the reason and the controller tries again
  after one minute;
* a host that the task reaches but the controller did not record, for
  example the host of a submodule, stops the clone as an unknown host;
* a `known_hosts` file that a secret delivers into the task's private HOME
  is not used for the clone. SSH keys and the SSH config in that HOME are.

An SSH remote needs `ssh` in the image that runs git: the server and
controller images have it, and a task image of your own needs OpenSSH (see
[The task base image](../operations/container-images.md#the-task-base-image)).

## Catalog sets

A **catalog set** is a group of catalogue items that a team keeps in a git
repository. Many instances can use one set. A set can hold workflows,
automations, queues, repositories and task-image components. The server
fetches each registered set, keeps a copy and updates it every day. The
items of a set have the names `<prefix>/<name>`, for example `team/review`.

```mermaid
flowchart LR
    reg["{catalog}/catalog-sets.yaml<br/>prefix, url, ref, file"] -- "local check<br/>every 15 min<br/>or Check now" --> loop["server"]
    repo["git repository<br/>set file + items"] -- "git fetch once a day<br/>(one commit, https or SSH;<br/>1 h after a failure,<br/>or Update now)" --> loop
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
| `url` | Required. The repository: an `https://` or SSH remote to any host (see [Remotes](#remotes)). |
| `ref` | A branch, a tag or a full commit id. Without it, the default branch. A commit id needs a git host that allows a fetch of a reachable commit (GitHub and GitLab do). |
| `file` | Required. The path of the set file in the repository. |
| `secret` | The name of a file in the server's secrets directory. Its content is the secret for the fetch: a token, a user name and password, or an SSH key (see [Git secrets](#git-secrets)). |
| `credentials` | The task secrets that the set's repositories may name as `git_credential`. |

The server fetches only the one commit of `ref`, with no limit on the
size of the repository: a large repository uses space on the server's
state volume. The catalogue root must be writable by the server: the
copies are in `{catalog}/sets/`. An example with comments is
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
| A limit | More than 1000 files or 20 MiB copied, a fetch step over 10 min, another git command over 120 s. |
| The fetch | The host refuses the URL or the secret, the ref does not exist, the secret file is missing, the secret does not fit the URL. |
| The SSH host key | The host shows another key than the recorded one. The problem names the host and `narsor-cli catalog-set forget-host-key <host>` (see [SSH host keys](#ssh-host-keys)). |

### Names

Every set item has a qualified name `<prefix>/<name>`. A local name never
holds `/`, so a set item never replaces a local item.

| Item | Qualified name | Where you use it |
| --- | --- | --- |
| Workflow | `team/review` | `narsor-cli task create team/review`, the workflow lists |
| Repository | `team/api` | `--repository code=team/api` |
| Automation | `team/ci-green` | the queue lists, the run input `automation` |
| Queue | `team/merge-requests` | `watch.queue`, `narsor-cli queue list` |
| Component | `team/glab` | the `components` list of `runtime-runner.yaml` or `runtime-automation.yaml` |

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
| The fetch secret (`secret`) | A file of the automations' secrets directory (`narsor-cli secret set <name> --runtime automation`, see [Tokens](local-docker.md#tokens)). On Kubernetes, a key of the Secret `narsor-observer-secrets`. | The server, for the fetch. |
| The secrets of a set automation | The same directory, as for a local automation (see [Secrets of automations](#secrets-of-automations)). | The observer worker. |
| A set repository's `git_credential` | The task secrets (see [Secrets](#secrets)). | The task, for the clone and its own git (see [The task's own git](#the-tasks-own-git)). |

* A set automation that declares the fetch secret of any registered set is
  refused. A publication of `runtime-automation` in which a set component
  names a fetch secret is refused too.
* These refusals prevent a mistake, not an attack. In the Docker mode and on
  Kubernetes the automation worker has a copy of the whole secrets directory,
  and every automation script can read it (see
  [Where the worker runs](../operations/observer-worker.md#where-the-worker-runs)).
  Give a fetch secret read access to the set repository only.
* A set repository can name only the credentials of its `credentials` list.
  A repository that names another credential is not usable.

### Trust

Anyone who can push to the tracked ref changes, within a day, the workflows
that drive your agents and the automation scripts that run with your
automation secrets. Protect the ref in the set repository. To control when
a change arrives, pin a tag or a commit in `ref`.

### Components

A set component is a folder with a `component.yaml` and its scripts, in the
form of [a component of your own](local-docker.md#the-component-file). Name
it in one or both runtime files:

```yaml
# {catalog}/runtime/runtime-automation.yaml
base: debian:trixie-slim
components:
  - base-tools
  - team/glab
```

| Rule | Why |
| --- | --- |
| The folder must have a `component.yaml`. Without it, the check and the build stop with an error that names the set. | The set says how the component is installed and which secrets it needs. |
| `home` is refused. | A set may not copy files of your computer. |
| A new secret, or a new variable or file for it, needs your consent. | A set may not ask for a value without your knowledge. |

Only a manual check gives the consent, and accepts a changed `version` script:
`narsor-cli image check --runtime <runtime> --force` or **Check now**. An
automatic check only warns (see
[Changes of catalog sets](task-image.md#changes-of-catalog-sets)).

The component is read from `{catalog}/sets/team/components/glab/` of the
catalogue on your computer (`controller.local.catalog`, else
`server.catalog`), when a client checks or builds the image. Only a local
server writes copies of the sets there: on a computer without a local
server that fetches the set, the component is not found.
