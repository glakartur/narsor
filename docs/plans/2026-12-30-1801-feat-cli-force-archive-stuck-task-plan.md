---
title: CLI Forced Archive of a Stuck Task - Plan
type: feat
date: 2026-12-30
topic: cli-force-archive-stuck-task
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# CLI Forced Archive of a Stuck Task - Plan

## Goal Capsule

- **Objective:** The owner of a task that is stuck in any state can remove it from the active list with one CLI command, and its Pod or runner process and its storage are deleted, also when the runner is absent, hung or unreachable. If something cannot be deleted, the owner learns exactly what remains and how to remove it.
- **Means:** `narsor-cli task archive TASK --force [--yes]` on the control-plane archive path that already accepts an archive in any state, without the owner's D80 offer check (KTD1). The controller reports what remains (KTD4).
- **Product authority:** GitHub issue #305 and the decisions settled with the issue author in the scoping session (Key Decisions below). The TUI and the web UI, the normal archive of a never-started task (#118, #308) and an administrator command are not in active scope.
- **Authority order:** Product Contract R-IDs win on behavior. KTDs win on mechanism inside the R-IDs. A unit overrides neither.
- **Execution profile:** one pull request, units U1 to U6 in dependency order. No unit needs its own PR: the wire changes are additive, and the update order (control plane first) is a deployment note, not a merge gate.
- **Stop conditions:** stop and report when a forced archive cannot keep the `Archiving` → `Archived` lifecycle unchanged, or when skipping `out` scripts needs a change to the stored gate format beyond the tombstone flag (KTD3).
- **Who finishes:** the implementer runs `cargo test --workspace` and the web UI unit tests (Verification Contract). No push or merge is part of this plan.
- **Open blockers:** none.

---

## Product Contract

### Summary

Add a forced archive to `narsor-cli task archive` with `--force`. It skips the owner's D80 offer check and takes the task through the control plane's own archive. It skips a gate's `out` scripts. The CLI waits for the controller to confirm the deletion, then reports what remains. The archived record shows that the archive was forced.

### Problem Frame

Since D80, the owner can archive a task only when its execution sits in a terminal state of the workflow. The documented way out for a stuck task is: restart, move the task to a terminal state by hand, then archive. Some tasks cannot follow that way. A runner or Pod that never becomes ready, a task so damaged that no action works, or an environment problem (quota, image, node) means that the runner never reports a terminal state. The owner then has no command that removes the task. It stays in the active list, holds its slot, and its Pod and storage stay in place until an administrator cleans up by hand.

### Key Decisions

- **One command with both effects: `task archive TASK --force [--yes]`.** An archive already makes the controller delete the workload and the storage, so a separate infrastructure-only command adds little. Governs R1, R5. (session-settled: user-approved — chosen over a separate `task kill` and over two commands: one path, the effects already go together)
- **A forced archive at a gate skips the gate's `out` scripts (D78).** The task is broken, and its exit scripts could act on a broken environment or on data from a failed run. Governs R4. (session-settled: user-approved — chosen over running them once as "archive wins" does today: a forced removal must not start new work)
- **History only after the controller confirms the deletion (today's rule).** The forced archive does not change the `Archiving` → `Archived` lifecycle. Until the confirmation, the task stays "archiving" and holds its slot. Governs R6, R7. (session-settled: user-directed — chosen over moving the task to History and freeing the slot at once with cleanup in the background)
- **Owner only, through `narsor-cli`.** Governs R2. (session-settled: user-approved — chosen over also adding a `narsor-admin` command: that needs its own access design)
- **A new architecture decision amends D80 for the CLI only.** D80 lists "a delete action for a stuck task" as a rejected alternative. The new decision accepts it for the CLI, and the TUI and web offer stays as D80 states it. Governs R10.

### Requirements

**Command and access**

- R1. `narsor-cli task archive TASK --force` archives the task in every state that is not archiving or archived: queued, starting, running, waiting for a person, stopped, failed, interrupted, `Unknown` and failed provisioning.
- R2. Only the task's owner can do a forced archive. The server uses the same owner check as for the other task commands, and a task of another owner is "not found".
- R3. A forced archive does not need the runner. It succeeds when the runner or Pod does not exist, does not answer, or never started.
- R4. A forced archive of a task that waits at a gate does not run the gate's `out` scripts, and drops the gate's queue entry.
- R5. A forced archive goes through the same control-plane archive as today (materials purged, queue entry dropped, slot released after the deletion), and the controller deletes the workload and the storage.

**Confirmation and report**

- R6. Before it sends the command, the CLI names the task (id and title), says that the workload and the storage will be deleted and cannot be restored, and that gate `out` scripts will not run. It then asks for confirmation. `--yes` skips the question. Without a terminal and without `--yes`, the CLI refuses and changes nothing.
- R7. After the server accepts the command, the CLI waits up to `--wait-secs` (default 60) for the task to become archived. If the task is archived, the CLI says so. If not, the CLI says that the task is still archiving, says which part remains (workload, storage, or both, with their names and the last backend error that the controller reported), gives a command to remove each part by hand for the task's backend (Kubernetes and local), and exits with a non-zero code.
- R8. Repeating the forced archive of a task that is archiving or archived converges like a normal archive. A repeat of a task that is still archiving waits and reports again, as R7 describes.

**History**

- R9. The archived record shows that the archive was forced: the outcome keeps its kind (`stopped`, `error`, `unfinished` or `terminal`) and adds a forced marker. `narsor-cli task show` and `task list --archived` show it, and the TUI and the web UI show it in History. The frozen run snapshot keeps what the runner reported last, if anything.

**Surfaces and documentation**

- R10. The TUI and the web UI do not offer a forced archive. The owner's normal archive offer and its D80 refusal do not change.
- R11. `docs/user/cli.md` describes `--force`, `--yes` and `--wait-secs`. The stuck-task section of `docs/user/tasks.md` describes when to use the command, what it deletes, that the `out` scripts are skipped, and what to do when parts remain. `docs/dev/architecture.md` gets the new decision that amends D80.

### Acceptance Examples

- AE1. **Covers R1, R3.** Given a task in failed provisioning (the Pod was refused by a quota), when the owner runs `task archive T --force --yes`, the task becomes archived, and its storage is deleted. No runner was involved.
- AE2. **Covers R1, R3.** Given a running task whose runner does not answer, when the owner runs the forced archive, the controller deletes the Pod and the storage, and the task is in History.
- AE3. **Covers R4.** Given a task that waits at a gate with `out` scripts, when the owner runs the forced archive, the task is archived and no `out` script runs.
- AE4. **Covers R7.** Given a controller that cannot delete the storage, when the wait ends, the CLI prints that the task is still archiving, names the storage that remains with the backend error and a manual removal command, and exits non-zero.
- AE5. **Covers R6.** Given no terminal and no `--yes`, when the owner runs `task archive T --force`, the CLI refuses and the task does not change.
- AE6. **Covers R2.** Given a task of another owner, the forced archive answers "not found".
- AE7. **Covers R9, R10.** Given a task archived by force while stopped, History shows the outcome `stopped` with the forced marker. The TUI and the web UI show no forced action for any task.

### Scope Boundaries

- No forced action in the TUI or the web UI.
- No `narsor-admin` command to remove another owner's task (a possible follow-up).
- The normal archive of a task that never started, in the TUI and the web UI (#118, #308).
- No change to the `Archiving` → `Archived` lifecycle: no tombstone without the controller's confirmation, and no early release of the slot.
- No change to `archive` without `--force`.

**Considered and not built**

- No `--json` output for `task archive`. No other owner command has one, and the exit code plus the text report cover the scripted use. Evidence that would change this: a script that must parse what remains.
- No kill of an `out` script that already runs when the forced archive arrives. The worker runs it to its end, and its result changes nothing (KTD3). Evidence that would change this: an `out` script that can do harm after the task is gone.
- No automatic retry of a failed deletion by the CLI. The controller already retries on every pass. The CLI only waits and reports.

### Deferred to Follow-Up Work

- A `narsor-admin` command that removes the task of another owner (needs its own access design).
- A forced action in the TUI and the web UI, if owners ask for it after D90 has run for some time.
- The normal archive of a never-started task in the TUI and the web UI (#118, #308).

### Dependencies / Assumptions

- The controller deletes the workload and storage without the runner (`Controller::archive` in `crates/narsor-controller-runtime/src/controller.rs`). It reports a failed deletion as "archive incomplete: …".
- The new request field and the new outcome marker are additive on the wire. An old server ignores `force`, so it does a normal archive that D80 refuses: no silent forced archive happens. An old client does not show the marker.
- Update order: the control plane first, as for D80 (`docs/operations/updates.md`).

### Outstanding Questions

**Resolved in planning**

- How the CLI learns which part remains, and the manual commands: KTD4 and KTD5.
- Where the gate `out` scripts are skipped: KTD3.

### Sources / Research

- GitHub issue #305; related #118 and #308.
- `docs/dev/architecture.md` D66, D78, D80.
- `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs` (`archive_reason`, `require_owner_command_available`), `crates/narsor-engine/src/controller_protocol/service/tasks/commands.rs` (`apply_command`), `crates/narsor-engine/src/orchestration/lifecycle.rs` (archive transitions).
- `crates/narsor-protocol/src/controller/task/summary.rs` (`TaskOutcomeView`, `TaskOutcomeKind`).
- `src/cli/remote.rs` (`TaskCommand::Archive`, `owner_command`, `operator_command` wait loop).
- `docs/plans/2026-11-20-002-feat-archive-task-run-snapshot-plan.md`.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **`force: bool` on `OwnerCommandRequest`; the server skips only the offer check.** `ProtocolService::command` (`crates/narsor-engine/src/controller_protocol/service/tasks/commands.rs`) keeps `owned_task` (R2), the idempotency key checks and the retry rule. With `force`, it does not call `require_owner_command_available` and passes the flag on to the control plane in `CommandRequest`. `force` with any command other than `archive` is refused with `400 force_not_applicable`. The field is `#[serde(default, skip_serializing_if = "std::ops::Not::not")]`; `OwnerCommandRequest` has no `deny_unknown_fields`, so an old server ignores it. Rejected: a new endpoint (`POST …/force-archive`) — a second route for the same command, with its own owner check to keep in step; a new `OwnerCommand::ForceArchive` variant — every `match` on `OwnerCommand` (lifecycle, receipts, TUI, web, events) would need a case, and an old server would reject the unknown variant with a parse error instead of the D80 refusal.
- KTD2. **The tombstone carries `forced`; the outcome view repeats it.** `ArchiveTombstone` (`crates/narsor-protocol/src/controller/runner/state.rs`) gets `forced: bool` (serde default, skipped when false). The control plane's `archive()` in `crates/narsor-engine/src/orchestration/control_plane.rs` sets it from `CommandRequest.force`. `TaskOutcomeView` gets `forced: bool` too, filled from `record.archive.forced` in `outcome_view` (`service/tasks/history.rs`). Clients read the marker from the outcome (R9), so History needs no second field. The archive header already stores the full summary, so new headers carry the marker with no header version change. Rejected: a `forced` field inside each `TaskOutcome` variant — the record's outcome can be set before the archive (terminal snapshot), and the marker is a fact about the archive, not about how the run ended.
- KTD3. **`TaskRecord::exiting_gate` returns `None` after a forced archive.** All `out` claims and the keep-the-entry rule (R18) go through `exiting_gate` (`crates/narsor-engine/src/orchestration/model.rs`): the hook claim (`observers/hooks.rs`), `remove_episode_entry_locked`, `entry_gates` and `exit_scripts_run` (`observers/entries.rs`). One check there (`archive.forced`) makes `drop_queue_entry_of` remove the entry at once, and no `out` is claimed for the watched gate or for an episode in `exiting_gates` (R4). An `out` already claimed before the archive runs to its end in the worker; its result is recorded on a task that has ended and starts nothing. A converging repeat (`ArchiveConverged`) does not change the tombstone, so a normal archive stays normal. Rejected: a flag on the queue entry — the entry is dropped anyway, and the hook claim reads the task, not the entry; clearing `watched_gate` at archive — it loses what History and the frozen run show about the gate.
- KTD4. **The controller reports what remains in `ObservedSummary.remaining`.** A new `remaining: Vec<RemainingResource>` (serde default, skipped when empty) on `ObservedSummary`. Each item has `part` (`workload` | `storage` | `reader`, with `#[serde(other)] Unrecognized`), `name` (for example `Pod narsor-…`, `PVC narsor-…`, `directory /…`), and `removal` (the manual command, `Option<String>`). The controller fills it on the three archive paths that do not complete:
  1. Backend error: the controller observes the task (`backend.observe`) to learn which parts are still there, then reports `Status` with the detail `archive incomplete: <backend error>` and the parts. When the observation fails too, it lists both parts.
  2. Progress not complete (`Removal::InProgress`, for example a Pod stuck in `Terminating`): it reports `Status` with the detail `archive in progress: …` and the parts not yet complete.
  3. Reader not gone: for an `Archive` action, `reconcile` removes the read-only reader (D63, `clear_reader`) before it calls `Controller::archive`, and returns `Settling` while the reader stays. On that path the controller reports `Status` with the detail `archive waiting for the reader: …` (the backend error, or "still being deleted") and the reader part. A reader that stays also keeps the storage, so this path is the stuck-node case for a stopped or interrupted task.
  `report_status` already drops a repeat of the same summary, so a stuck archive does not flood the record. This also fixes today's error path, which always reports "storage present, workload absent". Rejected: names in the detail text only — the CLI cannot tell the parts apart or print a command per part; the CLI derives names and commands — it does not know the namespace, the local storage root or the local work mode.
- KTD5. **The backend writes the manual command.** A new `ExecutionBackend` method returns, for a part of `TaskResources`, its display name and removal command. Kubernetes: `kubectl -n <namespace> delete pod <name> --grace-period=0 --force` for the workload and the reader Pod, and `kubectl -n <namespace> delete pvc <name>`. Local process mode: the runner or reader pid when known (`kill <pid>`) and `rm -rf '<storage dir>'`. Local Docker mode: `docker rm -f <container>` and the same `rm -rf`. The testkit and scripted backends return a fixed text. Rejected: a fixed table in the CLI — see KTD4.
- KTD6. **The CLI reads the task first, then asks, sends, and polls.** `task archive --force` loads the task (`control_task`): a 404 ends with "not found" before any question (R2). Then:
  - `Archived`: print "already archived", exit 0, send nothing (R8).
  - `Archiving`: send nothing and ask nothing; wait and report as for a new forced archive (R8).
  - Any other state: ask (R6), send `archive` with `force`, then poll `control_task` once a second until `runner_state` is `Archived` or `--wait-secs` ends (R7). `TaskState` cannot be the test: an `Archiving` task reads `Finished`.
  On a timeout, the report reads `observation.summary.remaining` and `detail`, and `controller` presence. With no remaining parts on record (old controller, or no report yet), it says that the controller has not reported what remains, and when the controller is offline or stale it says that too. The CLI exits non-zero.
- KTD7. **The old-server case is detected, not guessed.** When the answer's tombstone has `forced: false` for a task that was not archival before, the server did a normal archive. The CLI then warns that the server does not know `--force` and that the gate's `out` scripts may run once. When the server refuses with `action_unavailable`, the CLI adds that an older server does not know `--force` and the control plane must be updated first.
- KTD8. **New decision D90 in `docs/dev/architecture.md`.** It amends D80 for `narsor-cli` only: an owner forced archive skips the offer check, skips `out` scripts, and is marked in History. The D80 row gets "(Amended by D90 for `narsor-cli task archive --force`.)" in the same way D66 notes D80.

### High-Level Technical Design

Forced archive across the processes:

```mermaid
sequenceDiagram
    participant CLI as narsor-cli
    participant API as control plane (ProtocolService)
    participant CP as ControlPlane record
    participant OBS as observers (queue entries, hooks)
    participant CTL as controller
    participant BE as backend (k8s / local)
    CLI->>API: GET task (owner check, 404 for another owner)
    CLI->>CLI: confirm (or --yes; refuse without a terminal)
    CLI->>API: POST commands {archive, force: true}
    API->>CP: CommandRequest{force} without the offer check
    CP->>CP: Archiving, tombstone.forced = true, outcome frozen
    API->>OBS: purge materials, drop queue entry (exiting_gate = None)
    loop each pass
        CTL->>BE: stop_reader(task), then archive(task)
        alt both parts gone
            CTL->>CP: ResourcesDeleted -> Archived
        else error or in progress
            CTL->>BE: observe(task) (error path only)
            CTL->>CP: Status {detail, remaining[name, removal]}
        else reader not gone
            CTL->>CP: Status {detail, remaining[reader]}
        end
    end
    loop every second until Archived or --wait-secs
        CLI->>API: GET task
    end
    CLI->>CLI: "archived" (exit 0) or report remaining (exit non-zero)
```

The task's state does not change shape: `any non-archival ──archive──▶ Archiving ──ResourcesDeleted──▶ Archived` (`lifecycle.rs`). Only the offer check and the gate's `out` change.

### Assumptions

- **`--wait-secs` default is 60.** Taken from the confirmed scope. Not taken: 30 like the operator commands — a Pod deletion with a 30 s grace period and a PVC deletion after it can take longer than 30 s.
- **A repeated forced archive of an archiving task sends no command; it waits and reports.** The archive is already ordered, and a converging command only adds a receipt. Not taken: sending the command again — it changes nothing (KTD3: a converge keeps the tombstone), and a confirmation for it would ask about a deletion that is already decided.
- **A forced repeat of a normal archive that is still archiving keeps it normal.** Its `out` scripts may already run, and the slot and History rules are the same. Not taken: turning the tombstone forced — it would stop an `out` that the normal archive already promised to run once.
- **The confirmation is a plain `[y/N]` line on stderr, read from stdin.** It mirrors `confirm` in `src/cli/harness_profile/mod.rs`, moved to `src/cli/prompt.rs`. "A terminal" means `prompt::is_available()` (stdin and stderr are terminals). Not taken: the arrow-key menu — more code for one yes/no.
- **`--yes` and `--wait-secs` need `--force`** (clap `requires`). Not taken: accepting them alone — a normal archive asks nothing today, so `--yes` would mean nothing.
- **The forced marker shows as ` (forced)` after the outcome label** in the CLI, the TUI and the web UI, for example `stopped (forced)`. Not taken: a separate column — the History table is already wide.
- **The manual commands name the parts that the controller found, and a person with access to the backend runs them.** After that, the controller's next pass finds nothing and reports `ResourcesDeleted`. The CLI report says to run the same command again to wait for it. Not taken: a "mark as deleted" command — it would break the rule that History follows the controller's confirmation.
- **`task show` of an archived task gets an `Outcome` line, and `task list --archived` adds the outcome to each line.** Neither shows the outcome today, and R9 asks for both. Not taken: showing it only when forced — one rule is easier to read.
- **The owner sees resource names and the namespace or local path in the report.** The scope asks for names and a manual command, and the owner of a local controller is also its operator. On a shared cluster, the owner gives the command to the administrator; the docs say so. Not taken: hiding names from the owner — then R7 cannot be met.

### Risks

| Risk | Mitigation |
| --- | --- |
| The new `exiting_gate` rule removes the entry of an episode whose `out` is already running; its result arrives with no entry. | `settle_hook` and `drop_left_entry` already handle a removed entry. U2 adds a test that settles a claimed `out` after a forced archive and checks that no new claim starts and nothing fails. |
| The controller's error path now calls `observe`, which can fail or be slow on a broken backend. | One extra call per failed pass. When it fails, both parts are listed. `report_status` drops repeats. |
| An old CLI or TUI deserializes a summary with the new fields. | All new fields are optional with serde defaults, and no protocol type in the path has `deny_unknown_fields`. |
| An old control plane ignores `force`, so the R6 promise that `out` scripts do not run could break. | An old server archives only at a terminal state of the workflow (D80). There the runner has left the gate, so no `out` of the watched gate is due; elsewhere it refuses. KTD7 warns in both cases, and the update order puts the control plane first. |
| `force` bypasses D80, which protected owners from removing a running task by mistake. | The CLI asks with the task's id and title, and names what is deleted. A script must pass `--yes` on purpose. |

### System-Wide Impact

- **Wire:** `OwnerCommandRequest.force`, `ArchiveTombstone.forced`, `TaskOutcomeView.forced`, `ObservedSummary.remaining` — all additive. The controller report and the owner summary share `ObservedSummary`.
- **Stored data:** the task record gains `archive.forced` and `observation.summary.remaining`. Both are optional. No record version bump: per `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`, records do not deny unknown fields, so a rollback reads them and drops the keys at the next save.
- **Update order:** control plane, then controllers, then clients (`docs/operations/updates.md`). A new controller against an old control plane sends `remaining`, which the old server ignores.
- **Surfaces:** the CLI gets the command. The TUI and the web UI get only the marker in History (R10).

---

## Implementation Units

### U1. Wire fields for the forced archive

**Goal:** add the four additive fields and the `RemainingResource` and `ResourcePart` types to the protocol.

**Requirements:** R1, R4, R7, R9 (wire part).

**Dependencies:** none.

**Files:**
- Modify: `crates/narsor-protocol/src/controller/task/owner_command.rs` (`OwnerCommandRequest.force`)
- Modify: `crates/narsor-protocol/src/controller/runner/state.rs` (`ArchiveTombstone.forced`, `ObservedSummary.remaining`, `RemainingResource`, `ResourcePart`)
- Modify: `crates/narsor-protocol/src/controller/task/summary.rs` (`TaskOutcomeView.forced`)
- Modify: every struct literal of these types (about 19 `OwnerCommandRequest`, 3 `ArchiveTombstone`, 7 `TaskOutcomeView` sites in `src/`, `crates/`, `tests/`), set to the default value
- Test: `crates/narsor-protocol/src/controller/task/summary.rs` (`mod tests`), `crates/narsor-protocol/src/controller/runner/state.rs` (new `mod tests` when it has none)

**Approach:**
- KTD1, KTD2, KTD4 own the field shapes. `ResourcePart` follows `TaskOutcomeKind`: snake_case with `#[serde(other)] Unrecognized`.
- Keep `skip_serializing_if` on every new field, so an unforced request and summary serialize byte for byte as today.

**Patterns to follow:** `archived_run_totals_read_back_from_what_an_older_server_sends` in `summary.rs` tests; the `Unrecognized` pattern of `TaskOutcomeKind`.

**Test scenarios:**
- `summary.rs`: `a_forced_outcome_says_so_and_an_unforced_one_looks_as_before` — `TaskOutcomeView{kind: Stopped, forced: true}` serializes as `{"kind":"stopped","forced":true}`; `forced: false` serializes as `{"kind":"stopped"}`; the old shape without `forced` reads back as `false`.
- `state.rs`: `remaining_parts_read_back_from_old_and_newer_controllers` — an `ObservedSummary` without `remaining` reads with an empty list; `workload`, `storage` and `reader` round-trip; a part `"part":"gpu"` reads as `Unrecognized` and does not fail the summary; an empty list is not serialized.
- `owner_command.rs` (or `state.rs`): `an_archive_request_without_force_is_the_old_shape` — `OwnerCommandRequest` with `force: false` serializes without the key, and `{"command":"archive","idempotency_key":"k"}` reads with `force: false`.

**Verification:** the workspace builds, and old-shape JSON reads with the defaults.

### U2. Forced archive in the control plane

**Goal:** the owner's archive with `force` skips the offer check, marks the tombstone, and makes the gate's `out` scripts not run.

**Requirements:** R1, R2, R3, R4, R5, R8, R9 (record part), R10 (the normal path does not change).

**Dependencies:** U1.

**Files:**
- Modify: `crates/narsor-engine/src/controller_protocol/service/tasks/commands.rs` (`command`: KTD1)
- Modify: `crates/narsor-engine/src/orchestration/model.rs` (`CommandRequest.force` with `new()` keeping `false` and a `forced()` builder; `TaskRecord::exiting_gate`: KTD3)
- Modify: `crates/narsor-engine/src/orchestration/control_plane.rs` (`archive()` sets `forced`: KTD2)
- Modify: `crates/narsor-engine/src/controller_protocol/service/tasks/history.rs` (`outcome_view` fills `forced`)
- Modify: the `CommandRequest { … }` literals (about 6) to set `force: false`
- Test: `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs` (`mod tests`)
- Test: `crates/narsor-engine/src/controller_protocol/service/tests.rs`
- Test: `tests/integration/queue_hooks.rs`
- Test: `tests/integration/observers_queue_entries.rs`

**Approach:**
1. In `command`, refuse `force` with a non-archive command before any other check except the owner lookup (`force_not_applicable`).
2. With `force` and not a retry, skip `require_owner_command_available`. Keep `refuse_reserved_key` and `owned_task`.
3. `apply_command_on` already purges materials, drops the queue entry and wakes the claims for every archive; with KTD3, `drop_queue_entry_of` now removes the entry at once.
4. A forced archive of an archival task takes the `ArchiveConverged` branch and keeps the tombstone as it is.

**Patterns to follow:** `archive_is_offered_and_taken_only_at_a_terminal_state_of_the_workflow` and `a_repeated_archive_of_an_archiving_task_is_answered_not_refused` in `actions.rs` tests; `a_task_archived_at_the_gate_ends_at_once_and_runs_out_once` in `queue_hooks.rs`; `an_archive_at_the_gate_removes_the_entry_at_once` in `observers_queue_entries.rs`.

**Test scenarios:**
- `actions.rs` tests, table-driven: `a_forced_archive_is_taken_in_every_state_the_offer_refuses` — Covers AE1, AE2. For queued, provisioning with `ProvisioningFailed`, running with a stale runner, waiting for input, stopped, failed, interrupted and `Unknown`: `command(owner, id, {archive, force: true})` succeeds, `runner_state` becomes `Archiving` (or `Archived` when `resources_may_exist` is false), and `archive.forced` is `true`. The same request without `force` is still refused with `action_unavailable` and the D80 reason (R10).
- `actions.rs` tests: `a_forced_archive_of_another_owners_task_is_not_found` — Covers AE6. The other owner gets `ProtocolError::NotFound`, and the task's revision does not change.
- `actions.rs` tests: `force_with_another_command_is_refused_and_changes_nothing` — `{pause, force: true}` answers `400 force_not_applicable`; no receipt is added.
- `actions.rs` tests: `a_forced_repeat_of_an_archiving_task_converges_without_marking_it` — a normal archive at a terminal state, then a forced one with a new key: the answer is not refused, `archive.forced` stays `false`, and the receipt count grows by one.
- `service/tests.rs`: `a_forced_archive_lists_its_outcome_with_the_marker` — Covers AE7 (record part). A stopped task archived by force, then `ResourcesDeleted`: the archived list shows `outcome {kind: stopped, forced: true}`; a task archived normally shows `forced` absent.
- `queue_hooks.rs`: `a_task_archived_by_force_at_the_gate_runs_no_out_and_drops_its_entry` — Covers AE3. A task waits at a watched gate whose queue has an `out` script; the owner's forced archive through `ProtocolService::command`; the queue entry is gone at once, a claim pass claims no `out`, and the task's gate history has no `out` attempt.
- `queue_hooks.rs`: `an_out_claimed_before_a_forced_archive_settles_and_starts_nothing_new` — an `out` of an episode the task left is claimed, then the task is archived by force; the claimed run's result is recorded without error, and no further `out` is claimed.
- `observers_queue_entries.rs`: no new case; `an_archive_at_the_gate_removes_the_entry_at_once` must stay green, which proves the normal path did not change.

**Verification:** a forced archive reaches `Archiving` from each state with no runner involved, and the gate tests show no `out` claim.

### U3. The controller reports what remains

**Goal:** a stuck or failed archive tells the control plane which parts remain, with names and manual removal commands.

**Requirements:** R3, R7 (data part).

**Dependencies:** U1.

**Files:**
- Modify: `crates/narsor-controller-runtime/src/backend.rs` (new `ExecutionBackend` method for a part's name and removal command: KTD5)
- Modify: `crates/narsor-controller-runtime/src/controller.rs` (`archive`, the reader gate in `reconcile`, `summary`: KTD4)
- Modify: `crates/narsor-controller-runtime/src/testkit.rs` (delegate the new method)
- Modify: `crates/narsor-controller/src/kubernetes/mod.rs` (Pod and PVC commands with the namespace)
- Modify: `crates/narsor-controller/src/local/backend.rs` (process pid or Docker container, and the storage directory)
- Test: `crates/narsor-controller-runtime/src/controller.rs` (`mod tests`, the `Rig`)
- Test: `crates/narsor-controller/src/kubernetes/mod.rs` tests, `crates/narsor-controller/src/local/backend.rs` tests

**Approach:**
1. In `Controller::archive`, on `Ok(progress)` not complete, build `remaining` from the parts whose `Removal` is not complete and call `report_status` with `archive in progress: …`.
2. On `Err`, call `backend.observe`; build `remaining` from the observed workload and storage (`StorageState::Present` or `Deleting` count as remaining). When `observe` fails, list both. Report `archive incomplete: <error>`.
3. In `reconcile`, when the action is `Archive` and `clear_reader` does not confirm the reader gone, report the reader part (KTD4 path 3) before returning `Settling`. `Start` and `Provision` keep today's silent wait.
4. Keep `summary()` for the other callers; add the parts only on these three paths.
5. Shell-quote paths in local commands. Names derived from a `TaskId`-validated key need no quoting.

**Patterns to follow:** `an_archive_removes_the_reader_before_the_storage` in `controller.rs` tests; `names::workload`/`names::storage` in `crates/narsor-controller/src/kubernetes/names.rs`; `storage_dir` and `runner_pid` in the local backend.

**Test scenarios:**
- `controller.rs`: `a_failed_archive_reports_the_parts_that_remain_with_the_error` — Covers AE4 (data part). The scripted backend fails `archive` with "permission denied", and `observe` returns storage present and no workload. The report is `Status` with detail `archive incomplete: permission denied` and `remaining` = one storage part with its name and removal text; no `ResourcesDeleted` is sent.
- `controller.rs`: `an_archive_stuck_on_its_workload_reports_it_once` — the backend returns `workload: InProgress` on two passes. One `Status` report names the workload (and the storage that waits for it); the second pass sends no new report.
- `controller.rs`: `a_failed_archive_that_cannot_observe_lists_both_parts` — `archive` and `observe` both fail; `remaining` has a workload and a storage part.
- `controller.rs`: `an_archive_held_by_a_reader_that_will_not_go_reports_the_reader` — desired `Archiving` with a reader whose `stop_reader` stays `InProgress` (then fails): one `Status` report with detail `archive waiting for the reader: …` and `remaining` = the reader part with its name and removal text; `archive` is not called while the reader stays.
- `controller.rs`: `a_complete_archive_still_reports_resources_deleted` — Covers AE1, AE2 (controller part). A workload that does not answer and a storage that exists: `archive` completes, `ResourcesDeleted` is sent, and no runner call is made.
- `kubernetes/mod.rs` tests: `removal_commands_name_the_namespace_and_the_resource` — for namespace `narsor-tasks` and key `t-1`, the workload command is `kubectl -n narsor-tasks delete pod <names::workload> --grace-period=0 --force`, the reader command deletes `pod <names::reader>` the same way, and the storage command deletes `pvc <names::storage>`.
- `local/backend.rs` tests: `removal_commands_fit_the_work_mode` — process mode gives `kill <pid>` when a pid is live and `rm -rf '<storage dir>'`; Docker mode gives `docker rm -f <container>`.

**Verification:** a controller test sees `remaining` on the control plane's record for each non-complete path, and the complete path is unchanged.

### U4. `narsor-cli task archive --force`

**Goal:** the owner's command: flags, confirmation, send, wait, report.

**Requirements:** R1, R6, R7, R8, AE4, AE5.

**Dependencies:** U1, U2 (U3 for the content of the report).

**Files:**
- Modify: `src/cli/remote.rs` (`TaskCommand::Archive(ArchiveArgs)`, a forced-archive function next to `owner_command`)
- Modify: `src/cli/prompt.rs` (move `confirm` here from `src/cli/harness_profile/mod.rs`)
- Modify: `src/cli/harness_profile/mod.rs` (use the moved `confirm`)
- Modify: `src/cli/task_text.rs` (confirmation text, the archived line, the timeout report)
- Modify: `tests/integration/main.rs` (register the new module)
- Test: `tests/integration/cli_task_text.rs`
- Test: `tests/integration/cli_force_archive.rs` (new)

**Approach:**
1. `ArchiveArgs` flattens `CommandArgs` and adds `--force`, `--yes` and `--wait-secs <SECONDS>` (default 60); `--yes` and `--wait-secs` require `--force`. Without `--force`, the path is today's `owner_command`.
2. The flow is KTD6. The forced-archive function takes the "is there a terminal" answer and the question as inputs, so the integration test can drive it without a terminal.
3. Without `--yes` and without a terminal: fail with "refusing to archive by force without a terminal: add --yes" before any write (R6).
4. KTD7 for the old-server warning.
5. All text that comes from the server or the controller goes through `without_unsafe_chars`.

**Patterns to follow:** `operator_command` wait loop in `src/cli/remote.rs`; the in-process server harness in `tests/integration/cli_execution_reads.rs`; text tests in `tests/integration/cli_task_text.rs`.

**Test scenarios:**
- `cli_task_text.rs`: `the_force_question_names_the_task_and_what_is_lost` — the question text has the task id and title, "workload and storage", "cannot be restored" and "out scripts will not run".
- `cli_task_text.rs`, table-driven: `the_timeout_report_names_each_remaining_part` — Covers AE4. Cases: storage only (name, removal command, the `archive incomplete: …` detail), workload and storage, the reader only (`archive waiting for the reader: …`), no `remaining` on record ("the controller has not reported what remains"), and a stale controller ("no controller has reported since …"). Each report says the task is still archiving and how to wait again.
- `cli_force_archive.rs`: `a_forced_archive_waits_until_the_controller_confirms_the_deletion` — Covers AE1. An in-process server; a task in failed provisioning; the forced archive with `yes`; the test plays the controller and reports `ResourcesDeleted` while the CLI waits; the command ends with success and the task is `Archived` with `archive.forced`.
- `cli_force_archive.rs`: `a_forced_archive_that_times_out_reports_and_fails` — Covers AE4. The test plays the controller with a `Status` report that has a storage part and an error; with `wait_secs = 1`, the command fails (non-zero) and its output names the storage and the removal command; the task stays `Archiving`.
- `cli_force_archive.rs`: `without_a_terminal_and_without_yes_nothing_is_sent` — Covers AE5. The task's revision and receipts are unchanged, and the error says to add `--yes`.
- `cli_force_archive.rs`: `a_task_of_another_owner_is_not_found_before_any_question` — Covers AE6. The question function is never called, and the error is "Task '<id>' not found."
- `cli_force_archive.rs`: `a_repeat_on_an_archived_task_says_so_and_sends_nothing` — R8. The receipt count does not change, and the exit is success.

**Verification:** each scenario passes against the in-process server; `narsor-cli task archive --help` lists the three flags.

### U5. The forced marker in History

**Goal:** the CLI, the TUI and the web UI show the outcome with ` (forced)` for a forced archive.

**Requirements:** R9, R10, AE7.

**Dependencies:** U1, U2.

**Files:**
- Modify: `src/cli/task_text.rs` (`outcome_label` moved here from `src/tui/task_app/history_table.rs`, with the marker; `list_line` adds the outcome for an archived task; `detail_lines` adds an `Outcome` line for an archived task)
- Modify: `src/tui/task_app/history_table.rs` (use the shared `outcome_label`)
- Modify: `crates/narsor-web/ui/js/history.js` (`outcomeText` adds the marker)
- Test: `tests/integration/cli_task_text.rs`
- Test: `tests/integration/tui_render.rs`
- Test: `crates/narsor-web/ui-tests/history.test.mjs`

**Approach:**
- The TUI already uses `crate::cli::task_text` (`short_age`), so the label moves there and the TUI imports it.
- The web History uses `row.outcomeText` in the table and the details; add the marker in `outcomeText` only.
- No action, key or menu item is added to the TUI or the web UI (R10).

**Patterns to follow:** `outcome_label` cases; `the outcome reads as the contract says` in `history.test.mjs`; `show_of_an_archived_task_lists_each_step_with_its_model_and_cost` in `cli_task_text.rs`.

**Test scenarios:**
- `cli_task_text.rs`, table-driven: `the_outcome_label_adds_the_forced_marker` — `stopped`+forced → `stopped (forced)`; `in review`+forced → `in review (forced)`; `completed` not forced → `completed`; no outcome → `unknown`.
- `cli_task_text.rs`: `an_archived_task_shows_its_outcome_in_show_and_list` — Covers AE7. `detail_lines` has `Outcome    stopped (forced)`, and `list_line` ends with the outcome.
- `tui_render.rs`: `the_history_row_of_a_forced_archive_shows_the_marker` — the History table renders `stopped (forced)` in the outcome cell.
- `history.test.mjs`: extend `the outcome reads as the contract says` with `{kind: 'stopped', forced: true}` → text `stopped (forced)`, and `{kind: 'terminal', status: 'failed', forced: true}` → `failed (forced)`.

**Verification:** the three surfaces show the same label for the same outcome.

### U6. Documentation

**Goal:** every document that describes the changed behavior says what a forced archive does.

**Requirements:** R11, R10.

**Dependencies:** U1 to U5 (the texts must match the code).

**Files:**
- Modify: `docs/user/cli.md` — the `# steer` line for `archive`, and a short paragraph on `--force`, `--yes`, `--wait-secs` with a link to the stuck-task section.
- Modify: `docs/user/tasks.md` — the Lifecycle "Archive" bullet (mention the forced exception with a link); `### Archive` gets a subsection "Remove a stuck task" (the troubleshooting place): when to use it, what it deletes, that `out` scripts are skipped, the slot stays held until the controller confirms, and what to do with the report (run the removal commands, or give them to the administrator on a shared cluster, then run the command again).
- Modify: `docs/user/automations.md` — "The task ends at the gate": a forced archive runs no `out`; the "only from the control plane" sentence now also names the forced archive.
- Modify: `docs/user/web.md` — the History outcome sentence: the ` (forced)` marker.
- Modify: `docs/user/tui.md` — the *History* row says the outcome shows ` (forced)`; the *Archive* row stays as it is (R10).
- Modify: `docs/dev/architecture.md` — new row D90 (KTD8) and the amendment note on D80.
- Modify: `docs/dev/domain-model.md` — "A finished, archived or deleted task loses it; when it ended at the gate, `out` runs once": add "except after a forced archive".
- Modify: `docs/operations/updates.md` — a new top section "Update to the forced archive of a stuck task": what changes (table), update order (control plane, controllers, clients), what an old server does with `--force`, rollback.
- Modify: `docs/sources/narsor-owner-api-wire-reference.md` — `OwnerCommandRequest.force`, the `force_not_applicable` error, `ArchiveTombstone.forced`, `ObservedSummary.remaining`, `TaskOutcomeView.forced`.
- Test: `tests/integration/docs_links.rs` (existing, must pass).

**Approach:** follow `docs/dev/writing-docs.md`: the full description lives once, in `docs/user/tasks.md` "Remove a stuck task"; `cli.md`, `automations.md` and `updates.md` give one sentence and a link.

**Test expectation:** none beyond `docs_links` — documentation only.

**Verification:** `docs_links` passes, and a grep for `only at a terminal state` in `docs/user` finds no sentence that now contradicts the forced archive.

---

## Verification Contract

| Gate | What it proves |
| --- | --- |
| `cargo build --workspace --bins` | All struct literals have the new fields. |
| `cargo test --workspace` | U1 to U5 tests and the unchanged D80 and gate tests; `docs_links` for U6. CI runs it with `--locked`. |
| `node --test crates/narsor-web/ui-tests/*.mjs` | The web History marker (U5). `cargo test` does not run the web UI tests. |

No `#[ignore]`d test is needed: the controller and CLI tests use scripted backends and the in-process server.

---

## Definition of Done

- AE1 to AE7 each have a passing test named in U2 to U5.
- `archive` without `--force` behaves as before: the D80 tests in `actions.rs` and `a_task_archived_at_the_gate_ends_at_once_and_runs_out_once` pass unchanged.
- The TUI and the web UI send no `force` and offer no new action.
- Every document listed in U6 is updated, and `docs_links` passes.
- `cargo test --workspace` and the web UI tests pass.
- No dead code from abandoned approaches is left in the diff.
