---
title: Repository git credential for the task's own git - Plan
type: feat
date: 2026-12-23
topic: repository-credential-for-task-git
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Repository git credential for the task's own git - Plan

## Goal Capsule

- **Objective:** An agent in a task can fetch and push its workspace repositories with the credential the repository already declares, with no second declaration of the same token and no protection that the workflow then has to bypass.
- **Means:** Each clone's local git configuration holds a host-scoped credential helper (token, user name and password) or an `ssh` command with a one-run key copy (SSH key), both reading the repository's `git_credential` by path, so every later git command in the task uses it (KTD1–KTD3).
- **Product authority:** Artur (session 2026-12-23). The decisions below are settled.
- **Open blockers:** none.
- **Execution profile:** one PR, three units in order (U1 → U2 → U3). Finished and shipped by the implementing agent; merge stays with Artur.
- **Stop conditions:** stop and report when a settled Key Decision cannot work, or when the per-command SSH key copy (KTD3) proves impossible without a long-lived key on task storage.

## Product Contract

### Summary

Every workspace repository with a `git_credential` is cloned so that the task's own `git fetch` and `git push` work with that credential for the rest of the task. The limit of what an agent may do with the repository is the scope of the token on the git host, not a local rule.

### Problem Frame

Today the runner clones with a one-shot credential helper and leaves no credential in the clone. Workflows such as `workflows/compound-engineering-change.yaml` must push, open pull requests and read CI, so the catalogue also gives the agents `GH_TOKEN` or `GITLAB_TOKEN` through a profile or a `runtime-runner` component, and the agent runs `gh auth setup-git` or `glab auth setup-git`. The same token is declared twice, the agent often gets a token with a wider scope than the clone needs, and the clean clone protects nothing from the agent. The conductor's "no credentials" rule (`docs/dev/conductor-chat-security.md`) has the same flaw: the conductor runs in the same pod or workload, as the same user, as the workflow agents.

### Key Decisions

- **The repository's `git_credential` is the task's git access to that repository, by default for every repository that declares one.** No opt-in field. (session-settled: user-directed — chosen over an opt-in flag per repository and over a brokered agent without a token: one source, no bypassed protection, no forge API to re-implement.) Governs R1, R2.
- **The real limit is the token's scope on the git host.** Narsor cannot enforce a local limit on an agent that runs as the same user. (session-settled: user-approved — chosen over local guard rails such as a pre-push hook: the agent can remove them.) Governs R10.
- **The conductor follows the same rules as the other agents of the task.** The "no credentials" rule is dropped, not kept as a guard rail. (session-settled: user-directed — chosen over a documented residual risk: the conductor shares the workload and the user with the agents.) Governs R9.
- **Forge API access stays a separate, explicit secret.** `gh` and `glab` still get their token from a profile or component secret; the repository credential covers git only.

### Requirements

**Task git access**

- R1. After the clone, every git command of the task in a workspace repository that declares a `git_credential` authenticates to that repository's host with that credential, with no step of the workflow.
- R2. This holds for every workspace repository that declares a `git_credential`, primary and secondary alike; a repository without one is cloned and used as today.
- R3. The credential answers only for the host of the repository's remote; git asking another host gets nothing from it.
- R4. The secret value never lands on task storage, in the workspace, in the private HOME, in an argument or in a log; the clone holds at most the path of the mounted secret.
- R5. All three kinds of git secret work: a token, a user name and password, and an SSH private key.

**Lifecycle**

- R6. A task keeps working after a resume, a workload loss and a move to a new workload, also when the mount path of the secret differs from the first start; the access is set again at every runner start.
- R7. A secret value that the owner changes in the store is used by the next git command after the new value is mounted, with no new clone.
- R8. A task created before this change gets the same access at its next runner start.

**Conductor**

- R9. The conductor in chat mode has the same git access to the workspace repositories as the workflow agents; the conductor documentation no longer says that it has no credentials.

**Documentation**

- R10. The user documentation says that the repository's `git_credential` gives the task push access, recommends a token limited to the repository with a protected base branch, and no longer tells users to run `gh auth setup-git` or `glab auth setup-git` only to push.
- R11. The decision is recorded in `docs/dev/architecture.md` and every old description of the clone that leaves no credential is updated (`docs/user/catalogue.md`, `docs/user/local-docker.md`, `docs/user/conductor.md`, `docs/dev/conductor-chat-security.md`, the runner and provisioner module docs).

### Acceptance Examples

- AE1. **Covers R1, R3.** A repository `https://gitlab.example.com/team/api.git` with `git_credential: gitlab-token`. An agent commits on a new branch and runs `git push origin HEAD`: the push succeeds. The same agent runs `git ls-remote https://github.com/acme/other.git`: git gets no credential from the task.
- AE2. **Covers R6.** A task on a local controller is interrupted and resumed on a new workload whose secrets folder has another path. The next `git fetch` in the workspace succeeds.
- AE3. **Covers R4.** After a push, a search of task storage for the token value finds nothing.
- AE4. **Covers R5.** A repository with an SSH remote and an SSH private key as `git_credential`: the agent's `git push` succeeds, and the key never lies on task storage.

### Scope Boundaries

- Not in scope: a broker that does git or forge API calls for an agent without a token.
- Not in scope: changing how `gh` and `glab` get their API token.
- Not in scope: local limits on what an agent does in the repository (hooks, branch rules in Narsor).
- Deferred: whether the conductor's brokered repository operations (`repo_clone`, `repo_push_branch`, `repo_open_merge_request`) are still needed now that the conductor may push itself. A separate follow-up.
- Unchanged: the remote policy, SSH host key handling, approved addresses and pinned git access of the runner's own clone (D103).

### Outstanding Questions

The three questions deferred to planning are resolved in the Planning Contract: the SSH key (KTD3), the stable reference across mount paths (KTD1), and the user's own helpers (KTD2).

### Sources

- `crates/narsor-exec/src/workspace/git_secret.rs`, `crates/narsor-exec/src/workspace/provisioner.rs` — the clone's one-shot helper and secret kinds.
- `crates/narsor-runner/src/runner/secrets.rs` — secret mounts and delivery.
- `crates/narsor-exec/src/workspace/conductor_repos.rs`, `docs/dev/conductor-chat-security.md` — the conductor's brokered operations and its "no credentials" rule.
- `docs/user/catalogue.md#git-access`, `docs/user/local-docker.md#limits`, `docs/dev/architecture.md` D103.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **The runner writes the task's git access into each repository's local `.git/config` at every start, after initialization, fresh or resumed.** The values hold only paths of this start (the mounted secret, the runner's files), so a changed mount path is simply written again; no fixed symlink path is needed. Old tasks get it at their next start because the step does not depend on the initialization marker. The same entries go into every clone the conductor's `repo_clone` makes in `conductor-work/` (the clone has the real remote), right after the clone and again at every start. Governs R1, R2, R6, R8, R9. Rejected: a fixed path set up once at clone time — it needs a second mechanism to follow the mount, and tasks cloned before this change would never get it. Rejected: the same entries as process-wide `GIT_CONFIG_COUNT` variables — two repositories on one host with different secrets, or two SSH keys, would need one shared configuration, and the runner's own git commands already replace those variables.
- KTD2. **HTTPS: a host-scoped credential helper.** The step sets `credential.<scheme>://<host>[:<port>].helper` to an empty value (drops every helper configured before it for that host, the user's `gh`/`glab` helpers included) and then to the existing one-shot helper that reads the mounted file. Git applies a URL-scoped key only to requests for that host, so another host keeps the user's own helpers and gets nothing from the repository's secret. Governs R3, R4, R5, R7. Rejected: an unscoped `credential.helper` — it answers every host.
- KTD3. **SSH: `core.sshCommand` copies the key for one `ssh` run only.** The command is a short shell function: it makes a `0700` folder with `mktemp -d` (the workload's temporary folder, never task storage), writes a `0600` copy of the mounted key there, runs `ssh -F <repo ssh config>` with the copy's path in `NARSOR_GIT_KEY`, and removes the folder when `ssh` ends (`trap`). The folder is made below an absolute base that the runner chooses at start and writes into the command (`mktemp -d '<base>/narsor-ssh.XXXXXX'`), never the caller's `TMPDIR`, which an agent controls. The copy is made as `PrivateKeyCopy` makes it: `umask 077`, `\r` removed at line ends, always a final line end. The repository's ssh config, written by the runner at every start below `narsor/git-ssh/` (paths only), is in this order: the `Host <host>` block with `IdentityFile ${NARSOR_GIT_KEY}`, `IdentitiesOnly yes` and, when the controller recorded host keys, the strict known-hosts options of `GitSsh`; then `Match all`; then `Include ~/.ssh/config`. ssh keeps the first value it reads, so the user's own `Host *` rules cannot weaken the repository's host, and the user's config still applies to every other host. The step also sets `ssh.variant=ssh`, because git cannot tell the variant from a shell function and would otherwise probe it with a second run. Governs R3, R4, R5, R7. Rejected: one key copy for the whole task (a key at rest in the workload for days, and a changed key is only used at the next start); an `ssh-agent` per runner (one more process to keep alive and restart).
- KTD4. **The clone's own SSH key copy also moves off task storage.** `GitClone::setup` gives `key_dir` in the workload's temporary folder instead of `narsor/git-ssh/keys`, so AE4 holds for the clone too. Everything else about the clone (one-shot `-c` helper, pinned access, host key checks) is unchanged. Governs R4.
- KTD5. **The recorded known-hosts file is written at every start**, by the new step, not only at the first initialization, so the agent's later SSH connections check against the keys the controller gave this start. Governs R6.
- KTD6. **Tests follow the trait-seam rule.** What to write is a pure function of the repository, the secret kind, the paths and the SSH setup; it is unit-tested. Writing it goes through a narrow `TaskGitConfig` writer trait; the runner step is tested with a fake that records the calls. No new test starts `git`, `ssh` or another process. AE1–AE4 are checked by hand on a real controller (Verification Contract). Source: `docs/solutions/conventions/test-network-features-through-trait-seams-not-tcp-servers-2026-10-31.md`.

### High-Level Technical Design

Directional only, not an implementation specification.

```text
runner start
  ├─ secrets.materialize, apply_environment         (unchanged)
  ├─ init::initialize                               (clone key_dir → temp folder, KTD4; known-hosts write moves out, KTD5)
  └─ task_git::configure(storage, spec, secrets, ssh setup, writer)   (new, every start)
        for each Git repository with git_credential:
          file  = secrets.file(credential)          → missing: PROBLEM_SECRET
          kind  = read_secret_kind(file); kind.check_fits(remote)   → unfit: PROBLEM_INITIALIZATION
          entries = task_git_entries(remote, kind, file, ssh)        (pure, unit-tested)
            Token | UserPassword → credential.<host-url>.helper = "" , <helper reading file>
            SshKey               → core.sshCommand = <one-run copy function>, ssh.variant = ssh, ssh_config text
          writer.replace(repo_dir, entries)         (trait; real impl: git config --local)
```

The conductor's `repo_clone` calls the same writer on its new clone; the start step also covers the clones already in `conductor-work/`.

`replace` first removes the keys the step owns (`credential.<host-url>.helper`, `core.sshCommand`, `ssh.variant`) and then adds the new values, so a rerun leaves one copy.

### Assumptions

- Task images carry OpenSSH 8.4 or later (environment variables in `IdentityFile`). The shipped images do (Debian bookworm has 9.2). An older `ssh` fails the push with its own error; the user documentation states the minimum.
- The runner's own temporary folder (`std::env::temp_dir()` of the runner process, the base KTD3 writes into the command) is not on task storage: no backend sets the runner's `TMPDIR` to the storage today.

### Risks

| Risk | Mitigation |
| --- | --- |
| A runner or `ssh` killed by a signal leaves the one-run key copy in the temporary folder. | `trap` removes it on normal exit; a container's `/tmp` dies with the workload; in process mode the copy is a `0600` file of the user who owns the key. Recorded in the user docs. |
| The empty helper value also drops a user's own helper for the same host in process mode. | Intended (the repository's secret wins for its host); stated in the user docs. |
| A catalogue whose `git_credential` is a read-only clone token loses push in existing and resumed tasks: the repository's helper now replaces `gh`/`glab auth setup-git` for that host. | U3 adds an upgrade note to `docs/user/catalogue.md` and `docs/operations/updates.md`: give every pushing repository's `git_credential` write scope before the update. |
| The agent edits `.git/config` and removes the access. | The next start writes it again; no local rule is a security boundary (Key Decision 2). |

---

## Implementation Units

### U1. Task git access entries and writer (narsor-exec)

- **Goal:** compute, as data, the local git configuration that gives a repository its credential, and write it through a trait.
- **Requirements:** R1–R5, R7.
- **Dependencies:** none.
- **Files:** `crates/narsor-exec/src/workspace/task_git.rs` (new), `crates/narsor-exec/src/workspace/git_secret.rs`, `crates/narsor-exec/src/workspace/provisioner.rs` (helper builders), `crates/narsor-exec/src/workspace/git_ssh.rs` (known-hosts options reused), `crates/narsor-exec/src/workspace/mod.rs`.
- **Approach:** split each helper builder into the helper value (`!f() …`) and the `credential.helper=` command-line form, so the clone and the new entries share one helper text. Add the pure entry function (KTD2, KTD3) and the host URL of a remote (scheme, host, port; no user, no path). Add the writer trait and its real implementation (`git -C <repo> config --local`, unset-all then add). Shell quoting goes through `shell_quoted`.
- **Test scenarios** (unit, in `task_git.rs`):
  - A token and a user-password secret give an empty helper then the file-reading helper, both under the remote's host URL (port kept, user info and path dropped); no entry holds the secret value.
  - An SSH key secret gives a `core.sshCommand` that names the mounted file, the runner's temporary base and the repository ssh config, makes the copy with `umask 077` and fixed line ends, and comes with `ssh.variant=ssh`.
  - The ssh config has the `Host` block for only the remote's host first (strict known-hosts options exactly when host keys are given), then `Match all`, then the `Include`.
  - A path with a quote is refused, as in `git_secret`.
- **Verification:** `cargo test -p narsor-exec`.

### U2. Runner sets the access at every start (narsor-runner)

- **Goal:** every runner start writes the access of U1 into each Git repository of the task that has a `git_credential`, and into the conductor's clones of those repositories.
- **Requirements:** R1, R2, R6, R8, R9.
- **Dependencies:** U1.
- **Files:** `crates/narsor-runner/src/runner/init.rs` (or a new `runner/task_git.rs` beside it), `crates/narsor-runner/src/runner/mod.rs`, `crates/narsor-runner/src/runner/storage.rs`, `crates/narsor-runner/src/runner/operations.rs` and `crates/narsor-exec/src/workspace/conductor_repos.rs` (writer call after `repo_clone`).
- **Approach:** call the step right after `initialize` succeeds, for both `Fresh` and `Resumed` (KTD1). Move the known-hosts write into it (KTD5). Give the clone's `key_dir` in the temporary folder (KTD4). A missing secret file reports `PROBLEM_SECRET`; an unfit kind or a failed write reports `PROBLEM_INITIALIZATION`. A local copied folder and a repository without a credential are skipped. After a successful `repo_clone`, the same entries are written into the new clone; at every start, into each existing clone in `conductor-work/` of a credentialed repository. Update the storage layout comment for `git-ssh/`.
- **Execution note:** the step's decisions (which repositories, which paths, which problem) are tested with a fake writer; the real writer is not exercised by tests.
- **Test scenarios:**
  - A fresh and a resumed start both write the access of each credentialed repository, primary and secondary, and skip a repository without a credential.
  - A second start whose secrets folder has another path writes the new path (AE2 at unit level).
  - A conductor clone of a credentialed repository gets the same entries, after `repo_clone` and at the next start.
  - A secret that does not fit the remote stops the start with a problem that does not contain the value.
- **Verification:** `cargo test -p narsor-runner`.

### U3. Documentation and decision record

- **Goal:** every description of the clone and the conductor says what is now true.
- **Requirements:** R9, R10, R11.
- **Dependencies:** U2.
- **Files:** `docs/user/catalogue.md` (Git access, Secrets table, the SSH-key warning, upgrade note), `docs/operations/updates.md` (upgrade note), `docs/user/local-docker.md` (Limits: "No SSH" and the `setup-git` advice), `docs/user/conductor.md` (Repositories), `docs/dev/conductor-chat-security.md` ("No credentials"), `docs/dev/architecture.md` (new D105; D90 marked as changed by it; D103 still governs the clone itself), `crates/narsor-runner/src/runner/secrets.rs` and `crates/narsor-exec/src/workspace/provisioner.rs` module docs.
- **Approach:** follow `docs/dev/writing-docs.md`. Say that the repository's `git_credential` gives the task fetch and push for that repository's host, recommend a token limited to the repository with a protected base branch, keep `GH_TOKEN`/`GITLAB_TOKEN` only for the forge API, and state the OpenSSH 8.4 minimum for SSH. On the conductor pages, say that the `repo_push_branch` refusals apply to that operation only: the conductor can push any branch the token allows with `git`, so the host's branch protection is the limit; and that a conductor fetch or push in a workspace repository changes remote-tracking refs and gives a workspace-check notice. D105 records KTD1–KTD3 and the rejected alternatives.
- **Test scenarios:** the `docs_links` test passes.
- **Verification:** `cargo test --workspace docs_links`.

---

## Verification Contract

- `cargo build --workspace --bins` and `cargo test --workspace` pass (what CI runs, with `--locked`).
- No new `#[ignore]`d test; no new test starts a process (KTD6).
- By hand, on a controller with a real git host (Artur's other host), after the merge: AE1 (push succeeds, another host gets no credential), AE2 (resume on a new workload, `git fetch` works), AE3 (`grep -r` of task storage for the token finds nothing), AE4 (SSH push with a key, no key file under task storage after the push).

## Definition of Done

- U1–U3 are done and their tests pass; `cargo test --workspace` passes.
- Every R-ID traces to a unit: R1–R5, R7 → U1; R1, R2, R6, R8, R9 (conductor clones included) → U2; R9–R11 → U3.
- No secret value appears in any generated entry, argument, problem text or log.
- No abandoned-attempt code is left in the diff.
