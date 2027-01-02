# Tasks: lifecycle, queue and materials

The control plane (`narsor-server`) runs each task isolated, with its own
storage, through its one controller (a local controller, or the Kubernetes
controller). You create, pause, resume and archive a task through one owner
API; clients never talk to a controller or a runner directly. This is the same
whether the server runs on your machine or on a cluster.

This page tells you what happens to a task and why. The commands are in
[the CLI reference](cli.md#task-commands), and every action
is also in the [TUI](tui.md) and the [browser interface](web.md). To
connect to a remote server, see [Connect to a server](connecting.md).

## Lifecycle

The diagram shows the runner state of a task (`runner_state`). The state
you see is computed from it and from the execution (see
[What you see](#what-you-see)). States with a slot hold one of the
server's slots (see [Slots and the queue](#slots-and-the-queue)).

```mermaid
stateDiagram-v2
    [*] --> Queued: task create
    Queued --> Provisioning: admitted (slot)
    Provisioning --> Running: runner ready
    Running --> PauseRequested: pause, or slot released
    PauseRequested --> Stopped: runner at a safe point
    Stopped --> Provisioning: resume (needs a slot)
    Running --> Interrupted: workload lost
    Running --> Unknown: workload state unknown
    Unknown --> Interrupted: loss confirmed
    Interrupted --> Provisioning: automatic resume or resume / start
    Unknown --> Provisioning: resume / start
    Stopped --> Archiving: archive
    Interrupted --> Archiving: archive
    Running --> Archiving: archive
    Archiving --> Archived
    Archived --> [*]
    note right of Stopped
        no slot; task storage kept,
        a read-only runner can read it
    end note
```

Archive is possible from every state once the workflow reached a terminal
state, and it wins over every other transition. A task that never reaches a
terminal state is archived with `narsor-cli task archive --force` (see
[A task that is stuck](#a-task-that-is-stuck)).

* **First start: the environment.** At the first start of a task the
  controller assembles its environment (image, runtime bundle, profile,
  secret names) from the active version of the catalogue and its own
  settings, and pins it (see
  [The catalogue](catalogue.md#who-reads-what)). When something is missing
  (an image without a digest, a secret, a profile), no workload is created:
  the task stops at start with the reason `environment problem: …`, which
  names it; `task create` does not check this. Fix the cause and start the
  task again.

* **Pause** (the owner's, or the slot-release policy's, see [Slots](#slots-and-the-queue)) asks the runner for a safe point; only after it acknowledges does
  the controller delete the Pod. The PVC — workspace, engine state, private
  `$HOME`, the harness the runner last switched to — stays.
* **Resume** creates a new Pod on the same PVC; nothing is cloned again.
* **Interrupted / Unknown**: the workload disappeared (a Pod that failed or
  was deleted, or Pod phase `Unknown`). Neither Kubernetes nor the controller
  restarts the Pod; the control plane **resumes an `Interrupted` task on its
  own** (D58): a new Pod on the same PVC, up to 5 consecutive attempts after
  0 s, 30 s, 2 min, 10 min and 30 min. A loss counts as consecutive when the
  runner was ready for less than 10 minutes (or never, e.g. a refused
  launch); a loss found after the controller restarted (a newer lease epoch)
  uses up no attempt — at most 5 of those in a row, after which a controller
  that keeps restarting has its losses counted like any other. A loss with a
  permanent cause (`quota_exceeded`, `image_unavailable`, `refused`) gets no
  automatic resume: the task shows a [failed provisioning](#failed-provisioning)
  at once. A runner that reports `secret_unavailable` (a declared secret has
  no value) is a permanent cause too: the task stays `Interrupted` with one
  message, and [A missing secret](#a-missing-secret) says what to
  set. Each resume leaves an `AutoResumed` event; when the
  attempts run out the task stays `Interrupted` with "could not resume
  automatically: …" and an `AutoResumeExhausted` event. Still waiting for the
  owner (`resume`, `start` or `archive`): a task lost while pausing, a task
  whose attempts are exhausted (an owner `resume`/`start` resets the count),
  and an `Unknown` task — it turns `Interrupted` only once the controller
  confirms the Pod is gone or terminated while the PVC is present; a Pod in
  phase `Unknown`, one still being deleted or a missing PVC keep it
  `Unknown`. Resumes need the controller online; in the local Docker mode
  an automatic resume also waits until the controller's Docker answers (see
  [When Docker does not answer](local-docker.md#when-docker-does-not-answer)).
  On a local controller a runner is marked with `NARSOR_LOCAL_WORKLOAD_UID`;
  before a resume the controller kills what is left of a dead runner's process
  group, but only while a live member of the group still carries that mark.
* **Archive** is offered when the run reached a state that its
  workflow marks terminal (D80), or when the task never started (it has no
  execution: queued, or a failed provisioning). Elsewhere the server refuses it with
  `action_unavailable`. The owner archives a stuck task with
  `narsor-cli task archive --force` (see
  [A task that is stuck](#a-task-that-is-stuck)). It stops everything and deletes the Pod **and the
  PVC**, and cannot be undone. The archive keeps the step rows and the
  workspace headers for the history. There is no automatic retention
  cleanup.
* **Reading a stopped task (D63).** While a task is stopped (paused by the
  owner or freed by the slot policy) or interrupted, its conversation,
  events and conductor are read by a **read-only runner** (`narsor-runner
  --read-only`), on every controller. The control plane does not read the task's
  storage itself. Opening the task's details leases a reader on the task's
  record (`reader_lease`). The controller sees `reader_needed` in the
  desired state of the task and starts the reader as a workload of its own:
  on Kubernetes a second Pod `narsor-<key>-<hash>-reader` with the task's
  PVC mounted `readOnly` (label `narsor.dev/role: reader`, annotation
  `narsor.dev/role-description` with the removal rule); on `local` a second
  process. The reader takes the
  storage lock like a working runner, writes nothing to the storage, and
  has its own credential (role `reader`, token prefix `nsrr.`, file
  `reader-session.json`) that the control plane refuses for every write. It
  takes no slot. Each read moves the lease later. After
  `slot_reader_idle_secs` without a read the control plane ends the lease and
  the controller removes the reader. Until the reader connects, a read
  answers `reader_starting` (a conversation page: `409
  conversation_reader_starting`). The TUI then shows "wczytywanie…" and asks
  again every 2 seconds. Any other reason (for example an archived task, or
  `Unknown`, whose runner may still hold the storage) is shown with the last
  snapshot and is not asked again in a loop.
* **Reader and work never run together.** Before the controller starts,
  provisions or archives a task, it removes the reader and waits for
  the confirmation. A reader never starts beside a working Pod, alive or
  dead. When the working Pod of a task ends with an error, the controller
  stores how it ended in the task record, then deletes the Pod. Only then can
  the reader start. The next start or resume creates the working Pod again,
  with the same name on the same PVC. If the cluster refuses the deletion,
  no reader starts and the task shows the cause from the cluster. The command that resumes or archives the task ends the
  lease in the same record update. The storage lock is the second guard: a
  reader that finds the storage busy stops and reports it. If a reader cannot
  start (for example the admission policy refuses the Pod), the reason is in
  the **controller's log** only. The control plane answers `reader_starting`
  for as long as the lease lasts.
* Observations that are no longer current are shown as stale with their age,
  never turned into another state.

## What you see

The control plane computes one `state` for each task: `Queued`, `Running`,
`HumanNeeded`, `Paused`, `Finished`, `Error` or `Archived`. A task stopped
to free its slot keeps the state of its work (for example `Finished`);
`Paused` means the owner's own pause or a wait for a harness usage limit
(D88), and `pause_reason` tells them apart. The runner and its resources
are a separate field, `runner_state` (older versions called it
`lifecycle`, and `Stopped` was `Paused`; both old names are still read).

An archived task keeps the run it had at archive; `narsor-cli task show`
prints it (see [Task commands](cli.md#task-commands)).

## Slots and the queue

* `server.max_concurrent_tasks` in the daemon configuration is one global task
  budget of the server (default `1`; `none` is unlimited). A slot
  is held by work, not by a live process alone. Slots are held by tasks in
  `Provisioning`, `Running`, `PauseRequested`, `Interrupted`, `Unknown`,
  `Archiving`, and by an admitted `Queued` task. `Stopped` and `Archived` hold
  none. An interrupted task still blocks a slot until it is resumed
  (automatically or by the owner) or archived. The task list shows whether a
  task holds a slot (`holds_slot`), and the `slots N/M` counter counts only
  those that do.
* **Who frees a slot.** Only the control plane decides, from the execution
  state in the runner's last snapshot. A task that **completed or was
  cancelled** frees its slot at once. A task that waits for its owner (**input
  needed**) or **failed** frees it after the wait `slot_release_grace_secs`;
  opening the task's details moves that deadline later by
  `slot_release_read_extension_secs`. The control plane does not free a slot
  while an answer or an operator command of the owner waits for the runner.
  Freeing a slot is a pause issued by the policy (idempotency key
  `slot-release:<generation>`): the runner stops at a safe point, the
  controller removes the Pod or process and keeps the storage, and the freed
  slot goes to the next task in the queue. It is not a lost workload, so it
  never starts an automatic resume (D58). The deadline is kept in the task's
  record, so a restart of the daemon neither loses nor shortens it. The
  history shows `SlotReleaseScheduled` and `SlotReleased` (`terminal` or
  `grace_elapsed`).

* Every task that is not archived has a position (`rank`) in the server's
  queue. The server computes it from the task's position key and sets the
  order of the list by it. The clients (CLI, TUI, Web UI) show tasks in that
  order and do not show the number. An archived task has `rank` 0. A new
  task joins the end; waiting tasks are admitted in that order.
  A queued task is reordered with `narsor-cli task move <task>
  --before <other> | --after <other> | --top | --bottom`, only while it is
  queued and conditional on its generation. Only a move changes the order: a
  resume, an answer, a comment, an operator command or a limit stop leaves
  the task where it was. Admitted and finished tasks keep their place in the
  list. Nothing running is ever preempted. Tasks stored by an older version
  get position keys in their current order the first time the control plane
  reads them (see [Updates](../operations/updates.md#update-to-the-fixed-queue-order-d84)).

* A queued task shows why it waits: `waiting for capacity` (position,
  slots in use / limit), `controller offline` (no controller holds the lease),
  `waiting for an approved catalogue` or `waiting for a catalogue with a task
  image` (see [A new instance](task-image.md#a-new-instance)), `waiting for Docker on
  the controller` (the Docker daemon of a local Docker-mode controller does
  not answer; see
  [When Docker does not answer](local-docker.md#when-docker-does-not-answer)),
  or `admitted` (starting).
* Resuming a stopped task needs a free slot; when all slots are in use the task goes
  back to the queue at its own place (state `queued`, no reservation) and
  starts when its turn comes. The command response says `queued_for_slot`. The
  error `backend_at_capacity` no longer applies to a resume.
* A command that needs the runner to work (an answer to an input, an operator
  command, a message to the conductor) sent to a stopped task is stored and
  resumes the task (idempotency key `work-resume:<key of the command>`), so
  the owner does not resume it first. It runs through the queue like any
  resume, and never without a slot. The keys `slot-release:`,
  `work-resume:` and `stop-pause:` (like `auto-resume:`) are reserved: an owner
  key that starts with one is refused with `400 reserved_idempotency_key`.
* Reading the details of a stopped task does not need a slot: a read-only
  runner reads it (see [Lifecycle](#lifecycle), D63) on every controller. Freed slots do not
  change that.

### Slot-release periods

The slot-release periods (`server.slot_release_grace_secs`,
`server.slot_release_read_extension_secs`, `server.slot_reader_idle_secs`)
are server settings (see [Configuration](configuration.md)). Omit them to
get 300 s, 180 s and 120 s. The third one, `slot_reader_idle_secs`, is how
long the read-only runner of a stopped task (see [Lifecycle](#lifecycle))
may idle before the control plane ends its lease and the controller removes
it. Each is 1 to 86400 seconds. The server reads them at start, so a change
applies after a restart.

## How the runner ended

An `Interrupted` task shows how its removed working Pod ended. `narsor-cli
task show`, the TUI (*Info* tab) and the web details print it:

```console
Ended      the runner exited with code 3 (Error)
Last lines
  <the last lines the runner wrote>
```

| Part | Source |
|---|---|
| Exit code and reason | The status of the runner container in the Pod. |
| Last lines | The termination message of the runner container: the kubelet keeps about the last 80 lines or 2 KB, and Narsor stores at most the last 2048 bytes. |

The lines are absent when the backend recorded none. The local backends
record the exit code only.

### A missing secret

A declared secret with no value makes the runner exit with code 3 and the
problem `secret_unavailable`. Another start meets the same problem, so the
task is not resumed automatically. It stays `Interrupted` and shows one
message: the secret name, the Secret and key that hold it, and the next step.

| Backend | Where the value lives | What to do |
|---|---|---|
| Kubernetes | The key with the name of the secret in the Secret `narsor-task-secrets` (or the Secret that the declaration names). | Run `narsor-cli secret set <name> --runtime runner`, then resume the task. See [Secrets](catalogue.md#secrets) and [Your instance on Kubernetes](kubernetes.md#pods-of-a-task). |
| Local | The token store of the local controller. | Run `narsor-cli secret set <name> --runtime runner`, then resume the task. |

## Failed provisioning

When the backend cannot start the workload of a task, the task shows a
*Failed provisioning* attention item. The TUI, the web interface and
`narsor-cli task show` print the cause, the next step and the message of the
backend as a detail:

```console
Cause      The cluster quota has no room for the workload of this task.
Next step  Free resources (pause or archive other tasks) or ask an administrator to raise the quota, then start the task again.
Detail     the backend refused the workload: exceeded quota: narsor-quota
```

| Cause | Meaning | Automatic retry | What to do |
|---|---|---|---|
| `quota_exceeded` | A resource quota has no room for the workload. | No | Free resources or raise the quota, then *Start again*. |
| `image_unavailable` | The image cannot be pulled or does not exist. | No | Check the image and the registry access, then *Start again*. |
| `refused` | The backend refused the workload for another reason. | No | Read the detail, fix its cause, then *Start again*. |
| `unschedulable` | No node can take the workload now. | Yes | Wait. If it keeps failing, ask an administrator to check the cluster capacity. When the retries are exhausted, *Start again* after the fix. |
| `unknown` | The backend did not say why. Only the detail shows. | Yes | Read the detail. |

The local process backend reports only `refused` or `unknown`.

The panel (`.`) offers these actions, with the same labels and descriptions
in the TUI and the web interface:

| Action | What it does |
|---|---|
| *Start again* | Assembles the environment from the current catalogue again and tries once more on the same storage. A task in the `Unknown` runner state keeps its environment: it starts again without a refresh. |
| *Clone* | Opens the new-task form filled from this task. |
| *Archive* | Deletes the storage of the task. The task goes to *History*. |

*Refresh environment* and a message to the agent are not offered: *Start
again* assembles the environment again, and no agent runs yet. A retry that
fails for the same cause shows that cause again.

## A wait for a harness usage limit

When an agent step stops
because the harness subscription has no tokens left (v1: `claude-code`),
the step is not failed. The runner parks the execution and reports the
wait; the control plane frees the slot at once (`SlotReleased` with the
reason `usage_limit`), shows the task as `Paused` with the reason "usage
limit of <harness> — resumes at HH:MM", and plans the resume: the reported
reset time plus `server.usage_wait_margin_secs`, or the report time plus
`server.usage_wait_retry_secs` when the harness gave no reset time
(`UsageWaitScheduled`). At that time it resumes the task as a policy
command (idempotency key `usage-resume:<generation>`, `UsageWaitResumed`);
when all slots are in use the task waits in the queue at its own position. The
step goes on in the same agent session. If it stops on the limit again,
it waits again. The plan is kept in the task's record, so a restart of the
daemon does not lose it. Automatic resume after a lost runner skips a
waiting task. `narsor-cli task resume` resumes at once; `narsor-cli task
pause` removes the planned resume, and the task then waits for its owner.
The two settings are read again at every decision; each must be a whole
number from 1 to 86400.

## Operator commands

`interrupt`, `transition` and `restart-step` are operator commands for the
runner of a `Running` task (`POST /control/v1/tasks/:id/operator-commands`).
They are queued as events (`OperatorCommandQueued`), handed to the runner by
its poll until it acknowledges, carried out by the runner under the Engine's
own claim on the execution, and settled with `OperatorCommandResolved`
(applied, or rejected with the reason). A command for a task that is not
`Running`, whose runner is silent, or whose generation moved on is refused
at once. A `transition` names a state a declared transition leads to; for an
override (any state), see [Forced jump](#forced-jump). The CLI
waits for the verdict and, past `--wait-secs`, reports the command as
queued.

## Steer a task

These rules are the same in the CLI, the TUI and the browser interface. The
server gives each client the list of actions that are available now, and
checks the same rule again when the command arrives.

### Pause and Stop

| | *Pause* | *Stop* |
|---|---|---|
| When the work stops | After the running step ends. | At once. |
| The agent session | Stays. | Stays. |
| A script step | Ends normally. | Starts again from the beginning at the next start. |
| The slot | Freed. | Freed. |
| An exit you chose at a gate that watches a queue, not yet taken | Stays. The task takes it when it continues. | Cancelled. The gate stays open. |
| The entry, exit and check scripts of that gate | Go on. | End at once. They run again after the task continues. |
| Can be undone | Yes. | No (`! irreversible`). |
| The gate view while the task is not finished | Shows the state of the scripts. | Shows `stopped by the owner — the scripts wait until a person continues the task`, not "waiting for the entry scripts". |
| An answer at a watched gate, before the runner is at its safe point (`PauseRequested`) | Offered. | Not offered. The reason is `the task is stopping; choose again once it is stopped`. After the task is stopped, you can answer. |

After either, the task is stopped. It does not resume by itself. It
continues when you write to the agent, choose *Start again*, *Choose exit*
or *Change step*. If no slot is free, the task waits in the queue first.
When an exit waits after *Pause*, *Continue* also resumes
the task and takes that exit. A new choice at the stopped task replaces the
exit that waits. An answer that the task already took cannot be cancelled. *Stop*
never sets the task to `Interrupted`: only the system sets that state, when a
workload is lost. For a task that waits for a usage limit, *Pause* cancels
the planned resume (see [A wait for a harness usage
limit](#a-wait-for-a-harness-usage-limit)).

### A failed step

A step can fail for good while its runner still waits for you. The task holds
its slot, the runner state is `Running` and the execution is `Failed`. No step
runs. The offer for this state:

| Action | What it does |
| --- | --- |
| *Start again* | Runs the failed step again from the beginning, in the runner that waits. No new workload starts. For an agent step, you can add a note for the next attempt. |
| *Stop* | Stops the task at a safe point and gives back its compute resources. It keeps its slot until the wait for you would end. |
| *Change step* | First stops the task at a safe point, then resumes it from the chosen step. For an agent step, you can add a comment. |
| *Refresh environment* | First stops the task at a safe point. Then reads the environment from the current catalog. The next start uses it. The storage stays. |
| *Release slot* | Stops the task now, not after the waiting time, and frees its slot. Then *Start again* (script step), *Change step*, *Refresh environment* and a message to the agent are available. |

*Change step* and *Refresh environment* stop the task with the same pause as
*Release slot*. You do not pause it first. *Clone* stays available. To write
to the agent, stop the task first.

### Change step

*Change step* (`narsor-cli task select-step`) moves a stopped task to any
step of its workflow, also after the workflow ended. A task whose step failed
while its runner waits is stopped first (see [A failed step](#a-failed-step)).

- The task starts from the chosen step. The step where it stopped does not
  run first.
- For an `agent` or `profile` step, you can add a comment. The comment goes
  to the end of the prompt of the first agent attempt of that step, under
  `Operator recovery note:`. It does not stay for later runs of the step.
- If the step cannot take the comment, the server refuses the command and no
  step starts.

### Choose exit

*Choose exit* (`narsor-cli task transition`) ends the current step with one
of the exits that the workflow declares for it. It works while the task runs
and while it is stopped. A stopped task resumes, and the exit is taken before
any step runs.

### Forced jump

`narsor-cli task transition --override --reason` moves a running task to any
state, outside the declared exits. Only the CLI offers it. To go to any step
in the TUI or the browser interface, stop the task and use *Change step*.

- It always needs a reason. The task's events keep the reason and the owner.
- A stopped task has no forced jump: the server refuses it with
  `override_not_allowed`.
- It is allowed from each state that is not terminal.
- A forced jump does not apply the `set` of a choice.

### Archive

*Archive* in the TUI and the web UI is available when the run reached a
terminal state of its workflow (see [Lifecycle](#lifecycle)), or when the task
never started and has no execution. It deletes the storage and the workload of
such a task. To archive a task that is stuck in another state, move it to a terminal state first with
*Choose exit* or *Change step*, or archive it by force (below).

### A task that is stuck

A task is stuck when it cannot reach a terminal state: a quota refusal at
provisioning, a runner that does not answer, a lost node. Archive it by force
from the CLI:

```bash
narsor-cli task archive TASK --force [--yes] [--wait-secs N]
```

| What | Behaviour |
| --- | --- |
| Who | The owner of the task. A task of another owner answers `not found`. |
| States | Every state, also failed provisioning and `Unknown`. The runner is not needed. |
| Deleted | The workload and the storage, for good. Nothing is restored. |
| Gate | The gate's `out` scripts do not run, and the task leaves the queue at once. The task view shows them as `skipped`. |
| Confirmation | Names the task and says what is deleted. `--yes` skips it. Without a terminal and without `--yes`, the command refuses. |
| History | The task goes to *History* only after the controller confirms the deletion. The outcome keeps its kind and shows ` (forced)`. |

```mermaid
flowchart LR
    a["task archive --force"] --> b["Archiving<br/>(slot held)"]
    b --> c{"Controller deleted<br/>workload and storage?"}
    c -- yes --> d["Archived<br/>(History, slot freed)"]
    c -- "not in --wait-secs" --> e["Command exits non-zero<br/>names what remains"]
    e --> f["Remove by hand,<br/>run the command again"]
    f --> c
    class a,b,f narsor
    class c,d focal
    class e ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

When the controller cannot delete a part, the command lists it with a
`remove by hand:` command. See
[Archive a stuck task by force](cli.md#archive-a-stuck-task-by-force) for the
options, the output and the manual cleanup. The TUI and the web UI offer no
forced archive.

### Clone

*Clone* opens the new-task form filled from a task: ticket, title, inputs and
the repositories that you choose. It works for each task, also an archived
one. The new task is separate from the old one.

- The new task uses the current catalogue version of the workflow. The form
  tells you when that version is different and what it did not copy.
- If the workflow is no longer in the catalogue, the client refuses the clone
  and gives the reason.

## The agent harness and the conductor

The runner follows the installation's **default agent harness**
(`narsor-cli harness default`, *Harness* in the TUI view menu), not only the one the task was
created with: every poll and snapshot answer of the control plane carries
the default as it applies to the task (`default_harness`), and setting or
resetting it wakes open long-polls. The harness in the task's
`ResolvedEnvironment` (`--harness`, else the profile's) is only the
fallback until the runner has heard a default; the runner keeps the
harness it last switched to in `narsor/harness.json` on the task storage,
so a resumed task starts on it. A switch takes effect at a clean boundary:
an agent action in progress keeps its harness through its retries,
reprompts and a resumed session, and the next agent action and the next
conductor invocation take the new one. A `harness:` the workflow names
itself always wins. When the default harness's binary is not on the
runner's `PATH`, the runner stays on its current harness and reports
`default_harness_unavailable` (harness, kept, reason) in its snapshot —
information for the owner, shown in the TUI's details, not a problem and
not a failure of a step.
The runner hosts the task's **conductor** when the task's harness can run
in its environment: the harness binary (`claude`, `codex`, `opencode`) must
be on the runner's `PATH`, which on Kubernetes means the base image or a
tool package brings it — the adapter configures nothing for it. The
conductor runs on the runner's current harness — the installation's
default as above, from its next invocation on; there is no per-task
choice. A `SetConductorHarness` operator command is refused by the
control plane with `400 unsupported_command`, and one queued by an older
version is settled as rejected by the runner, changing nothing. It
summarizes `human` gates, rescues a step's missing output label,
diagnoses a failed step and answers the chat, always read-only. Without a
usable harness there is no conductor: the runner reports
`conductor_available = false` with the reason (`narsor-cli task conductor
history`), a
failed step waits for the owner as it is, without a diagnosis or
proposals, and the conductor commands are refused with that reason. The
conductor's state — chat, proposals, decisions, the diagnosis — is read
through the control plane from the live runner
(`GET /control/v1/tasks/:id/conductor`), or, for a stopped task, from its
read-only runner (D63). A runner restarted on its storage
answers the chat messages it left unanswered and diagnoses again a failed
step it had not concluded about.

## Task materials

A *material* is a one-off, bounded set of regular files attached to a task:
input you hand the agent (a few files, a snapshot of a local folder) and
small documents the task leaves for you. It is a copy, never a live mount of
your machine, and it never becomes a commit in the product repository.

```mermaid
flowchart LR
    you["your computer"]
    cp[("control plane<br/>{state}/narsor-server/materials/")]
    subgraph ts["task storage"]
        mat["materials/&lt;material&gt;/<br/>$NARSOR_MATERIALS_DIR"]
        out["outbox/&lt;name&gt;/<br/>$NARSOR_OUTBOX_DIR"]
        agent["agent"]
    end
    you -- "materials upload" --> cp
    cp -- "runner downloads,<br/>verifies SHA-256" --> mat
    mat --> agent --> out
    out -- "published when<br/>no step runs" --> cp
    cp -- "materials download" --> you
    class cp focal
    class mat,out,agent narsor
    class you ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

* **Upload.** `narsor-cli task materials upload <task> <path>...` snapshots the
  given files and folders once: each file under its own name, each folder's
  content under the folder's name. Symbolic links are never followed; links,
  sockets, FIFOs, devices and `.git` directories inside a folder are skipped
  and listed on stderr; a link or special file named explicitly is refused.
  Repeat an upload safely with `--id`: the same id with the same files
  answers with the existing material, with other files it is refused.
* **Delivery.** The task's runner learns about the material on its next
  long-poll, downloads manifest and blobs with its own incarnation-bound
  credential, verifies every SHA-256, and writes the files atomically to
  `{task storage}/materials/<material>/` — beside the workspace, never in
  it. The agent finds that directory in `$NARSOR_MATERIALS_DIR`. A material
  uploaded to a queued or paused task waits for the next runner.
* **Documents back.** Every folder the task writes into `$NARSOR_OUTBOX_DIR`
  (`{task storage}/outbox/<name>/`) is published as a material labelled
  `<name>` once no engine step runs, then removed from the outbox. A folder
  the control plane refuses is renamed `<name>.rejected`. Download it with
  `narsor-cli task materials download <task> <material> <dest-dir>`: it writes
  only inside `<dest-dir>`, never through a symbolic link, and refuses to
  overwrite an existing file unless `--force` (which still never replaces a
  link or a directory).
* **Expiry.** A material lives 7 days unless `--ttl-secs` says otherwise
  (at most 30 days), or until you delete it. Deleting or expiring removes
  the control plane's copy; a copy already delivered to task storage stays
  there until the task is archived. Archive removes all of the task's
  materials, and an archived task takes no new ones.

Limits (per material unless stated): 1000 files, 16 MiB per file, 64 MiB in
total (8 MiB for a document the task publishes), 32 materials and 256 MiB per
task. Paths must be normalized relative paths: no absolute paths, `..`, `.`,
empty components, backslashes, colons, control characters or `.git`
components, at most 1024 bytes and 32 levels, and no two paths that differ
only in letter case.

Where the bytes live: at the control plane under `{state}/narsor-server/materials/` (one
directory per task and material, blobs named by their SHA-256), outside task
records, event logs and the SSE stream — events say only
`material <id> uploaded|delivered|published|deleted|expired` with a file
count and a byte total. An upload is staged and renamed into place only when
complete and verified; anything a crash leaves half-done is removed at the
next daemon start.

API (owner, behind the owner gate; another owner's task is a `404`):

| method | path | |
| --- | --- | --- |
| `POST` | `/control/v1/tasks/:task/materials` | upload (`application/vnd.narsor.material-bundle`) |
| `GET` | `/control/v1/tasks/:task/materials` | list |
| `GET` | `/control/v1/tasks/:task/materials/:material` | manifest |
| `GET` | `/control/v1/tasks/:task/materials/:material/blobs/:sha256` | one blob |
| `DELETE` | `/control/v1/tasks/:task/materials/:material` | delete |

Runner (behind the runner credential, its own task only):
`GET /runner/v1/materials/:material`, `GET …/blobs/:sha256`,
`POST …/ack`, and `POST /runner/v1/materials` to publish.
