# Runner report contract

This page states what a runner sends to the control plane, how often, how
large each request is, what the control plane answers, and what the runner
does with each answer. It covers every request of `/runner/v1`.

The runner is `narsor-runner`. The control plane is `narsor-server`. See
[Components](components.md) for the processes. For the update order of this
contract, see [Update to the runner report contract](../operations/updates.md#update-to-the-runner-report-contract).

The values below are the defaults of the code. The server has no setting that
changes them.

## The requests

Each runner request goes through the runner credential gate. The gate checks
the bearer credential. Then the handler does its work.

- **Pacing** is what the runner does. The runner sends one request of a kind
  at a time, unless the row says otherwise.
- **Largest body** is the largest request body the server takes.
  "2 MiB" is the default limit of the web framework. Narsor sets no other
  limit on that route.
- **Answers** lists the answers of that request. Every request can also get
  the answers of [Answers that every request can get](#answers-that-every-request-can-get).

| Request | Pacing | Largest body | Answers | What the runner does |
|---|---|---|---|---|
| Snapshot<br>`POST /snapshots` | At the start. Then at most once a second while something changed, and at least once every 30 s (the heartbeat). At a safe point and when it reports a problem, it sends again after each failure. A failed snapshot is not sent again: the next one is built from storage. | 8 MiB | `200` with `applied: true` or `applied: false`.<br>`400`, `415`, `422`: the body cannot be decoded.<br>`404`: no such task.<br>`409` `stale_snapshot`: an older or reordered snapshot.<br>`413`: over the limit, no body.<br>`503`. | `200`: takes the directive (`continue`, `pause_at_safe_point`, `stop`) and the launch data. `applied: false` is a success: the control plane took the report and had nothing to change. `409`, `413`, `400`, `404`: a failed request, with backoff. For `413` the runner also logs `snapshot_too_large`. |
| Usage<br>`POST /usage` | One at a time. The latest report of each harness. No retry. | 16 KiB | `204`.<br>`400` `invalid_usage_report`: unknown harness, too many limits, or a limit that already reset.<br>`413`: over 16 KiB. The body is plain text from the web framework and is not part of the contract.<br>`503`. | Every failure: logs it, drops the report. The backoff of the link does not change. The runner asks for no renewal. |
| Long-poll<br>`GET /poll` | One in flight. The runner asks to wait 25 s. The server waits at most 30 s. The next poll starts when the last one is answered and the link is ready. | No body | `200` with the directive, owner answers, commands, read requests, material announcements and `credential_expires_at`. A `200` after the wait with nothing new is normal.<br>`404`: no such task.<br>`503`. | `200`: acts on it, then sends a snapshot soon after. Failure: a failed request, with backoff. |
| Renew<br>`POST /renew` | When the credential has less than 5 min left, and after a `401`. | 2 MiB | `200` with `expires_at`.<br>`401`: the credential is past its renewal grace, or it was replaced or revoked.<br>`503`. | `200`: new lifetime of 15 min. `401`: see below. Other failure: a failed request, with backoff. |
| Input acknowledgement<br>`POST /inputs/{id}/ack` | Once for each delivered owner answer. Again when a poll delivers it a second time. | 2 MiB | `200`.<br>`404`: no such input.<br>`409` `input_already_settled`: settled with another verdict.<br>`503`. | Failure: a failed request, with backoff. The next poll delivers the input again. The same verdict a second time gets `200` and changes nothing. |
| Command acknowledgement<br>`POST /commands/{id}/ack` | Once for each delivered operator command. Again when a poll delivers it a second time. | 2 MiB | `200`.<br>`404`: no such command.<br>`409` `operator_command_already_settled`.<br>`503`. | As for an input acknowledgement. |
| Conversation page<br>`POST /conversation-pages/{request}` | Once for each request that a poll names. | 2 MiB | `200` with `delivered`.<br>`503`. | `delivered: false` means that no owner waits for it any more (answered, timed out after 20 s, or not a request of this task). It is a success. Failure: a failed request, with backoff. |
| Conductor read<br>`POST /conductor-reads/{request}` | As a conversation page. | 2 MiB | As a conversation page. | As a conversation page. |
| Execution details<br>`POST /execution-details/{request}` | As a conversation page. | 2 MiB | As a conversation page. | As a conversation page. |
| Execution events<br>`POST /execution-events/{request}` | As a conversation page. | 2 MiB | As a conversation page. | As a conversation page. |
| Execution state<br>`POST /execution-states/{request}` | As a conversation page. The runner measures the state first. | 4 MiB | As a conversation page, and `413`: over 4 MiB. The body is plain text from the web framework and is not part of the contract. | `413`, or a state it measured as too large: sends a relay failure with the reason "state too large to send". It does not send the state again. Other failure: as a conversation page. |
| Relay failure<br>`POST /relay-failures/{request}` | Once for a read that the runner cannot answer. | 2 MiB | As a conversation page. | As a conversation page. |
| Material upload<br>`POST /materials` | Once for each finished folder of the outbox, one folder at a time, when no engine pass runs. | 8 MiB of file content in one material. At most 1 000 files. Manifest: at most 1 MiB. At most 32 materials and 256 MiB for one task. | `201` created. `200` the same material again.<br>`400` with a code (`material_too_large`, `invalid_material_path`, `invalid_content_type` and others).<br>`409`: `material_quota_exceeded`, `material_id_reused`, `task_archived`.<br>`503`. | `201`, `200`: removes the folder. `400`: renames the folder to `<name>.rejected`. Any other failure: a failed request, with backoff. The folder stays and the runner sends it again. |
| Material read<br>`GET /materials/{id}` | Once for each material that a poll announces. | No body | `200` with the manifest.<br>`404`.<br>`503`. | Failure: the material is not delivered. The runner backs off its material delivery. Until the wait ends, its polls do not end early for a material announcement. |
| Material blob<br>`GET /materials/{id}/blobs/{sha256}` | Once for each file of the material. | No body | `200` with bytes.<br>`404`.<br>`503`. | As a material read. The runner checks every digest. |
| Material acknowledgement<br>`POST /materials/{id}/ack` | Once for each delivered material. | 2 MiB | `200`.<br>`503`. | As a material read. A second acknowledgement changes nothing. |
| Launch spec<br>`GET /launch-spec` | Once, at the first start of a working runner. | No body | `200` with the sealed launch spec.<br>`401`: a newer launch replaced this one.<br>`503`. | Failure: a failed request, with backoff, for at most 120 s. Then the runner stops with a launch spec problem. |

A read-only runner (a reader) sends only polls, renewals and the six read
uploads. Every other route answers a reader `403`.

## Answers that every request can get

| Answer | When | What the runner does |
|---|---|---|
| `401`, no body | The credential is unknown, expired, replaced, revoked, or the task is archived. The control plane does not say which. | The runner drops its client and reads its credential file again. It asks for a renewal first, then goes on with the backoff. Work goes on. |
| `403`, no body | A read-only runner calls a route that changes the work state of the task. | A failed request, with backoff. |
| `404`, no body | The task or the item does not exist for this runner. | A failed request, with backoff. |
| `500`, no body | A fault of the server. The cause is in the server log only. | A failed request, with backoff. |
| `503` with `Retry-After` | The control plane cannot serve the request now. See [`Retry-After` and the 503 answers](#retry-after-and-the-503-answers). | A failed request. The runner waits at least the time that `Retry-After` gives. It asks for no renewal. |

A failed request means that the runner adds one to its failure count, waits
for the time of [How the runner waits](#how-the-runner-waits), and goes on
with its work. All requests that go through the link share the one failure
count and the one wait. These are the snapshot, the poll, the renewal, the
acknowledgements, the read uploads and the launch spec. A success sets the
count to zero. Usage reports and material delivery do not use it, as their
rows say.

## Time limits

| Limit | Value |
|---|---|
| One blocking store step of a runner request | 5 s |
| One check of a long-poll | 5 s, as a store step |
| The wait of a long-poll | At most 30 s on the server. The runner asks for 25 s. |
| Timeout of the runner client for one request | 10 s |
| Timeout of the runner client for a poll | 10 s plus the wait that it asked for |
| Timeout of the runner client for a material blob download or a material upload | 300 s |
| Wait of an owner read for a live runner to upload | 20 s |

A request with one store step answers within 5 s. The credential gate is one
store step. A request with more steps can take longer. The long-poll checks
the store many times. Each check is one step, and the wait between checks
holds nothing.

When a step takes longer than 5 s, the answer is `503` with the code
`slow_store`. The server logs a warning with the text "runner protocol:
request over its time limit". The warning names the task, the kind of
request and the time. The kinds are `snapshot`, `poll`, `usage`, `renew`,
`input_ack`, `command_ack`, `conversation_page`, `conductor_read`,
`execution_details`, `execution_state`, `execution_events`, `relay_failure`,
`material_publish`, `material_read`, `material_blob`, `material_ack`,
`launch_spec`, `credential_gate` and `renewal_gate`. A gate warning names the
task as `unknown`, because the credential is not verified yet.

The server cannot cancel a store step that runs. The step goes on in the
background. It commits or fails later. It keeps its admission permits until
it ends.

Two things are not under the 5 s limit. The first is the read of a body: it
takes as long as the link of the sender. The second is the transfer of a
material body. The runner timeout bounds both.

A request that answered `slow_store` can still commit later. The runner sends
a new report anyway. The new snapshot then has the same content as the
committed one, and the control plane absorbs it. A second acknowledgement of
an input or a command changes nothing.

## Admission limits

The server limits the runner requests that it works on at the same time:

- 128 requests for the whole process.
- 4 requests for one task.

A request over a limit does not wait. It gets `503` with the code
`overloaded` at once.

How the limits work:

- The credential gate takes a permit of the process only. The credential is
  not verified yet, so the gate cannot name a task.
- The permit of the task is keyed by the task of the verified credential. A
  caller with forged tokens cannot use the permits of the real runner.
- A long-poll holds permits only while one check runs. The wait between
  checks holds none.
- A snapshot takes its permits before the server reads the body. It holds
  them until the body is read, decoded and stored. A task has at most 4
  snapshot bodies in memory at the same time.
- The permit of a step that went over its time limit stays held until the
  step ends. A stuck task can thus fill its own 4 permits. It cannot fill
  the 128 of the process alone.

Owner and controller requests have no admission limit.

## `Retry-After` and the 503 answers

Every `503` for a runner carries a `Retry-After` header. The value is in
whole seconds. The default is 5. The body is JSON with a `code` and a fixed
`message`. The message has no path and no error text.

| Code | Meaning |
|---|---|
| `store_unavailable` | The store failed: an I/O error or a lock error in the files of the task, or in the session file of the runner. The error is in the server log. |
| `overloaded` | An admission limit is reached. |
| `slow_store` | A store step took longer than 5 s. |

An error in the files of one task affects only the runner of that task.

A runner that gets a `503` waits at least the time of `Retry-After`. See
[How the runner waits](#how-the-runner-waits). It does not ask for a renewal.

## 401 and 503

A store failure never gives `401`. The gates answer `503` when they cannot
read the credential or the task. Only a missing or mismatched credential
gives `401`.

A credential lives 15 min from its issue or its last renewal. The runner
renews it when 5 min are left. A stall of the control plane can last longer
than the lifetime. The credential then expires during the stall. After the
stall the runner gets `401`, because the credential expired. This is the
normal case of an expired credential. The runner renews. The renewal gate
accepts a credential up to 24 h after it expired.

A credential that expired more than 24 h ago cannot renew. The runner reads
its credential file again after each `401`. A credential that its controller
mounted meanwhile is used then.

## The heartbeat that changes nothing

A runner sends a snapshot at least every 30 s, also when nothing changed.
The control plane absorbs such a heartbeat. A snapshot is a heartbeat when
all these are true:

- It comes from the same launch and the same incarnation as the stored
  snapshot.
- Its sequence is higher than the stored one.
- Its content is equal to the stored content. The sequence, the observation
  time and the `since` time of the attention items are not compared. An
  attention item is compared by its kind and its target.
- The update would change nothing that the control plane derives: the safe
  point generation, the slot release deadline, the usage wait, the gate that
  the task follows, the queued answers that become obsolete, and a held gate
  exit.

For a heartbeat the control plane does this:

- It adds no event to the task history. The history has no `RunnerReported`
  line for it.
- It writes no task record.
- It does not wake the long-polls of the task or the controllers.
- It does no slot release check.
- It answers `200` with `applied: false`.

The stored sequence stays at the last applied snapshot.

A heartbeat that reports a usage wait that the record does not hold yet is
not lost. The control plane plans the wait, and the answer says
`applied: true`.

The runner is still live for the control plane. The control plane writes the
last contact time in the session file of the runner, which is not the task
record. It does this for these requests: snapshot, poll (at its start and at
its end), renewal, the six read uploads and the material upload. It does not
do it for usage reports, acknowledgements, material reads and the launch spec.

A runner is live when the control plane heard it within 90 s. The control
plane takes the newer of the last contact and the last applied snapshot. The
loss of a runner is detected as before.

## The snapshot size limit

The snapshot route takes a body of 8 MiB (8 388 608 bytes) at most. The route
reads the body itself. It answers `413` with no body for a larger one. The
task record keeps the last good snapshot.

The runner does not check the size and does not make a snapshot smaller. It
sends each snapshot. The client of the runner reads `413` on the snapshot
route as the request error `snapshot_too_large`. The runner then logs a
warning. The warning has the code `snapshot_too_large`, the snapshot sequence
and the event cursor, and the text that the control plane refused the
snapshot. The runner handles the failure as any other failed request, with
backoff, and sends the snapshot again after the wait.

The server logs a warning for each `413`. The warning names the task, the
kind `snapshot` and the limit.

A snapshot grows with the timeline of the task. A measured snapshot grows by
173 bytes for each event. The limit is thus reached at about 48 500 events.
The earlier release took only 2 MiB, about 12 000 events.

A runner has 10 s for one request. Sending 8 MiB in 10 s needs a link of
about 7 Mbit/s. On a slower link the request times out before the limit is
reached.

Before the timeline left the task record, a stored snapshot near the limit
had a cost for every read of the task records, also the reads of other tasks.
A snapshot of 8 384 598 bytes took 14.5 MB in the record on disk. In a release
build the owner task list took about 40 ms with that record. One read of the
controller commands took about 190 ms. With three tasks that report a timeline
of about 5 MiB each second and fifty archived tasks, the task list took a
median of 2.3 s and read 572 MB.

Two things hold events of a task, and they differ:

- The timeline in the snapshot. Nothing cuts it while the task lives, so the
  snapshot of a task never gets smaller. The control plane keeps it out of the
  task record: `steps.json` holds the step headers and `history-{n}.jsonl` the
  event links and the ids of each step. A report appends only the links above
  the highest stored one; it writes the history file again only when an older
  link changed. The task list and the scans read neither file. Archive keeps a
  trimmed copy of the step headers in the record and deletes the history file,
  and an archived task moves into the archive folder. It costs the reads of
  active tasks one line of the archive index.
- The event log of the control plane (`events/` in the task directory). Archive
  deletes all of its events except the last one, when the task becomes
  `Archived`. The last event stays because it is also in the record, and the
  startup repair expects it in the log. A task archived by an earlier release
  has its old events deleted at the next start of the server. The log of an
  archived task thus starts at a sequence above 1; the log of any other task
  must start at 1.

Archive also deletes the workload and its storage, with the runner's own event
log.

## A task whose snapshot goes over the limit

For such a task the rule "the next report carries the latest state" does not
hold. The timeline only grows, so every new snapshot is over the limit. The
control plane reads the state of the task only from the last stored
snapshot. For the control plane the task stops at that snapshot:

- The control plane never sees that the workflow ended. The task keeps its
  slot. With the default limit of 1 concurrent task, every other task waits.
- An owner cannot answer a new input request. The request is not in the
  stored snapshot, so the answer gets `409` `obsolete_input`.
- A pause does not complete. The runner sends its safe-point snapshot, the
  control plane refuses it, and the runner sends it again. It has no
  deadline.
- A task that runs looks live to an operator. Its runner keeps polling, and
  each poll refreshes the last contact. The control plane applies none of its
  snapshots.

The warnings are the signs of this case. The server warns for each refused
snapshot, and the runner logs `snapshot_too_large` each time its backoff
ends.

### The workaround and its limits

No step inside Narsor frees the slot of such a task. There is a workaround
outside Narsor. It does not free the slot either. It gives the other tasks
room. What follows is what the tests show. Only that is stated here.

**What does not free the slot**

- Archive is refused with `409` `action_unavailable` at every stage: while the
  task runs, after a pause request, when the task is interrupted, and after
  the resume limit.
- Stop of a task that never had a snapshot applied is refused with `409`
  `operator_command_refused` and the reason "the task's runner has not
  reported yet".
- Stop of a task that reported earlier is accepted as a pause request. The
  task stays `PauseRequested` and holds its slot. A plain Pause of the owner
  does the same.
- In each case the queued task gets no slot.

**Ending the workload of the runner by hand**

An operator ends the workload of the runner outside Narsor. The controller
then reports the workload as gone.

- After a Stop or a Pause: the task becomes `Interrupted` and holds its slot.
  No automatic resume is planned. The operator must resume it by hand. This
  was not tested.
- On a task that runs, with no Stop: the task becomes `Interrupted` and holds
  its slot. An automatic resume is planned. Each resume starts the task on
  the same storage. The task reaches `Running` with no new snapshot applied.
  The queued task gets no slot. This repeats for 5 resumes. The 6th loss uses
  up the resume policy. The task then shows the state `Error`, still holds
  its slot, gets no further resume, and Archive is still refused.
- The default delays before the 5 resumes are 0 s, 30 s, 2 min, 10 min and
  30 min. The tests use no delay.
- A runner that was ready for 10 min or more before its loss starts the
  count anew (see the resume policy in
  `crates/narsor-engine/src/orchestration/resume.rs`). The tests end each
  runner at once. They do not test this. An operator who waits longer than
  10 min after a runner became ready does not reach `Error` this way.

**Raising the limit of concurrent tasks by one**

This admits the queued task. The frozen task keeps its slot. To raise the
limit, use the task-limit dialog of the web UI or the *Limit* item of the
view menu in the TUI. Both last until the server restarts. Or raise
`server.max_concurrent_tasks` in the daemon configuration.

The frozen task keeps its slot, its record and the scan cost of the record for
good.

**Not tested**

- The Restart action of the owner.
- A manual resume of an `Interrupted` or `Error` task.
- Any other owner action that might free the slot.
- A server with the slot release on. The tests switch it off. That release
  follows the execution state in the last stored snapshot.
- The tests model the refusal: after the first launch, no snapshot is
  applied. They do not send an 8 MiB body.

## The rules that stay

- **Work never waits for the control plane.** One decision is the exception.
  After an unexpected loss, the runner changes nothing until it reaches the
  control plane and learns whether the owner or the resume policy chose to
  resume.
- **A failed report is not sent again.** The next report is built from
  storage and carries the latest state. A task whose snapshot is over the
  limit is the exception.
- **Usage reports go one at a time.** The runner keeps the latest report of
  each harness. It does not retry a failed report.
- **The control plane refuses or ignores a stale, reordered or redelivered
  snapshot:**
  - The same sequence and the same content: nothing changes (`applied: false`).
  - The same sequence and other content: `409` `stale_snapshot`.
  - A lower sequence from the same incarnation, or an event cursor that goes
    back: `409` `stale_snapshot`.
  - A snapshot of a replaced launch, or of an archived task: `401`.
- **Acknowledgements and uploads are safe to repeat.** A second
  acknowledgement of an input, a command or a material changes nothing.

## How the runner waits

After the *n*-th failure in a row (the first is 1), the runner computes a
base wait:

```text
b = min(retry_max, retry_min * 2^(n-1))
```

The defaults are `retry_min` 500 ms and `retry_max` 30 s. The base is 0.5 s,
1 s, 2 s, 4 s, 8 s, 16 s, and then 30 s.

The wait uses equal jitter:

```text
jittered = b/2 + random(0, b/2)
```

When the answer has a `Retry-After` of `r` seconds, `r` is a lower limit:

```text
wait = max(r, jittered) + random(0, r/2)
```

The added part keeps runners that got the same answer at the same moment from
coming back together. With `r` = 5, the wait for an early failure is between
5 s and 7.5 s.

Other rules:

- The runner uses a `Retry-After` of at most 3 600 s. It reads whole seconds
  only. A date or other text is ignored.
- A `503` without the header (an older server) gives the jittered wait.
- The next failure takes the next step of the series.
- The material delivery has its own failure count and its own wait. It uses
  the largest `Retry-After` of the materials that failed.
- A usage report has no retry. A `503` only drops the report.

## When the other side is slow or away

**The control plane is slow or away.**

- The runner goes on with its work. Engine passes do not wait for the control
  plane.
- Each request times out as the table of time limits says. The runner backs
  off. It does not queue its reports.
- During a send of a snapshot, which takes up to 10 s, the control loop of the
  runner waits. It starts no poll and no second snapshot in that time. The
  work of the engine goes on.
- A runner that was told to pause sends its safe-point snapshot until the
  control plane takes it. It has no deadline.
- After the control plane returns, the next report carries the latest state
  from storage. A credential that expired meanwhile is renewed, as the
  section "401 and 503" says.

**The runner is slow or away.**

- The control plane never calls a runner. It keeps what a runner must get (an
  owner answer, a command, a material, a read request) on the record or in
  memory, and delivers it at the next poll.
- After 90 s without contact the runner shows as `stale`.
- An owner command for a live task whose runner is stale is refused with
  `409` `operator_command_refused`.
- A read that needs the runner answers "runner unreachable" for a stale
  runner. For a live runner it waits up to 20 s for the upload.
- A task is lost when its controller reports the workload as gone. A stale
  runner alone does not do it.

**Different tasks.** A report of one task never waits for the report or the
lock of another task. One exception stays. A snapshot taken at a safe point
that a lowered task limit asked for makes the control plane decide first
whether the stop is still wanted. That decision takes the schedule locks and
reads the load of all tasks.

## Changes to the contract

A change to `/runner/v1` is additive. A new field, header, code or answer
must not break a runner or a server of the earlier release. The update order
is: the server first, then the runners. See
[Update to the runner report contract](../operations/updates.md#update-to-the-runner-report-contract).

- A runner of the earlier release reads `503` as a failed request. It backs
  off and ignores `Retry-After`. It reads `413` as a failed request.
- A runner of this release talks to a server of the earlier release. It gets
  no `Retry-After` and uses the jittered wait. It reads the `413` of the
  earlier limit of 2 MiB as `snapshot_too_large`.

A change that is not additive needs the decision of the owner of the project.

## What the owner views show

After the control plane absorbs heartbeats, the stored snapshot of an idle
live task gets old. The owner views show the last contact instead. They take
the newer of the last contact and the last snapshot. The CLI, the TUI and the
web UI label the runner line "last contact" (the web UI and the TUI use the
Polish words "ostatni kontakt"). The CLI timeline and conversation lines and
the progress clock of the TUI use the same time. Without a contact time the
views fall back to the time of the snapshot.

The task history of an idle task has fewer `RunnerReported` lines. A line
appears only when a snapshot changes something.

## Known residual

An absorbed heartbeat leaves the stored sequence at the last applied
snapshot. A late snapshot could have a sequence that is higher than the
stored one but lower than the sequence of an absorbed heartbeat. The control
plane could apply such a snapshot. This needs the network to reorder two
requests of one runner. The runner sends one snapshot at a time, so it does
not happen in normal use.
