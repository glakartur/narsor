# The catalogue: profiles, task images and secrets

The catalogue defines what tasks run with: profiles, the runtimes,
repositories, workflows, automations and queues. The owner of an instance
edits it in a folder on their own computer (`client.catalog`, `{catalog}`
below) and **approves** it. The approval activates one complete version on the
server. The instance uses only the active version: it never reads your folder.

```mermaid
flowchart LR
    folder["{catalog}<br/>on your computer"] --> approve["approval"]
    sets["catalog sets<br/>(git)"] --> approve
    approve --> store["versions on the server,<br/>one is active"]
    store --> use["tasks, automations"]
    class folder,sets ext
    class approve,use narsor
    class store focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

| Topic | Page |
| --- | --- |
| Approve, compare, download and restore a catalogue; add and change a set | [`narsor-cli catalog`](cli.md#catalog), [*Catalogue*](tui.md#the-catalogue) in the TUI, [the Catalogue page](web.md#the-catalogue-page) of the browser interface |
| Workflows | [Workflows](workflows.md) |
| Automations and queues | [Automations and queues](automations.md) |
| The images of tasks and automation scripts | [The runtime images](task-image.md) |

An instance without an approved catalogue refuses a new task and names
`narsor-cli catalog approve`. A task that exists already waits, and goes on
after the approval.

## Who reads what

A server has exactly one controller (`server.controller`, see
[Configuration](configuration.md)).

* **The server** reads the active version. When a task is **created**, it
  seals the task definition
  (the workflow, the inputs, the repositories, the workspace, the title and
  the ticket, and the profile and harness the owner asks for, by name) with
  a digest.
* **The controller** reads no catalogue. At the first start of a task it asks
  the server for the profile and the task image
  (with its tools and secrets), both of the active version of the catalogue,
  and assembles the task's **environment** from them and from its own runtime
  bundle. It seals the environment with its own digest and reports it to
  the server. The
  server stores this pinned environment and does not interpret it. Later
  starts use the same environment.

The files and `start` scripts of the components are not part of the
environment: every start of a task gets those of the active version (see
[The start script and its files](local-docker.md#the-start-script-and-its-files)).

Because the controller assembles the environment, a problem with it (an
image without a digest, a missing secret, an unknown profile) does not
refuse `task create`. The task stops at its first start and shows the
problem, which names what is missing. Correct and approve the catalogue, or
store the secret, then start the task again.

The environment of a task is assembled again only when the owner refreshes
it (`narsor-cli task refresh-env <task>`): the controller assembles it at the
next start, and the task's events record "environment refreshed" (with the
old and new identity and the difference) or "environment unchanged". The
workflow, the inputs and the workspace do not change (see
[Refresh the environment of a task](local-docker.md#refresh-the-environment-of-a-task)).

```mermaid
flowchart LR
    subgraph cat["active version of the catalogue"]
        wf["workflows/, repositories/"]
        pr["profiles/,<br/>the task image"]
    end
    create(["task create"]) --> def["task definition<br/>sealed by the server"]
    wf -- "read at creation" --> def
    def --> ctl["controller<br/>first start"]
    pr -- "given by the server<br/>at the first start" --> ctl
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

| What | File in your folder | Read from the active version by |
| --- | --- | --- |
| Workflows | `{catalog}/workflows/{name}.yaml` | the server, at creation |
| Repositories | `{catalog}/repositories/{id}.yaml` | the server, at creation |
| Profiles | `{catalog}/profiles/{id}.yaml` | the server, which gives the profile to the controller at the first start |
| The two runtimes (images of tasks and of automation scripts) | `{catalog}/runtime/runtime-runner.yaml`, `{catalog}/runtime/runtime-automation.yaml` and `{catalog}/runtime/components/{name}/` | the controller, which gets the images and the component files from the server (see [The runtime images](task-image.md)) |
| Runtime bundle | not in the catalogue: `NARSOR_RUNTIME_BUNDLE` of the Kubernetes controller, set from the Narsor release; a local controller mounts the runner of its host | the controller, at the first start |
| Default profile | setting `server.defaults.profile` (default `default`) | the server, at creation |
| Automations and queues | `{catalog}/automations/{name}/` (`automation.yaml`, `check.sh`, optional `in.sh`, `out.sh`), `{catalog}/queues/{name}.yaml` | the server, at every run; not sealed into a task (see [Automations and queues](automations.md#2-the-catalogue-files)) |
| Catalog sets | registration `{catalog}/catalog-sets.yaml` | the server, which reads the approved copy of each set as the local items (see [Catalog sets](#catalog-sets)) |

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
**task image** of the active version. A workflow and a repository do not
choose an image, and a workflow state cannot set its own `image`. You
define the image in `runtime/runtime-runner.yaml`, and an approval builds it
(see [The runtime images](task-image.md)). Automation scripts run in the image
of `runtime-automation`.

```mermaid
flowchart TD
    q0{"Does the controller<br/>run images?"} -- "no (process mode)" --> p0["no task image"]
    q0 -- yes --> q1{"Has the active version<br/>a task image?"}
    q1 -- no --> w0["the task waits:<br/>task image missing"]
    q1 -- yes --> i0["that image,<br/>pinned at the first start"]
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

**Images by digest.** The version names the task image by digest
(or, for the local Docker mode, by the local image id; the names in a registry are in [The image names in a registry](task-image.md#the-image-names-in-a-registry)). On Kubernetes the runtime bundle must be pinned by digest too.

Digests are recorded in the task's pinned environment
(`ResolvedEnvironment`); a later change of any component affects only tasks
that start for the first time afterwards and tasks whose environment the
owner refreshes. Two tasks with the same image, bundle, profile, secrets and
harness have the same `environment_identity`. The harness recorded there is
the task's fallback, not a pin: a running task follows the installation's
default harness (see
[The agent harness](tasks.md#the-agent-harness-and-the-conductor)).

## Secrets

A task secret is declared **by name** in the catalogue, with how the runner
receives it:

* in a profile (`secrets` of `profiles/{id}.yaml`);
* in a component of `runtime-runner` (`secrets` of its `component.yaml`),
  which the active version carries; not used in the process mode;
* as a repository's `git_credential` (delivered to git only: for the clone
  and every later git command of the task in that repository; see
  [Git access](#git-access)).

The value never is in the catalogue. You store it with
`narsor-cli secret set <name> --runtime runner` (see
[`secret`](cli.md#secret)). The command goes through the server, so it works
the same with a remote server. The controller that runs the task finds the
value by its name:

| Controller | Where the values are |
| --- | --- |
| local | its **token store**, written with `narsor-cli secret set <name> --runtime runner` (see [Tokens](local-docker.md#tokens)). The Docker work mode mounts the values a task needs into the container; the process mode copies them into the runner's private workload folder, which goes with the workload. A secret that is not in the token store stops the launch with a message that names `narsor-cli secret set <name> --runtime runner`. |
| Kubernetes | one Secret of the task namespace, `task_secret` of `backend.yaml` (default `narsor-task-secrets`): each key is a secret name. `secret set` writes one key of it. |

The values of the automations (`--runtime automation`) are in the Secret
`narsor-observer-secrets` on Kubernetes, and in `server.observer.secrets_dir`
otherwise.

Rules:

* The control plane stores **references only** (`name`, `tool`, `key`,
  `delivery`); no API response, event, log or launch spec carries a value.
* Delivery is either an environment variable of the runner process
  (`env: NAME`; `PATH`, `HOME`, `USER`, `SHELL` are reserved) or a file under
  the task's private `$HOME` (`file: relative/path`), exactly one. Two
  secrets cannot have the same delivery target.
* A missing value stops the task at its start with a problem that names the
  secret. On every backend the message gives the
  `narsor-cli secret set <name> --runtime <runtime>` command to run.
* On Kubernetes the chart does not create the task Secret. The first
  `narsor-cli secret set` creates it when it is missing. You can also create
  it with one key for each secret name that `runtime-runner` or a profile
  declares:

  ```bash
  kubectl -n narsor-u-alice create secret generic narsor-task-secrets \
    --from-literal=github-token=<token>
  ```

  Each task Pod mounts only the keys its environment declares, read-only
  and as optional items. The runner checks every declared secret before any
  work and reports the missing one. Add a key later with
  `narsor-cli secret set` (or with
  `kubectl -n narsor-u-alice edit secret narsor-task-secrets`); the next start
  of the task uses it.
* The Kubernetes controller can *create* Secrets (its per-incarnation launch
  Secrets) and *patch* one key of the task Secret and of
  `narsor-observer-secrets`. It has no right to get, list, watch or update a
  Secret (see [Secrets on Kubernetes](kubernetes.md#secrets-on-kubernetes)). Which secret names a task
  uses comes only from the owner's catalogue; Narsor has no allowlist of
  Secrets. A cluster that must restrict which Secrets task Pods mount does
  so with its own admission policy.
* Secrets are mounted read-only and recreated on every start; they are
  never copied into the workspace, the task storage or the control plane.
  Their validity and rotation are the owner's and the tool provider's
  responsibility.
* An external local controller of a network server (see
  [An external local controller](../operations/server.md#an-external-local-controller))
  uses only the secrets in its own token store.

### Secrets of automations

Automation secrets are a separate scope. The secrets of the catalogue's
[automations](automations.md) are not task secrets: a task or a profile
cannot use them, and an automation cannot use a task secret. Both may use the
same name, for example `gitlab-token`: the values are separate.

A secret of the automations is declared in the `automation.yaml` of one
automation, or in a component of `runtime-automation`. Where the values are
and which script gets them is in
[Secrets of the observer worker](../operations/observer-worker.md#secrets).

## Git access

Your computer fetches [catalog sets](#catalog-sets) with git, and a task
clones its repositories with git.

| git runs for | With whose access |
| --- | --- |
| A fetch of a catalog set | Your own git setup: credential helpers, SSH keys, SSH agent and `~/.ssh/known_hosts` |
| A repository of a task | The repository's `git_credential` ([Git secrets](#git-secrets)), else the git setup of the place where the task runs |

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

Do not write a password, a token or an `https://` user name into the address
of a repository or a catalog set. An approval refuses it, because a version
is stored in the instance. Use a [git secret](#git-secrets).

git reads the text as written: the scheme is case-sensitive (`HTTPS://` is
refused), and `https:host/x` is the short SSH form to the host `https`.

### Git secrets

A repository's `git_credential` names a secret for git. Its value says its
kind:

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
| Your computer, for a set fetch | your own SSH setup: `~/.ssh/known_hosts` | your own `ssh-keygen -R <host>` |
| Your computer, for the branch list of a set repository | `{state}/narsor-catalogue/<instance>/git/known_hosts` | `ssh-keygen -R <host> -f <the file>` |
| A task of a local controller in the Docker work mode | `{state_root}/narsor-controller-local/ssh/known_hosts` on the controller's computer | `narsor-cli ssh-host-key forget <host>` on that computer |
| A task of a Kubernetes controller | `/var/lib/narsor-controller/ssh/known_hosts` on the controller's state volume `narsor-controller-state` | `kubectl -n <namespace> exec deploy/narsor-controller -- narsor-controller kubernetes ssh-host-key forget <host>` |
| A task of a local controller in the process work mode | your own SSH setup: `~/.ssh/known_hosts`, your SSH config and agent | your own `ssh-keygen -R <host>` |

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

An SSH remote needs `ssh` where git runs: a task image of your own needs
OpenSSH (see
[The task base image](../operations/container-images.md#the-task-base-image)).

## Catalog sets

A **catalog set** is a group of catalogue items that a team keeps in a git
repository. Many instances can use one set. A set can hold workflows,
automations, queues, repositories, runtime components and its own
[runtimes](#runtimes-of-a-set). The items of a set
have the names `<prefix>/<name>`, for example `team/review`. A new state of a
set reaches the instance only with an approval.

```mermaid
flowchart LR
    reg["{catalog}/catalog-sets.yaml<br/>prefix, url, ref, file"] --> fetch["your computer:<br/>catalog check,<br/>approve --sets"]
    repo["git repository<br/>set file + items"] -- "git fetch<br/>(one commit, https or SSH)" --> fetch
    fetch -- "the listed items" --> ask["approval"]
    ask --> use["active version:<br/>team/review, team/api,<br/>team/ci-green, …"]
    class fetch,ask narsor
    class use focal
    class repo,reg ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

### Register a set

The owner registers the sets of an instance in `{catalog}/catalog-sets.yaml`.
The registration is a part of the catalogue: it needs an approval too.

```yaml
# {catalog}/catalog-sets.yaml
sets:
  team:                          # the prefix
    url: https://git.example.com/team/narsor-catalog.git
    ref: v1.4.0                  # optional: the default branch when unset
    file: narsor-set.yaml
    credentials: [gitlab-token]  # optional
```

`sets` is a map. The key of each entry is the prefix of the set. A prefix that
occurs twice, a `prefix` field inside an entry and a list under `sets` make the
file unusable.

| Field | Meaning |
| --- | --- |
| *the key of the entry* | Required. The prefix: the first part of the names of the set's items. 1–32 characters of `[a-z0-9-]`, starting with a letter or a digit. It can occur only once in the file. `local` is reserved for your own catalogue and is refused. |
| `url` | Required. The repository: an `https://` or SSH remote to any host (see [Remotes](#remotes)). |
| `ref` | A branch, a tag or a full commit id. Without it, the default branch. A commit id needs a git host that allows a fetch of a reachable commit (GitHub and GitLab do). |
| `file` | Required. The path of the set file in the repository. |
| `secret` | Not used for the fetch, which uses your own git access. An automation or a component of a set that names this secret is refused. |
| `credentials` | The task secrets that the set's repositories may name as `git_credential`. |
| `local_files` | Your local files for the slots of the set's components: component, then slot, then a local path. See [Local files of a set component](#local-files-of-a-set-component). |

A fetch gets only the one commit of `ref`. An example with comments is
[`examples/catalog/catalog-sets.yaml.example`](../../examples/catalog/catalog-sets.yaml.example).

### Add or change a set with the set editor

You do not have to edit `catalog-sets.yaml` by hand. The set editor adds a set
and changes one. Use **N** (new) and **E** (edit) in [*Catalogue*](tui.md#the-set-editor)
of the TUI, **New set** and **Edit set** on the
[Catalogue page](web.md#the-set-editor), or
[`narsor-cli catalog set`](cli.md#catalog-set).

```mermaid
flowchart LR
    p1["1. prefix, url, ref,<br/>file, credentials"] --> read["read the set file<br/>(your git access, consent)"]
    read --> p2["2. linked files:<br/>a path for each slot"]
    read --> p3["3. secrets:<br/>has a value / no value"]
    p2 --> save["save:<br/>one entry of<br/>catalog-sets.yaml"]
    p3 --> save
    save --> check["not approved:<br/>Check, Approve"]
    class p1,read,p2,p3 narsor
    class save,check focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
```

| Part | What you give or see |
| --- | --- |
| 1. Repository and set file | The prefix (a new set only: the prefix of an existing set is read-only), `url`, `ref`, `file` and `credentials`. The editor then reads the set file with your own git access. It asks the same first-fetch [consent](cli.md#consent) as a check. A read saves nothing. |
| 2. Linked files | One row for each slot that the components of the set declare: a local path, or none. See [Local files of a set component](#local-files-of-a-set-component). |
| 3. Secrets | The secrets of the set (the runtime secrets and the `credentials` names). Each shows `has a value` or `no value`, never the value. A value that you type in the masked field goes to the instance on the route of `narsor-cli secret set` (see [Secrets](#secrets)). It is in no file of the catalogue folder. |

After a change of part 1 (also of `credentials`), the rows of parts 2 and 3 are
from the last read. You cannot save before a read, or after a change of part 1
without a new read. Read the set file again first.

| Rule | Meaning |
| --- | --- |
| The file that is written | Only the entry of the set in `catalog-sets.yaml`, as text. The comments and the other sets stay. A new set goes to the end. |
| A change on the disk | When `catalog-sets.yaml` changed after the editor opened, the save is refused. The values in the form stay. |
| A required slot | A path that does not exist is refused, with a message that names the slot. An optional slot can stay empty. |
| After the save | The set is not approved. *Actions* is limited to the set and offers **Check** and **Approve**. |
| Not possible | `E` on `local`, or on a set that is no longer in `catalog-sets.yaml`: the editor shows the reason. Removing a set, renaming a prefix and the `secret` field are not part of the editor. Remove a secret value with `narsor-cli secret remove`. |

The editor and `narsor-cli catalog set` refuse these values and name the field:
the prefix `local`, a prefix that exists, a prefix that is not valid, an address
that is not `https://` or SSH or has a login or a token, and an empty set file
path. A refusal writes nothing.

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
runtimes:                                    # optional, see "Runtimes of a set"
  runner: runtime/runner.yaml                # files; both keys are optional
  automation: runtime/automations.yaml
egress:                                      # optional, task egress allowlist entries
  - host: pypi.org                           # port 443
  - host: git.example.org
    ports: [22]
  - cidr: 10.2.0.0/16                        # a CIDR needs ports
    ports: [5432]
```

The `egress` entries reach the instance with the approval of the
catalogue, as read-only entries with the set prefix (see
[Task egress](kubernetes.md#task-egress)). They apply on Kubernetes only.

Only the listed items are copied. A set with a problem is not copied: the
approved copy stays in use, and `catalog check` shows the problem. Problems are:

| Problem | Example |
| --- | --- |
| The set file | An unknown key (also in `runtimes`), an `egress` entry that is not usable (for example a CIDR without ports), a runtime path that is empty, absolute or not inside the repository, no `name`, a `version` other than `1`, a name listed twice. |
| A listed path | Missing, outside the repository, in `.git`, a file where a folder is expected (or the reverse), a symbolic link in a copied folder. |
| A limit | More than 1000 files or 20 MiB copied, a fetch step over 10 min, another git command over 120 s. |
| The fetch | The host refuses the URL or your access, the ref does not exist. |
| The SSH host key | The host shows another key than the recorded one (see [SSH host keys](#ssh-host-keys)). |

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
| Runtime | `team/runtime-runner`, `team/runtime-automation` | `narsor-cli catalog status`, `--without` (see [Runtimes of a set](#runtimes-of-a-set)) |

### Runtimes of a set

A set can bring its own [runtimes](task-image.md). The `runtimes` map of the
set file names the files. Each path is from the
repository root, like a listed item, and may be anywhere in the repository.
A path must name an existing file inside the repository. A set that names no
runtime file uses the runtimes of the owner. The sync does not read a
`runtime/runner.yaml` or `runtime/automations.yaml` that the set file does not
name.

| Key in `runtimes` | Runtime | Image of | Name in `catalog status` |
| --- | --- | --- | --- |
| `runner` | runner | the tasks of the set | `team/runtime-runner` |
| `automation` | automation | the scripts of the set's automations and queues | `team/runtime-automation` |

A named file that is missing, is a folder, or leaves the repository is a
problem of the set. The sync copies each file as `runtime/runner.yaml` or
`runtime/automations.yaml` in the copy of the set.

The format is the one of the owner's
[runtime files](local-docker.md#the-runtime-definitions). The runtime names
its components by their plain name: the component of its own set if the set
has it, else a local component. A qualified name (`other/rust`) is refused.

```yaml
# the file that `runtimes.runner` names, in the set repository
base: debian:trixie-slim
components: [rust]          # team/rust if the set has it, else the local rust
```

Each kind is chosen on its own:

```mermaid
flowchart TD
    q0{"Which task or script?"}
    q0 -- "a task: its workflow, or<br/>the automation that created it,<br/>comes from set P" --> q1{"Has P a<br/>runner runtime?"}
    q0 -- "a script of an automation<br/>or queue of set P" --> q2{"Has P an<br/>automation runtime?"}
    q0 -- "any other case" --> o0["the owner's runtime"]
    q1 -- yes --> s0["the runtime of P"]
    q1 -- no --> o0
    q2 -- yes --> s0
    q2 -- no --> o0
    class s0 focal
    class o0 narsor
    class q0,q1,q2 ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

| Case | Runtime of the task |
| --- | --- |
| A person or a client creates a task for `team/review` | `team` |
| A person or a client creates a task for the local workflow `fix` | the owner's |
| A run of the automation `team/triage` creates a task, also for a local workflow | `team` |
| A local automation creates a task for `team/review` | the owner's |

A task records its runtime when it is created. Its image, its outdated check
and `task refresh-env` use the current image of that runtime. A task gets
exactly the [secrets](#secrets) of its runtime and of its profile, and a
script exactly those of its runtime. If the set file no longer names a
runtime, its tasks and scripts use the owner's runtime after the next approval.

A problem in a set runtime blocks the approval. The message names the set and
the file in the copy, for example `team` and `runtime/runner.yaml` for the file
that `runtimes.runner` names. An approval builds one
image for each runtime that has a definition, and keeps the image of a runtime
that did not change.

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
repository: `--repository code=team/api` is in `workspace/code/`. Set repositories are read-only:
`narsor-cli repo add team/api` and `repo remove team/api` are refused. Change
the repository entry in the set repository.

### Updates and status

Narsor fetches a set only on your computer: when you run a check or
`approve --sets`, and in the background checks of the TUI and of `narsor-web`
(`client.image.check_interval`). Before the first fetch of a repository Narsor
asks for your [consent](cli.md#consent). The approval shows what changed in each
set. An approval without a new fetch keeps the approved copy.

A task that already uses a set workflow keeps the definition it sealed at
creation.

| Where | What |
| --- | --- |
| [`narsor-cli catalog status`](cli.md#catalog) | What of the sets waits for an approval, and the problems of the last check on your computer. |
| [`narsor-cli catalog check`](cli.md#catalog) | Fetches the sets to your computer. |
| The [**Catalogue** page](web.md#the-catalogue-page) of the browser interface, and [*Catalogue*](tui.md#the-catalogue) in the TUI | The sets with one mark each, the state of each set, the approval of all sources or of one set, and the check for new versions of all sources or of one set. |

### Secrets and credentials

| Secret | Where the value is | Who uses it |
| --- | --- | --- |
| The access to the set repository | Your own git setup | Your computer, for the fetch |
| The secrets of a set automation | The secrets directory of the automations, as for a local automation (see [Secrets of automations](#secrets-of-automations)). | The observer worker. |
| A set repository's `git_credential` | The task secrets (see [Secrets](#secrets)). | The task, for the clone and its own git (see [The task's own git](#the-tasks-own-git)). |

A set repository can name only the credentials of the `credentials` list in the
registration. A repository that names another credential is not usable.

### Trust

Anyone who can push to the tracked ref can propose workflows that drive your
agents and automation scripts that run with your automation secrets. Read the
differences before you approve them. To control when a change arrives, pin a tag
or a commit in `ref`.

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
| A new secret, or a new variable or file for it, needs your consent. | A set may not ask for a value without your knowledge. |

`narsor-cli catalog approve`, [*Catalogue*](tui.md#the-catalogue) in the TUI
and the [Catalogue page](web.md#the-catalogue-page) show the new secret and
the changed scripts, and ask (see [Consent](cli.md#consent)).

### Local files of a set component

A set `files/` folder is the same for every user. For personal files, such as
your `AGENTS.md`, the component declares a slot, and you map the slot to a
path on your computer.

```mermaid
flowchart LR
    slot["component.yaml of the set:<br/>local_files slot"] --> read["your computer, at a check<br/>and at an approval"]
    map["your catalog-sets.yaml:<br/>slot -> local path"] --> read
    read -- "the file or folder" --> ver["approved version:<br/>files/ of the component"]
    ver --> start["start script:<br/>$NARSOR_COMPONENT_FILES"]
    class slot,map ext
    class read narsor
    class ver,start focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

The set declares the slots in the `component.yaml` of the component:

```yaml
# components/claude-home/component.yaml in the set repository
local_files:
  - { name: agents, to: .claude/AGENTS.md }
  - { name: skills, to: .claude/skills, optional: true }
```

You map them in `{catalog}/catalog-sets.yaml`:

```yaml
sets:
  team:
    # url, file, ...
    local_files:
      claude-home:                       # the component
        agents: ~/.claude/AGENTS.md      # the slot: an absolute path or one below ~/
```

| Field of a slot | Meaning |
| --- | --- |
| `name` | Required. `[a-z0-9][a-z0-9-]*`. Unique in the component. |
| `to` | Required. A relative path below `files/`. It has no `..`, no `~`, no `.git` and does not start with `/`. It does not overlap `files/` of the component or another slot. |
| `optional` | `false` by default. |

Only the owner of the instance names local paths. `local_files` in a
component of your own is a problem.

**What Narsor does.** At each check and each approval of a selection that
includes the set, your computer reads the mapped file or folder and adds it to
`files/` of the component in the approved version. A start script reads it in
`$NARSOR_COMPONENT_FILES` (see
[The start script and its files](local-docker.md#the-start-script-and-its-files)).
Docker mode and Kubernetes deliver it as they deliver `files/`. A change of a
local file shows as a difference of the set and builds no image. An approval
from another computer reads the files of that computer. When the set is left
out of an approval, the content stays as approved.

| Rule | Meaning |
| --- | --- |
| A folder | Narsor takes nested files with their paths and the executable bit. It skips editor files. |
| A symbolic link | The mapped path itself can be a link. In a folder, Narsor follows only links whose target is inside the folder. A link to a target outside, a loop or a file that is not regular is a problem. |
| The limit | 512 KiB for `files/`, the `start` script and all slots of the component together. More is a problem that names the component. |
| A required slot | It needs a mapping and an existing path. Without them the approval is blocked, and the problem names the set, the component, the slot and the key to add, for example `sets.team.local_files.claude-home.agents`. |
| An optional slot | A slot without a mapping or path is empty. It is not a problem. |
| A mapping that no slot uses | A warning. It does not block. |

`narsor-cli catalog`, the TUI and the web [Catalogue page](web.md#the-catalogue-page)
list the slots in the proposal: component, slot, target, local path and state.

| State | Meaning |
| --- | --- |
| `mapped` | The path is read. |
| `unmapped (optional)` | An optional slot with no mapping, or with a path that does not exist. It is empty. |
| `missing` | A required slot with no mapping, or with a path that does not exist. The approval is blocked. |
| `problem` | The path cannot be used (for example it is not an absolute path or one below `~/`), or the target or the content has a problem. The approval is blocked. |

> **Warning:** the files must hold no credentials. Every task that uses the
> component can read them, and Narsor does not mask them. Use `secrets`.

## Assumptions

* The model of the set editor is in this page, under
  [Catalog sets](#add-or-change-a-set-with-the-set-editor). The TUI, web and CLI
  pages show only what you do there and link here. Not taken: a new page for the
  editor, because the topic fits the catalogue page.
* No section in `updates.md`: the change adds no protocol and no stored data
  format. `catalog-sets.yaml` keeps its format.
* No `diagram-design` picture: a Mermaid flow shows the three parts well.
