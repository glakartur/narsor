---
title: "feat: Lean repository block in step prompts"
type: feat
status: completed
date: 2026-12-03
---

# feat: Lean repository block in step prompts

## Summary

Narsor appends a repository block to the prompt of an agent step and a profile
step (`StepScope::prompt_block`). Today the block appears whenever the
workspace has more than one repository, and it always ends with "Do not modify
the read-only repositories." This plan removes the block when it tells the
agent nothing new, drops the read-only warning when no repository is
read-only, and makes the wording short and direct for agents.

## Problem Frame

- A step in a multi-repository workspace with `workspace: { root: api }` sees
  only `api`. Its prompt still gets a block with one line and a warning about
  read-only repositories that do not exist. This is noise and can confuse the
  agent.
- A step whose repositories are all writable also gets the read-only warning.
- The current wording is longer than needed. Agents need facts: name, path,
  access, purpose, and one rule.

## Requirements

- R1. No repository block when the step sees exactly one repository, it is the
  step's starting directory (root), and the agent may write it. In a
  one-repository workspace there is no block when that repository is the
  starting directory, also when it is read-only.
- R6. In a one-repository workspace whose repository is not the step's
  starting directory (`root: .` with a separate workspace parent), the block
  lists that repository like any list: path, mode, description, and the rule
  line if it is read-only. (User decision; today there is no block.)
- R2. When the step sees exactly one repository, it is the root, and it is
  read-only, the block is one short line that says only that the working
  repository is read-only: no name, path or description, because the
  repository is not named. (User decision. Claude Code (`plan` mode) and Codex
  (read-only sandbox) enforce this case, because `StepWorkspace::access()`
  makes the step read-only. `github-copilot` does not enforce it, so for it
  the prompt is the only guard.)
- R3. When every listed repository is writable, the block has no read-only
  rule line.
- R4. The wording is short, clear, and agent-oriented. Grammar may be
  sacrificed for clarity and brevity.
- R5. A repository that the block names carries its workflow
  `description` (when not blank) on its list line. The R2 note names no
  repository, so it has no description.
  A repository that R1 leaves out of the prompt has no description in it
  either; no block means no description. (User decision.)

## Scope Boundaries

- Only the step repository block (`StepScope::prompt_block`), used by the agent
  executor and the profile executor.
- No change to which repositories a step sees, to harness flags, or to
  enforcement.
- The `read_only_paths` message of `github-copilot` and `opencode` is a
  different feature (paths of the action), not the repository block. No
  change.

### Deferred to Follow-Up Work

- The conductor prompt (`crates/narsor-exec/src/conductor/prompt.rs`) has its
  own repository wording (all read-only). It can get the same shorter style in
  a separate change.

---

## Key Technical Decisions

- **Decide in `StepScope::prompt_block`, not in the callers.** Both callers
  (`agent.rs`, `profile.rs`) only append the block. One function keeps one
  rule. `StepScope` already has `start_dir`, `write`, `read`, and
  `multi_repository`, so no new data is necessary.
- **`multi_repository` only decides the read-only case of a sole root.** In
  a one-repository workspace a sole root is never named, also when it is
  read-only (rule 1 as the user wrote it; there read-only comes from
  `workspace_access`, which Claude Code and Codex enforce). In a
  multi-repository workspace a sole read-only root gets the R2 note. Every
  other case is decided by "is the sole repository the starting directory",
  so a one-repository workspace with `root: .` gets the list (R6).
- **No special case for a local folder.** Without a separate parent,
  `Workspace::root_dir()` is the repository folder itself, so `root: .`
  starts in the repository and R1 applies. There,
  read-only comes from `workspace_access: read-only`, which the harnesses
  enforce (Claude Code `plan` mode, Codex sandbox). This keeps R1 literal and
  does not add a new line to every review step in a one-repository workspace.
- **"Is the root" means the path of the sole repository equals `start_dir`.**
  With `root: .` the step starts in the workspace parent, so the agent still
  needs the path, and the block stays.
- **No repositories in scope gives no block.** `root: .` without `write` or
  `read` lists nothing; a header with no items is noise.
- **The description follows the repository.** It is part of the line
  that names a repository, never a line of its own.
- **`read_only()` scopes follow the same rules.** A read-only agent or
  profile step (not resumed) moves all repositories to `read`, so, in a multi-repository
  workspace, a sole root repository gets the one-line read-only note (R2).

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for
> review, not implementation specification. The implementing agent should
> treat it as context, not code to reproduce.*

Decision matrix for `prompt_block`:

| Workspace repos | Repos in step scope | Sole repo is `start_dir` | Read-only repos in scope | Block |
|---|---|---|---|---|
| 1 | 1 | yes | any | none (R1) |
| 1 | 1 | no (`root: .`, separate parent) | 0 or 1 | list; rule line only if read-only (R6) |
| >1 | 0 | — | — | none |
| >1 | 1 | yes | 0 | none, also with a description (R1) |
| >1 | 1 | yes | 1 | one line: read-only note only (R2) |
| >1 | 1 | no (`root: .`) | 0 or 1 | list; rule line only if read-only (R3) |
| >1 | ≥2 | — | 0 | list, no rule line (R3) |
| >1 | ≥2 | — | ≥1 | list + rule line |

Proposed wording (directional; the implementer may tune it, but must keep it
short):

```text
Repos:
- api (/task/workspace/api): write — REST backend
- docs (/task/workspace/docs): read-only
Read-only repos: never modify.
```

Every list line carries the description when there is one (R5).

Sole read-only root (also when it has a description):

```text
Repo read-only: never modify.
```

The block keeps its leading blank line, so it stays separate from the step
prompt. A description is put on one line, as today (whitespace collapsed),
and a blank description counts as none.

---

## Implementation Units

### U1. Lean, conditional repository block

**Goal:** `StepScope::prompt_block` returns no block, a one-line read-only
note, or a short list with an optional rule line, as the decision
matrix says.

**Requirements:** R1, R2, R3, R4, R5, R6

**Dependencies:** none

**Files:**
- Modify: `crates/narsor-exec/src/engine/actions/scope.rs`
- Test: `crates/narsor-exec/src/engine/actions/scope.rs` (existing `tests`
  module)

**Approach:**
- Count the repositories in `write` and `read`. Return an empty string when
  there are none.
- When there is exactly one and its path equals `start_dir`: return empty if
  it is in `write` (also with a description) or if the workspace has one
  repository (`!multi_repository`); otherwise return the fixed read-only
  note.
- In every other case build the list with the new header and per-line
  format (this covers R6 with no extra branch). Append the rule line only
  when `read` is not empty.
- Update the doc comment of `prompt_block` to state the new rules.
- Update the existing assertions that check the old header or line text, if
  they break (`a_docs_step_starts_in_docs_and_reads_code`,
  `the_block_names_what_each_repository_is_for_on_one_line`).
- Keep `a_single_repository_with_a_description_still_has_no_block`; it
  stays valid.

**Patterns to follow:** existing tests in the same module (`workspace()` and
`section()` helpers, business-named tests).

**Test scenarios** (one table-driven test is acceptable for the first three):
- Covers R1. Workspace `a, b, c`; section `root: a`, no `write`/`read`,
  with a description for `a` → block is empty.
- Covers R2. Workspace `a, b`; section `root: a`, `read: [a]`, with a
  description for `a` → block is exactly the one-line read-only note, with
  no name, path or description. Also: a one-repository
  workspace, then `.read_only()` → still empty (R1).
- Covers R6. One-repository workspace with a separate parent
  (`workspace.root = Some(parent)`), section `root: .`, `write: [app]` →
  block lists `app` with its path and `write`, no rule line; the same with
  `read: [app]` → `read-only` line and the rule line.
- Local folder without a separate parent, section `root: .` → block is
  empty (start dir is the repository).
- Covers R3. Workspace `a, b, c`; section `root: a`, `write: [c]` → block
  lists `a` and `c` as `write` and has no read-only rule line.
- Workspace `a, b`; section `root: .`, `write: [a]` → block lists `a` (start
  dir is not `a`), no rule line.
- Workspace `a, b`; section `root: .`, no `write`/`read` → block is empty.
- Mixed scope (`code` write, `docs` read-only) → list has both lines and the
  rule line (regression guard for the existing behavior).

**Verification:**
- The scenarios above pass, and `cargo test --workspace` passes.
- `agent.rs` and `profile.rs` need no change; their tests still pass.

### U2. Update the workflow schema doc

**Goal:** The developer doc states when the step prompt lists repositories.

**Dependencies:** U1

**Files:**
- Modify: `docs/dev/workflow-schema.md` (the paragraph "Read-only is enforced
  where the harness can do it, and otherwise by the prompt...")

**Approach:** Replace "When the workflow has more than one repository, the
step prompt lists each repository..." with the new rules: no list when the
step sees only its root repository and may write it, or when the workspace
has one repository and the step starts in it; a list when the step does not
start in its only repository (also in a one-repository workspace); one read-only note when
that sole root is read-only; the read-only rule line only when a read-only
repository is listed; a description appears only with a repository the
prompt names. Check the user doc that describes the repository
`description` (if any under `docs/user/`) and make it match.

**Requirements:** R1, R2, R3, R5, R6

**Test expectation:** none -- documentation only.

**Verification:** The doc matches the decision matrix in this plan.

---

## Risks & Dependencies

| Risk | Mitigation |
|---|---|
| A step with a sole read-only root on `github-copilot` has no enforcement | R2 keeps a one-line note for this case |
| A read-only step in a one-repository workspace on `github-copilot` gets no note (behavior of today, not new) | Out of scope; enforcement for that harness is a tracked follow-up |
| Shorter wording is less clear to some harnesses | Keep the explicit words `write` and `read-only` (not `RW`/`RO`) and the rule "never modify" |
| A resumed session saw the old block | Callers already skip the block on resume; no change |

## Sources & References

- `crates/narsor-exec/src/engine/actions/scope.rs` — `StepScope`,
  `prompt_block`
- `crates/narsor-exec/src/engine/actions/agent.rs`,
  `crates/narsor-exec/src/engine/actions/profile.rs` — callers
- `crates/narsor-model/src/domain/workflow_definition.rs` —
  `StepWorkspace::access()` (sole read-only root makes the step read-only)
- `crates/narsor-exec/src/engine/runner/step/attempt.rs` — applies that
  access to the harness run
- `crates/narsor-exec/src/engine/actions/harness/github_copilot.rs` — no
  enforcement; the prompt is the only guard
- `docs/dev/workflow-schema.md` — step `workspace` section rules
