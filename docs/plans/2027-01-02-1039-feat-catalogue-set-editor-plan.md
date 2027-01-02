---
title: "Catalogue view: add and edit a set completely - Plan"
type: feat
date: 2027-01-02
issue: 322
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Catalogue view: add and edit a set completely - Plan

## Goal Capsule

- **Objective:** The owner of an instance adds a catalog set, or changes one,
  from one place: the TUI, the web UI or `narsor-cli`. The owner does not edit
  `catalog-sets.yaml` by hand, and does not use a second tool to give the
  secrets of the set. The usual check and approval still decide what the
  instance uses.
- **Product authority:** GitHub issue #322 (author and owner of the
  repository). The person confirmed the full issue as written.
- **Open blockers:** None. #321 (PR #328, the Sets / Details / Actions
  layout) and #320 (PR #330, secrets through the server that the client
  uses) are merged to `main`. This work starts from `main` after these
  merges.
- **Means:** one editing core in `narsor-catalog-client` that validates the
  entry, reads the set file with the fetch and consent of *Check*, and
  rewrites only the text of one entry of `catalog-sets.yaml` (KTD1, KTD2,
  KTD4). The TUI, the web UI and `narsor-cli` are thin clients of it.
- **Authority:** the Product Contract wins on behaviour. The Planning
  Contract wins on mechanism. A unit overrides neither.
- **Execution profile:** one pull request, units in the order U1 to U10.
  The branch `narsor/322-20270102-041454` is already fast-forwarded to
  `origin/main` (f25796f0, with #320 and #321).
- **Stop conditions:** stop and report when the text writer cannot keep the
  other entries byte-for-byte on a file that `Registrations::parse` reads
  (KTD2), or when a secret value shows up in a file, a log or an output
  during U9. Do not weaken the check to make a test pass.
- **Who finishes:** `ce-work` implements and verifies locally. Commit and
  push only when the person asks.
- **Product Contract preservation:** restructured, no scope change: the Key Flows got the labels F1 to F3 that the units cite. The three
  questions under "Deferred to Planning" are answered by KTD2, KTD3, KTD9 and
  KTD10.

## Product Contract

### Summary

A **set editor** opens from the Catalogue view: `N` for a new set, `E` for the
selected set in the TUI, and buttons on the web Catalogue page. It has three
parts: repository and set file, linked files, and runtime secrets. It writes
only the entry of that set in `catalog-sets.yaml`. It sends secret values
through the same server path as `narsor-cli secret set`. `narsor-cli catalog
set add | edit | show` do the same operations for an agent or a script.

### Problem Frame

Today the owner writes the set entry (`url`, `ref`, `file`, `credentials`,
`local_files`) in YAML by hand. To find which slots a component declares, the
owner must read the set repository. The Details panel (#321) lists "secrets
that need a value", but the owner gives each value with
`narsor-cli secret set`. A typo in the prefix, the address or a slot key shows
only at the next check.

### Key Decisions

- **All of the issue in one piece of work, after the blockers merged.**
  (session-settled: user-directed — chosen over "build now on the old view"
  and "CLI and library only now": the form belongs in the #321 layout and
  needs the #320 secret path on Kubernetes.)
- **One editing core for the three clients.** The TUI, the web UI and the CLI
  use the same validation, the same reading of the set file and the same
  writer of `catalog-sets.yaml`. Governs R3, R4, R9, R15.
- **A text edit of one entry, not a new YAML file.** Comments, blank lines,
  and the order and text of the other sets stay. Governs R9.
- **The prefix of an existing set is fixed.** A new prefix gives new names to
  all items of the set (`<prefix>/<name>`), and tasks use these names. The
  editor shows the prefix read-only. Governs R2.
- **Secret values use only the #320 path.** The editor has no storage code.
  On a local instance the value goes to the local token store. On Kubernetes
  it goes to the write-only path of the controller. Governs R8.

### Actors

- **Owner** at the TUI, in a browser (web UI in the `server` token mode), or
  at `narsor-cli`.
- **Agent** that uses `narsor-cli` in place of the owner.
- **Server / controller** that stores a secret value (#320).

### Requirements

**Open the editor**

- R1. In the TUI Catalogue view, `N` opens the editor for a new set, and `E`
  opens it for the set that is selected in *Sets*. `E` on `local` or on a set
  that is approved but not registered does nothing and shows the reason in
  the status line. The web Catalogue page has the buttons *New set* and *Edit
  set* with the same rules. In the `passthrough` mode of the web UI, the page
  stays read-only and has no buttons.
- R2. For an existing set, the editor opens with the values of the entry. The
  prefix is shown but cannot be changed.

**Repository and set file**

- R3. The fields are prefix (new set only), address (`url`), `ref`
  (optional), path of the set file (`file`) and `credentials` (a list of task
  secret names). The editor refuses each of these, with a message that names
  the field:
  - a prefix that is reserved (`local`) or that is already in the file;
  - a prefix that is not valid by the existing prefix rule;
  - an address that is not `https://` or SSH, or that has a login or a token
    in it (the same rule as a repository of the owner);
  - an empty set file path;
  - a credential name that is not a valid secret name.
- R4. When the repository part is complete, the editor reads the set file at
  `ref` with the owner's own git access. It uses the same fetch and the same
  first-fetch consent as *Check for new versions*. If the fetch or the set
  file fails, the editor shows the error and keeps the values. The owner can
  correct them and read again.

**Linked files**

- R5. After R4, the editor lists each slot that a component of the set
  declares: component, slot, target, and whether the slot is optional. Each
  slot shows the mapped path, or "no file".
- R6. The owner can give a path for a slot, or clear it. A path that is not
  absolute or does not start with `~/` is refused. A path that does not exist
  on this computer gives a message that names the slot. The owner cannot
  save a required slot without a path that exists. An optional slot can stay
  empty.

**Runtime secrets**

- R7. After R4, the editor lists each secret that the set needs: the secrets
  of its runtimes and the names in `credentials`. Each row shows the name,
  who gets it (runner or automation), and "has a value" or "no value". This
  comes from the instance that the client uses. The editor never shows, logs
  or keeps a value.
- R8. The owner can give a value for a secret in the editor. The input is
  masked. The value goes to the instance on the same path as
  `narsor-cli secret set`, on a local instance and on Kubernetes. After that,
  the row shows "has a value". The value is not written to
  `catalog-sets.yaml`, to any file of the catalogue folder, or to the
  terminal. When the instance refuses the value, the editor shows the
  refusal text of #320, which names the `kubectl` command.

**Save**

- R9. *Save* writes the entry of the set in `catalog-sets.yaml`: `url`,
  `ref`, `file`, `credentials` and `local_files`. Only that entry changes.
  Comments, the order of the other sets and their text stay. A new set goes
  at the end of `sets`. If the file does not exist, the editor creates it.
  If the file cannot be parsed, the editor refuses to save and names the
  problem. Fields that the editor does not show (`secret`) stay as they are.
- R10. If the file changed on the disk after the editor opened, the editor
  refuses to save, says so, and keeps the values in the form.
- R11. After *Save*, *Sets* selects the set with the mark of a change that is
  not approved. *Actions* is limited to that set and offers **Check** *set*
  **for new versions** and **Approve** *set*. The editor does not check or
  approve by itself.
- R12. *Cancel* (`Esc` in the TUI) closes the editor and writes nothing. A
  secret value that was already sent (R8) stays on the instance.

**CLI**

- R13. `narsor-cli catalog set add <PREFIX> --url <URL> --file <PATH>
  [--ref <REF>] [--credential <NAME>]... [--local-file
  <COMPONENT>.<SLOT>=<PATH>]...` adds a set.
- R14. `narsor-cli catalog set edit <PREFIX>` changes an existing set. It has
  the same options, and also `--no-ref`, `--no-credential <NAME>` and
  `--no-local-file <COMPONENT>.<SLOT>`. Options that are not given keep their
  values.
- R15. `add` and `edit` use the same validation and the same writer as the
  editor (R3, R6, R9, R10). A refusal exits with a non-zero code, writes
  nothing and names the field.
- R16. `narsor-cli catalog set show <PREFIX> [--json]` prints the entry, the
  slots with their mapped paths (R5), and the secrets with their state (R7).
  It prints no secret value. Secret values are given with the existing
  `narsor-cli secret set`.

**Documentation**

- R17. `docs/user/catalogue.md` ("Register a set"), `docs/user/tui.md`,
  `docs/user/web.md` and `docs/user/cli.md` describe the editor and the
  commands. The hand edit stays documented as a second way. The `docs_links`
  test passes.

### Key Flows

- F1. **New set (TUI).** `N` → prefix, address, ref, file, credentials
   (R3) → the set file is read (R4; first-fetch consent if needed) → map the
   slots (R5, R6) → give missing secret values (R7, R8) → *Save* (R9) → *Sets*
   shows the set as not approved, *Actions* offers Check and Approve (R11).
- F2. **Edit a set (web UI).** Select the set → *Edit set* → change `ref` → the
   set file is read again → a new slot appears → map it → *Save* → approve.
- F3. **Agent (CLI).** `catalog set add` → `catalog set show --json` → `secret
   set` for each secret with no value → `catalog set edit --local-file …` →
   `catalog approve --sets`.

### Acceptance Examples

- AE1 (R3). Prefix `local` → refused: "prefix: `local` is reserved for your
  own catalogue". Prefix `team` that exists → refused: "prefix: `team` is
  already registered". Address `ftp://x` or `https://user:token@host/r.git`
  → refused, and the message names the address field.
- AE2 (R6). Required slot `claude-home.agents` mapped to
  `~/missing.md` → a message names the slot, and *Save* is refused.
  Optional slot with no path → *Save* is allowed.
- AE3 (R7, R8). Kubernetes instance, secret `gitlab-token` with no value →
  the owner types a value → the row shows "has a value". The value is not in
  `catalog-sets.yaml`, in the catalogue folder, or in the test output.
- AE4 (R9). A `catalog-sets.yaml` with comments and the sets `a`, `b`, `c`;
  edit `b` → the file is the same except the lines of `b`. Add `d` → `d` is
  at the end, and all earlier text is the same.
- AE5 (R10). The file changes on the disk while the editor is open → *Save*
  is refused, and the form keeps its values.
- AE6 (R15). `narsor-cli catalog set add local --url … --file …` → non-zero
  exit code, the message names the prefix, and the file does not change.

### Scope Boundaries

- Out of scope: removing a set, renaming the prefix of a set, and editing the
  `secret` field (fetch secret) in the editor.
- Out of scope: a change of the check or the approval, and saving with an
  approval in one step.
- Out of scope: editing the set repository or the set file itself.
- Out of scope: removing a secret value in the editor (use
  `narsor-cli secret remove`).
- Out of scope: the web UI in the `passthrough` mode (it stays read-only).

### Dependencies / Assumptions

- Depends on #321 (PR #328) and #320 (PR #330), both merged to `main`. The
  work branch must be updated from `main` before implementation.
- The list of secrets in R7 is the set's part of what the Details panel
  already computes ("secrets that need a value"), together with the state of
  each name from the server secret routes of #320.
- The first-fetch consent and the fetch of R4 are the existing ones of *Check
  for new versions*. No new trust rule is added.

### Outstanding Questions

**Deferred to Planning** (answered)

- The TUI form with three parts and a masked input: KTD10.
- Where the text-level writer of R9 goes, and how R10 detects a change:
  KTD2 and KTD3.
- The gateway routes of the web UI for R4–R9, and their tests: KTD9, U7.

### Sources / Research

- `crates/narsor-model/src/domain/catalog_set.rs` — `Registrations`,
  `RegisteredSet`, the prefix rules, `OWNER_ORIGIN` (`local`),
  `is_usable_local_path`. The file is read and written with `serde_yaml`
  today, and that drops comments.
- `crates/narsor-catalog-client/src/owner_folder.rs` — `add_repository`: the
  refusal of an address with a login is the precedent for R3.
- `crates/narsor-catalog-client/src/local_files.rs` — slot reading and
  checking (R5, R6).
- `crates/narsor-catalog-client/src/secrets.rs`, `src/cli/secret.rs`
  (`SecretApi`) on `main` — the secret path of #320 (R7, R8).
- `src/tui/task_app/catalogue.rs` on `main` — the Sets / Details / Actions
  view of #321.
- `docs/plans/2026-12-28-1709-feat-set-component-local-files-plan.md`,
  `docs/plans/2026-12-25-0416-feat-catalog-sets-keyed-by-prefix-plan.md` —
  earlier plans for the same file.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **The editing core is a new module `set_editor` of `narsor-catalog-client`, with methods on `CatalogueClient`.** The client already holds the fetcher, the consents, the state root, the owner's home and the only folder writer (`folder.rs`), so the TUI, `narsor-web` and `narsor-cli` get one code path (Key Decision "One editing core"). Not taken: code in each client (three copies drift); `narsor-model` (it has no fetch, no state and no folder writer).
- KTD2. **The writer edits the text of one entry, then proves the result by parsing it.** A pure function in the new module `crates/narsor-catalog-client/src/registrations_text.rs` takes the file text, the prefix and the new entry, and gives the new text:
  1. It finds the top-level `sets:` key in block form and the indent of its entries (2 when there is no entry yet).
  2. The span of an entry is its key line and every following line that is more indented, blank or a comment, up to the next line at the entry indent or less. Blank and comment lines at the end of the span that are not more indented than the entry key belong to the next entry and stay.
  3. It renders the new entry with `serde_yaml` from a one-entry map of the existing `RegistrationEntry` shape, so quoting is right (a `ref` of `1.0` stays a string), and indents it to the entry indent.
  4. An edit replaces the span. A new set goes after the last line of the `sets` block. No file, an empty file, `sets:` with no value or `sets: {}` get a new block.
  5. It parses the result with `Registrations::parse`. The result must equal the old list with only this entry changed or appended, in the same order. Otherwise it refuses: "catalog-sets.yaml has a form that the editor cannot change in place (flow style, anchors, tabs or a quoted key); edit it by hand".
  The `secret` field comes from the parsed old entry, so it stays (R9). Full-line comments inside the body of the edited entry stay: the writer puts them directly below the entry key line, in their old order. A comment at the end of a value line (`ref: v1  # pin`) does not stay (see Scope Boundaries). Not taken: a comment-keeping YAML library (no maintained Rust crate keeps comments on write, and a new dependency for one file is not worth it); `narsor-model` as home (no other caller, and the server never writes this file).
- KTD3. **A change on the disk is found by content, not by time.** When the editor opens, the core reads the bytes of `catalog-sets.yaml` and gives a stamp: the SHA-256 of the bytes, or a fixed value for "no file". Save reads the file again, refuses with `Error::Changed` when the stamp differs, and writes through `folder::apply` with `before` set to the bytes it read. `apply` compares again right before its atomic rename (or `hard_link` for a new file). Not taken: the modification time (one-second resolution on some file systems, and editors that keep it).
- KTD4. **The read of the set file uses the fetch and the consent of *Check*.** The consent id is `registration_id` of the form's `url` and `ref`, the same id that `fetch_sets` looks up. When the id is not in `state.consents`, the read gives a `Waiting` of kind `FetchRepository` with the registration text that *Check* shows. A new method `agree_fetch` records that id after the owner agrees. Then *Check* finds the consent and does not ask again. The fetch is a `SetSync` with the client's own fetcher over a scratch catalogue root in the client state, so the editor reads only what *Check* would copy. The scratch copy is removed after the read and never goes into the fetched store, so the editor does not check by itself (R11). The TUI and the web use `Prompts::Never`, as their check does; `narsor-cli` uses the prompts of `catalog check`.
- KTD5. **The secret list uses the rules of the approval.** The core composes the scratch copy with a copy of the owner's folder files whose `catalog-sets.yaml` holds only the form entry, for a selection of only that set. So a problem in another entry cannot stop the composition (`compose` returns early when the registrations have problems). It reads the facts and takes the declared secrets of the set's items with the rules of `declared_secrets` (runtime readers, process mode), then adds each name of `credentials` as a `runner` secret. The state of each row comes from `SecretsView.stored` of the #320 route `GET /control/v1/secrets`: a pure function of the core joins the rows with a `SecretsView`. The TUI and `narsor-cli` get the view from their `ApiClient`, `narsor-web` from its `Upstream`.
- KTD6. **The editor and the approval use one predicate for a slot path.** The existence and kind check of `read_slot` in `local_files.rs` moves into one function that both the approval and the editor call, with the same `~/` handling. Source: `docs/solutions/design-patterns/offer-and-consumer-must-share-one-predicate-comment-after-loss-2026-11-22.md`. A required slot with no path or with a path that does not exist blocks save. An optional slot with a path that does not exist gets a message that names the slot, and save is allowed, as the approval treats it as not filled.
- KTD7. **A refusal names its field.** A new variant `Error::Fields(Vec<FieldProblem>)`, where `FieldProblem` has `field` and `reason`. The field keys are `prefix`, `url`, `ref`, `file`, `credentials`, `local_files.<component>.<slot>` and `catalog-sets.yaml`. Display is `<field>: <reason>`, one line each. This follows the precedent of `Error::RepositoryId`, which exists "so that a form can show it at the id". The checks reuse `RegisteredSet::problems` (its texts already start with the field), `check_git_remote` with `RemoteWording::CATALOG_SET`, `has_login`, `set_prefix_problem`, `OWNER_ORIGIN` and `is_reference_name`.
- KTD8. **Save needs a read of the same repository values.** The client keeps the last read in memory, keyed by prefix, `url`, `ref` and `file`. `save_set` refuses "read the set file again" when no read matches the form, and checks the slot paths on the disk again at save. The TUI and the web call only `save_set`. A second entry point, `save_set_unread`, exists for `narsor-cli` alone (KTD11): it runs the R3 checks and the form and existence check of each given `local_files` path, keeps the stamp check and the U1 writer, and skips the last-read match and the declared-slot checks. The TUI and the web hold one `CatalogueClient` for their lifetime, so the web save request carries no slot list of its own.
- KTD9. **The web gets its own gateway routes, and the proxy stays closed.** New routes under `/gateway/v1/catalog` exist only in the `server` token mode, behind the session middleware, like the repository routes. One of them, `PUT /gateway/v1/catalog/secrets/{runtime}/{name}`, calls `control_set_secret` through `Upstream` and has its own body limit of `MAX_SECRET_VALUE_BYTES` plus 4 KiB; the other routes keep the 64 KiB limit. Not taken: `secrets` in the proxy `WRITES` list (that opens the write in the `passthrough` mode, which is out of scope, and passes around the catalogue session).
- KTD10. **The TUI editor is an overlay of the Catalogue view on the existing form engine.** It uses `Chooser` with `with_inputs_layout()` for parts 1 and 2, and a list of rows for part 3. The form engine gets a masked text kind (`FieldKind::Secret`) that draws one `•` per character, takes a paste, and has a `Debug` that does not show the value. The consent question reuses `text::consent` and `text::consent_question` of `src/cli/catalog_text.rs`. The keys `N` and `E` bind in the contexts `CatalogueSets`, `CatalogueDetails` and `CatalogueActions`, as the comment in `src/tui/keymap.rs` reserved them. Inside the overlay:

  | Key | Does |
  | --- | --- |
  | `Tab`, `Shift+Tab` | next or previous field, through parts 1, 2 and 3 |
  | `Enter` on *Read the set file* | reads the set file (an explicit action, never on a keystroke) |
  | `Enter` on *Save* | saves |
  | `Enter` on a secret row | opens the masked popup |
  | `Esc` | closes the top layer only: the popup or the question first, then the overlay |

  A change of prefix, `url`, `ref` or `file` after a read marks the slot and secret rows as stale and makes *Save* unavailable with the reason "read the set file again". A new read keeps the typed slot paths by component and slot. The web page follows the same rules (U8).
- KTD11. **`narsor-cli catalog set` is a new file `src/cli/catalog_set.rs`.** `add` and `edit` read the set file before save. In a terminal they ask the fetch consent as `catalog check` does. Without a terminal and without a consent, they save after the checks that need no read (R3, and each `--local-file` path must have the right form and exist) and print that the slots were not read because the fetch waits for the owner's consent. The approval still refuses a required slot with no file. `show` never writes.

### High-Level Technical Design

```mermaid
sequenceDiagram
    participant C as Client (TUI / web page / CLI)
    participant K as CatalogueClient (set_editor)
    participant F as Owner folder (catalog-sets.yaml)
    participant G as Set repository (owner git access)
    participant S as Server secret routes (#320)
    C->>K: open_set(prefix or new)
    K->>F: read bytes
    K-->>C: form values + stamp (KTD3)
    C->>K: read_set(form)
    K->>K: check prefix, url, ref, file, credentials (KTD7)
    alt no consent for url + ref
        K-->>C: Waiting FetchRepository
        C->>K: agree_fetch(form, id)
        C->>K: read_set(form)
    end
    K->>G: fetch into scratch root (KTD4)
    K-->>C: slots + declared secrets (KTD5)
    C->>S: GET secrets (state only)
    C->>S: PUT secret value (masked input, optional)
    C->>K: save_set(form, stamp)
    K->>F: stamp equal? then apply (KTD2, KTD3)
    K-->>C: saved prefix
    C->>C: limit Actions to the set: Check, Approve (R11)
```

New web routes (all below `/gateway/v1/catalog`, `server` mode only):

| Route | Request | Answer |
| --- | --- | --- |
| `POST /sets/open` | `{prefix?}` | form values, `is_new`, `stamp` |
| `POST /sets/read` | `{form, is_new}` | `{waiting}` or `{slots, secrets}` with the state of each secret |
| `POST /sets/consent` | `{form, consent}` | 204 |
| `POST /sets/save` | `{form, is_new, stamp}` | `{prefix}` |
| `PUT /secrets/{runtime}/{name}` | `{value}` | `SecretChangeView` |

A refusal of `Error::Fields` is `422` with the code `catalog_fields` and a `fields` list; `Error::Changed` stays `409 catalog_changed`.

### Assumptions

| Assumption | Options not taken, and why |
| --- | --- |
| The editor is offered only when the owner's catalogue folder exists, as for the repository edits. | Create the folder on save: the repository edits refuse without a folder, and two rules for one folder confuse. |
| "A prefix that exists" means a prefix in the folder's `catalog-sets.yaml`. A prefix that is only approved (removed from the file) can be added again. | Also refuse approved prefixes: that blocks the only way to register a removed set again. |
| The consent that the editor records is the *Check* consent: same id, same record, same text (KTD4). | A separate editor consent: a second trust rule, which the scope excludes. |
| The TUI and the web save only after a read that succeeded (KTD8). A set whose repository cannot be reached now cannot be edited in the editor. | Save without a read: R6 then cannot be checked. The hand edit stays documented as the second way (R17). |
| `narsor-cli` without a terminal and without a consent saves without the slot check (KTD11, `save_set_unread`). R6 applies to the slots that a read found; with no read, no slot is known. The command says that the slots were not read, and the approval refuses a required slot with no file. | Refuse: a new set could then never be added without a terminal, because *Check* asks its consent only for a registered set, and F3 breaks. An agent consent flag: a new trust rule, which the scope excludes. |
| In `edit`, `--credential NAME` adds a name and `--no-credential NAME` removes it. `--local-file` sets one slot. `--url`, `--ref` and `--file` replace. | `--credential` replaces the list: then `--no-credential` has no use. |
| The Sets row of a saved set shows the existing mark of a change that is not approved (`SourceMark`); no new mark. | A new "edited" mark: R11 asks for the existing mark. |
| Save takes no job lock, like `add_repository`. An approval composes the folder at its start and compares again at its end. | Take the job lock: a running check would block a save for minutes. |
| `docs/operations/updates.md` gets no entry. The new routes are in the same `narsor-web` binary as the page, and nothing needs an update order. | An entry like the one for #321: that page lists only updates that need a special order. |

### Sequencing

U1 and U5 have no dependency and can start first. U2 needs U1. U3 needs U2. U4, U6 and U7 need U3; U6 also needs U5. U8 needs U7. U9 needs U7. U10 comes last.

---

## Implementation Units

### U1. Text writer of one registration entry

- **Goal:** change or append one entry of `catalog-sets.yaml` as text and keep every other byte (R9, AE4).
- **Requirements:** R9; KTD2.
- **Dependencies:** none.
- **Files:**
  - `crates/narsor-catalog-client/src/registrations_text.rs` (new, with unit tests)
  - `crates/narsor-catalog-client/src/lib.rs` (module list and the module table of the crate doc)
- **Approach:** a pure function of text, prefix and new `RegisteredSet`; it gives the new text or a refusal text. It reads no file.
- **Patterns to follow:** the `sets_by_prefix` serializer in `crates/narsor-model/src/domain/catalog_set.rs` for the entry shape; `Registrations::parse` for the proof step.
- **Test scenarios** (unit tests in `registrations_text.rs`; this seam catches every text rule, and it cannot catch the disk race, which U2 covers):
  - Covers AE4. A file with a header comment, the sets `a`, `b`, `c`, a comment between `b` and `c`, and a trailing comment: edit the `ref` of `b`. The lines before `b` and from the comment before `c` to the end are equal byte for byte, and the parsed list equals the old list with only `b.git_ref` changed.
  - Covers AE4. The same file: add `d`. The old text is a prefix of the new text, and `d` is the last entry of the parsed list.
  - No file, an empty text, `sets:` and `sets: {}`: adding `team` gives a text that parses to one set `team`.
  - A `ref` of `1.0` and a `url` with a `#`: the written entry parses back to the same strings.
  - An entry indent of 4 spaces: the new entry uses 4 spaces.
  - An edit of `b` whose old entry has `secret: team-token`: the new entry keeps `secret`.
  - An edit of `b` whose body has the full-line comment `# pinned for the release`: the new entry has that comment directly below the key line `b:`.
  - Flow style (`sets: {a: {url: …}}`) and a tab-indented file: refused with the "edit it by hand" text, and no text is given.
- **Verification:** the unit tests pass, and no other module writes `catalog-sets.yaml`.

### U2. Editing core: open, validate, read, consent, save

- **Goal:** one core for the three clients: open an entry, check the fields, read the set file with the consent of *Check*, list the slots, and save with the change check.
- **Requirements:** R2, R3, R4, R5, R6, R9, R10, R12, R15; KTD1, KTD3, KTD4, KTD6, KTD7, KTD8; AE1, AE2, AE5.
- **Dependencies:** U1.
- **Files:**
  - `crates/narsor-catalog-client/src/set_editor.rs` (new: `SetForm`, `OpenedSet`, `SetStamp`, `SetPreview`, `SlotView`, `FieldProblem`, the checks)
  - `crates/narsor-catalog-client/src/client.rs` (methods `open_set`, `read_set`, `agree_fetch`, `save_set`, and the in-memory last read)
  - `crates/narsor-catalog-client/src/error.rs` (`Error::Fields`)
  - `crates/narsor-catalog-client/src/folder.rs` (a `Change` of `catalog-sets.yaml` through `apply`)
  - `crates/narsor-catalog-client/src/local_files.rs` (the shared slot path predicate, KTD6)
  - `crates/narsor-catalog-client/src/lib.rs` (exports)
  - `crates/narsor-catalog/src/sets/sync.rs` (only if the scratch read needs `read_set_file` to be public)
  - `tests/integration/set_editor.rs` (new) and `tests/integration/main.rs` (`mod set_editor;`)
- **Approach:**
  1. `open_set(None)` gives an empty form and the stamp. `open_set(Some(prefix))` refuses `local`, a prefix that is not in the file, and a file with problems, each as a field problem.
  2. `read_set` checks part 1, then the consent, then fetches into a scratch root, reads the set file, the `component.yaml` of each component and its `local_files` slots, and keeps the result as the last read.
  3. `save_set` checks all fields, the last read (KTD8) and the slot paths, then the stamp, then writes with U1 and `folder::apply`. `save_set_unread` does the same without the last read and the declared slots (KTD8).
  4. A refused save changes nothing on the disk and gives the problems. The caller keeps its form values (R10).
- **Patterns to follow:** `OwnerFolder::add_repository` for refusals and `has_login`; `run_check` and `fetch_sets` in `client.rs` for the fetcher, the cancel token and the consent lookup; `blocking(...)` for disk and git work.
- **Test scenarios** (`tests/integration/set_editor.rs`, with `Computer` and `SetRepository` of `catalogue_approval.rs`; this seam catches the real fetch, consent and folder write, and it does not catch how a client shows a problem). The fixture component `lint` declares no slot today: the tests add a `local_files` slot `agents` (required) and `notes` (optional) to its `component.yaml` and commit before the first read.
  - Covers AE1. Table of refused forms, each saved through `save_set`: prefix `local`; prefix `team` when `team` is in the file; prefix `Bad/Prefix`; url `ftp://x`; url `https://user:token@host/r.git`; an empty `file`; credential `bad name`. Each gives `Error::Fields` with the named field, and the bytes of `catalog-sets.yaml` do not change.
  - A new set `team` with the URL of `SetRepository` and no consent: `read_set` gives a `Waiting` of kind `FetchRepository` and fetches nothing (the fetch count is 0). After `agree_fetch`, `read_set` lists the slots `lint.agents` and `lint.notes` and fetches once. A following `check_scope(CheckScope::Set("team"))` after save does not report "waits for your consent".
  - The scratch copy is gone after `read_set`, and `state.fetched` has no entry for `team`.
  - A fetch that fails (wrong `ref`): the read gives the error text without credentials, and a second read with the right `ref` works.
  - Covers AE2. `lint.agents` mapped to `~/missing.md` (home is a temp dir): save refuses with the field `local_files.lint.agents`. `lint.agents` mapped to a file that exists and `lint.notes` empty: save writes.
  - Covers AE4. Save of an edited `b` in the three-set file with comments: the written file equals the U1 result for the same input.
  - Covers AE5. Open `b`, change `catalog-sets.yaml` on the disk, then save: `Error::Changed`, and the file keeps the outside change.
  - Save without a read, or after a read with another `ref`: refused with "read the set file again". `save_set_unread` with the same form writes the entry.
- **Verification:** all scenarios pass, and `cargo test --workspace` is green.

### U3. Secret rows of the set, with their state

- **Goal:** list each secret that the set needs, with who gets it and "has a value" or "no value", and never a value.
- **Requirements:** R7; KTD5; AE3 (the list part).
- **Dependencies:** U2.
- **Files:**
  - `crates/narsor-catalog-client/src/set_editor.rs` (`SetSecret` rows in `SetPreview`, and the join with `SecretsView`)
  - `crates/narsor-catalog-client/src/secrets.rs` (a filter of the declared secrets by the source of the item)
  - `tests/integration/set_editor.rs`
- **Approach:** compose the scratch copy with the folder and the form entry, read the facts, take the set's declared secrets, add the `credentials` names as `runner`, and sort by runtime and name. The join marks a row "has a value" when `SecretsView.stored` has the same runtime and name.
- **Patterns to follow:** `declared_secrets` and `reader_of` in `secrets.rs`; `CatalogueClient::declared_secrets` for the image target.
- **Test scenarios** (`tests/integration/set_editor.rs`):
  - A set fixture whose runtime component declares `GH_TOKEN`, with `credentials: [gitlab-token]`: the preview lists `GH_TOKEN` (runner) and `gitlab-token` (runner), with the items that name them.
  - The join with a `SecretsView` that stores `runner/gitlab-token`: `gitlab-token` has a value and `GH_TOKEN` has none. The serialized preview has no field that can hold a value.
  - With the image target `ImageCapability::None` (process mode): the runner secrets of runtimes are not listed, as in `declared_secrets`.
  - The folder file has a second entry with the url `ftp://x`: the preview of `team` still lists `GH_TOKEN`.
- **Verification:** the rows equal what the Details panel shows for the same set after an approval of the same files.

### U4. `narsor-cli catalog set add | edit | show`

- **Goal:** the same operations for an agent or a script, on the core of U2 and U3.
- **Requirements:** R13, R14, R15, R16; KTD11; AE6; F3.
- **Dependencies:** U3.
- **Files:**
  - `src/cli/catalog_set.rs` (new)
  - `src/cli/catalog.rs` (the `Set` subcommand of `CatalogCommand`)
  - `src/cli/catalog_text.rs` (the text output of `show`)
  - `tests/integration/cli_catalog.rs`
- **Approach:**
  1. `add` builds a `SetForm` from the options. `edit` starts from `open_set` and applies the changes of R14.
  2. Both read, then call `save_set`. Without a terminal and without a consent they call `save_set_unread` and say that the slots were not read. A refusal prints each field problem on stderr and exits with a non-zero code.
  3. `show` prints the entry, the slots and the secret rows. `--json` uses `safe_json_output`: `prefix`, `url`, `ref`, `file`, `credentials`, `read` (`read`, `waits_for_consent` or `failed`, with `problem`), `slots` (`component`, `slot`, `target`, `optional`, `path`, `state`) and `secrets` (`name`, `runtime`, `items`, `has_value`).
- **Patterns to follow:** `src/cli/secret.rs` (the `SecretApi` seam and its fake in tests), `run_with` in `tests/integration/cli_catalog.rs`.
- **Test scenarios** (`tests/integration/cli_catalog.rs`; this seam catches option parsing, exit codes and output, and it reuses U2 for the rules):
  - Covers AE6. `catalog set add local --url https://git.example.com/t.git --file narsor-set.yaml`: non-zero exit, stderr names `prefix`, and `catalog-sets.yaml` does not change. The same for `--url https://user:token@host/r.git` (names `url`).
  - `catalog set add team --url <fixture> --file narsor-set.yaml --local-file lint.agents=<temp file>` with a consent already given: exit 0, and the file has a `team` entry with that mapping.
  - `catalog set edit team --no-ref --credential gitlab-token`, then `--no-credential gitlab-token`: the first adds the name and removes `ref`; the second removes the name. All other lines of the file stay.
  - `catalog set add` without a terminal and without a consent: exit 0, the entry is written, and stdout says that the slots were not read.
  - Covers R16. `catalog set show team --json` with a fake `SecretApi` that stores `runner/gitlab-token`: valid JSON with the slots and `has_value: true` for `gitlab-token`, and the fake's stored value text is not in the output.
- **Verification:** `narsor-cli catalog set --help` lists the three commands with the options of R13 and R14.

### U5. Masked text field in the TUI form engine

- **Goal:** a form field that takes a secret value and never draws it.
- **Requirements:** R8; KTD10.
- **Dependencies:** none.
- **Files:**
  - `src/tui/chooser.rs` (`FieldKind::Secret`)
  - `src/tui/form/field.rs` (drawing), `src/tui/form/buffer.rs` (if the value type needs a `Debug` without the text)
  - `tests/integration/tui_form.rs`
- **Approach:** the field keeps the text in its buffer and draws `•` for each character, with the cursor as a cell style as in the other fields. A paste goes into the buffer and is drawn masked. The value leaves the field only through `Submission`.
- **Patterns to follow:** `docs/solutions/design-patterns/tui-form-engine-events-and-cursor-style.md`, `docs/solutions/design-patterns/tui-bracketed-paste-into-text-fields-2026-10-18.md`, the claim code of `src/tui/task_app/sign_in.rs`.
- **Test scenarios** (`tests/integration/tui_form.rs`):
  - Type `abc` and paste `def` into a secret field, then draw it into a `TestBackend`: the buffer shows six `•` and no letter of the value, and the submission gives `abcdef`.
  - The `Debug` text of the chooser with a typed secret does not contain the value.
- **Verification:** the existing form tests still pass.

### U6. TUI editor in the Catalogue view

- **Goal:** `N` and `E` open the editor, and the three parts work with the core (R1 to R12 in the TUI).
- **Requirements:** R1, R2, R4, R5, R6, R7, R8, R10, R11, R12; KTD4, KTD8, KTD10; F1; AE2, AE3, AE5.
- **Dependencies:** U3, U5.
- **Files:**
  - `src/tui/task_app/set_editor.rs` (new: the overlay, its state and drawing)
  - `src/tui/task_app/catalogue.rs` (open on `N`/`E`, refusals in the status line, the limit after save)
  - `src/tui/keymap.rs` (bindings and the comment; the help texts)
  - `src/tui/task_app/background.rs` (new `CatalogueJob` keys for read, consent, save and secret)
  - `tests/integration/tui_state.rs` (module `task_app_catalogue`), `tests/integration/tui_render.rs` (module `task_app_catalogue_render`)
- **Approach:**
  1. `N` opens an empty form. `E` opens the selected set. On `local` or on a set with `is_registered == false`, `E` only writes the reason to the status line.
  2. Read, consent, save and secret writes run as keyed background jobs. A refresh does not close the overlay and does not reset the typed values.
  3. A secret row opens a one-field masked popup. Its value goes to `ApiClient::control_set_secret`; after the answer the rows are read again from `control_secrets`. A refusal shows the #320 text with the `kubectl` lines.
  4. After save the overlay closes, *Sets* selects the set, and the actions are limited to it with `limit_actions(Some(Choice::Set(prefix)))`. `Esc` closes without a write.
- **Patterns to follow:** `src/tui/task_app/repositories.rs` (a `Chooser` that edits the folder through a job), `docs/solutions/design-patterns/tui-reads-as-keyed-background-jobs-with-loading-marker-2026-10-22.md`, `docs/solutions/ui-bugs/tui-confirmation-popup-closed-by-background-refresh-2026-10-26.md`, `docs/solutions/conventions/tui-content-never-touches-a-frame-2026-12-26.md`.
- **Test scenarios:**
  - `tests/integration/tui_state.rs`: replace `the_catalogue_view_keeps_n_and_e_free` with `n_and_e_open_the_set_editor_in_each_catalogue_panel`. `N` and `E` map to the new actions in `CatalogueSets`, `CatalogueDetails` and `CatalogueActions`, and stay unbound in `CatalogueConfirm`.
  - `tui_state.rs` `task_app_catalogue`: `e_on_local_or_a_removed_set_names_the_reason_and_opens_nothing`. The status line has the reason, and no overlay is open.
  - `tui_state.rs`: `a_new_set_asks_the_fetch_consent_then_lists_slots_and_secrets`. `N`, type the fixture values, read, answer `y`: the overlay shows the slot rows and the secret rows with "no value".
  - Covers AE2. `tui_state.rs`: `save_names_a_required_slot_without_a_file_and_keeps_the_form`. The status line and the field name the slot, and the file does not change.
  - Covers AE5. `tui_state.rs`: `a_file_changed_on_the_disk_refuses_the_save_and_keeps_the_values`. The text of each field is the same after the refusal.
  - `tui_state.rs`: `after_save_the_actions_offer_check_and_approve_of_the_set`. The focus is on *Actions*, the title has the set label, and the entries contain the check of the set and the approval.
  - `tui_state.rs`: `esc_closes_the_editor_and_writes_nothing`. The bytes of `catalog-sets.yaml` stay.
  - `tui_state.rs`: `a_changed_ref_makes_the_rows_stale_until_the_next_read`. After a read, a change of `ref` makes *Save* unavailable with "read the set file again"; the next read keeps the typed slot path.
  - `tests/integration/tui_render.rs` `task_app_catalogue_render`: `the_set_editor_draws_three_parts_and_masks_a_typed_secret`. A typed value is drawn as `•`, and no part touches the frame.
- **Verification:** `?` help in the Catalogue view lists `N` and `E`.

### U7. Web gateway routes for the editor

- **Goal:** the routes of the table in the High-Level Technical Design, in the `server` token mode only.
- **Requirements:** R1 (passthrough has no routes), R3 to R10 through the core; KTD7, KTD9; AE1, AE3, AE5.
- **Dependencies:** U3.
- **Files:**
  - `crates/narsor-web/src/catalog.rs` (routes, `Refusal` for `Error::Fields`, the secret route with its own body limit)
  - `crates/narsor-web/ui/js/api.js` (wrappers)
  - `tests/integration/web_ui.rs`
- **Approach:** the set routes call the core through `CatalogueService::act`. The secret route calls `Upstream::call` with `control_set_secret`, and answers with the refusal text of #320. The gateway writes no value to a log or to an error body. Update the module doc of `catalog.rs` (the route table and the trust paragraph): the set routes fetch the form's URL with the owner's git access only after the *Check* consent (KTD4), and they take `local_files` paths, which are checked with the shared predicate (KTD6) and written only to `catalog-sets.yaml`.
- **Patterns to follow:** `add_repository` and `edit` in `catalog.rs`; `catalogue_routes()` in `web_ui.rs`.
- **Test scenarios** (`tests/integration/web_ui.rs`, with a real `narsor-server` and the `Gateway`):
  - Add the new routes to `catalogue_routes()`. Then `no_catalogue_route_does_anything_for_a_stranger_or_another_site` and `the_passthrough_mode_has_no_catalogue_route_and_passes_no_write_on` cover them too: 401 without a session, 404 in passthrough, and `PUT /control/v1/secrets/...` through the proxy is still refused.
  - Covers AE1. `POST /sets/save` with prefix `local`: 422, code `catalog_fields`, `fields[0].field == "prefix"`.
  - `a_set_from_the_page_is_read_after_the_consent_and_saved`: open, read (gives `waiting`), consent, read (gives slots), save. The folder has the entry, and the overview lists the set as not approved.
  - Covers AE5. Save with an old `stamp`: 409 `catalog_changed`.
  - `a_secret_from_the_page_reaches_the_local_store`: `PUT /secrets/runner/gitlab-token` on a local server. The read of the set then shows `has_value: true`. A body of 300 KiB gets 413.
- **Verification:** the route table test and the passthrough test pass with the new routes.

### U8. Web Catalogue page: *New set*, *Edit set* and the editor

- **Goal:** the buttons and the three-part form on the page (R1 in the web).
- **Requirements:** R1, R2, R4 to R12; F2.
- **Dependencies:** U7.
- **Files:**
  - `crates/narsor-web/ui/js/ui/set_editor.js` (new)
  - `crates/narsor-web/ui/js/ui/catalogue.js` (buttons in `ActionsPane` or the Sets header; hidden in `PassthroughCatalogue`)
  - `crates/narsor-web/ui/js/catalogue.js` (editor state; the limit after save)
  - `crates/narsor-web/ui/styles.css`
  - `crates/narsor-web/ui-tests/set_editor.test.mjs` (new), `crates/narsor-web/ui-tests/catalogue.test.mjs`
- **Approach:** the editor reuses the `Consent` card for the fetch consent and an `<input type="password" autocomplete="off">` for a value. The page clears the value from its state after the answer. Read, Save and the secret send each keep one request in flight: the button is disabled and marked busy until the answer. The stale rule of KTD10 applies. After save it sets `selected` and the limit to the set and reads the overview.
- **Patterns to follow:** the `Consent` and `Secrets` components of `ui/js/ui/catalogue.js`; `elementsOf` in `catalogue.test.mjs`.
- **Test scenarios** (`node --test crates/narsor-web/ui-tests/*.mjs`):
  - `catalogue.test.mjs`: "passthrough lists the approved sets with their commits and no actions" also asserts that there is no *New set* and no *Edit set*.
  - `set_editor.test.mjs`: "edit set is disabled on local and on a removed set, with the reason".
  - `set_editor.test.mjs`: "the prefix is read-only for an existing set".
  - `set_editor.test.mjs`: "a field problem shows at its field and the values stay".
  - `set_editor.test.mjs`: "each secret row shows has a value or no value, and the value input is a password input with no value after send".
  - `set_editor.test.mjs`: "a second save while the first request runs sends nothing".
  - `set_editor.test.mjs`: "a changed ref disables save until the next read".
- **Verification:** the JS tests pass; a manual check with `/run` is optional.

### U9. No trace of a secret value from the editor

- **Goal:** prove AE3 for the Kubernetes path of the editor.
- **Requirements:** R8; AE3.
- **Dependencies:** U7.
- **Files:** `tests/integration/secret_leak.rs`
- **Approach:** a second test next to `a_secret_value_is_in_no_log_record_file_or_error`. It saves a set and sends a marker value through the web route `PUT /gateway/v1/catalog/secrets/runner/gitlab-token` to a served control plane with a real controller on the `MockCluster`, once accepted and once refused.
- **Patterns to follow:** the existing test of the same file (`LogBuffer`, `files_holding`, `MARKER`).
- **Test scenarios:**
  - Covers AE3. `a_value_from_the_set_editor_is_in_no_file_of_the_catalogue_or_log`. After the accepted write, the set read shows `has_value: true` for `gitlab-token`. The marker is in no file below the catalogue folder, not in `catalog-sets.yaml`, in no file of the client state, in no log record and in no response body. After the refused write, the response has the `kubectl` text and no marker.
- **Verification:** the test passes in `cargo test --workspace` without `--include-ignored`.

### U10. User documentation

- **Goal:** describe the editor and the commands in the one place of each topic (R17).
- **Requirements:** R17.
- **Dependencies:** U4, U6, U8.
- **Files:**
  - `docs/user/catalogue.md`: "Register a set" gets the editor and `catalog set add` as the first way; the YAML example stays as the second way. "Local files of a set component" and "Secrets and credentials" link to the editor.
  - `docs/user/tui.md`: the Catalogue view table of keys gets `N` and `E`, with the three parts and the refusals.
  - `docs/user/web.md`: "The Catalogue page" gets *New set* and *Edit set*, and the statement that the `passthrough` mode has neither.
  - `docs/user/cli.md`: the `catalog` section gets `catalog set add | edit | show`, with the options and the JSON fields of `show`.
  - `docs/dev/components.md`: the rows of `narsor-catalog-client` (module `set_editor`, `registrations_text`) and `narsor-web` (the new routes, and that the proxy still passes no secret write).
- **Approach:** follow `docs/dev/writing-docs.md`: one place per topic, tables over prose, links instead of copies.
- **Test scenarios:** Test expectation: none -- documentation; the `docs_links` test in `tests/integration/docs_links.rs` checks the links.
- **Verification:** `cargo test --workspace docs_links` passes.

Documents checked and not changed: `docs/dev/domain-model.md` (the registration attributes stay the same), `docs/dev/architecture.md` (no new decision record: the editor writes the same file that the owner writes), `docs/operations/updates.md` (see Assumptions).

---

## Scope Boundaries (planning additions)

The product non-goals are in the Product Contract. The plan adds these items, considered and not built:

- A comment at the end of a value line inside the edited entry does not stay; full-line comments do (KTD2). To keep end-of-line comments needs a YAML library that keeps comments on write; evidence that owners write such comments would change this.
- No job lock on save (see Assumptions). Evidence of a lost approval because of a save in the middle would change this.
- No editor in the `passthrough` mode and no proxy write for secrets (KTD9).

### Deferred to Follow-Up Work

- Remove a set, rename a prefix, edit the fetch `secret` field, and remove a secret value in the editor (out of scope by the Product Contract).
- Save and approve in one step (out of scope by the Product Contract).

---

## Verification Contract

| Gate | Command | Proves |
| --- | --- | --- |
| Workspace tests | `cargo test --locked --workspace` | U1 to U7, U9, and `docs_links` (U10); this is what CI runs |
| Page tests | `node --test crates/narsor-web/ui-tests/*.mjs` | U8 |
| Build | `cargo build --workspace --bins` | the binaries sit next to each other for the CLI tests |

No `#[ignore]` test is needed: the set fixture uses `GitSetFetcher::for_local_tests` through `SetRepository`, and Kubernetes is the `MockCluster`.

---

## Definition of Done

- Every acceptance criterion of the confirmed scope has a passing test or doc change:

  | Criterion of the scope | Proved by |
  | --- | --- |
  | 1. N/E and the buttons open the editor; E on local does not | U6, U8 |
  | 2. Refusals name the field, the same in the editor and the CLI (AE1, AE6) | U2, U4, U7 |
  | 3. Slots and secrets appear after the read | U2, U3, U6 |
  | 4. Required slot without a file refuses save; optional empty slot saves (AE2) | U2, U6 |
  | 5. Has a value / no value, no value shown | U3, U5, U8 |
  | 6. A value reaches the instance, locally and on Kubernetes, and is in no file or output (AE3) | U7, U9 |
  | 7. Only the lines of `b` change; `d` is appended (AE4) | U1, U2 |
  | 8. A changed file refuses save and keeps the form (AE5) | U2, U6, U7 |
  | 9. After save: not approved, Check and Approve offered | U6, U7 |
  | 10. `catalog set show --json` lists slots and secret states, no values | U4 |
  | 11. The four user docs, and `docs_links` passes | U10 |
- `cargo test --locked --workspace` and the page tests pass.
- No code path writes a secret value into `catalog-sets.yaml`, the catalogue folder, the client state, a log or a test output (U9).
- `catalog-sets.yaml` is written only by `folder::apply` through U2.
- The four user documents and `docs/dev/components.md` describe the editor; the hand edit stays documented.
- The diff has no code of abandoned attempts and no unused helper.
