---
title: "feat: Git access to any host for catalog sets and task clones"
type: feat
status: completed
date: 2026-12-21
origin: docs/brainstorms/2026-12-21-open-git-access-requirements.md
---

# feat: Git access to any host for catalog sets and task clones

## Summary

Replace the `https`-and-public-host rule with one shared remote policy that
accepts `https` and SSH remotes to any host and refuses every other
transport. Teach the one git command builder three secret kinds (token,
user name and password, SSH key) and a fixed SSH command with a Narsor-owned
host key store. Remove the set fetch size limit. For a local controller that
serves a server on another machine, replace the host rule with a local
choice: trust the server, or approve each repository address on the
controller's computer (the default).

---

## Problem Frame

A team cannot register a catalog set kept on its private git host, or clone
its repositories into tasks, because of a host and protocol rule that was
built for only one case: a local controller that serves an untrusted server
on another machine. In all other cases the rule protects nothing. See the
origin document for the full frame.

---

## Assumptions

*This plan was written without synchronous user confirmation (LFG pipeline).
The items below are agent inferences that fill gaps in the origin document.
Review them before or during implementation.*

- The secret kind comes from the format of the secret value. There is no
  registration field. A value that starts with an OpenSSH or PEM
  private-key header is an SSH key. A value of exactly two lines,
  `username=…` and `password=…`, is a user name and password. Any other
  value is a token, as today (R6).
- For task clones, the controller records SSH host keys, not the runner.
  Before a launch, the controller scans every SSH host of the task that has
  no recorded key (`ssh-keyscan`, trust on first use), and gives the runner
  the recorded keys of that task's hosts. The runner connects with strict
  checking. So the host key store has one writer, and an agent can never
  change it. The set fetch on the server records keys directly at the first
  connection (`accept-new`), because there the server is the only writer.
- A task that waits for an address approval stays in its launch phase on
  the controller. It reports the waiting reason through the existing
  per-task status detail. It does not use a new server-side queue reason,
  because the server is not trusted to enforce the wait.
- In the approve mode, the controller compares the literal remote text
  that git gets. It does not normalize the text. A remote that has any
  user-info part in an `https` URL (`user@` or `user:password@`) is refused
  in the approve mode. So an approval file or listing never holds a
  credential, and `https://github.com@evil.example/…` cannot look like
  another host.
- "Trust" in R13/R16 is narrower than the origin's wording ("trusts the
  server and its catalogue fully"). It turns off only the repository-address
  gate. Pinned git access, the credential scrub, the harness consent and
  the other `UntrustedServer` checks stay in both modes. This is a
  deliberate narrowing: the origin's flows and R16 speak only of addresses,
  and the 2026-10-10 learning warns against joining address trust with
  harness logins. Confirm this in review.
- The address mode and pinned git access depend only on a remote control
  plane. Today `--accept-host-home` turns off the whole untrusting rule set.
  After this change it affects only HOME and harness directories, so a user
  who accepts their host HOME still gets the approval gate.
- R4 ("refused everywhere") also applies to task clones on trusted
  controllers. Today they accept any transport. A repository whose remote
  is a disk path or a `file://` URL stops working; tests keep their
  local-path seams.
- The time limit of a set fetch is fixed (10 minutes for the fetch step,
  120 s for each other git step). It is not configurable, which agrees with
  the "not configurable in v1" decision of the catalog sets plan.
- `narsor-cli` gets the new local commands as thin wrappers around hidden
  `narsor-controller local …` helper subcommands, as `narsor-cli secret set`
  does today.

---

## Requirements

Carried from the origin document (see origin:
docs/brainstorms/2026-12-21-open-git-access-requirements.md).

- R1. A set fetch accepts `https://` and SSH remotes (`ssh://` or
  `user@host:path`) to any host, including a private network and this
  machine.
- R2. A set repository entry accepts the same remotes as R1.
- R3. A task clone accepts the same remotes in every work mode (process,
  Docker, Kubernetes), for every repository.
- R4. Plain `http://`, `file://`, a disk path and `ext::` stay refused
  everywhere.
- R5. A git secret is an HTTPS token, a user name and password, or an SSH
  private key: this applies to the set fetch secret and to `git_credential`.
- R6. A token-only fetch secret keeps working with no change.
- R7. No secret value appears in a message, a log, a status or a refusal.
- R8. The first connection to an SSH host records its key with no
  configuration.
- R9. Later connections check the recorded key. A different key stops the
  work with a problem that names the host and the one command that forgets
  the key.
- R10. Recorded host keys survive restarts of the server, the controller
  and a Kubernetes Pod.
- R11. A set fetch gets only the one commit of the registered ref.
- R12. A set fetch has no size limit and keeps a time limit.
- R13. A user of a controller that serves a server on another machine
  chooses "trust" or "approve" on their own computer. The default is
  "approve". The server cannot change the choice.
- R14. In the approve mode, a task that needs an address that is not
  approved waits and shows the address. Any differing text is a new
  address.
- R15. Approvals are given only on the controller's computer. They survive
  restarts and can be listed and withdrawn.
- R16. In the trust mode, the controller clones every address the server
  sends.

**Origin actors:** A1 (instance owner), A2 (set author), A3 (Narsor
server), A4 (controller user).
**Origin flows:** F1 (register a set on a private host with an SSH key),
F2 (a task on an untrusting controller needs a new repository).
**Origin acceptance examples:** AE1 (R1, R2), AE2 (R6), AE3 (R9), AE4
(R12), AE5 (R13–R15), AE6 (R14), AE7 (R16).

---

## Scope Boundaries

- No approval of the contents of a set or of its changes (origin).
- No change to the history of a task clone. Only the set fetch is limited
  to one commit (origin).
- No change to the copy limits of a set (1000 files, 20 MiB) (origin).
- No configured `known_hosts` file and no host key pinning by a person
  (origin).
- No SSH key with a passphrase, and no SSH agent for Narsor-held keys
  (origin).
- No change to when a Kubernetes server reads `catalog-sets.yaml` (origin).
- The harness-directory consent and the user-credential scrub of an
  untrusting controller stay as they are in both new modes. "Trust" covers
  repository addresses only (see Key Technical Decisions).

### Deferred to Follow-Up Work

- Conductor repository operations (`crates/narsor-exec/src/workspace/conductor_repos.rs`)
  stay `https`-only. They are a separate path with their own token model.
  A follow-up can open them to SSH.
- Branch listing (`crates/narsor-exec/src/registry/branches.rs`) runs with
  the machine's own git setup. It is not changed to use Narsor's SSH
  command and host key store.
- An approval prompt in the TUI on the controller's computer. This plan
  gives a CLI only.
- A secrets mount that only the runner can read (so that the agent cannot
  read the original SSH key or token).
- A `list` command for recorded host keys.

---

## Context & Research

### Relevant Code and Patterns

- Remote policy: `crates/narsor-shared/src/git/remote_policy.rs`
  (`check_https_remote`, `is_internal`, `RemoteWording`,
  `without_credentials`). `USER_GIT_ACCESS_ENVS` is in
  `crates/narsor-shared/src/git/mod.rs`.
- Git command builder and credential helper:
  `crates/narsor-exec/src/workspace/provisioner.rs` (`GitAccess`,
  `git_command`, `restrict_git_access`, `pinned_credential_helper`,
  `pinned_credential_args`, `check_remote`, `clone_without_checkout`,
  `clone_pinned_commit`, `clone_resolving_ref`, `redact_credentials`).
- Set fetch: `crates/narsor-exec/src/catalog_sets/fetch.rs`
  (`GitSetFetcher`, `RemotePolicy`, `DEFAULT_SIZE_LIMIT`, size watch,
  `tree_size`, `DEFAULT_COMMAND_LIMIT`), `catalog_sets/sync.rs`
  (`SetSync::secret_file`, `SetStatus.problems`, previous generation kept
  on failure), `crates/narsor-server/src/runtime.rs` (`catalog_sets`,
  `GIT_HOME_DIR`), `crates/narsor-server/src/catalog_sets.rs`.
- Set entry check: `crates/narsor-exec/src/registry/store.rs`
  (`check_set_entry`).
- Task clone: `crates/narsor-runner/src/runner/init.rs` (`provision_git`),
  `runner/mod.rs` (`pinned_git_credential_only`), `runner/secrets.rs`
  (`MountedSecrets`), `crates/narsor-engine/src/launch.rs`
  (`git_credential`).
- Untrusting controller: `crates/narsor-controller/src/local.rs`
  (`ControlPlanePlace`, `run`, `LocalArgs`, `LocalCommand`),
  `local/untrusted.rs` (`UntrustedServer::check`, `check_remote`),
  `local/backend.rs` (`checked_spec`), `local/process.rs`
  (`is_user_credential`), `local/paths.rs` (`ControllerStatePaths`),
  `local/container/secrets.rs` (`SecretStore`: 0700 folders, 0600 files,
  atomic rename).
- Launch errors and status detail:
  `crates/narsor-controller-runtime/src/backend.rs`
  (`BackendError`, `BackendErrorKind`), `controller.rs` (`launch_failed`,
  `report_status`), `crates/narsor-protocol/src/controller/runner/state.rs`
  (`ObservedSummary.detail`).
- Kubernetes Pod arguments and secrets:
  `crates/narsor-controller/src/kubernetes/manifest.rs` (projected secrets
  have mode `0440`, which `ssh` refuses for a key file).
- Configuration keys: `crates/narsor-shared/src/config/settings.rs`,
  `config/local_controller.rs` (flag over environment over file).
- Images: `dist/images/Dockerfile` (no `openssh-client` in any image),
  `examples/catalog/runtime/components/base-tools.sh`.
- CLI wrappers: `src/cli/commands/secret.rs`, `src/cli/catalog_set.rs`,
  `src/cli/catalog_set_text.rs`.

### Institutional Learnings

- `docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md`:
  four independent layers protect an untrusting controller (remote check,
  pinned git access, credential scrub, harness consent). This plan replaces
  only the remote check. Git reads the raw text, so the approve mode must
  compare the literal text, and tests must keep parser-differential inputs
  (`https:host/x`, `HTTPS://`, a leading space, `\`, `-`-leading hosts).
  Keep `a_pinned_only_git_uses_none_of_the_users_own_setup`,
  `the_users_logins_are_credential_variables` and
  `a_refusal_does_not_show_the_remotes_credentials`.
- `docs/solutions/integration-issues/runner-private-home-hides-harness-login-2026-10-10.md`:
  do not join "trust the server's addresses" with "give the server the
  user's harness logins".
- `docs/plans/2026-12-19-001-feat-shared-catalog-sets-plan.md`: secrets
  reach git only through a file path, never argv or environment. A missing
  kind must mean "token". A failed fetch keeps the previous generation
  (AE3 depends on this).
- `docs/solutions/design-patterns/offer-and-consumer-must-share-one-predicate-comment-after-loss-2026-11-22.md`:
  an unapproved address must make the launch wait, not fail the task or
  leave stored state that blocks later launches.
- `docs/solutions/conventions/test-network-features-through-trait-seams-not-tcp-servers-2026-10-31.md`:
  test through the fetcher and provisioner seams, not real SSH servers.
- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`:
  new persisted records are tolerant of unknown fields; registration keeps
  `deny_unknown_fields`.

### External References

- OpenSSH `ssh_config(5)`: `StrictHostKeyChecking=accept-new`,
  `UserKnownHostsFile`, `GlobalKnownHostsFile`, `IdentitiesOnly`,
  `IdentityAgent=none`, `BatchMode`. `ssh` refuses a private key file that
  is readable by the group or others.
- git: `GIT_ALLOW_PROTOCOL`, `GIT_SSH_COMMAND`, the credential helper
  protocol (`username=`/`password=` lines).

---

## Key Technical Decisions

- **One shared remote policy for every place.** A new check in
  `narsor-shared::git` classifies a remote as `https` or SSH (with host and
  port) or refuses it. The set fetch, the set entry, the runner clone and
  the approve mode all use it. Rationale: R4 must hold everywhere, and git
  reads raw text, so one parser that matches git's reading avoids
  parser differences between places.
- **`GIT_ALLOW_PROTOCOL=https:ssh` for every Narsor git command.** The
  textual check and the transport allowlist are two layers. The allowlist
  also blocks `ext::`, `file` and submodule transports. Test seams keep a
  local-path override.
- **The secret kind comes from the value format.** A value whose first
  line starts with `username=` or `password=` is meant as a user name and
  password. If it is not exactly those two lines, it is refused with a
  problem that names the expected format (without the value). A token
  value with an inner newline is refused. No registration change.
  So R6 holds without migration, and the same rule works in all three
  stores (server secrets folder, controller token store, Kubernetes task
  Secret). The kind must fit the remote: a token or a password with an SSH
  remote, or a key with an `https` remote, is a clear problem.
- **A user name and password reach git through the same one-shot credential
  helper on a file path.** The helper prints the two validated lines. A
  token keeps `username=x-access-token`.
- **An SSH key is copied to a `0600` file in a private `0700` folder and
  removed after the git step.** Kubernetes projects secrets as `0440`,
  which `ssh` refuses. A key never goes into argv or the environment.
- **A fixed Narsor SSH command where Narsor owns the host keys.** The
  server set fetch, Docker and Kubernetes tasks, and a controller that
  serves a remote server use a Narsor `GIT_SSH_COMMAND` with
  `BatchMode=yes`, a Narsor known-hosts file and
  `GlobalKnownHostsFile=/dev/null`. Pinned access (server set fetch and a
  controller for a remote server) also adds `-F /dev/null`,
  `IdentitiesOnly=yes` and `IdentityAgent=none`. Docker and Kubernetes
  tasks clone with the user's git access in a private HOME: they keep the
  HOME's SSH keys and config that secrets deliver there, but a
  `known_hosts` file delivered to the HOME is no longer used for the clone
  (release note). A trusted process-mode task that runs with the
  user's own git access keeps today's behavior: the user's SSH config,
  agent, known hosts, `insteadOf` rules and `GIT_SSH_COMMAND`, with no
  controller scan. There, a Narsor SSH key secret only adds `-i <key>` and
  `IdentitiesOnly=yes`. So aliases, `ProxyJump` and rewrites keep working.
- **Host key stores, one writer each.**

  | Git runs on | Store | Writer | Check |
  | --- | --- | --- | --- |
  | Server (set fetch) | `{state}/narsor-server/catalog-sets/known_hosts` (PVC in Kubernetes) | `ssh` with `accept-new` | `ssh` |
  | Task, local controller (Docker, or process mode for a remote server) | `{state_root}/narsor-controller-local/ssh/known_hosts` | controller, `ssh-keyscan` before launch | runner `ssh` with strict checking |
  | Task, trusted process mode | the user's own known hosts | the user's own `ssh` | the user's own `ssh` |
  | Task, Kubernetes controller | controller state PVC `/var/lib/narsor-controller/…/ssh/known_hosts` | controller, `ssh-keyscan` before launch | runner `ssh` with strict checking |

  The controller passes the recorded lines for the task's hosts to the
  runner (host keys are public). The runner writes them to a private file
  and connects with `StrictHostKeyChecking=yes`. A task cannot change the
  shared store. A host that the task reaches but the controller did not
  scan (for example a submodule) fails closed with the unknown-host
  problem. The server runs as one replica on its PVC, so `accept-new` has
  one writer.
- **A host key mismatch is a typed error.** The git step's error output is
  matched for the OpenSSH mismatch text. The problem names the host and the
  forget command of that store: `narsor-cli catalog-set forget-host-key
  <host>` for the server, `narsor-cli ssh-host-key forget <host>` for a
  local controller, and `narsor-controller kubernetes ssh-host-key forget
  <host>` (run in the controller Pod) for Kubernetes. The controller passes
  the right command text to the runner with the host keys.
- **Set fetch: no size limit; a time limit for each step.** Remove the
  folder-size watch, the post-fetch size check, and the tree-size and
  tree-entry checks. The fetch step gets 10 minutes. The other steps keep
  120 s.
- **Approve mode: a controller setting, a local store, and a launch wait.**
  The setting is `controller.local.remote_repositories` (`approve` |
  `trust`, default `approve`). It has a flag and an environment variable by
  the existing precedence rule. It applies only when the control plane is
  remote. Approved and pending addresses are kept in one JSON file under
  `ControllerStatePaths` (`0600`, atomic rename, tolerant of unknown
  fields). The approval check runs in the controller loop right after the
  launch spec is fetched, before a runner credential is issued and before
  `provision`. An unapproved address gives a "waiting" state with its own
  slow retry (10 s, or earlier when the approval file changes), not the
  500 ms settle loop. The pending entry and the stderr line are written
  once for each new address. The loop reports the detail ("waiting for
  approval of `<address>` on the controller's computer") through
  `report_status`. It does not fail the task. The launch check in
  `checked_spec` keeps the same rule as a second layer.
  Pending entries are capped (newest 100), and all unapproved addresses of
  one task are recorded together.
- **Trust covers addresses only.** In both modes, pinned git access, the
  credential scrub, the stored-secrets-only rule and the harness consent
  stay. The other checks of `UntrustedServer` (local folders, environment
  allowlist, secret paths, home targets) also stay.

---

## Open Questions

### Resolved During Planning

- How a secret says its kind: by its format (see Key Technical Decisions).
- How an SSH key reaches a task in Docker and Kubernetes: through the
  existing `git_credential` secret delivery (secrets folder in Docker,
  projected Secret in Kubernetes). The runner copies it to a `0600` file
  and removes the copy before the agent starts. The mounted original stays
  as readable as a token is today (see Risks). Process mode: see Deferred.
- Where host keys live, and the forget command: see the store table.
- The set fetch time limit: fixed, 10 minutes for the fetch step.
- The mode setting and the approval commands: `controller.local.remote_repositories`;
  `narsor-cli repository-address list | approve <address> | withdraw <address>`.
  A waiting task reports through the status detail.
- Launch rule changes: the `https`-and-public-host check goes. Pinned git
  access stays, with `https:ssh`. The credential scrub stays.
- Delivery: one plan in two phases (set fetch first, then task clones and
  controller modes). The phases can land as separate commits or PRs.

### Deferred to Implementation

- The exact channel that carries host key lines and the forget command
  text to the runner in each mode (a runner flag that names a file in
  process and Docker modes, and an argument or environment variable in the
  Kubernetes Pod). It depends on how each backend builds the runner
  arguments today.
- Process mode does not deliver `git_credential` today (review confirmed:
  no `--secrets-dir`). Decision: process mode copies the task's secret
  names from the controller token store into a `0700` per-workload
  `secrets` folder (`0600` files) and passes `--secrets-dir`, as
  `local/container/mod.rs` does. The folder is removed with the workload.
  Only the exact file layout is left to implementation.
- Whether the launch check signature (`Fn(&TaskLaunchSpec) -> Result<(),
  String>`, mapped to a rejection) needs a typed result so that the
  second-layer check can return "waiting" instead of a rejection.
- The exact OpenSSH texts to match for a host key mismatch and an unknown
  host. Check them with the installed OpenSSH version.
- The detection of a passphrase-protected key (the PEM `ENCRYPTED` header,
  and the `openssh-key-v1` cipher name). Implement it if it is simple,
  otherwise rely on the `BatchMode` failure and give a clear message.
- Whether the approval-file watch is worth it, or the 10 s retry is enough.

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for
> review, not implementation specification. The implementing agent should
> treat it as context, not code to reproduce.*

```mermaid
sequenceDiagram
    participant S as Server (untrusted, other machine)
    participant C as Local controller (A4's computer)
    participant St as Approval and host key stores
    participant R as Runner
    S->>C: launch task (git identities)
    C->>C: shared remote policy (https / ssh, else refuse)
    alt mode = approve and address not approved
        C->>St: record pending address
        C-->>S: status detail "waiting for approval of <address>"
        Note over C: retry later, task not failed
    else approved, or mode = trust
        C->>St: SSH host without key? ssh-keyscan, record
        C->>R: start with host key lines + forget command text
        R->>R: copy secret (0600), run git with Narsor SSH command
        R->>R: remove key file before the agent starts
    end
```

Secret kind decision (directional):

| Secret value | Kind | Remote `https` | Remote SSH |
| --- | --- | --- | --- |
| starts with a private-key header | SSH key | problem | `-i <0600 copy>` |
| exactly `username=…` and `password=…` lines | user name and password | credential helper | problem |
| anything else | token | credential helper, `x-access-token` | problem |
| no secret | none | anonymous | pinned access: Narsor SSH command, no key; user access: the HOME's own SSH keys and config (private HOME in Docker and Kubernetes, the user's HOME in trusted process mode) |

---

## Implementation Units

### Phase A: set fetch (R1, R2, R4–R12 on the server)

### U1. Shared remote policy

**Goal:** One check that accepts `https://` and SSH remotes to any host and
refuses all other transports, and returns the kind and the SSH host and
port.

**Requirements:** R1, R2, R3, R4, R7

**Dependencies:** None

**Files:**
- Modify: `crates/narsor-shared/src/git/remote_policy.rs`
- Modify: `crates/narsor-shared/src/git/mod.rs`
- Modify: `crates/narsor-exec/src/registry/mod.rs` (re-exports)
- Test: `crates/narsor-shared/src/git/remote_policy.rs` (in-crate tests)

**Approach:**
- Replace `check_https_remote` and `is_internal` with a check that returns
  `Https` or `Ssh { host, port }`. Accept `https://…`, `ssh://[user@]host[:port]/path`
  and the scp form `[user@]host:path` (a colon before the first slash).
- Refuse: empty text, whitespace, control characters, `\`, `http://`,
  `file://`, `git://`, other schemes, `ext::` and any `<transport>::`
  form, a disk path (absolute, relative, `~`), and a host or path that
  starts with `-` (SSH option injection).
- Match git's raw reading: `https:host/x` is the scp form to git, so it is
  SSH. Scheme comparison follows git (case-sensitive `https://`).
- Keep `without_credentials`. Update `RemoteWording` texts: they name the
  accepted forms, not "public `https`".

**Patterns to follow:** the current table tests in `remote_policy.rs`.

**Test scenarios:**
- Happy path (table): `https://git.example.com/a.git`,
  `https://10.0.0.5/a.git`, `https://localhost/a.git`,
  `ssh://git@host:2222/a.git`, `git@host:team/a.git` → accepted with the
  right kind, host and port.
- Error path (table): `http://host/a`, `file:///srv/a`, `/srv/a`,
  `../a`, `ext::sh -c x`, `git://host/a`, `ssh://-oProxyCommand=x/a`,
  `-oProxyCommand=x:a`, `host:-x`, ` https://host/a`, `https://host\@x/a`,
  a newline inside → refused.
- Edge case: `https:host/x` → accepted as scp-form SSH to host `https`
  (as git reads it); `HTTPS://host/x` → refused (a URL with an unknown
  scheme to git).
- Edge case: IPv6 literals: `ssh://git@[::1]:2222/a.git` and
  `git@[::1]:a.git` give host `::1` and the port that git uses.
- Error path: a refusal of `https://user:secret@host/a` does not contain
  `secret` (R7).

**Verification:** Every caller compiles against the new check; no
`is_internal` remains.

---

### U2. Git secret kinds and the Narsor SSH command

**Goal:** The git command builder supports the three secret kinds, the
fixed SSH command with a known-hosts file, `GIT_ALLOW_PROTOCOL=https:ssh`
and a typed host key mismatch error.

**Requirements:** R4, R5, R6, R7, R8, R9

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-exec/src/workspace/provisioner.rs`
- Create: `crates/narsor-exec/src/workspace/git_secret.rs` (secret kind
  parsing, private key copy)
- Create: `crates/narsor-exec/src/workspace/git_ssh.rs` (SSH command,
  known-hosts mode, mismatch detection)
- Create: `crates/narsor-exec/src/workspace/known_hosts.rs` (read, find,
  append and remove entries for a host and port, with atomic writes; used
  by U3, U4 and U5)
- Modify: `crates/narsor-exec/src/workspace/mod.rs`
- Test: in-crate tests of the new modules and `provisioner.rs`

**Approach:**
- Parse a secret file into `Token`, `UserPassword` or `SshKey` by format
  (see the High-Level Technical Design table). A value whose first line
  starts with `username=` or `password=` must be exactly the two lines
  (CR trimmed), or it is refused. A token with an inner newline is
  refused. A single-line token keeps working (R6).
- Credential helper: a token keeps today's helper. A user name and
  password uses a helper that prints the file, after a validation that the
  file has only the two lines. The file path keeps the quote and newline
  refusal.
- SSH key: copy to a `0600` file in a new `0700` folder in a private place
  that the caller gives, and remove it after the git step, on success and
  on failure.
- Known-hosts mode: `AcceptNew { file }` (server) or `Strict { file }`
  (runner). Both set `GlobalKnownHostsFile=/dev/null` and
  `HashKnownHosts=no` (so that forget can find a host by name), and
  `BatchMode=yes` and a connect timeout.
- Narsor-owned git setup (pinned access, or any caller that gives a
  known-hosts mode) adds `-F /dev/null`, `IdentitiesOnly=yes`,
  `IdentityAgent=none`, and removes a user-set `GIT_SSH_COMMAND`. The
  user's own git access without a known-hosts mode sets no SSH options,
  except `-i <key>` and `IdentitiesOnly=yes` when a Narsor SSH key secret
  is given.
- `GIT_ALLOW_PROTOCOL=https:ssh` for pinned access (today `https`). Keep
  `http.followRedirects=false`. Keep the test-only local-remote override.
  The user's own access gets R4 from the textual policy (U1) only, so its
  `insteadOf` rewrites keep working.
- Check the kind against the remote kind before git runs; a mismatch is a
  problem without the secret value.
- Match the OpenSSH host key mismatch text in the git step's error output,
  and return a typed error with the host.

**Patterns to follow:** `pinned_credential_helper`,
`restrict_git_access`; `SecretStore` file permissions.

**Test scenarios:**
- Happy path (table): a token, a token with a trailing newline, a
  `username=`/`password=` pair, an OpenSSH key, a PEM RSA key → the right
  kind. Covers AE2 (a token file from before keeps the token kind).
- Error path: `username=` without `password=`, three lines, or other
  keys → refused with a format problem that does not contain the value;
  a token with an inner newline → refused.
- Happy path: the SSH command for pinned access contains the known-hosts
  file, `-F /dev/null`, `IdentityAgent=none` and the key path; the user's
  own access without a key carries no Narsor SSH settings at all.
- Happy path (`known_hosts.rs`): append and find lines for `a` and
  `[a]:2222`; remove `a` leaves `[a]:2222` and `b`.
- Happy path: the copied key file is `0600` in a `0700` folder, and it is
  gone after the step, also when the step fails.
- Error path: an SSH key with an `https` remote, and a token with an SSH
  remote → a problem that does not contain the secret value.
- Error path: a sample OpenSSH mismatch error output → the typed error
  with the host; an unrelated failure → not this error.
- Regression: `a_pinned_only_git_uses_none_of_the_users_own_setup` stays
  green, with `GIT_ALLOW_PROTOCOL=https:ssh`.

**Verification:** No secret value reaches argv or the environment of a git
command (assert on the built command).

---

### U3. Open set fetch: hosts, SSH, secret kinds, no size limit

**Goal:** The set fetch and the set entry check use the shared policy and
secret kinds. The server records SSH host keys. The size limit goes; a
time limit stays.

**Requirements:** R1, R2, R4, R5, R6, R7, R8, R9, R10, R11, R12; F1;
AE1–AE4

**Dependencies:** U1, U2

**Files:**
- Modify: `crates/narsor-exec/src/catalog_sets/fetch.rs`
- Modify: `crates/narsor-exec/src/catalog_sets/sync.rs`
- Modify: `crates/narsor-exec/src/registry/store.rs` (`check_set_entry`)
- Modify: `crates/narsor-server/src/runtime.rs` (known-hosts path)
- Test: `tests/integration/catalog_sets.rs`, `tests/integration/registry.rs`,
  in-crate tests of `fetch.rs` and `sync.rs`

**Approach:**
- `RemotePolicy::HttpsOnly` becomes the shared policy. The test-only
  local-path policy stays.
- Remove `DEFAULT_SIZE_LIMIT`, `with_size_limit`, the size watch, the
  post-fetch size check, `tree_size` and `MAX_TREE_ENTRIES`, and the
  `TooLarge` error. Give the fetch step its own 10-minute limit; keep 120 s
  for the other steps.
- Keep the shallow fetch sequence (one commit, R11).
- Pass the secret file through the U2 secret kinds; the SSH key copy goes
  to a private folder under the set state folder.
- Known hosts: `{state}/narsor-server/catalog-sets/known_hosts` with
  `AcceptNew` (the state folder already persists in Kubernetes, R10).
  A failed or timed-out fetch still removes its partial folder (the size
  watch cleanup goes away, so check this path). The status reader must keep
  skipping non-`.json` entries.
- Map the typed mismatch error to a set problem that names the host and
  `narsor-cli catalog-set forget-host-key <host>`. The previous generation
  stays in use (already true for any failure).
- `check_set_entry` uses the shared policy for `remote`.

**Patterns to follow:** existing `FakeFetcher` fixtures in `sync.rs` and
`crates/narsor-server/src/catalog_sets.rs`; `set_repository(root)` in the
integration tests.

**Test scenarios:**
- Covers AE1. Integration: a registration whose URL and set entry name a
  private-network `https` host passes the policy (no refusal before git
  runs). Change `a_url_beyond_the_policy_is_refused_before_git_runs` to use
  `http://`, `file://` and a disk path only.
- Change `a_set_entry_cannot_reach_a_credential_or_a_remote_the_owner_did_not_allow`:
  an internal `https` host and an SSH remote are accepted; `http://` is
  refused; the credential rule stays.
- Covers AE2. A fetch with a token-only secret file sends
  `x-access-token` and the token through the helper (existing fake-fetch
  path).
- Happy path: a user name and password secret reaches the helper as two
  lines.
- Covers AE3. Given a fetcher that returns the mismatch error, the set
  status problem names the host and the forget command, and the previous
  generation stays.
- Covers AE4. Replace `a_fetch_past_the_size_limit_is_stopped_and_its_folder_removed`
  with an integration test: a local set repository whose one commit holds
  a file larger than 100 MiB (zeros, which compress well) is fetched with
  the production limits, and the set is updated.
- Error path: a secret problem never contains the secret value (keep
  `a_failed_set_does_not_stop_another_and_its_problem_has_no_credentials`).

**Verification:** A local registration of a set on a private host reaches
git; `cargo test --workspace` is green.

---

### U4. Forget a recorded host key on the server

**Goal:** The instance owner can forget a host key that the server
recorded.

**Requirements:** R9

**Dependencies:** U3

**Files:**
- Modify: `crates/narsor-server/src/api/routes/control.rs`
- Modify: `crates/narsor-server/src/catalog_sets.rs`
- Modify: `crates/narsor-protocol/src/controller/catalog_set.rs`
- Modify: `crates/narsor-api-client/src/` (the catalog set client)
- Modify: `src/cli/catalog_set.rs`, `src/cli/catalog_set_text.rs`
- Test: `tests/integration/cli_catalog_set.rs`, in-crate tests of the
  route

**Approach:**
- A route under the catalog set routes, with the same permission as
  "update now". It removes every line for the host (and `[host]:port`) and
  writes the file atomically. It returns whether a key was found.
- `narsor-cli catalog-set forget-host-key <host>` calls it and prints a
  short result.

**Patterns to follow:** `POST /control/v1/catalog-sets/update` and its CLI
command.

**Test scenarios:**
- Happy path: forget a recorded host through the route removes its lines
  (`known_hosts.rs` covers the line matching, U2).
- Edge case: forget an unknown host → "no key was recorded", file
  unchanged.
- Integration: the CLI command reaches the route and prints the result.

**Verification:** After forget, the next fetch records the new key.

---

### Phase B: task clones and controller modes (R3, R5, R8–R10, R13–R16)

### U5. Controller host key store and scan before launch

**Goal:** Local and Kubernetes controllers record SSH host keys of task
remotes before launch, and give the runner the recorded keys and the
forget command text.

**Requirements:** R3, R8, R9, R10

**Dependencies:** U1, U2

**Files:**
- Create: `crates/narsor-controller/src/ssh_host_keys.rs`
- Modify: `crates/narsor-controller/src/local/paths.rs`
- Modify: `crates/narsor-controller/src/local/backend.rs`,
  `local/process.rs`, `local/container/mod.rs`
- Modify: `crates/narsor-controller/src/kubernetes/manifest.rs` and the
  Kubernetes backend launch path
- Modify: `crates/narsor-controller/src/local.rs` (`LocalCommand`:
  `ssh-host-key forget`)
- Modify: `crates/narsor-controller/src/main.rs` (the Kubernetes backend
  gets a controller-or-helper split like `LocalCli`, for
  `narsor-controller kubernetes ssh-host-key forget <host>`)
- Create: `src/cli/commands/ssh_host_key.rs` (wrapper, like
  `src/cli/commands/secret.rs`)
- Test: in-crate tests of `ssh_host_keys.rs`; backend tests in
  `local/backend.rs`

**Approach:**
- Applies only where Narsor owns the git setup (Docker, Kubernetes, and
  process mode for a remote server). Trusted process mode does no scan.
- For each SSH remote of the spec's git identities (U1 gives host and
  port), look up the store. When there is no key, run `ssh-keyscan` with a
  timeout and append the result with one atomic write. A scan failure is a
  transient launch error with a detail that names the host. A missing
  `ssh-keyscan` is a rejection that says to install OpenSSH.
- Pass to the runner only the lines for the task's hosts, and the forget
  command text of this controller.
- In the approve mode (U7), the scan runs only after the approval check,
  so an untrusted server cannot make the controller contact a host the
  user did not approve.
- Kubernetes: the store lives on the controller's state PVC.

**Test scenarios:**
- Happy path: a spec with an SSH remote and no recorded key → the scanner
  seam is called once, the store gets the lines, and the runner input has
  them.
- Edge case: a recorded key → no scan; a spec with only `https` → no scan
  and no host key input.
- Error path: a scan failure → a transient launch error naming the host;
  nothing is written.
- Edge case: two hosts, one recorded → only the other is scanned; the
  runner gets lines for both and none for other hosts in the store.
- Integration (approve mode): an unapproved address → no scan.

**Verification:** Host keys survive a controller restart (they are in the
state folder or PVC).

---

### U6. Runner clone with secret kinds and SSH in every mode

**Goal:** The runner clones `https` and SSH remotes with any secret kind,
checks host keys strictly, and removes the key before the agent starts.
Every mode delivers `git_credential`.

**Requirements:** R3, R4, R5, R7, R9; AE7 (with U7)

**Dependencies:** U2, U5

**Files:**
- Modify: `crates/narsor-runner/src/runner/init.rs` (`provision_git`)
- Modify: `crates/narsor-runner/src/runner/mod.rs`,
  `runner/cli.rs` (host key input)
- Modify: `crates/narsor-runner/src/runner/secrets.rs` (if needed)
- Modify: `crates/narsor-controller/src/local/process.rs` (deliver task
  secrets in process mode through a per-workload `secrets` folder and
  `--secrets-dir`; remove it with the workload)
- Modify: `crates/narsor-exec/src/workspace/provisioner.rs`
  (`clone_without_checkout` uses the shared policy)
- Test: `crates/narsor-runner/src/runner/init.rs` tests,
  `crates/narsor-runner/src/runner/session_tests.rs`,
  `crates/narsor-controller/src/local/process.rs` tests

**Approach:**
- `clone_without_checkout` checks the remote with the shared policy (the
  test override keeps local paths). The runner writes the given host key
  lines to a private file and uses `Strict`.
- The SSH key copy lives in the runner's private state, not in the
  agent's HOME or workspace, and it is removed before the agent starts.
- If the task has an SSH remote and the image has no `ssh`, fail with a
  problem that says the task image needs OpenSSH (the base image contract
  does not need `ssh` otherwise).
- Map the typed mismatch error to a launch problem that names the host
  and the forget command text from the controller.

**Execution note:** Start with a failing process-mode test: a repository
with `git_credential` gets its secret file.

**Test scenarios:**
- Happy path: a clone from a local bare repository with the test override
  still works (existing tests).
- Happy path: for an SSH remote with a key secret, the built git command
  has the Narsor SSH command with `StrictHostKeyChecking=yes` and the
  private known-hosts file; the key copy is removed after the clone.
- Error path: a remote `file:///x` without the test override is refused
  before git runs (R4 on a trusted controller).
- Error path: the mismatch error → a problem that names the host and the
  given forget command; no secret value.
- Integration: in process mode, a repository with `git_credential` gets
  the secret file, and the folder is gone after the workload is removed.
- Happy path: a Docker or Kubernetes clone with the user's access keeps
  the HOME's SSH config (no `-F /dev/null` in the built command).

**Verification:** `the_users_logins_are_credential_variables` stays green;
the runner's `0600` key copy is gone before the agent starts. The mounted
original secret is as readable as a token is today (see Risks).

---

### U7. Trust or approve mode for an untrusting controller

**Goal:** A local controller that serves a server on another machine
either trusts the server's addresses or makes each new address wait for a
local approval.

**Requirements:** R13, R14, R15, R16; F2; AE5, AE6, AE7

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-shared/src/config/settings.rs`,
  `crates/narsor-shared/src/config/local_controller.rs`
- Modify: `crates/narsor-controller/src/local.rs` (flag, setting,
  `LocalCommand::RepositoryAddress { List, Approve, Withdraw }`)
- Modify: `crates/narsor-controller/src/local/untrusted.rs`
- Create: `crates/narsor-controller/src/local/address_approvals.rs`
- Modify: `crates/narsor-controller/src/local/paths.rs`
- Modify: `crates/narsor-controller-runtime/src/backend.rs`
  (a waiting launch error kind), `controller.rs` (retry and report detail)
- Create: `src/cli/commands/repository_address.rs`
- Test: in-crate tests of `address_approvals.rs`, `untrusted.rs`,
  `controller.rs`; `crates/narsor-controller/src/local/backend.rs` tests

**Approach:**
- Read the mode from flag, environment and file (default `approve`). Show
  the mode in the remote control plane warning on stderr. The mode and
  pinned git access depend only on a remote control plane, not on
  `--accept-host-home`.
- A backend pre-launch check, called in `controller.rs::launch` right
  after the launch spec is fetched and before `issue_runner_credential`,
  applies the address rule. It uses the shared policy first (R4). In
  `trust` it accepts. In `approve` it compares the literal remote text
  with the approved list. An `https` remote with any user-info part is
  refused (a rejection, final). All unapproved addresses of the task are
  recorded as pending (once each, with one stderr line that shows the
  parsed host and port next to the literal address and the approve
  command), and the result is "waiting".
- The waiting result is a new progress state: no task loss, no runner
  credential, no provision, a retry after 10 s or when the approval file
  changes, and `report_status` with the detail text. `UntrustedServer`
  keeps the same rule in `checked_spec` as a second layer. Every launch
  checks again, so a withdrawn approval stops the next launch.
- The store keeps approved entries (address, time) and pending entries
  (address, first seen; newest 100). `approve` moves an address from
  pending to approved (or adds it); `withdraw` removes it; `list` shows
  both, each with its parsed host. Writes are atomic, `0600`.
- No server, API or wire path can write the store or the mode.

**Test scenarios:**
- Covers AE5. Approve mode: the first launch with
  `https://git.example.com/a.git` is the waiting kind and the address is
  pending; after `approve`, the launch passes; a later launch with the
  same address passes without waiting.
- Covers AE6. With `…/a.git` approved, `…/b.git` waits.
- Edge case (differential): with `https://host/a.git` approved,
  `https://host/a.git/`, `HTTPS://host/a.git` and `ssh://host/a.git` all
  wait.
- Covers AE7. Trust mode: an SSH remote on a private-network host passes
  with no wait.
- Error path: `https://u:secret@host/a` and `https://github.com@evil.example/a`
  in approve mode → a rejection that does not contain `secret`.
- Integration: while an address waits, the controller loop issues no
  runner credential and calls no provision (fake backend and fake
  server).
- Regression: with a remote control plane and `--accept-host-home`, the
  approve mode still applies.
- Edge case: more than 100 distinct pending addresses keep only the
  newest 100.
- Edge case: after `withdraw`, the next launch waits again; the store
  survives a reload from disk (restart).
- Integration: the waiting kind does not lose the task and the reported
  detail names the address (controller loop test with a fake backend).
- Regression: the other `UntrustedServer` checks (local folders,
  environment allowlist) still refuse in trust mode.

**Verification:** Replace `a_git_workspace_is_cloned_over_https_only` and
`a_git_workspace_on_this_machine_or_its_network_is_refused` with the new
mode tests; keep `a_refusal_does_not_show_the_remotes_credentials`.

---

### U8. OpenSSH in the images

**Goal:** The server, task-base and Kubernetes controller images can run
SSH for git.

**Requirements:** R1, R3 (dependency from origin)

**Dependencies:** None (needed before a real SSH use of U3, U5, U6)

**Files:**
- Modify: `dist/images/Dockerfile` (`openssh-client` in server,
  task-base and controller stages)
- Modify: `examples/catalog/runtime/components/base-tools.sh`

**Approach:** Add `openssh-client` with `--no-install-recommends`. The
controller image needs `ssh-keyscan` for U5.

**Test expectation:** none -- packaging only; the runner gives a clear
problem when `ssh` is missing (U6).

**Verification:** The images build; `ssh -V` and `ssh-keyscan` exist in
them.

---

### U9. Documentation

**Goal:** Every place that states the old rule describes the new one, in
one place per topic.

**Requirements:** all

**Dependencies:** U3, U4, U5, U6, U7

**Files:**
- Modify: `docs/user/catalogue.md` (URL forms, secret kinds, limits, host
  keys and forget)
- Modify: `docs/operations/server.md` (untrusting controller: modes,
  approval commands, host key store)
- Modify: `docs/user/local-docker.md` (image needs OpenSSH for SSH
  remotes)
- Modify: `docs/dev/architecture.md` (D100: replace with the new decision)
- Modify: `examples/catalog/catalog-sets.yaml.example`
- Modify: `deploy/site-profiles/*/manifests/task-egress.yaml` comments
  (port 22 example already present; check wording)
- Test: `tests/integration/docs_links.rs` (must pass)

**Approach:** Follow `docs/dev/writing-docs.md`: tables over prose; update
every old description.

**Test expectation:** none -- documentation; `docs_links` must pass.

**Verification:** No document still says "`https` only" or "100 MiB" for a
set fetch.

---

## System-Wide Impact

- **Interaction graph:** the shared remote policy is used by the server
  set fetch, the set registry, the runner clone and the local controller
  launch check. The secret kinds touch the server secrets folder, the
  controller token store and Kubernetes task Secrets.
- **Error propagation:** a set problem keeps the previous generation; a
  waiting launch is retried and reported as detail; a host key mismatch
  is final for that launch and names the forget command.
- **State lifecycle risks:** host key stores and the approval store use
  atomic writes. A key copy is removed on success and failure.
- **API surface parity:** new server route and CLI command (forget a set
  host key); new local CLI commands (`ssh-host-key`,
  `repository-address`). No wire type changes for queue reasons.
- **Unchanged invariants:** the set copy limits; one-commit set fetch;
  pinned git access, the credential scrub and the harness consent of an
  untrusting controller; `deny_unknown_fields` on registrations.

---

## Risks & Dependencies

| Risk | Mitigation |
|------|------------|
| A repository with a disk-path or `file://` remote on a trusted controller stops working (R4 now applies everywhere). | Clear refusal text that names the accepted forms; release note. |
| Trust on first use accepts a forged key at the first connection. | Accepted in the origin; the forget command and the mismatch problem make a later change visible. |
| `ssh-keyscan` from the controller sees a different network than the task. | Locally the host and container usually share routes; in Kubernetes the chart has no controller egress rule. Document it. |
| A large set fills the server volume. | Owner's responsibility (origin); the fetch step is still bounded in time. |
| An SSH private key is a stronger credential than a token, and the mounted original stays readable in the task container, as tokens are today. | The runner's copy is removed before the agent starts; a runner-only mount is a follow-up. Document that an SSH key secret should be a deploy key with read access only. |
| In process mode the agent runs as the same OS user and can read the controller token store. | Existing property of process mode (documented as insecure); unchanged. |
| The approval gate is a security control. | A security specialist reviews U1, U2 and U7 before release (learning of 2026-10-25). |
| Old clients and the new status detail. | Detail is free text in an existing field; no wire change. |

---

## Documentation / Operational Notes

- Release note: SSH remotes and private hosts are accepted; disk-path
  remotes are refused on all controllers; a remote-server controller now
  asks for an approval of each repository address unless the user chooses
  `trust`.
- Images must be rebuilt to get OpenSSH.

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-21-open-git-access-requirements.md](../brainstorms/2026-12-21-open-git-access-requirements.md)
- Related plan: [docs/plans/2026-12-19-001-feat-shared-catalog-sets-plan.md](2026-12-19-001-feat-shared-catalog-sets-plan.md)
- Security learning: [docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md](../solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md)
