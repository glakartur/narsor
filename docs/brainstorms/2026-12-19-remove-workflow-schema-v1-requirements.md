---
date: 2026-12-19
topic: remove-workflow-schema-v1
issue: https://github.com/glakartur/narsor/issues/232
---

# Remove workflow schema v1 and the other compatibility paths

## Summary

The workflow loader accepts only `schema: v2` in the unified state shape.
The only task image is `task_image` from `runtime/runtime.yaml`. All code
for older definitions is removed: `schema: v1`, the legacy state shape, the
`prompt` alias, the `display` section, `globals.image` and the repository
`base_image`. An old key gets the same parser error as a misspelled key. The
conversion is described only in the release note in
`docs/operations/updates.md`.

---

## Problem Frame

The workflow schema has collected compatibility paths. Each new feature must
handle them too:

- A `v1` file (or a file without `schema`) is converted to `v2` in memory
  when it is loaded (`docs/dev/workflow-schema.md` §3.2.1). This conversion
  keeps `globals.workspace` and the agent's `workspace_access` alive. It
  also keeps a fallback folder name for a repository without a workspace
  name. The shared catalog sets work (#231) had to handle that fallback
  (`team/api` → `api/`).
- The legacy state shape (`choices` as a list, a separate `transitions`
  map, the `human` action, the `decision` block, `allow_manual_override`,
  `terminal_states` as a list, the `local.` variable prefix) still loads in
  `v2` files with a deprecation warning (§3.7.9). The loader has two state
  parsers, and the runner keeps two sets of rules (task launch spec 4 and
  5).
- `prompt` is a deprecated alias of `message` (§3.7, "accepted during the
  transition period").
- The `display` section was retired in #80. It still loads. The loader
  ignores it and logs a warning with a hint.
- The base image has three sources: `globals.image` in the workflow, the
  deprecated `base_image` of a repository entry, and `task_image` in
  `runtime/runtime.yaml`. The product supports only one image: the one
  from `runtime.yaml`.

All 81 test fixtures without `schema: v2` are under `tests/fixtures/`. The
shipped examples in `examples/` already use `v2`. No YAML file in the
repository has a `display` section or sets `globals.image`. No example or
user document sets a repository `base_image`, except
`docs/user/catalogue.md`, which shows it as deprecated.

---

## Requirements

**Workflow file**

- R1. `schema` is a required field. Its only accepted value is `v2`. A
  missing `schema` and `schema: v1` are parser errors.
- R2. Only the unified state shape loads. The legacy shape keys
  (`transitions`, a `decision` block, `allow_manual_override`, the `human`
  action, `choices` and `terminal_states` written as lists, the `local.`
  prefix on variables) are parser errors.
- R3. `globals.workspace` and the agent's `workspace_access` are unknown
  fields. Only `globals.workspaces` and a step's `workspaces` exist.
- R4. `prompt` is an unknown field. Only `message` exists.
- R5. `display` is an unknown field.
- R6. `globals.image` is an unknown field.

**Catalog**

- R7. `base_image` in a repository entry (`{catalog}/repositories/{id}.yaml`)
  is an unknown field.
- R8. The base image of every task comes from `task_image` in
  `runtime/runtime.yaml`. A controller that runs container images and has
  no `task_image` refuses the task. The reason names `task_image` in
  `runtime.yaml` only.

**No compatibility code**

- R9. No code path converts, detects or reports old definitions. This
  includes the `v1`-to-`v2` conversion, the legacy-shape detection and
  parser, the deprecated-shape and ignored-`display` diagnostics, the
  `prompt`/`message` duplicate check, and the warning for a repository
  `base_image`. An old key gets the same error as any unknown or misspelled
  key.
- R10. No code path handles `globals.workspace`. This includes the fallback
  folder name for a repository without a workspace name in task launch,
  in the task workspaces and in the registry.
- R11. The legacy rules for manual transitions are removed. The operator may
  force a jump out of any state that is not terminal, with a reason
  (§3.7.8). No workflow setting can forbid it.
- R12. Task launch spec 4 (legacy shape) is no longer produced or run.

**Stored data**

- R13. Stored task history still reads. Events and resolved environments
  that name an image source of kind `repository` or `workflow` deserialize
  and show as before. Only the input fields are removed.
- R14. Tasks that the new version cannot run are not migrated. This covers
  tasks from `v1` or legacy-shape workflows (launch spec 4), and tasks whose
  pinned definition has a removed key. Such a task does not resume.

**Tests, fixtures and documentation**

- R15. Every test fixture and inline test workflow is rewritten to
  `schema: v2` in the unified shape with `message`. Tests whose only
  purpose was a removed compatibility path are deleted, not converted.
- R16. `docs/dev/workflow-schema.md` describes only the current schema. The
  sections on `v1`, its conversion, the legacy shape, compatibility,
  `display` and image precedence are removed or rewritten. The same applies
  to `docs/user/catalogue.md`, `docs/user/cli.md`, `docs/user/workflows.md`
  and every other document that mentions a removed key. Historical
  documents under `docs/plans/`, `docs/brainstorms/` and similar folders
  are not changed.
- R17. `docs/operations/updates.md` gets a new update section. It has:
  - before the update: finish or cancel the tasks of R14;
  - a conversion table from each removed key to its replacement (see Key
    Decisions);
  - the two behavior changes: manual jumps are always allowed, and every
    task uses the image from `runtime.yaml`;
  - the update order and the rollback.

---

## Acceptance Examples

- AE1. **Covers R1.** Given a workflow file without `schema`, when the
  catalog loads, the workflow is refused with a parser error about the
  missing `schema` field. The error does not mention `v1` or a conversion.
- AE2. **Covers R2, R9.** Given a `v2` file with `transitions` in a state,
  when the catalog loads, the error is an unknown-field error for
  `transitions`, the same as for a misspelled key.
- AE3. **Covers R6, R7, R8.** Given a repository entry with `base_image`,
  when the catalog loads, the entry is refused with an unknown-field
  error. Given a valid workflow and a `runtime.yaml` with `task_image`,
  when a task starts on Kubernetes, the task runs in the `task_image`.
- AE4. **Covers R13.** Given a stored task whose environment records an
  image from a repository, when an operator opens its history after the
  update, the history shows as before.

---

## Success Criteria

- `cargo test --workspace` passes, and `docs_links` passes.
- A search for the removed keys finds none in product code, except the
  stored-data types of R13.
- The loader has one state parser and the runner has one launch spec rule
  set.
- An operator can convert an old workflow by following only the release
  note in `docs/operations/updates.md`.
- Issue #232 "Done when" is updated. "A `v1` file is refused with a reason
  that names the conversion" becomes "A `v1` file is refused like any
  invalid file. The conversion is in the release note."

---

## Scope Boundaries

- No conversion command and no conversion hint in errors.
- No migration of stored tasks or stored definitions.
- No per-workflow or per-repository image. A later need for it is a new
  feature, not a return of these fields.
- Other deprecated areas are not included, for example the `autopilot`
  value `true` (it is already an error) and old wire or API versions.

---

## Key Decisions

- **Remove the code, do not keep tailored errors.** A tailored error keeps
  code that knows the old format. The goal of the issue is to remove that
  code. The release note is the only place that knows the old format.
- **Keep `schema` as a required field.** A file without it must not be read
  as `v2` and give misleading errors. The field also leaves room for a
  future `v3`.
- **Remove the legacy shape together with `v1`.** Every `v1` fixture uses
  the legacy shape, so one rewrite moves them to the final form. The legacy
  shape also keeps a second parser and launch spec 4.
- **`allow_manual_override` has no replacement.** The unified rule (a forced
  jump with an audited reason from any non-terminal state) applies to all
  workflows.
- **One image source.** `task_image` in `runtime.yaml` is the only
  supported image. `globals.image` and the repository `base_image` go.

Conversion table for the release note (R17):

| Removed | Write instead |
|---|---|
| no `schema` / `schema: v1` | `schema: v2` |
| `globals.workspace` | `globals.workspaces` with one primary repository |
| `workspace_access: read-only` | step `workspaces: { root: <primary>, read: [<primary>] }` |
| `workspace_access: read-write` | step `workspaces: { root: <primary> }` |
| `choices` list + `transitions` | `choices` map: label → `{ next: <state> }`; `exit` for a linear step |
| `human` action, `decision` block | step `type: decision` with `by: human` |
| `inputs` of a `human` action | `variables` |
| `terminal_states` list | `terminal_states` map with a status |
| `local.` variable prefix | the name without the prefix |
| `allow_manual_override` | nothing; a forced jump with a reason is always allowed |
| `prompt` | `message` |
| `display` | nothing; the fixed task header; `exit.set.workspace.<name>.pr_url` for the PR link |
| `globals.image`, repository `base_image` | `task_image` in `runtime/runtime.yaml` |

---

## Dependencies / Assumptions

- The issue owner accepts that tasks of R14 do not resume (answer in the
  issue comment).
- Assumption, not verified: no running instance depends on `globals.image`
  or a repository `base_image` for a different image per workflow or
  repository.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R12, R14][Technical] What a current runner does with a stored
  task of launch spec 4, and which message the operator sees. Planning
  decides whether the version check stays as it is or is simplified.
- [Affects R8][Technical] Whether the `base_image` field of the task launch
  spec (the resolved image sent to the controller) is still needed when the
  server no longer resolves an image, or whether the controller resolves
  `task_image` itself.
- [Affects R10][Technical] All places that compute the fallback folder name
  (task launch, task workspaces, registry, workflow sets of #231).
- [Affects R17][Technical] The update order of server, controller and
  runner, given the launch spec change.
