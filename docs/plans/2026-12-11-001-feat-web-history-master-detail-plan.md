---
title: "feat: Web History master-detail, recorded task outcome and Clone"
type: feat
status: completed
date: 2026-12-11
origin: docs/brainstorms/2026-12-10-web-history-master-detail-requirements.md
---

# feat: Web History master-detail, recorded task outcome and Clone

## Summary

The server records each task's outcome on the task record (at the terminal state, at the latest at archive) and sends it with the archived run totals. A new server action *Clone* resolves, through its own read endpoint, to a draft of a new task built from the source task and the current catalogue; the web UI and the TUI open their own new-task form filled from that draft. The web History page becomes a master-detail view built on one new pure module, `ui/js/history.js` (rows, search, sort, run summary, timeline layout), with Node tests, and the archived-task dialog goes away.

---

## Problem Frame

See origin. In short: the web History is a list of buttons, every detail costs a dialog, no client knows how a task ended, and re-running the same work means filling the new-task form from nothing.

---

## Assumptions

*This plan was authored without synchronous user confirmation. The items below are agent inferences that fill gaps in the input — un-validated bets that should be reviewed before implementation proceeds.*

- *Clone* does not use default values on action fields. The action has no fields; its send kind is a new `clone` route. A client that sees it reads a **clone draft** from the server and opens its own new-task form filled from the draft. Reason: inputs are workflow-specific and workspaces need the repository chooser and branch reads, which the new-task forms already do; the generic action form cannot. The origin's dependency note ("a filled Clone form needs default values") was an assumption, not a requirement.
- *Clone* availability needs the catalogue. List summaries must not read the catalogue per task (precedent: `environment_drift` is only computed for a single-task fetch). So the list offer always shows *Clone* as offered; the clone-draft endpoint is the one predicate that refuses with a reason (workflow not in the catalogue). The web History details panel reads the draft when a task is selected, so for archived tasks the refusal shows before the owner chooses (AE5). For an active task, the refusal shows when the owner chooses *Clone* in the action panel.
- "Time waiting for a person" (R13) is the sum of durations of timeline positions whose step is a human step (`action_type == "human"`) or a decision decided by a person (`decision_by == "human"`). Usage-limit waits and pauses are not counted as human wait; they count as neither side and are shown only as the remainder ("other") when the two sums do not add up to the total.
- A workflow with the list form of `terminal_states` has no declared status per state; the recorded outcome uses status `completed`, which is what the runner already does (`terminal_status` maps `None` to Completed).
- The CLI shows *Clone* in its action list (it reads `actions` generically) but gets no `clone` command in this work.
- The TUI gets its own *Clone* handling (U4). The origin said the TUI gets *Clone* "without its own work"; that held for the old send kinds, but a new send kind needs a newer client (see learnings), and offering an action the TUI cannot carry out is worse. U4 is therefore a necessary consequence of R22, kept small.
- The draft carries the task's effective title (the one `TaskSummary.title` shows), not only the operator-typed title. Profile, harness, resources and backend are not copied; the new task uses the owner's defaults, and the form says so in a notice.
- The TUI History table gains an outcome column — the origin allows it "if planning finds it free", and it is one column over data that the summary already carries after U2.
- The archive is accepted only at a workflow terminal state today (D80), so the archive-time fallback of R20 (stopped, error, the state it was in) is almost never hit from the owner UI. The "stopped" half of AE2 is therefore covered by an engine-level test, not by an end-to-end UI path. The fallback is still implemented, so a future archive path or a missed snapshot does not leave the outcome empty.

---

## Requirements

Carried from origin (R1–R26). Grouping for this plan:

- Layout: R1–R4 → U6, U7
- Table: R5–R11 → U5, U7
- Details panel: R12–R18 → U5, U7, U8
- Task outcome: R19–R21 → U1, U2
- Clone: R22–R26 → U3, U4, U8, U9

**Origin acceptance examples:** AE1 (R6, R11), AE2 (R8, R20), AE3 (R2, R3), AE4 (R24), AE5 (R25).

---

## Scope Boundaries

Carried from origin:

- No export of a task or of the table.
- No filters beyond the search field and no analysis across tasks.
- Conversations, events and conductor chat of archived tasks are not restored.
- No migration of outcomes for tasks archived before this change; they show "unknown".
- The TUI and the web Tasks list do not show the outcome of active tasks.
- The TUI History table changes only by the outcome column.

### Deferred to Follow-Up Work

- A `narsor-cli task clone` command that reads the draft and creates the task: separate change, if asked for.
- Showing *Clone* as unavailable in the list offer itself (needs a cheap catalogue name lookup in the list path): later, if the send-time refusal for active tasks is not enough.

---

## Context & Research

### Relevant Code and Patterns

- Web UI: Preact + htm, no build step (`crates/narsor-web/ui/js/lib.js`). Pure modules with Node tests (`model.js`, `store.js`, `text.js`, `newtask.js`, `panel.js`, `keys.js`; tests in `crates/narsor-web/ui-tests/`). Views in `ui/js/ui/` have no tests.
- Tasks master-detail: `ui/js/ui/app.js` (`<main class="panes">`, `detailsOpen` → `.details-open`, hash sync effect, `hashchange` handler), `ui/js/store.js` (`routeOf`, `hashOf`, `openRoute`, `step`, `historyTaskId`), `ui/js/keys.js` (`pageKeyAction`, `TASKS_KEYS`), `ui/styles.css` (`@media (max-width: 900px)`, `.list-pane`, `.details-pane`, `.back`).
- Today's History and dialog: `ui/js/ui/settings.js` (`History`, `ArchivedTask`, `focusHistoryItem`), `ui/js/text.js` (`archivedRun`, `sumUsage`, `usageLine`, `STORAGE_DELETED`), `ui/js/ui/tabs/progress.js` (`Progress readOnly`), `ui/js/ui/tabs/info.js` (`Info`), `ui/js/ui/details.js` (`Workspaces`, `StatusRow`).
- Actions: `ui/js/ui/actions.js` (`send` switches on `resolveSend(...).route`), `ui/js/panel.js` (`panelActions`, `resolveSend`); new-task form model `ui/js/newtask.js` (`formFields` with `initial`, `buildLaunch`) and view `ui/js/ui/newtask.js`.
- Protocol: `crates/narsor-protocol/src/controller/task/summary.rs` (`TaskSummary`, `ArchivedRunTotals`, old-server read-back test), `controller/task/actions.rs` (`TaskActionId` with `Unrecognized`, `TaskActionOffer`, `TaskActionSend`, `ResolvedActionSend`), `controller/task/create.rs` (`LaunchRequest`, `deny_unknown_fields`), `controller/workflow.rs` (`WorkflowView`), `api/timeline.rs` (`Position`).
- Engine: `crates/narsor-engine/src/orchestration/model.rs` (`TaskRecord`, `ArchivedRun`, `archived_timeline`), `orchestration/runner_state.rs` (`record_runner_snapshot_with`), `orchestration/control_plane.rs` (`fn archive`), `controller_protocol/service/tasks/{summary.rs,history.rs,actions.rs,create.rs,view.rs}` (`archived_run_totals`, `offer`, `unavailable_reason`, `require_available`, `create_task_from`, `at_workflow_terminal_state`).
- Model: `crates/narsor-model/src/domain/workflow_definition.rs` (`State.terminal`, `terminal_status`), `crates/narsor-model/src/domain/task.rs` (`TaskLaunchSpec`, `TaskWorkspace`, `TaskRepository`).
- Server routes: `crates/narsor-server/src/controller_protocol/http.rs` (refresh-environment route as template); API client `crates/narsor-api-client`.
- TUI: `src/tui/task_app/actions.rs` (maps `ResolvedActionSend`), `src/tui/task_app/new_task/mod.rs` (`NewTaskForm::new`, `refreshed`, `open_new_task`), `src/tui/task_app/history_table.rs`.
- Whole-action template: `docs/plans/2026-11-22-002-feat-refresh-task-environment-plan.md`, `tests/integration/refresh_environment.rs`.

### Institutional Learnings

- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`: new persisted fields `#[serde(default)]` + old-shape load test; view types need server and clients released together; CI does not run the Node UI tests — run them by hand.
- `docs/solutions/design-patterns/tui-panel-actions-from-server-offer-2026-11-13.md`: clients draw the offer generically; a new send kind needs a newer client; `TaskActionId::Unrecognized` keeps old clients safe.
- `docs/solutions/design-patterns/offer-and-consumer-must-share-one-predicate-comment-after-loss-2026-11-22.md`: one predicate for offer and consume.
- `docs/solutions/design-patterns/show-only-what-harness-reports-count-without-tokens-record-fixture-2026-11-13.md`: no data is not zero — "—", never `$0`.
- `docs/plans/2026-11-20-002-feat-archive-task-run-snapshot-plan.md`: `archived_run` is frozen once in the archive mutation; a replay must not overwrite it.
- `docs/plans/2026-12-03-1751-fix-owner-reads-cost-of-task-history-plan.md`: the archived list must stay cheap per task.

---

## Key Technical Decisions

- **Outcome lives on `TaskRecord` as `outcome: Option<TaskOutcome>`**, set once. It is not inside `ArchivedRun`, because R19 records it at the terminal state, before archive. It reaches the wire through `ArchivedRunTotals.outcome` only (archived list), since active tasks do not show it (scope).
- **Outcome shape**: a kind (`terminal`, `stopped`, `error`, `unfinished`) with the state name and, for `terminal`, the declared status (`completed`, `failed`, `cancelled`). The wire enum keeps an `Unrecognized` fallback. Clients render: terminal → status word plus state name on hover/in details; stopped/error → that word; unfinished → "in <state>"; absent → "unknown".
- **Record at every snapshot that reports a terminal state** in `record_runner_snapshot_with`, using the sealed definition's `terminal`/`terminal_status` for `current_state` and a terminal execution status. The latest terminal state wins, because a finished task can be sent back to a step (*Change step*) and end again. Parse the sealed definition only when the execution status is terminal, so heartbeats do not pay for it. The outcome is frozen at archive (`fn archive`), like `archived_run`: when absent there, first apply the same terminal rule (pre-upgrade tasks that finished before this change), and only then the stopped/error/unfinished fallback.
- ***Clone* = offer + draft endpoint + client-side form**: `TaskActionId::Clone`, `TaskActionSend::Clone` → `ResolvedActionSend::Clone`; `GET /control/v1/tasks/{id}/clone-draft` returns a `CloneDraft` (prefilled launch: ticket, title, current workflow id/version, inputs, workspaces; plus `source_workflow_version` and notices for dropped inputs or unmatched repositories) or a refusal with a reason. The task is then created through the existing create endpoint, so R26 holds by construction (a new task id, new storage).
- **Clone draft maps by the current catalogue**: inputs keep only names the current workflow declares; workspaces map by workspace name, repository identity resolved against the repository registry; anything that cannot be mapped is left empty and named in a notice.
- **Web History gets its own route `#/history/<id>`** and its own key map; `historyTaskId` becomes the selection. A route to a task not in the archive keeps the History with no selection and shows a notice (R2).
- **New pure module `ui/js/history.js`** holds all History logic (rows, search, sort, summary, timeline layout); views only draw. This keeps the logic testable with Node.
- **Timeline form**: one row per position, a bar placed on a shared axis from the run's first start to the last end, with a minimum visible width; duration, status glyph and cost share (percent of the summed cost, "—" when the position has no cost) as text beside the bar. Many steps: the list scrolls inside the panel; no grouping.

---

## Open Questions

### Resolved During Planning

- Where the outcome is stored and how it reaches the list: `TaskRecord.outcome` → `ArchivedRunTotals.outcome` (see decisions).
- List form of `terminal_states`: status `completed` (see Assumptions).
- Human wait rule: human steps and human decisions only (see Assumptions).
- How a filled form is carried: a clone draft endpoint, not field defaults (see Assumptions).
- Do inputs and repositories survive archiving: yes, `record.launch_spec` keeps them.
- Repository mapping: `GitIdentity.repository` (`crates/narsor-model/src/domain/environment.rs`) already records the registry id; the draft uses it after checking it still exists in the registry, and leaves the repository empty with a notice otherwise (local source, deleted entry). No URL matching.

### Deferred to Implementation

- Exact HTTP status for the clone refusal (follow how refresh-environment refusals are returned).
- Whether the TUI new-task form can select a workflow entry and set field values through `Chooser` directly or needs a small helper.

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for review, not implementation specification. The implementing agent should treat it as context, not code to reproduce.*

```mermaid
sequenceDiagram
  participant C as Client (web/TUI)
  participant S as Server
  participant E as Engine service
  C->>S: GET tasks?archived=true
  S->>E: summarize (record.outcome → archived_run.outcome, offer incl. Clone)
  C->>S: GET tasks/{id}/clone-draft
  E-->>C: CloneDraft {launch prefill, source v, catalogue v, notices} | refusal(reason)
  C->>C: open own new-task form filled from draft (owner edits)
  C->>S: POST tasks (CreateTaskRequest, new task id)
```

```mermaid
flowchart LR
  snap[runner snapshot] -->|current_state terminal & status terminal & outcome None| term[outcome = terminal(state, status)]
  arch[archive mutation] -->|outcome None| fb[outcome = stopped / error / unfinished(state)]
```

---

## Implementation Units

### U1. Record the task outcome on the task record

**Goal:** The server records the outcome at the terminal state and at the latest at archive.

**Requirements:** R19, R20, R21

**Dependencies:** None

**Files:**
- Modify: `crates/narsor-engine/src/orchestration/model.rs` (`TaskOutcome`, `TaskRecord.outcome`)
- Modify: `crates/narsor-engine/src/orchestration/runner_state.rs`
- Modify: `crates/narsor-engine/src/orchestration/control_plane.rs` (`fn archive`)
- Test: `crates/narsor-engine/src/orchestration/store.rs` (old-shape load), tests next to `runner_state.rs` and `control_plane.rs`

**Approach:**
- `outcome` is `#[serde(default, skip_serializing_if = "Option::is_none")]`; no record version bump.
- In the snapshot path, when the definition says the current state is terminal and the execution status is terminal, set (or replace) the outcome; status from `terminal_status`, `None` → completed. Not after archive.
- In `archive`, if absent: first the terminal rule above (`at_workflow_terminal_state` + sealed `terminal_status`); else stopped when the runner was stopped without a terminal execution status, error when the runner was interrupted or ended in error at a non-terminal state (exact record fields decided against `RunnerObservation` during implementation), otherwise unfinished with the current state. A replayed archive does not change the frozen outcome.

**Patterns to follow:** `archived_run` freeze in `fn archive`; `usage_wait`/`provenance` optional fields.

**Test scenarios:**
- Happy path: a snapshot at a terminal state mapped to `failed` records `terminal(state, failed)`.
- Edge case: a later terminal snapshot (after *Change step* and a second end) replaces the outcome; nothing changes it after archive.
- Edge case: a record already at a terminal state with no outcome (finished before this change) is archived and records `terminal(state, status)`, not `stopped`.
- Edge case: a list-form definition (no status) records `completed`.
- Covers AE2 (engine level). Error path: archive of a record that stopped at a non-terminal state without an outcome records `stopped`; an old-shape `task.json` without `outcome` loads as `None`.

**Verification:** Records gain an outcome at the terminal snapshot; archive fills only missing ones; old records load.

---

### U2. Send the outcome with the archived run totals

**Goal:** The archived list carries the outcome without extra reads.

**Requirements:** R21, R8

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-protocol/src/controller/task/summary.rs` (`ArchivedRunTotals.outcome`, `TaskOutcomeView` with `Unrecognized`)
- Modify: `crates/narsor-engine/src/controller_protocol/service/tasks/history.rs` (`archived_run_totals`)
- Modify: `src/tui/task_app/history_table.rs` (outcome column)
- Test: `crates/narsor-protocol/src/controller/task/summary.rs` tests, `crates/narsor-engine/src/controller_protocol/service/tests.rs`, TUI history table tests

**Approach:** Optional field with serde default; map the record outcome to the view. TUI column text: status word, "stopped", "error", "in <state>", "unknown".

**Test scenarios:**
- Happy path: an archived record with outcome lists `archived_run.outcome` with kind, state and status.
- Edge case: JSON from an older server without `outcome` reads back as `None`; an unknown kind reads as `Unrecognized`.
- Covers AE2. Happy path: TUI history row for a task without outcome shows "unknown"; with `stopped` shows "stopped".

**Verification:** `GET tasks?archived=true` returns the outcome; TUI history shows the column.

---

### U3. *Clone* action and clone draft on the server

**Goal:** The server offers *Clone* for every task and serves a draft or a refusal with a reason.

**Requirements:** R22, R23, R24, R25, R26

**Dependencies:** None

**Files:**
- Modify: `crates/narsor-protocol/src/controller/task/actions.rs` (`TaskActionId::Clone`, `TaskActionSend::Clone`, `ResolvedActionSend::Clone`)
- Create: `crates/narsor-protocol/src/controller/task/clone.rs` (`CloneDraft`, notices) and export it
- Modify: `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs` (`OFFERED`, `describe`)
- Create: `crates/narsor-engine/src/controller_protocol/service/tasks/clone.rs` (draft from `record.launch_spec` + current catalogue + repository registry)
- Modify: `crates/narsor-server/src/controller_protocol/http.rs` (route `GET /control/v1/tasks/{id}/clone-draft`), `crates/narsor-api-client` (method)
- Test: `crates/narsor-protocol/src/controller/task/actions.rs` tests, engine service tests, `tests/integration/task_clone.rs` (new)

**Approach:**
- *Clone* is offered for active and archived tasks, no fields, not irreversible.
- Draft: ticket, title, workflow id; version = the catalogue's current version; inputs filtered to the current workflow's inputs; `source_workflow_version`; notices for dropped inputs, unmatched repositories and settings not copied.
- Workspaces follow the create-time rules of `workspace_choices` (`crates/narsor-engine/src/launch.rs`): the draft sets repository/branch only for workspaces the *current* definition marks as chosen by the owner; it leaves workspaces with a fixed Git repository and local workspaces empty; it never copies the pinned commit; it drops workspace names the current workflow does not declare, with a notice.
- Refusal with reason when the workflow id is not in the catalogue (or not valid there).
- Reads the archived record for archived tasks; works for any state.

**Patterns to follow:** refresh-environment action through all layers; `launch_refusal` texts.

**Test scenarios:**
- Happy path: draft of an archived task returns its ticket, title, inputs and workspaces with the current workflow version.
- Covers AE4. Edge case: source v3, catalogue v5 → draft version 5, `source_workflow_version` 3.
- Covers AE5. Error path: workflow removed from the catalogue → refusal with a reason naming the workflow.
- Edge case: an input the current workflow no longer declares is dropped with a notice.
- Integration: a source with a fixed Git workspace gives a draft that the create endpoint accepts unchanged.
- Integration: creating a task from the draft gives a new task id whose storage and history are separate from the source (R26); the source is unchanged.
- Edge case: an old client reads an offer containing `clone` as `Unrecognized` without failing.

**Verification:** Every task summary offers *Clone*; the draft endpoint answers per the rules above.

---

### U4. *Clone* in the TUI

**Goal:** Choosing *Clone* in the TUI action panel opens the new-task form filled from the draft.

**Requirements:** R22, R23, R24, R25

**Dependencies:** U3

**Files:**
- Modify: `src/tui/task_app/actions.rs` (handle `ResolvedActionSend::Clone`)
- Modify: `src/tui/task_app/new_task/mod.rs` (open the form from a draft: select the workflow entry, set field values, show the version note and notices)
- Test: tests next to these files / `tests/integration/tui_panel.rs`

**Approach:** On *Clone*, read the catalogue, repositories and draft; open `NewTaskForm` selecting the draft's workflow with fields filled. A refusal shows in the action panel with its reason, as other refusals do; no form opens. The draft does not overwrite remembered new-task text unless the form is opened from it.

**Test scenarios:**
- Happy path: *Clone* on a task opens the form with ticket, title, inputs and repository filled.
- Covers AE4. Edge case: version differs → the form says the new task uses v5, not v3.
- Covers AE5. Error path: refusal → notification with the reason, no form.

**Verification:** Clone flow works in the TUI end to end against a test server.

---

### U5. Pure History logic for the web UI

**Goal:** Rows, search, sort, run summary and timeline layout as tested pure functions.

**Requirements:** R5–R11, R13, R14

**Dependencies:** U2 (wire shape)

**Files:**
- Create: `crates/narsor-web/ui/js/history.js`
- Test: `crates/narsor-web/ui-tests/history.test.mjs`

**Approach:**
- Row: ticket, name, workflow (+version), outcome text, start (`created_at`), end (`archived_run.ended_at` else `archive.completed_at`), duration, cost total and split text (reuse `text.js` money/tokens helpers).
- Search: case-insensitive substring over ticket, name, workflow.
- Sort: by column key with direction; default end descending; stable tiebreak by task id; missing values last.
- Summary from timeline: outcome, total duration, human wait vs work (rule in Assumptions), repeats (positions with `visit > 1` or more than one attempt).
- Timeline layout: per position offset/width percentages on the shared axis, duration, status, cost share.

**Execution note:** Implement test-first.

**Test scenarios:**
- Covers AE1. Happy path: A (1 Dec→3 Dec) sorts above B (2 Dec→2 Dec) by default.
- Edge case: no `ended_at` → end is archive time; no cost → "—"; no outcome → "unknown".
- Happy path: search "fix" matches ticket, name or workflow; second click on a header reverses the order.
- Happy path: summary splits a human gate's time from agent steps and counts a step with visit 2 and one with two attempts as repeats.
- Edge case: timeline with a position missing times gets no bar; cost shares sum to 100% over positions with cost.

**Verification:** `node --test crates/narsor-web/ui-tests/` passes.

---

### U6. History route, selection and keys

**Goal:** The selected archived task is in the address; keys move the selection.

**Requirements:** R2, R3, R4

**Dependencies:** None

**Files:**
- Modify: `crates/narsor-web/ui/js/store.js` (`routeOf`/`hashOf` for `#/history/<id>`, history selection and step)
- Modify: `crates/narsor-web/ui/js/keys.js` (history key map)
- Test: `crates/narsor-web/ui-tests/routes.test.mjs`, `crates/narsor-web/ui-tests/store.test.mjs`

**Approach:** `historyTaskId` becomes the selection and goes into the hash; step over the currently shown (filtered, sorted) rows; unknown id → no selection and a notice once the list is loaded. Keys do nothing while the search field has focus (existing `typing` guard); on a narrow screen, a key selection does not open the details, Enter does (as on Tasks).

**Test scenarios:**
- Happy path: `#/history/T1` routes to history with T1; state with selection writes that hash.
- Covers R2. Edge case: an unknown id leaves no selection and gives a notice.
- Edge case: no selection + ArrowDown selects the first shown row; a selection hidden by the search stays selected (panel stays) and the next ArrowDown goes to the first shown row.
- Happy path: ArrowDown/ArrowUp on the history page map to next/previous; on other pages they do not.

**Verification:** Routes and keys tests pass.

---

### U7. History master-detail view

**Goal:** Replace the list and dialog with table + details panel.

**Requirements:** R1, R3, R5–R16

**Dependencies:** U5, U6

**Files:**
- Create: `crates/narsor-web/ui/js/ui/history.js` (page, table, details panel, summary card, timeline)
- Modify: `crates/narsor-web/ui/js/ui/settings.js` (remove `History`, `ArchivedTask`, `focusHistoryItem`)
- Modify: `crates/narsor-web/ui/js/ui/app.js` (history page as panes, narrow-screen back, remove archived dialog)
- Modify: `crates/narsor-web/ui/styles.css`
- Test: `tests/integration/web_ui.rs` if it asserts on served files

**Approach:** Reuse `Workspaces`, `StatusRow`, `Info`, usage line; header with title, ticket, workflow and version, workspaces, full cost line; summary card; timeline; note that conversations, events and conductor chat were removed; cost split on hover via `title`. Narrow screen uses the same `.details-open` mechanism with a back button; Back returns focus to the selected row.

**View states:**

| State | Shows |
|---|---|
| Archive list loading | "loading…" in the table pane |
| Archive list error | the error text and a *Retry* button |
| Empty archive | "no archived tasks" |
| Search with no match | "no task matches" |
| No selection | panel says "select a task" |
| Timeline loading / error / missing | as `archivedRun` today (loading, reason, `STORAGE_DELETED`); summary card shows what the list row has |
| Clone draft loading / refused / failed | *Clone* disabled with "checking…" / the reason / the error |

**Layout and accessibility:** the table pane takes about 60% on wide screens; the table scrolls horizontally inside its pane, ticket and name stay first; long names and workflow ids truncate with the full text in `title`. Dates are absolute (`en-GB`, as today); duration is compact (`2h 10m`). Sortable headers are buttons with `aria-sort`; the selected row carries `aria-selected`; the search field has a label. The cost split is also visible as text in the panel header, so hover is not the only path. Timeline rows are a list whose text (duration, status word, share) stands without the bar; status uses a glyph and a word, not colour alone. The summary card reads e.g. "Waiting for a person 2h 10m · Agent and script 14m · Other 3m"; a zero part shows "0m", an unknown one "—".

**Test expectation:** behavior is covered by U5/U6 pure-module tests; views have no test harness in this repo. Manual browser check.

**Verification:** History shows the table and panel; dialog gone; narrow screen switches panes.

---

### U8. Copy link and *Clone* in the web UI

**Goal:** The panel copies the task link and offers *Clone*; the action panel handles *Clone* for active tasks.

**Requirements:** R17, R18, R22–R25

**Dependencies:** U3, U7

**Files:**
- Modify: `crates/narsor-web/ui/js/api.js` (`cloneDraft`)
- Modify: `crates/narsor-web/ui/js/panel.js` (`resolveSend` → `clone` route)
- Modify: `crates/narsor-web/ui/js/ui/actions.js` (route `clone` opens the new-task form)
- Modify: `crates/narsor-web/ui/js/newtask.js`, `crates/narsor-web/ui/js/ui/newtask.js` (start from a draft; version note; notices)
- Modify: `crates/narsor-web/ui/js/ui/history.js`, `crates/narsor-web/ui/js/ui/app.js`
- Test: `crates/narsor-web/ui-tests/newtask.test.mjs`, `crates/narsor-web/ui-tests/panel.test.mjs`

**Approach:** History panel reads the draft for the selected task (one read per selection, not per row): success → *Clone* button; refusal → disabled with reason. In the action panel of an active task, choosing *Clone* reads the draft; a refusal shows inline in the panel with its reason, the panel stays open and no form opens. A success closes the panel and opens the existing new-task dialog filled from the draft; if that dialog already holds typed text, the owner confirms before it is replaced. The version note and the notices show above the fields; Cancel returns to where the owner was (History keeps its selection). Copy link builds the address from `location.origin + location.pathname` plus `#/history/<id>` (never the token) and writes it to the clipboard; on failure it shows the link in a read-only field, selected, with a notice. `formFields` takes initial values from the draft.

**Test scenarios:**
- Happy path: `formFields` with a draft fills ticket, title, inputs and workspace repository/branch.
- Covers AE4. Edge case: draft version differs from source → note text names both versions.
- Happy path: `resolveSend` of a clone send gives the `clone` route.

**Verification:** Clone from History and from an active task opens a filled form; creating it adds a new task.

---

### U9. Documentation

**Goal:** Users and operators know about the new History, outcome and *Clone*.

**Requirements:** R22, R19

**Dependencies:** U1–U8

**Files:**
- Modify: `docs/user/` (web UI History and *Clone* pages, TUI action list)
- Modify: `docs/operations/updates.md` (upgrade order: server first, then clients)
- Modify: `docs/dev/` API docs where control endpoints are listed

**Test expectation:** none -- documentation only.

**Verification:** Docs link check (`tests/integration/docs_links.rs`) passes.

---

## System-Wide Impact

- **Interaction graph:** runner snapshot path and archive mutation write the outcome; summarize reads it; the offer adds *Clone*; a new read endpoint.
- **API surface parity:** web and TUI implement the `clone` send; CLI shows it only.
- **State lifecycle risks:** the outcome follows the latest terminal state until archive, then is frozen; archive replay must not change it.
- **Unchanged invariants:** list summaries still read no catalogue and no per-task files; `LaunchRequest` is unchanged.

---

## Risks & Dependencies

| Risk | Mitigation |
|------|------------|
| Old clients receive `clone` action | `TaskActionId::Unrecognized` / `TaskActionSend::Unrecognized`; release server first (updates.md) |
| Repository identity cannot be mapped back to a registry id | leave empty with a notice; owner chooses |
| Node UI tests not in CI | run `node --test crates/narsor-web/ui-tests/` by hand |

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-10-web-history-master-detail-requirements.md](../brainstorms/2026-12-10-web-history-master-detail-requirements.md)
- Related plans: `docs/plans/2026-11-20-002-feat-archive-task-run-snapshot-plan.md`, `docs/plans/2026-11-22-002-feat-refresh-task-environment-plan.md`
