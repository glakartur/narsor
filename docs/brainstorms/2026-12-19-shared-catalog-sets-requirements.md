---
date: 2026-12-19
topic: shared-catalog-sets
---

# Shared catalog sets from git

## Summary

A team shares catalog items through **catalog sets**. A set is a YAML file
in a git repository. It has a name, a description, and per type a list of
files or folders: workflows, automations, queues, repositories and runtime
components. An instance registers sets in a file in its catalog. The Narsor
server fetches every registered set every day and on demand, and puts it in
its own namespace (for example `team/review`). The local catalog works as
it does today.

---

## Problem Frame

Today team members share catalog items (workflows, automations, queues,
repository entries, task-image component scripts) by copying files by
hand. On a Kubernetes instance this means editing the `narsor-catalog`
ConfigMap key by key (see `docs/user/catalogue.md`, "The catalogue in a
ConfigMap"). Each person repeats the copy for each change. Instances drift
apart, and nobody can see which version of a shared item an instance has.

The catalog has flat names: a workflow is a plain name, and a repository is
an id. A shared item copied next to a local one with the same name
overwrites it or is overwritten.

The catalog has two readers (`docs/user/catalogue.md`, "Who reads what"):
the server reads workflows, repositories, automations and queues; the
controller reads profiles and `runtime/runtime.yaml`. The runner Pod does
not read the catalog. It gets a sealed definition and a sealed environment.
All item types in the scope of this document are read by the server, or by
`narsor-cli image build` (component scripts).

---

## Actors

- A1. Set author (a team member): writes and maintains the set file and
  its items in the team's git repository, with the team's own process
  (commit, merge request, review).
- A2. Instance owner: registers sets on their instance, starts an update
  on demand, and uses the set items in tasks and queues.
- A3. Narsor server: fetches the registered sets, keeps the copies, and
  shows their state.

---

## Key Flows

- F1. Register a set
  - **Trigger:** A2 wants the team's shared items on their instance.
  - **Actors:** A2, A3
  - **Steps:** A2 adds an entry to the registration file in their catalog
    (git URL, optional ref, path of the set file in the repository,
    optional secret name). On Kubernetes this is one key of the
    `narsor-catalog` ConfigMap. A2 starts an update, or waits for the next
    scheduled one. A3 fetches the set and makes its items available under
    the set's prefix.
  - **Outcome:** The set items are usable by their qualified names. The set
    list shows the set's name, description, commit and update time.
  - **Covered by:** R1, R2, R3, R7, R8, R16

- F2. Scheduled or on-demand update
  - **Trigger:** The daily schedule, or A2 runs "update now".
  - **Actors:** A2, A3
  - **Steps:** For each registered set, A3 clones the repository at the
    registered ref into a temporary folder, reads the set file, copies the
    listed files and folders, and replaces the previous copy of the set in
    one step. If any step fails, the previous copy stays and the set shows
    a problem.
  - **Outcome:** Each set is either at the new commit or unchanged with a
    visible problem. It is never partly updated or empty because of a
    failure.
  - **Covered by:** R9, R10, R11, R12, R13, R14

- F3. Publish a change (outside Narsor)
  - **Trigger:** A1 changes a shared workflow.
  - **Actors:** A1
  - **Steps:** A1 changes the file in the team repository with the team's
    own process. Narsor takes no part.
  - **Outcome:** Every instance that tracks that branch gets the change at
    its next update.
  - **Covered by:** Scope Boundaries

---

## Requirements

**Set file**
- R1. A set file is YAML. It has a `name`, a short `description` (both for
  presentation) and a list of entries for each supported type:
  `workflows`, `automations`, `queues`, `repositories` and runtime
  `components`.
- R2. An entry names a file where one file is a complete item (a workflow,
  a queue, a repository entry), and a folder where a folder is the item (an
  automation, a runtime component). Paths are relative to the repository
  root and cannot point outside the repository.
- R3. A set file that cannot be used (broken YAML, an unknown type, a path
  that does not exist) is a problem of that set. The previous copy of the
  set stays in use.

**Names and isolation**
- R4. Each item of a set has a name qualified by a set prefix, for example
  `team/review` for a workflow and `team/api` for a repository. Local items
  keep their plain names. A local item and a set item never overwrite each
  other, and two sets never overwrite each other.
- R5. The set prefix is chosen by the instance owner at registration and is
  unique on the instance. Two instances can therefore register the same
  set under different prefixes.
- R6. Inside a set, references between its own items resolve in the set
  first. For example, a queue of the set names an automation of the same
  set by its plain name. A local `runtime.yaml` names a set component by
  its qualified name.

**Registration**
- R7. Registrations are in one file in the catalog. Each entry has the
  prefix, the git URL, an optional ref (branch, tag or commit; the default
  is the repository's default branch), the path of the set file, and an
  optional secret name for git access.
- R8. On Kubernetes, the registration file is an ordinary key of the
  `narsor-catalog` ConfigMap, copied with the rest of the local catalog.
  The ConfigMap continues to hold only the local catalog. Set contents are
  never put in the ConfigMap.

**Update**
- R9. The server updates every registered set once a day and when the
  instance owner asks ("update now", for all sets or for one). A set that
  has no copy yet, or whose last update is more than a day old, is updated
  when the server starts.
- R10. An update clones the repository at the registered ref into a
  temporary folder, copies only the files and folders that the set file
  lists, and then replaces the previous copy of the set in one step. The
  temporary folder is removed afterward.
- R11. A ref that is a branch moves to its latest commit at each update. A
  tag or a commit does not change until the owner changes the
  registration.
- R12. A failed update (no network, access refused, ref not found, unusable
  set file) keeps the previous copy and records a problem on the set. The
  other sets are updated as usual.
- R13. An item removed from the set file, or a whole set removed from the
  registrations, is gone from the instance after the next update. Tasks that
  already exist are not affected, because their definition is sealed at
  creation (D48). An automation or queue that is gone stops at its next run,
  as a local one removed from the catalog does today (D78).
- R14. Access to a private repository uses the secret named in the
  registration. Its value comes from the instance's secret store and is
  never written to the catalog or shown. A public repository needs no
  secret.

**Presentation and control**
- R15. `narsor-cli` and the web UI list the registered sets with prefix,
  name, description, git URL and ref, the commit of the current copy, the
  time of the last successful update, and the open problems.
- R16. Only the instance owner can start "update now".
- R17. A set item that names a secret the instance does not have (an
  automation's secret, a repository's `git_credential`) shows the same
  problem a local item shows today. It is not skipped silently.

---

## Acceptance Examples

- AE1. **Covers R4, R5.** Given a local workflow `review` and a set
  registered with prefix `team` that lists a workflow `review`, when the
  owner creates a task with `team/review`, it uses the set's workflow, and
  a task with `review` uses the local one.
- AE2. **Covers R12, R3.** Given a set at commit A, when the next update
  finds a broken set file at commit B, the instance still serves the items
  of commit A, and the set list shows commit A and a problem that names the
  set file.
- AE3. **Covers R13.** Given a set automation that a queue uses, when the
  automation is removed from the set file and an update runs, the
  automation is gone. The queue shows its usual "incomplete" problem, and
  tasks created before the update keep their sealed definition.
- AE4. **Covers R11.** Given a registration with ref `v1.2` (a tag), when a
  set author pushes new commits to the default branch, the daily update
  does not change the copy.
- AE5. **Covers R6.** Given a set with a queue that names automation
  `ci-green` and the set also lists `ci-green`, when the set is loaded, the
  queue uses `team/ci-green`, even if a local automation `ci-green` exists.
- AE6. **Covers R8, R9.** Given a Kubernetes instance whose server Pod
  restarts, the set copies from the previous update are still there after
  the restart, and the local ConfigMap copy does not remove them.

---

## Success Criteria

- A team member makes a change to a shared workflow once, in the team
  repository, and every instance that tracks that branch has it within a
  day, or at once after "update now", with no hand copying.
- The owner can see which commit of each set their instance uses, and why
  an update failed.
- A broken push to the set repository never removes working items from an
  instance.
- Planning can define the set file schema, the registration file, the
  storage of copies and name resolution without inventing product
  behavior.

---

## Scope Boundaries

- Publishing to the set repository (commit, merge request, review) is the
  team's own process. Narsor has no publish command.
- Profiles are not part of a set. Owners rarely choose a profile directly
  (`server.defaults.profile`).
- A set does not bring or merge `runtime.yaml` or the `task_image` entry. It
  brings component scripts only, and the local `runtime.yaml` names them.
- No approval step on the instance for new or changed set items. Trust and
  review are in the set repository (see Dependencies / Assumptions).
- No dependencies between sets, and no version ranges. A set is one
  repository at one ref. (2026-12-19, decided by the owner after
  implementation: a set item names other items by plain names only, since
  the instance chooses the prefix; the local catalogue names set items by
  qualified names; only a request of a person or a client may find a plain
  name in the one set that has it.)
- Set contents are not stored in the Kubernetes ConfigMap.

---

## Key Decisions

- Qualified names with a set prefix, not flat names with precedence or
  conflict errors: no silent shadowing, and local items do not change.
- The prefix is chosen at registration, not in the set file: two sets with
  the same `name` (or two forks) can live on one instance.
- Registration is a catalog file: one mechanism for a local directory and
  for the Kubernetes ConfigMap, and it fits GitOps.
- The server fetches the sets (not an external job or CronJob): one
  mechanism in both modes, and "update now" and status come naturally in
  the CLI and the web UI.
- Copy with an atomic swap, not a filtered checkout: only the listed files
  reach the catalog, and a failed update never leaves a partial set.
- Item types in v1 are the ones the server reads (workflows, automations,
  queues, repositories), plus component scripts for
  `narsor-cli image build`. Nothing in a set needs to reach the controller
  or the runner Pod.

---

## Dependencies / Assumptions

- **The set repository is trusted.** Anyone who can push to the tracked ref
  can, within a day, change workflows that drive agents and automation
  scripts that run with the instance's secrets on every registered
  instance. The team controls this in the repository (access, protected
  branch, merge request). Pin a tag or a commit to control the timing.
- The server can reach the git host over the network, and it can run git
  (locally and in the server image).
- Unverified: repository ids and automation and queue names currently
  accept only plain names. Qualified names will need changes in name
  validation and lookup in more than one place (workflow resolver,
  repository registry, automations and queues, task creation).

---

## Outstanding Questions

### Deferred to Planning

- [Affects R4, R6][Technical] The exact qualified-name syntax (`team/review`
  or another separator), and how it appears in the CLI, the web UI, task
  definitions and queue files.
- [Affects R10, AE6][Technical] Where set copies live on disk (under the
  catalog root or beside it). On Kubernetes, the init script empties
  `automations/` and `queues/` at every start, so set copies must not be
  inside the folders that it empties.
- [Affects R14][Technical] Which secret store the server uses for git
  access (the observer secrets directory, the task secret, or a new one),
  and how it reaches the server Pod.
- [Affects R9][Technical] The daily schedule: a fixed time or 24 hours since
  the last update, and whether it can be configured.
- [Affects R15][Technical] Whether problems of set items appear in the
  existing views (queue list, workflow list) with the set prefix, in the
  set list, or in both.
- [Affects R1][Needs research] Whether the set file needs a schema version
  field from the start.
- [Affects R10][Technical] Limits for a fetch (shallow clone, timeout, size)
  so that a large repository does not block the server.
