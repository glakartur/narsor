---
title: Owner reads that do not pay for task history - Plan
type: fix
date: 2026-12-03
topic: owner-reads-cost-of-task-history
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Owner reads that do not pay for task history - Plan

## Goal Capsule

- **Objective:** On a local server, the operator's task list and task commands answer within the 800 ms client limit. This stays true as tasks run longer and as the Historia grows. When a request is slow, the server log says where the time went.
- **Product authority:** The repository owner. The agent wrote this plan without a dialogue: the owner sent only the TUI problem log and the line "nadal są problemy z odczytem danych z serwera". Each decision the agent took alone is an `A<n>` entry in Key Decisions and a resolved `[A<n>]` thread on the pull request. Reopen a thread to change its decision.
- **Means:** A server warning for slow owner requests lands first (KTD1). Then each task keeps a small `task.json`, a step-header file and an append-only history file (KTD2, KTD3), and an archived task moves to an archive folder with a small index (KTD5, KTD6). The server converts a v0.45.0 store once at start (KTD8).
- **Open blockers:** None. The owner answered Q1 and Q2 on 2026-12-03 (option 1 for each): each task keeps its state, its step headers and its event history in files of their own, and archive deletes the history file (R10). In the Q2 thread the owner also proposed to keep archived tasks in a folder of their own, so that no read of active tasks opens them. The plan adopts that proposal (R11, A9, A10). Implementation may change the store format.
- **Execution profile:** One pull request: #170, on the branch `narsor/ce-20261203-174830`. Code in `crates/narsor-engine`, `crates/narsor-store`, `crates/narsor-server` and `crates/narsor-model` (`RunnerSnapshot::repeats`), tests in the same crates and in `tests/integration`, and documentation in `docs/operations/updates.md` and `docs/dev/`. No owner API, runner API or client change (R7).
- **Stop conditions:**
  - The load test of U2 shows that today's code already meets AE1 and AE3. Stop before U3, record this in the pull request, and wait for R1 data from the live store (Dependencies / Assumptions).
  - A change would alter the content or shape of an owner API answer or the meaning of the stream cursor (R7).
- **Who finishes:** `ce-work` implements U1–U8 and runs the Verification Contract. The owner reviews the pull request and runs the 30-minute TUI problem log of the Success Criteria on the live store.
- **Product Contract preservation:** Requirements, Acceptance Examples and Key Decisions unchanged. Facts corrected, no scope change: the Problem Frame table now shows that task details and task commands read every task too, and the last item of Dependencies / Assumptions now records that archived tasks still get writes. The note that Q1 and Q2 are closed moved from A8 to A7, where it belongs. The questions under "Deferred to Planning" now point to the KTDs that answer them.

---

## Product Contract

### Summary

Make the cost of the task list, of the other control-plane scans and of task commands independent of how long each task's history is and of how many tasks are archived. First add a server-side warning for slow owner requests, so that the cause on the live store is measured and not only inferred.

### Problem Frame

The problem log comes from v0.45.0, which is the current `main` (`62dd800`). It already has both earlier fixes for control-plane stalls: #167 (runner requests on the blocking pool, admission, no write for an unchanged heartbeat) and #168 (old control-plane events of archived tasks are deleted). In 30 minutes, with 3 active and 6 finished tasks in the list, the TUI logged:

- 12 timeouts of `GET /control/v1/tasks?archived=false` at the 800 ms client limit (`crates/narsor-api-client/src/api/client.rs:101`), in bursts of 2 to 4 within a few seconds.
- 1 timeout of `POST /control/v1/tasks/{id}/operator-commands` (`sync_base`) at 801 ms.
- 2 "runner nie odpowiada" notes in the Events tab: a relayed read that the runner did not answer within 3 s (`src/tui/task_app/detail.rs:640-655`).
- 2 "oczekiwanie zniknęło" warnings and 1 "to zadanie na nic nie czeka" warning from the answer panel (`src/tui/task_app/panel/app.rs:84-136`).

The client log cannot show where the server spent the time. The server logs a slow request only for runner requests (`crates/narsor-engine/src/controller_protocol/service/runner_channel/admission.rs:240`), never for owner requests.

The code shows a cost that grows with task history. This is an inference from the code. Nobody measured it on the live store, and the agent had no access to it.

- Every owner task list loads and parses the full record of every task, archived tasks included, before it filters (`crates/narsor-engine/src/controller_protocol/service/tasks/lookup.rs:33`, `crates/narsor-engine/src/orchestration/store.rs:293-297`). The `archived=false` filter does not skip that read.
- A task record holds the runner's last snapshot, and the snapshot holds the whole timeline with one link per event (`crates/narsor-engine/src/orchestration/model.rs:1069-1081`, `crates/narsor-protocol/src/api/timeline.rs:218-220`). A snapshot may be up to 8 MiB, about 50 000 events (`crates/narsor-protocol/src/controller/relay.rs:272`). The record is pretty JSON (`crates/narsor-store/src/atomic.rs:64`), so on disk it is almost twice as large.
- An archived task keeps that full snapshot in its record, next to the trimmed copy for the Historia (`crates/narsor-engine/src/orchestration/control_plane.rs:1376-1381`). Each archived task adds its whole history to every scan, permanently.
- The same full scan runs in at least ten other places: the scheduler, auto resume, usage resume, slot release, backend limits, the controller commands wake, observers and readers (`crates/narsor-engine/src/controller_protocol/service/scheduling/`, `crates/narsor-engine/src/orchestration/scheduler.rs:117-283`). They compete with owner requests for CPU and disk.
- Every write of a task record first reads and parses the previous record, then writes the whole record with fsync (`crates/narsor-engine/src/orchestration/store.rs:170-181`). A busy runner reports up to once a second. A task command waits for the task lock behind that work, which fits the `sync_base` timeout.

The #167 plan saw this cost and ruled it out of its scope ("Owner API performance that does not depend on runner traffic"; A22 in `docs/brainstorms/2026-12-02-control-plane-stalls-runner-report-contract-requirements.md:401`). Its one measurement used one 14.5 MB record, no other tasks and no concurrent writes. The task list then took about 40 ms in a release build. That does not exclude the live case: many records, archived ones included, while runners rewrite their records each second.

**What archived tasks cost each read.** The owner asked this in the Q2 thread. The answer comes from the code. Nobody measured it.

| Read | Direct cost of archived tasks | Indirect cost |
|---|---|---|
| Task list, `archived=false` | It reads and parses the full record of each archived task, and then drops it (`lookup.rs:33-43`). The cost grows with the number of archived tasks and with the history each one keeps. | The scans below. |
| Task details, task command | Each one summarizes the task, and the summary gets the task's queue position from every task of its backend, archived tasks included (`summary.rs:16-21`, `crates/narsor-engine/src/orchestration/scheduler.rs:511-537`). An owner command also counts the capacity in use over all tasks (`scheduler.rs:311-356`). So `sync_base` and `GET /tasks/{id}` read the full record of every task one to three times. | The scans below. |
| Timeline | None. It reads only the record of its task (`lookup.rs:121-128`). The timeline of a long active task still costs its own history. | The scans below share the CPU, the disk and the blocking thread pool with this read. |
| Executions view (`GET /control/v1/executions`) | It reads the full record of every task of the owner, archived tasks included, and uses only the start and end of each step (`executions.rs:72-80`, `:109-121`). | The scans below. |
| Periodic scans (scheduler and the others) | Each one reads the full record of every task. Some do it while they hold the global schedule lock (`scheduler.rs:112-117`, `:237-239`), and task creation does it under the backend schedule lock (`control_plane.rs:155-156`). | A request that needs one of these locks waits until the scan ends. |

So archived tasks slow the task list, task details and task commands directly, and the timeline only indirectly. Planning found the direct cost of details and commands in the code; the first version of this table missed it. Whether they are *the* cause of the timeouts in the log is not known. A single 14.5 MB record took about 40 ms (#167). A store with many archived tasks, three runners that rewrite their records each second and ten periodic scans can cost much more, but no one measured that. R1 and R2 exist to measure it (A3).

**Why reads of active tasks open archived tasks today.** The owner asked this in the Q2 thread: "Po co dla każdego pobrania listy tasków mamy czytać wszystkie zarchiwizowane wcześniej taski?" Archived tasks sit in the same folder as active tasks (`{state}/orchestration/tasks/{task}/`, `crates/narsor-engine/src/orchestration/store.rs:4-16`), and one function lists all of them (`store.rs:293-297`). The code uses archived tasks for these reasons only:

- The `archived=false` filter runs after each record is read (`lookup.rs:33-43`).
- The stream cursor of the task list holds the revision of every task of the owner, archived tasks included (`lookup.rs:20-23`, `crates/narsor-controller-client/src/wire.rs:117`). The event catch-up of the stream also opens every task (`crates/narsor-engine/src/controller_protocol/service/tasks/history.rs:73`).
- A new task's queue number is the highest number over all records plus one, archived records included. The code keeps archived records for this reason ("archive keeps a tombstone", `crates/narsor-engine/src/orchestration/control_plane.rs:152-161`).
- Startup recovery opens every task (`control_plane.rs:1132`).

The other periodic scans read archived tasks only to skip them. The observers treat an archived task like a deleted task (`crates/narsor-engine/src/controller_protocol/service/observers/entries.rs:18-21`). The reader-lease pass filters archived tasks out (`crates/narsor-engine/src/controller_protocol/service/reads/reader.rs:121-136`). The queue position and the capacity count of a summary or a command also read archived tasks only to skip them. Three more uses need a little data of archived tasks: the order of backends in the list (the lowest queue number of each backend, `crates/narsor-engine/src/orchestration/store.rs:298-314`), the position key of a new task (above every key of its backend, `control_plane.rs:164-169`), and the refusal of an archived task as the anchor of a move (`scheduler.rs:380-405`). No reason needs the full record of an archived task. The cursor, the queue number and these uses need only the task id, the owner, the backend, the revision, the queue number and the position key.

---

### Requirements

**Diagnosis**

- R1. The server logs one warning for each owner request that takes longer than half the owner client limit, with the request kind and the task, when there is one.
- R2. The warning of R1 says how the time divides between reading task records, waiting for a task lock and the rest, and how many records and bytes the request read.

**Read cost**

- R3. The time of the owner task list does not grow with the length of any task's history.
- R4. The owner list of tasks that are not archived opens no file of an archived task. What it still needs from archived tasks (their revisions for the stream cursor) costs a small fixed amount per archived task, whatever the length of the task's history (A10).
- R5. The other control-plane scans that read all tasks meet R3 and R4 as well. The owner's executions view is one of these scans (A8). Task commands, the periodic scans and startup recovery open no file of an archived task. The Historia (the list with `archived=true`) and the executions view read only the small files of archived tasks: never their history.

**Write cost**

- R6. The time a runner report holds a task's lock does not grow with the length of the task's history. A task command (for example `sync_base`) then waits at most a bounded time for that lock.

**Store layout** (the owner's answers to Q1 and Q2, and the owner's proposal in the Q2 thread)

- R10. Each task keeps three kinds of data in files of their own: the task state (`task.json`), one header row per step, and the history that grows with each event (event links, attempt ids, session ids). Archive deletes the history file. The update deletes it once for the tasks archived before it.
- R11. An archived task leaves the folder of active tasks and moves to an archive folder. The update moves the tasks archived before it. A crash during the move leaves the task readable, in one folder or the other, and the next start completes the move (A9).
- R12. A new task never gets the queue number of an archived task, and the stream cursor keeps the revisions of archived tasks. Both come from data that does not require opening the files of each archived task (A10).

**Compatibility**

- R7. The owner API answers keep their content and shape, and the stream cursor keeps its meaning. Clients need no change.
- R8. A store written by v0.45.0 keeps working after the update. Its active and archived tasks show in the list, and their history and Historia views show what they showed before.
- R9. `docs/operations/updates.md` states whether the update can be rolled back and what a rollback needs.

---

### Acceptance Examples

- AE1. **Covers R3, R4, R5.**
  - **Given:** A store with 3 tasks whose runners each send a snapshot every second, each with a timeline near 5 MiB, and 50 archived tasks, each archived with such a timeline.
  - **When:** A client reads the task list every 2 s for 5 minutes, in a release build.
  - **Then:** No read takes 800 ms or more, and the median read takes less than 200 ms (the A22 bar of #167).
- AE2. **Covers R4, R5, R11.** The same store with 5 archived tasks and with 50 archived tasks: the list of tasks that are not archived, `sync_base` and one pass of the scheduler open the same task files in both stores. The median time of that list differs by less than 10 %. The Historia shows 5 and 50 tasks.
- AE6. **Covers R11, R12.** A task is archived, and then a new task is created on the same backend: the new task's queue number is higher than the archived task's. A client that opens the stream with the cursor of a task list read before the archive receives the archive event once. A client that opens it with a cursor read after the archive receives nothing for that task.
- AE3. **Covers R6.**
  - **Given:** A task whose runner sends a snapshot every second with a timeline near 5 MiB.
  - **When:** The owner sends `sync_base` to that task 20 times.
  - **Then:** Each answer arrives in less than 800 ms.
- AE4. **Covers R1, R2.** A task list read that takes 500 ms leaves one warning with the request kind, the split of the time and the count of records and bytes read. A read that takes 100 ms leaves no warning.
- AE5. **Covers R8, R10, R11.** A store from v0.45.0 with 2 active and 3 archived tasks: after the update, the list shows all 5, the Events view of an active task shows the same events as before, and the Historia shows the same steps for each archived task. The 3 archived tasks are in the archive folder and have no history file.

---

### Success Criteria

- With the same load as the problem log (3 active and 6 finished tasks), a 30-minute TUI problem log on the updated server shows no `task list` timeout and no `operator-commands` timeout.
- When a timeout still happens, the server log has an R1 warning for the same moment, and that warning names the cause.

---

### Scope Boundaries

**Outside this work**

- "runner nie odpowiada" in the Events and Conversation tabs. A relayed read waits for the runner's next poll. The #167 owner deferred the runner's own responsiveness while it sends a snapshot (`docs/brainstorms/2026-12-02-control-plane-stalls-runner-report-contract-requirements.md:190-196`). Cheaper writes (R6) shorten that send. The success test still measures this symptom, but this work changes nothing in the relay (A1).
- The "oczekiwanie zniknęło" and "to zadanie na nic nie czeka" warnings. They report a change of the task's state, which can be correct, for example an answer from the web client. When R1 shows they follow a late list read, a follow-up handles them (A1).
- A change of the 800 ms owner client limit (A2).
- A metrics stack. The repository has none. The R1 warning is the operator's signal (A3).
- The 10 s limit of remote clients (`crates/narsor-api-client/src/api/client.rs:106`).
- A slow-step warning for the catch-up of the event stream (`crates/narsor-server/src/controller_protocol/http.rs:864`, `:919`). Considered and not built: the stream has no client limit, and R1 covers requests. A follow-up adds it when R1 data points at the stream.

**Deferred for later**

- Fewer full scans. Merging the ten periodic scans into one shared pass is a larger change. R5 only makes each scan cheap.

---

### Key Decisions

- **A1. Scope is the owner task list, task commands and the scans they compete with.** The relayed-read note and the answer-panel warnings stay outside this work. Governs R3–R6. Not taken: the runner relay, because the #167 owner deferred the runner's responsiveness during a send. Not taken: the panel warnings, because they can be correct behavior and nothing shows that they follow a server fault.
- **A2. The 800 ms owner client limit stays.** It is the bar for this work, not the fault. Not taken: a longer limit for list reads. A longer limit hides a slow server, and it makes each failed key-path call wait longer (`crates/narsor-api-client/src/api/client.rs:96-100`).
- **A3. Measure on the server first, and fix second.** R1 and R2 land before or with the fix, so the next problem log can confirm the cause on the live store. Governs R1, R2. Not taken: a fix without measurement, because the cause is inferred. Not taken: timings added to the client problem log, because the client cannot see the split inside the server.
- **A4. The threshold of R1 is half the owner client limit (400 ms).** A request over it uses half of the operator's budget. Not taken: the full 800 ms, because the client has then already given up and the warning comes too late to show a trend. Not taken: a configurable threshold, because nothing needs it now. Planning may change the number. The rule "half the client limit" stays.
- **A5. The success bar is the A22 bar of #167: a median under 200 ms in a release build under the AE1 load.** Governs AE1. Not taken: a bar at 800 ms. A median at 800 ms fails half the reads.
- **A6. A new plan, not an edit of the #167 plan.** The #167 plan shipped, and it put this cost out of its scope. Not taken: reopening that document, because its Product Contract describes shipped work.
- **A7. The owner's proposal in the Q2 thread became the recommended option of Q1, and Q1 and Q2 stayed open until the owner answered.** The owner wrote: "Może powinniśmy od razu zapisywać różne dane w różnych plikach, aby nie trzeba było ich potem przycinać - wystarczy plik wyciąć?" The recommended option of Q1 now keeps the history in files of its own from the start, and Q2 asks only whether archive deletes the history file. Not taken: read the proposal as the final answer and resolve Q1 and Q2. It is written as a question ("Może"), and it changes the stored data format and the rollback, which only the owner decides. Not taken: keep the earlier wording of Q1. It did not say where the history goes, and the owner's proposal says it more clearly. The owner then confirmed option 1 of Q1 and option 1 of Q2 (2026-12-03), so both are closed (R10).
- **A8. The owner's executions view counts as one of the scans of R5.** It reads the full record of every task of the owner, but it uses only the start and end of each step (`crates/narsor-engine/src/controller_protocol/service/tasks/executions.rs:72-121`). With the layout of Q1 option 1, it reads only the small step-header file of each task. Not taken: leave the view out of scope. Its cost then keeps growing with history, and it shares the server with the task list.
- **A9. Archived tasks move to an archive folder, without a new question.** The owner proposed this in the Q2 thread: "A co z wyniesieniem archiwum tasków do osobnego folderu?" The plan adopts it as R11. Q1 already changes the store format, and the update converts the store once at start, so the move adds no new rollback cost: a rollback needs the same backup (R9). The code reads archived tasks only for the reasons in "Why reads of active tasks open archived tasks today", and none of them needs the full record. Not taken: open a Q3 and wait. The owner asked why every list reads archived tasks, and the code gives no reason that needs the full record. Not taken: keep archived tasks in place and rely on the small files of R10. Each scan would still open one file per archived task, so its time would grow with the archive.
- **A10. The stream cursor and the queue number keep counting archived tasks (R12).** Their values come from data that is small per archived task, without opening the files of each archived task. Not taken: leave archived tasks out of the cursor of the list of active tasks. That changes the meaning of the cursor (R7): a client that opens the stream with such a cursor receives again the last event of each archived task. Not taken: number new tasks from active tasks only. A new task could then get the queue number of an archived task. Planning chooses the form of that data (for example, an index of the archive folder or a counter file).

---

### Dependencies / Assumptions

- The cause in the Problem Frame is inferred from the code. Planning starts with tests that reproduce AE1 and AE3 on today's code. When such a test passes on today's code, record in the pull request that this inferred cause was not reproduced, and wait for R1 data from the live store before the store format changes.
- The agent assumes that the live store holds archived tasks with long timelines. The problem log does not show the size of the store or the number of archived tasks.
- The code has no path that brings an archived task back. Planning found that an `Archived` task still gets writes: a repeated archive command commits a receipt and a new revision, and a controller `Status`, `LossConfirmed` or `ResourcesDeleted` report that is not an exact redelivery commits too (`crates/narsor-engine/src/orchestration/lifecycle.rs:45`, `:79`, `:102`, `:105`; `control_plane.rs:965-968`). The test `repeating_archive_converges_on_the_tombstone_and_keeps_the_audit_trail` (`tests/integration/orchestration.rs:787-830`) keeps this behavior. R11 does not need a read-only archive: a task in the archive folder keeps its lock and takes these writes, and each write updates its index row (KTD5, KTD6, A15).

---

### Outstanding Questions

**Answered by the owner** (2026-12-03, kept for the record)

- Q1. Does the store keep each task's history in files of its own, apart from the task record?
  - **Today.** Each task has one record file, `task.json`. It holds the task state that scans and commands need (state, queue, assignment, the small fields of the last runner snapshot) and the whole timeline of the last runner snapshot. The timeline has one row per step and one link per event, so it grows with each event (up to 8 MiB, about 50 000 events, `crates/narsor-protocol/src/controller/relay.rs:272`). The file is pretty JSON, so on disk it is almost twice as large. Each scan reads and parses all of it for every task. Each runner report reads the previous record, then writes the whole record again with fsync, under the task lock (`crates/narsor-engine/src/orchestration/store.rs:170-181`).
  - **Options:**
    1. **(Recommended; the owner's proposal from the Q2 thread, A7) Three files per task from the start.** `task.json` keeps only the task state, without the timeline. It stays small, and scans, the task list and commands read only it. A step-header file holds one row per step (labels, status, times, usage, cost, decision fields). It grows with the number of steps, not with the number of events. The Historia, the executions view and the timeline view read it. A history file holds what grows with each event and what archive makes useless: the event links, the attempt ids and the session ids. Only the timeline view of an active task reads it. Archive then trims nothing: it deletes the history file (Q2). The server converts an existing store once, at start. An older build cannot read a converted store, so a rollback needs the backup taken before the update (`docs/operations/updates.md` says so, R9). This meets R3–R5. R6 also needs a history write that does not grow with the history (Deferred to Planning).
    2. **Keep one file per task, and add an in-process cache of parsed records.** A scan then parses only the records that changed since the last scan. There is no format change, and a rollback needs nothing. But a busy task is parsed again after each report, archived tasks still cost memory, and each report still rewrites the whole history under the task lock. R6 stays unmet.
    3. **Both.** This costs the most to build. It helps only when a measurement shows that the cache adds a gain to option 1.
  - **Question:** Do you confirm option 1?
  - **Answer:** Option 1 (R10).
- Q2. Does archive delete the history file of a task?
  - **Today.** At archive the record keeps the full runner snapshot, timeline included, next to the trimmed copy that the Historia shows (`crates/narsor-engine/src/orchestration/control_plane.rs:1376-1381`, `crates/narsor-engine/src/orchestration/model.rs:1084-1110`). The Historia and the executions view use only the trimmed copy (`crates/narsor-engine/src/controller_protocol/service/tasks/history.rs:15-27`). The event links of the full timeline point into task storage that archive deletes, and #168 deletes the old event files. So no view shows that part of an archived task.
  - **Options (with Q1 option 1):**
    1. **(Recommended) Yes.** Archive deletes the history file. The conversion of Q1 does the same for the tasks archived before the update. The Historia and the executions view show what they show today, because they read the step-header file. Lost: the event links, attempt ids and session ids of archived tasks. No view shows them today.
    2. **No.** The history file of an archived task stays on disk. Scans do not read it, so it costs only disk space. Keep it only when somebody reads these files by hand.
  - With Q1 option 2 the question keeps its earlier form: does archive drop the timeline from the stored runner snapshot of the record, and does the update do so once for the tasks archived before it?
  - **Question:** Do you confirm option 1?
  - **Answer:** Option 1 (R10). The owner also proposed to keep archived tasks in a folder of their own. The plan adopts that proposal (R11, A9).

**Answered by planning** (the KTDs of the Planning Contract own the answers)

- The revision of each task for the stream cursor: from the small `task.json` of an active task and from the archive index for an archived task (KTD6, KTD7).
- The history write under the task lock: an append of what is new, with a full rewrite only when the stored history and the report disagree (KTD3).
- The file names and which field goes where: `task.json`, `steps.json` and `history-{n}.jsonl` (KTD2).
- The archive folder, the form of the data of R12 and the order of the move: `{state}/orchestration/archive/{task}/`, `archive/index.jsonl`, and the move order of KTD5. The lock file and the runner credential move with the folder (KTD5).
- A read by task id looks in the folder of active tasks first, then in the archive folder (KTD5).
- `task.json` and `steps.json` stay pretty JSON. The history file is compact JSON, one line per entry (KTD2).
- The per-task session-file reads in the summary stay as they are. Each one is a small file. The R2 warning counts them with the record reads, so a later problem log shows whether they matter (KTD1).
- R1 measures with one wrapper for all owner routes (KTD1).

---

### Sources / Research

- The TUI problem log of 2026-12-03 10:25–10:55 UTC, v0.45.0, local connection, attached by the owner to the request.
- `docs/brainstorms/2026-12-02-control-plane-stalls-runner-report-contract-requirements.md`: A22, its 200 ms bar and the measurement of PR #167.
- `docs/dev/runner-report-contract.md`: the snapshot rules and the 8 MiB limit.
- `docs/solutions/logic-errors/tui-list-read-on-every-runner-report-2026-10-22.md`: the TUI reads the list on its period and after a change of a row, not after each report.
- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`: a stored record type has no `deny_unknown_fields`, so an old record loads and the next save drops a stale key. A store test pins that.
- `docs/solutions/conventions/single-integration-test-crate-and-lean-target-2026-11-01.md`: new integration tests go into `tests/integration/` as a module of `main.rs`, with temp dirs and no fixed ports.

---

## Planning Contract

### Key Technical Decisions

Each decision the agent took alone has an `A<n>` tag and a resolved `[A<n>]` thread on the pull request. Reopen the thread to change it.

- KTD1. **One wrapper for all owner routes measures and logs (R1, R2; A11).** A request-scoped counter in `narsor-store` adds the count, bytes and time of each file read (`read_json`, `read_json_capped` and the history-file read of KTD3), the bytes of each file write (atomic replace and history append), and the time of each lock wait (`FileLock::acquire`). `ProtocolService::run_blocking` (`crates/narsor-engine/src/controller_protocol/service.rs:337`) starts the counter on the blocking thread and returns it with the result. One middleware on `owner_routes` (`crates/narsor-server/src/controller_protocol/http.rs:213`) measures the whole request and logs one `tracing::warn!` when it takes 400 ms or more. The fields: the route template as the kind, the task id when the path has one, the total time, the time of record reads, of lock waits and of the rest, the count of files read and their bytes. The 400 ms is a server constant, with a comment that names the owner client limit (`crates/narsor-api-client/src/api/client.rs:101`) and A4. The warning follows the shape of the runner warning (`admission.rs:236-241`). The event stream stays open by design and has no client limit, so it gets no warning (Scope Boundaries). Not taken: a wrapper on each store route, because a new route would then come without it. Not taken: a `tracing` span per file read, because the server has no collector for spans and the log would get one line per file.
- KTD2. **Three files per active task (R10; A12).**
  - `task.json`: the `TaskRecord` as today, with no timeline in the stored runner snapshot. It holds small digests of the last timeline and the reference to the history file (KTD3). `record_version` goes from 3 to 4. It stays pretty JSON.
  - `steps.json`: the step headers. That is the timeline without the event links and without the attempt ids, execution ids and session ids of each step: positions with labels, status, times, error, harness, model, effort, usage, cost and decision fields, conversation state, the default position and the conductor usage. It grows with the steps, not with the events. It stays pretty JSON.
  - `history-{n}.jsonl`: what grows with each event and what archive makes useless: the event links and the ids of each step. Compact JSON, one entry per line.
  The timeline view merges `steps.json` and the history file. It shows what `served_timeline` shows today (R7). Not taken: the ids of a step in `steps.json`. They are small, but archive must then rewrite them, and Q1 put them in the history.
- KTD3. **A runner report appends to the history file and rewrites it only on disagreement (R6; A13).** `task.json` names the current history file (`n`) and the length of its valid part in bytes. It also keeps a digest of the stored links, of the stored step ids and of the stored step headers. Under the task lock, a report:
  1. cuts the history file back to the stored length, when a crash left more bytes. A file shorter than the stored length counts as a disagreement (below);
  2. appends one line with the links above the highest stored sequence and, when their digest changed, one line with the ids of the steps, and syncs the file;
  3. replaces `steps.json` only when the digest of the step headers changed;
  4. replaces `task.json` with the new length and digests. This write stays the commit point.
  When the links of the report do not extend the stored links (the runner relabelled an older event, or a new incarnation sent another history), the report writes a full new file `history-{n+1}.jsonl`, commits `task.json` with it, and then deletes the old file. A reader that holds the old file open still reads it whole. A reader that does not find the file that `task.json` names reads `task.json` again and retries once. The digests are computed before the lock is taken. The "unchanged snapshot" and "heartbeat" checks of `record_runner_snapshot_with` (`crates/narsor-engine/src/orchestration/runner_state.rs:138-165`) compare the snapshot without its timeline plus the timeline digest. Not taken: rewrite the whole history on each report, because the time under the lock then grows with the history (R6). Not taken: skip the history write when the timeline did not change, alone, because a busy runner changes the links on most reports.
- KTD4. **The store lists active tasks only, and callers ask for archived data by name (R4, R5; A14).** `OrchestrationStore::list_tasks` and `list_task_ids` read only the folder of active tasks. A task in `Archiving` stays there until it reaches `Archived`. The callers that need archived tasks call a separate function: the owner list with `archived=true` or without the filter, the executions view, the stream catch-up, the queue number and position key of a new task, the order of backends in the list, the archived-anchor check of a move, and the archived-task test of the materials recovery (`crates/narsor-engine/src/materials/store.rs:284`). The queue position and capacity count of a summary or a command need no change: they skip archived tasks already. `load_task` looks in the folder of active tasks first, then in the archive folder. So does the existence check of `create_task` (`control_plane.rs:143`), so that a create with the id of an archived task still gets today's conflict. Only the listing of `tasks/` checks the active folder alone. `served_timeline` reads `steps.json` and the history file through the store instead of the record. Not taken: a filter argument on `list_tasks`. The ten periodic scans would each have to pass it, and a scan that forgets it reads the archive again.
- KTD5. **An archived task moves to `{state}/orchestration/archive/{task}/` when it reaches `Archived`, and it stays writable there (R11; A15).** The step headers freeze when the task enters `Archiving`, as today: `archive()` (`control_plane.rs:1366-1386`) sets `archived_run.timeline` in `task.json` from the stored `steps.json`, shaped by `archived_timeline` (`crates/narsor-engine/src/orchestration/model.rs:1104-1123`). It is small, and no later runner report changes it. `served_timeline` keeps serving it for every archival task, `Archiving` included. Under the task lock, the mutation that sets `RunnerState::Archived`:
  1. writes `steps.json` from the frozen `archived_run.timeline`, commits `task.json`, deletes the history file and prunes the event log as #168 does;
  2. appends the index row (KTD6);
  3. renames the task folder into the archive folder. The lock file, the runner and reader credentials and the last event file move with it.
  A crash after step 1 or 2 leaves an `Archived` task in the folder of active tasks. It stays readable and writable there, and the next start does steps 2 and 3. A later write to an archived task (a repeated archive, a controller report) runs as today, with the task's lock and record in the archive folder, and appends a new index row with the new revision. `mutate` and `lock_task` find the task in the folder of active tasks first, then in the archive folder. After they get the lock, they check that the record is still in the folder they locked. When the task moved while they waited, they give the lock back and lock it in the archive folder. They never create an empty task folder, which `FileLock::acquire` does today for a missing parent (`crates/narsor-store/src/lock.rs:40-42`). `create_task` locks a new task with a separate call that may create the folder (`control_plane.rs:232`). Not taken: make the writes to an `Archived` task no-ops, because that changes the audit trail of commands that a test keeps (`tests/integration/orchestration.rs:787-830`), and only the owner can decide that. Not taken: move at `Archiving`, because the controller still removes the task's resources then and the runner can still report. Not taken: a copy and delete, because a rename on one file system is atomic and a copy is not.
- KTD6. **The archive index is one file of small rows (R12; A16).** `{state}/orchestration/archive/index.jsonl` has one compact JSON line per archived task: task id, owner, backend, queue number, position key, revision and archive time. A writer appends under `archive/index.lock`: it first cuts any bytes after the last line end, then appends and syncs the file. It appends at the move and at each later write to the archived task. A later write first creates the empty file `archive/pending/{task}`, then commits, then appends the row, then deletes the pending file; `recover` appends the row again for each task listed in `archive/pending/`, from its `task.json`. A reader takes no lock, skips a line it cannot parse and logs it once, and keeps the last row of a task id. A row is about 200 bytes, whatever the task's history (R4). Writes to archived tasks are rare, so the file grows with the archive, not with time. Not taken: a counter file, because the stream cursor needs the revision of each archived task (A10). Not taken: a marker file per archived task, because a scan then opens one file per archived task.
- KTD7. **The index answers what reads of active tasks need from archived tasks (R4, R12).** Each read that combines the two lists the folder of active tasks first and reads the index second, and keeps one entry per task id, with the higher revision. A task that moves between the two reads is then seen at least once.
  - The queue number of a new task is the highest number over the active tasks and the index, plus one. The position key of a new task also counts the index rows of its backend (`crates/narsor-engine/src/orchestration/control_plane.rs:152-168`).
  - The owner list adds the revisions of the owner's index rows to the stream cursor (`crates/narsor-engine/src/controller_protocol/service/tasks/lookup.rs:31-44`).
  - The stream catch-up opens an archived task only when the client's cursor is below the task's revision in the index (`crates/narsor-engine/src/controller_protocol/service/tasks/history.rs:63-91`, AE6).
  - The owner list orders backends by the lowest queue number of each backend over the active tasks and the index, as today (`store.rs:298-314`, R7).
  - A move whose anchor is an archived task is refused, as today, from the index (`scheduler.rs:380-405`).
  - The Historia takes the archive time and order from the index, and opens only `task.json` of each archived task of the owner (R5).
- KTD8. **The server converts a v0.45.0 store at start, task by task (R8, R10, R11; A17).** The conversion runs in `ControlPlane::recover`, which runs before the API serves (`crates/narsor-server/src/runtime.rs:126`, `serve` at `:191`). It follows D84, which bumped the record version in the server (`docs/operations/updates.md:242-277`). A version 1 or 2 record first gets the queue-key migration of today (`store.rs:318-389`). An archived record that this build cannot read (found from its raw JSON, as `skip_unreadable_archive` does, `store.rs:391-418`) moves to the archive folder as it is, with no conversion and no index row, and the conversion logs it once. Scans then leave it out as today, but without opening it, and the archived listing skips it with today's warning. For each task with a version 3 record, under the task lock, it writes `steps.json` and, for a task that is not archival, the history file from the timeline in the record. Then it commits `task.json` as version 4. For an archived task it takes the steps from `archived_run.timeline`, or else trims the reported timeline as `served_timeline` does today, writes no history, and then moves the task (KTD5). The commit of `task.json` is the only point that changes the version, so a crash leaves version 3 or version 4, and files left from a broken run are written again. The store still reads a version 3 record with its timeline in place, and a write to such a record converts it first, under the same lock. A task whose conversion failed therefore stays readable and writable, and the next start tries again. `recover` stays best-effort, as today (`runtime.rs:486-492`), and it logs one line per converted task and per moved task. An older build refuses a version 4 record (`UnsupportedRecordVersion`, `crates/narsor-engine/src/orchestration/store.rs:153-158`) and does not see the archive folder. So a rollback needs the backup taken before the update (R9). Not taken: refuse to start until all tasks are converted, because one damaged task would then stop the server. Not taken: a separate command like `narsor-migrate` (`crates/narsor-server/src/layout_guard.rs:1-8`). The rule "the server moves no files" of D82 is about the roots of an installation. R11 makes the server move a task folder at each archive anyway, so the conversion uses the same move.
- KTD9. **Tests assert what was read, not how long it took (R3–R6; A18).** The counter of KTD1 is the test seam: a test reads the task list or runs a scan and checks the count of files and bytes read. That is deterministic, and it fails when a change makes a read depend on history or archive size again. The timing bars of AE1 and AE3 run in one `#[ignore]` load test in a release build. It runs on today's code first, as the gate of the stop conditions, and again at the end. Not taken: timing assertions in CI, because CI machines vary and such tests fail without a fault.

### High-Level Technical Design

The store layout after the change:

```text
{state}/orchestration/tasks/{task}/task.json            TaskRecord v4, no timeline (commit point)
{state}/orchestration/tasks/{task}/steps.json           step headers
{state}/orchestration/tasks/{task}/history-{n}.jsonl    event links and step ids, append-only
{state}/orchestration/tasks/{task}/task.lock
{state}/orchestration/tasks/{task}/runner-session.json, reader-session.json
{state}/orchestration/tasks/{task}/events/{seq}.json
{state}/orchestration/archive/index.jsonl               one row per archived task
{state}/orchestration/archive/index.lock
{state}/orchestration/archive/{task}/task.json          Archived; later writes as today
{state}/orchestration/archive/{task}/steps.json         frozen step headers
{state}/orchestration/archive/{task}/task.lock, runner-session.json, reader-session.json
{state}/orchestration/archive/{task}/events/{last}.json
```

A runner report under the task lock (KTD3):

```mermaid
flowchart TB
  A[Report arrives, digests computed] --> B{Links extend the stored links?}
  B -->|yes| C[Cut history to stored length, append new lines]
  B -->|no| D[Write history n+1 in full]
  C --> E{Step headers changed?}
  D --> E
  E -->|yes| F[Replace steps.json]
  E -->|no| G[Keep steps.json]
  F --> H[Replace task.json: commit point]
  G --> H
  H --> I{Old history file left?}
  I -->|yes| J[Delete history n]
  I -->|no| K[Done]
  J --> K
```

The life of a task folder (KTD5, KTD8):

```mermaid
stateDiagram-v2
  [*] --> Active: task created
  V3: version 3 record (v0.45.0)
  V3 --> Active: conversion at start
  V3 --> ArchivedInPlace: conversion of an archived task
  Active --> ArchivedInPlace: reaches Archived, history deleted
  ArchivedInPlace --> Indexed: index row appended
  Indexed --> Moved: folder renamed into archive
  ArchivedInPlace --> Indexed: next start, after a crash
  Indexed --> Moved: next start, after a crash
  Moved --> [*]
```

### Assumptions

- The runner relabels an older event link only now and then, for example when it merges step entries (`crates/narsor-exec/src/engine/timeline.rs:648-660`). A full history rewrite then costs what each report costs today. U3 checks how often it happens. When most reports of a busy task rewrite, U3 keeps the links of the last unfinished step in `task.json` instead, so that the append covers them.
- `steps.json` can be one report ahead of `task.json` after a crash between their writes. A reader then shows the step headers of a report that the runner did send and the server did check. The next report writes both again.
- Writes to an `Archived` task stay as they are today (KTD5). Only a repeated archive command and controller reports cause them, so they are rare.

### Sequencing

U1 first, so that the warning is in the build even when the stop condition of U2 holds. U2 next: it is the gate. U3 and U4 change the active-task files. U5 and U6 add the archive. U7 converts old stores and needs U3–U6. U8 last.

### Risks

- **Version 4 and the queue-key migration.** `load_task`, `migrate_backend_if_legacy` and `migrate_backend` compare records with `TASK_RECORD_VERSION`, and `migrate_backend` writes it (`crates/narsor-engine/src/orchestration/store.rs:117-139`, `:318-389`). With version 4, a version 3 record would go through the queue-key migration again and lose the order the owner set, and a version 1 or 2 record would come out as version 4 with its timeline inside. U3 adds a separate constant for the queue-key version (3): these three places compare with it, and `migrate_backend` writes version 3, so the conversion of KTD8 then runs on the record.
- **Readers during a full history rewrite.** A reader can find the history file it read about already deleted. KTD3 makes it read `task.json` again and retry once; a test in U4 covers it.
- **The lock of a moved task.** A thread that waited for the lock of a task while the task moved gets a lock on a file in the archive folder. KTD5's check after the lock covers this case. A test holds the lock, moves the task, and checks the waiting command.
- **More scans than the table shows.** Each daemon tick of 5 s runs about seven full scans, plus two for each backend with queued tasks (`crates/narsor-server/src/runtime.rs:385`, `:419-437`). The #167 measurement gave about 190 ms for one controller commands read with one 14.5 MB record (`docs/dev/runner-report-contract.md:236-240`). This work makes each scan cheap; it does not merge scans (Scope Boundaries).
- **Disk space during the conversion.** The conversion writes `steps.json` and the history file before it shrinks `task.json`, so a large task needs about twice its record size for a moment.

---

## Implementation Units

### U1. Slow owner request warning

- **Goal:** Each owner request of 400 ms or more leaves one warning that says where the time went.
- **Requirements:** R1, R2; AE4; KTD1.
- **Dependencies:** None.
- **Files:**
  - `crates/narsor-store/src/atomic.rs`, `crates/narsor-store/src/lock.rs`, a new `crates/narsor-store/src/read_stats.rs` (the counter), `crates/narsor-store/src/lib.rs`
  - `crates/narsor-engine/src/controller_protocol/service.rs` (`run_blocking`)
  - `crates/narsor-server/src/controller_protocol/http.rs` (middleware on `owner_routes`)
  - Tests: unit tests in `crates/narsor-store/src/read_stats.rs`, and an HTTP test in `crates/narsor-server/src/controller_protocol/runner_http.rs` with its log capture `logged()` (`:520-552`). The unit tests catch a wrong count; only the HTTP test catches a route that bypasses the counter.
- **Approach:**
  1. The counter is a thread-local scope: started, filled by the read and lock helpers, and taken at the end. Outside a scope the helpers count nothing.
  2. `run_blocking` starts a scope around `work` and hands the counts to the async side.
  3. The middleware reads the route template (`MatchedPath`) and the task id, measures the total time, and decides with one pure function whether to warn.
- **Patterns to follow:** the runner warning in `crates/narsor-engine/src/controller_protocol/service/runner_channel/admission.rs:236-241`.
- **Test scenarios:**
  - Covers AE4. The warn decision for 500 ms gives a warning with the split and the counts; for 100 ms it gives none; for exactly 400 ms it gives one.
  - Reading two JSON files of known size inside a scope reports 2 files and their total bytes. A read outside a scope adds nothing to a later scope.
  - A history-file read and an append inside a scope add their bytes to the read and write totals.
  - A lock wait inside a scope adds its wait time to the lock-wait total.
  - The owner list over a store of 3 tasks reports 3 record reads (plus the small files the summary reads) through `run_blocking`.
  - Through the router with a slowed store, `GET /control/v1/tasks` leaves one warning line with the route template as the kind.
- **Verification:** A debug server with a slowed store logs one warning per slow owner request with all fields of KTD1.

### U2. Load test on today's code: the gate

- **Goal:** Show whether today's code misses AE1 and AE3 before the store format changes.
- **Requirements:** AE1, AE3; KTD9; Dependencies / Assumptions.
- **Dependencies:** U1 (the counter adds the split to the test output).
- **Files:**
  - `crates/narsor-server/src/controller_protocol/runner_http.rs`, next to the #167 measurement `the_reads_of_all_tasks_with_a_near_limit_record_in_the_store_are_timed` (`:1337-1398`), as a new `#[ignore]` test
- **Approach:**
  1. Build the AE1 store in a temp dir through the control plane: 3 running tasks whose runners report a timeline near 5 MiB each second, and 50 tasks archived with such a timeline.
  2. Read the owner list every 2 s for 5 minutes, and send `sync_base` 20 times to one busy task (AE3).
  3. Print the median, the maximum, and the R2 split of the slowest read.
- **Execution note:** Run it in a release build on today's code before U3 starts. When it meets the bars of AE1 and AE3, follow the first stop condition of the Goal Capsule. Run it again after U7.
- **Patterns to follow:** the #167 measurement and its fixtures in `runner_http.rs` (`Fixture::new`, `snapshot_of_about`, `OWNER_LIMIT`).
- **Test scenarios:**
  - Covers AE1. No list read takes 800 ms or more, and the median is under 200 ms.
  - Covers AE3. Each of the 20 `sync_base` answers takes less than 800 ms.
- **Verification:** The pull request records the numbers of the run on today's code and of the run after U7.

### U3. Active task files and the report write

- **Goal:** A runner report writes the step headers and only the new history, and `task.json` no longer holds the timeline.
- **Requirements:** R3, R6, R10; AE3; KTD2, KTD3.
- **Dependencies:** U2 (the gate).
- **Files:**
  - `crates/narsor-engine/src/orchestration/store.rs`, `crates/narsor-engine/src/orchestration/model.rs`, `crates/narsor-engine/src/orchestration/runner_state.rs`
  - `crates/narsor-model/src/domain/runner_snapshot.rs` (`repeats`)
  - `crates/narsor-engine/src/persistence/paths.rs` or the `ServerStatePaths` in `crates/narsor-store/src/paths.rs` (new file paths)
  - Tests: `crates/narsor-engine/src/orchestration/store.rs` (unit tests of the history file), `tests/integration/orchestration.rs`
- **Approach:**
  1. Split a reported timeline into step headers and history entries, and merge them back. Both directions are pure functions.
  2. Add the history file with its length, digests and generation to the store, under the commit order of KTD3.
  3. Change the "unchanged" and "heartbeat" checks to compare digests (`runner_state.rs:142`, `:164`; `RunnerSnapshot::repeats`, `crates/narsor-model/src/domain/runner_snapshot.rs:158`).
  4. Bump `TASK_RECORD_VERSION` to 4 and give the queue-key migration its own version constant (3), as Risks describes.
- **Execution note:** Start with a test that counts how many reports of a recorded busy run relabel an older link (Assumptions).
- **Patterns to follow:** the commit protocol and crash repair in the module docs of `store.rs:34-60`; `archived_timeline` for the field split.
- **Test scenarios:**
  - Splitting a timeline and merging it back gives the same timeline, for one with links, attempt ids and session ids on several steps.
  - Ten reports whose links grow by one event each leave one history file whose read gives the last timeline, and `task.json` has no timeline.
  - A report that relabels an older link writes `history-{n+1}`, deletes `history-{n}`, and the read gives the new links.
  - History bytes past the stored length, as a crash leaves them, are not read, and the next report cuts them before it appends.
  - A history file shorter than the stored length, as a lost unsynced append leaves it, makes the next report write `history-{n+1}` in full.
  - A report equal to the last one is still "unchanged", and a heartbeat is still absorbed with no record write (#167 behavior).
  - Covers AE3 at the seam of KTD9. The bytes written and read under the task lock by one report do not change when the stored history grows from 100 to 10 000 events.
- **Verification:** The existing tests of `tests/integration/orchestration.rs` pass, and a stored `task.json` holds no `links` key.

### U4. Reads of the timeline, the executions view and the summary

- **Goal:** Every owner view shows what it showed before, from the new files.
- **Requirements:** R3, R5, R7; KTD2, KTD4.
- **Dependencies:** U3.
- **Files:**
  - `crates/narsor-engine/src/controller_protocol/service/tasks/history.rs` (`served_timeline`, `timeline`)
  - `crates/narsor-engine/src/controller_protocol/service/tasks/executions.rs`
  - `crates/narsor-engine/src/orchestration/control_plane.rs` (a timeline read through the store)
  - Tests: `crates/narsor-engine/src/controller_protocol/service/tests.rs`
- **Approach:**
  1. `served_timeline` takes the timeline of an active task from the store (steps and history). For an archival task it serves `archived_run.timeline` from `task.json`, as today (KTD5).
  2. The executions view reads `steps.json` only.
  3. The owner list reads no step or history file.
- **Patterns to follow:** the existing `served_timeline` tests in `crates/narsor-engine/src/controller_protocol/service/tests.rs:382-407`.
- **Test scenarios:**
  - The timeline answer of an active task equals the answer before the split, for the same reports.
  - The executions view gives the same start and end of each step and reads no history file.
  - The owner list over tasks with 100 and with 10 000 events per task reads the same count of files and the same bytes (R3).
  - A full history rewrite between the `task.json` read and the history-file open still gives the right timeline.
- **Verification:** The timeline, executions and list answers in the existing service tests do not change.

### U5. Archive: freeze, index and move

- **Goal:** A task that reaches `Archived` loses its history file and moves to the archive folder with an index row.
- **Requirements:** R4, R10, R11, R12; KTD5, KTD6.
- **Dependencies:** U3, U4.
- **Files:**
  - `crates/narsor-engine/src/orchestration/store.rs`, `crates/narsor-engine/src/orchestration/control_plane.rs` (`archive`), `crates/narsor-engine/src/orchestration/runner_state.rs` (the report that completes archive)
  - `crates/narsor-engine/src/controller_protocol/credentials.rs` (the runner session of an archived task)
  - Tests: `tests/integration/orchestration.rs`, unit tests in `store.rs`
- **Approach:**
  1. Give `ServerStatePaths` (`crates/narsor-store/src/paths.rs:527-623`) the archive folder, the index and its lock.
  2. Add the index, then the move in the order of KTD5.
  3. Make `load_task`, `mutate`, `lock_task`, `events_since` and the runner and reader session reads find a task in the archive folder too, so that the summary of an archived task keeps its last contact (R7).
  4. Make `lock_task` check the record after the lock, move to the archive folder when the task moved, and never create a task folder.
- **Patterns to follow:** `prune_archived_log` (`store.rs:207-238`): the order that keeps the store readable after a crash at any step.
- **Test scenarios:**
  - A task that reaches `Archived` is in the archive folder with `task.json`, `steps.json` and its last event, has no history file, and has one index row.
  - A crash after the record write, and a crash after the index append, each leave a readable task. The next `recover` finishes the move, and the index keeps one row for the task.
  - A torn last index line is cut before the next append, and the index still reads every other row.
  - A crash after a later write to a moved task commits but before its index row: the next `recover` appends the row with the new revision from `archive/pending/`.
  - A repeated archive command and a controller `ResourcesDeleted` report for a moved task give the same receipts, revisions and events as today, and the index row of the task has the new revision.
  - A command that waits for the lock while the task moves runs on the moved task, and no `tasks/{task}` folder appears.
  - A resume command for a moved task is refused with the error of today.
  - A create with the id of a moved task and a different request gets today's conflict, and no `tasks/{task}` folder appears.
  - Covers AE5 for the Historia. The step headers of an archived task in its Historia view equal its step headers before archive.
- **Verification:** The archive tests of `tests/integration/orchestration.rs` pass with no change to what they assert, for example `archive_freezes_the_step_headers_and_no_later_report_changes_them` and `repeating_archive_converges_on_the_tombstone_and_keeps_the_audit_trail`.

### U6. Scans, the owner list, the cursor and the queue number

- **Goal:** Reads of active tasks never open a file of an archived task.
- **Requirements:** R4, R5, R12; AE2, AE6; KTD4, KTD7.
- **Dependencies:** U5.
- **Files:**
  - `crates/narsor-engine/src/orchestration/store.rs` (`list_tasks`, `list_task_ids`, archived listing, index read)
  - `crates/narsor-engine/src/orchestration/control_plane.rs` (queue number and position key), `crates/narsor-engine/src/orchestration/scheduler.rs` (`backend_tasks`, the move anchor)
  - `crates/narsor-engine/src/controller_protocol/service/tasks/lookup.rs`, `history.rs` (`catch_up`), `executions.rs`
  - `crates/narsor-engine/src/materials/store.rs` callers of `recover`
  - Tests: `crates/narsor-engine/src/controller_protocol/service/tests.rs`, `tests/integration/orchestration.rs`
- **Approach:**
  1. `list_tasks` and `list_task_ids` read the folder of active tasks only (KTD4).
  2. The callers of KTD4 that need archived tasks switch to the archived listing or the index.
  3. The scans under `crates/narsor-engine/src/controller_protocol/service/scheduling/`, the observers, the reader-lease pass and `scheduler.rs` need no change beyond that. Check each one for a use of archived tasks before relying on it.
- **Test scenarios:**
  - Covers AE2. Stores with 5 and with 50 archived tasks: the owner list without archived tasks, `sync_base` and one scheduler pass read the same files and the same bytes. The Historia lists 5 and 50 tasks.
  - Covers AE6. After an archive, a new task on the same backend gets a higher queue number than the archived task, and a higher position key on the same clock (the check of `tests/integration/orchestration.rs:2296-2302`).
  - Two backends whose oldest task is archived keep their order in the owner list.
  - A move with an archived task as the anchor is refused as today.
  - Covers AE6. A stream opened with a cursor from before the archive gets the archive event once. A stream opened with a cursor from after it gets nothing for that task.
  - The cursor of an owner list equals the cursor of today for the same store, archived tasks included (R7).
  - The executions view lists the executions of archived tasks as before.
- **Verification:** The owner list, Historia and stream tests of the service pass unchanged.

### U7. Conversion of a v0.45.0 store at start

- **Goal:** A store of v0.45.0 works after the update, with the new layout.
- **Requirements:** R8, R10, R11; AE5; KTD8.
- **Dependencies:** U3–U6.
- **Files:**
  - `crates/narsor-engine/src/orchestration/control_plane.rs` (`recover`), `crates/narsor-engine/src/orchestration/store.rs`
  - `crates/narsor-server/src/runtime.rs` (log lines of `recover_orchestration_at_startup`)
  - Tests: `tests/integration/orchestration.rs` or a new `tests/integration/store_layout_v4.rs` with fixtures of version 3 records
- **Approach:**
  1. Write version 3 fixtures as v0.45.0 writes them: an active task with a long timeline, an archived task with `archived_run`, and an archived task without it.
  2. Convert each task under its lock, in the order of KTD8, then move the archived ones (U5).
  3. Keep the version 3 read path for a task that is not converted yet.
- **Test scenarios:**
  - Covers AE5. A store with 2 active and 3 archived version 3 tasks: after `recover`, the list shows all 5, the timeline of each active task equals the one before, the Historia shows the same steps for each archived task, and the 3 archived tasks are in the archive folder with no history file.
  - A conversion stopped after `steps.json` and before `task.json` is done again at the next `recover`, with the same result.
  - A task whose conversion fails stays readable as version 3, the other tasks convert, and `recover` reports the failure.
  - A store with no tasks starts without an archive folder error.
  - A store with one archived record that this build cannot read converts. The record is in the archive folder, and the owner list reads no file of it.
- **Verification:** A copy of a real v0.45.0 state directory starts and shows its tasks (manual check by the owner, Definition of Done).

### U8. Documentation

- **Goal:** The operator knows what the update changes and what a rollback needs.
- **Requirements:** R9; KTD8.
- **Dependencies:** U7.
- **Files:**
  - `docs/operations/updates.md` (a new section, in the form of "Update to the runner report contract")
  - `crates/narsor-engine/src/orchestration/store.rs` (the layout in the module docs)
  - `docs/dev/runner-report-contract.md:236-256` ("Archive keeps the last stored snapshot in full" becomes false)
  - `docs/dev/architecture.md` (the D84 row and the task store)
- **Approach:** The section says what changes on disk, that the first start converts the store and logs each task, that the history of archived tasks is deleted, and that a rollback needs the backup taken before the update: a v0.45.0 server refuses a version 4 record, so its task list fails (`store.rs:153-158`). It also names the new slow-request warning and its fields. The #168 section says that the timeline of an archived task stays in the record; that sentence gets a pointer to the new section.
- **Test expectation:** none -- documentation only. `tests/integration/docs_links.rs` checks the links.
- **Verification:** The text matches KTD5–KTD8, and the doc link test passes.

---

## Verification Contract

| Gate | Command or check | Proves |
|---|---|---|
| Build | `cargo build --workspace --bins` | the store, engine and server changes compile |
| Tests | `cargo test --workspace --locked` (what CI runs) | U1 and U3–U7 scenarios and all existing tests |
| Load gate | `cargo test --release -p narsor-server owner_read_load -- --ignored --nocapture`, on today's code and after U7 | AE1 and AE3 (U2) |
| Docs | the doc link test in `cargo test --workspace` | U8 |

The other `#[ignore]`d tests (real processes, `claude`, Kubernetes) are not needed: no change touches process lifecycle, harnesses or the Kubernetes adapter. Inside a Narsor action, unset `ORCHESTRATOR_ACTION_ID` before the tests; it leaks into one conductor test that is not part of this change.

## Definition of Done

- Every gate of the Verification Contract passes.
- U1–U8 are done, and each scenario named in a unit has a test.
- AE1–AE6 each have at least one test that covers them. AE1 and AE3 are covered by the load test of U2, with its numbers in the pull request.
- The pull request says whether the load test reproduced the slow reads on today's code.
- No owner API answer and no stream cursor changed for the same store (R7). The existing service and TUI tests pass unchanged.
- No code from an abandoned attempt, such as an unused history format or a debug timer, is left in the diff.
- The pull request asks the owner for two checks that the executor cannot run: start a copy of a real v0.45.0 state directory (U7), and run the 30-minute TUI problem log of the Success Criteria on the live store. They are a handoff, not a gate for the executor.
