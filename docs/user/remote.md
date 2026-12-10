# Remote tasks and backends

How the control plane runs tasks on registered backends. Operating a server and its backends is covered in [Remote execution backends](../operations/remote-backends.md).

## Remote tasks and backends

The daemon is a **control plane** for tasks: each task runs isolated on a registered backend (Kubernetes
first, or the `local` backend), with its own storage, and is created, paused,
resumed and archived through one owner API — clients never talk to a backend
or a runner directly.

```bash
narsor-cli backend default                        # which backend new tasks get (set/reset to change)
narsor-cli harness default [--json]               # the default agent harness, for new and running tasks (set/reset to change)
narsor-cli usage [--json]                         # reported Claude/Copilot limits (in memory only; expires after 15 min, reset or daemon restart)
narsor-cli task create implement-feature --input ticket=NAR-1 [--backend k8s]
narsor-cli task create implement-feature --input repo=acme-api --branch repo=develop   # start from another branch
narsor-cli task create --file ./my-workflow.yaml --input name=value   # a workflow file of the local daemon, checked first
narsor-cli task create implement-feature --ticket NAR-1 --title "Fix login"   # the task's ticket and title ({{ task.ticket }}, {{ task.title }})
printf '%s' '{"workflow": "implement-feature", "inputs": {"ticket": "NAR-1"}}' | narsor-cli task create --stdin   # the parameters as JSON; options given as well override it
narsor-cli task list [--archived] [--json]        # in queue order: `?`/`!` attention mark, backend, lifecycle, title; --archived: the history
narsor-cli task move <task> --before|--after <other> | --top | --bottom   # reorder a queued task
narsor-cli task show <task> [--json [--drift]]   # title and links, what it waits on, observations with their age, timeline, conversation; --drift: JSON also compares the environment with the catalogue
narsor-cli task pause|resume|start|archive <task> # archive (only at a terminal state of the workflow) deletes the workload and its storage
narsor-cli task refresh-env <task>                # a stopped task takes the environment the catalogue resolves to now
narsor-cli task input <task> --field reason=ok [--artifact name=path] [--variable k=v] [--label L] [--waiting-id ID]   # answer the input the runner waits for
narsor-cli task interrupt <task>                      # cut short the step the runner works on
narsor-cli task transition <task> <state> [--override --reason <why>]   # manual transition; an override is audited
narsor-cli task restart-step <task> [--note <text>] [--failure-key K]   # run the failed or interrupted step again
narsor-cli task select-step <task> <step> [--note <text>]   # a stopped task goes on from this step; the note goes to its first agent attempt only
narsor-cli task conversation <task> [<attempt>]   # read through the control plane
narsor-cli task watch                             # follow every task's events
narsor-cli task repo list|add|remove              # the control plane's repository registry
narsor-cli task workflows | validate <path> | capabilities   # the catalogue, a file's violations, what the server offers
narsor [--server URL]                         # the TUI over the same control plane
```

For an archived task, `task show` prints the run kept at archive: the total
usage (`Usage      total $…`) and one line per step (label, status, action
type, start → end), with an indented line for the harness, model, effort,
tokens, subagents, cost and conductor cost the harness reported. A figure the
harness did not report is left out, never shown as `$0`. A task archived
without any reported timeline prints `Timeline   storage deleted at archive,
no steps were kept`. `task steps` is unchanged.

A task whose agent step stopped because the harness usage limit is used up
(v1: `claude-code`) shows `Paused` with the reason `usage limit of <harness>
— resumes at HH:MM` in `task list`, `task show`, the TUI and the web. The
step is not failed and holds no slot. At that time the control plane resumes
the task by itself, and the step goes on in the same agent session. `task
resume` tries at once; `task pause` cancels the planned resume. See
[Scheduling](../operations/remote-backends.md#10-scheduling).

Without `--server` these use the local daemon (trusted mode). For a network
deployment the whole setup is:

```bash
export NARSOR_SERVER=https://<user>.narsor.example.com   # or https://narsor.example.com/u/<user>
narsor-cli auth login            # sign in with the company identity provider
narsor-cli auth claim <code>     # once, for a fresh installation
narsor                           # the TUI
```

`auth login` stores a refreshable token for that server; see
[`auth login`](cli.md#auth-login-and-auth-logout). An OIDC access token from
`NARSOR_TOKEN_FILE`, `NARSOR_TOKEN_COMMAND` or `NARSOR_TOKEN` still works and
wins over the stored login. The owner enrolls controllers with
`narsor-cli controller enroll-code <backend>`.

**A sleeping instance.** On a multi-user platform the URL is
`https://<user>.<domain>` (or `https://<host>/u/<user>`), and an instance with nothing to do sleeps after
about 15 minutes without a client (an open TUI or web page keeps it awake).
The first request after that wakes it for you — only your own sign-in does —
and takes up to about a minute: `narsor-cli` prints `Waking the instance…`
and goes on by itself, and the TUI and the web interface show
`◌ Waking the instance… (5s)` and retry. Instances with a timer (a
usage-limit resume, an automation) wake by themselves shortly before it.
See [The gateway and sleeping instances](../operations/gateway.md).

Installation, network mode (OIDC, owner claim, TLS proxy), the backend and
image catalogue, secrets, the Kubernetes manifests, controller enrollment and
credential rotation, lifecycle and scheduling semantics are described in
[`docs/operations/remote-backends.md`](../operations/remote-backends.md).
