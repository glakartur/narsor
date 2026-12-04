---
title: "feat: Interactive conductor chat"
type: feat
status: completed
date: 2026-12-03
origin: docs/brainstorms/2026-12-03-interactive-conductor-chat-requirements.md
---

# feat: Interactive conductor chat

## Summary

The chat path of the conductor (`ConductorPurpose::ReplyToChat`) becomes a
separate chat mode. The automatic purposes do not change. A thread's first
message opens a harness session with a new opening prompt. On claude-code,
each later message resumes the session and sends only the operator's text. On
codex, each message starts a new session with the opening prompt (see Key
Technical Decisions). The conductor answers
in plain text. It reads the real files of the task's new readable part, and
it calls narsor operations through MCP tools. A small stdio helper passes
each call to the live runner over a local socket. The runner checks the
operation, executes it, records it and returns the result in the same turn.
Repository work (clone, push of a new branch, MR/PR) is also a runner
operation, so the conductor gets no credentials and needs no network.

---

## Problem Frame

Today every chat message is a full advisory decision run. It rebuilds the
snapshot, re-renders copies of the context files, uses a JSON contract and
returns proposals for the operator to confirm. The conductor cannot read the
real files. It cannot see the runner's in-memory state or change the task,
and it cannot write. (See origin:
docs/brainstorms/2026-12-03-interactive-conductor-chat-requirements.md.)

---

## Requirements

This plan carries R1–R25 from the origin unchanged. The grouping below shows
where each group is implemented.

- Session model (R1–R4): U7, U8.
- Opening prompt (R5–R9): U7.
- Access to the task's data (R10–R13): U1, U2, U7.
- Operations on the task (R14–R19): U3, U4, U5, U7.
- Changes on repositories (R20–R24): U6, U7.
- Unchanged automatic invocations (R25): U7 (regression tests).

**Origin actors:** A1 operator, A2 conductor (chat mode), A3 narsor runner,
A4 workflow agents.
**Origin flows:** F1 first message, F2 later message, F3 change of the task,
F4 follow-up documents on a repository.
**Origin acceptance examples:** AE1 (R1, R2), AE2 (R3), AE3 (R15),
AE4 (R7, R17), AE5 (R19), AE6 (R22), AE7 (R23).

---

## Scope Boundaries

Carried from origin:

- No transition or forced move from the chat. No answer to the pending
  input, no message to an agent, no restart, no interrupt, no abort from the
  chat. The proposal and confirm/reject mechanism is removed from the chat.
- No server-side data. The conductor sees the task from the runner's side.
- No concrete harness model per step. Only tier and effort.
- No change to the automatic conductor invocations (R25). `DiagnoseFailure`
  keeps its proposals and the confirm/reject path that serves them.
- No undo feature. The operator can ask the conductor to set the old value
  back.

Plan-local non-goals:

- Chat mode on opencode and GitHub Copilot. Neither can limit where the
  conductor writes, and Copilot ignores its sandbox setting. On these
  harnesses a chat message gets a clear refusal in the chat.
- Codex session resume. Codex chat starts a new session at every message
  (R3 path) until a live run confirms that `codex exec resume` keeps the
  opening prompt.

### Deferred to Follow-Up Work

- OS-level isolation of the conductor (a separate UID, read-only bind
  mounts, or a namespace sandbox). This plan enforces R10, R12 and R24 with
  harness permission rules plus a workspace check. A follow-up must close
  the residual risks listed under Risks.
- Codex resume in chat mode, after a live verification.
- The O(n²) cost of `ConductorStore::append_chat` (each append reads and
  parses the whole chat). Operation records make chats longer, so this is
  worth fixing soon, but it is not required for correctness.
- A task-scoped CLI over the same socket, for harnesses without MCP.

---

## Context & Research

### Relevant Code and Patterns

- **Conductor chat path:**
  - TUI: `src/tui/task_app/tabs/conductor.rs`
  - CLI: `src/cli/remote.rs`
  - Wire: `OperatorCommand::ConductorChat` in
    `crates/narsor-protocol/src/controller/task/input.rs`
  - Control plane: `crates/narsor-engine/src/controller_protocol/service/operator/commands.rs`
  - Runner: `crates/narsor-runner/src/runner/commands.rs`,
    `crates/narsor-runner/src/runner/conductor.rs` (`Session::conductor_chat`,
    `ConductorHost::assemble`)
  - Actor: `crates/narsor-exec/src/conductor/actor.rs` (`post_chat`, `serve`,
    `finish`, `keep_thread_session`)
  - Harness call: `crates/narsor-exec/src/conductor/invoke.rs`
    (`HarnessInvoker::invoke_once`, `RESUMABLE_HARNESSES`, `ConductorAccess`,
    `thread_without`, `written_since_last_answer`)
- **Prompt and snapshot:** `crates/narsor-exec/src/conductor/prompt.rs`
  (`conductor_prompt_for`, `answer_schema`) and
  `crates/narsor-exec/src/conductor/snapshot.rs` (copies of the context
  files). The golden fixtures are in `tests/fixtures/conductor/*.txt`.
- **Answer parsing and proposals:**
  - `crates/narsor-exec/src/conductor/response.rs`
  - `crates/narsor-exec/src/conductor/chat.rs` (`chat_answer`)
  - `crates/narsor-exec/src/conductor/proposal.rs`
  - `crates/narsor-exec/src/conductor/view.rs`
  - Attention: `crates/narsor-runner/src/runner/snapshot.rs`
    (`conductor_attention`)
- **Chat store:** `crates/narsor-exec/src/conductor/store.rs` (`chat.jsonl`,
  `threads.json`, `state.json`, `title.json`, `annotations/`).
  `ChatEntryKindDto` is in `crates/narsor-protocol/src/api.rs`. It has no
  `#[serde(other)]` today.
- **Storage layout:**
  - `crates/narsor-store/src/paths.rs` (`StatePaths`)
  - `crates/narsor-runner/src/runner/storage.rs` (`TaskStorage`,
    `foreign_entries`, `prepare`, `lock_for_reading`)
  - `crates/narsor-runner/src/runner/reader.rs` (the read-only reader)
- **Step profile:**
  - `crates/narsor-store/src/step_profile.rs`
  - `crates/narsor-exec/src/engine/step_profile.rs` (`resolve`,
    `effective_ceiling`)
  - `crates/narsor-exec/src/engine/actions/profile/entries.rs`
    (`check_profile`, `checked_entry`)
  - `crates/narsor-exec/src/engine/actions/profile/candidates.rs`
    (`profile_candidates`)
  - `crates/narsor-exec/src/engine/runner/step/completion.rs`
    (`store_step_profile`, which replaces the whole file)
  - `crates/narsor-exec/src/engine/runner/step/harness_attempt.rs`
    (`apply_step_profile`, which reads the file at every attempt)
- **Variables:**
  - `crates/narsor-model/src/domain/context.rs`
  - `crates/narsor-model/src/domain/workflow_definition.rs`
    (`State::variable`, `is_local_variable`)
  - `crates/narsor-model/src/workflow/validator.rs` (`rejected_value`)
  - Precedent event: `EventData::VariableSetByWorkflow`
- **Claims and concurrency:**
  `crates/narsor-exec/src/engine/runner/lifecycle/claim.rs` (`begin_run`,
  `claim_active_run`). The active pass keeps the whole `WorkflowExecution`
  in memory and saves it whole.
- **Runner in-memory state:**
  - `Session` in `crates/narsor-runner/src/runner/mod.rs`
  - `crates/narsor-runner/src/runner/snapshot.rs` (`build`,
    `reported_usage_wait`)
  - `Engine::pause_requests` in
    `crates/narsor-exec/src/engine/runner/lifecycle/pause.rs`
  - `EventData::AgentSessionStarted` (model and effort of an attempt)
- **Harness adapters:** `crates/narsor-exec/src/engine/actions/harness/`
  (`claude_code.rs`, `codex.rs`, `cli.rs` with the stdin path,
  `request.rs` with `AgentRequest`).
- **Git:**
  - `crates/narsor-exec/src/workspace/provisioner.rs` (`clone_pinned_commit`,
    `GitAccess`)
  - `USER_GIT_ACCESS_ENVS` in `narsor_shared::git`
  - `RepositoryEntry::named_ref`
- **Tests:**
  - `tests/integration/conductor_chat.rs` and
    `tests/integration/conductor_invoke.rs` (with
    `tests/fixtures/harness/fake_harness.sh`)
  - `crates/narsor-runner/src/runner/session_tests.rs`
  - `tests/integration/step_profile_flow.rs`,
    `tests/integration/profile_step_flow.rs`, `tests/integration/persistence.rs`

### Institutional Learnings

- `docs/solutions/design-patterns/output-contract-once-per-session-runtime-marker-2026-11-12.md`:
  use a runtime-only (`#[serde(skip)]`) marker that is set only on the chat
  resume branch. Do not put the logic in the shared `continue_session`.
- `docs/solutions/runtime-errors/long-agent-prompt-must-go-on-stdin-not-argv-2026-11-24.md`:
  the opening prompt must go through `cli::run`.
- `docs/solutions/architecture-patterns/step-profile-tiers-decide-once-validate-at-load-2026-11-11.md`:
  - Reuse `resolve` and the entry check.
  - Write the whole file atomically.
- `docs/solutions/logic-errors/queued-step-move-must-run-before-launch-pass-and-store-with-its-note-2026-11-25.md`:
  - Validate before the first write.
  - Save the change and its event as one unit.
  - Settle queued changes before the first pass.
  - Test the stop-and-relaunch path.
- `docs/solutions/design-patterns/offer-and-consumer-must-share-one-predicate-comment-after-loss-2026-11-22.md`:
  - The runner validates against live state.
  - A refusal goes back to the conductor and never blocks the task.
- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`:
  - Classify the changed wire and stored types.
  - Old chats with proposals must still load.
  - Add update-order notes.
  - Run the web UI node tests.
- `docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md`
  and `docs/residual-review-findings/feat-remote-backends-review-needed.md`:
  - Git runs with https only and no redirects.
  - No user git configuration is used.
  - No credential persists in `.git/config`.
  - A security review is mandatory.
- `docs/follow-ups/2026-10-18-odroczone-uprawnienia-harnessu-pozostale-prace.md`:
  - Claude `deny` rules do not cover MCP servers or hooks.
  - Only the runner can authorize an operation.
- `docs/follow-ups/2026-11-15-narsor-engine-split-follow-ups.md`:
  - The Copilot sandbox setting is discarded.
  - Do not add a third copy of the runner-snapshot mirror.
- `docs/solutions/logic-errors/usage-limit-stop-in-engine-reprompt-must-park-not-fail-2026-11-28.md`:
  every new agent-call path needs its own usage-limit branch.
- `docs/solutions/security-issues/untrusted-agent-text-unclosed-brace-scan-quadratic-2026-10-18.md`:
  the plain-text answer is untrusted text. Strip control characters before
  display.
- `docs/solutions/conventions/test-network-features-through-trait-seams-not-tcp-servers-2026-10-31.md`
  and `docs/solutions/conventions/single-integration-test-crate-and-lean-target-2026-11-01.md`:
  - Test the socket and git remote paths through trait seams.
  - Integration tests go in `tests/integration/`.
- `docs/solutions/runtime-errors/agent-step-hangs-on-orphaned-background-process-2026-10-26.md`:
  - Git subprocesses run under the process-group kill guard.
  - The MCP helper runs under the same guard.

### External References

- Claude Code CLI: `--mcp-config`, `--strict-mcp-config`, `--allowedTools` /
  `--disallowedTools` with path rules, `--permission-mode acceptEdits`.
- Codex CLI: `mcp_servers` configuration (via `-c`) and `--sandbox
  workspace-write`.
- MCP specification (stdio transport): `initialize`, `tools/list`,
  `tools/call`.

---

## Key Technical Decisions

- **Chat mode is a branch of `ReplyToChat`, not a new purpose.**
  `HarnessInvoker` routes `ReplyToChat` to a new chat-mode invocation. All
  other purposes keep today's prompt, schema and parsing (R25). For chat
  mode, the code does not call `ConductorResponse::read` or the proposal
  parsing in `chat_answer`.
- **Operations through MCP, authorized by the runner.**
  - A new subcommand of `narsor-runner` (working name `conductor-tools`) is
    a stdio MCP server that passes each call on.
  - The runner listens on a Unix socket in the internal part. The socket
    file has mode 0600.
  - Each chat turn gets a new random token. The runner accepts the token
    only while that turn runs, and only for its own task.
  - The token goes to the helper through the MCP configuration, not into
    the conductor's environment.
  - The runner checks every call against live state.
  - The MCP helper takes no decisions, because harness `deny` rules do not
    cover MCP servers.
  - A task-scoped CLI was considered. It would need a wider Bash
    allow-list, and the token would be in the conductor's environment.
- **Operation set:**
  - `task_status`
  - `set_step_profile`
  - `set_variables`
  - `repo_clone`
  - `repo_push_branch`
  - `repo_open_merge_request`

  Nothing else (R19). The repository operations do not change the task.
- **Repository work is done by the runner, not by the conductor.**
  - The conductor only edits and commits inside its own clone.
  - The runner clones, and it pushes with its own git access.
  - The runner never runs git with the conductor's repository
    configuration or hooks. It fetches the conductor's commit into a bare
    repository that narsor controls, in the internal part. It then pushes
    from there to the URL that the workspace definition gives. This way a
    `.git/config` or a hook written by the conductor (`insteadOf`,
    `credential.helper`, `core.sshCommand`, `pre-push`) never runs with the
    runner's credentials.
  - The push targets `refs/heads/<new>` with a lease that expects the ref
    to be absent. The remote refuses the push atomically if the branch
    already exists (R22, AE6).
- **Storage split: the execution directory becomes the readable part.**
  - The following move out of `executions/{id}/` into the internal
    `narsor/` area:
    - the conductor's bookkeeping (`conductor/state.json`, `title.json`,
      `annotations/`)
    - the checkpoints (`checkpoint.*`)
  - The chat history (`conductor/chat.jsonl`, `threads.json`) stays
    readable (R6).
  - A new `runner-state.json` goes into the execution directory (R11).
  - `materials/` and `outbox/` are also readable.
  - At start-up, the runner moves the files of existing tasks before it
    restores the conductor. The move is idempotent.
  - The read-only reader falls back to the old paths (R13).
  - Archives need no migration, because archiving deletes the storage.
- **The conductor's own directory is per task, not per thread:**
  `{storage}/conductor-work/`.
  - Claude ties a session to its working directory, and a directory that
    does not change across turns meets that.
  - Clones are kept between threads.
  - It is a new top-level entry, so it must be added to
    `TaskStorage::foreign_entries` and `prepare`.
- **Isolation by harness permission rules plus a workspace check.**
  - **claude-code:**
    - `acceptEdits` mode, with the working directory set to the
      conductor's own directory.
    - `--add-dir` for the readable part and for the repositories.
    - `--disallowedTools` with `Edit`/`Write` path rules on those
      directories, and `Read` rules on the internal part and the private
      home.
    - An allow-list: `Read`, `Glob`, `Grep`, `Edit`, `Write`,
      `Bash(git:*)` and `mcp__narsor__*`.
    - `--strict-mcp-config`, so that no MCP server of the user loads.
  - **codex:** `--sandbox workspace-write` with the conductor's directory
    as the working directory. The sandbox limits writes and keeps the
    network off, and the MCP server is configured through `-c`.
  - **Workspace check:** before and after each turn, the runner records
    `HEAD`, the refs and the status hash of each workspace repository. A
    difference that no agent pass can explain gives a `Notice` entry in
    the chat. The check runs only when no pass ran during the turn. Otherwise
    the result could be a false alarm, so the check is skipped and the
    skip is logged.
  - The residual risks are listed under Risks. OS-level isolation is
    deferred.
- **Step-profile merge rule.**
  - A conductor entry is stored with `profiled_by: conductor`.
  - When a `profile` step writes its result, it keeps the conductor
    entries for steps that its own result does not name.
  - For a step that it does name, the `profile` step is newer, so it wins.
  - Both writers go through one per-execution lock around read, merge and
    write.
  - The validation reuses `profile_candidates`, `checked_entry` and
    `resolve`. The clamp to the ceiling is reported in the result and in
    the event (AE3).
  - When the workflow has no ceiling, the step's default acts as the
    ceiling, so a request above the default is clamped. The result says
    so.
- **Variable changes.**
  - Only global variables that some state of the workflow declares (any
    `source`) are accepted.
  - Each value is checked with `rejected_value`. Undeclared and local
    variables are refused.
  - When no pass is active, the change is applied at once under a run
    claim: load, update, one save, event.
  - When a pass is active, the change goes to a persisted pending-edits
    file in the internal part. The pass merges the file at its next step
    boundary, before the next state reads the context. Start-up settles the
    file before the first pass.
  - The result tells the conductor whether the change was "applied" or
    "queued until the current step ends".
- **Events and chat records.**
  - Two new `EventData` variants: a step-profile change (from, to,
    requested, clamped) and a variable change by the conductor (from, to).
  - Two new chat entry kinds:
    - `Operation`: one record per executed or refused operation (R18).
    - `Notice`: for example "a new session started" (R3), "harness
      unsupported", "workspace changed".
  - `ChatEntryKind` and `ChatEntryKindDto` get an `#[serde(other)]` unknown
    variant.
- **The runner-state file is a projection of the same data as the
  snapshot.**
  - A new `RunnerState` struct is built from the `Session` fields at the
    existing `dirty`/report points:
    - whether a pass is active
    - whether a pause was requested
    - the harness, and whether it is unavailable
    - the model and effort of the current attempt (from
      `AgentSessionStarted`)
    - the usage-limit wait
    - the directive and the starting/problem state
  - The file is written atomically, and only when its content changed.
  - The `task_status` operation returns the same struct live. It is not a
    third mirror of `RunnerSnapshot`: the snapshot builder reads from it
    where the fields overlap.
- **Resume and a new session.**
  - On resume, the request carries only the operator's text. A
    runtime-only marker suppresses the opening prompt and the context
    files. There is no chat delta (`written_since_last_answer` is not used
    in chat mode).
  - If the resume fails (`SessionRefused`) or the harness cannot resume,
    narsor starts a new session with a fresh opening prompt. The prompt
    names the chat history file, and a `Notice` entry is written (R3).
  - A usage-limit stop gives an error entry. The session id is kept for a
    later resume.

---

## Open Questions

### Resolved During Planning

- How operations are called: MCP over a Unix socket to the runner,
  confirmed by the operator.
- The permission setup: see Key Technical Decisions.
- The storage layout and the migration: see Key Technical Decisions.
- Which variables can be set: declared global variables, with a type check.
- Push credentials:
  - The push uses the runner's existing git access, the same one that
    clones the workspace. In local host mode this is the user's git
    configuration. In pinned mode it is the pinned token, if that token
    can write.
  - The MR/PR uses a `GH_TOKEN`/`GITLAB_TOKEN` env secret declared for the
    task.
  - If the push fails with an authentication error, or the token is
    missing, the result is "not pushed", and the commit stays in the
    conductor's clone (R23, AE7).
- Which harnesses get chat mode: claude-code (resume) and codex (a new
  session at every message). The others are refused. Confirmed by the
  operator.

### Deferred to Implementation

- An MCP library (`rmcp`) or a minimal hand-written JSON-RPC (`initialize`,
  `tools/list`, `tools/call`). Choose after checking `rmcp` against the
  workspace's tokio and serde versions.
- The socket path length limit (108 bytes). If the storage path is too
  long, use a short path under the runtime directory or an abstract socket.
  Decide when the real path lengths are known.
- Whether a codex sandbox blocks the MCP helper's socket connection. Verify
  on a live run, because MCP servers normally run outside the sandbox.
- The exact hook where the pass merges pending variable edits. It must come
  after the step's own save and before the next state reads the context.
- How `ConductorActor::append_chat` is called from the operation handler
  while the actor serves the same chat turn. Avoid a deadlock on the actor
  queue, for example with a direct, locked store append.
- How the MR/PR provider is detected (from the registry's metadata or the
  remote host), and REST API or `gh`/`glab`. The current lean is REST
  through the runner's HTTP client, because pods may not have `gh` or
  `glab`.
- The chat-mode timeout. Clone and push may need more than 15 minutes.
  Keep the setting configurable.

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for review, not implementation specification. The implementing agent should treat it as context, not code to reproduce.*

```mermaid
sequenceDiagram
    participant Op as Operator (TUI/CLI)
    participant CP as Control plane
    participant R as Runner Session
    participant A as Conductor actor
    participant H as Harness (claude/codex)
    participant M as MCP helper (narsor-runner conductor-tools)

    Op->>CP: ConductorChat(text, thread)
    CP->>R: command on poll
    R->>A: post_chat
    A->>R: issue turn token (socket accepts it)
    alt thread has live session
        A->>H: resume(session, text only)
    else first message / resume refused
        A->>H: opening prompt + text (stdin), Notice if new session
    end
    H->>M: tools/call set_step_profile
    M->>R: socket request (token, op)
    R->>R: validate vs live task, apply or queue, event, Operation chat entry
    R-->>M: result (applied / queued / refused + reason)
    M-->>H: tool result
    H-->>A: plain-text answer, session id
    A->>R: revoke token, workspace check
    A->>Op: chat entry (via read relay)
```

Storage after the split (directional):

```
{storage}/
  state/executions/{id}/      # readable part (R10)
    state.json, context.json, definition.yaml, events/, conversations/,
    step-profile.json, timeline.json, pending_input.json, artifacts/,
    step-replies/, runner-state.json (new), conductor/chat.jsonl, conductor/threads.json
  materials/, outbox/         # readable
  workspace/<repo>/           # readable, never written by the conductor
  conductor-work/             # the conductor's own writable directory (new)
  home/                       # private HOME, internal
  narsor/                     # internal: runner bookkeeping, socket, pending edits,
    conductor/{id}/           #   conductor state/title/annotations (moved)
    checkpoints/{id}/         #   checkpoints (moved)
    push-mirrors/<repo>.git   #   bare repo used for pushes (new)
```

---

## Implementation Units

```mermaid
graph TD
    U1[U1 Storage split] --> U2[U2 Runner-state file]
    U1 --> U3[U3 Task edits]
    U2 --> U4[U4 Operation endpoint]
    U3 --> U4
    U4 --> U5[U5 MCP helper]
    U1 --> U6[U6 Repository operations]
    U4 --> U6
    U5 --> U7[U7 Chat-mode invocation]
    U6 --> U7
    U7 --> U8[U8 Clients and wire]
    U8 --> U9[U9 Docs]
```

### U1. Split task storage into a readable part and an internal part

**Goal:** The execution directory holds only files the conductor may read.
The internal files move to the internal area, and existing tasks keep
working.

**Requirements:** R10, R12, R13

**Dependencies:** None

**Files:**
- Modify: `crates/narsor-store/src/paths.rs` (new paths for checkpoints and conductor bookkeeping; readable-part listing)
- Modify: `crates/narsor-runner/src/runner/storage.rs` (`conductor-work/` top-level entry, `foreign_entries`, `prepare`, start-up move)
- Modify: `crates/narsor-exec/src/conductor/store.rs` (state/title/annotations under the internal root; chat and threads stay)
- Modify: the checkpoint code that builds `checkpoint.*` paths (find it through `StatePaths`)
- Modify: `crates/narsor-runner/src/runner/reader.rs` (fallback to the old paths on a read-only mount)
- Test: `tests/integration/state_ownership.rs`, `tests/integration/persistence.rs`, unit tests in `storage.rs`

**Approach:**
- Add one function, `readable_paths(execution)`, that lists the readable
  directories (execution directory, `materials/`, `outbox/`). The opening
  prompt and the harness permissions both use it.
- The start-up move runs in `TaskStorage` initialization, before
  `ConductorRegistry::restore_at_startup` and before any pass. It is
  idempotent: move only when the old path exists and the new one does not.
- On a read-only mount, do not move. Read from the old path when the new
  path is missing.

**Patterns to follow:** "missing = empty" reads in `ConductorStore`. The
`foreign_entries` handling in `storage.rs`.

**Test scenarios:**
- Happy path: a new task creates `conductor-work/`. Its conductor state and
  checkpoints are written under `narsor/`, and the execution directory has
  no `checkpoint.*` and no `conductor/state.json`.
- Edge case: storage with the old layout (conductor state, annotations and
  checkpoints in the execution directory). After runner start-up the files
  are in the new places, the conductor restores its pending work, and a
  checkpoint restore still works.
- Edge case: a start-up that stops halfway through the move (one file
  moved) completes the move at the next start-up.
- Edge case: the read-only reader on old-layout storage serves the
  conductor view and chat correctly.

**Verification:** Old and new storages both run and both read. The
execution directory contains only readable files.

### U2. Runner-state file and status struct

**Goal:** The runner's in-memory state is written to a readable file and is
available as a live struct.

**Requirements:** R7, R11, R17 (data source)

**Dependencies:** U1

**Files:**
- Create: `crates/narsor-runner/src/runner/runner_state.rs` (the `RunnerState` struct, building it from `Session`, an atomic write when it changed)
- Modify: `crates/narsor-runner/src/runner/mod.rs` (track the model and effort of the current attempt from `AgentSessionStarted`; write at the `dirty`/report points)
- Modify: `crates/narsor-exec/src/engine/runner/lifecycle/pause.rs` (a read-only getter for a requested pause)
- Modify: `crates/narsor-runner/src/runner/snapshot.rs` (read the overlapping fields from `RunnerState`)
- Test: `crates/narsor-runner/src/runner/session_tests.rs`

**Approach:**
- The struct is versioned, and a reader accepts unknown fields.
- The struct includes starting/problem states. The current attempt's
  model and effort are cleared when the attempt ends.
- Write latest-value only, with one writer (the `Session` drive loop).

**Patterns to follow:** `latest-value-reports-coalesce-per-key` learning. The
atomic JSON writes in `narsor-store`.

**Test scenarios:**
- Happy path: an attempt starts with model `large`/effort `high`, and the
  file shows the pass as active with that model and effort. When the
  attempt ends, the file shows no active pass and no attempt model.
- Happy path: a pause request while a pass runs shows "pause requested"
  until the pass stops.
- Edge case: a usage-limit wait shows the wait and its end time.
- Edge case: during runner start-up, the file shows the starting state
  and no stale attempt data.

**Verification:** The file follows the runner's state during a session
test. The snapshot sent to the control plane does not change.

### U3. Task edits: step profile and variables

**Goal:** Engine-level operations that validate and apply a step-profile
change and a variable change, with events. They are safe while a pass
runs.

**Requirements:** R15, R16, R18, AE3

**Dependencies:** U1

**Files:**
- Create: `crates/narsor-exec/src/engine/runner/task_edits.rs` (or a similar module: `set_step_profile`, `set_variables`, pending-edits merge)
- Modify: `crates/narsor-exec/src/engine/runner/step/completion.rs` (`store_step_profile` keeps conductor entries for steps it does not name; per-execution lock)
- Modify: `crates/narsor-store/src/step_profile.rs` (a constant for the `profiled_by: conductor` value; merge helper)
- Modify: `crates/narsor-store/src/execution_store.rs` (pending-edits file in the internal part)
- Modify: the transition/step-boundary save path in `crates/narsor-exec/src/engine/runner/transition/apply.rs` (merge pending variable edits)
- Modify: the start-work path (settle pending edits before `go_on`/`recover`)
- Modify: `crates/narsor-protocol/src/event.rs` (two new `EventData` variants)
- Test: `tests/integration/step_profile_flow.rs`, `tests/integration/profile_step_flow.rs`, new `tests/integration/task_edits.rs`

**Approach:**
- Every check that can refuse runs before the first write.
- Step profile:
  - Unknown step: refused.
  - Step that is not a profile candidate: refused.
  - Invalid tier or effort: refused.
  - Otherwise, a resolved entry with the clamp noted is written under the
    lock.
- Variables:
  - The values of one call are validated together. If any value is
    refused, none is written.
  - Without an active pass: apply under `begin_run`.
  - With an active pass: write the pending-edits file. The pass merges it
    at the step boundary, emits the event, and removes the file in the
    same save.
- The result type is `Applied { changes }`, `Queued { changes }` or
  `Refused { reason }`, with old and new values.

**Execution note:** Write the failing tests for the merge rule and for a
variable edit queued during a pass first. Both are the race-prone parts.

**Patterns to follow:** `queued-step-move` learning (one save per operation,
settle before the first pass). The proposal `carry_out` checks in
`crates/narsor-exec/src/conductor/proposal.rs`.

**Test scenarios:**
- Covers AE3. Workflow ceiling `medium`, an attempt of `review` running:
  set `review` to `large`. The running attempt keeps its model. The entry
  is stored as `medium` with a clamp note and requested `large`. The next
  `review` attempt runs at `medium`. The event shows from, to, requested
  and clamped.
- Error path: an unknown step, an invalid tier `huge` or an invalid effort
  is refused with a reason, and the file does not change.
- Integration: a conductor entry for `review`, then a `profile` step that
  names only `implement`. The `review` entry stays. A later `profile` step
  that names `review` replaces it.
- Happy path: set a declared global string variable with no active pass.
  `context.json` changes at once, and one event shows the old and new
  values.
- Integration: set a variable while a pass runs. The result is "queued".
  The running step does not see it, the next state reads the new value,
  and the event is recorded at the boundary.
- Error path: an undeclared variable, a local variable, a value outside
  the `select` options, or a wrong type. The whole call is refused and
  nothing is written.
- Edge case: a queued edit, then a runner stop and restart. The edit is
  applied before the first pass after the restart.

**Verification:** Both edits survive concurrent passes and restarts. No
write is lost, and `profile` steps keep their current semantics for the
steps they name.

### U4. Operation endpoint in the runner

**Goal:** A Unix socket in the runner that accepts the six operations for
the chat turn currently running. It dispatches them and records each one.

**Requirements:** R14, R17, R18, R19, AE4, AE5

**Dependencies:** U2, U3

**Files:**
- Create: `crates/narsor-runner/src/runner/operations.rs` (socket listener, token check, dispatch into the `Session` drive loop through a channel, replies)
- Create: `crates/narsor-protocol/src/conductor_ops.rs` (or a module in an existing protocol file: the request and result types shared by the runner and the helper)
- Modify: `crates/narsor-runner/src/runner/mod.rs` (start the listener, handle operation messages in the drive loop)
- Modify: `crates/narsor-exec/src/conductor/store.rs` and `chat.rs` (`ChatEntryKind::Operation` and `Notice`; `#[serde(other)]`)
- Test: `crates/narsor-runner/src/runner/session_tests.rs`, unit tests for token scope

**Approach:**
- The socket lives in `narsor/` with mode 0600.
- A per-turn token is issued by the actor when a chat turn starts and is
  revoked when the turn ends. A request with an unknown or revoked token
  is refused without a chat record.
- Operations run in the drive loop, so they see the live state. Repository
  operations, which take long, run in a spawned task under the process
  guard and reply when done.
- Every executed or refused task edit writes an `Operation` chat entry in
  the turn's thread, with what changed (from, to).
- There is no handler for transitions or any other change (R19). An
  unknown operation is refused.

**Patterns to follow:** `Session::carry_out`/`settle_command` dispatch. The
trait-seam convention for the transport (the dispatch logic is tested
without a socket).

**Test scenarios:**
- Covers AE4. The session is opened in state `plan`, and the task then
  moves to `implement`. `task_status` returns `implement` and the current
  runner state.
- Happy path: `set_variables` during a turn gives the result, one
  `Operation` entry in the right thread and one event.
- Error path: a request with a token from a finished turn, or with no
  token, is refused, and nothing changes.
- Covers AE5 (runner side). An operation named like a transition is
  refused as unknown, and the task does not change.
- Edge case: two operations in one turn are applied in order. Each one
  gets its own record.

**Verification:** Operations work only during a chat turn of their own
task. Every change is visible in events and in the chat.

### U5. MCP helper subcommand

**Goal:** A `narsor-runner conductor-tools` stdio MCP server that exposes
the six operations as tools and passes each call to the socket.

**Requirements:** R14

**Dependencies:** U4

**Files:**
- Create: `crates/narsor-runner/src/conductor_tools.rs` (MCP stdio loop, tool schemas, socket client)
- Modify: `crates/narsor-runner/src/main.rs` (subcommand)
- Modify: `crates/narsor-runner/Cargo.toml` (an MCP crate, if one is chosen)
- Test: unit tests in `conductor_tools.rs`; `tests/integration/conductor_tools.rs` (spawns the binary with a fake socket peer)

**Approach:**
- Tool descriptions state the timing rules: a change applies from the
  next attempt, a variable change is queued while a step runs, and
  repository rules apply.
- The socket path and token come from the environment that the MCP
  configuration sets.
- A refused result comes back as a normal tool result with the reason. A
  broken socket comes back as a tool error with clear text.

**Patterns to follow:** Binaries sit next to each other
(`docs/dev/building-and-testing.md`), so the runner finds its own path to
reference in the MCP configuration.

**Test scenarios:**
- Happy path: `initialize` → `tools/list` returns six tools with input
  schemas. `tools/call set_step_profile` goes to the socket and returns
  the result text.
- Error path: when the socket is missing, the call returns an error
  result, and the helper does not crash.
- Edge case: invalid arguments (a missing step name) are refused before
  the socket is called.

**Verification:** A real `claude --mcp-config` session can list and call
the tools (manual smoke test, see Documentation / Operational Notes).

### U6. Repository operations

**Goal:** `repo_clone`, `repo_push_branch` and `repo_open_merge_request`,
run by the runner with its own git access. Pushes create only new
branches.

**Requirements:** R20, R21, R22, R23, R24, AE6, AE7

**Dependencies:** U1, U4

**Files:**
- Create: `crates/narsor-exec/src/workspace/conductor_repos.rs` (clone, push through the bare mirror, MR/PR client)
- Modify: `crates/narsor-exec/src/workspace/provisioner.rs` (share the `GitAccess` command builder and the credential helper)
- Modify: `crates/narsor-runner/src/runner/operations.rs` (dispatch)
- Test: `tests/integration/conductor_repos.rs` (local bare repositories as remotes; the MR/PR client behind a trait with a fake)

**Approach:**
- **Clone:**
  - The source is the workspace repository's remote URL. The target is
    `conductor-work/<repo>[-<suffix>]`.
  - The base branch is the remote's default branch (remote `HEAD` through
    the `named_ref` rule), or the branch the operator names.
  - Use `--reference <workspace repo> --dissociate` to save time. The
    agents' `.git` is only read.
  - The resulting `.git/config` holds no credentials.
  - An existing target directory is refused, with a hint to use it or
    give a new name.
- **Push:**
  - Validate the branch name. Refuse the remote's default branch and the
    task's branch by name.
  - Fetch the clone's `HEAD` into `narsor/push-mirrors/<repo>.git`.
    Narsor's own configuration is used, and the clone's hooks and
    configuration are not.
  - Push from the mirror to the workspace URL as `refs/heads/<branch>`,
    with a lease that expects the ref to be absent.
  - If the remote refuses because the ref exists, the result is "refused,
    branch exists".
  - If authentication fails or no credential exists, the result is "not
    pushed (no credentials)", and the commit stays local.
- **MR/PR:**
  - Detect the provider. Use the declared `GH_TOKEN`/`GITLAB_TOKEN`
    secret, and target the default branch.
  - Without a token, the result is "not opened".
- Every git subprocess runs with `GIT_TERMINAL_PROMPT=0`, https only, no
  redirects, and under the process guard.

**Execution note:** Security-sensitive. Ask for a security review of this
unit's design and code before release.

**Patterns to follow:** `clone_pinned_commit` and the `GitAccess`
environment scrubbing. The `untrusted-control-plane` learning.

**Test scenarios:**
- Happy path: clone without a named branch. The clone is at the remote's
  default branch (also when it is not `main`), and the workspace repo's
  refs and objects do not change.
- Happy path: commit in the clone, then push `docs/follow-up`. The branch
  exists on the remote, and the workspace repository has no new ref.
- Covers AE6. A push to `main`, to the task's branch, or to an existing
  branch on the remote is refused, and the remote ref does not change.
- Covers AE7. The remote requires credentials and none are available. The
  result is "not pushed", and the commit stays in the clone.
- Error path: a clone whose `.git/config` has a `url.insteadOf` and a
  `pre-push` hook written in it. The push still goes to the workspace URL,
  and the hook does not run.
- Happy path (fake provider): open an MR for a pushed branch. The request
  has the branch, the target default branch and the title. Without a token
  the result is "not opened".

**Verification:** The repository rules hold, enforced by the runner, and
the agents' repositories show no trace.

### U7. Chat-mode invocation

**Goal:** `ReplyToChat` runs as an interactive session: an opening prompt
on the first message, only the text on resume, plain-text answers, chat-mode
permissions and a refusal on unsupported harnesses.

**Requirements:** R1–R10, R12, R19, R24, R25, AE1, AE2, AE5

**Dependencies:** U1, U2, U5, U6

**Files:**
- Create: `crates/narsor-exec/src/conductor/chat_mode.rs` (the opening prompt, the request for a first message and for a resume, the harness support check)
- Modify: `crates/narsor-exec/src/conductor/invoke.rs` (route `ReplyToChat` to chat mode; keep the others; R3 new session with a `Notice`; per-turn token)
- Modify: `crates/narsor-exec/src/conductor/actor.rs` (turn token lifecycle; workspace check; no proposals for chat; the usage-limit branch)
- Modify: `crates/narsor-exec/src/conductor/chat.rs` (plain-text answer path)
- Modify: `crates/narsor-exec/src/engine/actions/harness/request.rs` (fields for MCP configuration, plain-text answer shape, `disallowed`/path rules, extra env for the MCP helper only)
- Modify: `crates/narsor-exec/src/engine/actions/harness/claude_code.rs` and `codex.rs` (map the new fields)
- Modify: `crates/narsor-runner/src/runner/conductor.rs` (`ConductorHost::assemble`: conductor work directory, readable paths, socket, helper path)
- Create: `tests/fixtures/conductor/chat_opening_prompt.txt` (golden)
- Test: `tests/integration/conductor_chat.rs`, `tests/integration/conductor_invoke.rs`

**Approach:**
- **Opening prompt**, in order:
  - The role and rules (R5). The prompt says that the conductor changes
    the task only through the tools and writes only in its own directory.
    For R19 it says which actions belong to the operator, and where the
    operator does them in the TUI.
  - The file map: one line per kind of information (R6), built from
    `readable_paths` and the known file names.
  - The `RunnerState` at the start of the session. The prompt says that
    this is a picture from the start, and that the conductor must call
    `task_status` before it changes anything (R7).
  - The workspace repositories with their paths and descriptions (R9).
  - The tools.
  - The operator's message.
  - No step details (R8).
- **Resume:** the prompt is only the operator's text. A runtime-only
  marker suppresses the opening prompt and the context files.
  `written_since_last_answer` is not used (R2).
- **New session (R3):** when the resume is refused or the harness cannot
  resume, send the full opening prompt. It names the chat history file
  for the thread. A `Notice` entry "new session started" goes before the
  answer.
- **Answer:** no `--json-schema`. The plain text is stored as a `Message`
  entry, with control characters stripped. There is no proposal parsing.
- **Permissions:** as in Key Technical Decisions. The internal part and
  `home/` are never passed as added directories.
- **Unsupported harness** (opencode, Copilot): a `Notice` that says the
  chat needs claude-code or codex. No invocation runs.
- **Workspace check:** around the turn, as decided above.
- **Usage limit:** an error entry. The thread's session id is kept.

**Execution note:** Start with the AE1 integration test, using the fake
harness and recording stdin and args.

**Patterns to follow:** The `skip_output_contract` runtime marker. The
`cli::run` stdin path. The golden prompt fixtures. `ScriptedConductor` and
`fake_harness.sh`.

**Test scenarios:**
- Covers AE1. The second message in a thread with a session. The
  harness gets `--resume <id>` and stdin/prompt equal to the operator's
  text exactly. No context directory is written, and no snapshot is
  built.
- Covers AE2. The fake harness answers "No conversation found" on resume.
  A new session starts with the opening prompt, which names the chat
  history file, and the chat shows the `Notice` before the answer.
- Happy path: the first message. The opening prompt matches the golden
  fixture: role, file map, runner state, all repositories with
  descriptions, no step definition and no last agent answer. The args
  have `acceptEdits`, the conductor work directory as cwd, `--add-dir`
  for the readable paths and repositories, the deny rules,
  `--strict-mcp-config` and `--mcp-config`. They have no `--json-schema`.
- Happy path (codex): the first message uses `--sandbox workspace-write`
  with the conductor work directory and the MCP server `-c` options. The
  second message starts a new session with a `Notice`.
- Edge case: on an opencode harness, a chat message gives a `Notice`
  refusal, and no harness runs.
- Edge case: the answer contains ANSI escape sequences. The stored entry
  has no control characters.
- Error path: a usage-limit stop during a turn gives an error entry, and
  the thread keeps its session id. The next message resumes.
- Integration: the workspace check. A fake turn that changes a workspace
  repository's `HEAD` while no pass runs gives a "workspace changed"
  `Notice`.
- Regression (R25): rescue, a `decision` step with `by: conductor`, a gate
  summary and a failure diagnosis still get today's prompt, schema and
  JSON parsing (the existing golden fixtures do not change).

**Verification:** A multi-message chat on the fake harness sends the full
prompt once. Every automatic purpose behaves exactly as before.

### U8. Clients and wire: chat entries, attention, TUI, CLI, web

**Goal:** The new entry kinds are shown. Chat proposals are gone from the
UIs, while failure proposals and old stored chats still work.

**Requirements:** R3, R4, R13, R18

**Dependencies:** U7

**Files:**
- Modify: `crates/narsor-protocol/src/api.rs` (`ChatEntryKindDto::{Operation, Notice}` and `#[serde(other)] Unknown`)
- Modify: `crates/narsor-exec/src/api/dto.rs`, `crates/narsor-exec/src/conductor/view.rs` (only chat proposals from failure diagnosis count as pending)
- Modify: `crates/narsor-runner/src/runner/snapshot.rs` (`conductor_attention` unchanged for failure proposals)
- Modify: `src/tui/chat.rs`, `src/tui/task_app/tabs/conductor.rs` (render `Operation` and `Notice`; old `Proposal` entries rendered as history only)
- Modify: `src/cli/task_text.rs` (text rendering)
- Modify: `crates/narsor-web/ui/js/ui/tabs/conductor.js` (render the new kinds)
- Test: `tests/integration/tui_conversation.rs`, `tests/integration/conductor_store.rs`, `crates/narsor-web/ui-tests/*.mjs`

**Approach:**
- Classify each changed type with the serde-removal convention. Add the
  update-order notes.
- An old chat that holds `Proposal` entries loads and renders. An open
  old chat proposal can still be confirmed or rejected through the
  existing path. No new one is created.

**Patterns to follow:** `removing-a-field-from-serde-wire-and-persisted-types`
convention. `#[serde(other)]` on wire enums (auto-resume learning).

**Test scenarios:**
- Happy path: a thread with an `Operation` entry ("review: tier medium →
  large (clamped to medium)") and a `Notice` renders in the TUI and in the
  CLI text.
- Edge case: a stored chat from before the change, with a `Proposal`
  entry, loads, renders, and its confirm still works.
- Edge case: a client that gets an unknown entry kind renders it as a
  generic entry and does not fail.

**Verification:** The TUI, the CLI and the web show the new entries. The
web UI node tests pass.

### U9. Documentation

**Goal:** Operators and developers know the new chat mode, its limits and
the update order.

**Requirements:** All (documentation)

**Dependencies:** U8

**Files:**
- Modify: `docs/dev/architecture.md`, `docs/dev/components.md` (operation socket, MCP helper, storage split)
- Modify: the user documentation of the conductor chat under `docs/user/`
- Modify: `docs/operations/updates.md` (update order; storage move at start-up; push and MR credentials)

**Approach:** Describe:
- the supported harnesses
- what the conductor can change
- the repository rules
- where push credentials come from
- the residual isolation risks

**Test expectation:** none -- documentation only.

**Verification:** The docs match the implemented behavior.

---

## System-Wide Impact

- **Interaction graph:**
  - The runner drive loop gets a new input source (operations).
  - The conductor actor issues and revokes turn tokens.
  - The step-completion and transition-apply paths gain a merge step.
  - The start-up path gains the storage move and the settling of pending
    edits.
- **Error propagation:**
  - A refused operation goes back to the conductor as a result. It never
    fails the task or the pass.
  - Socket or helper failures become tool errors in the conductor's turn.
- **State lifecycle risks:**
  - A stop in the middle of the storage move: the move is idempotent.
  - A queued variable edit across a restart: it is persisted and settled
    before the first pass.
  - Concurrent profile writers: one lock.
- **API surface parity:** The TUI, the CLI and the web UI all render the
  new entry kinds. The CLI `narsor task conductor` chat follows the same
  path.
- **Integration coverage:**
  - Variable queue across a live pass.
  - Profile merge across a later `profile` step.
  - Resume refusal fallback.
  - Push refusal on an existing ref against a real bare repository.
- **Unchanged invariants:**
  - The automatic conductor purposes (R25).
  - `DiagnoseFailure` proposals and the confirm/reject path.
  - The semantics of `profile` steps for the steps they name.
  - The control-plane chat entry point and the thread ids.

---

## Risks & Dependencies

| Risk | Mitigation |
|------|------------|
| With claude-code, `Bash(git:*)` can still write to a workspace (`git -C`) or read internal files (`git diff --no-index`). Claude path rules cannot stop this. | Workspace check around each turn when no pass runs. Internal files are not passed as added directories. Documented residual risk. OS-level isolation is follow-up work. Security review before release. |
| The conductor reads repository and agent text that can contain injected instructions. | Task changes are limited to two narrow, validated edits. Push and MR run in the runner and accept only new branches. The conductor holds no credentials. |
| The runner pushes from a clone that the conductor controls. | Push from a narsor-owned bare mirror after a fetch. The clone's configuration and hooks are not used. |
| A queued variable edit is lost or applied twice. | Persisted pending file, merged and removed in the same save at the step boundary. Restart test. |
| A later `profile` step wipes the conductor's change. | Merge rule plus test. |
| The socket path exceeds 108 bytes on deep storage paths. | Short-path fallback, decided at implementation. |
| Codex's sandbox blocks the MCP helper, or codex resume is untested. | Live verification. Codex runs a new session at every message until then. |
| Old clients fail on new chat entry kinds. | `#[serde(other)]` from now on. Update-order notes (ship server and clients together). |
| Long chats make the O(n²) `append_chat` slow. | Follow-up item. Acceptable for current chat sizes. |

---

## Documentation / Operational Notes

- Before release, run manual smoke tests on a host with a real login:
  - A `claude` chat session with `--resume`, a stdin prompt and
    `--mcp-config` (per the stdin learning).
  - A `codex` chat with the MCP server.
- Kubernetes: chat mode adds no rights to the Pod. Push works only when the
  pinned token can write or a token secret is mapped. Without it, R23
  applies.
- A security review of U6 and of the permission setup in U7 is mandatory.

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-03-interactive-conductor-chat-requirements.md](../brainstorms/2026-12-03-interactive-conductor-chat-requirements.md)
- Related plans:
  - `docs/plans/2026-11-24-001-refactor-unified-harness-run-and-conductor-context-files-plan.md`
  - `docs/plans/2026-11-28-1718-feat-multi-chat-conductor-plan.md`
- Related learnings: listed under Institutional Learnings.
