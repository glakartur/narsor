# compound-engineering-debug: the flow

This is the flow of [`compound-engineering-debug.yaml`](compound-engineering-debug.yaml).
It takes a bug report to one pull request that a person merges. A drawn
version of the same diagram is in
[`compound-engineering-debug.html`](compound-engineering-debug.html).

In the diagram below:

- rounded boxes are agent steps;
- the hexagon is the `profile` step;
- the parallelograms are script steps;
- the diamonds are human gates;
- a dashed line is a loop back to an earlier step.

```mermaid
flowchart TD
    prepare_branch[/prepare_branch<br/>script: working branch/]
    diagnose(diagnose<br/>ce-debug phases 0-2<br/>no production code)
    review_diagnosis{review_diagnosis<br/>read the diagnosis}
    profile{{profile<br/>model and effort<br/>of the later steps}}
    fix(fix<br/>ce-debug phase 3<br/>test first, commits)
    sync_base[/sync_base<br/>script: merge the base branch/]
    verify[/verify<br/>script: scripts/verify.sh/]
    code_review(code_review<br/>ce-code-review<br/>pushes, opens the Draft PR)
    ci_check[/ci_check<br/>script: wait for CI/]
    review_fix{review_fix<br/>review the PR}
    compound(compound<br/>ce-compound<br/>updates the PR)
    finalize(finalize<br/>takes the PR out of Draft)
    finalize_blocked{finalize_blocked}
    diagnosed_only([diagnosed_only])
    finished([finished])
    cancelled([cancelled])

    prepare_branch --> diagnose
    diagnose -- diagnosed, not_diagnosed --> review_diagnosis
    review_diagnosis -. revise .-> diagnose
    review_diagnosis -- fix --> profile
    review_diagnosis -- diagnosis_only --> diagnosed_only
    review_diagnosis -- abandon --> cancelled
    profile --> fix
    fix -. needs_diagnosis_revision .-> diagnose
    fix -- fixed --> sync_base
    sync_base -- synced --> verify
    sync_base -. conflict .-> fix
    verify -- passed, skipped --> code_review
    verify -. failed .-> fix
    code_review -. findings .-> fix
    code_review -- published --> ci_check
    ci_check -- passed, no_ci, timeout --> review_fix
    ci_check -. failed .-> fix
    review_fix -. feedback, revise .-> fix
    review_fix -. revise_diagnosis .-> diagnose
    review_fix -- approve --> compound
    review_fix -- abandon --> cancelled
    compound -- documented, nothing_to_document --> finalize
    finalize -- ready --> finished
    finalize -- blocked --> finalize_blocked
    finalize_blocked -. retry .-> finalize
    finalize_blocked -- done --> finished
```

## What it is for

The workflow uses the `ce-debug` method: find the root cause first, then
fix it. The person makes two decisions:

1. **Is the diagnosis right?** The person decides this before any code
   changes. A wrong diagnosis that the person corrects at this gate costs one
   conversation, not a pull request.
2. **Is the fix right?** The person decides this on a pull request that
   already passed the local checks, the code review and CI.

Agents and scripts do everything else.

The workflow ends in one of three outcomes:

| Outcome | Kind | What it means |
|---|---|---|
| `finished` | completed | The pull request is out of Draft, with the fix, the test and the learning. A person merges it. |
| `diagnosed_only` | completed | The person ended with the diagnosis and no fix. The diagnosis is in the history of the `diagnose` step. Nothing was published. |
| `cancelled` | cancelled | The person stopped the workflow. |

## The steps

| Step | Kind | What it does |
|---|---|---|
| `prepare_branch` | script | Records the base branch (the branch chosen for the `code` workspace) and makes a working branch from it. On a re-entry it keeps the branch it made before. Sets `autopilot` to `on`. |
| `diagnose` | agent, `large`/`high` | Runs `ce-debug` phases 0–2: triage, investigate, root cause. It does not change production code. It may leave a failing test that reproduces the bug, uncommitted. It writes `diagnosis`: Problem, Root cause (with `file:line`), Proposed fix, Recommended tests, Why the tests missed it, Confidence. It also writes every revision of the diagnosis. |
| `review_diagnosis` | human gate | The person reads the diagnosis and chooses `fix`, `revise` (a comment is required), `diagnosis_only` or `abandon`. |
| `profile` | profile | Reads the approved diagnosis and the files it names, and sets the model and the effort of the later agent steps. |
| `fix` | agent | Runs `ce-debug` phase 3: a failing test, the minimal fix, the broader tests, then a commit. It also fixes everything that comes back: a conflict with the base branch, a failed local check, review findings, a failed CI and comments on the pull request. When it cannot fix the bug as diagnosed, it sends the diagnosis back. |
| `sync_base` | script | Merges `origin/<base branch>` into the working branch. It also sets the scope of the next review. |
| `verify` | script | Runs the optional `scripts/verify.sh` of the repository (formatting, build, tests). When there is no such script, nothing runs. |
| `code_review` | agent | Runs `ce-code-review`. A clean review pushes the code. The first push opens the Draft pull request. |
| `ci_check` | script | Waits for the CI of the pushed commit. |
| `review_fix` | human gate | The person reviews the pull request and chooses `approve`, `feedback`, `revise`, `revise_diagnosis` or `abandon`. |
| `compound` | agent, `medium`/`low` | Runs `ce-compound`. It writes down what the bug taught, when it taught something general, and pushes it to the pull request. |
| `finalize` | agent, `small`/`low` | Takes the pull request out of Draft. It does not approve or merge it. |
| `finalize_blocked` | human gate | Opens only when `finalize` could not take the pull request out of Draft. |

## The loops

- **`review_diagnosis` → `diagnose` (`revise`).** The agent revises its
  diagnosis with the comment of the person. It does not start over.
- **`fix` → `diagnose` (`needs_diagnosis_revision`).** The bug cannot be
  fixed as diagnosed. The reason goes to `diagnose` as `diagnosis_blocker`,
  and the new diagnosis goes to the person again.
- **`sync_base` → `fix` (`conflict`).** Before each review, `sync_base`
  merges the base branch. On a conflict it aborts the merge, and `fix` merges
  and resolves it. When the base branch is not on `origin`, nothing is
  merged.
- **`verify` → `fix` (`failed`).** `fix` gets the end of the output of
  `scripts/verify.sh`. The costly review never sees code that fails the
  checks of the repository.
- **`code_review` → `fix` (`findings`).** The review found something an
  agent can fix without the person. Nothing is pushed until the review is
  clean.
  - The first review covers the whole change. A later review covers only the
    commits since the last review, unless the base branch moved since then.
  - After three reviews in a row with findings, the next review fixes what it
    can, publishes, and lists the findings that are left in the description
    of the pull request. This stops the loop.
- **`ci_check` → `fix` (`failed`).** `fix` gets the logs of the failed
  checks. `ci_check` uses `gh pr checks` on GitHub and the pipelines API
  through `glab` on GitLab. When no check starts within 3 minutes, or the
  pipeline is cancelled, skipped or manual, the answer is `no_ci`. When the
  wait takes too long (`timeout`), the person reviews the code. In both
  cases the person reviews the code.
- **`review_fix` → `fix` (`feedback`, `revise`).**
  - `feedback`: the agent handles the comments of the person on the pull
    request.
  - `revise`: the agent makes a change that the person describes at the
    gate (`fix_feedback`).
  - In both cases the code goes through `sync_base`, `verify`, the code
    review and CI again.
- **`review_fix` → `diagnose` (`revise_diagnosis`).** The fix shows that the
  diagnosis is wrong. The person says why, and the workflow goes back to the
  first gate.
- **`finalize_blocked` → `finalize` (`retry`).** The person fixed the cause,
  for example a missing permission, and `finalize` tries again. With `done`,
  the person took the pull request out of Draft themselves.

**Limits:** `diagnose` has `max_entries: 6`, `fix` has 12 and `code_review`
has 10. These are guards only. After a limit, the task waits for the
operator.

## Models and effort

- **`diagnose`** is pinned to `large`/`high`. A wrong root cause goes through
  every later step, and `profile` runs only after the diagnosis.
- **`profile`** (`medium`/`low`) judges the size and the risk of the fix and
  sets the later steps. Without an entry, a step runs on the defaults
  `medium`/`medium`.
  - **`fix`:** `profile` lowers it for a mechanical fix of a few lines. It
    raises it only when the fix needs a design choice or the confidence of
    the diagnosis is Low, and it raises the effort before the model. One
    entry applies to every run of `fix`, also to each small repair.
  - **`code_review`:** `profile` gives it the `large` model for a fix that is
    not trivial.
- **`compound`** (`medium`/`low`) and **`finalize`** (`small`/`low`) are
  pinned.
- **The ceiling:** `globals.ceiling` (`large`/`high`) limits every choice of
  `profile` and every escalation.

## How much the person is asked

- `prepare_branch` sets `autopilot` to `on`. The conductor answers a question
  of an agent only when the bug report, the context or the repository
  settles it. The person gets every other question.
- The agents ask in their session (`awaiting_input`), one question at a time,
  and only when a question blocks the work and they cannot settle it
  themselves. Examples: earlier attempts that failed, an issue the agent
  cannot fetch, a reproduction that needs a setup the agent cannot make, or
  an ambiguity in the expected behavior.
- The person reviews only code that passed CI, or a pull request without CI.

## When the person is asked

| Gate | When it opens | What the person does |
|---|---|---|
| `review_diagnosis` | Always, after each diagnosis. | Reads the diagnosis and chooses one of these: `fix` (with an optional note that the fix must respect); `revise` (with a comment); `diagnosis_only`; `abandon`. When the root cause is not confirmed, `fix` lets the agent work on its best hypothesis. |
| `review_fix` | Always, after a clean code review and its CI. | Reviews the pull request and chooses one of these: `approve`; `feedback` (comments on the pull request); `revise` (a change described at the gate); `revise_diagnosis`; `abandon`. |
| `finalize_blocked` | Only when `finalize` could not take the pull request out of Draft. | Fixes the cause and chooses `retry`, or takes the pull request out of Draft and chooses `done`. |

## A queue at the gate

`review_fix` has a `watch` block on the queue `mr-review`, with the params
`mr_url` (the pull request) and `choice: feedback`. This works the same way
as in
[`compound-engineering-change`](compound-engineering-change.md#a-queue-at-the-gates):

1. The queue puts the label `narsor-review` on the pull request.
2. The person comments and removes the label.
3. The queue answers the gate with `feedback`, so the person does not go back
   to Narsor for that choice.

Without the queue in the catalogue, the person chooses at the gate.
`approve`, `revise`, `revise_diagnosis` and `abandon` are always choices that
the person makes in Narsor.

## The pull request

| Step | What happens to the pull request |
|---|---|
| `code_review` | The first clean review pushes the fix and opens the pull request as a Draft. A later clean review pushes the new commits. |
| `ci_check` | Waits for the CI of the pushed commit. It changes nothing on the pull request. |
| `compound` | Pushes the learning document, when there is one. |
| `finalize` | Takes the pull request out of Draft. It does not approve or merge it. |

## Running it

The steps use the `compound-engineering` skills (`ce-debug`,
`ce-code-review`, `ce-compound`, `ce-commit-push-pr`,
`ce-resolve-pr-feedback`). They also need `gh` (GitHub) or `glab` (GitLab).

```bash
narsor-cli validate workflows/compound-engineering-debug.yaml
narsor-cli run workflows/compound-engineering-debug.yaml --input description="The export fails on empty files"
```

`description` is the bug: an error message, a stack trace, a failing test, a
description of the broken behavior, or an issue reference (GitHub, Linear,
Jira).
