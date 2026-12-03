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
- **Open blockers:** None. The owner answered Q1 and Q2 on 2026-12-03 (option 1 for each): each task keeps its state, its step headers and its event history in files of their own, and archive deletes the history file (R10). In the Q2 thread the owner also proposed to keep archived tasks in a folder of their own, so that no read of active tasks opens them. The plan adopts that proposal (R11, A9, A10). Implementation may change the store format.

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
| Task details, timeline, task command | None. They read only the record of the one task (`lookup.rs:121-128`). The timeline of a long active task still costs its own history. | The scans below share the CPU, the disk and the blocking thread pool with these reads. |
| Executions view (`GET /control/v1/executions`) | It reads the full record of every task of the owner, archived tasks included, and uses only the start and end of each step (`executions.rs:72-80`, `:109-121`). | The scans below. |
| Periodic scans (scheduler and the others) | Each one reads the full record of every task. Some do it while they hold the global schedule lock (`scheduler.rs:112-117`, `:237-239`), and task creation does it under the backend schedule lock (`control_plane.rs:155-156`). | A request that needs one of these locks waits until the scan ends. |

So archived tasks slow the task list directly and all other reads only indirectly. Whether they are *the* cause of the timeouts in the log is not known. A single 14.5 MB record took about 40 ms (#167). A store with many archived tasks, three runners that rewrite their records each second and ten periodic scans can cost much more, but no one measured that. R1 and R2 exist to measure it (A3).

**Why reads of active tasks open archived tasks today.** The owner asked this in the Q2 thread: "Po co dla każdego pobrania listy tasków mamy czytać wszystkie zarchiwizowane wcześniej taski?" Archived tasks sit in the same folder as active tasks (`{state}/orchestration/tasks/{task}/`, `crates/narsor-engine/src/orchestration/store.rs:4-16`), and one function lists all of them (`store.rs:293-297`). The code uses archived tasks for these reasons only:

- The `archived=false` filter runs after each record is read (`lookup.rs:33-43`).
- The stream cursor of the task list holds the revision of every task of the owner, archived tasks included (`lookup.rs:20-23`, `crates/narsor-controller-client/src/wire.rs:117`). The event catch-up of the stream also opens every task (`crates/narsor-engine/src/controller_protocol/service/tasks/history.rs:73`).
- A new task's queue number is the highest number over all records plus one, archived records included. The code keeps archived records for this reason ("archive keeps a tombstone", `crates/narsor-engine/src/orchestration/control_plane.rs:152-161`).
- Startup recovery opens every task (`control_plane.rs:1132`).

The other periodic scans read archived tasks only to skip them. The observers treat an archived task like a deleted task (`crates/narsor-engine/src/controller_protocol/service/observers/entries.rs:18-21`). The reader-lease pass filters archived tasks out (`crates/narsor-engine/src/controller_protocol/service/reads/reader.rs:121-136`). No reason needs the full record of an archived task. The cursor and the queue number need only the task id, the owner, the revision and the queue number.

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
- **A7. The owner's proposal in the Q2 thread becomes the recommended option of Q1, and Q1 and Q2 stay open.** The owner wrote: "Może powinniśmy od razu zapisywać różne dane w różnych plikach, aby nie trzeba było ich potem przycinać - wystarczy plik wyciąć?" The recommended option of Q1 now keeps the history in files of its own from the start, and Q2 asks only whether archive deletes the history file. Not taken: read the proposal as the final answer and resolve Q1 and Q2. It is written as a question ("Może"), and it changes the stored data format and the rollback, which only the owner decides. Not taken: keep the earlier wording of Q1. It did not say where the history goes, and the owner's proposal says it more clearly.
- **A8. The owner's executions view counts as one of the scans of R5.** It reads the full record of every task of the owner, but it uses only the start and end of each step (`crates/narsor-engine/src/controller_protocol/service/tasks/executions.rs:72-121`). With the layout of Q1 option 1, it reads only the small step-header file of each task. Not taken: leave the view out of scope. Its cost then keeps growing with history, and it shares the server with the task list.
  The owner then confirmed option 1 of Q1 and option 1 of Q2 (2026-12-03), so both are closed (R10).
- **A9. Archived tasks move to an archive folder, without a new question.** The owner proposed this in the Q2 thread: "A co z wyniesieniem archiwum tasków do osobnego folderu?" The plan adopts it as R11. Q1 already changes the store format, and the update converts the store once at start, so the move adds no new rollback cost: a rollback needs the same backup (R9). The code reads archived tasks only for the reasons in "Why reads of active tasks open archived tasks today", and none of them needs the full record. Not taken: open a Q3 and wait. The owner asked why every list reads archived tasks, and the code gives no reason that needs the full record. Not taken: keep archived tasks in place and rely on the small files of R10. Each scan would still open one file per archived task, so its time would grow with the archive.
- **A10. The stream cursor and the queue number keep counting archived tasks (R12).** Their values come from data that is small per archived task, without opening the files of each archived task. Not taken: leave archived tasks out of the cursor of the list of active tasks. That changes the meaning of the cursor (R7): a client that opens the stream with such a cursor receives again the last event of each archived task. Not taken: number new tasks from active tasks only. A new task could then get the queue number of an archived task. Planning chooses the form of that data (for example, an index of the archive folder or a counter file).

---

### Dependencies / Assumptions

- The cause in the Problem Frame is inferred from the code. Planning starts with tests that reproduce AE1 and AE3 on today's code. When such a test passes on today's code, record in the pull request that this inferred cause was not reproduced, and wait for R1 data from the live store before the store format changes.
- The agent assumes that the live store holds archived tasks with long timelines. The problem log does not show the size of the store or the number of archived tasks.
- The code has no path that brings an archived task back. R11 assumes that no write changes an archived task after the move. Planning confirms this.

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

**Deferred to Planning**

- How the task list gets each task's revision for the stream cursor without reading the whole record.
- How a runner report writes the history file so that the time under the task lock does not grow with the history (R6). For example, the server appends only the new event links, or skips the write when the timeline did not change.
- The names of the step-header and history files, and which fields of a step go to which file. The rule stays: what archive makes useless goes to the history file.
- The path of the archive folder, the form of the data of R12, and the order of the steps of the move, so that a crash at any step leaves the task readable (R11). The move must also take the task's lock file and runner credential into account (`store.rs:4-16`).
- Where a read by task id (details, Historia, events) looks for a task: in the folder of active tasks first, then in the archive folder.
- Whether records keep pretty JSON.
- Whether the per-task session-file reads in the summary (`crates/narsor-engine/src/controller_protocol/service/tasks/summary.rs:36`, `:69`) matter once records are small. R2 shows it.
- Where R1 measures: one wrapper for all owner routes, or the routes that read the store.

---

### Sources / Research

- The TUI problem log of 2026-12-03 10:25–10:55 UTC, v0.45.0, local connection, attached by the owner to the request.
- `docs/brainstorms/2026-12-02-control-plane-stalls-runner-report-contract-requirements.md`: A22, its 200 ms bar and the measurement of PR #167.
- `docs/dev/runner-report-contract.md`: the snapshot rules and the 8 MiB limit.
- `docs/solutions/logic-errors/tui-list-read-on-every-runner-report-2026-10-22.md`: the TUI reads the list on its period and after a change of a row, not after each report.
