---
title: "feat: Shared catalog sets from git"
type: feat
status: completed
date: 2026-12-19
origin: docs/brainstorms/2026-12-19-shared-catalog-sets-requirements.md
depth: deep
---

# feat: Shared catalog sets from git

## Summary

An instance registers **catalog sets** in one catalog file,
`{catalog}/catalog-sets.yaml`. The server fetches each registered set (one
git repository at one ref, one set file) into its own folder under
`{catalog}/sets/<prefix>/`. It does this at start when a copy is missing or
stale, once a day, and when the owner asks. A copy is replaced in one step
by a symbolic-link swap. The workflow resolver, the repository registry,
the automation catalog with the observer model, and the `runtime.yaml` seal
of the task image resolve **qualified names** (`<prefix>/<name>`) in the
set's folder. Plain names keep their local
meaning. `narsor-cli catalog-set list|update` and a web UI page show the
sets and start an update (see origin:
docs/brainstorms/2026-12-19-shared-catalog-sets-requirements.md).

---

## Problem Frame

Team members share workflows, automations, queues, repository entries and
task-image component scripts by hand-copying files, or key by key into the
`narsor-catalog` ConfigMap on Kubernetes. Instances drift, nobody can see
which version an instance has, and flat names make a shared item overwrite a
local one. The catalog readers do not cache: each load reads the files
again. The observer schedule reads the automations every 5 s. A set update
must therefore be atomic for readers that are reading at that moment.

---

## Requirements

Carried from the origin document (R1–R17, AE1–AE6). The decisions below
make the deferred technical questions concrete. Two plan decisions go a
little beyond the origin and are named as such: a retry 1 h after a failed
update (KTD8), and an owner-only list route (KTD10).

- R1–R3 set file: U1 (schema), U3 (validation at fetch).
- R4–R6 names and isolation: U1 (rules), U4 (workflows, repositories),
  U5 (automations, queues), U8 (components).
- R7–R8 registration: U1 (file), U9 (ConfigMap key, init script check).
- R9–R14 update: U2 (store, swap), U3 (fetch, schedule, status), U6 (loop).
- R15–R16 presentation and control: U6 (API), U7 (CLI, web UI).
- R17 missing secrets of set items: U4, U5 (same problems as local items).

---

## Key Technical Decisions

- **KTD1. Separator `/`, and the prefix is a folder, not part of a file
  name.** A qualified name is `<prefix>/<name>`. Local names already cannot
  hold `/` (workflows: `is_plain_name`; repository ids:
  `is_usable_directory_name`; automations and queues: `name_like_problem`).
  So a local item and a set item can never have the same name. R4 holds by
  construction, without a precedence rule. A qualified name is resolved by
  splitting at the first `/` into a prefix and a plain name. The plain name
  is checked with the existing rule of its type, and the file is looked up
  in `{catalog}/sets/<prefix>/<type-dir>/`. Rejected: `:` or `.` as the
  separator. `.` is already valid in queue names. `:` is valid in local
  repository ids and workflow names, so it would need new refusals of local
  names that are valid today.
- **KTD2. Prefix rule.** The prefix must match `[a-z0-9][a-z0-9-]*`, with a
  maximum of 32 characters. It is unique in the registration file. It is
  also valid as an automation-name part, a directory name and a component
  path part.
- **KTD3. Storage under the catalog root, swapped by a symbolic link.**
  The layout is:
  - `{catalog}/sets/<prefix>`: a relative symbolic link to
    `{catalog}/sets/.generations/<prefix>/<generation>/`.
  - A generation holds `workflows/`, `automations/`, `queues/`,
    `repositories/`, `components/` and `set.json`. The `set.json` file
    holds the name, description, URL, ref, commit and fetch time.
  - An update builds a new generation, makes a new link with a temporary
    name, and renames it over `sets/<prefix>` (`rename(2)` is atomic).
    - The current generation and the previous generation are kept, so a file
    that is already open stays readable. Older generations are deleted.
  - A reader that reads several files of one set in one load (the
    automation catalog) resolves `sets/<prefix>` once (`readlink`) and reads
    every file of that set from the resolved generation. So one load never
    mixes two generations.
  - On Kubernetes the catalog root is on the server PVC. The init script
    empties only `automations/` and `queues/`, so the copies survive a
    restart (AE6). U9 adds a manifest test for this.
    - The local controller and `narsor-cli image build` see the same folder
    in local mode when `controller.local.catalog` is not set, because they
    read the same catalog (U8). The catalog root must be writable by the
    server when sets are registered.
- **KTD4. Registration file `{catalog}/catalog-sets.yaml`.** It has a list
  `sets` of `{prefix, url, ref?, file, secret?}` entries and
  `deny_unknown_fields`. The init script copies any key it does not know to
  the catalog root, so on Kubernetes the file is the ConfigMap key
  `catalog-sets.yaml` and the init script needs no change (R8). A problem in
  the registration file is shown in the set list. The copies of all sets
  stay in use. When the file has any problem (it cannot be read, or one
  entry is bad), no set is removed in that pass. An entry with a problem
  keeps its copy, and only its sync is skipped. So a typo never removes
  working items (R12).
- **KTD5. The set file has a version.** `version: 1` is optional and is the
  default. Other values are refused with a problem. This lets a later
  format refuse older servers clearly. It costs one field (origin deferred
  question: schema version).
- **KTD6. The fetch is a shallow fetch at the ref, behind a trait.** The
  trait is `SetFetcher`. The real fetcher (`GitSetFetcher`, narsor-exec)
  works like this:
  1. It runs `git init` in a temporary folder.
  2. It runs `git fetch --depth 1 origin <ref|HEAD>`. This works for a
     branch, a tag and a full commit id.
  3. It checks out `FETCH_HEAD`.
  4. It returns the commit.

  Other rules of the fetcher:
  - It uses `GitAccess::PinnedOnly` (no user git configuration, `https`
    only, no redirects) and the existing remote policy
    (`check_https_remote`, internal addresses refused).
  - It removes credentials from every message (`without_credentials`,
    `redact_credentials`).
  - A secret reaches git only through the existing one-shot credential
    helper on a file path. It is never an argument or an environment
    variable.
    - Each git command has a time limit (120 s, the same kind of bounded run
    as `GitBranchLister`).
  - While the fetch runs, the size of the temporary folder is checked every
    second. Above 100 MiB the fetch is stopped and recorded as a set
    problem. This protects the server volume before the copy limits (U3)
    apply.
  - A fetch of a full commit id needs a git host that allows a fetch of a
    reachable commit (protocol v2; GitHub and GitLab do). A host that
    refuses it gives a set problem that tells the owner to use a branch or
    a tag.

  The same fetch at every update gives R11 directly: a branch moves, and a
  tag or a commit does not.
- **KTD7. Secrets come from the server's secrets directory.** The secret
  of a set is the file `{server.observer.secrets_dir}/<secret>`. This is
  the only secret store the server can read today. On Kubernetes it is
  filled from the `narsor-observer-secrets` Secret at Pod start. The server
  reads the setting even when the observer worker is off. A missing file,
  or a secret named without a configured directory, is a problem of that
  set, and the update is not tried (R12, R14). Rejected: a new store and a
  new Secret mount. That adds Kubernetes plumbing for one token. The
  automation scope rule ("a script gets only the secrets its automation
  declares") is not changed.
  **Secret boundary.** A set automation that declares a secret with the
  same name as the `secret` of any registration is a problem of that
  automation, and it does not run. So a set cannot read the token that
  fetches another set. A set repository's `git_credential` is a task
  secret (the controller's store), not a file of this directory. The
  remaining trust (a set can declare any other automation secret) is the
  origin's trust assumption. U9 documents it.
- **KTD8. Schedule: 24 h after a success, 1 h after a failure, at once
  when due at start.** A set is due when one of these is true:
  - it has no copy;
  - its registration (URL, ref, file, secret) changed since the last
    attempt;
  - the next-attempt time has passed;
  - the owner asked for an update.

  The server loop checks every 60 s. Its first check is at start, which
  gives R9 "at start". A failure retries after 1 h, so a short network
  problem does not leave a set a day old. This retry is a plan decision
  beyond R9's daily schedule. The time is not configurable in
  v1. The next-attempt time is reset on every path that ends an attempt:
  success, failure and a panic caught at the loop (learning: observer round
  timestamps).

  A sleeping instance (D93: the gateway scales the server to 0) runs no
  loop. Its sets update when it wakes. The next attempt is not a wake
  timer, so a daily update does not wake an instance. While a sync runs,
  the sleep verdict reports `busy`, so the gateway does not stop the Pod
  during a fetch.
- **KTD9. A separate server loop, not the 5 s periodic pass.** A fetch
  can take minutes, and `run_periodic_pass` runs admission. The loop is
  one tokio task in `narsor-server/src/runtime.rs`. It runs the blocking
  work in `spawn_blocking`, wakes on a `Notify` for "update now", and does
  one sync at a time. The logic is a plain function that takes a clock
  (`now`), so tests call it directly.
- **KTD10. "Update now" does not wait for the update.**
  `POST /control/v1/catalog-sets/update` (body `{prefix?}`,
  `deny_unknown_fields`) records a request for the sets, wakes the loop and
  returns `202` with the set list, which shows `requested` and `updating`.
  Requests are in memory, each with a sequence number. An attempt clears
  only the requests made before it started. A request made during a
  running attempt makes the set due again, so the owner always gets a
  fetch that started after the request. A server restart drops open
  requests. The first pass at start syncs due sets anyway. The CLI polls the
  list until no requested set is updating (the default is to wait, with a
  time limit; `--no-wait` returns at once). This avoids HTTP and gateway
  time limits on a long fetch. Both routes are behind the existing owner
  gate (`require_owner`). The gate on the update route gives R16. The gate
  on the list route is a plan decision: all `/control/v1` routes are
  owner-only.
- **KTD11. A failure in a set is a problem of that set, and a failure in
  an item is a problem of that item.** Problems of the set file or the
  fetch keep the previous generation (R3, R12) and go to the set's status:
  - YAML that cannot be read, an unknown key or type, a path that is not
    there or is outside the repository;
  - a file listed where a folder is needed, or the other way around;
  - a symbolic link in a copied path, two items with the same name;
  - the time limit or the size limit is passed.

  An item whose contents are broken (a workflow that is not valid, a queue
  that names a missing automation) is copied. It shows in the existing
  views as the same problem as a broken local item. One bad item does not
  block the set (learning: shared-directory listings skip one bad file).
  This also answers the origin question about where item problems are
  shown: in the existing views, with the qualified name. The set list shows
  set-level problems only.
- **KTD12. In-set resolution first (R6).** Two kinds of references are
  resolved in the set first:
  - A plain automation name in a set queue resolves to the set's
    automation when the set lists it, and to the local one otherwise
    (AE5). A qualified name with another prefix in a set queue is a
    problem ("no dependencies between sets").
  - A plain `watch.queue` in a set workflow is qualified with the set's
    prefix when the set lists that queue. This happens when the definition
    is loaded from the set, before it is sealed. So the sealed definition
    names `team/review`.

    - A plain workflow name or repository id in a task that a set automation
    creates (`POST /observer/v1/runs/{run}/tasks`) resolves in the run's
    set first, then locally. The server knows the run's automation from the
    run id. So one set registered under two prefixes needs no change in
    its scripts (R5, R6).

  Local items name set items by the qualified name. A plain name with no
  match in the set resolves locally.

  *Amended 2026-12-19, decided by the owner after implementation:* the
  rule is the same for every reference (a queue's automation,
  `watch.queue`, a workflow's repositories, a task's workflow and
  repositories), with three lookups (`Lookup`):
  - In a set: plain names only. The instance owner chooses the prefix at
    registration, so the set author cannot know it; any qualified name,
    the set's own prefix included, is refused. A plain name is the set's
    item, else the local one.
  - In the local catalogue (local items, a run of a local automation): a
    plain name is a local item only; a set item needs its qualified name.
  - In a request of a person or a client: a plain name is the local item,
    else the item of the one set that has it; two or more sets make it
    ambiguous and it is refused with their qualified names.

  One function holds the rule:
  `narsor_shared::qualified_name::resolve_reference`.
- **KTD13. Qualified names in the observer model and in state paths.**
  - `AutomationKey`, `QueueEntry` and `RunId` accept a qualified name. The
    rule is: an optional valid prefix, `/`, and a plain name that passes
    the existing rule. Each part has its own length limit.
  - `RunId` keeps its form `{queue}~{automation}~{seq}`. `~` stays the
    separator, because no part can hold `~`. On the wire the run id is
    percent-encoded as one path segment (KTD14). This is the only change to
    the worker contract.
  - A state path segment made from a queue or automation name goes through
    one pair of functions in `crates/narsor-store/src/paths.rs`:
    `encode_segment` maps `/` to `+` and `decode_segment` maps it back.
    This is injective, because names and prefixes cannot hold `+` or `/`.
    `~` is not used, because it is the run-id separator. Every reader that
    builds a name from a folder name (`ObserverStore::pair_dirs` and the
    others) decodes it first.
- **KTD14. Qualified names in HTTP paths are percent-encoded.**
  `ApiClient::path_segment` accepts exactly one `/` between a valid prefix
  and a plain name, and sends it as `%2F`. Every client call that puts a
  repository id, a queue name or a run id in a path goes through it
  (`control_repository_branches` and `control_remove_repository` do not do
  this today). Axum matches the route on the raw path and decodes the
  parameter. The web UI already uses `encodeURIComponent`. The gateway
  does not decode or normalize the path (`crates/narsor-gateway/src/route.rs`),
  so `%2F` passes. U6 tests the server router.
- **KTD15. Repositories from a set are read-only.** `add`, `update` and
  `remove` on a qualified name are refused with a message that names the
  set. The checkout folder of an unnamed task repository from a set is the
  plain part (`api` for `team/api`). If it clashes with another repository
  of the same task, the existing duplicate-name refusal applies.
  `GitIdentity.repository` keeps the qualified name.
- **KTD16. Set components are named by a new script form in
  `runtime.yaml`:** `install: { set: team/glab/install.sh }`. That is the
  qualified component name followed by a file in the component's folder.
  `ScriptSource` gets a `Set` variant. `seal` resolves the file under
  `{catalog}/sets/<prefix>/components/<name>/` and refuses a path that
  leaves that folder (canonicalized, also through a symbolic link). Names,
  secrets and `home` stay in the local `runtime.yaml`, so the owner keeps
  control of secret delivery. A reader without a sets folder (the
  Kubernetes controller's flat ConfigMap mount, or a local controller with
  its own `controller.local.catalog`) refuses the form with a problem that
  names the missing sets folder.
  `TaskImageConfig::fingerprint` hashes the script source as written, not
  the script text, on purpose (the Kubernetes control plane has no script
  files). This stays the same for `Set` sources. So a set update that
  changes `install.sh` does not by itself rebuild a built image. This is
  the same as a changed local script file today: the owner changes the
  component's `version` script output or builds again. U9 documents it.

---

## High-Level Technical Design

> This illustrates the intended approach and is directional guidance for
> review, not implementation specification. The implementing agent should
> treat it as context, not code to reproduce.

```mermaid
flowchart TD
    reg["catalog-sets.yaml<br/>(local catalog / ConfigMap key)"] --> loop
    now(["POST /control/v1/catalog-sets/update"]) -- "Notify" --> loop
    tick(["60 s tick, first at start"]) --> loop
    loop["server sync loop<br/>one sync at a time"] --> due{"set due?"}
    due -- no --> idle([wait])
    due -- yes --> fetch["SetFetcher: shallow fetch at ref<br/>into a temp folder"]
    fetch -- error --> prob["status: problem,<br/>next try in 1 h,<br/>previous generation stays"]
    fetch --> parse["read and check the set file"]
    parse -- problem --> prob
    parse --> copy["copy listed items into<br/>sets/.generations/prefix/gen/"]
    copy -- problem --> prob
    copy --> swap["rename new link over sets/prefix"]
    swap --> gc["keep current and previous,<br/>delete older generations"]
    gc --> ok["status: commit, time,<br/>next try in 24 h"]
    unreg["prefix no longer registered"] --> rm["remove link and generations"]
```

Reading a qualified name (all readers):

```text
resolve(kind, "team/review"):
  (prefix, plain) = split at first '/'
  check prefix rule and the kind's plain-name rule, else "not found"
  file = {catalog}/sets/{prefix}/{kind_dir}/{plain}[.yaml]
  read file as a local item of that kind would be read
```

---

## Output Structure

```text
crates/narsor-model/src/domain/catalog_set.rs     # set file, registration, prefix and qualified names
crates/narsor-exec/src/catalog_sets/mod.rs        # public surface
crates/narsor-exec/src/catalog_sets/store.rs      # generations, swap, listing, cleanup
crates/narsor-exec/src/catalog_sets/fetch.rs      # SetFetcher trait, GitSetFetcher
crates/narsor-exec/src/catalog_sets/sync.rs       # due rule, one sync, status files
crates/narsor-protocol/src/controller/catalog_set.rs
crates/narsor-server/src/catalog_sets.rs          # loop and Notify
src/cli/catalog_set.rs, src/cli/catalog_set_text.rs
crates/narsor-web/ui/js/ui/sets.js
tests/integration/catalog_sets.rs, tests/integration/cli_catalog_set.rs
```

---

## Implementation Units

```mermaid
flowchart LR
    U1 --> U2 --> U3 --> U6 --> U7
    U1 --> U4
    U1 --> U5
    U2 --> U4
    U2 --> U5
    U2 --> U8
    U4 & U5 & U6 & U7 & U8 --> U9
```

### U1. Set file, registration file and qualified names

**Goal:** These are the domain types and rules that every other unit uses.

**Requirements:** R1, R2, R4, R5, R7; KTD1, KTD2, KTD4, KTD5.

**Dependencies:** none.

**Files:**
- `crates/narsor-model/src/domain/catalog_set.rs` (new):
  - `SetFile` with `version`, `name`, `description`, `workflows`,
    `automations`, `queues`, `repositories` and `components`, all lists of
    relative paths, with `deny_unknown_fields`.
  - `Registrations`, which holds `RegisteredSet { prefix, url, ref, file,
    secret }`.
  - `set_prefix_problem`, `split_qualified`, `is_relative_inside` (reuse or
    share the rule in `runtime_catalog.rs`).
  - Item-name derivation: the file stem for workflows, queues and
    repositories; the folder name for automations and components.
- `crates/narsor-model/src/domain/mod.rs` (export)
- `crates/narsor-shared/src/catalog_paths.rs`: `sets_dir()`,
  `catalog_sets_file()`, constants `SETS_DIR`, `CATALOG_SETS_FILE`.
- Tests: unit tests in `catalog_set.rs`.

**Approach:** These are pure parsing and checking functions. They return a
list of problems, not the first error, so the status can name all of them.
The registration check covers: duplicate prefixes, a prefix that breaks the
rule, a blank URL or file, and a secret name that breaks the observer
secret-name rule. The URL policy itself is checked at fetch time (U3), so
the file can still be read when a URL is refused.

**Patterns to follow:** `crates/narsor-model/src/domain/runtime_catalog.rs`
(`problems()`, `is_relative_inside`) and
`crates/narsor-model/src/domain/observer_name.rs`.

**Test scenarios:**
- A full set file with all five types reads, and gives item names `review`
  (from `workflows/review.yaml`) and `ci-green` (from
  `automations/ci-green`).
- An unknown top-level key (`profiles:`) is a problem that names the key
  (R3, scope: profiles not in a set).
- `version: 2` is refused. A missing version reads as 1.
- These paths are each a problem: `../x.yaml`, `/abs`, `a//b`, `a\b` and an
  empty string (R2).
- Two entries with the same item name in one type are a problem.
- Registration: two entries with prefix `team`, the prefix `Team`, the
  prefix `-x` and a 33-character prefix are each a problem. A valid file
  with no `ref` and no `secret` reads.
- `split_qualified("team/review")` gives `("team", "review")`. Each of
  `"review"`, `"team/"`, `"/review"` and `"a/b/c"` gives no qualified name.

**Verification:** The model crate tests pass. Nothing calls the new rules
yet.

---

### U2. Set store: generations, atomic swap, listing and cleanup

**Goal:** Write a new generation of a set and swap it in atomically. List
the current sets and remove sets that are no longer registered.

**Requirements:** R10, R12, R13, AE2, AE6; KTD3.

**Dependencies:** U1.

**Files:**
- `crates/narsor-exec/src/catalog_sets/store.rs` (new):
  - `SetStore::new(catalog_root)`;
  - `begin(prefix)`, which returns a staging generation folder;
  - `commit(staging, meta)`, which writes `set.json`, makes the link and
    renames it;
  - `current(prefix)`, which returns the `set.json` metadata;
  - `prefixes()`;
  - `remove(prefix)`;
  - `prune(prefix)`, which keeps the current and the previous generation.
- `crates/narsor-exec/src/catalog_sets/mod.rs` (new) and
  `crates/narsor-exec/src/lib.rs`
- Tests: unit tests in `store.rs`.

**Approach:**
- Generation names are `<commit12>-<unix-nanos>`. The link target is
  relative (`.generations/<prefix>/<gen>`), so the store still works when
  the catalog root is moved or mounted at another path.
- `set.json` is written with the existing atomic write (`narsor-store`
  `write_atomic`) before the swap.
- The temporary link is named `.staging-<prefix>-<nanos>`. Entries whose
  names start with `.` are skipped by `prefixes()`. A
  `sets/<prefix>` that is not a link is left alone and reported. Narsor
  never deletes a folder it did not make.
- A staging generation or a temporary fetch folder that a stopped run left
  behind (for example after the Pod was killed) is deleted by `prune` and
  at the start of the loop.
- Narsor runs on Linux and macOS, so a symbolic link is always available.

**Patterns to follow:** `crates/narsor-store/src/atomic.rs`.

**Test scenarios:**
- A commit of generation A, then of generation B: `sets/team/workflows/x.yaml`
  shows B's content, and the file path is the same before and after.
- A file opened from A before the swap can still be read after the swap
  (the previous generation is kept). After a third commit, A's folder is
  gone.
- A begun but never committed generation leaves the current copy unchanged
  and is removed by `prune` (AE2: a failed update keeps the previous copy).
- `remove("team")` removes the link and all generations. A plain folder at
  `sets/other` is not removed.
- `prefixes()` lists `team` and skips `.generations` and temporary links.

**Verification:** The store tests pass on a temporary root.

---

### U3. Fetch, copy, status and the due rule

**Goal:** One sync of one set, from fetch to swap, with its status. Also
the rule that decides which sets are due.

**Requirements:** R3, R9–R14, AE2, AE4; KTD6, KTD7, KTD8, KTD11.

**Dependencies:** U1, U2.

**Files:**
- `crates/narsor-exec/src/catalog_sets/fetch.rs` (new):
  - `SetFetcher` trait: `fetch(url, ref, credential_file, target) ->
    commit`.
  - `GitSetFetcher`, built on `restrict_git_access`, the credential-helper
    code of `crates/narsor-exec/src/workspace/provisioner.rs` and a bounded
    run like `crates/narsor-exec/src/registry/branches.rs`
    (`run_with_limit`).
  - A remote policy parameter: `https` only in production. A test-only
    constructor allows a local path remote.
- `crates/narsor-exec/src/catalog_sets/sync.rs` (new):
  - `SetSync { store, fetcher, secrets_dir, status_dir }`;
  - `due(registrations, now)`;
  - `sync_one(registration, now)`;
  - `remove_unregistered()`;
    - `SetStatus`, stored as JSON with: the registration fingerprint, the
    last attempt, the last success, the next attempt and problems.
- `crates/narsor-store/src/paths.rs`: `ServerStatePaths::catalog_sets_dir()`
  (status files; `{state}/narsor-server/catalog-sets/<prefix>.json`).
- Tests: `tests/integration/catalog_sets.rs` (new, with a `mod` line in
  `tests/integration/main.rs`), unit tests in `sync.rs`.

**Approach:**
- `sync_one` runs these steps:
  1. Resolve the secret file, or record the problem.
  2. Fetch into a temporary folder under the server's state.
  3. Read the set file (U1).
  4. Check each listed path. It must stay inside the checkout after
     canonicalization, be a regular file or a folder as the type needs,
     and have no symbolic link inside a copied folder.
  5. Copy into `store.begin()`.
  6. `store.commit()`, then `store.prune()`.
  7. Write the status.
- Every step that fails records the problem in the status and drops the
  staging folder. The previous generation stays. The temporary folder is
  always removed.
- The copy has limits: 1000 files and 20 MiB for each set. Passing a limit
  is a set problem.
- Problems name the URL without credentials, and name the set file path.
- `due` follows KTD8. The owner requests come from the server (U6) as an
  input of `due`. They are not stored in the status.
- Each fact is in one file. `set.json` (in the generation) has the name,
  description, URL, ref, commit and fetch time of that copy. The status
  file has the attempt times, the next attempt, the registration
  fingerprint and problems. The view takes the commit from `set.json`.
- The status is written with `write_atomic`.
- Each swap writes one structured log line with the prefix, the old and
  the new commit, the trigger (start, schedule or owner request) and the
  time. So the owner can see later which commit ran when.

**Execution note:** Write the `sync_one` tests against a fake fetcher first.
Then add one test of `GitSetFetcher` against a real local bare repository.

**Patterns to follow:**
- `tests/integration/branches.rs` (`git` helper with
  `GIT_CONFIG_GLOBAL=/dev/null`, `bare_repository()`).
- `docs/solutions/conventions/test-network-features-through-trait-seams-not-tcp-servers-2026-10-31.md`.
- `docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md`.

**Test scenarios:**
- Happy path: a fake fetcher writes a set with one workflow and one
  automation folder. After `sync_one`, `sets/team/workflows/review.yaml`
  and `sets/team/automations/ci-green/check.sh` exist. The status has the
  commit, `last_success` and the next attempt 24 h later.
- Covers AE2. After a good sync at commit A, the fetcher returns commit B
  with broken YAML in the set file. The copy still serves A, the status
  shows commit A (from `set.json`) and a problem that names the set file,
  and the next attempt is 1 h later.
- Covers R12. The fetcher fails (access refused) for set `a`, and set `b`
  syncs at the same time. `b` is updated and `a` keeps its copy and gets a
  problem. The URL in the problem has no `user:token@`.
- A listed path that does not exist, a path that leaves the checkout
  through a symbolic link, and a workflow entry that names a folder are
  each a set problem, and the copy stays unchanged.
- Covers R13. A workflow removed from the set file is gone from the copy
  after the sync. A prefix removed from the registrations is removed by
  `remove_unregistered`.
- A registration entry gets a bad secret name after an edit. Its copy
  stays, its sync is skipped, and no set is removed in that pass.
- The registration names secret `team-git` and the secrets directory has no
  such file. The fetcher is not called, and the problem names the secret
  without its value.
- `due`: a set with no copy is due; a set with a status 23 h old is not;
  a set with a status 25 h old is; a set with a changed ref is due at once;
  a set with `requested` is due.
- Covers AE4 (with the real fetcher and a local bare repository). A
  registration with ref tag `v1` gets commit X. After a new commit on the
  default branch and a second sync, the commit is still X. A registration
  with a branch ref gets the new commit.
- With the real fetcher, an `http://` URL and `https://169.254.169.254/x`
  are refused before git runs.
- A fetch whose temporary folder passes the size limit (a low limit in the
  test) is stopped. It is a set problem, and the temporary folder is
  removed.

**Verification:** The integration tests and the unit tests pass. A real
fetch against a local bare repository gives the expected commit.

---

### U4. Qualified workflows and repositories

**Goal:** Tasks can use `team/review` and `team/api`. Local names do not
change.

**Requirements:** R4, R6, R17, AE1; KTD1, KTD12, KTD15.

**Dependencies:** U1, U2.

**Files:**
- `crates/narsor-exec/src/workflows/mod.rs`:
  - `WorkflowResolver::resolve_name` and `list()`;
  - a new `WorkflowOrigin::Set { prefix }`;
  - qualification of `watch.queue` for set workflows, done where the set
    definition is loaded.
- `crates/narsor-exec/src/registry/store.rs`:
  - `RepositoryRegistry::get` and `list` include set entries;
  - writes on a qualified name are refused.
- `crates/narsor-engine/src/launch.rs`:
  - `catalogue_workflow` and `git_repository`;
  - the default checkout name of an unnamed set repository.
- `crates/narsor-model/src/workflow/validator.rs`: `watch.queue` accepts a
  qualified queue name.
- `crates/narsor-protocol/src/controller/workflow.rs`: a new optional
  field `set: Option<String>` on `WorkflowView` (serde default, skipped
  when absent). Set workflows keep `source: catalog`. Older clients ignore
  the field and still read the list, so no update order is needed.
- `crates/narsor-server/src/api/routes/control.rs`: `workflow_view` fills
  `set` for the set origin.
- Tests: `tests/integration/workflows.rs`, `tests/integration/registry.rs`,
  `tests/integration/catalog_sets.rs`.

**Approach:** Split at the first `/` (U1). A qualified name never falls
back to the user folder or the built-ins. The set's workflows are listed
after the local ones, with their qualified names, and they never shadow a
local workflow. For `watch.queue`, the loader reads the set's
`queues/<name>.yaml`. If it exists, the loader rewrites the plain name to
`<prefix>/<name>` before the definition is sealed. A repository's
`git_credential` stays a reference, and a missing value stops the task at
its start, as it does for a local repository (R17).

**Patterns to follow:** The existing `WorkflowOrigin` and shadow handling in
`crates/narsor-exec/src/workflows/mod.rs`, and the `RegistryListing`
failures.

**Test scenarios:**
- Covers AE1. A local `workflows/review.yaml` and a set `team` with
  `workflows/review.yaml` exist, each with a distinct title. Resolving
  `team/review` gives the set's file, and `review` gives the local one.
- `team/missing` and `nope/review` (no such set) are "not found".
  `team/../x` is "not found" and does not read a file.
- `list()` contains `review` (catalog origin) and `team/review` (set origin
  `team`).
- A set workflow with `watch.queue: review`, in a set that lists
  `queues/review.yaml`, is sealed with `team/review`. With no such set
  queue, it stays `review` (local).
- `RepositoryRegistry::get("team/api")` gives the set entry, with
  `default_branch` from the file. `add` or `remove` of `team/api` is
  refused with a message that names set `team`.
- A task created with repository `team/api` and no name checks out into
  `api`, and its git identity names `team/api`.
- A set repository with `git_credential: missing-token` is listed like a
  local one with the same field, and the same start problem applies (R17).

**Verification:** The workflow, registry and launch tests pass. The existing
tests for local names pass unchanged.

---

### U5. Qualified automations and queues

**Goal:** The automation catalog loads set automations and queues under
qualified names. In-set references resolve first, and the runtime state of
qualified pairs is stored safely.

**Requirements:** R4, R6, R13, R17, AE3, AE5; KTD11, KTD12, KTD13.

**Dependencies:** U1, U2.

**Files:**
- `crates/narsor-engine/src/automations/catalog.rs`:
  - `load()` also reads each `sets/<prefix>/`;
  - `script()` for qualified names;
  - problem files as paths relative to the catalog root
    (`sets/<prefix>/queues/<n>.yaml`).
- `crates/narsor-engine/src/controller_protocol/service/observers/queues.rs`:
  `problem_names_queue` and `problem_names_automation` understand set
  paths.
- `crates/narsor-store/src/paths.rs`: one encoding function for queue and
  automation path segments, used by `automation_state_dir` and every other
  path made from these names.
- `crates/narsor-model/src/domain/observer_name.rs`: the qualified-name
  rule (KTD13). Local file names stay plain.
- `crates/narsor-engine/src/observers/model.rs` (`AutomationKey`,
  `QueueEntry`, `RunId`), `crates/narsor-engine/src/observers/store.rs`
  (`pair_dirs` decodes folder names), and
  `crates/narsor-engine/src/controller_protocol/service/observers/schedule.rs`
  and `hooks.rs` where they build keys.
- `crates/narsor-model/src/workflow/validator.rs`: `watch.queue` uses the
  qualified rule.
- The run-task route (`observer_http.rs` and its service): resolve plain
  workflow and repository names in the run's set first (KTD12).
- `crates/narsor-engine/src/automations/catalog.rs`: a set automation that
  declares a registration's fetch secret is a problem (KTD7).
- `crates/narsor-api-client/src/api/client.rs`: the run id goes through
  `path_segment` in the worker result, run tasks and decide calls.
- Tests: unit tests in `catalog.rs` and `model.rs`,
  `tests/integration/automations_catalog.rs`,
  `tests/integration/catalog_sets.rs`.

**Approach:**
- Set queues resolve plain automation names in the set first, then in the
  local catalog. A qualified name with another prefix is a problem. A local
  queue may name `team/ci-green`.
- A removed set automation simply is not in the next load. The queue's
  existing "incomplete" problem then applies (AE3).
- The worker input names the qualified automation. A task that a set
  automation creates resolves plain names in the set first (KTD12).
- Find the path segments from these names (paths, entries, any other place)
  in the implementation with a search, and send every one through the
  encoding function.

**Patterns to follow:** The `Root` helper in the unit tests of `catalog.rs`,
and `docs/solutions/logic-errors/gate-queue-entries-outlive-runner-problems-and-bad-files-2026-11-18.md`.

**Test scenarios:**
- Covers AE5. A local automation `ci-green` exists, and a set `team` has
  `ci-green` and a queue `review` that names `ci-green`. The loaded queue
  `team/review` uses `team/ci-green`.
- A set queue that names `other/x` gets a problem, and the queue is
  incomplete.
- A local queue that names `team/ci-green` loads when the set has that
  automation.
- Covers AE3. After `ci-green` is removed from the set, `team/review` shows
  the incomplete problem, and other queues still load.
- A set queue file with broken YAML is a problem that shows on queue
  `team/review` in the queue view, and the local queues still load.
- The state folders of queue `team/q` with automation `a`, and of queue
  `team` with automation `q`, are different folders.
- `script("team/ci-green", check)` reads the set's `check.sh`.
- `AutomationKey::new("team/review", "team/ci-green")` is valid, and its
  record is found by `pair_dirs` after a write. `RunId` of that pair
  formats and parses back to the same value.
- A claimed run of (`team/review`, `team/ci-green`) posts its result, and
  creates a task with workflow `review` through
  `/observer/v1/runs/{run}/tasks`. The task uses `team/review` when the set
  has it, and the local `review` when it does not.
- A set automation that declares secret `team-git`, which is the fetch
  secret of a registration, is a problem and is not run.
- A load during a swap reads all files of one set from one generation.

**Verification:** The catalog and queue view tests pass, and the existing
observer tests pass unchanged.

---

### U6. Server loop, protocol types and the API

**Goal:** The server keeps the sets up to date and offers the list and
"update now" to the owner.

**Requirements:** R9, R15, R16; KTD8, KTD9, KTD10, KTD14.

**Dependencies:** U3.

**Files:**
- `crates/narsor-protocol/src/controller/catalog_set.rs` (new):
  - `CatalogSetView` with: prefix, name, description, URL without
    credentials, ref, commit, `updated_at`, `last_attempt_at`,
    `next_attempt_at`, `requested`, `updating` and `problems`;
  - `CatalogSetListResponse { sets, problems }` (registration problems);
  - `CatalogSetUpdateRequest { prefix: Option<String> }` with
    `deny_unknown_fields`.
- `crates/narsor-server/src/catalog_sets.rs` (new): the loop, `Notify`, the
  sync mutex and the in-memory `updating` set.
- `crates/narsor-server/src/runtime.rs`: start the loop next to the
  scheduler.
- `crates/narsor-server/src/api/routes/control.rs` and
  `crates/narsor-server/src/api.rs`:
  - `GET /control/v1/catalog-sets` and
    `POST /control/v1/catalog-sets/update`;
  - an `ApiServices` seam for the sync handle.
- `crates/narsor-api-client/src/api/client.rs`:
  - `catalog_sets()` and `update_catalog_sets(prefix)`;
    - `path_segment` encodes a qualified name (KTD14), and
    `control_repository_branches` and `control_remove_repository` use it.
- The server's sleep verdict (`sleep.rs` or where it is made): `busy`
  while a sync runs (KTD8).
- `crates/narsor-shared/src/config/resolve.rs`: read
  `server.observer.secrets_dir` without the observer worker being on.
- Tests: `tests/integration/catalog_sets.rs` (routes with tower `oneshot`),
  and unit tests for `path_segment`.

**Approach:**
- The loop body is one `run_catalog_sets_pass(now)` call. It reads the
  registrations, removes unregistered sets, syncs the due sets in turn and
  records panics as problems. Tests call it directly.
- `updating` is in memory only. A server restart clears it, and the
  persisted `requested` flag makes the set due again.
- Responses never contain a server path. Text goes through
  `without_unsafe_chars`.
- Any status enum gets `#[serde(other)] Unrecognized`.

**Patterns to follow:**
- The queue view chain (`ObserverQueueListResponse`,
  `observers/queues.rs`, `observer_http.rs`, `ApiClient::observer_queues`).
- `spawn_periodic_admission` in `crates/narsor-server/src/runtime.rs`.

**Test scenarios:**
- `POST …/update` without the owner token is refused, and no sync is
  requested (R16). `GET /control/v1/catalog-sets` without it gets
  `401`/`403` (KTD10).
- `POST …/update` with `{"prefix":"team"}` returns `202`. The set shows
  `requested: true`, and a pass then syncs it (fake fetcher).
- A request made while an attempt of the same set runs makes the set due
  again after that attempt.
- While a sync runs, the sleep verdict is `busy`.
- `POST …/update` with an unknown prefix gets `404` with a message that
  names the prefix. An unknown body field gets `400`.
- The list shows a set with commit, `updated_at` and a problem. The URL in
  the response has no credentials.
- A broken `catalog-sets.yaml` gives the list's `problems`, and the sets
  with copies still show.
- A pass at "start" (no status for the set) syncs a registered set. A
  second pass at the same time does not fetch again.
- `path_segment("team/api")` gives `team%2Fapi`. `path_segment("a/b/c")`
  and `path_segment("team/../x")` are refused. A request
  `GET /control/v1/repositories/team%2Fapi/branches` reaches
  `get_repository_branches` with id `team/api`.

**Verification:** The route tests pass. A manual run of `narsor-server`
with a registered public set fetches it at start.

---

### U7. CLI and web UI

**Goal:** The owner sees the sets and starts an update from
`narsor-cli` and from the web UI.

**Requirements:** R15, R16; KTD10.

**Dependencies:** U6.

**Files:**
- `src/cli/mod.rs`: a new top-level `CatalogSet { list | update }` command.
- `src/cli/catalog_set.rs` (new): the command, through a small API trait,
  like `src/cli/queue.rs`.
- `src/cli/catalog_set_text.rs` (new): pure text output.
- `crates/narsor-web/ui/js/api.js`, `crates/narsor-web/ui/js/ui/sets.js`
  (new), `crates/narsor-web/ui/js/ui/app.js`,
  `crates/narsor-web/ui/js/store.js`: the page, the hash route, and the
  "Update now" button for all sets and for one set.
- Tests:
  - `tests/integration/cli_catalog_set.rs` (new; `mod` line in
    `tests/integration/main.rs`);
  - `crates/narsor-web/ui-tests/sets.test.mjs` (new);
  - add the new texts to the English sweep tests
    (`tests/integration/*_english_sweep.rs`).

**Approach:**
- `list` prints one block per set: prefix, name, description, URL and ref,
  commit (12 characters), the last update and problems. With `--json` it
  prints the response.
- `update [<prefix>]` waits by polling the list every 2 s until no
  requested set is `updating` (time limit 10 min). It then prints the
  result. It exits non-zero when a requested set has a problem from an
  attempt that started after the request (`last_attempt_at` later than the
  request time), so an old problem does not count.
  `--no-wait` returns at once.
- The web page uses the same data and polls while a set is updating.

**Patterns to follow:** `src/cli/queue.rs`, `src/cli/queue_text.rs`,
`crates/narsor-web/ui/js/ui/queues.js` and
`crates/narsor-web/ui-tests/queues.test.mjs`.

**Test scenarios:**
- The text of a set with a problem names the prefix, the commit and the
  problem. A set never fetched shows "never updated".
- `update team` with a fake API that answers `updating` twice and then
  done prints the new commit and exits 0. With a problem, it exits
  non-zero.
- `--json` prints the response unchanged.
- Web: the page lists two sets. The button for `team` posts
  `{"prefix":"team"}`. A set with problems shows them.

**Verification:** The CLI and web tests pass. `node --test` passes for
the UI tests.

---

### U8. Set components in `runtime.yaml`

**Goal:** A local `runtime.yaml` uses a component script from a set by its
qualified name.

**Requirements:** R1 (components), R6; KTD16.

**Dependencies:** U1, U2.

**Files:**
- `crates/narsor-model/src/domain/runtime_catalog.rs`:
  - `ScriptSource::Set { set }` and its problem check;
  - `seal` takes the script roots: the runtime folder and an optional
    sets folder.
- `crates/narsor-controller-runtime/src/environment/assemble.rs` and
  `crates/narsor-controller-runtime/src/environment/catalog.rs`: pass the
  sets folder for the tree layout and none for the flat layout.
- `src/cli/commands/image_build.rs` and `src/cli/init.rs`: pass
  `{catalog}/sets`.
- Tests: unit tests in `runtime_catalog.rs`, plus
  `tests/integration/catalog_sets.rs`.

**Approach:**
- `{ set: "team/glab/install.sh" }` splits into the prefix `team`, the
  component `glab` and the file `install.sh` (relative, checked with
  `is_relative_inside`). The file is read from
  `{sets}/team/components/glab/install.sh`. After canonicalization it must
  stay inside `{sets}/team/components/glab/`.
- The fingerprint takes the script source as written, as it does for a
  path today (KTD16).
- On Kubernetes, `image build` runs on a machine whose catalog has the
  sets. This is the local mode, or a workstation that runs its own server
  with the same registrations. The docs say this (U9).

**Test scenarios:**
- A `runtime.yaml` with `install: { set: team/glab/install.sh }` and a set
  copy with that file seals with the file's text.
- `{ set: team/glab/../x }` and `{ set: glab/install.sh }` (no component
  part) are problems at parse time.
- A file that is a symbolic link out of the component folder is refused.
- The flat layout (no sets folder) gives a problem that names the missing
  sets folder.
- The fingerprint of `{ set: team/glab/install.sh }` does not change when
  the file text changes (documented behavior, KTD16).

**Verification:** The runtime catalog tests pass, and the existing seal and
fingerprint tests pass unchanged.

---

### U9. Documentation, decision record and deploy check

**Goal:** Users, operators and developers can find and use the feature, and
the Kubernetes behavior stays guarded.

**Requirements:** R8, all (documentation); AE6.

**Dependencies:** U4–U8.

**Files:**
- `docs/user/catalogue.md`:
  - a new section "Catalog sets" (set file, registration, names, update,
    secrets, trust);
  - a "What is where" row;
  - the ConfigMap table row `catalog-sets.yaml`;
  - the "Who reads what" note.
- `docs/user/automations.md` (qualified names, in-set resolution, the
  prefix in the worker input), `docs/user/workflows.md` (`team/review`,
  `watch.queue`), `docs/user/cli.md`, `docs/user/web.md`.
- `docs/dev/architecture.md`: decision **D100**, catalog sets.
- `docs/dev/domain-model.md` (layout), `docs/dev/components.md`,
  `docs/dev/workflow-schema.md` (`watch.queue`).
- `docs/operations/updates.md` (update order: the server first, then the
  observer worker and the clients, because run ids can now hold `/`) and
  `docs/operations/instance-chart.md` (the registration key and the
  secrets directory).
- `deploy/helm/narsor-instance/files/catalog-init.sh` (comment only: `sets/`
  and `catalog-sets.yaml`).
- `tests/integration/deploy_manifests.rs`: the init script never removes
  `sets`.
- `examples/catalog/` (an example `catalog-sets.yaml` with comments, not
  registered by default).

**Approach:** Follow `docs/dev/writing-docs.md`: one place per topic
(`catalogue.md` owns sets, the others link there), tables and a diagram, and
the trust statement from the origin's assumptions, the secret boundary
(KTD7), the fingerprint behavior of set components (KTD16), the update of a
sleeping instance at wake (KTD8), and that a registration change on
Kubernetes takes effect at the next Pod start, as other ConfigMap edits do.
Write in English.

**Test scenarios:**
- The deploy test: the `rm -rf` lines of `catalog-init.sh` do not name
  `sets` or the catalog root (AE6).
- `docs_links` passes.

**Verification:** `cargo test --workspace` passes, including `docs_links`
and `deploy_manifests`.

---

## System-Wide Impact

| Surface | Impact |
| --- | --- |
| Server | New loop, new routes, git runs on the server with network access to the git host. |
| Kubernetes | Copies on the PVC under `catalog/sets/`. Registration through a ConfigMap key. The git secret goes in `narsor-observer-secrets`. The server image already has git. |
| Controller (local) | Reads set components through `runtime.yaml` (U8). The Kubernetes controller is not changed. |
| Observer worker | Runs set automations by their qualified name. Run ids can hold `/` and are percent-encoded in paths (KTD13). Update the server first, then the worker. |
| Clients (CLI, TUI, web) | New routes and an optional `set` field on `WorkflowView`. Older clients still read the lists. The TUI shows set workflows and queues by name, with no set page. |
| Sleep (D93) | A running sync reports `busy`. A sleeping instance updates its sets when it wakes. |
| Sealed definitions | A task that uses a set workflow seals the copy's content. Later updates do not change the task (D48). |

---

## Risks

| Risk | Mitigation |
| --- | --- |
| Anyone who can push to the tracked ref changes the instance's agents and automations (trust). | Document it as in the origin. Recommend a pinned tag or commit. Refuse non-`https` URLs and internal addresses. Use no user git configuration (KTD6). |
| A reader reads during the swap. | Symbolic-link rename, and the previous generation is kept (KTD3). |
| A large or slow repository blocks the server. | Shallow fetch, 120 s per git command, 1000 files and 20 MiB, a separate loop (KTD6, KTD9). |
| `%2F` is decoded or refused by a proxy in front of the server. | U6 test through the router. Documented for gateways. |
| A missed path segment made from a queue name nests folders. | One encode and decode pair and a search in U5. The collision test and the `pair_dirs` test. |
| A set reads the token that fetches another set. | Refused by the secret boundary (KTD7). |
| A large repository fills the server volume during the fetch. | Size check during the fetch (KTD6). |
| Set components do not reach `image build` on a Kubernetes instance. | Documented limit (U8, U9). Fetching components to the client is deferred. |

---

## Scope Boundaries

Carried from the origin:
- No publish command. Profiles are not in a set. Sets do not bring
  `runtime.yaml` or `task_image`. There is no approval step, no dependency
  between sets and no version range. Set contents are never in the
  ConfigMap.

### Deferred to Follow-Up Work

- A TUI page for the sets. The CLI and the web UI cover R15.
- Fetching set components to a client that does not share the server's
  catalog (`image build` against a Kubernetes instance).
- A configurable update time or interval.
- SSH remotes for sets.

---

## Deferred Implementation Notes

- The exact place in `crates/narsor-exec/src/workflows/mod.rs` or
  `launch.rs` where a set definition is parsed, for the `watch.queue`
  rewrite.
- The full list of state paths made from queue or automation names (U5).
- The exact place of the sleep verdict to extend (U6).
