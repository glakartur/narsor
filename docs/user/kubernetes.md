# Your instance on Kubernetes

On a multi-user Kubernetes platform, the platform administrator gives you an
instance of your own: a server and a controller in a namespace of yours
(`narsor-u-<user>` by default). Your tasks run there as Pods, and you use
the instance from your own computer with `narsor-cli`, `narsor` or
`narsor-web`. The instance sleeps when nothing happens and wakes when you
connect.

You get a URL from the administrator, sometimes with a claim code. To sign
in, see [Connect to a server](connecting.md). This page tells you
what you configure yourself, with `kubectl`, in your namespace.

## `kubectl` access

The administrator binds your identity to the role `admin` in your
namespace. Make a kubeconfig context for the cluster with your own
credentials and the namespace as its default, then check it:

```bash
kubectl get pods        # shows narsor-server and narsor-controller
```

On Rancher, when you are not a member of the cluster's project:

1. In Rancher: **Account & API Keys → Create API Key**, with no scope. Keep
   the token.
2. Create the kubeconfig:
   ```bash
   kubectl config set-cluster narsor --server=https://rancher.example.com/k8s/clusters/c-xxxxx
   kubectl config set-credentials alice --token=<token>
   kubectl config set-context narsor --cluster=narsor --user=alice --namespace=narsor-u-alice
   kubectl config use-context narsor
   ```

Rancher's proxy sends the requests as your Rancher user, and the
RoleBinding of the instance gives that user the role `admin` in your
namespace. When `kubectl get pods` returns `Forbidden`, Rancher refuses
users who are not members of the cluster: ask the administrator to add you
to the project as **Read-only**.

## What you configure

With the role `admin` in your namespace you own:

- the [catalogue](catalogue.md) (profiles, workflows, automations, queues,
  repositories, the runtimes): you edit it in a folder on your computer and
  approve it (see [The first approval](../install/README.md#the-first-approval)).
  The approval builds the [images](task-image.md) with your own Docker or
  Podman and pushes them to your registry. It needs no `kubectl`;
- the [task egress](#task-egress) list: the hosts your tasks may reach
  (you set it with `narsor-cli egress`, not with `kubectl`);
- the controller's settings (`backend.yaml`) in the ConfigMap
  `narsor-controller-config`: the task resources (default and largest),
  within the namespace quota, the size of the egress filter containers
  (`egress_filter_resources`), the name of the task Secret, and the log level
  of the automation workers (`automation_worker_log`);
- Secrets: the task Secret `narsor-task-secrets` (Git tokens and every
  secret that `runtime-runner` or a profile declares, one key per secret
  name; the chart does not create it, the first `narsor-cli secret set`
  does, or you create it), the Claude Code profile, and
  `narsor-observer-secrets` (every secret that `runtime-automation` or an
  `automation.yaml` declares). You write their keys with
  `narsor-cli secret set` (see [Secrets on Kubernetes](#secrets-on-kubernetes));
- images, `imagePullSecret`s, restarts and logs (see [The log of the automation worker](#the-log-of-the-automation-worker)).

The administrator keeps the namespace, its quotas and admission rules, the
gateway and the Narsor version. The Narsor version also sets the runtime
bundle (the runner of the task Pods): you never set it.

Edit `backend.yaml` with `kubectl`, then restart its reader:
`kubectl rollout restart deploy/narsor-controller`. A new key of the task
Secret is used at the next start of a task. A changed key of
`narsor-observer-secrets` reaches the automation scripts when the kubelet has
updated the mounted files. A worker that the server runs itself sees a new
value after a restart of the server. An
upgrade of the instance never replaces or deletes `narsor-controller-config`
(see [User-owned objects](../operations/instance-chart.md#user-owned-objects)).

The keys of `backend.yaml` are listed in
[The instance chart](../operations/instance-chart.md#user-owned-objects).
How tasks find their secrets, and how to create the task Secret, is in
[Secrets](catalogue.md#secrets); the
automation secrets on Kubernetes are in
[The observer worker](../operations/observer-worker.md#secrets-on-kubernetes).

## Pods of a task

A task has one working Pod and at most one reader Pod. They never exist at
the same time, and the working Pod keeps its name.

| Pod | Name | When it exists |
| --- | --- | --- |
| Working | `narsor-task-<id>` | From a start or resume until the task pauses, finishes or is lost. |
| Reader | `narsor-task-<id>-reader` | While you read a stopped or interrupted task, until `slot_reader_idle_secs` pass without a read or the task starts work again. Label `narsor.dev/role: reader`; the annotation `narsor.dev/role-description` says the same. |

```mermaid
flowchart LR
    w["working Pod"] -- "ends with an error" --> rec["controller stores<br/>exit code, reason, last lines"]
    rec --> del["controller deletes<br/>the dead Pod"]
    del --> rd["reader Pod<br/>(when you read)"]
    rd -- "start or resume" --> w2["working Pod<br/>(same name, same PVC)"]
    class w,w2 narsor
    class rec,del focal
    class rd ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

The dead Pod is not kept for `kubectl logs`: read the last lines in the task
details (see [How the runner ended](tasks.md#how-the-runner-ended)). If the
cluster refuses to delete or create a Pod, the task shows the cause from the
cluster and no other Pod starts.

A declared secret whose key is missing from `narsor-task-secrets` makes the
runner exit with code 3 (`secret_unavailable`). The task is not resumed
automatically. Add the key with `narsor-cli secret set <name> --runtime runner`,
then resume it (see
[A missing secret](tasks.md#a-missing-secret)).

## Secrets on Kubernetes

You store the values with the CLI. The command goes through the server, so
your computer needs no `kubectl` and no file:

```console
$ narsor-cli secret set github-token --runtime runner < token.txt
$ narsor-cli secret set gitlab-token --runtime automation < token.txt
$ narsor-cli secret remove github-token --runtime runner
```

| `--runtime` | The key is in the Secret |
| --- | --- |
| `runner` | the task Secret (`task_secret`, default `narsor-task-secrets`) |
| `automation` | `narsor-observer-secrets` |

The controller creates a Secret that is missing. It patches one key and
keeps only the key names of the answer: its Role has `patch` on these two
Secrets by name, and no `get`, `list`, `watch` or `update`. A running Pod
keeps the value it started with; a task gets the new value at its next
start (or after *Refresh environment* and a start).

If the platform administrator turned the permission off (see
[The instance chart](../operations/instance-chart.md#the-right-to-write-secrets)),
or the cluster refuses the write, the command stores nothing and prints the
`kubectl` command that stores the key by hand, without the value. A server
or controller that restarted during the command has lost the value: run the
command again.

The platform administrator and the controller can see the values, as can
anyone with the right to read Secrets in your namespace. A task Pod sees
only the keys that its definition declares. Narsor does not encrypt the
values; encryption at rest is a setting of the cluster.

## Task egress

The egress filter in every task Pod lets a task reach only the hosts of
your list. The filter is on by default. Its list starts empty: **a task
reaches no external host until you add entries.** The model is in
[The task egress filter](../operations/task-egress.md). It works on
Kubernetes only; with a local controller the commands say so.

```bash
narsor-cli egress status
narsor-cli egress add pypi.org git.example.org:22,2222 '*.registry.example.org' 10.0.0.0/8:5432
narsor-cli egress remove pypi.org
narsor-cli egress attempts --task <TASK_ID>
```

| Entry | Allows |
| --- | --- |
| `host` | port 443 |
| `host:22,2222` | the listed ports |
| `*.example.org` | one label level below `example.org` |
| `10.0.0.0/8:5432` | an IPv4 network on the listed ports (a CIDR needs ports) |

| Task | CLI | TUI | Web |
| --- | --- | --- | --- |
| See the state and the lists | `egress status` | view *Egress* (`Alt+6`) | page *Task egress* (`#/task-egress`) |
| Turn on or off | `egress on`, `egress off` | `o` | *Turn on*, *Turn off* |
| Add or remove an own entry | `egress add`, `egress remove` | `a`, `d` | *Add*, *Remove…* |
| See blocked attempts | `egress attempts [--task ID]`, `task show` | the view, and *Blocked egress* in the *Info* tab of a task | the page, and the *Info* tab of a task |

- On or off applies to task Pods that start after the change. A change of
  the entries reaches running tasks within 2 minutes.
- The entries of [catalog sets](catalogue.md#the-set-file) are also
  allowed. They are read-only, shown with the set prefix, and change with
  a catalogue approval.
- When the platform administrator requires the filter, you cannot turn it
  off: `egress off` fails with `The platform administrator requires the
  egress filter for this instance.`
- A blocked attempt shows the task, the host or address, the port and the
  check (`dns`, `tls`, `http` or `tcp`). Repeats of one task merge into one
  record with a count. Records stay for 7 days after the last attempt.
- Only your own login changes these settings. A task cannot.

## The log of the automation worker

Read what an automation script did in the log of the worker Pod:

```bash
kubectl logs narsor-automation-worker-set-<set>-w
```

The Pod of the owner is `narsor-automation-worker`. The log shows each run and
a warning for each failed run. To change the level, set `automation_worker_log`
in `backend.yaml` and restart the controller. Lines, levels and details are in
[The worker log](../operations/observer-worker.md#the-worker-log).

## The Claude Code profile

When `claude_profile_secret` is set, every Claude
Code runner Pod mounts that Secret, whole and read-only, as one directory:
each key of the Secret is a file of Claude's configuration directory, named
like the key (for example `settings.json`, `.credentials.json`,
`.claude.json`, `.mcp.json`, `CLAUDE.md`). A Secret key cannot hold a
path, so the profile has no files in subdirectories (skills, agents,
commands). Include the authentication, settings and MCP files Claude Code
needs; do not include task session history.

The mount is the profile's *source*; the task's private
`$HOME/.claude` on the PVC is its *work directory*, exported as
`CLAUDE_CONFIG_DIR`. Before every start of Claude Code the runner merges the
source into the work directory, file by file, against the copy of the
source it saw at the previous start (kept in `narsor/claude-profile/` on the
PVC):

* a file the harness did not change takes the Secret's version, so a new
  OAuth login reaches resumed tasks;
* a file the Secret did not change keeps the harness's version;
* a file changed on both sides: `.credentials.json` is taken from the
  Secret whole; other JSON files (`settings.json`, `.claude.json`, plugin
  registries) are merged key by key, lists such as permission rules are
  united, and a value changed on both sides is the Secret's; any other file
  is the Secret's;
* files the Secret never had (sessions, history, todos) are left alone.

```mermaid
flowchart LR
    you["your computer<br/>narsor-cli harness-profile edit"]
    sec[("Secret<br/>claude_profile_secret")]
    subgraph pod["task Pod (every start)"]
        mnt["read-only mount<br/>(the source)"]
        merge["runner merges<br/>file by file"]
        work[("$HOME/.claude on the PVC<br/>CLAUDE_CONFIG_DIR")]
    end
    you -- "kubectl replace" --> sec --> mnt --> merge --> work
    work -. "never written back" .-x sec
    class sec focal
    class mnt,merge,work narsor
    class you ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

The volume's own entries (`..data`, `..<timestamp>`) are not part of the
profile. Profile files are written readable by their owner only. Nothing is
ever written back: changes a task's harness makes stay in that task. The
controller Role does not name this Secret: the controller can neither read
nor patch it.

### Edit the profile

You edit the profile Secret on your own computer
with `narsor-cli harness-profile edit`. It needs `kubectl` with a context
that may get, create and update Secrets in the namespace (the namespace
`admin` role has these rights), and Claude Code (`claude`, or name it with
`--claude-command`). No part of Narsor with Kubernetes rights runs a
harness, and task Pods have no Kubernetes access at all.

```bash
narsor-cli harness-profile edit --secret narsor-claude-profile --namespace narsor-user
```

`--secret` is `claude_profile_secret` of `backend.yaml`. The namespace is
`--namespace`, else that of the kubectl context (`--context`). The command
does not read the controller's ConfigMap. The session:

1. reads the Secret (a missing Secret is an empty profile, created when you
   save) and writes each key as the file of the same name in a private
   directory under the system's temporary directory (`--session-parent`).
   When the stored profile already makes Claude Code run programs (the
   warnings of step 4), it shows them and asks before Claude Code starts;
   `--yes` does not answer this question, `--trust-stored-profile` does;
2. runs Claude Code in your terminal with that directory as
   `CLAUDE_CONFIG_DIR`, an empty private `HOME` and none of your
   environment but the terminal's (no API key, no kube credentials); make
   your changes and close it;
3. collects the profile files — the Secret's keys, plus `settings.json`,
   `settings.local.json`, `.credentials.json`, `.claude.json`, `.mcp.json`
   and `CLAUDE.md`; never `projects/`, history, todos, shell snapshots or
   plugin caches. A profile file in a subdirectory (`skills/`, `agents/`,
   `commands/`, `output-styles/`, the plugin registries) is reported as not
   saved, because no Secret key can hold it;
4. shows a line diff of every changed key, with control characters escaped
   and the login's content hidden, warns about every change but the login
   and a few harmless settings (`model`, `theme`, `outputStyle`, `language`
   and the like) — permissions, hooks, MCP servers, plugins, `CLAUDE.md`,
   other files — then asks before saving and writes the changed keys with
   `kubectl replace` (or `kubectl create`), keeping every other key of the
   Secret. The Secret goes to `kubectl` on stdin, never on its command
   line. `--yes` skips the question only when there is no warning, for
   example to rotate the login.

A file of the Secret you delete stays in the Secret: saving never deletes
a key. The write carries no `resourceVersion`: when the Secret was changed
outside Narsor meanwhile, the last write wins. Changes made outside Narsor
are accepted as they are. Task Pods take the new profile at their next
start, through the merge above. The session directory, login included, is
removed when the command ends.

### HOME

Every task Pod runs the harness with a private `HOME` on the task
PVC, so a new Pod keeps the harness sessions of the previous one. There is
no setting for it. Inherited `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and
`CODEX_API_KEY` never reach a harness unless the task is given them as
`env` secrets. For Claude Code on a subscription, a token from
`claude setup-token` delivered as `!env CLAUDE_CODE_OAUTH_TOKEN` needs no
writable login directory.
