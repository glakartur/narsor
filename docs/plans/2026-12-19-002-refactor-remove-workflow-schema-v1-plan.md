---
title: "refactor: Remove workflow schema v1 and the other compatibility paths"
type: refactor
status: completed
date: 2026-12-19
origin: docs/brainstorms/2026-12-19-remove-workflow-schema-v1-requirements.md
---

# refactor: Remove workflow schema v1 and the other compatibility paths

## Summary

First convert every fixture and inline test workflow to `schema: v2` in the
unified shape with `message`, while the old loader still accepts both forms,
so the test suite proves that the conversion keeps behavior. Then remove the
compatibility code layer by layer: the YAML schema and loader, the domain
model and validator, the runtime rules for manual jumps and decision blocks,
the image precedence, the launch spec 4 run path and the fallback folder
name. Stored data (launch spec 4 records, image sources `repository` and
`workflow`) stays readable. Finish with the documentation and the release
note in `docs/operations/updates.md`.

---

## Problem Frame

The workflow schema carries five compatibility paths (`v1` conversion, the
legacy state shape, the `prompt` alias, `display`, three image sources).
Every new feature must handle them. The origin document gives the full list
(see origin: `docs/brainstorms/2026-12-19-remove-workflow-schema-v1-requirements.md`).

---

## Assumptions

*This plan was written in pipeline mode without synchronous confirmation.
The items below are agent inferences. Review them before or during
implementation.*

- A launch spec of version 4 in production always has a definition in the
  legacy shape (or `v1`). Version 3 added the definition snapshot, and the
  server writes version 5 for every unified definition (both came in the
  same commit, #74). Version 4 specs are one part of R14. Version 5 tasks
  whose pinned YAML copy uses a removed key (for example `prompt`) are the
  other part.
- Local CLI executions (the `narsor-exec` tasks path) of a workflow file in
  an old form fail on resume after the update. The release note says so.
- The controller ignores `base_image` of a stored spec. A task that was
  created before the update but has not started yet gets the `task_image`
  of `runtime.yaml`, not the image the old server resolved. This matches R8
  and the assumption in the origin that no instance uses a different image
  per workflow or repository.
- A task whose environment is already pinned keeps its pinned image. The
  pinned environment is immutable stored data (R13).
- Adding `deny_unknown_fields` to `RepositoryEntry` refuses any other
  unknown key in an existing repository file, not only `base_image`. The
  release note says this.
- The R25 follow-up (server-assembled environments) is not removed here.
  After this change no version 4 task runs, which makes most R25 run paths
  unreachable. The follow-up document gets a note; its removal stays a
  separate change.
- Editing the "Done when" text of issue #232 is part of this work (origin
  success criteria).

---

## Requirements

Carried from the origin. Full text there.

- R1. `schema` is required; only `v2` is accepted.
- R2. Only the unified state shape loads; legacy keys are unknown fields.
- R3. `globals.workspace` and `workspace_access` are unknown fields.
- R4. `prompt` is an unknown field.
- R5. `display` is an unknown field.
- R6. `globals.image` is an unknown field.
- R7. `base_image` in a repository entry is an unknown field.
- R8. The task image comes only from `task_image` in `runtime.yaml`; the
  refusal names only that.
- R9. No code converts, detects or reports old definitions.
- R10. No code handles `globals.workspace`, including the fallback folder
  name.
- R11. A forced jump with a reason is allowed from every non-terminal state;
  no workflow setting forbids it.
- R12. Launch spec 4 is no longer produced or run.
- R13. Stored history with image sources `repository` and `workflow` still
  reads.
- R14. R14 tasks are not migrated and do not resume.
- R15. Fixtures and inline test workflows are rewritten; compatibility-only
  tests are deleted.
- R16. Current docs describe only the current schema.
- R17. A new update section in `docs/operations/updates.md`.

**Origin acceptance examples:** AE1 (R1), AE2 (R2, R9), AE3 (R6, R7, R8),
AE4 (R13).

---

## Scope Boundaries

- No conversion command and no conversion hint in errors (origin).
- No migration of stored tasks or stored definitions (origin).
- No per-workflow or per-repository image (origin).
- Other deprecated areas (`autopilot: true`, old wire or API versions) stay
  as they are (origin).
- `without_retired_fields` in `crates/narsor-model/src/workflow/retired.rs`
  stays, and no removed key is added to it. There are two pinned forms:
  the pinned YAML copy (`executions/{id}/definition.yaml`) goes through the
  strict loader, so a removed key fails to load (R14); the JSON definition
  snapshot inside a launch spec is domain data without
  `deny_unknown_fields`, so stale keys there are ignored on read (R13).
- The internal `local.` template namespace and the runtime type
  `ActionConfig::Human` stay. Only the YAML `local.` prefix on a variable
  name and the YAML `human` action go.
- `ImageSource::Repository` and `ImageSource::Workflow`,
  `TaskLaunchSpec.base_image` and `LaunchSpecEnvelope.base_image` stay as
  stored, hashed data that new code never writes.

### Deferred to Follow-Up Work

- Removal of the R25 server-assembled-environment compatibility
  (`docs/follow-ups/2026-12-12-remove-server-assembled-environment.md`).
  This change adds a note there: version 4 specs no longer run.
- Removal of the version 4 read path itself, once no installation has an
  unarchived version 4 record.

---

## Context & Research

### Relevant Code and Patterns

- YAML contract: `crates/narsor-model/src/workflow/schema.rs`
  (`RawWorkflowFile`, `SchemaVersion` handling in `TryFrom<RawWorkflowFile>`,
  `StateShape`, `legacy_marker`, `LegacyStateSchema`, `reject_both_message_keys`,
  `GlobalsSchema.{workspace,image}`, `WorkspaceSchema`,
  `AgentActionSchema.workspace_access`, `ActionSchema::Human`,
  `DecisionSchema`, `ChoiceSchema` list visitor, `TerminalStatesSchema`
  list visitor, `#[serde(alias = "prompt")]`).
- Loader: `crates/narsor-model/src/workflow/loader.rs`
  (`convert_v1_workspace`, `set_item_folder_name`, `compile_decision`,
  `LoadDiagnostic`, `compile_with_diagnostics`, `LoadedWorkflow`), re-exports
  in `crates/narsor-model/src/workflow/mod.rs`.
- Domain: `crates/narsor-model/src/domain/workflow_definition.rs`
  (`SchemaVersion`, `source_schema`, `DefinitionShape`, `shape`,
  `State.{decision,allow_manual_override}`, `DecisionConfig`,
  `GlobalsConfig.image`, `ValidationError::{InvalidImage,StepImage,
  AgentDecisionMissingField,LocalVariableOutsideAgent}`).
- Validator: `crates/narsor-model/src/workflow/validator.rs`
  (`repository_field` V1 arm, `validate_decision`, `validate_image`,
  `local.` rules, the old-shape exemption for the `timeout` label).
- Runtime: `crates/narsor-exec/src/engine/runner/human_input/operations.rs`
  (`manual_override_allowed`), `crates/narsor-exec/src/engine/decision.rs`
  (`decide`), `crates/narsor-exec/src/engine/runner/step/completion.rs`,
  `crates/narsor-engine/src/launch.rs` (`base_image`, `check_harnesses`,
  `git_repository`, `field` closure),
  `crates/narsor-engine/src/controller_protocol/service/tasks/view.rs`.
- Launch spec: `crates/narsor-protocol/src/launch.rs`,
  `crates/narsor-model/src/domain/task.rs` (`with_definition`, `unsealed`,
  `for_controller`, `into_controller_spec`, `Deserialize`). Only two places
  call `unsupported_launch_spec_version`: `TaskLaunchSpec::deserialize` and
  `validate_launch_input` in `crates/narsor-controller-runtime/src/backend.rs`
  (through `launch_specs.rs::verify_launch_spec`). That shared check serves
  both runs (`Pin::Pin`) and read-only reader workloads (`Pin::ReaderOnly`),
  see `launch_spec()` in `crates/narsor-controller-runtime/src/controller.rs`.
  The runner's reader path (`reader::run`) is separate from `work()` in
  `crates/narsor-runner/src/runner/mod.rs`.
- `TaskLaunchSpec::definition()` (`crates/narsor-model/src/workflow/launch.rs`)
  deserializes the snapshot and runs `validate()`. Server read paths use it
  with `.ok()?`, for example `ArchiveOutcome::terminal_of`
  (`crates/narsor-engine/src/orchestration/model.rs`) and the step lists in
  `crates/narsor-engine/src/controller_protocol/service/tasks/view.rs`.
- Image: `crates/narsor-controller-runtime/src/environment/assemble.rs`
  (already resolves `task_image`; `spec.base_image` wins today),
  `crates/narsor-controller-runtime/src/environment/images.rs`,
  `crates/narsor-exec/src/registry/store.rs` (`RepositoryEntry.base_image`,
  no `deny_unknown_fields`), `crates/narsor-model/src/domain/environment.rs`
  (`ImageSource`).
- Folder name: `crates/narsor-exec/src/tasks/mod.rs` (`workspace_request`,
  `resolve_repository`), `RepositoryEntry::checkout_name`,
  `crates/narsor-model/src/domain/workspace.rs` (`repository_name`).
- Store: `crates/narsor-engine/src/orchestration/store.rs::list_tasks`
  skips unreadable records only when archived, so a live record that fails
  to deserialize breaks the whole task list.

### Institutional Learnings

- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`:
  sort every touched type into request / view / stored / hashed / versioned.
  Hashed data inside `TaskLaunchSpec` must round-trip byte for byte and keep
  `digest_is_valid` and `check_pinned_digest` passing. Keep one fixture per
  historic value shape, generated with the base code. Do not keep removed
  fields as `serde(skip)` or alias. `cargo test` does not run the web UI
  Node tests.
- `docs/solutions/conventions/single-integration-test-crate-and-lean-target-2026-11-01.md`:
  new integration tests go in a module under `tests/integration/`; fixtures
  under `tests/fixtures/persisted/` through `include_str!`.
- `docs/dev/writing-docs.md`: one place per topic, "no longer" only in
  `updates.md`, fix links to renamed headings, `docs_links` test.

### External References

None. The work is internal removal with strong local patterns.

---

## Key Technical Decisions

- **Convert fixtures before removing code.** The current loader accepts
  both shapes, so converting first keeps the suite green and proves each
  conversion. The legacy-shape warning of the current loader is the
  checklist: when no fixture triggers it, conversion is complete.
- **Launch spec version 4 becomes "stored only".** `TaskLaunchSpec`
  deserialization still accepts 4 and 5, so the store, the task list, the
  archive and history read old records (R13). Every component that launches
  or resumes a task (the runner's `work()` and the controller's provision and
  resume paths, `Pin::Pin`) accepts only version 5 and refuses version 4 with a message that says the task was
  written for a workflow form this build does not run and must be archived
  and created again (R12, R14). Every spec the server builds is version 5.
  Rationale: narrowing the read range would break `list_tasks` for any live
  version 4 record, and the shared controller check would stop reader
  workloads, so operators could not read the history of version 4 tasks.
  The tailored message knows a stored version number, not the old YAML
  form; a generic "update needed" text would mislead.
- **One version check function per purpose.** `narsor-protocol` keeps one
  function for "can this build read it" and adds one for "can this build
  run it", so the run components share the same message.
- **The server stops resolving images.** The engine no longer computes a
  base image and sends none in new specs. The controller ignores a stored
  `base_image` and resolves `task_image` from `runtime.yaml` only. The field
  stays in the spec and the envelope as hashed stored data.
- **`RepositoryEntry` gets `deny_unknown_fields`** so that `base_image` is an
  unknown-field error, as R7 asks.
- **Folder name is the workspace name.** Every checkout folder comes from
  the name in `globals.workspaces`. Code paths that derive a name from a
  registry id or a remote URL for the folder go. The registry-id check of
  catalog sets (`check_set_entry`) stays; it checks a file name, not a
  folder.
- **No tailored errors.** Removed keys fail through `deny_unknown_fields`
  like a typo (origin key decision).

---

## Open Questions

### Resolved During Planning

- What does a current runner do with a stored version 4 spec? It runs it
  under the legacy rules. After this change it refuses it before it starts
  (see Key Technical Decisions).
- Is the `base_image` field of the launch spec still needed? Not for new
  specs; it stays only as stored hashed data.
- Where is the fallback folder name computed? `convert_v1_workspace` /
  `set_item_folder_name` (loader), `git_repository` name-less branch
  (engine launch), `workspace_request` / `resolve_repository` (exec tasks).
- Update order: see U7.

### Deferred to Implementation

- Whether `checkout_name` and `repository_name` have callers left after U6;
  remove them if not.
- Which persisted fixtures exercise running (must become version 5) and
  which exercise reading only (stay version 4). Decide per test while
  keeping the assertion intent.
- Exact wording of the version 4 run refusal.
- Whether `LoadDiagnostic` has any variant left after U2; remove the type
  and the `*_with_diagnostics` API if not.

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for
> review, not implementation specification. The implementing agent should
> treat it as context, not code to reproduce.*

```mermaid
flowchart LR
  U4a[U4a Capture stored-spec fixtures with base code] --> U1
  U1[U1 Convert fixtures and inline YAML] --> U2[U2 Parser, loader, domain, validator + minimum consumer edits]
  U2 --> U3[U3 Runtime rules: manual jump, decision]
  U2 --> U5[U5 One image source]
  U2 --> U6[U6 Folder name = workspace name]
  U2 --> U4[U4 Launch spec 5 only for running]
  U3 --> U7[U7 Docs and release note]
  U4 --> U7
  U5 --> U7
  U6 --> U7
```

| Spec version | Read by store, list, archive, history | Launched or resumed |
|---|---|---|
| 5 | yes | yes |
| 4 | yes | refused: archive and create again |
| other | refused (as today) | refused (as today) |

---

## Implementation Units

### U1. Convert fixtures and inline test workflows

**Goal:** Every workflow that a test loads is `schema: v2`, unified shape,
`message`, while the old loader still accepts both forms.

**Requirements:** R15

**Dependencies:** None

**Files:**
- Modify: `tests/fixtures/engine/*.yaml`, `tests/fixtures/invalid/*.yaml`,
  `tests/fixtures/tui/*.yaml`, `tests/fixtures/cli/*.yaml`,
  `tests/fixtures/implement_feature.yaml`
- Modify: inline YAML in Rust tests, among them
  `tests/integration/schema_loading.rs`, `tests/integration/validation.rs`,
  `tests/integration/actions_agent.rs`, `tests/integration/environment.rs`,
  `tests/integration/template.rs`, `crates/narsor-model/src/workflow/loader.rs`,
  `crates/narsor-model/src/workflow/schema.rs`,
  `crates/narsor-runner/src/runner/session_tests.rs`,
  `crates/narsor-engine/src/controller_protocol/service/tests.rs`, and the
  ~30 other files with 1–5 legacy lines
- Delete: `tests/fixtures/legacy_exit_label.yaml` (only legacy purpose),
  together with its test in `tests/integration/validation.rs`
- Leave: `tests/fixtures/persisted/agent_actions_before_harness_step.yaml`
  (not a workflow)

**Approach:**
- Apply the conversion table of the origin to each file.
- Skip tests whose only purpose is a compatibility path; U2 deletes them.
- `tests/fixtures/invalid/*`: keep the invalid property each file tests;
  if a file is invalid only through a legacy key, decide whether its error
  still has a unified-shape form; if not, delete it with its test.
- `README.md` and `docs/user/cli.md` reference `tests/fixtures/cli/greet.yaml`;
  check they still match the converted file.

**Execution note:** Characterization-first. The suite must stay green after
this unit with the old code; no assertion changes except where the test
checked a legacy-only detail.

**Test scenarios:**
- Test expectation: no new tests. The existing suite is the check: it passes
  unchanged, and no converted fixture triggers the legacy-shape or `prompt`
  diagnostics.

**Verification:**
- `cargo test --workspace` passes with the old loader.
- A search for files without `schema: v2` under `tests/fixtures` finds only
  the persisted non-workflow file.

---

### U2. One parser: schema, loader, domain model and validator

**Goal:** The loader reads only `schema: v2` in the unified shape. All
types, conversions and diagnostics for old definitions go.

**Requirements:** R1–R6, R9, R10 (loader part), R15

**Dependencies:** U1, U4a

**Files:**
- Modify (minimum consumer edits so the workspace compiles):
  `crates/narsor-exec/src/engine/decision.rs` (drop the decision-block
  arms), `crates/narsor-exec/src/engine/runner/human_input/operations.rs`
  and `crates/narsor-exec/src/engine/retry.rs` (drop
  `allow_manual_override` uses), `crates/narsor-model/src/domain/task.rs`
  (`with_definition` always sets version 5),
  `crates/narsor-engine/src/launch.rs` (drop the `globals.image` arm of
  `base_image()` and the `source_schema` field closure)
- Modify: `crates/narsor-model/src/workflow/schema.rs`,
  `crates/narsor-model/src/workflow/loader.rs`,
  `crates/narsor-model/src/workflow/mod.rs`,
  `crates/narsor-model/src/workflow/source.rs` (tests use another key than
  `display`), `crates/narsor-model/src/workflow/validator.rs`,
  `crates/narsor-model/src/domain/workflow_definition.rs`,
  `crates/narsor-engine/src/launch.rs` (the `source_schema` field closure)
- Test: `tests/integration/schema_loading.rs`,
  `tests/integration/validation.rs`

**Approach:**
- `schema` has no default; the only variant is `v2`.
- Remove `StateShape`, `legacy_marker`, `LegacyStateSchema`, the legacy
  fields of `StateSchema`, list forms of `choices` and `terminal_states`,
  `ActionSchema::Human` and its input types, `DecisionSchema` and children,
  all `prompt` aliases, `reject_both_message_keys`, `display`,
  `GlobalsSchema.{workspace,image}`, `WorkspaceSchema` and children,
  `workspace_access` on the agent action.
- Loader: remove `convert_v1_workspace`, `set_item_folder_name`, the V1
  arms, `compile_decision`, the `human` arm, the `transitions` parameter,
  the diagnostics and their warn loops.
- Domain: remove `SchemaVersion`, `source_schema`, `DefinitionShape`,
  `shape`, `State.{decision,allow_manual_override}`, `DecisionConfig` and
  children, `GlobalsConfig.image`, the `local.` prefix fallbacks in
  `State::is_local_variable` and `VariableDefinition::is_local`, and the
  validation errors that only these paths produce. `StepImage` no longer
  names `globals.image`. Keep `HarnessStepConfig.workspace_access`.
- `WorkflowDefinition` and `State` stay without `deny_unknown_fields`
  (stored snapshot; stale keys are ignored on read).
- U3, U4 and U5 then finish texts, rules and tests on top of these edits.
- Delete these compatibility-only tests (names as found during research;
  confirm each by purpose before deleting):
  - `tests/integration/schema_loading.rs`: the `globals.workspace` tests,
    `human_action_*`, the human decision `message` test, rules and agent
    decision-block tests, `list_form_still_loads`, `v1_workspace_access`,
    every `display` test, the old-shape choice test,
    `set_workspace_not_available_outside_unified`, the "unified has no human
    gate" test, `decision_action_needs_unified`, the deprecated-shape and
    v1 diagnostics tests, `legacy_definition_serializes…`,
    `profile_step_needs_unified`, the `prompt` alias tests.
  - `crates/narsor-model/src/workflow/loader.rs` unit tests on v1 and
    legacy shape; `validator.rs::a_v1_error_names_the_original_field`;
    the `display` test in `source.rs`.
  - `crates/narsor-engine/src/controller_protocol/service/tests.rs`: the
    "saved definition reads as legacy" test and its legacy fixtures.
  - `crates/narsor-runner/src/runner/session_tests.rs`: legacy-shape tests.

**Patterns to follow:**
- Existing unknown-field tests in `tests/integration/schema_loading.rs`.

**Test scenarios:**
- Covers AE1. Error path: a file without `schema` → load error about the
  missing `schema` field; the text has no `v1` and no "convert".
- Error path: `schema: v1` → error about an unknown variant; accepted value
  `v2`.
- Covers AE2. Error path, table-driven: each removed key in its place
  (`transitions`, `decision`, `allow_manual_override`, `action.type: human`,
  `prompt`, `display`, `globals.image`, `globals.workspace`,
  `workspace_access`) → the same kind of unknown-field (or unknown-variant)
  error a misspelled key gets, naming the key.
- Error path: `choices` as a list and `terminal_states` as a list → type
  error, not a deprecation message.
- Error path: a variable named `local.x` → refused by the normal name rule.
- Happy path: a unified `v2` file with `globals.workspaces`, decisions and
  `message` loads as before (covered by the U1 suite).

**Verification:**
- `schema.rs` has one state parser; no symbol named `Legacy*`, `V1` or
  `DeprecatedStateShape` remains in `narsor-model`.

---

### U3. Runtime rules: manual jumps and decision blocks

**Goal:** One rule set at run time. A forced jump with a reason is allowed
from every non-terminal state.

**Requirements:** R11, R9

**Dependencies:** U2

**Files:**
- Modify: `crates/narsor-exec/src/engine/runner/human_input/operations.rs`,
  `crates/narsor-exec/src/engine/decision.rs`,
  `crates/narsor-exec/src/engine/runner/step/completion.rs`,
  `crates/narsor-exec/src/conductor/undo.rs` (doc),
  `crates/narsor-engine/src/launch.rs` (`check_harnesses`),
  `crates/narsor-engine/src/controller_protocol/service/tasks/view.rs`,
  `src/tui/task_app/actions.rs`, `src/cli/remote.rs`,
  `crates/narsor-protocol/src/controller/task/input.rs`
- Test: `tests/integration/actions_human.rs` or the existing operator
  transition tests in `crates/narsor-exec`

**Approach:**
- `manual_override_allowed` keeps only the unified rule (non-terminal
  state). Texts that name `allow_manual_override` or "old workflow shape"
  go.
- `decide` loses the decision-block arms; the step `type: decision` path
  stays.
- `ActionConfig::Human` stays (runtime form of `decision by: human`).

**Test scenarios:**
- Covers R11. Happy path: an operator forces a jump with a reason from a
  non-terminal state of a unified workflow → the jump happens and the reason
  is audited.
- Error path: a forced jump from a terminal state → refused as before.

**Verification:**
- No reference to `allow_manual_override` or `DecisionConfig` outside
  history documents.

---

### U4a. Capture stored-spec fixtures with the base code

**Goal:** Fixtures for each historic image source shape, written by the
code before U5 changes it.

**Requirements:** R13

**Dependencies:** None. Do it first, before U1 and U2: U2 removes
`globals.image`, which the generator needs.

**Files:**
- Create: `tests/fixtures/persisted/launch_spec_with_repository_image.json`
  (image source `kind: repository`), and a version 5 spec with
  `kind: workflow` if no current fixture covers it
- Test: `tests/integration/launch_spec_contract.rs` (or
  `tests/integration/persistence.rs`)

**Approach:**
- Generate with the current code (a repository entry with `base_image`, a
  workflow with `globals.image`), then save the JSON. Do not hand-write it.

**Execution note:** Generate before any code change; the generator code is
removed afterwards.

**Test scenarios:**
- Covers AE4. Integration: each fixture deserializes, `digest_is_valid` and
  `check_pinned_digest` pass, and it serializes back to the same bytes.
- Integration: a stored task record that holds such a spec shows in the
  task list and in its history view.

**Verification:**
- The new tests pass before and after U4 and U5.

---

### U4. Launch spec 5 is the only spec that runs

**Goal:** The server writes only version 5. Version 4 is read, never run.

**Requirements:** R12, R14, R13

**Dependencies:** U2, U4a

**Files:**
- Modify: `crates/narsor-protocol/src/launch.rs`,
  `crates/narsor-model/src/domain/task.rs`,
  `crates/narsor-controller-runtime/src/backend.rs`,
  `crates/narsor-controller-runtime/src/launch_specs.rs`,
  `crates/narsor-controller/src/kubernetes/manifest.rs`,
  `crates/narsor-controller/src/local/backend.rs`,
  `crates/narsor-controller/src/local/container/mod.rs`,
  `crates/narsor-runner/src/runner/mod.rs`
- Modify: `tests/integration/launch_spec_contract.rs`,
  `tests/integration/environment.rs`,
  `tests/integration/backend_removal_compat.rs`,
  `tests/integration/task_archive.rs`, `tests/fixtures/persisted/*.json`
  where a test runs the spec

**Approach:**
- `with_definition` and `unsealed` always set version 5; the legacy-shape
  constant is renamed to say what it is now (stored only).
- Add a run check beside the read check. Call it only on run paths: the
  runner's `work()` and the controller's provision and resume paths
  (`Pin::Pin`). Do not put it in `verify_launch_spec` /
  `validate_launch_input` or in manifest building, which also serve reader
  workloads. The runner reports the refusal through its existing launch
  spec problem path.
- Read paths that need the snapshot of a version 4 spec must not depend on
  the new validator: if a legacy-shape snapshot fails `validate()`, the
  read-only callers (`terminal_of`, view helpers) read the snapshot
  without validation.
- Persisted fixtures that a test reads stay version 4. A fixture a test
  launches either becomes version 5 (regenerated, digest recomputed by the
  code) or the test asserts the refusal, whichever keeps the test's purpose.
- Delete tests whose purpose was "a legacy definition writes version 4".

**Test scenarios:**
- Happy path: a new spec from a unified definition has version 5.
- Covers R14. Error path: the runner gets a version 4 spec → it does not
  start the workflow and reports a launch spec problem that tells to archive
  and create the task again.
- Error path: a controller is asked to launch a version 4 spec → refused
  with the same message.
- Covers R13. Integration: the store lists a live task with a version 4
  record, and its history reads.
- Covers R13. Integration: a stopped version 4 task still gets a reader
  workload, and its history pages read.
- Covers R13. Integration: a finished version 4 record with a legacy-shape
  snapshot, archived after the update, keeps its terminal outcome, and its
  view shows its steps.
- Error path: a version 6 spec still asks for an update (unchanged).

**Verification:**
- No code path writes version 4.

---

### U5. One image source: `task_image` in `runtime.yaml`

**Goal:** The task image comes only from `runtime.yaml`.

**Requirements:** R7, R8, R13

**Dependencies:** U2, U4a

**Files:**
- Modify: `crates/narsor-engine/src/launch.rs` (`base_image`, `workspace()`
  primary entry for image, `EnvironmentRequest.base_image`),
  `crates/narsor-engine/src/environment/` (`LaunchError::InvalidImage` if
  unused, module docs),
  `crates/narsor-model/src/domain/task.rs` (`for_controller`,
  `into_controller_spec`, doc comments on `base_image`),
  `crates/narsor-model/src/domain/environment.rs` (doc: `Repository` and
  `Workflow` are historic, never written),
  `crates/narsor-controller-runtime/src/environment/assemble.rs`,
  `crates/narsor-controller-runtime/src/environment/images.rs`,
  `crates/narsor-controller/src/kubernetes/manifest.rs`,
  `crates/narsor-exec/src/registry/store.rs`
- Test: `tests/integration/registry.rs`, `tests/integration/environment.rs`,
  `tests/integration/kubernetes_adapter.rs`

**Approach:**
- Engine stops computing and sending a base image.
- Controller runtime ignores `spec.base_image` and uses `task_image`; the
  refusal and `NeedsBuild` texts name only `task_image` in `runtime.yaml`.
- `RepositoryEntry`: remove `base_image`, `with_base_image`, the image
  check, `InvalidBaseImage`; add `deny_unknown_fields`.
- Delete precedence tests and the `base_image` round-trip / old-entry tests
  in `tests/integration/registry.rs`.

**Test scenarios:**
- Covers AE3. Error path: a repository entry with `base_image` → the
  catalog refuses it with an unknown-field error naming `base_image`.
- Covers AE3. Happy path: a valid workflow and `runtime.yaml` with
  `task_image` → the assembled environment uses that image (image source
  is the runtime image).
- Error path: a controller that runs images and has no `task_image` →
  refusal names `task_image` in `runtime.yaml` and nothing else.
- Edge case: a stored spec with `base_image` set → the controller still
  uses `task_image`, and the digest of the spec still verifies.

**Verification:**
- No product code reads `globals.image` or a repository `base_image`.

---

### U6. Folder name is the workspace name

**Goal:** No fallback folder name for a repository without a workspace
name.

**Requirements:** R10

**Dependencies:** U2

**Files:**
- Modify: `crates/narsor-engine/src/launch.rs` (`git_repository`; its
  name-less branch is dead code, because the only caller passes a name),
  `crates/narsor-exec/src/tasks/mod.rs` (`workspace_request`,
  `resolve_repository`, the `globals.workspace.{field}` literal),
  `crates/narsor-exec/src/registry/store.rs` (`checkout_name`, if unused),
  `crates/narsor-model/src/domain/workspace.rs` (`repository_name`, if
  unused)
- Test: `tests/integration/environment.rs` (set repository test),
  `tests/integration/registry.rs`

**Approach:**
- The live fallback is in `narsor-exec`: `workspace_request` gets only the
  `WorkspaceSpec` from `primary_workspace_spec()`, and `resolve_repository`
  names the folder with `checkout_name()` or `repository_name(remote)`.
  Pass the primary `RepositoryDefinition.name` into both and use it for the
  `RepositorySpec`. Delete the dead name-less branch in engine launch.
- Template errors in the workspace request name the v2 field path.
- `check_set_entry` keeps its plain-id file-name check.

**Test scenarios:**
- Happy path (local task path in `narsor-exec`): a workflow with workspace
  `code` on the catalog-set repository `team/api` checks out under `code/`,
  not `api/`.
- Happy path: the same with a raw remote URL checks out under `code/`.
- Error path: a template error in a workspace `repository` names the
  `globals.workspaces` path.

**Verification:**
- No code computes a folder name from a registry id or a remote URL.

---

### U7. Documentation and release note

**Goal:** Docs describe only the current schema; the release note carries
the conversion.

**Requirements:** R16, R17

**Dependencies:** U2–U6

**Files:**
- Modify: `docs/dev/workflow-schema.md`, `docs/user/catalogue.md`,
  `docs/user/workflows.md`, `docs/user/agents.md`, `docs/user/cli.md`,
  `docs/user/tasks.md`, `docs/dev/domain-model.md`,
  `docs/dev/building-and-testing.md`,
  `docs/operations/container-images.md`, `docs/operations/updates.md`,
  `docs/follow-ups/2026-12-12-remove-server-assembled-environment.md`
- Check: `crates/narsor-web` UI texts and `crates/narsor-web/ui-tests`
  for `display`, `prompt`, `allow_manual_override`
- Test: `tests/integration/docs_links.rs`

**Approach:**
- `workflow-schema.md`: remove §3.2.1 conversion, the legacy structure in
  §3.3, §3.4 decision providers, §3.5 list form, `display`, the `prompt`
  alias, §3.7.9 compatibility, image precedence; replace the §4 legacy
  example with the unified one. Fix links to renamed headings.
- Older `updates.md` sections that tell users to set `globals.image` get a
  pointer to the new section only if needed; history sections stay as
  history.
- New top section "Update that removes workflow schema v1" with: What
  changes (Before/After table), Before the update (finish or cancel R14
  tasks; convert workflows and repository entries with the conversion
  table), the two behavior changes, Update order (server, controller and
  runner from one release; convert the catalog first, since the new server
  refuses old files), Rollback (the previous release reads all v2 unified
  files and version 5 specs).
- Follow-up R25 doc: note that version 4 specs no longer run.
- The release note also says that local CLI executions of a workflow in an
  old form do not resume.
- Last step: edit issue #232 "Done when" (see Documentation / Operational
  Notes).

**Test scenarios:**
- Test expectation: `docs_links` passes; no new test.

**Verification:**
- A search of `docs/` outside history folders finds the removed keys only
  in the new `updates.md` section and older update sections.
- An operator can convert the old example of `workflow-schema.md` §4 using
  only the release note.
- Issue #232 "Done when" has the new text.

---

## System-Wide Impact

- **Interaction graph:** catalog load (server, CLI `validate`), task create
  (engine launch), controller environment assembly, runner start and resume,
  operator jump (TUI, CLI, web), task list and history views.
- **Error propagation:** removed keys surface as catalog load errors;
  version 4 tasks surface as launch spec problems on start or resume.
- **State lifecycle risks:** live version 4 tasks remain listed but cannot
  run; operators archive them. Pinned definitions with removed keys fail on
  resume (intended, R14).
- **API surface parity:** `LaunchSpecEnvelope` keeps `base_image` for old
  specs; views that showed `allow_manual_override` lose it (web UI check in
  U7).
- **Unchanged invariants:** version 5 spec layout and digest; stored events
  and environments; the step `type: decision`; `local.` template namespace.

---

## Risks & Dependencies

| Risk | Mitigation |
|---|---|
| Mechanical fixture conversion changes test meaning | U1 runs with the old loader first; suite must stay green |
| A hashed stored field changes bytes | U4a fixtures with digest and round-trip checks |
| Live version 4 record breaks the task list | Read range keeps 4; only run paths refuse it |
| `deny_unknown_fields` on repository entries refuses other stale keys | Release note says so; error names the key |
| Web UI Node tests not run by `cargo test` | Run `node --test crates/narsor-web/ui-tests/*.mjs` in U7 |

---

## Documentation / Operational Notes

- Issue #232 "Done when": replace "A `v1` file is refused with a reason that
  names the conversion" with "A `v1` file is refused like any invalid file.
  The conversion is in the release note."

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-19-remove-workflow-schema-v1-requirements.md](../brainstorms/2026-12-19-remove-workflow-schema-v1-requirements.md)
- Related issue: #232; related PR: #231 (shared catalog sets)
- Learnings: `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`
- Follow-up: `docs/follow-ups/2026-12-12-remove-server-assembled-environment.md`
