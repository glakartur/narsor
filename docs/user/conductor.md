# The conductor

The conductor is the per-execution assistant that talks to the running workflow and proposes actions you can confirm or reject.

## The conductor

Each task's runner runs a **conductor** beside its execution, when the
harness binary is available in the task's environment: an assistant on the
installation's default harness (the operator's choice — *Harness* in the view menu of the interface,
`narsor-cli harness default set` — or else the one `server.agent_harness` names) that
reads the task and never writes it. There is no per-task choice: a changed
default reaches the conductor of every task, running ones included, from its
next invocation; the *Dyrygent* tab names the harness it runs on. It has one history per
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
conversation of the step, under *ODPOWIEDŹ DYRYGENTA*.

**Cost.** What the conductor uses is counted apart from the agents. The tokens
and the cost of a conductor run go to the step it decided in. The agent numbers
never include them. The usage line of a task starts with `razem` (the sum), then
`✨` with the agents' numbers alone and `⚡` with the conductor's, when it
reported any use. In the step list of *Przebieg*, a `dyr.` value
shows the conductor's part of a step. If the conductor itself cannot answer, its invocation is
repeated once — also across a restart of the runner — and then the operator gets a
problem with the raw error; a failure of the conductor never triggers the
conductor again.

**The chat** (`c` in the task view, or `narsor-cli task conductor chat|history`) lets
you ask about the task. Whatever it proposes — answering the pending input,
telling the agent something, restarting the failed step, taking a transition,
cancelling — happens only once you confirm it (`narsor-cli task conductor confirm`,
`reject`). A proposal about a moment the execution has moved on from
is refused (`409`).

**Chat threads.** You can keep several separate conversations with the
conductor of one task, and go back to any of them later. Each conversation
is a thread with its own history; a message and its answer always stay in the
same thread. The title of a new thread is the start of its first message.
Every task has a main thread: messages sent without a thread go there, and so
does all chat written before threads existed. Gate summaries and the errors
of the conductor's own work also appear in the main thread.

- **TUI:** the *Dyrygent* tab has a one-row chat list above the history:
  *nowy czat* first, then the main thread, then the other threads. Choose
  *nowy czat* to start a thread; your first message gives it its title.
  Choose a thread to see its history and to write in it.
- **Web:** the *Dyrygent* tab has a thread selector above the chat, in the
  same order: *+ nowy czat*, *główny czat*, then the other threads.
- **CLI:** `narsor-cli task conductor threads TASK_ID` lists the threads and
  their ids. `task conductor chat TASK_ID --thread ID TEXT` writes in a
  thread, and `--new-thread` starts one. `task conductor history TASK_ID
  --thread ID` reads a thread. Without `--thread`, both use the main thread.

A runner older than threads lists no threads. Then the web shows the main
chat with no selector, and the CLI refuses `--thread` and `--new-thread` and
sends nothing.

On `claude-code` the conductor remembers a thread: each new message continues
the harness session of the thread's last answer, and also gets a fresh
snapshot of the task, because the task changes between messages. When that
session cannot continue, the message is answered once more in a new session
that is shown the thread's history, so you still get an answer. The other
harnesses always start a new session and are shown the thread's history in
the context files. Threads and their sessions stay after a restart of the
runner. Threads cannot be renamed or deleted.

**Read-only, per harness.** On `claude-code` and `codex` the conductor runs in
the task's workspace in the harness's own read-only mode (`plan`,
`--sandbox read-only`). `opencode` and `github-copilot` have no such mode, so
there the conductor runs in a scratch directory and knows the task only from
the snapshot it is given: on these harnesses, read-only means **isolation from
the workspace directory, not a sandbox**.

**What the conductor is shown.** Its prompt holds the core of the task: the
status, the current state with its definition and outputs, why it is asked,
your message, the pending input and its annotation, the step's local values
and, when it judges the agent's work, the agent's last answer. Everything
else — the whole workflow, the variables, every event, the conversation of
every agent attempt, the chat and, when isolated, the workflow's artifacts —
is written uncut to context files in
`tasks/<id>/conductor/scratch/context/` of the work tree, which the conductor
reads only when the core does not settle its decision. Every invocation
replaces these files.
