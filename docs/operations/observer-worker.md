# The observer worker

The [automations](../user/automations.md) of the catalogue read external
sources (Jira, GitHub, GitLab) with shell scripts, on the schedule of their
queue or when a gate enters or leaves the queue. The control plane decides
when a script runs; a worker process, `narsor-observer-worker`, claims the
runs that are due, runs their scripts and reports the results. The server
starts the worker and supervises it.

This page is for the operator of the server. How to write an automation
and a queue is in [Automations and queues](../user/automations.md).

## Enable the worker

The worker is off by default. Set the
`server.observer` group in the server's configuration file (or the
`NARSOR_SERVER__OBSERVER__<KEY>` environment variables, for example
`NARSOR_SERVER__OBSERVER__ENABLED=true`):

| setting | value |
| --- | --- |
| `server.observer.enabled` | `true` starts the worker; `false` (default) does not |
| `server.observer.script_user` | the system user that runs the scripts; not the server's user, not `root` |
| `server.observer.secrets_dir` | the absolute path of the secrets directory; empty: no secrets |
| `server.observer.server_url` | the URL the worker and its scripts use for the API; empty: the server's own address (trusted mode only) |
| `server.observer.insecure_same_user` | `true` runs the scripts as the server's own user, with the server's environment (as a runner runs its agent); for a trial or a single-user machine only |

```yaml
server:
  observer:
    enabled: true
    script_user: narsor-observer-script
    secrets_dir: /etc/narsor/observer-secrets
    # Network mode only: the URL of the TLS proxy.
    server_url: https://narsor.example.com
```

The server refuses to start when `server.observer.enabled` is `true` and
neither `server.observer.script_user` nor
`server.observer.insecure_same_user: true` is set, or both are set. In
network mode the server refuses to start without
`server.observer.server_url`: every request must come through the TLS proxy,
the worker's requests too. These checks run before the server starts
anything, and `narsor-cli config show` reports them too.

The server finds `narsor-observer-worker` in its own directory, as it finds
`narsor-controller`. Scripts call `narsor-cli` for their effects (task
create, `task decide`), from the same directory: on a `server` install add
`--with-frontend`, or copy `narsor-cli` next to `narsor-server`. The worker runs as the server's user. When it stops,
the server starts it again after a pause that doubles up to 30 seconds. When
the server stops, it stops the worker first. A run that the worker did not
report is recorded as lost at the run's deadline (script limit plus one
minute) and does not count as a failed run of the script.

## The worker key

The worker does not use the owner's token. At every
start of the worker, the server makes a new random key, keeps only its
SHA-256 digest in memory, and gives the key to the worker in the
`NARSOR_OBSERVER_WORKER_KEY` environment variable (not as an argument, so
`ps` does not show it). The key can only claim due runs and report their
results. No file holds the key. A restart of the worker or of
the server makes the old key invalid. There is no command to make or revoke
a worker key.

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

The server reads one more kind of file from this directory: the fetch secret
of a [catalog set](../user/catalogue.md#secrets-and-credentials). It reads
it even when the worker is off.

### Secrets on Kubernetes

On Kubernetes, keep the values in one Secret whose keys are the secret
names (`kubectl create secret generic narsor-observer-secrets
--from-file=gitlab-token=…`). Do not point `server.observer.secrets_dir` at the
Secret volume: a Secret volume is open to all users of the Pod, and the
worker refuses such a directory. Copy the files in the init container into
a `0700` directory on an in-memory `emptyDir` (mode `0600` files), and set
`server.observer.secrets_dir` to it, as `deploy/kind/server.yaml` does. Mount the
Secret with `defaultMode: 0440` so the Pod's user reads it through
`fsGroup`. A change of the Secret applies at the next start of the Pod.

The observer worker of the `narsor-instance` chart runs with
`server.observer.insecure_same_user: true`: automation scripts run as the
server's own user, in the server's container, and can read what the
server can read (its state, the owner records, the observer secrets).
Only the owner's catalogue decides which scripts run.

## Isolate the scripts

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
| `PATH` | the directory of `narsor-observer-worker` (and of `narsor-cli`), then `/usr/local/bin:/usr/bin:/bin` |
| `HOME` | the run directory |
| `NARSOR_SERVER` | the control plane's URL |
| `NARSOR_TOKEN` | the run's token: valid on this run's effect routes only, until its result or deadline |
| `NARSOR_OBSERVER_RUN` | the run's id |
| one per secret | the value of a secret that the automation declares |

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
