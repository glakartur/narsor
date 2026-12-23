# Conductor chat: security notes

This page belongs to the conductor chat mode (D90 in
[`architecture.md`](architecture.md)). Read it before you change the
permission setup, the operation socket or the repository operations.

## What the isolation is

In chat mode the conductor runs on `claude-code` or `codex` with its own
directory (`conductor-work/`) as the working directory. Four things limit it:

- **Permission rules or a sandbox of the harness.** Claude Code gets
  `acceptEdits` mode, an allow-list (`Read`, `Glob`, `Grep`, `Edit`, `Write`,
  `Bash(git:*)`, `mcp__narsor__*`), `--strict-mcp-config`, and `deny` rules.
  The rules refuse `Edit` and `Write` in the readable directories and the
  workspace repositories. They refuse `Read` in the internal part and in the
  private home. Codex gets `--sandbox workspace-write`.
- **The task's git access, nothing more.** The conductor runs as the same
  user, in the same workload, as the workflow agents, so it gets the same
  git access: a repository's `git_credential`, written into the workspace
  repositories and its own clones (D105 in `architecture.md`). The
  repository operations still use the runner's access. The MCP token is
  valid for one turn and one task.
- **Operations that the runner checks.** The helper takes no decision. The
  runner checks every call against live state. Only six operations exist.
- **A workspace check.** The runner compares each workspace repository
  before and after a turn (`conductor/workspace_watch.rs`). A change that no
  agent pass explains gives a `notice` in the chat.

This is not OS-level isolation. The residual risks follow.

## Chat mode: residual isolation risks

These risks are open. A security review of the repository operations
(`workspace/conductor_repos.rs`) and of the permission setup
(`conductor/chat_mode.rs`) is mandatory before release.

### Writes and reads that the rules do not stop

- **claude-code `Bash(git:*)`.** It runs wherever the user can write. The
  conductor can write to a workspace repository with `git -C <path>`. It can
  read internal files with a command such as `git diff --no-index`. Path rules
  for `Edit`, `Write` and `Read` do not cover a command that the `Bash` rule
  allows.
- **On claude-code the isolation is advisory.** `Bash(git:*)` also allows
  `git -c alias.x='!command' x`, which runs any command as the runner user.
  Until OS-level isolation exists, the conductor can do what the runner user
  can do. That includes reading credentials in the runner's environment and
  home. The path rules and the workspace check do not stop this.
- **Claude `deny` rules do not cover MCP servers.** Only the runner can
  authorize an operation. The helper must stay without logic.
- **Codex limits writes and the network, not reads.** The sandbox lets the
  conductor read the whole disk. `disallowed_tools` is not enforced on codex:
  the harness has no such rules, and the adapter ignores them.
- **The conductor reads what it should treat as data.** Repository text and
  agent text can hold injected instructions. The two task changes are narrow
  and checked. Push and merge request accept only new branches.
- **The readable part holds the whole execution directory.** That includes
  `context.json`, which holds the variables of the task.

### The workspace check

- A git call of the check that times out can make it report a false
  "changed".
- It only detects. It cannot attribute a change. A change that an operator or
  another process made in that time looks the same as one the conductor made.
- It compares stat data (size, mode and modification time) and the index. A
  file edited to the same size within the resolution of the clock is missed.
- It does not run when a pass held the execution at the start or the end of
  the turn, or when events of a pass appeared in the turn. The skip is logged.

### Repository operations

- **Branch squatting.** The rule "no push to a branch the task works on"
  covers only the branches the task has at the time of the call. The conductor
  can push a new branch that the task creates later.
- **An operation outlives its turn.** The turn token is checked when a call
  arrives. A repository operation that is running goes on after the token is
  revoked. A deadline that cancels a clone can leave a half-made clone
  directory in the conductor's directory.

### Secrets

- **The codex MCP token is in `-c` argv for one turn.** Codex takes MCP
  servers only through inline `-c` values. Other processes of the host can
  read the token while the turn runs. It is revoked when the turn ends (the
  value is dropped, a panic included), and it is valid for one task.
- **On claude-code the token is in a private file.** The MCP config is a file
  with mode 0600 in a directory with mode 0700 in the internal part. The
  file is deleted when the run ends. The token is not in argv.
- **The repository credential is in the conductor's reach.** Through
  `Bash(git:*)` the conductor can fetch and push with a repository's
  `git_credential`, to any branch the secret may push, also branches the
  task works on. The rules of `repo_push_branch` do not apply to such a
  push. The branch protection on the git host is the only limit.
- **Forge tokens.** `GH_TOKEN` and `GITLAB_TOKEN` reach git only through a
  one-shot credential helper (`NARSOR_REPO_TOKEN` in the environment of the
  git process). A token goes only to `github.com`, `gitlab.com` and the hosts
  that `GH_HOST` and `GITLAB_HOST` name.

### The operation socket

- **A window at the process umask.** The socket is created at the umask of the
  process, then `chmod 0600` runs. A local process can connect in between.
  Such a process still needs a valid token. The socket is in `narsor/` or in a
  private directory (mode 0700).
- **Tokens are bearer secrets.** Any process that reads the token of a running
  turn can call the operations of that turn.

### Push from a clone that the conductor controls

- **Check-then-use (TOCTOU).** `check_clone_internals` refuses alternates
  files, linked worktrees and symlinks in `objects`, `refs`, `HEAD` and
  `packed-refs`. The conductor can change the clone between that check and
  the fetch of its `HEAD` into the mirror. The fetch runs with hardened
  options, and git never uses the clone's configuration or hooks. OS-level
  snapshot or `openat` isolation of the clone is deferred.
- **The new branch rule is checked twice.** The runner reads the remote
  before the push. The push uses a lease that expects the ref to be absent,
  so the remote refuses atomically if the branch appeared in between.
- **`GitAccess::User` applies the user's git configuration.** On a local host
  the push and the clone use `~/.gitconfig`, credential helpers and
  `insteadOf` rules of the user. This is by design (it is what makes private
  repositories work). A rule in that file reaches every remote the runner
  contacts for the conductor. `GitAccess::PinnedOnly` uses none of it.

### Migration

- **Downgrade, then upgrade, loses state.** State that an older binary wrote
  while it ran (after a downgrade) can be dropped when the newer binary reads
  the storage again.
- **The move of the legacy layout relies on exclusivity at start-up.** The
  move out of the execution directory (see `docs/operations/updates.md`) is
  safe only while no other process writes there. The runner lock gives that
  while the runner starts. A process that writes to the execution directory
  during the move is not excluded. The move does not follow symlinks, and it
  removes links and hard-linked files in the moved trees.

### Not verified against live software

- **The forge REST client** (`RestChangeRequests`) was tested only through a
  trait seam. It was not run against GitHub or GitLab.
- **The permission-rule syntax of Claude Code and the MCP syntax of Claude and
  Codex** were not verified against live CLIs. This covers the `//` path
  rules, `--mcp-config`, `--strict-mcp-config`, `-c mcp_servers.<name>.*` and
  a codex sandbox that must let the MCP helper reach the socket.
- **Manual smoke tests are required before release,** on a host with a real
  login:
  - a `claude` chat session with `--resume`, a prompt on stdin and
    `--mcp-config`;
  - a `codex` chat with the MCP server.

## Deferred follow-up work

- OS-level isolation of the conductor: a separate UID, read-only bind mounts,
  or a namespace sandbox. It closes the `Bash(git:*)` and codex read risks.
- Codex session resume in chat mode, after a live check that
  `codex exec resume` keeps the opening prompt.
- The O(n^2) cost of `ConductorStore::append_chat` (each append reads and
  parses the whole chat). Operation entries make chats longer.
- A task-scoped CLI over the same socket, for harnesses without MCP.
- Chat mode on opencode and GitHub Copilot. Neither can limit where the
  conductor writes, and Copilot ignores its sandbox setting.
