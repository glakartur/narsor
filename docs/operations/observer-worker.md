# The observer worker

The [automations](../user/automations.md) of the catalogue read external
sources (Jira, GitHub, GitLab) with shell scripts, on the schedule of their
queue or when a gate enters or leaves the queue. The control plane decides
when a script runs; a worker process, `narsor-observer-worker`, claims the
runs that are due, runs their scripts and reports the results.

This page is for the operator of the server. How to write an automation
and a queue is in [Automations and queues](../user/automations.md).

## Where the worker runs

Automation scripts have a [runtime](../user/task-image.md) of their own,
`runtime-automation`. Its image, secrets and component files are
separate from those of the tasks:

| Work mode | Who runs the worker | The tools of a script |
| --- | --- | --- |
| Local, process mode | the server, as its child process | the tools of the host |
| Local, Docker mode | the local controller, in one container from the approved image of `runtime-automation` | the tools of that image |
| Kubernetes | the controller, in the Pod `narsor-automation-worker` from the approved image of `runtime-automation` | the tools of that image |

A worker of the server's own (the process mode, or
`server.observer.placement: server`) uses nothing of `runtime-automation`.
Its scripts get only the secrets of their `automation.yaml`.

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

A worker exists only for a source that has automations. The server asks the
controller for a worker of a runtime only when at least one automation of the
active catalogue version runs in that runtime. When no automation is left, the
controller removes the worker.

| Automations of the active version | Workers | Image of the worker |
| --- | --- | --- |
| None | None | none |
| Only in a set that has [its own automation runtime](../user/catalogue.md#runtimes-of-a-set) with an image | The worker of that set | `<prefix>/narsor-automation-image:<tag>@sha256:<digest>` |
| In the owner's catalogue | The owner's worker | The approved image of the owner's `runtime-automation` |
| In a set without its own automation image | The owner's worker | The approved image of the owner's `runtime-automation` |

A set worker runs the scripts of the automations and queues of that
set. It sees only the secrets of its runtime and of those automations. Each set
worker costs one more container or Pod:

| Work mode | Worker of the set `team` |
| --- | --- |
| Local, Docker mode | the container `narsor-automation-worker-<controller id>-set-team-w` |
| Kubernetes | the Pod `narsor-automation-worker-set-team-w` |

The controller starts a new worker of a runtime, with a new credential:

- when an approval changes the image or the secrets of `runtime-automation`;
- when the active version of the catalogue changes the files or the `start`
  script of one of its components;
- when the controller restarts;
- when the worker ends. After a failure the controller waits 5 seconds, then
  twice as long after each further failure, up to 5 minutes.

Runs that were in progress are recorded as lost, not as failed (see
[Runs lost with their worker](../user/automations.md#8-states-failures-and-changes)).
A new image of `runtime-runner` does not touch the worker. A change of a set's
automation runtime replaces only the worker of that set.

While scripts wait, no run is due and nothing counts as a failure. The queue
views show the reason:

| Reason | What to do |
| --- | --- |
| `runtime-automation is not published: automation scripts wait. …` (for a set: `team/runtime-automation …`) | Approve a catalogue with `runtime-automation`: [`narsor-cli catalog approve`](../user/cli.md#catalog). |
| `automation scripts wait: the secret 'X' of runtime-automation has no value: …` | Store the value as the text says (see [Secrets](#secrets)). |
| `runtime-automation cannot be prepared: …` | Correct the cause in the text. For a failed `start` script the text names the component and shows the end of its output: restore the previous version of the catalogue, or correct the script. The worker tries again every minute. |
| `the automation worker is older than this server and cannot get the secrets of runtime-automation: …` | Update the controller to the version of the server. |
| `server.observer.placement is 'task_image', but the controller cannot run the automation worker…` | Remove the setting, or use a controller that runs images. |
| `the automation worker does not run: …` | Correct the cause in the text, for example an image without `/bin/sh`, or a Pod that has no node. |

> **Warning: every automation script can read all secrets of the worker.** In
> the container or the Pod, scripts run as the user of the worker. Each
> script, those of catalog sets included, and each program of the image can
> read all component secrets of `runtime-automation`, the
> secrets of all other automations,
> and the worker's credential. Use only automations and components that you
> trust. Tasks never get these secrets.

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
| `server.observer.secrets_dir` | the absolute path of the secrets directory; empty (default): `{state}/narsor-automation-secrets` |
| `server.observer.server_url` | the server's own worker only: the URL the worker and its scripts use for the API; empty: the server's own address (trusted mode only) |
| `server.observer.insecure_same_user` | the server's own worker only: `true` runs the scripts as the server's own user, with the server's environment (as a runner runs its agent); for a trial or a single-user machine only |

```yaml
server:
  observer:
    enabled: true
    script_user: narsor-observer-script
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
`narsor-observer-worker` in its own directory, and the controller also
`narsor-cli`. In a container both
programs need glibc 2.39 or newer, as the runner does, and in every image
they need a CA bundle (`ca-certificates`). Scripts call `narsor-cli` for their
effects (`task create`, `task decide`). Narsor supplies it, in the version of
the instance. It is not a part of the image:

| Worker | Where `narsor-cli` comes from |
| --- | --- |
| The server's own | The directory of `narsor-server`; the install roles `local` and `server` put it there |
| Local, Docker mode | The directory of `narsor-controller`, mounted read-only at `/opt/narsor/bin` |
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

A script gets secrets from two places:

| Declared in | Who gets the value | When the value is missing |
| --- | --- | --- |
| a component of `runtime-automation` (`env` or `file`) | every script; not with a worker of the server's own | all scripts wait, and the queue views show the reason |
| `automation.yaml` (a name and an environment variable) | the scripts of this automation | the run fails before its script starts, and the error names the secret |

When both set the same variable, the secret of `automation.yaml` wins. Put a
secret in `automation.yaml` when only one automation uses it. This keeps it
out of the environment of the other scripts, but in a container or a Pod they
can still read it (see the warning in
[Where the worker runs](#where-the-worker-runs)).

All values are in one flat directory, one file for each name. They are
separate from the [token store](../user/local-docker.md#tokens) of the tasks,
and never reach the control plane's API or the catalogue. Store a value with:

```console
$ narsor-cli secret set jira-token --runtime automation < token.txt
```

The directory is `server.observer.secrets_dir`, else
`{state}/narsor-automation-secrets`. It must be accessible to the server's
user only (`0700`): the worker refuses to start otherwise. The server writes the
files, so the command works from any computer of the owner. You can also
write the files yourself. In this example the server runs as
the user `narsor` with `secrets_dir: /etc/narsor/observer-secrets`:

```bash
install -d -m 0700 -o narsor /etc/narsor/observer-secrets
install -m 0600 -o narsor /dev/stdin \
  /etc/narsor/observer-secrets/jira-token <<<"$JIRA_TOKEN"
```

In the Docker mode the controller keeps a private copy of the whole directory
for the worker's container. A changed value reaches the next script without a
restart.

A controller that you start by hand has no secrets directory. Start it with
`--automation-secrets-dir DIRECTORY`. Without this option its worker has no
secrets, and does not start when a component of `runtime-automation` has a
secret.

### Secrets on Kubernetes

Keep the values in one Secret, `narsor-observer-secrets`, whose keys are the
secret names. It is optional. The owner stores a key with
`narsor-cli secret set <name> --runtime automation`; the controller creates
the Secret when it is missing (see
[The right to write secrets](instance-chart.md#the-right-to-write-secrets)).
You can also create it by hand:

```bash
kubectl create secret generic narsor-observer-secrets \
  --from-file=gitlab-token=/dev/stdin <<<"$GITLAB_TOKEN"
```

Only the worker's Pod and the server's Pod mount it. The worker copies the
files to a private directory in memory, and copies changed ones again before
it asks for the next run. A change of the Secret reaches the scripts when
the kubelet has updated the mounted files. No restart is necessary. The server Pod copies the Secret only when it
starts: a worker that the server runs itself sees a new value after a restart
of the server.

A server Pod that runs the worker itself must not use the Secret volume as
`server.observer.secrets_dir`: the volume is open to all users of the Pod, and
the worker refuses such a directory. Copy the files in the init container into
a `0700` directory on an in-memory `emptyDir` (mode `0600` files), as
`deploy/kind/server.yaml` does.

The worker's Pod has the shape of a task Pod, with the default task resources
of `backend.yaml`. The controller's Pod owns it: when the instance sleeps,
Kubernetes removes the worker with the controller. The NetworkPolicy for task
egress does not select it, and it has no [egress filter](task-egress.md).
Narsor does not limit the hosts that scripts can reach.

## The worker log

The worker writes its log to stderr. Without `RUST_LOG` it logs at `info`;
a set `RUST_LOG` wins. A server that runs the worker itself hands on its own
level as `RUST_LOG`.

| Line | Level | When |
| --- | --- | --- |
| `observer worker: started` | info | the worker starts |
| `observer worker: claimed a run` | info | the worker takes a due run |
| `observer worker: result accepted` | info | the server accepts the result of a run |
| `observer worker: the script failed (<outcome>[, stderr: <lines>])` with `run_id` | warn | the script exits with a code other than 0, times out, or prints too much output |
| other warnings and errors | warn, error | at the default level, or when `RUST_LOG` lets them through |

The `failed` line names the outcome (`exit code 3`, `timed out`,
`output too large, exit code <n>`). It shows the first 3 lines of stderr, at
most 500 bytes, joined with ` | `. The worker masks the secret values
first, with the masker of its report to the server.

**Read the log on Kubernetes.** The worker of the owner is the Pod
`narsor-automation-worker`. The worker of a set is the Pod
`narsor-automation-worker-set-<set>-w`:

```bash
kubectl logs narsor-automation-worker-set-team-w
kubectl logs -f narsor-automation-worker
```

Rancher shows the same log: open the Pod, then **View Logs**. A Pod that the
controller replaced takes its log with it.

**Change the level on Kubernetes.** Set `automation_worker_log` in
`backend.yaml` (ConfigMap `narsor-controller-config`) to a `tracing` filter
such as `info`, `debug` or `narsor=debug`. It is one value for every
automation worker of the instance. Restart the controller:

```bash
kubectl edit configmap narsor-controller-config
kubectl rollout restart deploy/narsor-controller
```

The controller gives the value to each worker Pod as `RUST_LOG`. A changed
value replaces the worker Pods, and a running script is recorded as lost
(see [Runs lost with their worker](../user/automations.md#8-states-failures-and-changes)).
Without the field, the Pod has no `RUST_LOG`. The controller refuses to start
when the value is empty, has a line break, or is not a valid filter, and
names `automation_worker_log` in the error.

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
| `PATH` | the directory of `narsor-observer-worker` and `narsor-cli`, then `/usr/local/bin:/usr/bin:/bin` |
| `HOME` | the run directory |
| `NARSOR_SERVER` | the control plane's URL |
| `NARSOR_TOKEN` | the run's token: valid on this run's effect routes only, until its result or deadline |
| `NARSOR_OBSERVER_RUN` | the run's id |
| one per secret with `env` | the value of a secret that the automation or a component of `runtime-automation` declares |

In a container or a Pod, a script also gets the environment of the image,
`NARSOR_*` variables excepted. Its `PATH` is the directory of the worker, the
system directories, then the `PATH` of the image. Its `HOME` is a
directory in memory that all scripts share until the worker is replaced, so a
tool can write its configuration there. Before each script the worker writes
the `file` secrets (`0600`) of the components there again, over what an
earlier script left. The [`start` scripts](../user/local-docker.md#the-start-script-and-its-files)
of the components run once, before the first script. Other logins of the host are
not there.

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
replaced by `[masked]`, error messages included:

| What a script prints | Masked |
| --- | --- |
| The value of a secret | yes |
| Of a `file` secret, or of a value with more than one line: a line of 8 or more characters, or a word of 12 or more characters that has a digit | yes |
| Of such a secret: a line that is only a key, for example `github.com:` | **no**: it is not a secret, and an address in the output stays correct |
| Of such a secret: another part of a line, for example a credential of letters only | only when the script prints the whole line |
| The content of component files (`files/`) | **no**: deliver a credential as a `file` secret |

Masking is a second line of
defence: scripts should not print secrets in the first place.
