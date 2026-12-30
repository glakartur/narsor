---
title: Output of Failed Automation Runs - Plan
type: feat
date: 2026-12-30
topic: automation-run-output
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Output of Failed Automation Runs - Plan

## Goal Capsule

- **Objective:** A person who sees a failed automation run in the TUI, the
  CLI or the server log can read why it failed (the script's stderr and
  stdout) without `--json | jq`, and the control plane state holds only the
  current error of each automation and queue entry, not a history.
- **Product authority:** GitHub issue #301 and the scope dialogue with its
  author on 2026-12-30.
- **Open blockers:** none.
- **Means:** one error file per level in the existing `errors/` directory, cleared by success and by the entry leaving its queue (KTD1–KTD3). One `warn` event per failed or lost run (KTD4), on by default for `narsor-server` only (KTD5). A read-only third TUI level and a `--errors` CLI flag over data the wire already carries (KTD6, KTD7).
- **Authority order:** Product Contract (R-IDs) > Planning Contract (KTD-IDs) > Implementation Units. On product behavior the R wins. On mechanism the KTD wins.
- **Execution profile:** one pull request, units U1–U7 in dependency order. No unit is behind a flag.
- **Stop conditions:** stop and report when the change needs a new wire field or endpoint, a change of the `RunFailure` file format, or a change in the observer worker or masking (all out of scope). Also stop when a pair lock would have to be taken while `entries.lock` or another pair's lock is held.
- **Finishes and ships:** the `ce-work` executor implements U1–U7 and runs `cargo test --workspace`. The person who confirmed the scope merges.
- **Product Contract preservation:** Product Contract unchanged.

---

## Product Contract

### Summary

The TUI and `narsor-cli queue show` show the stderr and stdout that the
control plane already keeps for a failed run. The control plane keeps only
the last error per level and clears it on the next success; the history of
failures moves to the server log, which is on (`warn`) by default.

### Problem Frame

The queue view shows a failed run as one line, for example
`the script exited with code 1`. The cause is in the script's stderr. The
control plane keeps it (masked, at most 64 KiB) and sends it in
`ObserverRunErrorView.stdout/stderr`; the WebUI shows it, the TUI and the
text output of `queue show` drop it. At the same time the store keeps up to
20 errors per pair (`KEPT_RUN_FAILURES`), and a success does not clear them,
so the state shows old failures as if they were current. The server does not
log failed runs, and its default `log_level` is `off`.

### Key Decisions

- **One error per level, cleared by success.** Errors are state, not
  history. Governs R1–R4. (session-settled: user-directed — chosen over the
  current list of 20 per pair: the person does not want a history of errors
  in the state files.)
- **History lives in the server log.** Governs R5, R6. (session-settled:
  user-directed — chosen over keeping the default `off` or a dedicated log
  file: docker and journald collect stderr, the standard place.)
- **The autostart log does not change.** `{state}/run/narsor-server.log`
  keeps its current behaviour, with no rotation. (session-settled:
  user-directed — chosen over rotation or a start under `systemd-run --user`:
  the systemd start changes process lifetime and environment and is a
  follow-up.)
- **TUI levels: Enter goes down, Esc goes up.** Governs R8, R9.
  (session-settled: user-directed — chosen over a new letter key.)
- **CLI shows output only on request.** Governs R10. (session-settled:
  user-directed — chosen over printing the stderr tail by default.)

### Requirements

**Retention in the control plane**

- R1. The store keeps at most one error per level: one for the runs of a
  queue/automation pair that have no queue entry, and one per queue entry of
  that pair.
- R2. A failed or lost run replaces the error of its level.
- R3. A successful run of any phase (`in`, `check`, `out`) deletes the error
  of its level; a successful run with no entry does not delete entry errors,
  and the reverse.
- R4. The error of a queue entry is deleted when that entry leaves the
  queue. Error files that break R1 (from the old limit of 20) are deleted
  the next time the store writes or clears an error of that pair.
- R4a. The wire shape does not change: `ObserverQueueView` still carries the
  `errors` list of `ObserverRunErrorView`, now with at most one pair-level
  error plus one per entry.

**Server log**

- R5. The control plane logs each failed or lost run as one `warn` event
  with: run id, queue, automation, phase, status, exit code, task and entry
  (when there is one), the error text, and the last 20 lines of the masked
  stderr. It never logs unmasked output.
- R6. The default `log_level` of `narsor-server` is `warn`, not `off`.
  `log_level: off` and `RUST_LOG` still override it.

**TUI (Automations view, queue level)**

- R7. Under each error that the automation description shows, the
  description shows the last 5 lines of its stderr; when stderr is empty,
  nothing more.
- R8. `Enter` on the highlighted automation opens a third level: its kept
  errors, each with its one-line header and full stderr and stdout, labelled.
  With no kept errors it says so. `PageUp`/`PageDown` scroll it.
- R9. `Esc` on the third level goes back to the queue with the same
  automation highlighted. The help (`?`) lists the new keys.

**CLI**

- R10. `narsor-cli queue show QUEUE --errors` prints, under each printed
  error, its full stderr and stdout, labelled. Without the flag the text
  output is unchanged. `--json` is unchanged.

**Documentation**

- R11. `docs/user/automations.md` (sections 8 and 9) says the retention
  rule of R1–R4 and where to read the output of a failed run: TUI `Enter`,
  WebUI, `queue show --errors`, the server log.
- R12. `docs/user/cli.md` (`queue`) documents `--errors`; the operations
  documentation states the new default `log_level` and where the log is
  read: `kubectl logs`, `docker logs`, `journalctl`, and for autostart
  `{state}/run/narsor-server.log`.

### Acceptance Examples

- AE1 (Covers R1–R3). A scheduled `check` of pair P fails twice, then
  succeeds. After the failures the queue view has one pair-level error
  (the second); after the success it has none.
- AE2 (Covers R3). Entry E of pair P has an error from `check`. A pair-level
  run of P succeeds: E's error stays. Then `out` of E succeeds: E's error is
  gone.
- AE3 (Covers R4). An entry with an error leaves the queue (the gate
  answers): its error is no longer in the view or in the state directory.
  A state with 20 old error files of P has at most one pair-level file plus
  one per entry after the next write for P.
- AE4 (Covers R5, R6). A server started with no `log_level` setting writes
  a `warn` line for a failed run to stderr, with the masked stderr tail;
  with `log_level: off` it writes nothing.
- AE5 (Covers R8, R9). In a queue, `Enter` on automation A shows A's errors
  with stderr and stdout; `Esc` returns to the queue on A; a second `Esc`
  returns to the list of queues.

### Scope Boundaries

- Out: rotation of `{state}/run/narsor-server.log`, and starting the
  autostarted server under `systemd-run --user` (follow-up issue).
- Out: changes to the WebUI beyond what the new retention changes in its
  data.
- Out: changes to the observer worker, to masking, or to the 64 KiB bound.
- Out: a new wire field or API endpoint.

### Dependencies / Assumptions

- A lost run (no result before the deadline) is an error of its level like
  a failure, as it is today.
- The TUI third level is read-only and refreshes with the queue read; it
  needs no new request.
- Logging all server warnings by default is accepted, including warnings
  that do not concern automations.

### Sources / Research

- `src/tui/queues/detail.rs` (`error_text`, `automation_description`),
  `src/tui/task_app/queues.rs` (`on_queue_detail_key`), `src/tui/keymap.rs`
  (`Context::QueueDetail`).
- `src/cli/queue.rs`, `src/cli/queue_text.rs` (`error_line`,
  `SHOWN_ERRORS`).
- `crates/narsor-engine/src/observers/store.rs` (`record_failure`,
  `KEPT_RUN_FAILURES`), `crates/narsor-engine/src/observers/model.rs`
  (`RunFailure`), `crates/narsor-engine/src/controller_protocol/service/observers/`
  (`schedule.rs`, `hooks.rs`, `queues.rs`).
- `crates/narsor-shared/src/config/settings.rs` (`LogLevel` default
  `LOG_OFF`), `crates/narsor-server/src/main.rs` (stderr subscriber).
- `crates/narsor-web/ui/js/ui/queues.js` — the WebUI display to match.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **A level is the pair plus the entry id, and the store keeps the newest file of each level.** The `RunFailure` file format and the `errors/{seq:08}.json` layout do not change: a level is `(AutomationKey, entry_id)`, with `entry_id = None` for the runs that have no entry. After each write or clear, the store keeps the newest file of each level and deletes the rest. It also deletes the entry-level files whose entry is no longer a queue entry of the pair's queue (the entry file is gone, or it now names another queue). An entry file that cannot be read counts as present. `KEPT_RUN_FAILURES` and its export are removed. Rationale: R1–R4 with no data migration. Old directories become valid at the first write for the pair (R4), and an old build reads the new files unchanged.
- KTD2. **The service clears a level only on `RunStatus::Succeeded`.** The clear happens at the three places where a run ends with success:
  1. a `check` run without an entry (`record_observer_run_result`, `verdict.success` is `Some`): clears the pair level;
  2. a `check` run with an entry (`judge_entry_run` success, that is exit 0, `ENTRY_DONE_EXIT_CODE`): clears that entry's level;
  3. an `in` or `out` run (`end_hook` with no failure): clears that entry's level.

  A clear goes through the same store method as a write, so it also tidies (KTD1). Rationale: R3 names every phase. A lost run is not a success and replaces the error of its level (R2).
- KTD3. **When an entry leaves its queue, its errors go in three places, and no lock order changes.**
  1. *Service, in the same call, after every lock is released.* A removal site holds `entries.lock` and often also a pair lock: `drop_left_entry` runs from `end_hook` (a successful `out`), from the start failure in `claim_hook_from` and from `lose_replaced_hook`; `tidy_queue_entries` runs from `mark_run_due` under that pair's lock; `next_round_entry` runs inside `claim_from`. So a removal site deletes nothing. It records the removed `(queue, entry_id)` in a small in-memory list on the service (a `Mutex<Vec<…>>`). The public service methods that can remove an entry drain that list at their end, when they hold no lock: `finish_observer_run_as`, `claim_observer_run` / `claim_observer_run_as`, `observer_pass`, and every runner-snapshot, archive or decision handler that reaches `remove_episode_entry` (find them through the callers of `remove_episode_entry_locked`). The drain takes each pair lock of that queue in turn, one at a time, and deletes that entry's files. The queue move in `restore_queue_entry` records the old queue. `prune_unreadable_entries` records nothing, because it cannot read the queue of an unreadable entry; steps 2 and 3 cover it.
  2. *Store tidy (KTD1).* It covers what step 1 misses: a list lost by a server restart, an unreadable entry, and a run that ends after its entry was removed.
  3. *Queue view.* `pair_states` in `queues.rs` leaves out entry-level errors whose entry is not among the queue's current entries (all owners). The view is then correct before the disk is clean.

  Rationale: R4 and AE3 with the fixed order "pair lock, then `entries.lock`" from `crates/narsor-engine/src/observers/store.rs`. No site ever holds two pair locks at once.
- KTD4. **One service helper writes the error and logs it.** Every `record_failure` call in `schedule.rs` and `hooks.rs` goes through one helper. The helper takes the failure and, when there is one, the run's `RunEntry`. After the write succeeds, it emits one `tracing::warn!` event with these fields: `run`, `queue`, `automation`, `phase`, `status`, `exit_code`, `task`, `entry`, `error`, and `stderr_tail` (the last 20 lines of `failure.stderr`). Multi-line fields are written with `?` (Debug), and so is `error`, because a script controls its text too (a serde message such as ``unknown field `…` `` repeats a key from the script's stdout). So one event is one log line, and a script cannot forge log lines. The tail comes only from the stored `RunFailure`, which holds what the worker sent: masked and bounded to 64 KiB. Rationale: R5. There is one place to log and one place to test. A write that fails already gives an error, and the worker sends the result again.
- KTD5. **The built-in level of `global.log_level` depends on the scope: `warn` for `Scope::SERVER`, `off` for the other scopes.** In `resolve.rs`, the built-in fallback gets the scope, and a scope-aware `SettingKey::built_in_for(scope)` returns `warn` only for the server. The source stays `built-in`. `RUST_LOG`, `NARSOR_GLOBAL__LOG_LEVEL` and the file still win, and `log_level: off` still installs no subscriber. Rationale: R6 says "narsor-server". `global.log_level` is shared by the TUI and `narsor-cli`, and with a global default of `warn` they would write to stderr over the TUI screen. `narsor-server --check-config` then shows `warn (built-in)`. The other option was to compute the default in `narsor-server/src/main.rs` after resolution. It was not taken because the shown configuration would then say `off` while the server logs `warn`.
- KTD6. **The TUI errors level is state in `QueueDetail`, with its own key context.** `QueueDetail` gets an optional open errors level: the automation name and a scroll offset. `Context::QueueErrors` becomes the 25th context:
  - `Esc` goes back to the queue;
  - `PageUp`/`PageDown` scroll 10 lines;
  - `Up`/`Down` scroll 1 line;
  - `Home`/`End` jump to the first and the last line;
  - `?` and `q` stay inherited.

  `Enter` in `Context::QueueDetail` opens the level for the highlighted automation. On a refresh (`set_view`), the level stays open on the same automation. When that automation is no longer in the queue, the level closes. Each error renders as a header built by the level itself: the `error_text` fields plus the entry (the task id when the entry is among the view's entries, else the short entry id, and `no entry` for a pair-level error). Then come a `stderr:` block and a `stdout:` block. Each block line goes through `sanitize` (newlines kept, control and escape characters removed). An empty block reads `(empty)`. With no kept errors, the level says so and says that a successful run clears the error of its level. Rationale: R8 and R9, and the TUI convention that arrows move wherever a reader scrolls (R12 of the TUI, guarded in `tests/integration/tui_state.rs`).
- KTD7. **`queue show --errors` is a flag on `QueueCommand::Show`, and the text function gets it.** `queue_show_output` gets the flag. With the flag, each printed error (still at most `SHOWN_ERRORS` = 3 per automation) is followed by an indented `stderr:` block and `stdout:` block, or `stderr: (empty)`. Each line is cleaned with `without_unsafe_chars` after a split on `\n`. `--json` ignores the flag, because the JSON already holds `stdout` and `stderr`. Rationale: R10. Without the flag, the text is byte-for-byte the same.

### High-Level Technical Design

The error of one level (pair, or pair plus entry):

```mermaid
stateDiagram-v2
  direction TB
  [*] --> None
  None --> Kept: failed or lost run of this level (write, log warn)
  Kept --> Kept: next failed or lost run (replace, log warn)
  Kept --> None: successful run of this level (clear)
  Kept --> None: the entry leaves its queue (entry level only)
```

The TUI levels of the Automations view:

```mermaid
stateDiagram-v2
  direction TB
  List: list of queues
  Queue: queue (automations, entries)
  Errors: errors of one automation
  List --> Queue: Enter on a queue
  Queue --> Errors: Enter on an automation
  Errors --> Queue: Esc (same automation highlighted)
  Queue --> List: Esc
```

### Sequencing

U1 (store) comes first. U2 (service retention) and U3 (log event) build on it. U4 (log default) is independent. U5 (TUI) and U6 (CLI) need only the wire, which does not change. U7 (docs) comes last, so that it describes the built behavior.

### System-Wide Impact

- **State directory:** old pairs with up to 20 error files shrink at their next write or clear. Nothing changes until then, and no migration step runs.
- **Server output:** with no setting, the server, and through `child_process::prepare` also its observer worker and local controller (`RUST_LOG=warn`), now write every `warn` event to stderr. Under autostart, that is `{state}/run/narsor-server.log`, which has no rotation (out of scope).
- **WebUI:** it shows fewer errors (at most one per level). No code changes.
- **Kubernetes and kind manifests:** they set `RUST_LOG=narsor=info`, so their level does not change. But `narsor` also matches `narsor_engine`, so their pod logs now also carry the masked stderr tail of every failed run. Before, it was only in the control plane state. The ops docs say so (U7).

### Risks

| Risk | Mitigation |
|---|---|
| A clear or a forget runs under a wrong lock and deadlocks with a claim. | KTD3 allows only "pair lock, then `entries.lock`", and never two pair locks at once. U2 test scenarios run removal while a run of the entry is in progress. |
| An error of an entry stays on disk after a restart lost the pending list, or after an unreadable entry was removed. | The view hides it (KTD3, step 3). The next write or clear of that pair deletes it (KTD1). |
| The autostart log grows faster now that `warn` is on. | It is accepted by the scope. Rotation is a follow-up. |
| Log injection through stderr or error text. | Debug formatting of `error` and `stderr_tail` (KTD4). |

### Scope Boundaries (plan-local)

Considered and not built:
- A periodic sweep of orphan entry errors in `observer_pass`. It reads every error file on every pass. KTD3 already cleans in the same call, at the next write and in the view. Build it only if a test shows that orphans stay visible.
- A `task_id` field in `RunFailure`. The log takes the task from the run's `RunEntry`, so the file format does not change.
- Printing all kept errors with `--errors`, not only the 3 newest. R10 says "under each printed error". The TUI errors level shows all of them.

#### Deferred to Follow-Up Work

- Rotation of `{state}/run/narsor-server.log`, and the start of the autostarted server under `systemd-run --user` (from the Product Contract scope).

---

## Assumptions

| Assumption | Options not taken, and why |
|---|---|
| In an `on_episodes` queue every `check` run has an entry, and an `always` queue has no entries (`docs/user/automations.md` §3). So the "pair-level run" of AE2 is tested in two ways. The store test covers a pair-level clear next to an entry error. The service test uses a successful `check` of another entry F, which must keep E's error. | Building an artificial pair-level run in an `on_episodes` queue was not taken: the service cannot produce one. |
| The `--errors` flag is accepted together with `--json` and changes nothing. | Making it conflict with `--json` was not taken: that would give an error for a request that the JSON already satisfies. |
| `Up`/`Down` also scroll the errors level (1 line), in addition to `PageUp`/`PageDown` from the scope. | Only `PageUp`/`PageDown` was not taken: it would break the TUI rule that arrows move wherever a reader scrolls. |
| The warn event is logged after the error file is written. | Logging before the write was not taken: a write that fails is already an error, and a result the worker sends again could then log twice. |
| A lost run writes its event with an empty `stderr_tail`. | Leaving lost runs out of the log was not taken: the Product Contract counts a lost run as an error of its level. |
| AE4 is proven in-process: a resolution test for the default and a captured-subscriber test for the event. No `#[ignore]` process test is added. | A test that starts the real `narsor-server` and reads its stderr was not taken: the two seams together cover the subscriber path in `main.rs`, which does not change. |
| Removing an entry that is later restored (same task and episode) also removes its error. | Keeping errors across a restore was not taken: R4 says the error goes when the entry leaves the queue. |

---

## Implementation Units

### U1. Store: one error per level

- **Goal:** the store writes, clears and tidies errors by level (KTD1).
- **Requirements:** R1, R2, R4, R4a; AE3 (second half).
- **Dependencies:** none.
- **Files:** `crates/narsor-engine/src/observers/store.rs`, `crates/narsor-engine/src/observers/model.rs` (doc comments of `RunFailure`), `crates/narsor-engine/src/observers/mod.rs` (export of `KEPT_RUN_FAILURES` removed), `tests/integration/observers_store.rs`.
- **Approach:**
  1. `record_failure` writes the file, then tidies the pair.
  2. A new clear method takes the lock, the key and an `Option<&str>` entry id. It deletes the files of that level, then tidies.
  3. A new forget method takes the lock and an entry id, for KTD3 step 1. It can be the clear method with `Some`.
  4. The tidy keeps the newest file per level and drops entry levels whose entry is gone or on another queue.
  5. Update the module header diagram ("the newest 20 kept…").
- **Patterns to follow:** the existing `record_failure` / `list_failures` / `remove_file_if_exists`. The `lock.require(key)` proof. `queue_entry(id)` for the entry check.
- **Test scenarios** (in `tests/integration/observers_store.rs`, which replaces `errors_are_kept_newest_first_up_to_the_limit_and_one_per_entry`; this seam catches file-level retention and misses service call sites):
  - `a_new_error_replaces_only_the_error_of_its_level`: two pair-level failures and two failures of entry `a` (entry file present) leave exactly the second pair-level and the second `a` file. `list_failures` gives both, newest first.
  - `clearing_one_level_keeps_the_others`: with a pair-level error and an error of entry `a`, clearing the pair level keeps `a`'s error. Clearing `a` then leaves no file.
  - `the_next_write_prunes_old_surplus_and_errors_of_gone_entries`: 20 pair-level files, 2 files of the present entry `a` and 1 file of the missing entry `b`, written directly as `RunFailure` JSON. After one new write of entry `a`, there is 1 pair-level file, 1 file of `a` and none of `b`. (Covers AE3.)
  - `a_record_or_an_error_needs_its_own_pairs_lock` (existing): extend it, so that the clear method with another pair's lock is refused like `record_failure`.
- **Verification:** no reference to `KEPT_RUN_FAILURES` stays in the workspace. The store tests pass.

### U2. Service: clear on success, forget when the entry leaves

- **Goal:** the run outcomes and the entry removals drive U1 (KTD2, KTD3).
- **Requirements:** R2, R3, R4; AE1, AE2, AE3 (first half).
- **Dependencies:** U1.
- **Files:** `crates/narsor-engine/src/controller_protocol/service/observers/schedule.rs` (`record_observer_run_result`, `next_round_entry`, `mark_run_due`, `tidy_queue_entries`, the drain at the end of `finish_observer_run_as`, `claim_observer_run_as` and `observer_pass`), `crates/narsor-engine/src/controller_protocol/service/observers/hooks.rs` (`end_hook`, `settle_hook`, `drop_left_entry`), `crates/narsor-engine/src/controller_protocol/service/observers/entries.rs` (`remove_episode_entry_locked` and its callers, `restore_queue_entry`), the service struct that holds the pending list, `crates/narsor-engine/src/controller_protocol/service/observers/queues.rs` (`pair_states` filter), `tests/integration/observers_schedule.rs`, `tests/integration/queue_hooks.rs`, `tests/integration/observers_queue_entries.rs`.
- **Approach:**
  1. Add the success clears at the three places of KTD2, under the pair lock those places already hold, before the record is saved.
  2. Record each removed `(queue, entry_id)` in the pending list at the removal sites, and drain it at the end of the public methods that KTD3 step 1 names.
  3. In `pair_states`, filter entry-level errors against the queue's current entries.
- **Patterns to follow:** `remove_episode_entry` (it logs a failure and does not fail its caller). The forget step logs a failed deletion as a `warn` and goes on, in the same way.
- **Test scenarios:**
  - `observers_schedule.rs` · `a_pair_keeps_only_its_newest_check_error_until_a_success_clears_it`: an `always` queue. The `check` fails twice (exit 3), then exits 0 with a valid document. After the failures, `list_failures` has one error with the second sequence. After the success, it is empty. The queue view's `errors` has the same counts. (Covers AE1.)
  - `queue_hooks.rs` · `an_entry_error_survives_another_level_and_goes_with_a_successful_out`: entry E's `check` fails (exit 2), and a `check` of entry F succeeds, so E's error stays. The gate of E exits and E's `out` succeeds, so E has no error. (Covers AE2.)
  - `queue_hooks.rs` · `a_successful_retry_of_in_clears_the_error_of_its_entry`: `in` of E fails once, then succeeds on the next attempt. E is still on the queue and has no error.
  - `observers_queue_entries.rs` · `an_entry_that_leaves_the_queue_takes_its_error_with_it`: E has a `check` error, then a manual choice removes E. `list_failures` of every pair of the queue has no error of E, the errors directory has no file of E, and the queue view shows none. (Covers AE3.)
  - `queue_hooks.rs` · `an_entry_that_leaves_after_its_out_takes_the_error_of_another_automation`: a queue with two automations. Automation B has a `check` error for E. A's `out` of E succeeds, so E leaves the queue while A's pair lock is held. When `finish_observer_run` returns, B's errors directory has no file of E, and the call does not deadlock. (Covers AE3, on the path where a lock is held.)
  - `observers_queue_entries.rs` · `a_run_that_ends_after_its_entry_left_keeps_no_error`: a `check` of E is in progress, the gate exits (E removed), then the run fails. No error of E is kept, and the call does not deadlock.
- **Verification:** AE1–AE3 pass at the service seam. The existing tests of `queue_hooks.rs`, `observers_schedule.rs` and `observers_queue_entries.rs` still pass. Some assert on `list_failures` counts and may need the new counts.

### U3. Log event for each failed or lost run

- **Goal:** one `warn` event per failed or lost run (KTD4).
- **Requirements:** R5; AE4 (event half).
- **Dependencies:** U1.
- **Files:** `crates/narsor-engine/src/controller_protocol/service/observers/schedule.rs` (the helper, and the call sites `record_observer_run_result`, `lose_run_with_message`, `fail_unreadable_script`), `crates/narsor-engine/src/controller_protocol/service/observers/hooks.rs` (the start failure in `claim_hook_from`, `lose_replaced_hook`, `end_hook`), `tests/integration/observers_schedule.rs`.
- **Approach:**
  1. Replace each direct `self.observers.record_failure` in the service with the helper.
  2. Compute the tail as the last 20 lines of `failure.stderr`, without a trailing empty line.
  3. Pass the run's `RunEntry` where the call site has one (`active.entry`, the hook candidate's entry). `fail_unreadable_script` gets it from its caller.
- **Patterns to follow:** the field names of the existing `tracing::warn!(pair = %key, %error, "automations: …")` events, and the `automations:` message prefix. The `%error` (Display) style does not apply to `error` and `stderr_tail` (KTD4).
- **Test scenarios** (in `tests/integration/observers_schedule.rs`, captured with `tracing::subscriber::with_default` and a `tracing_subscriber` fmt writer into a buffer, on the same thread as the service call; this seam catches the fields and the tail and misses the process stderr wiring, which U4 covers):
  - `a_failed_run_logs_one_warning_with_the_tail_of_its_stderr`: a `check` fails with exit 3, and stderr has 25 numbered lines. The buffer has exactly one `WARN` line. It holds the run id, queue, automation, `check`, `failed`, `3`, the error text, and lines 6–25. Line 5 is absent. (Covers AE4.)
  - `a_lost_run_logs_a_warning_and_a_success_logs_none`: a run past its deadline found lost logs one `WARN` with status `lost`. A successful run logs no `WARN`.
  - `the_logged_tail_is_the_stored_output_on_one_line`: stderr with a `[masked]` marker and an ANSI escape. The event is a single line, and the `stderr_tail` field equals the Debug form of the stored tail (no raw newline, no raw escape). A second case: a `check` exits 0 and prints a JSON key that holds a newline and an ANSI escape (`invalid_output`). The event is still one line with no raw escape in `error`.
- **Verification:** each `record_failure` call in the service goes through the helper (grep shows no other caller outside the store and the tests).

### U4. `narsor-server` logs `warn` by default

- **Goal:** a server with no level setting installs a `warn` subscriber. The other binaries stay silent (KTD5).
- **Requirements:** R6; AE4 (default half).
- **Dependencies:** none.
- **Files:** `crates/narsor-shared/src/config/settings.rs` (`built_in_for(scope)`, doc comments of `LOG_OFF` / D-N), `crates/narsor-shared/src/config/resolve.rs` (pass the scope to the built-in fallback; doc of `log_directive`), `tests/integration/config_resolve.rs`.
- **Approach:** keep `SettingKey::built_in()` for the callers that have no scope (`init`, the listing of settings). The resolver uses the scope-aware form. Do not change `narsor-server/src/main.rs`.
- **Patterns to follow:** `rust_log_wins_over_the_level_and_is_the_source_reported` in `tests/integration/config_resolve.rs`.
- **Test scenarios** (in `tests/integration/config_resolve.rs`):
  - `the_server_logs_warnings_by_default_and_other_binaries_stay_silent`: with nothing set, `Scope::SERVER` gives `log_directive() == Some("warn")` with source `built-in`. `Scope::CLI`, `Scope::TUI` and `Scope::WEB` give `None`. (Covers AE4.)
  - `log_level_off_or_rust_log_still_decides_for_the_server`: a file with `global.log_level: off` gives `None` for `Scope::SERVER`, and `RUST_LOG=narsor=debug` gives that directive.
  - Existing `with_nothing_anywhere_every_scoped_setting_is_built_in_and_nothing_fails` (`Scope::ALL`) keeps `None`. The D-N unit test in `settings.rs` keeps `off` for `built_in()`.
- **Verification:** `narsor-server --check-config` with no setting shows `warn` from `built-in`.

### U5. TUI: stderr tail in the description and the errors level

- **Goal:** R7–R9 in the Automations view (KTD6).
- **Requirements:** R7, R8, R9; AE5.
- **Dependencies:** none (the wire is unchanged).
- **Files:** `src/tui/queues/detail.rs` (stderr tail under each shown error, errors-level state), `src/tui/queues/errors.rs` (new: drawing of the level), `src/tui/queues/mod.rs` (module, render dispatch, module docs "Two levels" → three), `src/tui/task_app/queues.rs` (`queues_context`, `on_queues_key`, `Enter`, `Esc`, scroll), `src/tui/keymap.rs` (`Context::QueueErrors`, `ALL`, `name`, the bindings, the `Enter` binding in `QueueDetail`), `src/tui/task_app/help.rs` (title of the new context), `tests/integration/tui_queues.rs`, `tests/integration/tui_state.rs` (the arrow test lists the new context).
- **Approach:**
  1. The description adds up to 5 indented lines of the stderr tail under each of the `SHOWN_ERRORS` errors. Each line goes through `one_line`.
  2. The level draws with the shared padding (`Styles::padded`). Per `docs/solutions/conventions/tui-content-never-touches-a-frame-2026-12-26.md`, a new framed view follows the rule.
  3. The scroll is clamped at render time, as `entries_scroll` is.
- **Patterns to follow:** `QueueDetail::set_view` (it keeps the highlighted automation), `scroll_entries` and the clamping in `detail::render`. The `JobKey::Queue` refresh in `reload_queues` needs no change.
- **Test scenarios** (in `tests/integration/tui_queues.rs`, with the `mr_review()` fixture extended so the `github-pr` error has 7 stderr lines and 2 stdout lines):
  - `an_automation_description_shows_the_last_stderr_lines_of_each_error`: the `github-pr` description shows stderr lines 3–7 and not lines 1–2.
  - `enter_on_an_automation_shows_its_errors_and_esc_goes_back_to_it`: Down to `github-pr`, then Enter. The screen shows the `#4 check: failed, exit 3` header with its entry (`no entry` for this pair-level error), `stderr:`, a stderr line, `stdout:` and a stdout line. Esc shows the queue with `github-pr` highlighted (its description is shown). A second Esc shows the list of queues. (Covers AE5.)
  - `an_automation_without_kept_errors_says_so`: Enter on `gitlab-mr` shows the "no kept errors" text.
  - `the_errors_level_scrolls_and_survives_a_refresh`: with stderr longer than the screen, PageDown shows a later line and hides the first, and `End` shows the last stderr or stdout line. `show_queue` with an updated view keeps the level open on `github-pr`. A view without `github-pr` closes it.
  - `the_help_of_the_errors_level_lists_its_keys`: `?` in the level lists `Esc` (back to the queue), the scroll keys and `Home`/`End`.
  - `tui_state.rs` · `arrows_move_and_home_end_jump_in_every_main_context`: add `Context::QueueErrors` to the jumping contexts (arrows and `Home`/`End`).
  - Existing `the_queue_view_offers_no_create_edit_approve_pause_or_delete` still passes: the level writes nothing.
- **Verification:** the TUI tests pass. `tests/integration/tui_english_sweep.rs` still passes with the new texts.

### U6. CLI: `queue show --errors`

- **Goal:** R10 (KTD7).
- **Requirements:** R10.
- **Dependencies:** none.
- **Files:** `src/cli/queue.rs` (flag, `operate`, module table), `src/cli/queue_text.rs` (`queue_show_output`, `automation_lines`), `tests/integration/cli_control_text.rs`.
- **Approach:** thread the flag from `QueueCommand::Show` to `automation_lines`. The block lines are indented 6 spaces under the `error` line.
- **Patterns to follow:** `error_line` and `clean` in `src/cli/queue_text.rs`.
- **Test scenarios** (in `tests/integration/cli_control_text.rs`):
  - `queue_show_with_errors_prints_the_output_under_each_error`: an error with 3 stderr lines and 1 stdout line prints `stderr:` followed by the 3 lines and `stdout:` followed by the line, under its `error` line. An error with no output prints `stderr: (empty)` and `stdout: (empty)`.
  - `queue_text_from_the_server_carries_no_control_characters` (existing): extend it, so that with `--errors` an ESC sequence in stderr is removed and the newlines become separate indented lines.
  - Existing `queue_show_says_how_each_automation_processed_each_entry` calls the function without the flag and keeps its expected text unchanged. This proves that the output without the flag is unchanged.
- **Verification:** `narsor-cli queue show Q --errors --json` prints the same JSON as without `--errors`.

### U7. Documentation

- **Goal:** every document that describes the changed behavior says the new rule (R11, R12), following `docs/dev/writing-docs.md`.
- **Requirements:** R11, R12.
- **Dependencies:** U1–U6.
- **Files and changes:**
  - `docs/user/automations.md`:
    - §5, the table row "any other code…": a successful run of the entry clears the error.
    - §8, the **Errors** bullet: the retention rule of R1–R4 replaces "20 newest records". Add a short table of where to read the output: TUI `Enter`, WebUI, `queue show --errors`, server log.
    - §9, the TUI bullet: `Enter` on an automation and `Esc`. The CLI bullet: `--errors`.
  - `docs/user/cli.md` §`queue`: the `queue show QUEUE [--errors] [--json]` row and one example.
  - `docs/user/tui.md` (the Automations paragraph near "in a queue its automations"): the third level.
  - `docs/user/configuration.md`:
    - the settings table: built-in of `global.log_level` is `off` (`warn` for `narsor-server`);
    - the example comment for `log_level`;
    - the `RUST_LOG` paragraph.
  - `docs/operations/server.md`:
    - a new section "Logs": the default `warn`, how to turn it off or raise it, that the log holds the last 20 masked stderr lines of each failed run (so give read access to the log only to whom you give it to the control plane state), and where to read it (`kubectl logs`, `docker logs`, `journalctl` for a service manager, `{state}/run/narsor-server.log` for autostart, with no rotation);
    - the local-controller bullet "`RUST_LOG` follows the daemon's log level": the default is now `warn`.
  - `docs/dev/domain-model.md` §pair attributes: "the newest errors" becomes "the current error of the pair and of each entry".
- **Test expectation:** the `docs_links` test (`tests/integration/docs_links.rs`) passes. There is no behavioral test.
- **Verification:** `rg -n "20 newest|newest 20|KEPT_RUN_FAILURES" docs/user docs/operations docs/dev` finds nothing. Every document listed above was changed.

---

## Verification Contract

| Gate | Command | Proves |
|---|---|---|
| Build | `cargo build --workspace --bins` | the binaries build next to each other |
| Full suite (CI) | `cargo test --locked --workspace` | U1–U7, including `docs_links` and the existing observer, TUI and CLI tests |
| Focused | `cargo test --test integration observers_store observers_schedule queue_hooks observers_queue_entries config_resolve tui_queues cli_control_text` | the new scenarios while iterating |

No `#[ignore]`d test is needed (see Assumptions).

## Definition of Done

- AE1–AE5 and the R10 CLI criterion each have a passing test named in U1–U6.
- `cargo test --workspace` passes.
- No code, comment or document refers to `KEPT_RUN_FAILURES` or a limit of 20 errors.
- Every document listed in U7 is updated, and `docs_links` passes.
- The wire types in `crates/narsor-protocol/src/controller/observer.rs` and the `RunFailure` serialization are unchanged.
- No code from abandoned attempts is left in the diff.
