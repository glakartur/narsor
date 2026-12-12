# The catalogue: backends, profiles, task images and secrets

The catalogue is the directory (`server.catalog`) where the owner of a
control plane defines what tasks run on and with: backends, profiles, the
task image, repositories, workflows, automations and queues. On your own
computer it is a directory; on a Kubernetes instance it is the ConfigMap
`narsor-catalog` (see [below](#the-catalogue-in-a-configmap)).

Workflows are described in [Workflows](workflows.md), automations and
queues in [Automations and queues](observers.md), and the task image of the
Docker work mode in [Local tasks in Docker](local-docker.md#the-task-image).

## What is where

Everything below lives under the catalogue directory (`server.catalog`) of the
control plane and is read when a task is **created**: the result is sealed
into the task's launch spec. It is read again for that task only when the
owner refreshes the task's environment (`narsor-cli task refresh-env
<task>`), which seals the environment again under a new generation and
keeps the workflow, inputs and workspace (see
[Refresh the environment of a task](local-docker.md#refresh-the-environment-of-a-task)).

```mermaid
flowchart LR
    subgraph cat["catalogue (server.catalog)"]
        b["backends/"]
        pr["profiles/"]
        rt["runtime/runtime.yaml"]
        rp["repositories/"]
        wf["workflows/"]
    end
    create(["task create"]) --> seal["launch spec<br/>sealed by a digest"]
    cat -- "read once" --> seal
    refresh(["task refresh-env"]) -. "read again,<br/>new generation" .-> seal
    seal --> ctl["controller<br/>starts the workload"]
    seal --> run["runner<br/>verifies the digest"]
    aut["automations/, queues/"] -- "read at every run,<br/>never sealed" --> obs["observer worker"]
    class seal focal
    class ctl,run,obs narsor
    class create,refresh ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

| What | File |
| --- | --- |
| Backends | `{catalog}/backends/{id}.yaml` |
| Profiles | `{catalog}/profiles/{id}.yaml` |
| Runtime bundle and tool images | `{catalog}/runtime/runtime.yaml` |
| Repository base image (deprecated) | `{catalog}/repositories/{id}.yaml`, key `base_image` |
| Workflow image | workflow `globals.image` |
| Global task image (fallback) | `{catalog}/runtime/runtime.yaml`, key `task_image`; its scripts in `{catalog}/runtime/components/` |
| Default backend / profile | settings `server.defaults.backend` (default `local`), `server.defaults.profile` (default `default`); the owner can override the backend at runtime |
| Automations and queues | `{catalog}/automations/{name}/` (`automation.yaml`, `check.sh`, optional `in.sh`, `out.sh`), `{catalog}/queues/{name}.yaml`; read at every run, not sealed into a task (see [Automations and queues](observers.md#2-the-catalogue-files)) |

## Backend

```yaml
# {catalog}/backends/k8s.yaml
kind: kubernetes            # kubernetes | local | fake
trust_scope: dedicated      # workstation | dedicated | shared
capabilities:
  pause_resume: true
  persistent_storage: true
  archive: true
limits:
  max_concurrent_tasks: 3   # slots; see tasks.md
  default_resources: { cpu_millicores: 1000, memory_mib: 2048 }
  max_resources:     { cpu_millicores: 4000, memory_mib: 8192 }
  # optional slot-release periods, in whole seconds (1 to 86400); defaults shown
  slot_release_grace_secs: 300           # wait before a task in a transient state frees its slot
  slot_release_read_extension_secs: 180  # what a read of the task's details adds to that wait
  slot_reader_idle_secs: 120             # idle time after which the read-only runner of a stopped task is removed
  usage_wait_retry_secs: 900            # a task stopped on a harness usage limit without a reset time tries again after this
  usage_wait_margin_secs: 60             # what is added to a reported reset time before the task resumes
harnesses: [claude-code, codex]   # optional allow list
secret_delivery: platform         # none | platform
secrets:
  - name: github-token            # what profiles and repositories refer to
    tool: gh
    key: narsor-github/token      # Kubernetes: <secret-name>/<key> in the task namespace
    delivery: !env GH_TOKEN       # or: !file .config/gh/token  (relative to the private HOME)
```

The slot-release and usage-wait periods are described in
[Slots and the queue](tasks.md#slots-and-the-queue). The Kubernetes
controller has its own settings file, `backend.yaml`; see
[The instance chart](../operations/instance-chart.md#user-owned-objects).

## Profile

```yaml
# {catalog}/profiles/default.yaml
version: 3                 # bump on every change: it is part of the environment identity
harness: claude-code       # optional
settings: {}               # allowed settings
skills: []
tools: [gh]                # tool images from runtime/runtime.yaml
secrets: [github-token]    # names of backend secrets this profile may use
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

Every remote task needs a base image; a task without one is refused before
anything is queued. One task runs in one image: a workflow state cannot set
its own `image`. The image of a task is the first of:

1. the workflow's `globals.image`;
2. the repository's `base_image` — **deprecated**: it still works and logs a
   warning at task creation; move the image to `globals.image` or to the
   global task image;
3. the global `task_image` of `runtime.yaml`: the **built task image** when
   it has `components`, its `base` otherwise. A backend that runs images
   builds nothing: build the image on your own computer or in CI with
   `narsor-cli image build --push <registry-prefix>`, which pushes it and
   records it in `runtime.yaml` as `task_image.built` (see
   [The same image on Kubernetes](local-docker.md#the-same-image-on-kubernetes)).
   Task creation refuses:
   * `task_image_needs_build` — components, but no `built` record;
   * `task_image_stale` — the `built` record was made from another
     `base` or other components (its `fingerprint` does not match): build
     again and update the catalogue;
   * `task_image_home_unsupported` — a component has `home`: there is no
     host to copy files from. Install the files in the image or deliver
     them as a secret file.

   Every secret of the task image (`task_image.secrets` and each
   component's `secrets`) must be a backend secret, see [Secrets](#secrets).

For a backend that runs images (Kubernetes):

```mermaid
flowchart TD
    q1{"workflow sets<br/>globals.image?"} -- yes --> i1["globals.image"]
    q1 -- no --> q2{"repository has<br/>base_image? (deprecated)"}
    q2 -- yes --> i2["repository base_image"]
    q2 -- no --> q3{"runtime.yaml<br/>task_image has components?"}
    q3 -- no --> i3["task_image.base"]
    q3 -- yes --> q4{"task_image.built<br/>matches the definition?"}
    q4 -- yes --> i4["task_image.built"]
    q4 -- "no record" --> e1["refused:<br/>task_image_needs_build"]
    q4 -- "other fingerprint" --> e2["refused:<br/>task_image_stale"]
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
git_credential: github-token     # optional: backend secret used for the clone

# {catalog}/runtime/runtime.yaml — the last fallback
task_image:
  base: ghcr.io/acme/dev@sha256:<64 hex>
  components:
    - { name: glab, install: components/glab/install.sh }
  # written by `narsor-cli image build --push registry.example/team`
  built: { image: "registry.example/team/narsor-task-image@sha256:<64 hex>", fingerprint: "<64 hex>" }
```

**A tag needs a digest on Kubernetes.** Every image of an image-running
backend must be pinned: a reference without `@sha256:…` is refused with
"pin it as 'name@sha256:…'". Write images by digest. The
local Docker mode is different: it lets `docker` pull a tag of
`task_image.base` itself.

A workflow's `globals.image` overrides the repository image. Digests are
recorded in the task's `ResolvedEnvironment`; a later change of any
component affects only tasks created afterwards and tasks whose environment
the owner refreshes. Two tasks with the same
images, bundle, tools, profile and harness have the same
`environment_identity`. The harness recorded there is the task's fallback, not
a pin: a running task follows the installation's default harness (see
[The agent harness](tasks.md#the-agent-harness-and-the-conductor)).

## The catalogue in a ConfigMap

When the control plane runs in a Pod, the catalogue can come from one
ConfigMap, `narsor-catalog`, copied into `server.catalog` by the instance
chart's init container (`deploy/helm/narsor-instance/files/catalog-init.sh`)
at every start of the Pod. The chart seeds the ConfigMap once; after that it
belongs to the user, and no upgrade replaces it. Edit it with `kubectl` and
apply the edit with `kubectl rollout restart deploy/narsor-server`. A
ConfigMap key cannot hold `/`, so the key names the target file:

| ConfigMap key | Catalogue file |
| --- | --- |
| `backend-{id}.yaml` | `backends/{id}.yaml` |
| `profile-{id}.yaml` | `profiles/{id}.yaml` |
| `workflow-{name}.yaml` | `workflows/{name}.yaml` |
| `automation-{name}--{file}` | `automations/{name}/{file}`, where `{file}` is `automation.yaml`, `check.sh`, `in.sh` or `out.sh` |
| `queue-{name}.yaml` | `queues/{name}.yaml` |
| `runtime.yaml` | `runtime/runtime.yaml` |
| any other key | the same name at the catalogue root |

The init script splits an automation key at its last `--`: the file names
have no `--`, so an automation name may have one. It empties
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

* The control plane stores **references only** (`name`, `tool`, `key`,
  `delivery`); no API response, event, log or launch spec carries a value.
* Delivery is either an environment variable of the runner process
  (`!env NAME`; `PATH`, `HOME`, `USER`, `SHELL` are reserved) or a file under
  the task's private `$HOME` (`!file relative/path`).
* On Kubernetes the values are ordinary Secrets in the user's dedicated
  Narsor namespace (`narsor-user` in the samples). The controller can
  *create* only its per-incarnation launch Secrets and can neither read nor
  list Secrets. Which Secrets a task names comes only from the owner's
  catalogue, sealed into the task's launch spec; Narsor has no allowlist of
  Secrets. A cluster that must restrict which Secrets task Pods mount does
  so with its own admission policy.
* Secrets are mounted read-only and recreated on every Pod start; they are
  never copied into the workspace, the task storage or the control plane.
  Their validity and rotation are the owner's and the tool provider's
  responsibility.
* **Task image secrets are backend secrets.** On a backend that runs images,
  each name in `task_image.secrets` and in a component's `secrets` of
  `runtime.yaml` must be registered in `backends/<id>.yaml` `secrets`
  (which gives its `key`, `secret-name/key`). The delivery
  (`env` or `file`) comes from `runtime.yaml`: the image knows where its
  tool reads the value. A name that the backend does not register refuses
  task creation with `unregistered_secret`, naming the secret and the
  component.

### Secrets of automations

Automation secrets are a separate scope. The secrets of the catalogue's
[automations](observers.md) are not backend secrets: a task, a
backend or a profile cannot use them, and an automation cannot use a
backend secret. An automation names its secrets in `automation.yaml`
(`secrets: [{name, env}]`). The values are files in the secrets directory
of the observer worker (`server.observer.secrets_dir`), one flat directory with
one file for each name, readable by the server's user only (see
[The observer worker](../operations/observer-worker.md#secrets)). For each run the
worker gives the script only the secrets its automation declares, as
environment variables, and masks their values in the logs it reports.
