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
- **Open blockers:** Q1 (how the store keeps a task's history apart from what scans read) and Q2 (whether an archived task drops the timeline from its stored runner snapshot). Both change the stored data format. Planning can start on the recommended options. Implementation must not change the store format before the owner answers.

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

---

### Requirements

**Diagnosis**

- R1. The server logs one warning for each owner request that takes longer than half the owner client limit, with the request kind and the task, when there is one.
- R2. The warning of R1 says how the time divides between reading task records, waiting for a task lock and the rest, and how many records and bytes the request read.

**Read cost**

- R3. The time of the owner task list does not grow with the length of any task's history.
- R4. Each archived task adds only a small fixed cost to the owner task list. That cost does not depend on how long the task ran.
- R5. The other control-plane scans that read all tasks meet R3 and R4 as well.

**Write cost**

- R6. The time a runner report holds a task's lock does not grow with the length of the task's history. A task command (for example `sync_base`) then waits at most a bounded time for that lock.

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
- AE2. **Covers R4.** The same store with 5 archived tasks and with 50 archived tasks: the median time of the task list differs by less than the cost of reading 45 small records. It does not differ by the cost of reading 45 timelines.
- AE3. **Covers R6.**
  - **Given:** A task whose runner sends a snapshot every second with a timeline near 5 MiB.
  - **When:** The owner sends `sync_base` to that task 20 times.
  - **Then:** Each answer arrives in less than 800 ms.
- AE4. **Covers R1, R2.** A task list read that takes 500 ms leaves one warning with the request kind, the split of the time and the count of records and bytes read. A read that takes 100 ms leaves no warning.
- AE5. **Covers R8.** A store from v0.45.0 with 2 active and 3 archived tasks: after the update, the list shows all 5, the Events view of an active task shows the same events as before, and the Historia shows the same steps for each archived task.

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
- **Q1 and Q2 wait for the owner.** See Outstanding Questions.

---

### Dependencies / Assumptions

- The cause in the Problem Frame is inferred from the code. Planning starts with tests that reproduce AE1 and AE3 on today's code. When such a test passes on today's code, record in the pull request that this inferred cause was not reproduced, and wait for R1 data from the live store before the store format changes.
- The agent assumes that the live store holds archived tasks with long timelines. The problem log does not show the size of the store or the number of archived tasks.

---

### Outstanding Questions

**Resolve Before Planning** (blocks only the store format change. Planning may start on the recommended options.)

- Q1. How does the store stop the scans from paying for history? Recommended: (1) keep the timeline apart from the part of the task record that scans and commands read, and convert existing stores once at start. An older build then cannot read the store, so a rollback needs the backup taken before the update. (2) Keep today's format, and add an in-process cache of parsed records, so that a scan parses only the records that changed. There is no format change and rollback stays free. But each busy task is still parsed again after each report, and each write still rewrites the whole history under the task lock, so R6 stays unmet. (3) Both.
- Q2. Does an archived task drop the timeline from its stored runner snapshot? The Historia serves only the trimmed copy, and the event links of the full timeline point into task storage that archive deletes (`crates/narsor-engine/src/controller_protocol/service/tasks/history.rs:15-27`, `crates/narsor-engine/src/orchestration/model.rs:1084-1110`). The other snapshot fields, such as the generated title, stay. A task archived before the trimmed copy existed gets that copy first. Recommended: (1) yes, at archive, and once for the tasks archived before the update. (2) Yes, but only for tasks archived after the update. The old archived tasks keep their cost. (3) No. R4 then depends on the answer to Q1 alone.

**Deferred to Planning**

- How the task list gets each task's revision for the stream cursor without reading the whole record.
- Whether records keep pretty JSON.
- Whether the per-task session-file reads in the summary (`crates/narsor-engine/src/controller_protocol/service/tasks/summary.rs:36`, `:69`) matter once records are small. R2 shows it.
- Where R1 measures: one wrapper for all owner routes, or the routes that read the store.

---

### Sources / Research

- The TUI problem log of 2026-12-03 10:25–10:55 UTC, v0.45.0, local connection, attached by the owner to the request.
- `docs/brainstorms/2026-12-02-control-plane-stalls-runner-report-contract-requirements.md`: A22, its 200 ms bar and the measurement of PR #167.
- `docs/dev/runner-report-contract.md`: the snapshot rules and the 8 MiB limit.
- `docs/solutions/logic-errors/tui-list-read-on-every-runner-report-2026-10-22.md`: the TUI reads the list on its period and after a change of a row, not after each report.
