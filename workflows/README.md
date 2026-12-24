# Built-in workflow

`template.yaml` is the only workflow definition shipped by Narsor. It is a safe,
runnable tour of the workflow engine rather than a project automation pipeline:

- a typed input;
- a no-op `printf` script step with one `exit`, returning a variable and
  artifact-path metadata;
- a human `decision` step with an optional comment, whose choices write the
  `outcome` variable with `set`;
- the unified `schema: v2` shape, terminal statuses, a timeout and retry policy.

The script writes no files and calls no external services. Its artifact path is
illustrative metadata only; no file is created. The workflow does not invoke an
agent, so it runs without an agent harness.

Validate and run it with:

```sh
narsor-cli validate template
narsor-cli run template --input example_text="Hello, engine"
```

The run pauses at `review`. Choose `finish` or `cancel`, optionally adding a
comment. Definitions for actual projects belong in `workflows/` of your
catalogue folder or in the repository's own `workflows/` directory; they are
not shipped as built-ins.

# Example: compound engineering

`compound-engineering-change.yaml` is an example, not a built-in: Narsor does
not embed it, and an installed binary does not know it. It shows a real
pipeline on one repository. The diagram of its flow, its gates and its loops
is in [`compound-engineering-change.md`](compound-engineering-change.md).
The workflow has:

- brainstorm, plan, work, code review and compound, each run by an agent with
  the `compound-engineering` skills;
- a `profile` step before the work, which chooses the model and the effort of
  the later agent steps within the `ceiling`;
- one Draft pull request, opened after the brainstorm and updated after the
  plan, the code review and the compound; the last step takes it out of Draft;
- as few questions to the person as possible: `autopilot: best-effort` lets
  the conductor answer the questions of the agents, and the agents ask the
  person only about decisions that are hard to undo, and record the rest as
  assumptions on the pull request;
- human gates that open only when needed: after the brainstorm and the plan
  only when the agent asked something, and after the code review always, to
  approve the whole code;
- a merge of the base branch before each code review and a wait for the CI
  of the pull request after it; a conflict or a failed check goes back to the
  work, so the person reviews only code that passes CI;
- the whole conversation with the person in open threads of the pull request,
  and a loop back to the work for each question or note there;
- a `watch` block on each review gate (queue `mr-review`, param `mr_url`),
  so that the queue of the example catalogue can put a review label on the
  pull request and answer the gate when the person removes it.

It needs an agent harness, the `compound-engineering` skills and `gh` or
`glab`. Run it by its path from a checkout of this repository:

```sh
narsor-cli validate workflows/compound-engineering-change.yaml
narsor-cli run workflows/compound-engineering-change.yaml --input description="Add a health endpoint"
```

# Example: compound engineering debug

`compound-engineering-debug.yaml` is an example too. It takes a bug report to
one pull request with the `ce-debug` skill:

- a diagnosis that changes no production code, and a human gate on it: fix,
  revise the diagnosis, or end with the diagnosis only;
- a `profile` step after the diagnosis gate, so that a small fix runs on
  cheaper models;
- a test-first fix; the same step fixes the review findings, failed local
  checks (`scripts/verify.sh`, when the repository has one), failed CI and the
  comments on the pull request;
- a merge of the base branch before each check and review (a conflict goes
  back to the fix); the first review covers the whole change, a later one only
  the commits since the last review;
- a code review that opens the Draft pull request on the first clean review,
  a wait for CI, and a human review gate that watches the queue `mr-review`;
- the learning (`ce-compound`) only when the bug taught something general,
  then finalize, which takes the pull request out of Draft.

The diagram of its flow, its gates and its loops is in
[`compound-engineering-debug.md`](compound-engineering-debug.md), with a
drawn version in [`compound-engineering-debug.html`](compound-engineering-debug.html).

```sh
narsor-cli validate workflows/compound-engineering-debug.yaml
narsor-cli run workflows/compound-engineering-debug.yaml --input description="The export fails on empty files"
```

# Example catalogue: automations and queues

Automations and queues are not in this directory: they are catalogue files.
The example catalogue is in [`../examples/catalog/`](../examples/catalog/).
Copy it into the catalogue directory of an installation (`{catalog}/automations/`
and `{catalog}/queues/`) and change the hosts in the queue files. It has:

- the queue `mr-review` with the automations `gitlab-mr-label` and
  `github-pr-label`, for the review gates of
  `compound-engineering-change.yaml`: `in` adds the label `narsor-review` to
  the pull or merge request, `check` answers the gate when the reviewer
  removes it, and `out` removes it when the gate exits;
- the queue `jira-intake` with the automation `jira-new-issues`, which
  creates a task for each new Jira issue that a JQL query finds.

The scripts use `curl` and `jq`. With `FAKE_SOURCE_DIR` set, a script reads
its answers from files and does not use the network. How automations and
queues work is in [Automations and queues](../docs/user/automations.md).
