# compound-engineering-change: the flow

This is the flow of [`compound-engineering-change.yaml`](compound-engineering-change.yaml).
Rounded boxes are agent steps, the hexagon is the `profile` step, the
parallelograms are script steps and the diamonds are human gates. A dashed
line is a loop back to an earlier step.

```mermaid
flowchart TD
    prepare_branch[/prepare_branch<br/>script: working branch/]
    brainstorm(brainstorm<br/>ce-brainstorm<br/>opens the Draft PR)
    requirements_threads[/requirements_threads<br/>script: check the threads/]
    requirements_questions{requirements_questions<br/>answer on the PR}
    plan(plan<br/>ce-plan<br/>updates the PR)
    plan_threads[/plan_threads<br/>script: check the threads/]
    plan_questions{plan_questions<br/>answer on the PR}
    profile{{profile<br/>model and effort<br/>of the later steps}}
    work(work<br/>ce-work)
    work_threads[/work_threads<br/>script: check the threads/]
    sync_base[/sync_base<br/>script: merge the base branch/]
    code_review(code_review<br/>ce-code-review<br/>updates the PR)
    ci_check[/ci_check<br/>script: wait for CI/]
    review_code{review_code<br/>approve the whole code}
    compound(compound<br/>ce-compound<br/>updates the PR)
    finalize(finalize<br/>takes the PR out of Draft)
    finalize_blocked{finalize_blocked}
    finished([finished])
    cancelled([cancelled])

    prepare_branch --> brainstorm
    brainstorm --> requirements_threads
    requirements_threads -. unhandled .-> brainstorm
    requirements_threads -- waiting --> requirements_questions
    requirements_questions -. answered .-> brainstorm
    requirements_threads -- clear --> plan
    plan --> plan_threads
    plan_threads -. unhandled .-> plan
    plan_threads -- waiting --> plan_questions
    plan_questions -. answered .-> plan
    plan_threads -- clear --> profile
    profile --> work
    work --> work_threads
    work_threads -. unhandled .-> work
    work_threads -- waiting, clear --> sync_base
    sync_base -- synced --> code_review
    sync_base -. conflict .-> work
    code_review -. findings .-> work
    code_review -- published --> ci_check
    ci_check -- passed, no_ci, timeout --> review_code
    ci_check -. failed .-> work
    review_code -. feedback .-> work
    review_code -- approve --> compound
    compound --> finalize
    finalize -- ready --> finished
    finalize -- blocked --> finalize_blocked
    finalize_blocked -. retry .-> finalize
    finalize_blocked -- done --> finished
    requirements_questions -- abandon --> cancelled
    plan_questions -- abandon --> cancelled
    review_code -- abandon --> cancelled
```

## The pull request

| Step | What happens to the pull request |
|---|---|
| `brainstorm` | Opens it as a Draft with the requirements document. Asks its questions in open threads. |
| `plan` | Pushes the plan and updates the description. Asks its questions in open threads. |
| `code_review` | Pushes the reviewed code and updates the description. Asks the questions of the review in open threads. |
| `ci_check` | Waits for the CI of the pushed commit. It changes nothing on the pull request. |
| `compound` | Pushes the learning and updates the description. |
| `finalize` | Takes it out of Draft. It does not approve or merge it. |

## Models and effort

`brainstorm` and `plan` are pinned to `large`/`high`: a mistake in the
requirements or the plan goes through every later step, and the `profile`
step runs only after the plan. `profile` (`medium`/`low`) sets the later
steps, which start on `medium`/`medium` unless they set their own values. It raises `work` only when the plan
leaves real design choices to it or the change is risky, because an entry
applies to every run of `work`, also each small fix. `work` starts on the
`low` effort, and its own ceiling keeps its effort at `medium` at most. `profile` gives `code_review`
the `large` model for a change that is not trivial. `globals.ceiling`
(`large`/`high`) limits the rest.

## How much the person is asked

The workflow keeps the person out of everything an agent or the conductor can
settle:

- `prepare_branch` sets `autopilot` to `best-effort`. The conductor answers
  the questions an agent asks in its session, with a reasonable default, and
  writes each assumption into its rationale. The operator gets only the
  questions the conductor is not sure about. Change the `set` of
  `prepare_branch` to `off` to answer them yourself.
- The agents ask the person only about a decision that is hard to undo or
  that only the person can make: the goal or the scope of the change, a
  public contract, an API or a data format, security or access, a cost, or a
  conflict between notes of the person. They decide every other point with
  the option they recommend and record it in an `[A<n>]` thread, which they
  resolve at once. Such a thread needs no answer and does not open a gate.
  The person can reopen it and answer at any time, for example at
  `review_code`, and the next step handles it.
- The person reviews only code that passed CI (or a pull request without CI).

## When the person is asked

| Gate | When it opens | What the person does |
|---|---|---|
| `requirements_questions` | Only when `brainstorm` asked something. | Answers in the threads, then chooses `answered`. |
| `plan_questions` | Only when `plan` asked something. | Answers in the threads, then chooses `answered`. |
| `review_code` | Always, after a clean code review and its CI. | Chooses `approve` for the whole code, or writes questions and notes in threads and chooses `feedback`. |
| `finalize_blocked` | Only when `finalize` could not take the pull request out of Draft. | Fixes the cause and chooses `retry`, or takes it out of Draft and chooses `done`. |

## A queue at the gates

The gates `requirements_questions`, `plan_questions` and `review_code` have a
`watch` block on the queue `mr-review`, with the params `mr_url` (the pull
request) and `choice` (`answered`, or `feedback` at `review_code`). The
workflow has no step for the review label: the queue does that work.

With the queue [`mr-review`](../examples/catalog/queues/mr-review.yaml) of
the example catalogue in the catalogue, its automations
[`gitlab-mr-label`](../examples/catalog/automations/gitlab-mr-label/) and
[`github-pr-label`](../examples/catalog/automations/github-pr-label/) do
this for each wait episode of a gate:

1. When the gate starts to wait, `in` puts the label `narsor-review` on the
   pull request. The gate is in progress when `in` succeeded.
2. The person answers in the threads and removes the label. `check` sees
   that and answers the gate with the gate's `choice`, so the person does
   not go back to Narsor for it.
3. When the gate exits (an answer of `check`, a choice of the person, or a
   restart of the step), `out` removes the label if it is still there. The
   next step starts when `out` ended.

Each automation handles only a URL of its own host. Without the queue in the
catalogue, the person chooses at the gate as before; `approve` and `abandon`
are always the person's choices.

Every question and every answer is in a thread of the pull request, never in
a top-level comment. An agent question starts with `✨ [NARSOR] [Q<n>]`, an
assumption of the agent with `✨ [NARSOR] [A<n>]`. The agent resolves each
thread that the document or the code now holds, whoever opened it: it replies
what changed or where the answer is, then resolves the thread. It resolves a
`[Q<n>]` thread only when an answer of the person or a fact settles it, never
by a choice of its own. A thread that still needs the person stays open, and
the agent's comment is the last one in it: it says why the thread is open.
The agent reads open threads only, so to answer a resolved thread the person
replies in it and reopens it. When the person writes a top-level comment, the
agent moves it into a new thread.

## The loops

- `requirements_threads` → `brainstorm`, `plan_threads` → `plan` and
  `work_threads` → `work` (`unhandled`): after each of these agent steps a
  script reads the pull request (`gh` on GitHub, `glab` on GitLab). An open
  thread whose last comment does not start with `✨ [NARSOR]`, or a top-level
  comment that does, goes back to the agent with a list of links. The agent
  and the person can post from one account, so the check uses the mark, not
  the author. On GitHub it skips threads whose last comment is from a person
  without write access, because the agent ignores those. Otherwise
  `waiting` (some thread is open) opens the gate of the person after
  `brainstorm` and `plan`, and `clear` goes on. After `work` both go to
  `sync_base`. `brainstorm` and `plan` have `max_entries: 10` as a guard.
- `requirements_questions` → `brainstorm` and `plan_questions` → `plan`: the
  agent reads the answers in the threads and revises its document.
- `sync_base` → `work` (`conflict`): before each code review, `sync_base`
  merges `origin/<base branch>` into the working branch. On a conflict it
  aborts the merge and `work` merges and resolves it. The code review then
  compares the branch with `origin/<base branch>`.
- `code_review` → `work` (`findings`): the review found something an agent can
  fix without the person. Nothing is pushed until the review is clean. After
  three reviews in a row with findings, the next review publishes and asks
  the person about the findings that are left, so the loop does not run on.
  `code_review` has `max_entries: 10` and `work` `max_entries: 12` as a last
  guard: after that the task waits for the operator.
- `ci_check` → `work` (`failed`): `ci_check` waits until the CI of the pushed
  commit ends (`gh pr checks` on GitHub, the pipelines API through `glab` on
  GitLab). On a failure `work` gets each failed check with the last lines of
  its log before the error and the command for the full log. When no check
  starts within 3 minutes, or the wait takes more than 1 hour, the person
  reviews the code.
- `review_code` → `work` (`feedback`): the agent answers the questions of the
  person, makes the changes they asked for, and the code goes through the code
  review again.
