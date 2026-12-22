# The observer worker

The [automations](../user/automations.md) of the catalogue read external
sources (Jira, GitHub, GitLab) with shell scripts, on the schedule of their
queue or when a gate enters or leaves the queue. The control plane decides
when a script runs; a worker process, `narsor-observer-worker`, claims the
runs that are due, runs their scripts and reports the results.

This page is for the operator of the server. How to write an automation
and a queue is in [Automations and queues](../user/automations.md).

## Where the worker runs

The worker runs where the tasks run, so a script has the tools of a task:

| Work mode | Who runs the worker | The tools of a script |
| --- | --- | --- |
| Local, process mode | the server, as its child process | the tools of the host |
| Local, Docker mode | the local controller, in one container from the published [task image](../user/task-image.md) | the tools of the task image |
| Kubernetes | the controller, in the Pod `narsor-automation-worker` from the published task image | the tools of the task image |

The controller reports to the server that it can run the worker. Until a
controller reports it (an older controller, or none yet) the server runs the
worker itself. The server follows a change while it runs. The next worker
starts only when the one before is gone. When a controller does not confirm
that (it was revoked, or does not answer), the server waits 6 minutes, longer
than a script can run.
`server.observer.placement` overrides the table: `server`, or `task_image`.
Set `server` when a Kubernetes controller reaches the server only at its
public port: with `server.internal.bind`, the routes of the worker are only on
the internal port. A worker that finds no routes stops, and the queue views
show this reason.

The instance has one worker at most. The controller starts a new one, with a
new credential, when you publish a task image, when the controller restarts,
and when the worker ends. After a failure it waits 5 seconds, then twice as
long after each further failure, up to 5 minutes. Runs that were in progress
are recorded as lost (see
[Runs lost with their worker](../user/automations.md#8-states-failures-and-changes)).

The queue views show why scripts wait:

| Reason | What to do |
| --- | --- |
| `publish a task image before automation scripts can run in task-image mode` | Publish a [task image](../user/task-image.md). Until then no run is due and nothing counts as a failure. |
| `server.observer.placement is 'task_image', but the controller cannot run the automation worker…` | Remove the setting, or use a controller that runs task images. |
| `the automation worker does not run: …` | Correct the cause in the text, for example an image without `/bin/sh`, or a Pod that has no node. |

> **Everything in the task image can read the automation secrets.** In the
> container or the Pod, scripts run as the user of the worker. A program of
> the image, components from catalog sets included, that runs in a script can
> read every automation secret and the worker's credential. Publish only an
> image whose whole content you trust. Tasks never get these secrets.

## Enable the worker

The worker is off by default. Set the
`server.observer` group in the server's configuration file (or the
`NARSOR_SERVER__OBSERVER__<KEY>` environment variables, for example
`NARSOR_SERVER__OBSERVER__ENABLED=true`):

| setting | value |
| --- | --- |
| `server.observer.enabled` | `true` runs the automations; `false` (default) does not |
| `server.observer.placement` | who runs the worker: `server` or `task_image`; empty (default): see [Where the worker runs](#where-the-worker-runs) |
| `server.observer.script_user` | the server's own worker only: the system user that runs the scripts; not the server's user, not `root` |
| `server.observer.secrets_dir` | the absolute path of the secrets directory; empty: no secrets |
| `server.observer.server_url` | the server's own worker only: the URL the worker and its scripts use for the API; empty: the server's own address (trusted mode only) |
| `server.observer.insecure_same_user` | the server's own worker only: `true` runs the scripts as the server's own user, with the server's environment (as a runner runs its agent); for a trial or a single-user machine only |

```yaml
server:
  observer:
    enabled: true
    script_user: narsor-observer-script
    secrets_dir: /etc/narsor/observer-secrets
    # Network mode only: the URL of the TLS proxy.
    server_url: https://narsor.example.com
```

A worker of the server's own needs `server.observer.script_user` or
`server.observer.insecure_same_user: true`, and in network mode without
`server.internal.bind` also `server.observer.server_url`: every request must
come through the TLS proxy, the worker's requests too. Without them the server
refuses to start, except when a controller runs the worker: with
`server.observer.placement: task_image`, or with a local controller in the
Docker mode. The server always refuses a script user together with
`insecure_same_user: true`. These checks run before the server starts
anything, and `narsor-cli config show` reports them too.

The server, or the local controller in the Docker mode, finds
`narsor-observer-worker` in its own directory. In a container both
programs need glibc 2.39 or newer, as the runner does, and in every image
they need a CA bundle (`ca-certificates`). Scripts call `narsor-cli` for their
effects (`task create`, `task decide`):

| Worker | Where `narsor-cli` comes from |
| --- | --- |
| The server's own | The directory of `narsor-server`: on a `server` install add `--with-frontend`, or copy `narsor-cli` there |
| Local, Docker mode | The component [`narsor-cli`](../user/local-docker.md#the-narsor-cli-component) of the task image |
| Kubernetes | The runtime bundle of the controller |

The server's own worker runs as the server's user. When it stops,
the server starts it again after a pause that doubles up to 30 seconds. When
the server stops, it stops its worker first. A run that the worker did not
report is recorded as lost at the run's deadline (script limit plus one
minute) and does not count as a failed run of the script.

## The worker key

The worker does not use the owner's token. Its key can only claim due runs
and report their results. There is no command to make or revoke a key.

| Worker | Key |
| --- | --- |
| The controller's | The controller asks the server for a new credential for each container or Pod. The worker reads it from a file: a file of the controller (`0600`), or a Secret that the Pod owns. The server keeps only its SHA-256 digest, in its state, so a restart of the server does not stop the worker. The credential ends when the controller removes the worker, asks for the next one, or is revoked. |
| The server's own | See below. |

At every start of its own worker, the server makes a new random key, keeps only its
SHA-256 digest in memory, and gives the key to the worker in the
`NARSOR_OBSERVER_WORKER_KEY` environment variable (not as an argument, so
`ps` does not show it). No file holds the key. A restart of the worker or of
the server makes the old key invalid.

## Secrets

An automation names the secrets it needs in its
`automation.yaml` (a name and an environment variable); their values never
reach the control plane or the catalogue. The installation has one owner,
so the secrets directory is flat: one file for each secret name. A script
gets only the secrets its automation declares. The directory must be
accessible to the server's user only (`0700`); the worker refuses to start
otherwise. In this example the server runs as the user `narsor`:

```bash
install -d -m 0700 -o narsor /etc/narsor/observer-secrets
install -m 0600 -o narsor /dev/stdin \
  /etc/narsor/observer-secrets/jira-token <<<"$JIRA_TOKEN"
```

When a declared secret file is missing, the run fails before its script
starts, and its error names the secret. Earlier versions had one
subdirectory per owner (`{secrets dir}/{owner}/{name}`): move the files up
into the directory itself.

In the Docker mode the controller keeps a private copy of the directory for
the worker's container. The copy follows your changes. It is separate from
the [token store](../user/local-docker.md#tokens) of the tasks.

The server reads one more kind of file from this directory: the fetch secret
of a [catalog set](../user/catalogue.md#secrets-and-credentials). It reads
it even when the worker is off.

### Secrets on Kubernetes

Keep the values in one Secret, `narsor-observer-secrets`, whose keys are the
secret names. It is optional:

```bash
kubectl create secret generic narsor-observer-secrets \
  --from-file=gitlab-token=/dev/stdin <<<"$GITLAB_TOKEN"
```

Only the worker's Pod and the server's Pod mount it. The worker copies the
files to a private directory in memory when it starts. A change of the Secret
applies to the next Pod. To get one, delete the Pod: the controller makes a
new one.

```bash
kubectl delete pod narsor-automation-worker
```

Restart the server too (`kubectl rollout restart deploy/narsor-server`) when
you changed the fetch secret of a catalog set.

A server Pod that runs the worker itself must not use the Secret volume as
`server.observer.secrets_dir`: the volume is open to all users of the Pod, and
the worker refuses such a directory. Copy the files in the init container into
a `0700` directory on an in-memory `emptyDir` (mode `0600` files), as
`deploy/kind/server.yaml` does.

The worker's Pod has the shape of a task Pod, with the default task resources
of `backend.yaml`. The controller's Pod owns it: when the instance sleeps,
Kubernetes removes the worker with the controller. The NetworkPolicy for task
egress does not select it. Narsor does not limit the hosts that scripts can
reach.

## Isolate the scripts

This section is about a worker that the server runs itself. In a container or
a Pod the boundary is the container: a script cannot read the server's state
or a task's files, but can read what the worker has (see
[Where the worker runs](#where-the-worker-runs)).

Create a second system user for the scripts, which
runs nothing else:

```bash
useradd --system --no-create-home --shell /usr/sbin/nologin narsor-observer-script
```

The script user cannot read the secrets directory or the worker's
environment. To switch to the script user, give it its run directory and
stop its processes, the worker needs the capabilities `CAP_SETUID`,
`CAP_SETGID`, `CAP_CHOWN` and `CAP_KILL`. Because the server starts the
worker, give these capabilities to the server's service (for systemd:
`AmbientCapabilities=` and `CapabilityBoundingSet=`). At start the server
removes them from its own ambient and effective sets and keeps them only in
its permitted and inheritable sets. Only the worker gets them again, as
ambient capabilities, and only with a script user. Other processes that
the server starts (the local controller, its runners and the agents) get
no capability. The worker clears them and sets `no_new_privs` in each
script process before the script starts, so a script has none of them.
Limits of the server's service (`MemoryMax`, `TasksMax`) apply to the
server, the worker and all scripts together.

With `server.observer.insecure_same_user: true` scripts run as the server's own
user. A script can then read the worker key, every secret and the server's
state. The worker writes a warning at start. Do not use it in
production.

In this mode isolation gains nothing, so the script also gets the
environment of the server, as an agent of a runner does: the user's
`HOME`, and with it the logins of `glab`, `gh` and other tools, and the
user's `PATH` after the worker's own. A script can then use `glab api`
without a secret. The run's variables in the table below and the declared
secrets take precedence. Variables named `NARSOR_*` (the worker key among
them) are never passed on.

## What a script gets

The worker asks for a due run; the server holds the
request up to 25 seconds until a run is due, so a script starts soon after
it is due. After an empty answer that came at once, the worker waits
2 seconds before it asks again. For each run it makes a temporary directory (mode `0700`, owned by the script
user, removed afterwards) and runs `sh` there with an empty environment plus
exactly these variables:

| variable | value |
| --- | --- |
| `PATH` | the directory of `narsor-observer-worker` (for the server's own worker also of `narsor-cli`), then `/usr/local/bin:/usr/bin:/bin` |
| `HOME` | the run directory |
| `NARSOR_SERVER` | the control plane's URL |
| `NARSOR_TOKEN` | the run's token: valid on this run's effect routes only, until its result or deadline |
| `NARSOR_OBSERVER_RUN` | the run's id |
| one per secret | the value of a secret that the automation declares |

In a container or a Pod, a script also gets the environment of the image,
`NARSOR_*` variables excepted. Its `PATH` is the directory of the worker, the
system directories, then the `PATH` of the image. Its `HOME` is an empty
directory in memory that all scripts share until the worker is replaced, so a
tool can write its configuration there. Write a tool's login from a declared
secret; the logins of the host are not there.

With a script user, nothing of the worker's own environment is passed on,
the worker key included (for `server.observer.insecure_same_user: true`, see
above). The script reads the
run's input as JSON on stdin and prints its result on stdout. It runs in a
process group of its own: at its time limit (5 minutes for `check`,
120 seconds for `in` and `out`) the group gets
`SIGTERM`, then `SIGKILL` 5 seconds later; when the script exits, anything it
left running is killed. A process can leave the group (`setsid`), so after
each run the worker also kills every process of the script user, and it
claims no run while a process of that user still runs. Thus a process left
behind cannot read the secrets and the token of the next run. Use a
dedicated script user that runs nothing else. stdout may hold at most 1 MiB (more is a format
error that leaves the state of the pair unchanged); the first 64 KiB of stderr
are kept. Before the result leaves the worker, control characters are
removed and every occurrence of a secret value or of the run's token is
replaced by `[masked]`, error messages included. Masking is a second line of
defence: scripts should not print secrets in the first place.
