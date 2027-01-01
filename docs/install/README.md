# Install Narsor

Narsor runs the same workflows and the same catalogue in every setup. You
choose the setup with configuration, not with code. Choose one below and
follow its guide. Each guide ends when Narsor is installed and you can
connect to it; how to use it is in the [user guides](../README.md#use-narsor-docsuser).

## Choose a setup

| Setup | Where tasks run | Who it is for | Guide |
| --- | --- | --- | --- |
| **Local** | as processes of your user on your computer | one person who trusts the workflows they run | [Install on Linux](linux.md), role `local` |
| **Local with Docker** | in a hardened container per task, on your computer | one person who wants each task isolated from the host | [Install on Linux](linux.md), role `local` with `--local-mode docker` |
| **Network server on a VM** | in a Docker container per task on a dedicated VM | one owner who wants Narsor on a dedicated machine behind a corporate proxy, reachable from their computers | [Install a network server](server.md) |
| **Kubernetes, one instance per user** | as Pods in each user's namespace | an organisation: an administrator gives each user an instance with one command; idle instances sleep | [Install on Kubernetes](kubernetes.md) |

```mermaid
flowchart TD
    q1{"Who uses Narsor?"}
    q1 -- "only me, on this computer" --> q2{"Must each task be<br/>isolated from my files?"}
    q2 -- no --> local["Local<br/>(process mode)"]
    q2 -- yes --> docker["Local with Docker"]
    q1 -- "only me, from several computers" --> vm["Network server on a VM"]
    q1 -- "many developers" --> k8s["Kubernetes,<br/>one instance per user"]
    local & docker --> linux(["Install on Linux,<br/>role local"])
    vm --> server(["Install a network server<br/>+ role frontend on each computer"])
    k8s --> kube(["Install on Kubernetes<br/>+ role frontend for each user"])
    class local,docker,vm,k8s narsor
    class linux,server,kube focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

In every setup except the first two, the people who use Narsor install
only the **frontend** (`narsor`, `narsor-cli`, `narsor-web`) on their own
computer: [Install on Linux](linux.md), role `frontend`. Then they connect
as [Connect to a server](../user/connecting.md) describes.

A server has exactly one controller, which runs all its tasks
(`server.controller`, see
[One controller per server](../operations/server.md#one-controller-per-server)):

* `local`: the server starts its own local controller on its host. This is
  the setup of a local installation and of a network server on a VM.
* `external`: one controller enrolls from outside. This is the Kubernetes
  controller of an instance, or a local controller that you start by hand on
  the server's computer (see
  [An external local controller](../operations/server.md#an-external-local-controller)).
  Only a network server
  can have an external controller: a trusted (local) server listens on
  loopback only and refuses `external`.

## Requirements

- **Binaries:** x86_64 Linux with a compatible glibc (musl-only systems
  such as Alpine are not supported), `git` on `PATH`. Rust is not needed.
- **Agent harness:** for workflows with agent steps, the harness CLI (for
  example `claude`, `codex`, `opencode` or `copilot`) on `PATH` where the
  tasks run. Narsor does not install harnesses.
- **Docker work mode:** a rootful Docker daemon your user can reach, or
  Podman 4.4 or newer (see
  [Local tasks in Docker](../user/local-docker.md#requirements)).
- **Kubernetes:** Kubernetes 1.30 or newer, Helm 3.8 or newer, and a
  cluster that delivers the
  [cluster contract](../operations/cluster-contract.md).

## How the parts fit

```mermaid
flowchart LR
    clients["narsor · narsor-cli · narsor-web"]
    subgraph cp["Control plane"]
        server["narsor-server<br/>owner API /control/v1<br/>controller API /controller/v1<br/>runner API /runner/v1"]
        vol[("one durable volume:<br/>records, event logs,<br/>controller identities")]
        server --- vol
    end
    subgraph local["local controller (this computer or a VM)"]
        lc["narsor-controller local"]
        lr["narsor-runner<br/>process or container, one per task"]
        lst[("task storage")]
        lc --> lr --- lst
    end
    subgraph kube["or: Kubernetes controller (a namespace)"]
        kc["narsor-controller kubernetes"]
        pod["task Pod<br/>init: runtime bundle<br/>main: task image + narsor-runner"]
        pvc[("task PVC")]
        kc -- "Kubernetes API" --> pod --- pvc
    end
    clients -- "REST + SSE" --> server
    lc -. "outbound HTTPS" .-> server
    kc -. "outbound HTTPS" .-> server
    lr -.-> server
    pod -.-> server
    class server focal
    class lc,lr,kc,pod narsor
    class clients ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

Solid arrows: the source calls or starts the target. Dotted arrows:
outbound HTTPS connections of controllers and runners to the control plane.
Nothing connects into a runner. A server has one of the two controllers,
never both.

| Part | Holds | Never holds |
| --- | --- | --- |
| **Control plane** (`narsor-server`) | The authoritative orchestration state: task assignment, desired lifecycle and generation, owner commands, the scheduler's queue, controller leases, the *last observed* runner and workload summaries, the pinned environment of each task, the approved versions of the catalogue, a durable per-task event log | Workspace files, raw conversation transcripts, secret values |
| **Controller** (`narsor-controller`) | Its own identity (`nsk.` credential), its platform's native credentials, and its own settings (where the task secrets are; on Kubernetes the runtime bundle), and a copy of the component files of the catalogue. It gets the profile and the images from the control plane | Any user token; any task state of its own |
| **Runner** (`narsor-runner`) | The task's real work state on **task storage**: engine files, workspace, private `$HOME`, conversation records | Anything central — it reports cursors and summaries only |
| **Task storage** | The authoritative work state of one task, surviving pause and resume | It is not a backup; archive deletes it |

Rules that follow from this split:

* Clients talk to the control plane only. No request a client makes carries
  a controller address, a runner endpoint or a platform credential; the control
  plane relays conversation pages and input to the runner.
* Controllers and runners connect **outbound** to the control plane. Nothing
  connects into a task Pod; the controller never uses `exec`, `attach` or
  `port-forward`.
* Losing the control plane does not stop a running task. The runner keeps
  working and reports a later cursor when it can reach the control plane
  again; meanwhile clients see the last known state marked stale.
* The control plane has one writer and one durable volume. No external
  database, queue or object store is needed. Run exactly one control plane
  per state directory.

The processes and their channels are listed in
[Components](../dev/components.md#runtime-processes).

## The first approval

A new server has no [catalogue](../user/catalogue.md) and refuses a new task.
In every setup the same step ends the installation, and the owner does it on
their own computer. Nobody copies a catalogue file to a server or a cluster.

```mermaid
flowchart LR
    inst["install the server<br/>(or get an instance)"] --> login["own it:<br/>narsor-cli auth login"]
    login --> reg["set client.image.registry"]
    reg --> approve["narsor-cli<br/>catalog approve"]
    inst -- "local setup" --> approve
    approve --> run(["tasks run"])
    class inst,login,reg ext
    class approve narsor
    class run focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

| Setup | The owner's computer needs | `client.image.registry` |
| --- | --- | --- |
| Local, process mode | nothing more | not used: no image is built |
| Local with Docker | the Docker or Podman of the tasks | not necessary |
| Network server, Kubernetes | role `frontend`, a sign-in, and Docker or Podman with a login to the registry | a registry that the server's Docker or the cluster can pull from |

1. For a server on another computer, sign in and save its address as
   [Connect to a server](../user/connecting.md) describes.
2. When the table asks for a registry, set it in the configuration file of the
   owner's computer:

   ```yaml
   client:
     image:
       registry: registry.example.com/team
   ```

3. Approve. Without a catalogue on this computer, the command offers an
   example. Change it, then run the command again:

   ```bash
   narsor-cli catalog approve
   ```

4. Store the secrets that the approval names, as it says.

The TUI and the browser interface approve too: see
[the commands, the TUI and the page](../user/catalogue.md). Which images an
approval builds is in [The runtime images](../user/task-image.md#where-a-build-goes).

## Known limitations

* One control plane per installation; no high availability and no teams —
  one owner, who is also the operator. On Kubernetes, each user gets an
  instance of their own.
* Kubernetes is the only adapter for remote clusters; there are no cloud
  adapters. The local controller runs tasks as host processes or, in the
  Docker work mode, in local containers.
* One image per task (no per-step images); a fixed `PATH` in the task
  container on Kubernetes.
* Task egress on Kubernetes is limited by the
  [egress filter](../operations/task-egress.md) in every task Pod (by host
  name; the user owns its list) and by a NetworkPolicy of the site profile.
  The NetworkPolicy works only when the network plugin enforces
  NetworkPolicies. With the `rancher-kyverno` profile the user cannot change
  it; with `vanilla` the user (role `admin`) may edit it, so an organisation
  that must keep agents away from other services enforces that at cluster
  level. The filter does not work with a local controller.
* The internal port of the server speaks plain HTTP inside the cluster;
  NetworkPolicies and each route's own credential protect it.
* No workspace revisions, no download or upload of a whole workspace, and no
  central replication of task storage. Task storage is not a backup.
* No automatic retention cleanup. Automatic resume after a lost workload is
  bounded and cannot be configured per task or workflow.
