---
title: Set runtimes named in the set file - Plan
type: feat
date: 2026-12-26
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Set runtimes named in the set file - Plan

## Goal Capsule

- **Objective:** The author of a catalog set says in the set file which files are the runner runtime and the automation runtime of the set. Two sets that share one repository can each bring their own runtimes. A file at a fixed path that the set file does not name never becomes a runtime.
- **Means:** an optional `runtimes: { runner, automation }` map in `SetFile` (KTD1, KTD2). The sync copies each named file to the unchanged copy layout `runtime/runner.yaml` / `runtime/automations.yaml` (KTD3).
- **Authority:** the confirmed scope in the planning request, then this plan's Requirements, then the KTDs. Repository code wins over this plan on facts about existing behaviour.
- **Stop conditions:** stop and report if a reader of set runtimes other than `copy_items` in `crates/narsor-catalog/src/sets/sync.rs` reads the fixed repository paths (the plan found none), or if the copy layout must change to meet R4.
- **Execution profile:** one pull request with four units, U1 → U2 → U3 → U4. U2 and U3 land together, because the integration test `catalog_status_names_a_new_set_image_with_its_set` fails between them.
- **Finish and ship:** the implementer runs the Verification Contract. Commit and push only when the person asks for it (`AGENTS.md`).

---

## Product Contract

### Summary

The set file gets an optional `runtimes` map with two optional fields, `runner` and `automation`. Each field is a path from the repository root. The sync checks each named path like a listed file and copies it to `runtime/runner.yaml` or `runtime/automations.yaml` in the copy of the set. The sync no longer looks at `runtime/runner.yaml` and `runtime/automations.yaml` in the repository root. The user documentation, the example, the update notes and the developer documents describe the new field.

### Problem Frame

Since #285 a set brings its runtimes at two fixed paths in the repository root. One repository can hold several set files (for example `team/set.yaml` and `ops/set.yaml`), and each one is registered on its own. With fixed paths, every set of that repository gets the same runtimes, and a set cannot keep its runtime next to its set file. The author also cannot see in the set file that the set brings a runtime. Only the issue author uses catalog sets now, so the change has no backward compatibility.

### Requirements

**Set file**

- R1. `SetFile` has an optional `runtimes` map with the optional fields `runner` and `automation`. Each value is a path from the repository root. Both fields may name the same file.
- R2. An unknown key inside `runtimes` is refused by the parse, and the error names the key.
- R3. A `runtimes` path that is empty or is not a relative path inside the set (the rule of the listed paths) is a problem of the set file. The problem names the field and the path. The set file version stays 1.

**Sync**

- R4. The sync copies the file that `runtimes.runner` names to `runtime/runner.yaml` and the file that `runtimes.automation` names to `runtime/automations.yaml` in the copy of the set. The layout of the copy does not change.
- R5. The sync never reads `runtime/runner.yaml` or `runtime/automations.yaml` in the repository root unless the set file names them. There is no fallback and no conversion.
- R6. A named runtime path gets the checks of a listed file path: it exists, it is a file, it is inside the repository, it is not in `.git`, and no symbolic link leaves the repository. A failed check is a problem of the set, and the previous generation stays in use.
- R7. A named runtime file counts toward the file and byte limits of the set.
- R8. A sync problem of a named runtime names the field and the path from the set file. The catalogue client adds the set (`the catalog set 'team': …`), as it does for a listed path.
- R9. A set file without `runtimes`, or with only one field, gets no runtime file for the missing field, so that kind uses the owner's runtime.

**Documentation**

- R10. `docs/user/catalogue.md` ('Runtimes of a set', 'The set file'), `examples/catalog/catalog-sets.yaml.example` and a new top section of `docs/operations/updates.md` describe the field. The update section says that the fixed paths are no longer read and that the author of a set must add `runtimes:`. Every other document under `docs/` that describes the fixed paths is updated.

### Acceptance Examples

- AE1. **Covers R1, R4, R5.** Set file `sub/set.yaml` with `runtimes: {runner: sub/runtime/runner.yaml, automation: sub/runtime/automations.yaml}` syncs. The copy holds both runtime files, and the repository root has no runtime files.
- AE2. **Covers R4.** Two registrations of one repository, with different set files and different runtime paths, each get their own runtime contents.
- AE3. **Covers R6, R8.** A named runtime path that is missing, is a folder, or is a symbolic link that leaves the repository makes a problem of the set. The problem text holds the field and the path, and the previous generation stays in use.
- AE4. **Covers R5.** A repository with `runtime/runner.yaml` and `runtime/automations.yaml` in its root and a set file without `runtimes` syncs with no runtime files in the copy.
- AE5. **Covers R2.** `runtimes: {foo: x.yaml}` is refused, and the error names `foo`.
- AE6. **Covers R9.** A set file with only `runner` gets only `runtime/runner.yaml` in its copy. Its automation scripts use the owner's automation runtime.

### Scope Boundaries

- The format of the runtime files, the approval, image builds and the rules that choose the runtime of a task do not change.
- The owner's runtime files (`{catalog}/runtime/runtime-*.yaml`) do not change.
- No tool migrates sets or warns about old fixed-path files.
- No change to the narsor-setup repository.
- Considered and not built: a `.yaml`/`.yml` extension check on `runtimes` paths. The copy always gets the fixed name, and the approval reads the copy, so the extension changes nothing. Evidence that would change this: a reader that uses the source file name.

#### Deferred to Follow-Up Work

- A `narsor-cli catalog check` hint for a set whose repository still has fixed-path runtime files but no `runtimes:` key (out of scope: "a tool that warns about old fixed-path files").

---

## Planning Contract

### Context and Research

- `crates/narsor-model/src/domain/catalog_set.rs`: `SetFile` (`#[serde(deny_unknown_fields)]`, `read`, `problems`). `problems()` checks listed paths with `is_relative_inside` from `crates/narsor-model/src/domain/runtime_catalog.rs`, which already refuses `''`. `narsor-model` depends on `narsor-protocol`, so `RuntimeKind` is in reach.
- `crates/narsor-catalog/src/sets/sync.rs`: `copy_items` loops over `RuntimeKind::ALL` and copies `runtime/<name>` from the checkout root when it exists. `checked_path(checkout, key, is_folder, path)` gives problems `<key>: '<path>' is not in the repository | leaves the repository | is not a file`. `Budget` counts files and bytes.
- `narsor_shared::catalog_paths::set_runtime_file_name(kind)` gives the copy file name; `RuntimeKind::as_str()` gives `runner` / `automation`, the same text as the new field names.
- `crates/narsor-catalog-client/src/client.rs` (`sync_sets`) prefixes each sync problem with `the catalog set '<prefix>': `.
- `tests/integration/cli_catalog.rs` `catalog_status_names_a_new_set_image_with_its_set` writes `runtime/runner.yaml` and `runtime/automations.yaml` into the set repository of `SetRepository` (`tests/integration/catalogue_approval.rs`), whose set file has no `runtimes`. It breaks under R5.
- The copy layout readers (`crates/narsor-catalog/src/layout.rs`, `runtime_catalog.rs`, `tests/integration/catalogue_validation.rs`, `tests/integration/task_image_publish.rs`) read `sets/<prefix>/runtime/…` in the catalogue. They do not change.
- `docs/dev/architecture.md` D114 says "the set file does not change" and lists "a `runtimes:` key in the set file" as rejected. The repository records a changed decision as a new row plus a `CHANGED BY` note on the old row (D100, D104).
- Prior plan: `docs/plans/2026-12-25-1026-feat-catalog-set-runtimes-plan.md` (KTD3 there is the decision this plan replaces).

### Key Technical Decisions

- KTD1. **A nested `SetRuntimes` struct, not a map.** `SetFile.runtimes: SetRuntimes` with `#[serde(default, skip_serializing_if = …is_empty)]`. `SetRuntimes { runner: Option<String>, automation: Option<String> }` carries `#[serde(deny_unknown_fields)]`, so serde names an unknown key (R2) with no extra code. A lookup by `RuntimeKind` gives the path of one kind, so the sync loop stays one loop over `RuntimeKind::ALL`. Not taken: `BTreeMap<RuntimeKind, String>`, which needs serde on `RuntimeKind` in `narsor-protocol` and gives a weaker unknown-key message.
- KTD2. **Set-file problems use `is_relative_inside` and the key `runtimes.<kind>`.** `SetFile::problems` adds `runtimes.runner: '<path>' is not a relative path inside the set` for a present path that fails `is_relative_inside` (this covers `''`, R3). The kind text comes from `RuntimeKind::as_str()`. This matches the text of listed paths, and it stops `/abs` or `../x` before the fetch result is touched.
- KTD3. **The sync replaces the fixed-path loop with the named paths.** For each kind with a named path, `copy_items` calls `checked_path(checkout, "runtimes.<kind>", false, path)` and copies the result to `<staging>/runtime/<set_runtime_file_name(kind)>` with the shared `Budget` (R4, R6, R7). A kind with no named path is skipped. The existence probe `symlink_metadata` goes away, so a missing named file is the `is not in the repository` problem of `checked_path` (R6). A limit stop ends the copy at once, as for items. When both fields name one file, it is copied twice and counted twice; this is correct for the copy and needs no special case.

### Assumptions

- A runtime path that the set file names but that is missing is a problem of the set, like a missing listed path. Not taken: skip a missing file silently (the #285 behaviour), because a named path that does not exist is an author error.
- The set file version stays 1, because the field is optional. Not taken: version 2, which would refuse every set file today for no gain.
- Both fields may name the same file. Not taken: refuse a shared path, which has no reason in the copy layout.
- Problems in runtime contents found at approval keep their current naming (set + copy file, for example `runtime/runner.yaml`). Only the sync checks name the source path. Not taken: map copy files back to source paths in the approval, which needs the set file at approval time.
- R8 is met by the sync text plus the client prefix. Unit tests in `sync.rs` assert the field and path; the set name comes from `client.rs`, which is unchanged. Not taken: put the prefix into `sync_one` problems, which would double it in the client.
- The problem key is `runtimes.runner` / `runtimes.automation`. Not taken: `runtime:` (the #285 key), because the author must find the field in the set file.
- The new update-notes section goes at the top of `docs/operations/updates.md`, above 'Update to the runtimes of catalog sets'.
- D114 gets a new decision row D115 and a `CHANGED BY D115` note, following the D100/D104 pattern. Not taken: rewrite D114 in place, which loses the record of the fixed-path decision.

### Open Questions

#### Deferred to Implementation

- The exact helper name for the per-kind lookup on `SetRuntimes` (for example `path(kind)`).

---

## Implementation Units

### U1. The set file reads `runtimes`

- **Goal:** `SetFile` parses and checks the optional `runtimes` map.
- **Requirements:** R1, R2, R3, R9 (KTD1, KTD2).
- **Dependencies:** none.
- **Files:** `crates/narsor-model/src/domain/catalog_set.rs` (code and its `tests` module).
- **Approach:**
  1. Add the `SetRuntimes` struct and the `runtimes` field per KTD1, with doc comments that say paths are from the repository root.
  2. Add the per-kind lookup.
  3. Extend `SetFile::problems` per KTD2.
- **Patterns to follow:** the existing `SetFile` serde attributes and the problem texts in `problems()`.
- **Test scenarios** (all in the `tests` module of `catalog_set.rs`):
  - `a_full_set_file_reads_and_names_its_items` (extend): add `runtimes: {runner: sub/runtime/runner.yaml, automation: sub/runtime/automations.yaml}` to the YAML. Assert that the lookup gives each path for its kind.
  - `an_unknown_key_or_another_version_is_refused` (extend): `runtimes: {foo: x.yaml}` is refused, and the error contains `foo`. Covers AE5.
  - `a_path_outside_the_set_or_a_repeated_item_name_is_a_problem` (extend): add `runtimes: {runner: '', automation: ../x.yaml}`. Assert one problem each that contains `runtimes.runner: ''` and `runtimes.automation: '../x.yaml'` and `relative path`. Raise the expected count from 7 to 9.
  - A set file with only `runner` reads, and the lookup gives `None` for `Automation` (one assertion inside the full-file test or the problems test; no new test function). Covers AE6 at the model level.
- **Verification:** the `catalog_set` tests pass, and a set file without `runtimes` reads as before.

### U2. The sync copies the named runtime files

- **Goal:** `copy_items` copies only the runtime files the set file names.
- **Requirements:** R4, R5, R6, R7, R8, R9 (KTD3).
- **Dependencies:** U1.
- **Files:** `crates/narsor-catalog/src/sets/sync.rs` (code, module doc comment and `tests` module).
- **Approach:**
  1. Replace the fixed-path loop in `copy_items` per KTD3.
  2. Rewrite the module doc comment paragraph about fixed paths: a set file may name its runtime files under `runtimes`, and the sync copies each to the `runtime/` folder of the copy.
  3. Update the doc comment of `copy_items`.
- **Patterns to follow:** the listed-item loop in `copy_items` (problem collection, `CopyStop::Limit` returns at once).
- **Test scenarios** (in the `tests` module of `sync.rs`; the fixture serves files from a fake fetcher, so it catches path and copy rules but not real git):
  - `a_sync_copies_the_runtime_files_of_a_set_and_needs_none` (rename to `a_sync_copies_the_runtime_files_the_set_file_names`): register `file: sub/set.yaml` whose set file names `runtimes: {runner: sub/runtime/runner.yaml, automation: sub/runtime/automations.yaml}`. Assert `team/runtime/runner.yaml` and `team/runtime/automations.yaml` hold the source contents. A second sync with a set file without `runtimes` removes both copy files. Covers AE1.
  - New `two_sets_of_one_repository_get_their_own_runtimes`: one URL serves `a/set.yaml` (runner `a/runner.yaml`) and `b/set.yaml` (runner `b/runner.yaml`) with different contents. Registrations `a` and `b` name the two set files. Assert `a/runtime/runner.yaml` and `b/runtime/runner.yaml` hold their own contents. Covers AE2.
  - `a_runtime_path_that_is_a_folder_or_leaves_the_repository_is_a_set_problem` (extend to a table of three): a named runner path that is missing gives `runtimes.runner: 'sub/runner.yaml' is not in the repository`. A named runner path that is a folder gives `runtimes.runner: '…' is not a file`. A named automation path that is a symbolic link to `/etc/hostname` gives `runtimes.automation: '…' leaves the repository`. Each case asserts the exact problem list and that the commit stays `aaaa1111`. Covers AE3.
  - New `root_runtime_files_that_the_set_file_does_not_name_are_not_copied`: serve `good_files()` plus `runtime/runner.yaml` and `runtime/automations.yaml` in the root, with `SET_FILE` (no `runtimes`). The sync succeeds and the copy has neither runtime file. Covers AE4.
  - Only-runner case: inside the AE4 test or the AE1 test, a set file with only `runner` gives `runtime/runner.yaml` and no `runtime/automations.yaml`. Covers AE6 at the sync level; the owner-runtime choice is the unchanged `runtime_for` logic.
  - Limit (no new test): the runtime copy goes through the same `Budget` as items. A dedicated test would need a 20 MiB fixture for one shared line of code, so the plan relies on review of KTD3.
- **Verification:** all `sets::sync` tests pass and no test writes a root runtime file that it expects in the copy.

### U3. Integration test fixture names its runtimes

- **Goal:** the CLI integration test that builds set images uses `runtimes:`.
- **Requirements:** R4, R5.
- **Dependencies:** U2.
- **Files:** `tests/integration/cli_catalog.rs`.
- **Approach:** in `catalog_status_names_a_new_set_image_with_its_set`, rewrite `narsor-set.yaml` of the `SetRepository` before the first commit so it adds `runtimes: {runner: runtime/runner.yaml, automation: runtime/automations.yaml}`. Keep the runtime files where they are. The rest of the test stays.
- **Patterns to follow:** the `write(&repository.dir, …)` calls already in the test.
- **Test scenarios:** `Test expectation: none -- fixture update; the existing assertions (image keys team/runner, team/automation and the new-image line) prove the named paths reach the approval.`
- **Verification:** the test passes with the real git fetch.

### U4. Documentation and example

- **Goal:** every document that describes set runtimes shows the `runtimes` key.
- **Requirements:** R10.
- **Dependencies:** U2.
- **Files:**
  - `docs/user/catalogue.md`
  - `examples/catalog/catalog-sets.yaml.example`
  - `docs/operations/updates.md`
  - `docs/dev/architecture.md`
  - `docs/dev/components.md`
- **Approach:**
  1. `docs/user/catalogue.md`, 'The set file': add `runtimes:` with `runner:` and `automation:` to the YAML example and a sentence that the paths are from the repository root. In the problems table, add to 'A listed path' that a `runtimes` path has the same checks, and to 'The set file' an unknown key in `runtimes` and a blank path.
  2. `docs/user/catalogue.md`, 'Runtimes of a set': replace "the set repository holds the files at fixed paths. The set file does not list them" with the `runtimes` fields. Change the table's first column to the field (`runtimes.runner`, `runtimes.automation`). Change the example heading comment from `# runtime/runner.yaml in the set repository` to a path the set file names. Keep "If a set loses its runtime file" but say "If the set file no longer names a runtime". In the sentence "The message names the set and the file, for example `team` and `runtime/runner.yaml`", say that an approval problem names the copy file (`runtime/runner.yaml` for `runtimes.runner`, `runtime/automations.yaml` for `runtimes.automation`), which holds the file that the set file names.
  3. `examples/catalog/catalog-sets.yaml.example`: add the `runtimes` lines to the commented set file.
  4. `docs/operations/updates.md`: new top section 'Update to set runtimes named in the set file', with these subsections:
     - 'What changes': a table (fixed paths read → only named paths read; no `runtimes` key → the key exists).
     - 'Update order': update the server and the clients first. An older server or client refuses a set file with `runtimes:` (an unknown field of `SetFile`), so do not add the key before the update.
     - 'After the update': add `runtimes:` to each set file that brings runtimes, then run `narsor-cli catalog approve --sets`. Without the key a set loses its runtimes at the next approval, and its tasks and scripts use the owner's runtimes.
     - 'Rollback': before you install the previous version, remove `runtimes:` from every set file. A set that must keep its runtimes on the previous version moves its files to `runtime/runner.yaml` and `runtime/automations.yaml` in the repository root. Then run `narsor-cli catalog approve --sets`.

     In the existing section 'Update to the runtimes of catalog sets', change "can bring `runtime/runner.yaml` and `runtime/automations.yaml`" and Rollback step 1 to "remove `runtimes:` from every set file".
  5. `docs/dev/architecture.md`: add row D115 'Set runtimes named in the set file' (the decision, the source plan path, the rejected alternative 'fixed paths in the repository root'), and prefix D114 with `CHANGED BY D115: the set file names the runtime files.`
  6. `docs/dev/components.md`: in the `narsor-catalog` row, change "which also copies the set's `runtime/runner.yaml` and `runtime/automations.yaml`" to "which also copies the runtime files that the set file names".
  7. `docs/dev/domain-model.md` line `runtime/runner.yaml, runtime/automations.yaml   the set's runtimes` describes the copy, which does not change: no edit.
- **Patterns to follow:** `docs/dev/writing-docs.md` (one place per topic, tables over prose, update every old description), and the top section 'Update to catalog sets keyed by their prefix' in `updates.md`.
- **Test scenarios:** `Test expectation: none -- documentation; the existing docs_links test (tests/integration/docs_links.rs) checks links and anchors.`
- **Verification:** `grep -rn "fixed paths" docs/user docs/operations docs/dev` finds no text that says the sync reads root runtime files, and `docs_links` passes.

---

## Verification Contract

| Gate | Command | Proves |
|---|---|---|
| Model and sync unit tests | `cargo test -p narsor-model catalog_set` and `cargo test -p narsor-catalog sets::sync` | U1, U2, AE1–AE6 |
| Full workspace (what CI runs) | `cargo test --workspace --locked` | U3 with real git, `docs_links` for U4, no other reader of fixed paths |
| Build | `cargo build --workspace --bins` | the field compiles in every crate |

`#[ignore]`d tests are not needed: no process lifecycle or Kubernetes behaviour changes.

---

## Definition of Done

- `SetFile` reads `runtimes` with the problems of KTD2, and an unknown key in it is refused (U1).
- `copy_items` reads no fixed root path; each named path gets `checked_path` and the shared `Budget` (U2).
- `catalog_status_names_a_new_set_image_with_its_set` names its runtimes and passes (U3).
- The five documents of U4 describe `runtimes`, and no document under `docs/user`, `docs/operations` or `docs/dev` says the sync reads `runtime/runner.yaml` in the repository root (historic plans excepted).
- `cargo test --workspace` passes.
- No dead code or abandoned attempts stay in the diff; the old existence probe is removed.
