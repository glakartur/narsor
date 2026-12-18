---
title: "feat: The client's server as the client.server setting (remove the connection profile)"
type: feat
status: completed
date: 2026-12-18
origin: docs/brainstorms/2026-12-18-client-server-setting-requirements.md
---

# feat: The client's server as the `client.server` setting

## Summary

Remove the connection profile (`connection-profile export|import`,
`~/.config/narsor/connection.yaml`) and add a configuration setting,
`client.server`, that `narsor`, `narsor-cli` and `narsor-web` read.
`narsor-cli auth login --server <URL>` saves the URL as `client.server` when
the user owns the instance at the end of the command and the configuration
has no value yet. The plan has five units: a shared URL rule, the new
setting, the resolver and the profile removal, saving at sign-in, and the
documentation and onboarding texts.

---

## Problem Frame

See origin: `docs/brainstorms/2026-12-18-client-server-setting-requirements.md`.
`auth login --server` stores only tokens, so later commands go to the local
daemon unless the user sets `NARSOR_SERVER` or imports a profile file. The
profile adds an export, a file transfer and an import with a trust question,
and the address is not visible in `config show`.

---

## Requirements

Carried from the origin document (R1–R17, AE1–AE10):

- R1–R3: remove the commands, stop reading `connection.yaml`, remove every
  mention from docs, help and errors; `docs/install/server.md` step 6 tells
  the operator to give users the URL.
- R4–R7: new section `client`, setting `server`; same URL rules as
  `--server`; `config show` shows it. Order for `narsor` and `narsor-cli`:
  `--server` → `NARSOR_SERVER` → `client.server` → local daemon.
  **`narsor-web` exception:** it has no `--server` and never read
  `NARSOR_SERVER`; its order is `web.upstream` (when set in a file or the
  environment) → `client.server` → local daemon.
- R8–R15: `auth login` saves the URL under the conditions of the origin
  (missing value, owner at the end, address not from `NARSOR_SERVER`, no
  user file that would shadow `/etc/narsor/config.yaml`, comments kept).
- R16: `auth logout` does not touch `client.server`.
- R17: `init --role frontend` prints the next step.

---

## Scope Boundaries

- No command changes or removes a saved `client.server` (origin scope).
- No migration of `connection.yaml`; the file is ignored without a message.
- Token storage is out of scope (`docs/follow-ups/2026-12-18-client-token-storage.md`).
- `NARSOR_SERVER` keeps its meaning. `narsor-web` does not start to read
  `NARSOR_SERVER`.
- The sign-in flow and the ownership check do not change.

### Deferred to Follow-Up Work

- Release notes entry about the ignored `connection.yaml`: written when the
  release is cut (the repo has no changelog file to edit in this change).

---

## Context & Research

### Relevant Code and Patterns

- `crates/narsor-api-client/src/api/connect.rs` — `resolve_server` (flag/env,
  then profile, then local) and `connect`.
- `crates/narsor-api-client/src/api/connection_profile.rs`,
  `src/cli/connection_profile.rs`, `src/cli/mod.rs` (`ConnectionProfile`
  command, `ConnectionProfileCommand`, dispatch) — removed.
- `crates/narsor-api-client/src/api/client.rs` — `normalize_base_url`
  (`pub(crate)`) and a private `is_loopback_host`.
- `crates/narsor-shared/src/config/security_validation.rs` — public
  `is_loopback_host` and `parse_issuer` (the home for the shared URL rule).
- `crates/narsor-shared/src/config/settings.rs` — `Section`, `SettingKey`
  registry (key, legacy key, sensitivity, built-in, list/duration flags).
- `crates/narsor-shared/src/config/file.rs` — per-setting validation
  (`WebUpstream` and `OidcIssuer` arms are the closest patterns).
- `crates/narsor-shared/src/config/scope.rs` — `Scope::CLI`, `TUI`, `WEB`.
- `crates/narsor-shared/src/config/cascade.rs` — `CandidateKind`
  (`Flag`/`User`/`System`), `Resolution::winner`, `user_config_dir`,
  `ConfigCascade::with_dirs` (test seam).
- `crates/narsor-shared/src/config/resolve.rs` — `Resolved::source`,
  `Resolved::file`.
- `src/cli/remote.rs` — `server_target`, `login_target`, `login_command`,
  `claim_after_login` returning `ClaimStepOutcome::{Owner, NotOwner, NotClaimed}`,
  `logout_command`.
- `src/cli/observer_effect.rs` — `effect_client` expects the server from
  `NARSOR_SERVER` only.
- `src/cli/mod.rs` and `src/bin/narsor.rs` — `--server` with clap
  `env = "NARSOR_SERVER"`; both build the target through
  `remote::server_target`, after the configuration is resolved.
- `crates/narsor-web/src/main.rs`, `crates/narsor-web/src/settings.rs` —
  `narsor-web` takes its server from `web.upstream` only (it does **not** use
  `resolve_server`, contrary to the origin's "verified" fact).
- `src/cli/init.rs` — commented-default table, `render_group` (a group with
  no written values is rendered as a commented `# client:` header),
  `replace_file` (always `0600`, refuses non-regular files) and
  `write_new_atomic`, frontend role.
- `crates/narsor-admin/src/commands/add.rs` — onboarding text that prints
  `export NARSOR_SERVER=<url>` + `narsor-cli auth login` (asserted in
  `crates/narsor-admin/src/commands/tests.rs`).
- Tests: `tests/integration/auth_login.rs` (fake issuer, public `login` and
  `claim_after_login`), `tests/integration/config_file.rs`,
  `config_resolve.rs`, `config_show.rs`, `docs_links.rs`,
  `tests/integration/cli_conductor.rs` (builds `ServerTarget` literally).

### Institutional Learnings

- `docs/dev/writing-docs.md` — one place per topic, update every old
  description, keep `docs_links` passing.

---

## Key Technical Decisions

- **The URL rule moves to `narsor-shared`.** `normalize_base_url` moves to
  `crates/narsor-shared/src/config/security_validation.rs` as
  `normalize_server_url` and uses the existing public `is_loopback_host`
  there. `narsor-api-client` calls it and drops its private copy. The
  validator of `client.server` calls the same function, so the file, the
  environment variable and `--server` follow one rule (R5). The stored value
  is the normalized URL.
- **Empty means unset; "already set" means non-empty.** `client.server` has
  an empty built-in value, like `server.oidc.*`. An empty value in a file
  (`server: ""`, which a user gets by uncommenting the `init` default) is
  also unset. For R8/R11, "already set" means the resolved value is
  non-empty, whatever its source (file or `NARSOR_CLIENT__SERVER`). This
  uses the cascade the clients use, so `--config` and the environment count.
- **`client` joins the client scopes.** `Scope::CLI`, `Scope::TUI` and
  `Scope::WEB` read `Section::Client`. `SERVER`, `RUNNER` and `CONTROLLER`
  do not (R4).
- **The target carries a server origin.** `ServerTarget` gets a
  `server origin` (`Flag`, `Env`, `Config`; default for struct literals).
  `--server` loses the clap `env = "NARSOR_SERVER"` attribute (its help text
  still names the variable). The caller reads `NARSOR_SERVER` from the
  process environment and `client.server` from `Resolved` and passes both to
  `server_target`, which stays a pure function of the three values. This
  tells the flag from the variable (R13) without `ArgMatches`.
  `resolve_server` becomes a plain read of the target; the profile lookup is
  removed (R2, R6).
- **Observer scripts keep their contract.** `effect_client` accepts the
  server only when its server origin is `Env` or `Flag`; a `Config` origin
  gets the existing "NARSOR_SERVER is not set" error, so a run token never
  goes to the saved server.
- **`narsor-web` reads `client.server` only when `web.upstream` is not set.**
  `web.upstream` is narsor-web's own setting and keeps priority when it has
  a file or environment source. When its source is `built-in` and
  `client.server` is non-empty, the upstream is `client.server`. The override
  happens in `WebSettings::from_config` before `parse`, so `web.token:
  passthrough` with a built-in `web.upstream` and a set `client.server` is
  accepted. The startup line names the source:
  `narsor-web: <page> → <url> (client.server) …`.
- **Text edit, not a YAML rewrite.** `serde_yaml` drops comments, so R10 uses
  a line-based edit on the winning file:
  - a top-level `client:` block whose `server:` line has an empty value
    (`server: ""`, `server: ''`, `server:`) → replace that line's value;
  - a top-level `client:` block (only a comment after the colon) without a
    `server:` key → insert `server: <url>` directly below `client:`,
    indented like the first child line or by two spaces;
  - no top-level `client:` key (this includes the commented `# client:`
    header that `init` writes) → append `client:` and `  server: <url>` at
    the end of the file (add a newline first when the file does not end in
    one); the commented template stays as it is;
  - any other form (flow mapping, anchor, non-empty value) → no edit; print
    the lines to add by hand.
  The URL is written double-quoted. After the edit, parse the new text with
  the configuration parser in `Scope::CLI`. Write it only when the parse has
  no error that the original text did not already have and `client.server`
  equals the URL. The equality check is the guard against a malformed edit.
- **Which file `auth login` writes.** From the CLI's resolved cascade
  (`Resolved::file().winner`):

  | Winner | Action |
  |---|---|
  | none | create the user file (`user_config_dir()/config.yaml`; parent created `0700` when missing, never chmod an existing one; file created with `create_new`, `0600`) with only the `client` section (R9) |
  | `User` or `Flag` (`--config`) | text edit of that file (R10) |
  | `System` | no write; print how to add `client.server` to the system file (R12). Never suggest a user file: it would shadow the system file |

- **Symlinks and ownership.** A winning path that is a symlink is resolved
  to its target; the edit writes the target atomically (dotfile managers
  keep working). The target must be a regular file owned by the current
  user; otherwise no write and the manual instruction. The temporary file
  gets the permission bits of the existing file before the rename, so
  `replace_file` gains a mode parameter (or a sibling helper) instead of a
  hard-coded `0600`.
- **Saving never fails the sign-in.** A failed save (no config dir, write
  error, an unsupported form) prints one line with the reason and the lines
  to add by hand. The exit code stays the one of the sign-in and claim
  (R14: "the user stays signed in").
- **When to save** (server origin `Flag` only; `Env` and `Config` never save
  and never print a save notice):
  1. `client.server` is set to another URL → print
     `The saved server is <url>; it was not changed.` whatever the claim
     outcome (R11).
  2. `client.server` is set to the same URL → nothing.
  3. Unset, and the claim step ended with `ClaimStepOutcome::Owner` → save
     per the file table and print `Saved the server <url> in <path> (client.server).`
  4. Unset, and `NotOwner` / `NotClaimed` → nothing (R14).
- **Testable save step.** A public function in a new module
  (`src/cli/client_server.rs`) takes the server origin, the claim outcome,
  the URL, the resolved `client.server` value, the cascade `Resolution`, the
  user config dir as an explicit `Option<&Path>`, and the output writer.
  `login_command` calls it with `user_config_dir()`. Tests call it directly.
- **`init` writes a commented `client.server`.** Add it to the
  commented-default table of `src/cli/init.rs` with an empty default and a
  description. The frontend role prints
  `Next: narsor-cli auth login --server <URL>` (R17).
- **Onboarding texts use `--server`.** `narsor-admin add`,
  `docs/install/kubernetes.md` and the claim step of `docs/install/server.md`
  print `narsor-cli auth login --server <url>` instead of
  `export NARSOR_SERVER=<url>` + `auth login`; with the variable, R13 would
  never save the server for these users.

---

## Open Questions

### Resolved During Planning

- Comment-preserving edit (R10): targeted line edit with a parse check.
- Where "already set" is checked (R8): the resolved CLI configuration, by a
  non-empty value.
- `init` and the `client` section: commented default, no question.
- Symlinked user config: follow to a regular file owned by the user.

### Deferred to Implementation

- Exact helper names, and whether the server origin is a new enum or a field.
- Exact wording of the messages; keep them short and English.

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for review, not implementation specification. The implementing agent should treat it as context, not code to reproduce.*

```mermaid
flowchart TD
    A[auth login] --> B{server origin}
    B -->|--server| C[sign in + claim]
    B -->|NARSOR_SERVER| C2[sign in + claim, never save]
    B -->|client.server| C2
    B -->|none| E[usage error: --server, NARSOR_SERVER or client.server]
    C --> F{client.server}
    F -->|other URL| M[print: saved server is X]
    F -->|same URL| N[save nothing]
    F -->|empty| D{ClaimStepOutcome::Owner?}
    D -->|no| N
    D -->|yes| G{cascade winner}
    G -->|none| H[create user file]
    G -->|User / --config| I[text edit + parse check]
    G -->|System| J[print manual instruction for the system file]
```

---

## Implementation Units

### U1. Shared server-URL rule

**Goal:** One function in `narsor-shared` validates and normalizes a server
URL; `narsor-api-client` uses it.

**Requirements:** R5

**Dependencies:** none

**Files:**
- Modify: `crates/narsor-shared/src/config/security_validation.rs`
  (`normalize_server_url`, using the existing `is_loopback_host`)
- Modify: `crates/narsor-api-client/src/api/client.rs` (call it; drop the
  private copies)

**Approach:** Move the function body; keep its messages.

**Test scenarios:**
- Table test: `https://a.example.com/` → `https://a.example.com`;
  `http://127.0.0.1:8080` and `http://localhost` accepted;
  `http://a.example.com` refused (clear text); `https://u:p@a.example.com`
  refused; query or fragment refused; `ftp://` refused.

**Verification:** existing API-client tests pass unchanged.

---

### U2. The `client.server` setting

**Goal:** `client` is a configuration section with one setting, read by the
three clients, validated with the U1 rule, and shown by `config show`.

**Requirements:** R4, R5, R7

**Dependencies:** U1

**Files:**
- Modify: `crates/narsor-shared/src/config/settings.rs` (`Section::Client`,
  `SettingKey::ClientServer` with key `client.server`, env
  `NARSOR_CLIENT__SERVER`, empty built-in, not sensitive, no former key)
- Modify: `crates/narsor-shared/src/config/file.rs` (validation arm: empty →
  unset; otherwise U1 normalization)
- Modify: `crates/narsor-shared/src/config/scope.rs` (`CLI`, `TUI`, `WEB`
  include `Section::Client`)
- Modify: `src/cli/init.rs` (commented default + description)
- Test: `tests/integration/config_file.rs`, `tests/integration/config_resolve.rs`,
  `tests/integration/config_show.rs`, scope unit tests in `scope.rs`

**Approach:** Follow every exhaustive `match` on `SettingKey` and `Section`;
the compiler lists them (`Section::ALL` grows to 8). No legacy mapping.

**Patterns to follow:** `SettingKey::WebUpstream` / `SettingKey::OidcIssuer`.

**Test scenarios:**
- A file with `client.server: https://a.example.com/` resolves to
  `https://a.example.com` with source `file (<path>)`.
- A file with `client.server: http://a.example.com` is a configuration error
  that names the file and `client.server`.
- `NARSOR_CLIENT__SERVER` wins over the file value; an invalid value in it is
  an `Env` error naming the variable.
- `Scope::SERVER`, `RUNNER` and `CONTROLLER` do not include
  `client.server`; `CLI`, `TUI`, `WEB` do (extend the scope table test).
- `config show` lists `client.server` with its source.

**Verification:** `config show` prints the row; a broken value stops the
clients and not `narsor-server`.

---

### U3. Resolver order and removal of the connection profile

**Goal:** `narsor` and `narsor-cli` choose `--server` → `NARSOR_SERVER` →
`client.server` → local daemon; `narsor-web` uses `client.server` when
`web.upstream` is not set. The profile code and commands are gone.

**Requirements:** R1, R2, R4, R6, R15 (error text), R16, AE7, AE8

**Dependencies:** U2

**Files:**
- Delete: `crates/narsor-api-client/src/api/connection_profile.rs`,
  `src/cli/connection_profile.rs`
- Modify: `crates/narsor-api-client/src/lib.rs`,
  `crates/narsor-api-client/src/api/connect.rs` (server origin,
  `resolve_server` reads the target only, doc comments)
- Modify: `src/cli/mod.rs` (remove `ConnectionProfile` command, its enum,
  dispatch and match arms; drop clap `env` on `--server`; pass
  `NARSOR_SERVER` and `client.server` to `server_target`)
- Modify: `src/cli/remote.rs` (`server_target` takes three values and records
  the server origin; `login_target` error names `--server`, `NARSOR_SERVER`
  and `client.server`)
- Modify: `src/cli/observer_effect.rs` (`effect_client` refuses a `Config`
  server origin)
- Modify: `src/bin/narsor.rs` (same as `mod.rs` for `--server`)
- Modify: `crates/narsor-web/src/main.rs`, `crates/narsor-web/src/settings.rs`
- Modify: `tests/integration/cli_conductor.rs` (default server origin)
- Test: unit tests in `src/cli/remote.rs`, `src/cli/observer_effect.rs`,
  `crates/narsor-web/src/settings.rs`; `src/cli/mod.rs` parse tests

**Test scenarios:**
- Table test of `server_target`: flag + env + config → flag (`Flag`);
  env + config → env (`Env`); config only → config (`Config`); none → `None`;
  blank strings count as unset. Covers AE8.
- `narsor-cli connection-profile import x` is a clap usage error (add to the
  removed-commands parse test).
- `auth login` with no source returns a usage error whose text contains
  `--server`, `NARSOR_SERVER` and `client.server` and not `profile`.
- `effect_client` with a `Config` server origin returns the NARSOR_SERVER error.
- narsor-web: `web.upstream` built-in + `client.server` set → URL upstream;
  same with `web.token: passthrough` → accepted; `web.upstream: local` set in
  a file + `client.server` set → local; a `web.upstream` URL wins.
- Covers AE7: `logout_command` has no configuration input, so it cannot
  change `client.server`; assert in the U4 integration test that the config
  file is byte-identical after `logout`.

**Verification:** no `connection.profile` / `connection.yaml` match in
`src/` or `crates/`; `cargo test --workspace` passes.

---

### U4. Save the address at sign-in

**Goal:** `auth login --server <URL>` saves `client.server` under the
conditions of R8–R14, without losing comments, and never shadows the
system file.

**Requirements:** R8, R9, R10, R11, R12, R13, R14; AE1–AE7, AE9, AE10

**Dependencies:** U2, U3

**Files:**
- Create: `src/cli/client_server.rs` (decision, text edit, save function)
- Modify: `src/cli/mod.rs` (module; pass `Resolved` to the auth command),
  `src/cli/remote.rs` (`login_command` keeps the claim outcome and calls the
  save function), `src/cli/init.rs` (`replace_file` mode parameter)
- Test: unit tests in `src/cli/client_server.rs`;
  `tests/integration/auth_login.rs`

**Approach:** A pure decision (`Nothing`, `TellSavedIsOther(url)`,
`CreateUserFile(path)`, `EditFile(path)`, `TellManual(text)`), a pure text
edit, and an effect that writes atomically. See Key Technical Decisions for
the rules.

**Execution note:** Write the decision-table and text-edit tests first; they
carry most of the risk.

**Test scenarios:**
- Decision table:
  - `Flag`, `Owner`, empty, no file → `CreateUserFile`. Covers AE1.
  - `Flag`, `Owner`, empty, `User` winner → `EditFile`. Covers AE2.
  - `Flag`, any outcome, set to another URL → `TellSavedIsOther`. Covers AE3.
  - `Flag`, `Owner`, set to the same URL → `Nothing`.
  - `Flag`, `Owner`, empty, `System` winner → `TellManual` naming the system
    file only. Covers AE4.
  - `Flag`, `Owner`, empty, `Flag` (`--config`) winner → `EditFile`.
  - `Flag`, `Owner`, `server: ""` in the user file → `EditFile`.
  - `Env` or `Config` server origin → `Nothing`. Covers AE5.
  - `NotOwner` / `NotClaimed`, empty → `Nothing`. Covers AE9, AE10.
  - value from `NARSOR_CLIENT__SERVER` with another URL → `TellSavedIsOther`.
- Text edit:
  - a file with `tui:` settings and comments, no `client` → original text
    unchanged and the `client` block appended. Covers AE2.
  - a file without a final newline → newline added before the block.
  - the real `render_config` output of `init` (commented `# client:`) →
    block appended, the commented template unchanged, result parses.
  - `client:` with a comment child and no `server:` → line inserted below.
  - `client:\n  server: ""` → value replaced, no duplicate key.
  - `client: {}` → refused with the manual instruction.
  - a file with an unrelated invalid `runner` setting → edit accepted (no
    new error in `Scope::CLI`).
- Effect:
  - a `0644` user file keeps its mode after the edit.
  - a symlinked `config.yaml` → the link stays; its target is edited.
- Integration (fake issuer, `tests/integration/auth_login.rs`): `login` +
  `claim_after_login` + the save function with a temporary config dir
  (`ConfigCascade::with_dirs` builds the `Resolution`) creates `config.yaml`
  with `client.server`; `logout` leaves it byte-identical (AE7); a failed
  sign-in leaves no file (AE6).

**Verification:** AE1–AE7, AE9, AE10 pass as tests.

---

### U5. Documentation, onboarding texts and `init` next step

**Goal:** No document mentions the profile; onboarding tells users to run
`auth login --server`; the setting is described in one place.

**Requirements:** R3, R7, R16, R17

**Dependencies:** U3, U4

**Files:**
- Modify: `docs/user/connecting.md` (replace "A connection profile instead
  of a variable" with "Save the server": what `auth login --server` saves,
  when it does not, the order table, `auth logout` keeps the setting)
- Modify: `docs/user/configuration.md` (section `client` row; "Section
  ownership" names `client`; narsor-web's `web.upstream` row mentions
  `client.server`)
- Modify: `docs/install/server.md` (claim step around the
  `export NARSOR_SERVER` sample → `auth login --server`; step 6: give users
  the URL, link to `docs/user/connecting.md`)
- Modify: `docs/install/kubernetes.md` (`add` sample output)
- Modify: `docs/user/cli.md` (remove `connection-profile`; `--server` row
  mentions `client.server`)
- Modify: `crates/narsor-admin/src/commands/add.rs`,
  `crates/narsor-admin/src/commands/tests.rs` (both messages print
  `narsor-cli auth login --server {url}`)
- Modify: `src/cli/init.rs` (frontend role prints the next step)
- Test: `tests/integration/docs_links.rs` (existing); narsor-admin test
  assertion; an `init` frontend test if init output is captured

**Test scenarios:**
- `narsor-admin add` output contains `narsor-cli auth login --server https://…`
  and no `export NARSOR_SERVER`.
- `init --role frontend` output contains `narsor-cli auth login --server`.
- `docs_links` passes.

**Verification:** no `connection-profile` / `connection.yaml` match in
`docs/user`, `docs/install`, `docs/operations`, `docs/dev`.

---

## System-Wide Impact

- **Interaction graph:** `narsor-cli`, `narsor` (TUI) and `narsor-web` change
  how they find the server. `narsor-server`, the controller, the runner and
  observer scripts do not use the new section.
- **Error propagation:** an invalid `client.server` stops the three clients
  with a configuration error, as every other setting does.
- **API surface parity:** the CLI loses two commands (breaking for scripts
  that call them; accepted by the origin). `narsor-admin add` output changes.
- **Unchanged invariants:** sign-in, ownership check, token store, `--server`
  and `NARSOR_SERVER` semantics.

---

## Risks & Dependencies

| Risk | Mitigation |
|---|---|
| The text edit corrupts a user file | Parse and equality check before the write; atomic write; unsupported forms get a manual instruction |
| A saved URL of another person's instance | Save only on `ClaimStepOutcome::Owner` (R14) |
| The save happens without a confirmation question (the profile import had one) | Origin decision: the user typed the URL and signed in. The save line names the URL and the file. A confirmation prompt is not added (review finding kept as a residual risk) |
| `narsor-web` changes its upstream after a CLI save by the same OS user | Only when `web.upstream` is built-in; the startup line names `client.server`; documented in `configuration.md`. Set `web.upstream` to pin it |
| Users with an imported profile lose the server | Accepted in origin; release notes mention it |
