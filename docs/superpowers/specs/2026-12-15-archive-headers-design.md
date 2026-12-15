# Archive headers: a History that opens on a busy server — design

Date: 2026-12-15. Status: approved by Artur on 2026-12-15.

## Intent

On a remote host with a few dozen archived tasks, the TUI often does not
open the History while the server works on active tasks. The read of the
archived tasks takes longer than the client waits, and the TUI goes back to
the Tasks view. The History must open also on a busy server.

## Today

- The TUI runs on the host and uses the loopback client, with a limit of
  800 ms for each request (`REQUEST_TIMEOUT`).
- For `GET /control/v1/tasks?archived=true` the server reads the full record
  of each archived task and validates its workflow definition.
- Measured on a copy of a real archive (40 tasks, 5.4 MB, release build):
  about 46 ms on an idle CPU and about 400 ms on one core shared with 8 busy
  processes. The archive index alone takes about 0.1 ms. Slow disk reads were
  not measured. The cause on the remote host is inferred from this, not
  confirmed there.

## Goals

- The list of archived tasks opens no full task record when its headers are
  current.
- The listed tasks stay the same for every client: the same fields, values and
  order. Only the stream cursor changes (see below).
- The client waits up to 10 s for this list.
- The month files replace the archive index (`archive/index.jsonl`). Reads of
  active tasks read nothing from the archive.

## Non-goals

- Pagination in the API, the TUI or the web UI. The server reads the files of
  all months and returns the full list.
- Deletion of old entries.
- Removal of the event stream. Artur questioned its value for the task list;
  it is a separate task for later.
- Changes to the limits of other requests, or to the History view.

## Approaches

| Approach | Trade-off |
|---|---|
| A. One file `archive/headers.jsonl` | Least code, but one file that always grows. |
| **B. One file for each month (chosen)** | A little more code. No faster than A while the full list is read. |
| C. `summary.json` in each task folder | No shared file, but one file read for each task. |

Artur chose B without pagination: the split by month makes it easy to add
pagination or the deletion of very old entries later.

A longer timeout alone was rejected: the view stays slow, and the cost grows
with each archived task.

### The archive index

| Approach | Trade-off |
|---|---|
| Keep the index next to the month files | Smaller change, but two lists of the same tasks that must agree. |
| **Remove the index (chosen)** | One source, but its readers change and a downgrade loses the list. |

Artur questioned the need for the index. The code confirms that no reader
needs it; see "Readers of the index".

## Design

**Files.** `{state}/narsor-server/orchestration/archive/headers/YYYY-MM.jsonl`,
one JSON line per write; the last line of a task counts. The month is the UTC
month in which the owner archived the task.

**Line.** Format version, task id, owner, record revision, position key (the
list of all tasks is sorted by it), archive time, and the part of
`TaskSummary` that comes from the task's own files. The server computes the
rest at the read: `as_of`, the controller presence, the freshness of the
observation, the offered actions and the panel.

**Write.** When a task moves into the archive, and at each later write to an
archived task, the server appends the header where it appends the index line
today, under a lock for the appends. The mark in `archive/pending/` stays: it
is set before a later write is committed and removed after the header is
written. A torn last line is cut at the next append. A header that cannot be
written leaves a warning and the pending mark, and does not undo the archive.

**Read of the archived list.** The server reads all month files and lists the
names of the folders in `archive/tasks/`. The folders say which tasks exist.
It uses a header when its format version is current and the task has no
pending mark. For any other task it reads the full record. So a missing,
damaged or old header never hides a task or shows old data.

**Existing archives.** At startup the server writes the headers that are
missing, not current or marked as pending. When `index.jsonl` exists, an
older server may have written to an archived task without a header or a mark:
the server then also reads the record of every other archived task and writes
the header again when its revision differs. A start without the index reads no
record of a task with a current header. A failure leaves a warning, and
the read falls back to the record. The server deletes `index.jsonl` and its
lock file only after every readable archived task has a header.

**Client.** `control_tasks_archived(true)` gets its own limit of 10 s. It
covers the first read of the History, its refresh and the CLI. The read runs
in the background, so the keys keep working and `Esc` still cancels it.

### Readers of the index

| Reader | After the change |
|---|---|
| List of active tasks | Returns a cursor of the active tasks only. |
| Event stream of all tasks (`GET /control/v1/events/stream`) | After a reconnect it looks at the active tasks only. While connected, a client still gets the `Archived` event at once, because the change names its task. |
| Event stream of one task (`?task_id=`) | Opens that task by its id, active or archived, as today. |
| Task creation | The position key comes from the creation time, above the keys of the active tasks. `queue_sequence` counts above the active tasks only; it only breaks ties between equal keys, so a number may repeat one of an archived task. |
| Queue move | Reads the active queue only. An anchor that is not in it is refused, with no look into the archive. |
| Executions (`GET /control/v1/executions`) | Finds the archived tasks by their folders and reads their records, as today. |

A task that is archived while a client is disconnected sends that client no
event on the stream of all tasks. The TUI and the web UI read the task list
again periodically, so the task leaves their list without the event. A TUI
with the periodic refresh off (`NARSOR_TUI__REFRESH_INTERVAL=none`) shows it
until the next read of the list. A CLI
that follows all tasks does not print that event. An older client may send a
cursor that still names archived tasks; it stays valid, and those entries are
ignored.

**Downgrade.** The records do not change, but an older server finds no archive
index, so its History shows only the tasks it archives or changes itself. The
update notes must say so and ask for a backup before the update. The older
server writes a new index, so the next update finds the headers it made stale
and needs no manual step. Records put back from a backup with no index beside
them leave no such sign: the operator then deletes `archive/headers/`.

**Later deletion of old entries.** It must delete the month file and the
folders of its tasks. If only the month file is deleted, the next start writes
it again.

## Tests

1. The list from headers equals the list from the full records, for tasks of
   more than one month.
2. A task with a missing or damaged header, or with a pending mark, is still
   listed with current data, and the next start writes its header.
3. A client that is connected gets the `Archived` event of a task. A client
   that reconnects to the stream of all tasks gets no events of archived
   tasks.
4. A store with an archive index converts at startup: the same tasks are
   listed, and the index is gone. A current header whose record an older
   server changed is written again.
5. The list of archived tasks succeeds when the server answers after more than
   800 ms.

## Documentation

Update the store layout in `store.rs`, the archive rows in
`docs/operations/updates.md` and the decision list in
`docs/dev/architecture.md`.

## Left to the builder

Names of types and functions, where the summary is split into its stored and
computed parts, and whether the headers of one month are compacted at startup.
