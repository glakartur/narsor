# Running AI agents

How `AgentAction` states run an AI agent harness: sessions, read-only repositories and permissions. Harness invocation details are in [Building and testing](../dev/building-and-testing.md).

## `AgentAction` — running an AI agent

A state whose action is `type: agent` runs an AI coding agent in the
execution's workspace and takes its transition from the label the agent
returns.

```yaml
analyze:
  action:
    type: agent
    harness: claude-code          # optional; or: codex, github-copilot, opencode
    model: large                  # optional tier: small, medium, large or max; the harness maps it to a model
    message: |
      Analyse the repository for: {{ inputs.description }}.
      Write the plan to plan.md.
    parameters:                   # optional, harness-specific but not access control
      max_turns: 20
    read_only_paths:              # optional, relative to the workspace
      - ../other-repo/src
  workspaces:                     # optional: this step only reads the repository `code`
    root: code
    read: [code]
  choices:
    ready:
      next: implement
    ambiguous:
      next: human_clarification
```

`harness` is **optional**. An action that names none uses the installation's
default harness: the operator's choice (`narsor-cli harness default set <harness>`,
or *Harness* in the view menu of the TUI) when there is one, otherwise the configured
`server.agent_harness`, and failing that the built-in `claude-code` — so a workflow
without it is portable and still passes `validate`. The other side of that
bargain: its behaviour then depends on the environment, and the same file may
run a different agent on a laptop than in a container. Read the effective value
with `narsor-cli harness default` (the configured one with `narsor-cli config show`); a
workflow meant to run reproducibly should declare `harness:` explicitly.

```bash
narsor-cli harness default               # get: effective, configured, override, supported (--json: as JSON)
narsor-cli harness default set codex     # the operator's choice, until changed or reset
narsor-cli harness default reset         # back to the configured server.agent_harness
```

**A change of the default reaches work already under way**, not only new
tasks — at a clean boundary. An agent action reads the default once, at its
first attempt, and keeps that harness for its retries, reprompts and a
resumed session; the next agent action takes the new default, and so does the
conductor's next invocation. Only a `harness:` the workflow names itself pins
an action. A harness given when a remote task is created (`--harness`, or the
profile's) is the task's fallback, not a pin: the task follows the default
like any other. A remote task's runner hears the default with every answer of
the control plane; when the control plane says that harness cannot run for
the task (with the reason), or its binary is not on the runner's `PATH`, the task stays on the harness it has and
reports it in its runner view (`default_harness_unavailable` in `narsor-cli task
show --json`; one line in the TUI's details) — information, not a failure of a
step.

`timeout` on an agent state is that state's limit. There is no configured
fallback: an agent state that declares none, in a workflow that sets no
default of its own, has no limit — the same as a script or decision state.

An agent that needs a person's answer without changing workflow stage returns
`{"status":"awaiting_input","question":"...","options":["..."]}` rather than an output label.
Narsor leaves the execution on that same agent state with status `input_needed`; the
normal `narsor-cli input <id> --field answer='...'` command resumes that state and
adds the answer to the next agent prompt. Harness, sandbox, permission and tool
failures remain action failures: the execution is `failed` on the current state
and no workflow transition is taken.

The same question is allowed as an answer to a reprompt. When an agent's answer
has no valid JSON, narsor reprompts it once; if the agent replies to the
reprompt with `awaiting_input`, that is a normal question, not a format error.
Who gets it depends on the context variable `autopilot`. It has three values:

* `off` — the operator gets every question at once. This is also the value when
  the variable is unset, and any other word, `true` and `false` count as `off`.
* `on` — the conductor tries to answer first. It answers only what the task,
  the context or the repository settle.
* `best-effort` — the conductor also answers with a reasonable default. It
  writes each assumption it made into its rationale.

The operator gets the question when the conductor is not sure. The conductor must
answer with high confidence. The operator also gets a permission request, a
notice of the engine, and any question when no conductor is attached. The
conductor answers at most 5 questions for one entry into a step. The sixth goes
to the operator. A new entry into the step counts from zero again. Each answer
of the conductor is an event with its rationale, and the conversation shows it
as *CONDUCTOR ANSWER* with the reason. The answer resumes the same agent
session with the state's normal permissions. `autopilot` does not change the
rescue of a missing JSON answer. A workflow sets `autopilot` like any variable,
for example with `set` on a choice.

An agent step may have `exit` instead of `choices`. The
agent then gives no `choice`. It answers with `reason`, `variables` and
`artifacts`, and the step goes on to the `next` of the `exit`.

The `message` is a string, or a list of parts. A part may have a `when`: the
engine adds that part only when every value named in `when` is not empty.

```yaml
message:
  - Draft the change.
  - when: local.memory          # `memory` is a step variable with `scope: local`
    text: "Your notes from the last attempt: {{ local.memory }}"
```

The schema is in [the workflow schema](../dev/workflow-schema.md).

The conversation shows who wrote each prompt in its header,
`<NAME> · sent · <time>`. The author selects the name and the colour:

| Header name | Colour (TUI) | Prompt author |
| --- | --- | --- |
| `USER` | cyan | A person typed the answer. |
| `NARSOR` | magenta | The engine, for example a reprompt. Also a prompt from an old record without author. |
| `NARSOR (user content)` | magenta | A template that embeds `inputs` or `task` content. |
| `CONDUCTOR` | brown | The conductor. |

The TUI, the web UI and `narsor-cli conversation` use the same names. The
names differ without colour. A human answer pasted into a template is not
detected and shows as `NARSOR`.

**The harness binary is a runtime prerequisite, like `git`.** It is never
bundled and never installed; a missing one is reported as an action error
naming the binary and saying it must be on `PATH`, not as
`No such file or directory`.

**GitHub Copilot needs the GitHub Copilot CLI.** The `github-copilot` harness
runs through the GitHub Copilot SDK, which starts the Copilot CLI in server
mode (`copilot --server --stdio`). Narsor does not ship the CLI. Install it on
the machine or in the task image that runs `narsor-runner`. Narsor uses
`COPILOT_CLI_PATH` when it is set, and otherwise `copilot` on `PATH`. If it
finds neither, the step fails with `harness_not_found` and a message that
names `copilot` and `COPILOT_CLI_PATH`. Only `narsor-runner` runs Copilot
steps. Other binaries are built without the SDK (the `copilot-sdk` feature of
`narsor-exec`) and refuse such a step with "the GitHub Copilot harness runs
only in narsor-runner".

The SDK of this release (`github-copilot-sdk` 1.0.35, see `Cargo.lock`)
targets Copilot CLI 1.0.112 (its `cli-version.txt`). This is not verified
against other CLI versions. A much older or much newer CLI can speak a
different protocol, and the step then fails when the SDK starts or talks to
the CLI. If that happens, install a CLI version close to 1.0.112.

### Sessions

Every run is an agent session: `AgentSessionStarted` is written to the event
log before the harness starts, `AgentMessage` carries the agent's final text
(truncated — see below), and `AgentSessionCompleted` or `AgentSessionFailed`
closes it. The harness's own session id is captured from its output and
published two ways: as the context variable `agent_session_id`, and inside the
result under `data.agent_session`.

All harnesses are run in streaming mode by default (`--output-format
stream-json --verbose` for Claude Code, `--format json` for opencode, which
already streams NDJSON incrementally, and `exec --json` for Codex). Codex
accepts a result only after `thread.started`, a completed `agent_message`, and
a later `turn.completed`; `turn.failed` and top-level `error` remain failures.
Every line the harness process writes, to either
stream, is appended immediately to that attempt's own conversation record:
`{root}/executions/{id}/conversations/{action_execution_id}.jsonl` while the
attempt is open, compressed to `.jsonl.zst` once it closes. `AgentMessage`
still carries only the harness's final text — the event log is not a place
for megabytes of tool chatter — but nothing said over the stream is lost: the
conversation record is the byte-for-byte source of truth for what the harness
actually said, in order, prompt included. `narsor-cli conversation <id> <attempt>`
(and the TUI's *Conversation* tab) read it through the task's runner, and the conductor
copies it into its context files. A conversation
record's key is the attempt's `action_execution_id` — the same idempotency key
D24 already assigns fresh on every attempt — so a retried step never shares
one record between its attempts, and the record survives a local takeover
untouched, in the same directory the checkpoint bundle lives beside.

The engine resumes the agent's own session when it reprompts, when it
delivers an answer to `awaiting_input`, and when it continues a step after a
lost workload or an error. A workflow can continue a known session with
`parameters.resume_session: <id>` (`--resume` / `--session` / `exec resume`),
which requires an explicit `harness:`. `parameters` is not template-expanded —
only `message` is — so a session captured by one state cannot be chained into
the next by writing `{{ context.variables.agent_session_id }}`.

### `read_only_paths`

Extra directories the agent may look at, resolved against the workspace. They
become `--add-dir` for `claude-code`; `opencode run`, Codex and GitHub Copilot have no safe
read-only equivalent, so they are named in the message instead. Either way this is about **visibility,
not enforcement**: read-only access to secondary repositories is enforced by the
workspace provisioner's permission bits (D15), and would still be enforced if
the flag were left out.

### Permissions, non-interactivity, and what that costs

The narsor runs unattended, so a harness that stopped on a permission
prompt would hang a workflow until its timeout. Every harness is therefore run
non-interactively: Claude Code, Codex and OpenCode in their batch modes, and
GitHub Copilot through its SDK. Nothing can be prompted for.

A step states its access per repository in its `workspaces` section (see
[the workflow schema](../dev/workflow-schema.md), §3.2.1). The step prompt lists
each repository with its path and mode, and `claude-code` and `codex` are given
the extra directories; other harnesses rely on that prompt. The harness mode
follows the section:

| Step | Access | Claude Code | OpenCode | Codex |
| --- | --- | --- | --- | --- |
| No `workspaces` section | the harness's own permission configuration | no mode flag | no auto-approval flag | no sandbox flag |
| A section with a repository to write | read-write | `acceptEdits` | `--auto` | `workspace-write` |
| A section with nothing to write (the `root` is in `read` or is `.`, and `write` is empty) | read-only | `plan` | no auto-approval flag | `read-only` sandbox |

Codex always passes `approval_policy=never` and never allows
`danger-full-access`; its operator-provided environment and profile are
otherwise preserved for authentication and skills. GitHub Copilot does not
enforce read-only access: its SDK session approves every permission request,
so a read-only step can write.

#### A denied tool call that did not stop the agent

Claude Code in print mode refuses a tool call it cannot ask about and reports it
in `permission_denials` of the `result` line. The agent often goes on and ends
with a valid answer. The narsor treats such a denial as a log entry, not as a
stop:

- A denial of a **subagent's** call never stops the step.
- A denial of the **main agent's** call stops the step with a permission request
  only when the run has no usable final answer (the run did not fail and the
  answer has the shape the step expects). With a usable answer the step goes on.
- Every denial that did not stop the step is recorded as the event
  `permission_denied_ignored` (tool, call id, one-line summary, reason when
  known, and the source: `agent` or the subagent's name). The *Events* row reads
  `refusal skipped · <agent | subagent name> · <tool> · <key parameter>`; the
  details window holds the full input.

The narsor talks to the main agent only. A subagent is recognised by the
`parent_tool_use_id` of a stream line, not by `session_id`. The conversation
shows subagents as separate groups (see [the TUI](tui.md)).

**The security consequence is real and is not hypothetical.** Container
isolation is opt-in: the Kubernetes controller and the Docker work mode of
the local controller (`controller.local.mode: docker`, see
[Local tasks in Docker](local-docker.md)) run each task's runner in a
container. The `process` mode of the local controller (the default of a
trusted server) does not, and
there the only boundary around an agent is D15's filesystem layout and
permission bits — which protects against a mistake, not
against a determined or prompt-injected agent. In particular, OpenCode's
read-write mapping auto-approves its tool requests; without container isolation
this can reach beyond the workspace. Use writable actions only for workflows
and prompts you trust.
