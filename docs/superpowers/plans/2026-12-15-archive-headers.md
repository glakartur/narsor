# Archive Headers Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The History opens on a busy server, because the list of archived tasks is read from month files of ready headers, and the archive index is gone.

**Architecture:** `OrchestrationStore` owns the month files: append, read, pending marks. `ControlPlane` builds a header from the record when it archives a task or writes to an archived one, and repairs missing headers in `recover()`. `ProtocolService::list_tasks_where` completes each header with the values of the moment and falls back to the full record.

**Tech Stack:** Rust 2021, serde_json, tokio, reqwest, axum (tests).

**Spec:** `docs/superpowers/specs/2026-12-15-archive-headers-design.md`

## Global Constraints

- Month files: `{state}/narsor-server/orchestration/archive/headers/YYYY-MM.jsonl`, month in UTC, one JSON line per write, the last line of a task counts.
- The folders in `archive/tasks/` say which archived tasks exist; a header never does.
- A header is used only when its format version is current and the task has no mark in `archive/pending/`. Otherwise the full record is read.
- Listed tasks keep the same fields, values and order. Only the stream cursor changes: it holds active tasks only.
- No pagination, no deletion of old entries, no change to the event stream other than its archive reads.
- The timeout of the archived list is 10 s; `REQUEST_TIMEOUT` stays 800 ms.
- English everywhere. Few, high-value tests (`AGENTS.md`). Run `cargo test --workspace` before the work is reported as done.
- Branch `fix/archive-headers` from `main`. Commit format `<gitmoji> [NARSOR] <type>(<scope>): <summary>`. Commit steps need Artur's approval of this plan; never push without a request.

## Review Focus

1. The header append fails (disk full, no permission) while a task archives: the task is archived and listed with current data. (Task 2)
2. A task has lines in a month file but its folder is gone: it is not listed. (Task 3)
3. A non-UTF-8 or half-written line in the middle of a month file: only that task falls back to its record; the others stay listed. (Task 1)
4. An old client reconnects with a cursor that names archived tasks, or with an empty cursor: no error and no flood of old events. (Task 4)
5. An archived record this build cannot read has no header: startup neither fails nor keeps the old index for it, and the list leaves it out. (Task 4)

## File Structure

| File | Responsibility |
|---|---|
| `crates/narsor-store/src/paths.rs` | Paths of the month files and their lock; later drops the index paths |
| `crates/narsor-engine/src/orchestration/archive_headers.rs` (new) | `ArchiveHeader`, append and read of month files |
| `crates/narsor-engine/src/orchestration/store.rs` | Archive move, marks, folder listing; loses the index |
| `crates/narsor-engine/src/orchestration/control_plane.rs` | Writes headers in `mutate_with`, repairs them in `recover` |
| `crates/narsor-engine/src/controller_protocol/service/tasks/summary.rs` | Builds and completes the summary of an archived task |
| `crates/narsor-engine/src/controller_protocol/service/tasks/lookup.rs` | Lists from headers |
| `crates/narsor-api-client/src/api/client.rs` | 10 s limit |

---

### Task 1: Month files of headers

**Files:**
- Create: `crates/narsor-engine/src/orchestration/archive_headers.rs` (declare `mod archive_headers;` in `orchestration/mod.rs`)
- Modify: `crates/narsor-store/src/paths.rs` (next to `ARCHIVE_PENDING_DIR` and `orchestration_archive_pending_dir`)
- Test: `archive_headers.rs`, `mod tests`

**Interfaces:**
- Produces, in `narsor-store`:
  - `pub const ARCHIVE_HEADERS_DIR: &str = "headers"`, `pub const ARCHIVE_HEADERS_LOCK_FILE: &str = "headers.lock"`
  - `ServerStatePaths::orchestration_archive_headers_dir(&self) -> PathBuf`
  - `ServerStatePaths::orchestration_archive_headers_lock_file(&self) -> PathBuf` (in `archive/`, not in `headers/`)
- Produces, in `archive_headers.rs`:

```rust
/// Raise it whenever the stored part of an archived task's summary changes:
/// the next start then writes every header again.
pub(crate) const ARCHIVE_HEADER_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ArchiveHeader {
    pub version: u32,
    pub task_id: TaskId,
    pub owner: OwnerRef,
    pub revision: u64,
    pub position_key: u64,
    pub archived_at: DateTime<Utc>,
    pub summary: narsor_protocol::controller::TaskSummary,
}

pub(crate) fn append(paths: &ServerStatePaths, headers: &[ArchiveHeader]) -> Result<()>;
/// Current headers by task, from all month files. Takes no lock.
pub(crate) fn read_all(paths: &ServerStatePaths) -> Result<HashMap<TaskId, ArchiveHeader>>;
```

- [ ] **Step 1: Write the failing tests**

`header(id, revision, archived_at)` is a test helper that builds the `TaskSummary` from JSON with only its required fields.

```rust
#[test]
fn headers_of_several_months_are_read_back_with_the_last_write_of_each_task() {
    // append [a@1 at 2026-11-30T23:59:59Z, b@1 at 2026-12-01T00:00:00Z], then [a@2, same archived_at]
    assert_eq!(file_names(&paths.orchestration_archive_headers_dir()), ["2026-11.jsonl", "2026-12.jsonl"]);
    assert_eq!(read["a"].revision, 2);
    assert_eq!(read["b"].revision, 1);
}

#[test]
fn a_damaged_line_costs_only_its_own_header_and_a_torn_end_is_cut_by_the_next_append() {
    // month file: valid a, bytes b"\xff\xfe{not json\n", a line of c with "version": 0, valid b, then b"{\"version\":1,\"tas" without a newline
    assert_eq!(ids(&read), ["a", "b"]);
    // append d, read again
    assert_eq!(ids(&read), ["a", "b", "d"]);
}
```

- [ ] **Step 2: Run** `cargo test -p narsor-engine archive_headers` — expected: does not compile, `append` not found.
- [ ] **Step 3: Implement.** `append` groups the headers by `archived_at.format("%Y-%m")`, takes the headers lock once, and makes one `append_at` per month at the offset after the last newline, creating a missing file with `write_atomic(path, b"")`, as `append_index_row` does today. `read_all` reads each `*.jsonl` with `read_prefix(path, u64::MAX)`, so that `IoStats` counts it; skips a line that does not parse or has another version; and keeps the highest revision of each task, the later line on a tie. Log skipped damaged lines at `debug`: the fallback makes them harmless.
- [ ] **Step 4: Run** `cargo test -p narsor-engine archive_headers` — expected: 2 passed.
- [ ] **Step 5: Commit** `✨ [NARSOR] feat(engine): month files for the headers of archived tasks`

---

### Task 2: Write and repair the headers

The index is still written in this task, so every other reader keeps working.

**Files:**
- Modify: `crates/narsor-engine/src/controller_protocol/service/tasks/summary.rs`, `tasks/mod.rs`, `service.rs` (re-export)
- Modify: `crates/narsor-engine/src/orchestration/store.rs:864-960`, `control_plane.rs:1226-1335` and `:1436-1450`
- Modify: `crates/narsor-server/src/runtime.rs` (log, next to `archived_moves`)
- Test: `tests/integration/task_archive.rs`

**Interfaces:**
- Consumes: `ArchiveHeader`, `append`, `read_all`.
- Produces:
  - `pub(crate) fn archived_summary(control: &ControlPlane, record: &TaskRecord) -> ProtocolResult<TaskSummary>` in `summary.rs`. It leaves the values of the moment empty: `controller`, `actions` and `panel` are `None`, `rank` is 0, `observation.freshness` is `Stale`, and `as_of` is `record.last_event.at`.
  - `ControlPlane::archive_header(&self, record: &TaskRecord) -> Result<ArchiveHeader>`; `archived_at` is `archive.requested_at`, else `last_event.at`.
  - `OrchestrationStore::move_to_archive(&self, record: &TaskRecord, header: Option<&ArchiveHeader>) -> Result<()>` and `finish_archive_write(&self, record: &TaskRecord, header: Option<&ArchiveHeader>) -> Result<()>`
  - `OrchestrationStore::archived_task_ids(&self) -> Result<Vec<TaskId>>`: the valid names of folders in `archive/tasks/`, sorted, no file opened.
  - `OrchestrationStore::pending_archive_writes(&self) -> Result<HashSet<TaskId>>`
  - `OrchestrationRecovery::written_headers: Vec<TaskId>`

- [ ] **Step 1: Write the failing tests.** Add `Store::header_files(&self) -> Vec<String>` and `Store::header_revision(&self, id: &str) -> Option<u64>` (last line of the task, parsed as `serde_json::Value`).

```rust
#[test]
fn each_write_to_an_archived_task_leaves_a_header_of_its_revision() {
    store.archived("task-1", 3);
    assert_eq!(store.header_revision("task-1"), Some(revision_of("task-1")));
    // a second Archive command with the key "archive-2"
    assert_eq!(store.header_revision("task-1"), Some(revision_of("task-1")));
    assert!(pending_marks.is_empty());
}

#[test]
fn the_next_start_writes_the_headers_that_are_missing_damaged_or_pending() {
    // archive task-1, task-2, task-3 and task-4; cut task-1's line, damage task-2's line,
    // put a mark for task-3 and set its header line to revision 1
    let recovery = store.control.recover().unwrap();
    assert_eq!(recovery.written_headers, [task("task-1"), task("task-2"), task("task-3")]);
    // every header_revision equals its record's revision; no marks are left
    assert!(store.control.recover().unwrap().written_headers.is_empty());
}

#[test]
fn a_header_that_cannot_be_written_does_not_stop_the_archive() {
    // put a regular file at orchestration_archive_headers_dir()
    store.archived("task-1", 3);
    assert!(store.in_archive_folder("task-1"));
    assert_eq!(pending_marks, ["task-1"]);
    // remove that file, recover
    assert_eq!(store.header_revision("task-1"), Some(revision_of("task-1")));
}
```

- [ ] **Step 2: Run** `cargo test --test integration task_archive` — expected: the new tests fail (no headers, no `written_headers`).
- [ ] **Step 3: Implement `archived_summary`.** Extract what `summarize_with` and it share into one private function, so the field list exists once. The runner's `last_contact_at` comes from `CredentialStore::new(control.clone()).runner_session(..)`. Do not call `archive_reason`: it validates the workflow definition, and Archive is never offered for an archived task.
- [ ] **Step 4: Write the header in `mutate_with`.** A failure to build or append it gives a `tracing::warn!` and leaves the mark. `move_to_archive` has no mark yet, so it calls `mark_archive_write` in that case, and then still renames the folder. Keep the order: header, index line, then rename or removal of the mark.
- [ ] **Step 5: Repair in `recover()`,** after `finish_archive_moves` and `move_unreadable_archives`. For each id of `archived_task_ids` with no current header or with a mark: lock the task, load the record, build the header. Append all of them in one `append` call, then remove their marks. Skip a record this build cannot read, with no warning beyond the one `scanned` gives; warn and go on for any other failure. `finish_archive_moves` must no longer remove marks; this repair does. Log each entry of `written_headers` in `runtime.rs` at `info`: `daemon: wrote the header of an archived task`.
- [ ] **Step 6: Run** `cargo test --test integration task_archive` and `cargo test -p narsor-engine` — expected: all pass.
- [ ] **Step 7: Commit** `✨ [NARSOR] feat(engine): keep a header for each archived task`

---

### Task 3: List archived tasks from the headers

**Files:**
- Modify: `crates/narsor-engine/src/orchestration/store.rs`, `controller_protocol/service/tasks/summary.rs`, `controller_protocol/service/tasks/lookup.rs:27-95`
- Test: `tests/integration/task_archive.rs`

**Interfaces:**
- Consumes: `read_all`, `archived_task_ids`, `pending_archive_writes`, `archived_summary`.
- Produces:

```rust
pub(crate) enum ArchivedEntry { Header(Box<ArchiveHeader>), Record(Box<TaskRecord>) }
impl OrchestrationStore {
    /// Every archived task whose id is not in `listed`.
    pub(crate) fn archived_entries(&self, listed: &HashSet<TaskId>) -> Result<Vec<ArchivedEntry>>;
}
impl ProtocolService {
    fn complete_archived(&self, summary: TaskSummary, now: DateTime<Utc>, controller: Option<ControllerPresence>) -> TaskSummary;
}
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn the_history_from_headers_equals_the_history_from_the_records() {
    // three archived tasks and one active; set archive.requested_at of two records to
    // 2026-10-31T23:00:00Z and 2026-11-02T08:00:00Z, remove the headers folder
    let from_records = [Some(true), None].map(|archived| rows(archived));
    store.control.recover().unwrap();
    // headers now exist for 2026-10, 2026-11 and the current month
    assert_eq!([Some(true), None].map(|archived| rows(archived)), from_records);
    // rows(): the tasks as JSON without "as_of", in order
}

#[test]
fn a_task_without_a_usable_header_is_listed_from_its_record_and_one_without_a_folder_is_not() {
    // cut task-1's line; mark task-2 as pending with a stale title in its header line;
    // delete the folder of task-3 and keep its header
    assert_eq!(listed_ids, ["task-1", "task-2"]); // as a set
    assert_eq!(title_of("task-2"), title_in_record("task-2"));
}

#[test]
fn the_history_opens_no_task_record_however_large_the_archive() {
    // measure(|| list_tasks_where(&owner, Some(true))) with 5 and with 50 archived tasks
    assert_eq!(small.files_read, large.files_read);
}
```

- [ ] **Step 2: Run** `cargo test --test integration task_archive` — expected: the third test fails with 50 archived tasks reading more files.
- [ ] **Step 3: Implement.** Read in this order: folder names, headers, marks. A write that starts in between then gives the old or the new state, never a mix. In `list_tasks_where`, filter by owner, and sort pairs of key and summary: `(position_key, queue_sequence)` as `queue_order` does, and for `Some(true)` the archive time descending, then the task id descending, as today. `complete_archived` sets `as_of`, `controller`, `observation.freshness`, `actions = actions::offer(&summary)` and `panel`. An entry of kind `Record` goes through `summarize_with`.
- [ ] **Step 4: Run** `cargo test --test integration task_archive` and `cargo test --test integration task_store_conversion` — expected: all pass. A difference in the first test means that `summarize_with` treats archived tasks in a way the header misses: fix the header, not the test.
- [ ] **Step 5: Commit** `⚡️ [NARSOR] perf(engine): list archived tasks from their headers`

---

### Task 4: Remove the archive index

**Files:**
- Modify: `crates/narsor-engine/src/orchestration/{store,control_plane,scheduler}.rs`, `controller_protocol/service/tasks/{lookup,history,executions}.rs`, `crates/narsor-store/src/paths.rs`
- Modify: `docs/operations/updates.md`, `docs/dev/architecture.md`, the module comment of `store.rs`
- Test: `tests/integration/{task_archive,orchestration,task_store_conversion,backend_removal_compat}.rs`
- Delete: `tests/fixtures/persisted/archive_index_before_backend_removal.jsonl`

**Interfaces:**
- Produces: `OrchestrationStore::archived_records(&self) -> Result<Vec<TaskRecord>>` (by folder, through `scanned`).
- Removes: `ArchiveRow`, `archive_index`, `append_index_row`, `archived_tasks`, `bad_index_lines`. `ARCHIVE_INDEX_FILE` and `ARCHIVE_INDEX_LOCK_FILE` and their path functions stay, only for the cleanup.

- [ ] **Step 1: Change the tests to the new behavior**

```rust
// replaces an_archived_task_keeps_its_queue_number_its_key_and_its_place_in_the_stream
#[test]
fn the_stream_of_all_tasks_forgets_an_archived_task_and_the_stream_of_one_still_shows_it() {
    // `before`: the cursor while "first" runs; then archive it
    assert_eq!(cursor_after.position(&task("first")), 0);
    assert!(events_of_first(catch_up(None, before)).is_empty());
    assert!(events_of_first(catch_up(None, StreamCursor::default())).is_empty());
    assert_eq!(events_of_first(catch_up(Some(&task("first")), before)), [archived.revision]);
}

#[test]
fn the_first_start_replaces_the_archive_index_with_headers() {
    // two archived tasks and one archived record with "launch_spec": 1 (unreadable);
    // remove the headers folder, write any text to index.jsonl and index.lock
    store.control.recover().unwrap();
    assert!(!index_file.exists() && !index_lock.exists());
    assert_eq!(listed_ids, ["task-1", "task-2"]); // as a set
}
```

Also:
- `the_reads_of_active_tasks_open_the_same_files_however_large_the_archive`: `bytes_read` may grow by at most 256 bytes; drop the index growth.
- Crash, torn-line and later-write tests of the index: delete those that Tasks 1 and 2 cover. Keep the crash test of the move and the audit trail test, with header assertions.
- `orchestration.rs:1335`: read the archived ids through `archived_records`. `orchestration.rs:2424`: expect the reason `"the anchor is not a task in the queue"`. The end of the same test asserts that a new task takes a key above an archived task's: delete that part, since the key now depends on the creation time and the active tasks only. `orchestration.rs:1802`: remove the headers folder instead of the index.
- `task_store_conversion.rs`: after the conversion the cursor holds only `active-1` and `active-2`.
- `backend_removal_compat.rs`: drop the index fixture; assert that the archived task is listed and its header has no `backend_id`.

- [ ] **Step 2: Run** `cargo test --test integration` — expected: the changed tests fail.
- [ ] **Step 3: Change the readers**

| Reader | Change |
|---|---|
| `lookup.rs` `list_tasks_where` | The cursor advances over the active folder only |
| `history.rs` `catch_up` with `only = None` | `list_task_ids()` only |
| `control_plane.rs` `create_task` | Maxima over `list_tasks()` only; correct the comment |
| `scheduler.rs` `move_task` | Remove the anchor check; `reordered` already refuses an anchor outside the queue |
| `executions.rs` `owned_records` | `archived_records()` minus the ids already listed |

- [ ] **Step 4: Remove the index** and delete `index.jsonl` and `index.lock` at the end of the repair in `recover()`, only when no header failed. An unreadable record is not a failure.
- [ ] **Step 5: Run** `cargo test --workspace` — expected: all pass. `grep -rn "archive_index\b\|ArchiveRow" crates tests src` — expected: no output.
- [ ] **Step 6: Document.** `updates.md`: a new first section, "Update to the headers of archived tasks": what changes, that the first start converts by itself, that an older server shows an empty History after a downgrade and may give a task number twice, and that you back up `{state}/narsor-server/orchestration` before the update. Mark the index row of the older section as replaced. `architecture.md`: decision D98 with the spec as its source, and a note in D89 that D98 replaces its archive index. `store.rs`: the layout and the section "Archived tasks".
- [ ] **Step 7: Commit** `♻️ [NARSOR] refactor(engine): drop the archive index`

---

### Task 5: Wait 10 s for the archived list

**Files:**
- Modify: `crates/narsor-api-client/src/api/client.rs:573`
- Test: `tests/integration/api_client_failures.rs`

**Interfaces:**
- Produces: `const ARCHIVE_LIST_TIMEOUT: Duration = Duration::from_secs(10);`. The signature of `control_tasks_archived` does not change.

- [ ] **Step 1: Write the failing test.** A stub route `/control/v1/tasks` answers `{"tasks":[],"cursor":""}` after 1200 ms.

```rust
#[tokio::test]
async fn the_archived_list_outwaits_a_busy_server_and_the_active_list_does_not() {
    let client = ApiClient::new(address, "token");
    assert!(client.control_tasks_archived(true).await.is_ok());
    assert!(matches!(client.control_tasks_archived(false).await, Err(ClientError::Unavailable(_))));
}
```

- [ ] **Step 2: Run** `cargo test --test integration api_client_failures` — expected: the first assertion fails.
- [ ] **Step 3: Implement.** For `archived == true`, use `call_json` with `.timeout(ARCHIVE_LIST_TIMEOUT)` on the request; otherwise `get_json` as today.
- [ ] **Step 4: Run** `cargo test --test integration api_client_failures`, then `cargo test --workspace` — expected: all pass.
- [ ] **Step 5: Commit** `🐛 [NARSOR] fix(client): wait 10 s for the archived tasks`

---

## Check on a real archive

After Task 5, on a **copy** of a real state folder, in a release build: time `list_tasks_where(Some(true))` on an idle CPU and on one core shared with 8 busy loops. Before the change, 40 tasks took about 46 ms and about 400 ms. Report the new numbers; delete the copy.
