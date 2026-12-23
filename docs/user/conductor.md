# The conductor

The conductor is the per-execution assistant that talks to the running workflow. It takes decisions on its own in fixed places, and it answers your messages in the chat.

## The conductor

Each task's runner runs a **conductor** beside its execution, when the
harness binary is available in the task's environment: an assistant on the
installation's default harness (the operator's choice — *Harness* in the view menu of the interface,
`narsor-cli harness default set` — or else the one `server.agent_harness` names) that
reads the task. In its automatic work it never writes the task. In the chat it can make two narrow changes (see [Chat mode](#chat-mode)). There is no per-task choice: a changed
default reaches the conductor of every task, running ones included, from its
next invocation; the *Conductor* tab names the harness it runs on. It has one history per
execution, with its chat, kept on the task's storage beside the execution, so
it survives a restart of the runner, the server and the interface.

It steps in on its own in five places, each with fixed limits:

* **A step without a usable output label.** The engine first asks the agent
  once more in the same session. If that does not help either, the conductor
  reads the answers and either chooses the output (with the `data` and
  `variables` it needs), asks the agent once more itself, or hands the step to
  the operator as a **problem** with its analysis. At most two extra questions
  reach the agent in total.
* **A step that failed** after its `retry_policy` ran out. The execution stays
  `failed`. The conductor diagnoses the failure and proposes what to do; it may
  restart the step once by itself, with a note, and only when no attempt of the
  step can have had a side effect. It never chooses a transition after a
  failure — that can only be proposed.
* **A `human` gate.** It may add a summary and a recommendation to the form.
  The gate always waits for the operator.
* **A `decision` step with `by: conductor`.** The conductor always decides this
  step, whatever `autopilot` says. It gets the message of the step, the choices
  and what each choice requires. When it is sure, it picks a label and gives the
  values that label requires. The workflow then takes the transition, and `set`
  of the label applies. When the conductor is not sure,
  when it fails, or when no conductor is attached, the operator decides. The form
  shows the conductor's proposal, already filled in. A `by: human` decision
  always waits for the operator.
* **A question of an agent, when `autopilot` is on.** With `autopilot` set to
  `on` the conductor answers a question of an agent when it is sure. With
  `best-effort` it also takes a reasonable default and lists its assumptions in
  the rationale. With `off`, or when the variable is not set, the operator gets
  every question. The conductor answers at most 5 questions for one entry into a
  step. The next question goes to the operator. See
  [`AgentAction`](agents.md#agentaction--running-an-ai-agent).

Every decision it takes is an event with its confidence and rationale
(`narsor-cli events <id>`). For an answer to an agent, the rationale is also in the
conversation of the step, under *CONDUCTOR ANSWER*.

**Cost.** What the conductor uses is counted apart from the agents. The tokens
and the cost of a conductor run go to the step it decided in. The agent numbers
never include them. The usage line of a task starts with `total` (the sum), then
`✨` with the agents' numbers alone and `⚡` with the conductor's, when it
reported any use. In the step list of *Progress*, a `cond.` value
shows the conductor's part of a step. If the conductor itself cannot answer, its invocation is
repeated once — also across a restart of the runner — and then the operator gets a
problem with the raw error; a failure of the conductor never triggers the
conductor again.

**The chat** (`Tab` on the *Conductor* tab of the task view, or `narsor-cli task conductor chat|history`) lets
you talk to the conductor about the task. In chat mode the conductor answers in
plain text. It reads the real files of the task. It can change two things on the
task and work on repository branches (see [Chat mode](#chat-mode)). It makes no
proposals in the chat, so there is nothing to confirm there. Proposals of the
automatic work (for example the diagnosis of a failed step) still wait for your
`narsor-cli task conductor confirm` or `reject`. A proposal about a moment the
execution has moved on from is refused (`409`).

**Chat threads.** You can keep several separate conversations with the
conductor of one task, and go back to any of them later. Each conversation
is a thread with its own history; a message and its answer always stay in the
same thread. The title of a new thread is the start of its first message.
Every task has a main thread: messages sent without a thread go there, and so
does all chat written before threads existed. Gate summaries and the errors
of the conductor's own work also appear in the main thread.

- **TUI:** the *Conductor* tab has a one-row chat list above the history:
  *new chat* first, then the main thread, then the other threads. Choose
  *new chat* to start a thread; your first message gives it its title.
  Choose a thread to see its history and to write in it.
- **Web:** the *Conductor* tab has a thread selector above the chat, in the
  same order: *+ new chat*, *main chat*, then the other threads.
- **CLI:** `narsor-cli task conductor threads TASK_ID` lists the threads and
  their ids. `task conductor chat TASK_ID --thread ID TEXT` writes in a
  thread, and `--new-thread` starts one. `task conductor history TASK_ID
  --thread ID` reads a thread. Without `--thread`, both use the main thread.

A runner older than threads lists no threads. Then the web shows the main
chat with no selector, and the CLI refuses `--thread` and `--new-thread` and
sends nothing.

The rest of this page, up to *Chat mode*, describes the automatic work of
the conductor. Chat mode works differently, and the section below says how.

**Read-only, per harness (automatic work).** On `claude-code` and `codex` the
conductor runs in the task's workspace in the harness's own read-only mode
(`plan`, `--sandbox read-only`). `opencode` and `github-copilot` have no such
mode, so there the conductor runs in a scratch directory and knows the task
only from the snapshot it is given: on these harnesses, read-only means
**isolation from the workspace directory, not a sandbox**.

**What the conductor is shown (automatic work).** Its prompt holds the core of
the task: the status, the current state with its definition and outputs, why it
is asked, the pending input and its annotation, the step's local values and,
when it judges the agent's work, the agent's last answer. Everything else — the
whole workflow, the variables, every event, the conversation of every agent
attempt and, when isolated, the workflow's artifacts — is written uncut to
context files in `tasks/<id>/conductor/scratch/context/` of the work tree,
which the conductor reads only when the core does not settle its decision.
Every invocation replaces these files.

## Chat mode

A message in the chat opens a conversation with the conductor's harness. The
first message of a thread opens a session with an opening prompt. The prompt
gives the role, the rules, a map of the task's files, the state of the runner
and the repositories of the workspace.

### Supported harnesses

| Harness | Chat mode | Sessions |
|---|---|---|
| `claude-code` | yes | Each message continues the session of the thread. |
| `codex` | yes | Each message starts a new session with the opening prompt. The conductor reads the earlier messages of the thread in the chat history file. |
| `opencode`, `github-copilot` | no | The chat answers with a notice. Change the default harness to talk to the conductor. |

These harnesses cannot limit where the conductor writes. Copilot also ignores
its sandbox setting. A session that cannot continue (the harness refuses it,
or it is gone) is replaced by a new one, and the chat shows a notice. A
usage-limit stop gives an error entry. Send the message again after the limit
resets. Threads and their sessions stay after a restart of the runner.
Threads cannot be renamed or deleted.

### What the conductor can read

The conductor reads the real files of the task, not copies:

- the execution directory: `state.json`, `definition.yaml`, `context.json`,
  `events/`, `conversations/`, `step-replies/`, `step-profile.json`,
  `timeline.json`, `artifacts/`, `pending_input.json` (while the task waits),
  `runner-state.json` and the chat history (`conductor/chat.jsonl`,
  `conductor/threads.json`);
- `materials/` and `outbox/` of the task storage;
- the repositories of the workspace, and its own clones.

`runner-state.json` holds what the runner knows now: whether a pass runs, a
pause request, the harness, the model and effort of the running attempt and a
usage-limit wait. The conductor does not read the internal files of the runner
(checkpoints, its own bookkeeping, the private home). The conductor can call
`task_status` for the same data live. The chat history shows each answer.

### What the conductor can change

The conductor changes the task only through six tools of narsor. The runner
checks each call against the live task. It can refuse a call. The conductor
tells you the result as it is. Each call that changes the task, or tries to,
is an `operation` entry in the chat. Narsor also stores it as an event.

| Tool | Effect |
|---|---|
| `task_status` | Reads the state of the runner, the workflow state and the execution status. |
| `set_step_profile` | Sets the model tier and the effort of an agent step. It applies from the next attempt of the step. A running attempt keeps its model. The ceiling of the workflow still applies. A request above it is lowered, and the result says so. |
| `set_variables` | Sets global variables that some state of the workflow declares. Narsor checks each value. A local variable, an undeclared one or a template is refused. One refused value refuses the whole call. |
| `repo_clone`, `repo_push_branch`, `repo_open_merge_request` | Repository work (see below). |

A step profile that the conductor sets lasts until a later `profile` step
names the same step. For a step that a `profile` step names, the `profile`
step wins. For other steps, the conductor's entry stays.

A variable change is applied at once when no pass runs. While a pass runs,
the change waits. The result says "queued until the running step ends". The
pass applies it at its next step boundary, before the next state reads the
context. If the runner stops first, the next pass applies it before its first
state. A change to a finished task is refused.

### What stays with the operator

The conductor has no tool for these actions. When you ask for one, it says
that the action is yours and where to do it:

- move the task to another state (a transition);
- answer the input the task waits for;
- send a message to an agent;
- restart a step or the task;
- interrupt a running agent;
- abort or cancel the task.

There is no undo. To go back, ask the conductor to set the old value again.

### Repositories

The conductor never writes in the repositories of the workspace. It works in
its own directory, `conductor-work/` on the task storage. That directory
stays between threads. The conductor edits and commits in its own clones.

The conductor has the same git access as the agents of the task: in a
repository with a `git_credential`, and in its own clones of it, it can
fetch and push with `git` (see
[The task's own git](catalogue.md#the-tasks-own-git)). The refusals of
`repo_push_branch` below apply to that operation only. A `git push` of the
conductor can push any branch that the secret may push, so the branch
protection on the git host is the limit, also for the branches the task
works on. A fetch or a push of the conductor in a workspace repository
changes its remote-tracking branches, and the chat shows a notice of the
workspace check for it.

- `repo_clone` clones a repository of the workspace on the branch you name,
  or on the default branch of the remote. A clone that exists already is
  refused. Ask for another name.
- `repo_push_branch` pushes the `HEAD` of a clone as a **new** branch. It
  never pushes to an existing branch. It refuses the default branch of the
  remote and the branches the task works on or from. If the remote has the
  branch already, the push is refused and nothing changes there.
- `repo_open_merge_request` opens a merge request (GitLab) or a pull request
  (GitHub) from a pushed branch to the default branch of the remote.

`repo_push_branch` does not use the clone's configuration: the runner
pushes from a bare repository that only narsor writes, and the
configuration and the hooks of the clone never run.

Push uses the git access of the runner, the same one that cloned the
workspace. On a local host this is your git configuration. In a pinned remote
task it is the pinned token, if that token can write. A merge or pull request
needs more. The task must get these as secrets with env delivery (see
[the profile secrets](catalogue.md#secrets)):

| Variable | Meaning |
|---|---|
| `GH_TOKEN` | Token for GitHub (`github.com` or an enterprise host). |
| `GITLAB_TOKEN` | Token for GitLab (`gitlab.com` or a self-managed host). |
| `GH_HOST`, `GITLAB_HOST` | Optional. The host name of an enterprise or self-managed installation. Without it, only `github.com` and `gitlab.com` count as forges. |

Without the push credentials, the result is "not pushed". The commit stays in
the conductor's clone. Without the token, the result is "not opened". The
branch stays pushed, and you can open the request yourself. A repository
that has no remote to clone from (a folder copied from your machine) is not
available to the conductor.

### Check of the workspace

Before and after each chat turn, the runner compares the repositories of
the workspace. If they changed while no agent ran, the chat shows a notice:
"Workspace changed during this chat turn". Check the repository then. The
check only detects a change. It cannot say who made it. A turn during which
a pass ran is not checked. See
[the residual risks](../dev/conductor-chat-security.md).

### Settings

| Environment variable of the runner | Meaning | Default |
|---|---|---|
| `NARSOR_CONDUCTOR_CHAT_TIMEOUT_SECS` | Time limit of one chat turn, in seconds (60 to 14400). A turn can clone and push. | 3600 |
| `NARSOR_CONDUCTOR_REPO_TIMEOUT_SECS` | Time limit of one git call of a repository operation, in seconds (10 to 1200). A whole operation may run 1.5 times as long. | 1200 |

A value that is not a number in the range is ignored. The default stays.
