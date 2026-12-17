---
date: 2026-12-18
topic: client-server-setting
---

# The Client's Server as a Configuration Setting (Remove the Connection Profile)

## Summary

The connection profile goes away: the `connection-profile export` and
`import` commands and the file `~/.config/narsor/connection.yaml`. The
address of the server that the clients connect to becomes an ordinary
setting, `client.server`, in `config.yaml`. One command sets up a client:
`narsor-cli auth login --server <URL>` signs the user in and saves the
address when the configuration has none yet.

---

## Problem Frame

To use a remote server without typing its address every time, the user has
two choices today:

- set `NARSOR_SERVER` in every shell, or
- get a connection profile from the operator (`connection-profile export`),
  copy the file, and run `connection-profile import`, which asks the user to
  trust the HTTPS origin and writes `~/.config/narsor/connection.yaml`.

`auth login --server <URL>` stores only the tokens. It does not remember the
address, so the next command without `--server` goes to the local daemon.

The profile solves a problem that `auth login` could solve by itself. It
adds an export step for the operator, a file to send, and an import step
with a trust question. The user already made that trust decision by typing
the URL and signing in through the browser. On the multi-user Kubernetes
platform every user has a different URL (`https://<user>.narsor.example.com`),
so the operator would need a separate file for each person. The installer
plan that introduced the profile (KTD4 in
`docs/plans/2026-10-29-2229-feat-linux-release-installer-plan.md`) expected
the frontend installer to import it. That was not implemented:
`narsor-cli init --role frontend` does not use the profile (verified in
`src/cli/init.rs`).

The address is also a second kind of configuration outside `config.yaml`.
`narsor-cli config show` cannot show it or its source.

Facts found in the code (verified):
- The resolver is `resolve_server` in
  `crates/narsor-api-client/src/api/connect.rs`: `--server` /
  `NARSOR_SERVER`, then the profile, then the local daemon. `narsor`,
  `narsor-cli` and `narsor-web` share it.
- The profile code is
  `crates/narsor-api-client/src/api/connection_profile.rs` and
  `src/cli/connection_profile.rs`. The error of `auth login` without an
  address names the profile (`src/cli/remote.rs`).
- Documentation that describes the profile: `docs/user/connecting.md`
  (section "A connection profile instead of a variable"),
  `docs/install/server.md` (step 6), `docs/user/cli.md` (command list).
- The section `server` of `config.yaml` belongs to `narsor-server`. Clients
  read only `server.state` and `server.catalog` from it
  (`docs/user/configuration.md`, "Section ownership").
- The configuration file is found by cascade (`--config`, then the user
  file, then `/etc/narsor/config.yaml`). The files are not merged: the file
  that wins shadows the others whole.

---

## Actors

- A1. Frontend user: runs `narsor`, `narsor-cli` or `narsor-web` on their
  computer against a remote server.
- A2. Server operator: runs a network server or the Kubernetes platform and
  tells users the server URL.

---

## Key Flows

- F1. First connection to a remote server
  - **Trigger:** A1 got the server URL from A2.
  - **Actors:** A1
  - **Steps:** A1 runs `narsor-cli auth login --server <URL>`. The sign-in
    and the ownership check work as today. When A1 is the owner at the end
    (the instance was theirs or the claim succeeded), the address is saved
    as `client.server`. A1 then runs `narsor` or
    `narsor-cli task list` without `--server`.
  - **Outcome:** Every client uses the saved server. No file was copied and
    no import was run.
  - **Covered by:** R4, R5, R6, R9

---

## Requirements

**Removal of the connection profile**
- R1. The commands `connection-profile export` and
  `connection-profile import` no longer exist.
- R2. The clients no longer read `connection.yaml`. An existing file is
  ignored without a message; no migration is done (see Key Decisions).
- R3. The documentation, the CLI help and the error messages no longer
  mention the connection profile. Step 6 of `docs/install/server.md` tells
  the operator to give users the server URL and points to
  `docs/user/connecting.md`.

**The `client.server` setting**
- R4. `config.yaml` has a new section `client` with the setting `server`:
  the HTTPS URL of the server that `narsor`, `narsor-cli` and `narsor-web`
  connect to. The three clients read this section. `narsor-server`, the
  controller and the runner do not.
- R5. The value follows the same rules as the address from `--server`
  today: `https://`, plain `http://` only for a loopback host, normalized
  the same way. An invalid value is a configuration error with the file and
  the key named, like every other setting.
- R6. The clients choose the server in this order: `--server`, then
  `NARSOR_SERVER`, then `client.server` (from its environment variable or
  the file, by the normal setting layers), then the local daemon.
- R7. `narsor-cli config show` shows `client.server` and its source like any
  other setting.

**Saving the address at sign-in**
- R8. `auth login --server <URL>` saves the URL as `client.server` after a
  successful sign-in, when the configuration in force has no
  `client.server`.
- R9. When no user configuration file exists and no system file exists,
  `auth login` creates the user file
  (`$XDG_CONFIG_HOME/narsor/config.yaml`, default
  `~/.config/narsor/config.yaml`) with only this setting.
- R10. When the user configuration file exists, `auth login` adds only
  `client.server`. Every other line, value and comment of the file stays as
  it was.
- R11. When the configuration in force already has a **different**
  `client.server`, `auth login` does not change it. It prints that the
  saved server is another one and which one it is.
- R12. When no user file exists but `/etc/narsor/config.yaml` does,
  `auth login` does not create the user file (it would shadow the whole
  system file). It prints how to set `client.server` by hand.
- R13. `auth login` saves nothing when the address came from
  `NARSOR_SERVER`: a user who sets the variable wants to work with
  variables.
- R14. `auth login` saves the address only when the user is the owner of
  the instance at the end of the command (`Owner: yes`: the instance was
  already theirs, their owner value matched, or the claim in this command
  succeeded). Nothing is saved when the sign-in fails, when the instance
  belongs to another identity, when the claim fails, or when the user skips
  the claim code. The user stays signed in as today; only the address is
  not saved.
- R15. `auth login` without `--server` and without `NARSOR_SERVER` signs in
  to `client.server`. When that is also unset, the error names `--server`,
  `NARSOR_SERVER` and `client.server`.

**Sign-out and setup**
- R16. `auth logout` only signs the user out. It does not change or remove
  `client.server`.
- R17. `narsor-cli init --role frontend` asks for nothing new. At the end it
  prints the next step: `narsor-cli auth login --server <URL>`.

---

## Acceptance Examples

- AE1. **Covers R8, R9, R6.** Given a computer with no configuration file,
  when the user runs `auth login --server https://a.example.com` and signs
  in, `~/.config/narsor/config.yaml` exists with `client.server` set to
  that URL, and `narsor-cli task list` without `--server` goes to
  `https://a.example.com`.
- AE2. **Covers R10.** Given a user file with `tui` settings and comments
  and no `client.server`, when the user signs in with `--server`, the file
  keeps its settings and comments and has `client.server` added.
- AE3. **Covers R11.** Given `client.server: https://a.example.com`, when
  the user runs `auth login --server https://b.example.com`, the user is
  signed in to `b`, the configuration still says `a`, and the output says
  that the saved server is `a`.
- AE4. **Covers R12.** Given only `/etc/narsor/config.yaml`, when the user
  signs in with `--server`, no user file is created and the output shows how
  to set `client.server`.
- AE5. **Covers R13.** Given `NARSOR_SERVER=https://a.example.com` and no
  `--server`, when the user signs in, the configuration file does not change.
- AE6. **Covers R14.** Given the user cancels the browser sign-in, when
  `auth login --server` ends, the configuration file does not change.
- AE9. **Covers R14.** Given an instance owned by another identity, when
  the user signs in with `--server`, the output shows `Owner: no` and the
  reason, the user is signed in, and the configuration file does not change.
- AE10. **Covers R14.** Given an instance without an owner, when the user
  signs in with `--server` and presses Esc at the claim code, nothing is
  saved; when the user runs `auth login --server` again and the claim
  succeeds, the address is saved.
- AE7. **Covers R16.** Given a saved `client.server`, when the user runs
  `auth logout`, the stored login is gone and `client.server` is unchanged.
- AE8. **Covers R6.** Given `client.server: https://a.example.com`, when the
  user runs a command with `NARSOR_SERVER=https://b.example.com`, the
  command goes to `b`.

---

## Success Criteria

- A frontend user connects to a remote server with one command,
  `auth login --server <URL>`, and later commands need no address.
- The operator gives users only a URL. No file is exported or sent.
- The address is visible in `config show` together with every other
  setting.
- The planner does not need to decide which file `auth login` writes, when
  it writes, or what happens with an existing or different value: R8–R15
  and AE1–AE6 answer that.

---

## Scope Boundaries

- Changing or removing a saved `client.server` (a command such as
  `auth login --save` or `config set`). The user edits the file by hand.
- Migration of existing `connection.yaml` files. The file is ignored;
  the release notes mention it.
- How tokens are stored on the user's computer (keyring, DPoP, a local
  proxy). See `docs/follow-ups/2026-12-18-client-token-storage.md`.
- Removing or renaming `NARSOR_SERVER`.
- Changes to the sign-in flow or the ownership check of `auth login`.

---

## Key Decisions

- Remove the profile instead of keeping it next to the new setting: the
  import does only what `auth login --server` now does, and a second way to
  set the same thing is carrying cost without a user.
- `client.server` instead of `server.url`: the section `server` belongs to
  the daemon, and a third client exception there would read like the
  daemon's own public address (next to `server.observer.server_url`). The
  existing section `cli` is read only by `narsor-cli`, but `narsor` and
  `narsor-web` need the value too.
- `auth login` writes the configuration, not `init`: the user must not run
  two commands to set up a client.
- Save only when the value is missing: changing a saved server is a
  separate decision with its own risks (a typo in `--server` would silently
  move every client), and it is out of scope.
- Save only for an instance the user owns: a client can work only with an
  instance it owns, so saving another person's instance (or a wrong URL)
  would make every later command fail with `403`.
- Never create a user file that shadows `/etc/narsor/config.yaml`: the
  cascade does not merge files, so a one-line user file would silently
  switch off every system setting.
- No migration of `connection.yaml`: the feature is recent and has few
  users. Accepted consequence: a user with an imported profile on a
  `frontend` installation (no `narsor-server`) gets the local-daemon start
  error after the update, not a hint about the profile.

---

## Dependencies / Assumptions

- The configuration layer can add a section read by several programs, as
  it does for `server.state` (verified as a pattern; the new section itself
  is new work).

---

## Outstanding Questions

### Deferred to Planning

- [Affects R10][Technical] How to add one key to a user file without
  losing comments and formatting (a targeted text edit or a YAML library
  that keeps comments).
- [Affects R8][Technical] Where `auth login` checks the configuration in
  force: the shared cascade, so that `--config` and `NARSOR_CLIENT__SERVER`
  count as "already set".
- [Affects R4][Technical] Whether `narsor-cli init` writes an empty or
  commented `client` section with its `Env:` comment, like other sections.
