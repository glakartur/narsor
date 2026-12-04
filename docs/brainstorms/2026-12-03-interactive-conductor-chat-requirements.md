---
date: 2026-12-03
topic: interactive-conductor-chat
---

# Interactive conductor chat

## Summary

The conductor chat becomes a real conversation. A new session opens with one
prompt: a map of the task's files, the basic state of the task (including the
runner data that today lives only in memory) and every repository of the
workspace. Each later message of the session is only the operator's text. In
the conversation the conductor can immediately change a step's tier and
effort and the values of variables through safe narsor operations, and, when
asked, prepare changes in its own clone of a repository, push a new branch and
open an MR/PR.

---

## Problem Frame

The chat in the *Dyrygent* tab is today an advisory decision run, not a
conversation. Every operator message triggers a full invocation
(`ConductorPurpose::ReplyToChat`): narsor rebuilds the snapshot, re-renders
every context file and sends the whole prompt again, even when it resumes the
thread's harness session. The prompt carries the current state's definition
and a JSON answer contract with one allowed decision (`reply`) plus
proposals that the operator must confirm one by one.

What the conductor can see and do is narrow:

- It cannot read the execution's real files. It never gets access to the
  execution directory; it sees only copies rendered for each invocation.
- Data the runner keeps only in memory (whether an agent is running, the
  effective model of the current attempt, the live harness, usage-limit
  waits) is not shown at all.
- It cannot change the task. There is no operation to change a step's model
  or a variable — not for the operator either — and every other action goes
  through a proposal and a confirmation.
- It cannot write anything, so it cannot prepare follow-up documents and put
  them on a repository.

The result: the operator talks to a supervisor that answers in a fixed format,
works from a picture rebuilt at each message, and hands every change back.

---

## Actors

- A1. Operator: talks to the conductor in a chat thread in the TUI (or CLI)
  and asks it to explain, change or prepare things.
- A2. Conductor (chat mode): the interactive assistant of one task; reads the
  task, calls narsor operations, works in its own clone.
- A3. Narsor runner: hosts the conductor, keeps the task's files and runner
  state current, validates and executes the conductor's operations.
- A4. Workflow agents: run the task's steps in the workspace repositories;
  their work must not be disturbed by the conductor.

---

## Key Flows

- F1. First message of a thread
  - **Trigger:** The operator writes the first message of a new thread (or of
    a thread whose session is lost).
  - **Actors:** A1, A2, A3
  - **Steps:** Narsor builds the opening prompt (role, rules, file map, task
    state, workspace, operations) with the operator's message. The conductor
    answers in plain text, reading files and calling operations as it needs.
  - **Outcome:** The thread has a live session; its answer is in the chat.
  - **Covered by:** R1, R5–R9, R14
- F2. Later message in the same session
  - **Trigger:** The operator writes again in a thread with a live session.
  - **Actors:** A1, A2
  - **Steps:** Narsor sends only the operator's text into the session. The
    conductor checks the current state (file or status operation) before it
    acts, because the task may have moved on.
  - **Outcome:** The conversation continues without a new snapshot.
  - **Escape path:** if the session cannot be resumed, F1 runs with a fresh
    opening prompt (R3).
  - **Covered by:** R2, R3, R7, R17
- F3. Change of the task on request
  - **Trigger:** The operator asks, e.g., "use the large tier for `review`"
    or "set `ticket` to ABC-12".
  - **Actors:** A1, A2, A3
  - **Steps:** The conductor calls the operation. Narsor validates it against
    the current task and executes it at once. The conductor gets the result
    in the same turn and reports it.
  - **Outcome:** The change is applied, recorded as an event and visible in
    the chat thread.
  - **Covered by:** R14–R18
- F4. Follow-up documents on a repository
  - **Trigger:** The operator asks the conductor to prepare a change (e.g.
    follow-up docs) and put it on the repository.
  - **Actors:** A1, A2
  - **Steps:** The conductor makes a local clone of the task's repository in
    its own directory, bases it on the remote's default branch (or the branch
    the operator names), commits, pushes a new branch and, if asked, opens an
    MR/PR.
  - **Outcome:** A new branch (and MR/PR) on the remote; the agents'
    repository is untouched.
  - **Escape path:** without push credentials, the commit stays local and the
    conductor says so (R23).
  - **Covered by:** R20–R24

---

## Requirements

**Session model**
- R1. One chat thread has one conductor session. Its first message starts the
  session with the opening prompt (R5–R9) and the operator's message.
- R2. Every later message of a live session sends only the operator's text:
  no new snapshot, no re-rendered context, no chat delta. Entries narsor
  writes to the thread between messages (gate summaries, errors, operation
  records) are not pushed into the session; the conductor can read the chat
  history file when it needs them.
- R3. When a session cannot be continued (the harness cannot resume
  sessions, or the resume is refused), narsor starts a new session with a
  fresh opening prompt, and the thread's history is readable to it. The chat
  shows that a new session started. This is the only case of a new snapshot
  inside a thread.
- R4. The conductor answers in plain conversational text. There is no JSON
  decision contract and there are no proposals or confirm/reject in the chat.

**Opening prompt**
- R5. Role and rules: the conductor is the operator's interactive assistant
  for this task. It may read the task's files and the repositories, change
  the task only through the operations of R14–R17, and write only in its own
  working directory.
- R6. A map of the task's information: where each kind of information lives,
  with one line on what it holds — workflow definition, variables, events,
  pending input, agent conversations, per-step profile (tier/effort), costs
  and usage, artifacts, materials, outbox, runner state, chat history.
- R7. The basic current state of the task: execution status, current state,
  whether an agent is running and whether a pause is requested, the effective
  model and effort of the current attempt, the current harness, a usage-limit
  wait, and the runner's state as the runner sees it. The prompt says that
  this is a picture at the start of the session, that the task keeps changing,
  and that the conductor must check the current state before it changes
  anything.
- R8. The prompt does not carry the details of the current step (its
  definition, its actions, the agent's last answer). The conductor reads them
  from the workflow definition and the conversations when it needs them.
- R9. The workspace: every repository of the task with its path and its
  description from the workflow. No step-level restriction applies in chat
  mode.

**Access to the task's data**
- R10. The task's storage is split into an agent-readable part and an
  internal part. The agent-readable part holds the real files narsor writes
  (not copies made for the conductor). The conductor gets read-only access to
  this part and nothing else of the task's storage.
- R11. The runner writes the data of R7 that today lives only in memory to a
  file in the agent-readable part and keeps it current as it changes.
- R12. The internal part — the conductor's own bookkeeping, checkpoints,
  runner bookkeeping, credentials and the task's private home — is not
  readable by the conductor.
- R13. Tasks created before the change keep working after it.

**Operations on the task**
- R14. During its turn, the conductor can call narsor operations scoped to
  its own task. Narsor validates each call against the current task and
  executes it immediately, without asking the operator. The result (applied,
  or refused with the reason) goes back to the conductor in the same turn.
- R15. Set a step's profile: the tier (small/medium/large/max) and the effort
  of one step, with the same meaning as a `profile` step. It applies from the
  step's next attempt; a running attempt is not changed; escalation and the
  workflow's ceiling still apply. Refused for an unknown step or an invalid
  tier or effort.
- R16. Set variables: change the values of the task's context variables. The
  new values apply to whatever reads them next; a running attempt is not
  changed.
- R17. Task status: returns the current state of R7, so the conductor can
  check it at any moment of the session.
- R18. Every executed change is recorded as an event and shown in the chat
  thread: what changed, from which value to which.
- R19. The conductor has no other operation that changes the task: no
  transition or move to another state, no answer to the pending input, no
  message to an agent, no restart, no interrupt, no abort or cancel. When the
  operator asks for one, the conductor says it is the operator's action and
  where to do it.

**Changes on repositories**
- R20. When the operator asks, the conductor makes a local clone of a task
  repository in its own working directory. The agents' repository and its
  `.git` are not written.
- R21. The clone is based on the remote's default branch, unless the operator
  names another branch.
- R22. The conductor pushes only new branches; it never pushes to an existing
  branch (including the task's branch and the default branch). When the
  operator asks, it opens an MR/PR for the pushed branch.
- R23. When push credentials are not available in the task's environment,
  the conductor commits locally and tells the operator that nothing was
  pushed.
- R24. The conductor never writes to the workspace repositories or their
  working files.

**Unchanged**
- R25. The automatic conductor invocations — output rescue, `decision` steps
  with `by: conductor`, gate summaries, answers to agent questions under
  `autopilot`, task titles, failure diagnosis — keep today's prompt, JSON
  contract and limits.

---

## Acceptance Examples

- AE1. **Covers R1, R2.** Given a thread with a live session, when the
  operator writes a second message, the conductor's input is exactly that
  message; no snapshot or context file is rebuilt.
- AE2. **Covers R3.** Given a thread whose session the harness refuses to
  resume, when the operator writes, narsor starts a new session with a fresh
  opening prompt, the conductor can read the earlier messages of the thread,
  and the chat shows that a new session started.
- AE3. **Covers R15.** Given an agent running step `review` and a workflow
  ceiling of `medium`, when the operator asks for the `large` tier for
  `review`, the running attempt keeps its model, the change is recorded, and
  the next attempt of `review` runs at `medium` (clamped by the ceiling).
- AE4. **Covers R7, R17.** Given a session opened while the task was in
  state `plan`, when the task has since moved to `implement` and the operator
  asks to change a variable "for the current step", the conductor checks the
  current state first and acts on `implement`.
- AE5. **Covers R19.** When the operator asks the conductor to move the task
  to state `fix`, the conductor does not change the task and tells the
  operator to use the transition in the TUI.
- AE6. **Covers R22.** When the conductor tries to push to `main` or to the
  task's branch, the push is not done; only a new branch is pushed.
- AE7. **Covers R23.** Given no push credentials in the task's environment,
  when the operator asks to put follow-up docs on the repository, the
  conductor commits in its clone and reports that the branch was not pushed.

---

## Success Criteria

- The operator can hold a multi-message conversation in one thread where
  later messages cost only their own text, and the conductor still answers
  about the current state of the task correctly.
- The operator can ask the conductor to change a step's tier/effort or a
  variable and see the change applied and recorded without any confirmation
  step.
- The operator can get follow-up documents onto a new branch with an MR/PR
  from the chat, and the agents' repositories show no trace of it.
- A planner can implement this without deciding product behavior: the
  opening prompt's content, the allowed operations, their timing and
  refusals, the repository rules and the unchanged automatic paths are all
  fixed here.

---

## Scope Boundaries

- Moving the task to another state (declared transition or forced) from the
  chat — it stays a deterministic operator action.
- Answering the pending input, messaging an agent, restarting, interrupting
  or aborting from the chat; the proposal and confirm/reject mechanism is
  removed from the chat.
- Server-side data (the control plane's task record, other tasks, server
  usage limits beyond what the runner knows) — the conductor sees the task
  from the runner's side only.
- A concrete harness model name per step — only tier and effort.
- Changes to the automatic conductor invocations (R25).
- Undo of the conductor's changes as a separate feature; the operator can ask
  the conductor to set the old value back.

---

## Key Decisions

- Real files instead of copies: the storage layout changes so that a
  readable part can be given to the conductor directly. One source of truth,
  always current, at the cost of a one-time layout change; the opening prompt
  becomes a map of these files rather than a copy of their content.
- Immediate operations without confirmation, but only two narrow changes
  (step profile, variables) plus a status read. Everything harder to reverse
  stays with the operator.
- No automatic change notes in the session: the conductor gets only the
  operator's text and checks the current state itself (status operation or
  files). Narsor's validation of every operation against the current task is
  the safety net against acting on a stale picture.
- Local clone instead of `git worktree`: a worktree writes branches and
  objects into the agents' `.git`, against the no-write rule for workspaces;
  a local clone is fast and leaves the agents' repository untouched.
- New branches only, based on the remote's default branch: follow-up work
  goes beside the task's work, never onto it.
- Transitions removed from the conductor's reach after discussion: the
  conductor must act safely, and the operator can move the task
  deterministically without it.

---

## Dependencies / Assumptions

- No narsor operation exists today to change a step's tier/effort or a
  variable (verified: only a `profile` step writes the per-step profile, and
  variables change only through step results and gate answers). Both are new.
- No mechanism exists today for an agent to call narsor operations (verified:
  no MCP server, no narsor CLI in the task's environment, no credential
  exported to agents).
- No code creates git worktrees or clones for the conductor, and no
  production code pushes (verified).
- Session resume works today only for the `claude-code` harness; other
  harnesses would start a new session at every message (R3) until they
  support resume.
- Unverified: whether the task's environment (local runner or Kubernetes
  pod) has git credentials that allow push and MR/PR creation.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R14–R17][Technical] How the conductor calls operations during its
  turn (e.g. an MCP server hosted by the runner, or a task-scoped CLI with a
  scoped token), and how results come back.
- [Affects R5, R10, R20, R24][Technical] The harness permission setup for
  chat mode: read-only on the readable part and the repositories, write only
  in its own directory, git and network allowed. Today the conductor runs in
  plan / read-only sandbox mode.
- [Affects R10–R13][Technical] The new storage layout, which files go to
  which part, and how existing tasks and archives are migrated.
- [Affects R16][Technical] Whether only variables declared by the workflow
  can be set, and how values are validated.
- [Affects R3][Needs research] Which other harnesses (`codex`, `opencode`,
  `github_copilot`) can resume a session, and what a new session's access to
  the thread history looks like for each.
- [Affects R22, R23][Needs research] Git push and MR/PR credentials in local
  and Kubernetes runners, and how the conductor is prevented from pushing to
  existing branches.
