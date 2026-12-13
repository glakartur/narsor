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
  a digest.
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
| Repositories and their base image (deprecated) | `{catalog}/repositories/{id}.yaml`, key `base_image` | the server, at creation |
| Workflow image | workflow `globals.image` | the server, at creation |
| Profiles | `{catalog}/profiles/{id}.yaml` | the controller, at the first start |
| Runtime bundle and tool images | `{catalog}/runtime/runtime.yaml` | the controller, at the first start |
| Global task image (fallback) | `{catalog}/runtime/runtime.yaml`, key `task_image`; its scripts in `{catalog}/runtime/components/` | the controller, at the first start |
| Default profile | setting `server.defaults.profile` (default `default`) | the server, at creation |
| Automations and queues | `{catalog}/automations/{name}/` (`automation.yaml`, `check.sh`, optional `in.sh`, `out.sh`), `{catalog}/queues/{name}.yaml` | the server, at every run; not sealed into a task (see [Automations and queues](automations.md#2-the-catalogue-files)) |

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

## Task image precedence and digests

A task that runs in an image (Kubernetes) needs a base image; without one
the task stops at its first start with a problem that names the workflow.
One task runs in one image: a workflow state cannot set its own `image`.
The image of a task is the first of:

1. the workflow's `globals.image`;
2. the repository's `base_image` — **deprecated**: it still works and logs a
   warning at task creation; move the image to `globals.image` or to the
   global task image;
3. the global `task_image` of `runtime.yaml`: the **built task image** when
   it has `components`, its `base` otherwise. The Kubernetes controller
   builds nothing: build the image on your own computer or in CI with
   `narsor-cli image build --push <registry-prefix>`, which pushes it and
   records it in `runtime.yaml` as `task_image.built` (see
   [The same image on Kubernetes](local-docker.md#the-same-image-on-kubernetes)).
   The task stops at its first start with a problem when:
   * the image has components, but no `built` record;
   * the `built` record was made from another `base` or other components
     (its `fingerprint` does not match): build again and update the
     catalogue;
   * a component has `home`: there is no host to copy files from. Install
     the files in the image or deliver them as a secret file.

   Every secret of the task image (`task_image.secrets` and each
   component's `secrets`) is a task secret, see [Secrets](#secrets).

The `globals.image` and the repository `base_image` are checked by the
server when the task is created; the rest is checked by the controller at
the first start. On Kubernetes:

```mermaid
flowchart TD
    q1{"workflow sets<br/>globals.image?"} -- yes --> i1["globals.image"]
    q1 -- no --> q2{"repository has<br/>base_image? (deprecated)"}
    q2 -- yes --> i2["repository base_image"]
    q2 -- no --> q3{"runtime.yaml<br/>task_image has components?"}
    q3 -- no --> i3["task_image.base"]
    q3 -- yes --> q4{"task_image.built<br/>matches the definition?"}
    q4 -- yes --> i4["task_image.built"]
    q4 -- "no record" --> e1["stops at start:<br/>never built"]
    q4 -- "other fingerprint" --> e2["stops at start:<br/>built from another definition"]
    class i1,i2,i3,i4 narsor
    class e1,e2 ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

```yaml
# {catalog}/repositories/api.yaml (narsor-cli repo add …, then edit)
remote: https://github.com/acme/api.git
base_image: ghcr.io/acme/api-dev@sha256:<64 hex>      # deprecated, still read
git_credential: github-token     # optional: the name of the secret used for the clone

# {catalog}/runtime/runtime.yaml — the last fallback
task_image:
  base: ghcr.io/acme/dev@sha256:<64 hex>
  components:
    - { name: glab, install: components/glab/install.sh }
  # written by `narsor-cli image build --push registry.example/team`
  built: { image: "registry.example/team/narsor-task-image@sha256:<64 hex>", fingerprint: "<64 hex>" }
```

**A tag needs a digest.** `globals.image` and a repository `base_image`
must be pinned on every controller: a reference without `@sha256:…` refuses
`task create` with "pin it as 'name@sha256:…'". On Kubernetes the images of
`runtime.yaml` (the bundle, the tools and `task_image.built`, or
`task_image.base` without components) must be pinned too; a tag stops the
task at its first start with the same message. Write images by digest. The
local Docker mode is different: it lets `docker` pull a tag of
`task_image.base` itself.

A workflow's `globals.image` overrides the repository image. Digests are
recorded in the task's pinned environment (`ResolvedEnvironment`); a later
change of any component affects only tasks that start for the first time
afterwards and tasks whose environment the owner refreshes. Two tasks with the same
images, bundle, tools, profile and harness have the same
`environment_identity`. The harness recorded there is the task's fallback, not
a pin: a running task follows the installation's default harness (see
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
| any other key | the same name at the catalogue root |

A key that starts with `backend-` is ignored. The init script splits an
automation key at its last `--`: the file names have no `--`, so an automation name may have one. It empties
`automations/` and `queues/` before the copy, so an automation or a queue
removed from the ConfigMap is gone after the next start. It never touches
`repositories/`: the repository registry that `narsor-cli repo add` writes
stays on the server's volume. The ConfigMap does not carry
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
