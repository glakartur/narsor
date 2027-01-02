# Command-line interface

Reference for the `narsor-cli` command line: global options, the most-used commands, and exit codes. Run `narsor-cli --help` for the full list (also `task`, `workflow`, `harness`, `usage`, `auth`, `controller`, `init` and `purge`). For the full-screen interface see [the TUI guide](tui.md).

## Global options

| Option | Default | Meaning |
|---|---|---|
| `--root <DIRECTORY>` | `./.narsor` | Sets `global.root`, the base directory of the installation; a relative `server.state` is resolved against it (see [Configuration](configuration.md#directories-relative-to-the-root)). Used by the TUI and by CLI commands that need local state. |
| `--config <FILE>` | searched for | The configuration file to read instead of searching. A path that is not there is a usage error, not a fall-through. |
| `--server <URL>` | `NARSOR_SERVER`, else `client.server`, else the local server | The control plane for `narsor` and `narsor-cli`: `https://` (plain `http://` only for loopback). See [Connect to a server](connecting.md). |
| `--token-file <FILE>`, `--token-command <CMD>` | `NARSOR_TOKEN_FILE`, `NARSOR_TOKEN_COMMAND`, `NARSOR_TOKEN`, else the login of `auth login` | Where the OIDC token for `--server` comes from; a file, command or login is read again after a `401`. Never a command-line value. |
| `--help`, `--version` | — | Help and version. |

`tracing` logs go to **stderr** and the output of the command to **stdout**, so
that `narsor-cli list | grep paused` keeps working with `RUST_LOG=debug` set.
The TUI is the `narsor` binary and owns the whole terminal; operator commands
run through `narsor-cli`.

---

## CLI commands (`narsor-cli`)

Task commands use the local `narsor-server` discovered for `--root`, starting
the sibling server when needed. To run the server in the foreground, use
`narsor-server --root <DIRECTORY>`. `narsor-cli daemon stop` sends a graceful
stop signal to the server recorded for that state directory; it does not start
the server. The same lifecycle operation is available as
`narsor-server stop --root <DIRECTORY>`.

### `validate <WORKFLOW>`

`WORKFLOW` is a YAML file, or the name of a workflow in the server's
catalogue. A file is read by `narsor-cli` and its text is sent to the
server: the server never opens a path. Thus you can check a file before you
put it in the catalogue.

Static validation of a definition against [`workflow-schema.md`](../dev/workflow-schema.md) §5: graph
consistency, well-formed actions and decisions, references to variables. It
reports **every** violation at once, not just the first one it meets.

```console
$ narsor-cli validate tests/fixtures/implement_feature.yaml
The definition is valid: implement-feature (version 1), states: 9, initial state: analyze.

$ narsor-cli validate tests/fixtures/invalid/five_violations.yaml
Definition 'tests/fixtures/invalid/five_violations.yaml' is invalid — 5 violations found:
  - ...
```

### `run <WORKFLOW> [--input NAME=VALUE]…`

`WORKFLOW` is the name of a workflow in the server's catalogue, never a
file: the server does not open a path that a client sends. To run a file,
put it in `workflows/` of your catalogue folder, [approve](#catalog) it and run
it by its name (see [Workflows](workflows.md)).

Durably queues a task, then stays attached while the scheduler admits it,
the controller provisions its workspace, and its execution reaches a stopping
point or fails. The task id is acknowledged first; an execution id is printed
only after the admitted runner has created a real execution.

`--input` values are parsed **according to the type declared in the
definition**: `string` and `text` as text, `integer` as a whole number,
`boolean` as `true`/`false`. That is why `--input is_experimental=true` reaches
the context as a boolean and not as a string. Missing required inputs are
reported **before** anything is written to disk.

```console
$ cp tests/fixtures/cli/greet.yaml ~/.narsor/catalog/workflows/
$ narsor-cli catalog approve
$ narsor-cli run greet \
      --input "greeting=Good morning" \
      --input "script_path=$PWD/tests/fixtures/cli/announce.sh" \
      --input is_experimental=true
Queued task: task-…
Created execution: 4f1c8f0e-...-9b21
Human input expected: Is the announcement all right?
  Output labels: approved, rejected
Status: input_needed
```

**Where the workspace comes from.** Each workspace of `globals.workspaces`
is checked out in its own folder, `workspace/<name>/`. Its source is one of:

1. `repository: <id>` — resolved **registry first** (see [`repo`](#repo)): a
   value that names a registered repository is cloned from that entry's
   remote, and anything else is handed to `git clone` as a raw remote. A
   remote must be an `https://` or SSH URL (see
   [Git access](catalogue.md#git-access)); a disk path or a `file://` URL is
   refused before git runs. For a folder on this computer, use `path:`.
2. `path: …` — the contents of that directory are copied into the workspace.
   The path may hold a `{{ inputs.* }}` template, which is expanded before
   use. The path must be absolute and, once symlinks and `..` are resolved,
   lie inside a directory listed in the `server.local_workspace_roots`
   setting (a list; `NARSOR_SERVER__LOCAL_WORKSPACE_ROOTS`,
   comma-separated). **It is empty by default, which refuses every local
   directory**. Symlinks are copied as links; one that leads outside the
   directory fails the task's provisioning instead of copying its target.
3. Neither — you choose the repository when you create the task:
   `--repository <name>=<id>` and `--branch <name>=<branch>`.

A workflow without `globals.workspaces` gets an empty runner workspace after
admission. That is enough for workflows whose scripts live outside the
repository.

Everything checkable without touching the disk (a well-formed remote, the
existence of a local path) is checked before the task is queued. The clone or
copy happens only after scheduler admission, in storage owned by that task's
controller. If provisioning fails before an execution exists, the task records
the failure; no synthetic execution is created. `task show` prints the cause,
the next step and the backend message (see
[Failed provisioning](tasks.md#failed-provisioning)).

The admitted runner uses the sealed workflow snapshot stored with the task,
not a mutable definition path, so a later `input` does not need the original
file.

### `list`

Lists the executions from the control plane's task records, newest first. An empty store is not
an error.

```console
$ narsor-cli list
ID                                     STATUS     STATE                  WORKFLOW
4f1c8f0e-...-9b21                      paused     approve                cli-greet
```

### `show <EXECUTION_ID> [--details]`

The status, the current state and the start and end times, as the execution's
task record holds them; plus the question and its form fields, when the
execution is waiting on a human. `show` reads only the task record: it is fast
and never starts a runner.

`--details` also prints what only the task's storage holds, read through the
task's runner: the context variables, the problem a `failed` execution is
stopped on (the conductor's diagnosis, or the raw error) with the failure's key
and the `narsor-cli task restart-step` command to answer it, the conductor's
summary and recommendation of the `human` gate the execution waits on, and what
the conductor is working on right now. For a stopped task, the control plane
starts a read-only runner for the read, and `show --details` waits for it (up
to 30 seconds), like `events` and `conversation`. When the details cannot be
read, `show --details` prints the task record's part and one line that tells
why.

Every execution runs in a runner process under its task. To restart a failed
step, talk to the conductor or change the task, use the
[`narsor-cli task …` commands](#task-commands).

```console
$ narsor-cli show 4f1c8f0e-...-9b21
Execution:     4f1c8f0e-...-9b21
Workflow:      cli-greet (version 1)
Status:        failed
Current state: greet
Started:       2026-09-23T19:43:49.018665031+00:00
Finished:      2026-09-23T19:44:02.101354212+00:00

$ narsor-cli show 4f1c8f0e-...-9b21 --details
Execution:     4f1c8f0e-...-9b21
Workflow:      cli-greet (version 1)
Status:        failed
Current state: greet
Started:       2026-09-23T19:43:49.018665031+00:00
Finished:      2026-09-23T19:44:02.101354212+00:00
Context variables:
  announced = "Good morning"
  greeting = "Good morning"
Problem (failure): the greeting script exited with status 1
  Failure: 7d2e...-a41c
  Restart with: narsor-cli task restart-step <TASK> --failure-key 7d2e...-a41c [--note TEXT]
```

### `events <EXECUTION_ID> [--follow]`

The event history in sequence order: number, timestamp, type, description.
`--follow` keeps appending new events until the execution reaches a terminal
state.

```console
$ narsor-cli events 4f1c8f0e-...-9b21
    1  2026-09-23T19:43:49+00:00  workflow_started       Workflow 'cli-greet' started
    2  2026-09-23T19:43:49+00:00  state_entered          Entered state 'announce'
    3  2026-09-23T19:43:49+00:00  action_started         Action 'script' started
```

### `steps <EXECUTION_ID>`

The step timeline that the task's runner last reported, kept in the task
record: one line per action attempt — the CLI counterpart of the *Progress* tab of the
TUI. A state visited twice, or retried once, produces two or three lines,
never one line mutated in place: `<state> #n` counts attempts of that state
across the whole execution, so a retried step shows up as `plan #1` (failed)
followed by `plan #2` (succeeded), and a loop's second visit continues the
count rather than restarting it.

Each line names the label, the status (`succeeded`, `failed`, `interrupted`,
`in_progress`, `awaiting_decision`), the action type, and when the attempt
started and ended; below it, only when they apply: the error, a note that a
retry is still pending, that the harness session was interrupted even though
the attempt still produced a label, which harness session it resumed, and —
for an agent step — whether its conversation was recorded, never created (with
why), or is unavailable because the log predates conversation records.

```console
$ narsor-cli steps 4f1c8f0e-...-9b21
plan #1        failed             agent      2026-09-26T10:00:00+00:00  ->  2026-09-26T10:00:01+00:00
    error: harness exited without a result
plan #2        succeeded          agent      2026-09-26T10:00:02+00:00  ->  2026-09-26T10:00:20+00:00
```

### `conversation <EXECUTION_ID> <ATTEMPT_ID>`

One agent attempt's conversation, in order, read through the task's runner.
`ATTEMPT_ID` is the attempt's `action_execution_id`, as printed by `steps` or
`events`. Each conversation element is one line: entry number, timestamp,
category (`sent`, `thinking`, `agent`, `question`, `tool`, `result`,
`technical`, `unclassified`) and the same one-line summary the TUI's
*Conversation* tab shows. Lines that narsor wrote (the prompt, the outcome) are
printed whole. A prompt line starts with the name of its author: `[USER]`,
`[NARSOR]`, `[NARSOR (user content)]` or `[CONDUCTOR]` (see
[Running AI agents](agents.md#agentaction--running-an-ai-agent)). An
unclassified entry shows the start of its raw line. A line
of a subagent is indented and starts with `↳ [name]`. An attempt with
no conversation record — a script step, an agent step whose conversation
never started, or a step from a log written before this feature existed — is
a readable failure, not silent empty output.

```console
$ narsor-cli conversation 4f1c8f0e-...-9b21 3f9c2e10-...-77aa
    1  2026-09-26T10:00:02+00:00  sent       [NARSOR] implement the feature…
    2  2026-09-26T10:00:03+00:00  agent      I'll start by reading the existing tests.
    3  2026-09-26T10:00:04+00:00  tool       Bash cargo test
```

### `input <EXECUTION_ID> [--field NAME=VALUE]… [--label LABEL] [--artifact NAME=PATH]… [--variable NAME=VALUE]… [--comment TEXT]`

Delivers a human answer to an `input_needed` execution and resumes it. `--field` fills in
the form fields (the `variables` of the `decision` step); `--label` names the output label
explicitly — needed when the step has no fields, or when it has several and
the label cannot be derived from a single `select` field. `--file` is refused:
the runner always uses the workflow sealed with the task. For a Claude Code
permission request, give `--permission deny|allow-exact|allow-group|allow-pattern`
(with `--pattern` for `allow-pattern`, and optionally `--denial-index`).

For an agent's `awaiting_input` question, submit `--field answer=...`; no
`--label` is needed because the answer resumes the same agent action rather
than selecting a transition. An agent may additionally return an `options`
array: send one with `--field option=...`, optionally with `--field comment=...`.

An agent step whose answer carried no usable output label — even after the
engine asked it once more — waits as a **problem**: you supply the output the
agent did not give. Pick it with `--label`, and give the step's artifacts and
context `variables` with `--artifact NAME=PATH` and `--variable` (a value that
reads as JSON, such as `3` or `true`, is taken as that; anything else is text).
The request lists each label with its description and the names it needs: the
variables and artifacts the choice requires, and any `{{ context.NAME }}` the
next state's templates use that no step declares and the context does not hold
yet. `--comment` is kept in the event log with the answer.

The answer is bound to the request `input` read: if the request was answered or
closed in the meantime (another window, a transition), it is refused rather
than applied to whatever the execution waits on next.

```console
$ narsor-cli input 4f1c8f0e-...-9b21 --label implemented --variable units_completed=3
Input delivered to execution 4f1c8f0e-...-9b21.
```

```console
$ narsor-cli input 4f1c8f0e-...-9b21 --field approval_status=approved
Input delivered to execution 4f1c8f0e-...-9b21.
Status: completed
Current state: completed
```

### Task commands

The `task` commands create and steer tasks through the control plane: the
local daemon without `--server`, a remote server with it. What the commands
do to a task (the lifecycle, the queue, slots) is described in
[Tasks](tasks.md). `narsor-cli task <command> --help` lists every option.

```bash
# the installation
narsor-cli harness default [--json]                # the default agent harness, for new and running tasks; also: set <harness>, reset
narsor-cli usage [--json]                          # reported Claude/Copilot limits (in memory only; expire after 15 min)
narsor-cli task workflows                          # the catalogue: source, description, inputs
narsor-cli task validate <path>                    # check a workflow file: its text is sent, every violation listed
narsor-cli task capabilities                       # what this server offers
narsor-cli task repo list | add <id> --remote <url> | remove <id>   # the same as `narsor-cli repo`

# create
narsor-cli task create implement-feature --input ticket=NAR-1 \
  [--profile default] [--harness codex] \
  [--repository code=api --commit code=<sha>] [--branch code=develop] \
  [--workflow-version 1] [--task-id my-id] [--ticket NAR-1] [--title "Fix login"]
printf '%s' '{"workflow": "implement-feature", "inputs": {"ticket": "NAR-1"}}' |
  narsor-cli task create --stdin                   # the parameters as JSON; options given as well override it

# look
narsor-cli task list [--archived] [--json]         # queue order: `?`/`!` attention mark, runner state, title; --archived: the history
narsor-cli task show <task> [--json]               # title, links, what it waits on, observations, timeline
narsor-cli task steps <task>                       # the step timeline
narsor-cli task state <task>                       # every value the workflow sees now
narsor-cli task conversation <task> [<attempt>] [--from N]
narsor-cli task events <task> [--follow]
narsor-cli task watch [--cursor C]                 # every task, reconnecting from the cursor

# steer
narsor-cli task pause|resume|start|archive <task> [--expected-generation N]   # archive (at a terminal state, or for a task that never started) deletes the workload and its storage
narsor-cli task archive <task> --force [--yes] [--wait-secs N]               # a stuck task, in any state: see "Archive a stuck task by force"
narsor-cli task move <task> --before <other> | --after <other> | --top | --bottom
narsor-cli task refresh-env <task>                 # a stopped task gets its environment assembled again at the next start; `task events` shows whether it changed
narsor-cli task input <task> --field reason=ok [--artifact name=path] [--variable k=v] \
  [--label approved] [--comment …] [--waiting-id <id>]
narsor-cli task interrupt <task> [--wait-secs N]
narsor-cli task transition <task> <state> [--override --reason <why>] [--wait-secs N]
narsor-cli task restart-step <task> [--note <text>] [--failure-key K] [--wait-secs N]
narsor-cli task select-step <task> <step> [--note <text>]   # a stopped task goes on from this step

# conductor and materials
narsor-cli task conductor chat <task> <text> | history <task> [--after N]
narsor-cli task conductor confirm|reject <task> <proposal>
narsor-cli task materials upload <task> <path>... [--id ID] [--label T] [--ttl-secs N]
narsor-cli task materials list|show <task> [<material>]
narsor-cli task materials download <task> <material> <dest-dir> [--force]
narsor-cli task materials delete <task> <material>

# the server (owner)
narsor-cli auth login [--device] [--no-browser] [--claim-code-stdin | --claim-code <CODE>] | logout | whoami | claim <code>
narsor-cli controller enroll-code | list | revoke <id>
```

For an archived task, `task show` prints the run kept at archive: the total
usage (`Usage      total $…`) and one line per step (label, status, action
type, start → end), with an indented line for the harness, model, effort,
tokens, subagents, cost and conductor cost the harness reported. A figure the
harness did not report is left out, never shown as `$0`. A task archived
without any reported timeline prints `Timeline   storage deleted at archive,
no steps were kept`.

For an archived task, `task show` prints `Outcome    <how it ended>`, and `task list --archived` ends each row with ` · <how it ended>`: `completed`, `failed`, `cancelled`, `ended`, `stopped`, `error`, `in <state>`, `unfinished` or `unknown`. A forced archive adds ` (forced)`, for example `in running (forced)`.

### Archive a stuck task by force

`task archive --force` archives your own task in every state: queued,
starting, running, waiting, stopped, failed, interrupted, `Unknown` and failed
provisioning. It does not need the runner. A task of another owner answers
`not found`. How the archive works is in
[Tasks](tasks.md#a-task-that-is-stuck).

| Option | Meaning |
| --- | --- |
| `--force` | Archive in any state. Skips the check that the run is finished. Asks for confirmation. |
| `--yes` | Do not ask (needs `--force`). Without a terminal and without `--yes`, the command refuses (`refusing to archive by force without a terminal: add --yes`) and the task does not change. |
| `--wait-secs N` | How long to wait until the controller confirms the deletion. Default `60` (needs `--force`). |
| `--expected-generation N`, `--idempotency-key K` | As for `archive` without `--force`. |

```console
$ narsor-cli task archive T-42 --force
Archive task T-42 (Fix login) by force? Its workload and storage are deleted and cannot be restored. The gate's out scripts will not run. [y/N] y
Task T-42 is archiving; waiting for the controller to delete its workload and storage.
Task T-42 is archived: its workload and storage are deleted.
```

The question names the task. Only `y`, `Y` and `yes` confirm. Any other
answer ends the command with `Cancelled: the task was not archived.`

If the controller does not confirm in time, the command exits non-zero and
prints which part remains (workload, storage or reader) with its name, a
`remove by hand:` command (`kubectl` on Kubernetes; `kill`, `docker rm -f` or
`rm -rf` on a local controller), and the last controller report. The task
stays archiving and keeps its slot. Run the removal commands where you have
access to the backend. A local command joins its steps with `&&`: if the `kill`
or `docker rm -f` step fails, the `rm -rf` step does not run and the task keeps
its record. Then run the same command again: it waits and reports
again. A task that is already archived answers `already archived` and exits
with `0`.

An older control plane does not know `--force`. It refuses the archive with
`action_unavailable`, and the command tells you to update the control plane
first (see [Updates](../operations/updates.md#update-to-the-forced-archive-of-a-stuck-task)).

Every action of the TUI and the browser interface is one of these commands:
`move` (`+` / `-`), `pause` / `resume`, `interrupt`, `transition`, `start`,
`archive` (the action panel, `.`), `input` and `restart-step` (the answer
panel), `conductor …` (the *Dyrygent* tab), `create` (`N`), `list
--archived` (the *Historia* view), `repo …` (the *Repozytoria* view), and
*Harness* in the view menu (`harness default set` / `reset`).

### `task conductor chat|history|threads <TASK_ID>`

Talk to the conductor of a task (see [The conductor](conductor.md)). The chat of
a task has a main thread and any number of other threads; each thread is a
separate conversation that you can return to later.

- `chat <TASK_ID> [--thread ID] [--new-thread] <TEXT>` sends a message.
  Without `--thread`, the message goes to the main thread. `--thread ID` sends
  it to that thread; a thread the runner does not know is refused.
  `--new-thread` starts a new thread with this message, and the message gives
  the thread its title (its first 40 characters). The command makes an id for
  the new thread and prints it (`New thread: ID`). It writes the id to
  standard error before it sends (`Starting thread ID.`), so a failed send
  still shows it. To retry a new thread with
  the same `--idempotency-key`, also give its id with `--thread ID`. Before it
  sends with `--thread` or `--new-thread`, the command reads the conductor's
  state: when the task's runner lists no threads (a runner older than
  threads), it refuses and sends nothing, so the message does not go to the
  main thread by mistake. When the conductor's state cannot be read (for
  example, the task is paused or its runner is starting), the command also
  sends nothing and fails with `The conductor's state is not available`; try
  again later, or send without `--thread` to write in the main thread.
- `history <TASK_ID> [--after N] [--thread ID]` prints the conductor's state
  and the chat of one thread, the main thread without `--thread`. When the
  task's runner lists no threads, `--thread` is refused, so the main chat
  does not show as the chat of that thread. A thread id the runner does not
  list is refused too.
- `threads <TASK_ID>` lists the threads: id, last activity and title. The
  main thread is first (no title), then the other threads, the most recently
  used first. A runner older than threads lists none (`No chat threads: the
  task's runner does not know them.`).

```console
$ narsor-cli task conductor chat task-1 --new-thread "Why did the build fail?"
The runner carried out the conductor chat (8c0e...-41d2).
New thread: 3f9a...-77b0
$ narsor-cli task conductor threads task-1
main                                  2026-11-28T17:20:05Z  (main thread)
3f9a...-77b0                          2026-11-28T17:31:12Z  Why did the build fail?
$ narsor-cli task conductor history task-1 --thread 3f9a...-77b0
```

### `auth login` and `auth logout`

`narsor-cli auth login --server <URL>` signs you in with the identity
provider of the instance. The instance publishes the login configuration,
so you need only its URL. When you own the instance at the end, the URL is
saved as `client.server` (see [Save the server](connecting.md#save-the-server)). The CLI prints a URL and opens your browser
(`--no-browser`: it only prints the URL).

When the browser is on another computer, for example over SSH, use `--device`:

- When the gateway of your platform signs you in, open the printed URL in any
  browser. The page shows a code; enter it in the terminal. The CLI does this
  without `--device` when there is no display. **Enter only a code of a login
  that you started, and send it to nobody:** who has it can act as you.
- Otherwise the CLI shows a device code to enter on the provider's page, when
  the provider offers that. Over SSH without a display it does this without
  `--device`.

The login is stored in
`~/.cache/narsor/login/` (mode `0600`) and refreshed when it expires;
`narsor-cli`, `narsor` and `narsor-web` then need no token variable.

| Option | Meaning |
|---|---|
| `--issuer <URL>`, `--client-id <ID>` | Required when the instance publishes no login configuration. With one of them the CLI signs in at the provider itself, as a public client, and not through the gateway. |
| `--scope <SCOPE>` (repeatable) | Replaces the published scopes. Refused when the gateway signs you in. |
| `--extra-param KEY=VALUE` (repeatable) | Merged over the published extra authorization parameters. Refused when the gateway signs you in. |
| `--redirect-uri <URI>` | A loopback redirect URI, for example `http://127.0.0.1:8400/callback`. |
| `--device` | Sign in with a browser on another device (see above). |
| `--no-browser` | Do not open a browser. |
| `--claim-code-stdin` | Read the claim code from one line of stdin after the sign-in. Use this form in scripts. |
| `--claim-code <CODE>` | Send this claim code after the sign-in. Other users can see the code in the process list, and it stays in the shell history: use `--claim-code-stdin`. |

`auth login` prints `Signed in as <subject> at <issuer>.` A token that
the server rejects is reported at once. Then it claims an instance without
an owner and tells you whether you own the instance; the messages are in
[Sign in and claim](connecting.md#sign-in-and-claim). It ends with exit
code 0 when you are signed in, also when you do not own the instance, and
with 1 when the claim code is refused (the login stays). In a script:

```bash
printf '%s\n' "$CODE" | narsor-cli auth login --claim-code-stdin
```

`auth whoami` prints your identity, whether you are the owner and, for an
instance with an owner value, your own value of its claim (see
[Your owner value](connecting.md#your-owner-value)). `auth claim <code>`
claims an instance with a token source in place of `auth login`.

`auth logout` revokes the refresh
token (when the provider can) and deletes the stored login. See
[the login configuration](../operations/oidc-login.md).

### `config show [--format table|json]`

Every setting of every Narsor program installed next to `narsor-cli`, its
effective value, where that value came from and which programs read it. Each
program checks its own sections; `config show` merges the results and lists a
program that is not installed as `not installed`. See
[Configuration](configuration.md#seeing-what-is-in-force) for the layers, the
file cascade and the environment variables.

```bash
narsor-cli config show
narsor-cli config show --format json | jq '.settings[] | select(.path == "server.state") | .source'
```

It creates nothing, needs no writable home and no existing data directory, and
it is the one command that still runs when the configuration file does not hold
up. It exits 1 when any program reports a problem or cannot be checked.

### `repo`

The registry of repositories a workflow may name by id. [`workflow-schema.md`](../dev/workflow-schema.md)
§3.2.1 defines `globals.workspaces.<name>.repository` as *the id of a repository
registered in the system* — this is that system. Registering a repository lets
a definition say `repository: acme-api` instead of embedding a URL that changes
whenever the hosting does.

The registry is a directory of YAML files, one per repository:
`{catalog}/repositories/{id}.yaml`. A
catalogue without that directory is an empty registry, not an error.

| Command | Works on |
| --- | --- |
| `repo list`, `repo show` | The approved catalogue of the instance (`--server` selects it) |
| `repo add`, `repo remove` | Your catalogue folder on this computer (`client.catalog`). The instance gets the change with the next [approval](#catalog). Without the folder they are refused. |

The registry also lists the repositories of the
[catalog sets](catalogue.md#catalog-sets) by their qualified id, for example
`team/api`. They are read-only: `repo add` and `repo remove` refuse a set id.

#### `repo add <ID> --remote <URL|PATH> [--name …] [--provider …] [--default-branch …] [--description …]`

Registers a repository. `--remote` is required; `--name` defaults to the id and
`--provider` is inferred from the shape of the remote (`github`, `gitlab`,
`local`, otherwise `git`). The id doubles as the directory name the checkout
lands in, so it has to be usable as one, and the remote is checked with the
workspace provisioner's own rules — a value starting with `-` (which `git`
reads as an option) or using the `ext::` transport (which makes `git` run an
arbitrary command) is refused here rather than halfway through a run. A URL
with a password or a token is refused too, because the file is a part of the catalogue:
use a [git secret](catalogue.md#git-secrets).

```console
$ narsor-cli repo add acme-api \
      --remote https://github.com/acme/api.git \
      --name "ACME API" \
      --provider github \
      --default-branch main \
      --description "The public API service."
Registered repository 'acme-api' (https://github.com/acme/api.git) in /home/me/narsor.
The instance does not have this change before an approval: `narsor-cli catalog approve`.

$ narsor-cli repo add acme-api --remote https://github.com/acme/other.git
repository 'acme-api' is already registered in '…/repositories/acme-api.yaml'
```

#### `repo list`

Every approved repository, ordered by id. An empty registry is not an error.

```console
$ narsor-cli repo list
ID                       PROVIDER   DEFAULT BRANCH   REMOTE
acme-api                 github     main             https://github.com/acme/api.git
acme-web                 gitlab     -                git@gitlab.com:acme/web.git
```

#### `repo show <ID>`

Every field of one entry. An unknown id is exit code `1`.

```console
$ narsor-cli repo show acme-api
Repository:     acme-api
Name:           ACME API
Provider:       github
Remote:         https://github.com/acme/api.git
Default branch: main
Description:    The public API service.
```

#### `repo remove <ID>`

Drops an entry. Removing an id that was never registered is reported, not
silently accepted — an operator who mistypes an id would otherwise be told the
repository is gone while it is still there.

```console
$ narsor-cli repo remove acme-web
Removed repository 'acme-web' (git@gitlab.com:acme/web.git) in /home/me/narsor.
The instance does not have this change before an approval: `narsor-cli catalog approve`.
```

#### Resolution precedence

When `run` provisions a `type: git` workspace, the expanded `repository` value
is resolved in this order:

1. **A registered id.** The entry's `remote` is cloned, its `default_branch` is
   checked out when the workflow declares no `ref` of its own, and the checkout
   directory is named after the id. An explicit `ref` in the workflow wins over
   `default_branch`. The bundled workflows declare no `ref`, so they use the
   branch of the repository. With neither, the clone takes the remote's `HEAD`.
2. **A raw remote.** Anything not found in the registry is handed to `git clone`
   unchanged, which is what the CLI did before a registry existed. It must be
   an `https://` or SSH URL; a disk path or a `file://` URL is refused before
   git runs (see [Git access](catalogue.md#git-access)).

`RUST_LOG=debug` says which of the two was taken, on stderr.

```console
$ narsor-cli repo add acme-api --remote git@git.example.com:team/api.git --default-branch main
$ narsor-cli catalog approve
$ narsor-cli run pipeline --input repository=acme-api   # clones git@git.example.com:team/api.git
$ narsor-cli run pipeline --input repository=https://git.example.com/team/other.git   # raw remote
```

### `queue`

Automations and queues are files of the catalogue (`{catalog}/automations/`
and `{catalog}/queues/`). They create tasks, or serve the decision gates
that wait on their queue. The control plane keeps the schedule; a worker
runs the scripts (see
[Where the worker runs](../operations/observer-worker.md#where-the-worker-runs)). How
to write an automation and a queue is in [Automations and queues](automations.md).

The `queue` commands are read-only: no command creates, changes, approves,
pauses or deletes a queue or an automation. Change the files in the
catalogue instead. In network mode a user who is not the installation's
owner gets `403`.

| Command | What it does |
|---|---|
| `queue list [--json]` | One line per queue of the catalogue: its mode, its schedule, its automations and the number of its entries; a queue that does not run says why. Then the catalogue files that cannot be used, each with the reason. |
| `queue show QUEUE [--errors] [--json]` | One queue: its mode and schedule, the workflow of the tasks it creates, the problem of its file, its automations (description, scripts, state, the run in progress, the next run, a `no worker` warning, and the newest errors with the exit code, the entry and the reason) and its entries, oldest first (task, step, episode, waiting time, params, and for each automation how it handled the entry). With `--errors`, the stderr and stdout of each printed error follow it (`(empty)` when a stream has no output). `--json` always holds them. |

```console
$ narsor-cli queue list
$ narsor-cli queue show mr-review
$ narsor-cli queue show mr-review --errors
$ narsor-cli queue show mr-review --json | jq '.entries | length'
```

With `--json`, the commands print the server's whole answer as JSON, as
`task show --json` does: `queue list` prints the queues and the catalogue
problems, `queue show` prints the queue view. Use it in scripts and for
agents.

The commands `observer create`, `update`, `list`, `show`, `queue list`,
`queue show`, `script set`, `script show`, `approve`, `pause`, `resume` and
`delete` are removed with the observers stored in the state (see
[Automations and queues](automations.md#13-update-from-stored-observers)).
`narsor-cli observer …` is an unknown command.

#### Commands for an automation's script

The worker runs a script with `NARSOR_OBSERVER_RUN` (the run's id),
`NARSOR_SERVER` and `NARSOR_TOKEN` (a token of that run only) set. Two task
commands then go to the effect routes of the run. Only a `check` run may
use them; the server refuses them from an `in` or `out` run:

```sh
narsor-cli task create WORKFLOW [--input NAME=VALUE]… [--repository WORKSPACE=ID]… [--ticket KEY] …
printf '%s' "$JSON" | narsor-cli task create --stdin [options]
narsor-cli task decide TASK_ID --episode EPISODE --choice CHOICE [--reason TEXT] [--var NAME=VALUE]… [--var-file NAME=PATH]…
printf '%s' "$JSON" | narsor-cli task decide TASK_ID --episode EPISODE --stdin [options]
```

- `task create` takes the same arguments as from the console and sends the
  same request: the script chooses the workflow, the inputs, the
  repositories, the ticket and the title itself. The task belongs to the
  installation owner and records the queue, the automation and the run.
  Without `--workflow-version` the task runs the catalogue's version.
  Each call creates a new task.
  Narsor does not remove duplicates: the script records in its state what
  it already reported.
- `task decide TASK_ID --episode EPISODE` answers the gate of the queue
  entry of this run, as a person answers it. `TASK_ID` and `EPISODE` are
  the `task_id` and the `episode` of the entry. Give `--choice` with
  `--reason`, `--var` and `--var-file`. Narsor checks the answer as it checks the answer of a
  person. The first answer of an episode wins; a later one, and an answer
  for an episode that ended, is refused. When the queue has `out` scripts,
  the answer reaches the task when they ended. The task history shows the
  automation, its run and the reason.

`--stdin` of both commands reads one JSON object, shaped as the options:
`{"workflow", "workflow_version", "inputs", "workspaces": {NAME:
{"repository", "branch", "commit"}}, "ticket", "title", "profile",
"harness", "task_id"}` for `task create`, `{"choice", "reason",
"variables"}` for `task decide`. The options given as well override it: a value
replaces the object's; an input, a workspace choice or a variable replaces
the object's of the same name.

Without `NARSOR_OBSERVER_RUN`, `task decide` is a usage error (exit code
`2`) and `task create` creates the task for you. In a script:

| Answer | Prints | Exit code |
|---|---|---|
| created, answered | the server's line | `0` |
| the task create is refused, the answer is refused (the episode ended, another answer came first, an invalid choice or variables), the run is not a `check` run, the token is not valid | the reason, on stderr | `1` |
| incorrect usage | the reason, on stderr | `2` |

Text that came from a script or a source (answer reasons, stderr) is
printed without control characters.

### `egress`

The egress filter of your tasks on Kubernetes: which hosts they may reach.
The model and the entry format are in
[Task egress](kubernetes.md#task-egress).

| Command | What it does |
| --- | --- |
| `egress status [--json]` | Filter on or off, required or not, your own entries and the entries of the catalog sets. |
| `egress on [--json]`, `egress off [--json]` | Turns the filter on or off for task Pods that start later. `off` fails while the platform administrator requires the filter. |
| `egress add ENTRY… [--json]` | Adds own entries: `host`, `host:22,2222`, `*.example.org`, `10.0.0.0/8:5432`. |
| `egress remove ENTRY… [--json]` | Removes own entries. An entry of a catalog set changes only with a catalogue approval. |
| `egress attempts [--task TASK_ID] [--json]` | The blocked attempts of the instance or of one task, the latest first: task, target and port, check, count, first and last time. |

```console
$ narsor-cli egress status
Filter:    on
Required:  no
Own entries:
  pypi.org:443
Set entries:
  team: git.example.org:22 (from set, read-only)
```

On a local controller the commands print
`The egress filter applies only to tasks on Kubernetes.` `task show` lists
the blocked attempts of the task under *Blocked egress*.

### `catalog`

Compares your catalogue folder (`client.catalog`) with the approved catalogue
of the instance, and approves changes. The instance uses only the approved
catalogue. Only the installation's owner can use these commands.

```mermaid
flowchart LR
    folder["your folder"] --> diff["differences,<br/>validation"]
    sets["catalog sets<br/>(check, approve --sets)"] --> diff
    diff --> ask["one question"]
    ask -- "yes" --> build["builds the images<br/>that changed"]
    build --> active["the new version<br/>is active"]
    class folder,sets ext
    class diff,ask,build narsor
    class active focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

| Command | What it does | Terminal |
| --- | --- | --- |
| `catalog status` | Shows the instance, the folder, the version the folder is based on, and what waits: changes, conflicts, consents, secrets without a value, an approved version that was not sent. | no |
| `catalog diff [--without PART]` | Shows the same differences as `approve`, with the texts of the files. Changes nothing. | no |
| `catalog check` | Fetches the [catalog sets](catalogue.md#catalog-sets) with your own git access, and looks for new versions of tools and base images. In a terminal it asks for each [consent](#consent). | asks only in one |
| `catalog approve [--sets] [--without PART]` | Shows the differences, asks once, builds the images that changed, and activates everything together. It fetches the catalog sets only with `--sets`. | necessary |
| `catalog download` | Brings the approved catalogue into your folder, and creates the folder when it does not exist. Your own changes stay. | no |
| `catalog resolve <ITEM>` | Closes a [conflict](#two-computers): your file, as it is now, is the one to approve. | no |
| `catalog restore` | Shows what the previous version changes, asks, and activates it again as a new version. Your folder does not change. | necessary |

There is no option that answers the question of `approve` or `restore`.

`--without PART` leaves out one part, and can be given more than once:

| `PART` | Left out |
| --- | --- |
| `own` | Your folder |
| the prefix of a catalog set, such as `team` | That set with its registration |
| `runtime-runner`, `runtime-automation` | New versions of tools and of the base for that image |
| `team/runtime-runner`, `team/runtime-automation` | The same for the image of a [set runtime](catalogue.md#runtimes-of-a-set) |

A part that is left out stays as it is approved. At the question of
`approve`, the answer `s` skips the new versions: they stay hidden until
others come.

```console
$ narsor-cli catalog approve
Instance:      d41fac05f55a46e790a9cf3c1d3c5ab2
Address:       https://narsor.example.com
Active:        version 4 of 2026-12-22 09:12 UTC (sha256:…)
Folder:        /home/me/narsor
Based on:      version 4, the active one

== own folder
changed workflow/build
  changed workflows/build.yaml
    - version: 1
    + version: 2
…
Approve these changes? [y/N] y
Version 5 is active.
```

Under `Local files:`, the differences list the slots of the set components:
target, local path and state (see
[Local files of a set component](catalogue.md#local-files-of-a-set-component)).

What `approve` settles before that question:

| Situation | What it offers |
| --- | --- |
| No catalogue in the folder | An example, or a download of the approved catalogue. Change the example, then approve it. |
| An approved version that was built and not sent | Send, discard, or decide later. A send takes the version you approved, also when your folder changed after that. |
| Another computer approved a newer version | A merge into your folder (see [Two computers](#two-computers)) |
| The instance has another address than before | Shows both addresses. Accept the new one only when you know why it changed. |

`narsor-cli run` and `task create` print a note when your folder has changes
without an approval.

#### Consent

The scripts of a component run on your computer, and git connects to the
repository of a catalog set with your access. Narsor asks before the first
time, and again when the text changes:

| Consent | Asked by |
| --- | --- |
| Git may fetch the repository of a set | `check`, `approve --sets`: one question for each set |
| The scripts of a component may run | `check`: one question for each component. `approve`: a part of its one question, with the complete texts above it. |

Without a terminal, `check` asks nothing: it leaves out what has no consent and names
it.

#### Two computers

After another computer approved a version, `approve` offers a merge and
`download` does it. A merge writes the items that only the other computer
changed. An item that both changed is a conflict: no file changes, and no
approval is possible. `catalog diff` shows the three texts. Edit your file,
then close the conflict:

```console
$ narsor-cli catalog resolve workflow/build
```

### `catalog set`

`catalog set` adds a [catalog set](catalogue.md#catalog-sets) to
`catalog-sets.yaml` and changes one. It uses the checks and the writer of the
[set editor](catalogue.md#add-or-change-a-set-with-the-set-editor). It reads the
set file first; in a terminal it asks the first-fetch [consent](#consent).
Without a terminal and without the consent it saves and says that it did not
read the slots. It approves nothing and takes no secret value: use
`narsor-cli secret set`. A refusal names the field, writes nothing and exits
with a code that is not 0.

```bash
narsor-cli catalog set add team --url https://git.example.com/team/narsor-catalog.git \
  --file narsor-set.yaml --credential gitlab-token \
  --local-file claude-home.agents=~/.claude/AGENTS.md
narsor-cli catalog set edit team --no-ref
narsor-cli catalog set show team --json
```

| Command | What it does |
| --- | --- |
| `catalog set add <PREFIX> --url <URL> --file <PATH> [--ref <REF>] [--credential <NAME>]… [--local-file <COMPONENT.SLOT=PATH>]…` | Registers a new set. |
| `catalog set edit <PREFIX> [--url <URL>] [--file <PATH>] [--ref <REF>] [--no-ref] [--credential <NAME>]… [--no-credential <NAME>]… [--local-file <COMPONENT.SLOT=PATH>]… [--no-local-file <COMPONENT.SLOT>]…` | Changes a set. What you do not give stays. The prefix cannot change. |
| `catalog set show <PREFIX> [--json]` | Shows the entry, the slots with their paths and states, and the secrets with `has a value`, `no value` or `value not known`. Never a value. |

`catalog set show --json` writes one JSON object. It has no value of a secret.
A read that waits for the consent or failed is not an error: the command
exits with `0`, and `read.state` tells it.

| Key | Content |
| --- | --- |
| `prefix`, `url`, `ref`, `file` | The entry. `ref` is `null` when the entry has none. |
| `credentials` | The names of the credentials of the entry. |
| `read.state` | `read`, `waits_for_consent` or `failed`. |
| `read.problem` | The reason when `read.state` is `failed`, else `null`. |
| `slots[]` | One object for each slot that the set declares: `component`, `slot`, `target`, `optional` (`true` or `false`), `path` (or `null`) and `state`. Empty when the set file was not read. |
| `slots[].state` | `mapped`, `unmapped_optional`, `missing` or `problem`. The [state table](catalogue.md#local-files-of-a-set-component) explains them. |
| `secrets[]` | One object for each secret that the set needs: `name`, `runtime` (`runner` or `automation`), `items` (the names of what uses it) and `has_value`. Empty when the set file was not read. |
| `secrets[].has_value` | `true`, `false`, or `null` when the server does not tell. |

### `secret`

Stores, removes and lists the secrets of the tasks and of the automations.
Every subcommand goes to the server that the client uses (`--server`, else
`client.server`, else the local daemon). Only the owner may use it. The
command writes no file on your computer. `secret` alone is `secret list`.
`--runtime` is required for `set` and `remove`:

| `--runtime` | Who gets the value |
| --- | --- |
| `runner` | The tasks: component and profile secrets, and the `git_credential` of repositories. For a `git_credential`, the value is a token, a user name and password, or an SSH key (see [Git secrets](catalogue.md#git-secrets)). |
| `automation` | The automation scripts. |

| Command | What it does |
| --- | --- |
| `secret set <NAME> --runtime <RUNTIME>` | Stores the value, and replaces an earlier one. The value comes from standard input (a trailing newline is dropped), never from the command line. |
| `secret remove <NAME> --runtime <RUNTIME>` | Removes the value. A name with no value is no error. |
| `secret list [--json]` | Shows each secret that the active catalogue declares (`NAME`, `RUNTIME`, `VALUE` as `yes`, `no` or `unknown`, `STORE`, `USED BY`), and the stored names that it does not declare. Never a value. |

```console
$ narsor-cli secret set gitlab-token --runtime automation < token.txt
$ narsor-cli secret list
```

A task or an automation run gets a new value when it starts next; one that
runs now keeps the value it started with. Where the server keeps the value
depends on its backend: see
[Secrets](catalogue.md#secrets).

| Problem | What you see |
| --- | --- |
| The server restarted, or no controller takes the request in 30 seconds | An error, and nothing is stored (or `secret list` tells whether it was). Run the command again. |
| The cluster refuses the write on Kubernetes | An error that prints the `kubectl` command that stores the key by hand, without the value. See [Secrets on Kubernetes](kubernetes.md#secrets-on-kubernetes). |

### `ssh-host-key forget <HOST>`

Makes the local controller on this computer forget the SSH host key it
recorded for `HOST` (`host`, or `'[host]:port'` for a port other than 22),
so the next task start records the key the host has now. Use it only when
you know why the key changed. See
[SSH host keys](catalogue.md#ssh-host-keys).

### `harness-profile edit --secret NAME [--namespace NS] [--context CTX] [--yes] [--trust-stored-profile]`

Edits the Claude profile Secret `NAME` (`claude_profile_secret` of the
Kubernetes controller's `backend.yaml`) in Claude Code on this
computer and saves the changed files with your own `kubectl`. Each key of the
Secret is a file of Claude's configuration directory. The namespace is
`--namespace`, else that of the kubectl context. Reads no Narsor
configuration. Needs `kubectl` (rights to get, create and update Secrets in
the namespace) and Claude Code (`--claude-command`). A stored profile that
makes Claude Code run programs starts only after you confirm it (or with
`--trust-stored-profile`); a change that does so is saved only after you
confirm it, never with `--yes`.
See [The Claude Code profile](kubernetes.md#the-claude-code-profile).

## Exit codes

The exit codes are a contract for CI:

| Code | Meaning |
|---|---|
| `0` | The command did what it was asked. |
| `1` | A definition failed validation, an execution failed, an id is unknown, or the store could not be read. |
| `2` | Incorrect usage: bad argument syntax, an unknown input, a missing required input. |
| `3` | Only `catalog diff`: something waits for an approval. |
| `129`, `130`, `143` | A `catalog` command that a signal ended (HUP, INT, TERM), after it stopped its builds and scripts. |

The distinction is deliberate: **a failed workflow is code `1`** — the engine
did exactly what it was asked, and the process ended in a terminal state that
means failure. **A missing `--input` is code `2`**, because nothing was run.
Code `2` is also what the argument parser itself returns, so both sources of
incorrect usage are indistinguishable to a script.
