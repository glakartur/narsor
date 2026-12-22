---
date: 2026-12-21
topic: open-git-access
---

# Git access to any host: catalog sets and task clones

## Summary

Narsor fetches catalog sets and clones task repositories from any host,
private networks included, over `https` or SSH, with a token, a user name
and password, or an SSH key. A set fetch still gets only the one commit of
its ref, with no size limit. The only remaining gate is for a controller
on a user's own computer that serves a server on another machine: by
default, its user approves each new repository address on that computer.

---

## Problem Frame

A team wanted to register a catalog set kept on its own git host. The host
is on the company's private network. Narsor refuses it:

- The server fetches a set only from an `https://` URL that names a host
  beyond this machine and its private network.
- A repository entry of a set (its `remote`) has the same rule, so a set
  whose repositories live on that host is also refused, one step later.
- The fetch secret is an HTTPS token only. A host that gives access by
  user name and password, or by an SSH key, cannot be used.
- A fetch stops when the fetched repository passes 100 MiB, although only
  one commit is fetched and only the listed files are copied.
- Tasks clone over `https` only and have no SSH at all.

The team cannot use the set without a change in Narsor. The rule was made
for one case: a controller on a user's computer that serves a server on
another machine, which the user does not trust (see
`docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md`).
There, the server could use the user's computer to reach the user's local
network. In every other case the server and the machine that runs git are
one trusted system, and the rule protects nothing.

---

## Actors

- A1. Instance owner: registers catalog sets, gives the fetch secrets, and
  owns the server and its catalogue.
- A2. Set author: keeps the set file and its repository entries in the set
  repository.
- A3. Narsor server: fetches the registered sets.
- A4. Controller user: runs a controller on their own computer that serves
  a server on another machine, and decides what that server may make their
  computer clone.

---

## Who runs git, and who decides

| Git runs on | For | Who decides what is cloned | Gate |
| --- | --- | --- | --- |
| The server | a set fetch | A1 (registration), A2 (set file) | none |
| The server's own controller, Docker, Kubernetes | a task clone | A1, A2 | none |
| A controller on A4's computer, serving a server on another machine | a task clone | A1 and A2, not A4 | A4 chooses: trust the server, or approve each new repository address (default) |

---

## Key Flows

- F1. Register a set on a private host with an SSH key
  - **Trigger:** A1 wants a set from a git host on a private network.
  - **Actors:** A1, A3
  - **Steps:** A1 puts an SSH private key in the server's secrets, and
    registers the set with an SSH URL and the secret name. A3 fetches the
    set. At the first connection to the host, A3 records the host's key.
  - **Outcome:** The set items are usable. Later fetches check the host
    key against the recorded one.
  - **Covered by:** R1, R6, R7, R9, R11

- F2. A task on an untrusting controller needs a new repository
  - **Trigger:** A task starts on A4's controller and needs a repository
    address that A4 has not approved.
  - **Actors:** A4
  - **Steps:** The task waits and shows the address it needs. A4 sees it
    on their computer and approves the address there. The task starts.
  - **Outcome:** The repository is cloned. The next task that needs the
    same address does not wait. If A4 does not approve, the task keeps
    waiting and nothing is cloned.
  - **Covered by:** R4, R5, R13, R14, R15

---

## Requirements

**Hosts and protocols**
- R1. A set fetch accepts an `https://` URL and an SSH remote (`ssh://` or
  `user@host:path`) that names any host, including a private network and
  this machine.
- R2. A repository entry of a set accepts the same remotes as R1.
- R3. A task clone accepts the same remotes as R1, in every work mode
  (process, Docker, Kubernetes) and for every repository, local or from a
  set.
- R4. Plain `http://`, `file://`, a path on the disk and the `ext::`
  transport stay refused everywhere.

**Credentials**
- R5. A secret for git access is one of: an HTTPS token, a user name and
  password, or an SSH private key. This holds for the fetch secret of a set
  and for a repository's `git_credential`.
- R6. A fetch secret that holds only a token keeps working as today, with
  no change to the registration or the secret.
- R7. No secret value appears in a message, a log, a status or a refusal.

**SSH host keys**
- R8. The first connection to an SSH host records the host's key, with no
  configuration by any person.
- R9. Later connections check the host's key against the recorded one. A
  different key stops the fetch or the clone with a problem that names the
  host and the one command that forgets the recorded key.
- R10. Recorded host keys survive a restart of the server, of the
  controller and of a Kubernetes Pod.

**Set fetch**
- R11. A set fetch gets only the one commit of the registered ref, with no
  history.
- R12. A set fetch has no limit on the repository size. It keeps a time
  limit, so that a fetch that hangs does not block the other sets.

**A controller that serves a server on another machine**
- R13. A4 chooses one of two modes on their own computer: trust the server,
  or approve each repository address. The default is to approve. The server
  cannot choose or change the mode.
- R14. In the approve mode, a task that needs an address A4 has not
  approved waits, and shows the address. Any address that differs from an
  approved one is a new address, public hosts and `https` included.
- R15. A4 approves an address only on their own computer, never through
  the server, its web UI or its API. An approval is kept across restarts,
  and A4 can list and withdraw approvals.
- R16. In the trust mode, the controller clones every address the server
  sends, as the server's own controller does.

---

## Acceptance Examples

- AE1. **Covers R1, R2.** Given a set registered with an `https` URL on a
  private-network host, and a set file whose repository entries name the
  same host, when the set is fetched, the set and its repositories have no
  problem.
- AE2. **Covers R6.** Given a set registered before this change with a
  token secret, when the server is upgraded, the next fetch works with no
  change by A1.
- AE3. **Covers R9.** Given a recorded key for an SSH host, when the host
  shows a different key, the fetch fails, the previous copy of the set
  stays in use, and the set status names the host and the command that
  forgets the key.
- AE4. **Covers R12.** Given a set repository whose one commit is larger
  than 100 MiB, when the set is fetched within the time limit, the set is
  updated.
- AE5. **Covers R13, R14, R15.** Given a controller in the default mode,
  when the server sends a task that needs `https://git.example.com/a.git`
  for the first time, the task waits. After A4 approves the address on
  their computer, the task starts, and a later task with the same address
  does not wait.
- AE6. **Covers R14.** Given an approved `https://git.example.com/a.git`,
  when a task needs `https://git.example.com/b.git`, it waits for approval.
- AE7. **Covers R16.** Given a controller in the trust mode, when the
  server sends a task that needs an SSH remote on a private-network host,
  the task clones it without waiting.

---

## Success Criteria

- A team registers a set kept on a private git host, with a token, a user
  name and password, or an SSH key, and uses its items and repositories
  with no change in Narsor and no host key configuration.
- A large set repository does not fail only because of its size.
- A user who connects their own computer to another person's server is
  never cloned from an address they did not accept, unless they chose to
  trust that server.
- Planning can define the secret kinds, the host key store and the
  approval mode without inventing product behavior.

---

## Scope Boundaries

- No approval of the contents of a set or of its changes. Trust in the
  contents stays in the set repository: protect the ref, or pin a tag or a
  commit (unchanged from
  `docs/brainstorms/2026-12-19-shared-catalog-sets-requirements.md`).
- No change to the history of a task clone. Only a set fetch is limited to
  one commit; an agent usually needs the history of its repository.
- No change to the copy limits of a set (files and bytes of the listed
  items). They bound what reaches the catalogue, not the repository size.
- No configured `known_hosts` file and no host key pinning by a person.
- No SSH key with a passphrase, and no SSH agent.
- No change to when a Kubernetes server reads `catalog-sets.yaml` (at the
  start of its Pod).

---

## Key Decisions

- Remove the host and protocol rule instead of adding an allowlist: where
  the server and the machine that runs git are one trusted system, the rule
  protects nothing and only blocks work.
- Binary trust for a controller that serves another machine's server:
  either it trusts the server and its catalogue fully, or its user approves
  every new repository address. No partial rule by network or protocol.
- Approval only on the controller's computer: a server that is not trusted
  could forge an approval given through it.
- Default to approve: a user gives another person's server access to their
  computer only by a deliberate choice.
- Trust on first use for SSH host keys: no configuration step, at the cost
  of an unchecked first connection.
- No size limit for a set fetch, but a time limit stays: one commit of a
  large repository is acceptable; a fetch that never ends is not. A large
  repository can fill the server's volume; that is the instance owner's
  responsibility.

---

## Dependencies / Assumptions

- The server, the controller and the task image can run SSH for git.
  Unverified for the server and task images.
- A Kubernetes server Pod can reach private-network hosts: the chart has no
  egress rule for the server Pod (verified in
  `deploy/helm/narsor-instance/templates/networkpolicies.yaml`), but the
  cluster's network must route to the host.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R5][Technical] How a secret says its kind (token, user name and
  password, SSH key): its format, a field of the registration, or both.
- [Affects R5, R3][Technical] How an SSH key reaches a task in each work
  mode (process, Docker container, Kubernetes Pod) without reaching the
  agent's own environment.
- [Affects R8, R10][Technical] Where recorded host keys live in each mode,
  and the command that forgets one.
- [Affects R12][Technical] The time limit of a set fetch, and whether the
  owner can configure it.
- [Affects R13, R15][Technical] The setting that chooses the mode, and the
  command that lists, approves and withdraws addresses; how the waiting
  task tells the server why it waits.
- [Affects R3, R16][Technical] Which current checks of the controller's
  launch rules change (remote check, allowed git protocols), and which stay
  (no user git setup, no inherited credentials).
- [Affects all][Technical] Whether delivery splits into two steps: set
  fetch first (R1, R2, R5–R12), then task clones and the controller modes
  (R3, R13–R16).
