---
title: Catalog set registrations keyed by prefix - Plan
type: feat
date: 2026-12-25
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Catalog set registrations keyed by prefix - Plan

## Goal Capsule

- **Objective:** An owner registers each catalog set in `{catalog}/catalog-sets.yaml` as a map entry keyed by its prefix. A prefix cannot occur twice without a clear parse error, and every document, example and file that Narsor writes shows this one form.
- **Means:** `Registrations` keeps its in-memory `Vec<RegisteredSet>` in file order. A serde adapter on the `sets` field reads and writes the map form through a private entry type that has no `prefix` field (KTD1, KTD2).
- **Authority:** the confirmed scope in the planning request, then this plan's Requirements, then the KTDs. Repository code wins over this plan on facts about existing behaviour.
- **Stop conditions:** stop and report if keeping `RegisteredSet`'s own serde shape turns out to be impossible without changing `state.json` (KTD1), or if a reader of the registration file other than the ones under Context and Research shows up and needs a contract change.
- **Execution profile:** one pull request with four units in the order U1 → U2 → U3 → U4. U1 and U3 must land together, because the workspace tests fail between them.
- **Finish and ship:** the implementer runs the Verification Contract. Commit and push only when the person asks for it (`AGENTS.md`).

---

## Product Contract

### Summary

The `sets` key of `catalog-sets.yaml` becomes a map from the set prefix to the entry fields (`url`, `ref`, `file`, `secret`, `credentials`). The old list form and a `prefix:` field inside an entry do not parse. A key that occurs twice gives a parse error that names it. Problems of one entry name it `sets.<prefix>`. The compose step of `narsor-catalog-client` writes the map form. The user documentation, the domain model, the example file, the update notes and every test fixture change to the map form.

### Problem Frame

Today the prefix is a field of a list item. Two items can carry the same prefix, and a separate check (`the prefix is registered twice`) must find this after the parse. In YAML, a map keyed by the prefix states uniqueness in the shape of the file. It also makes the problem messages shorter: `sets.team:` instead of `sets[0] (prefix 'team'):`. Only the issue author uses catalog sets now (confirmed by the author), so a hard break without a migration path affects no one else.

### Requirements

**File format**

- R1. `sets` is a map from the prefix to `{ url, ref?, file, secret?, credentials? }`. The entry fields keep their current meaning and checks, and entries keep their file order.
- R2. A file in the old list form (`sets: - prefix: …`) is a parse error of the registration file, with the plain serde_yaml text after `catalog-sets.yaml:` and no entry usable. There is no special message, no migration and no compatibility reader.
- R3. A `prefix:` key inside an entry is an unknown field, so the file does not parse.
- R4. A prefix that occurs twice as a key is a parse error of the file that names the key. The code checks this explicitly and never keeps the last value without a message.

**Checks and messages**

- R5. The per-entry checks stay as they are: the prefix rule (now applied to the key), blank `url`/`file`, the path of `file`, and the names of `secret`/`credentials`. File-level problem messages start with `sets.<prefix>: `. An entry with problems does not make the other entries unusable.
- R6. The separate "prefix is registered twice" check is removed from `Registrations::problems` and `ReadRegistrations::parse`.

**Writers, documents and fixtures**

- R7. Every writer of the file writes the map form. This includes `write_registrations` in `crates/narsor-catalog-client/src/compose.rs`, and the written text parses back to the same sets in the same order.
- R8. Every document and example that shows the format uses the map form, and so does every test fixture that writes the file. `grep -rn -- '- prefix:'` finds nothing in `docs/user`, `docs/dev`, `docs/operations`, `examples` and those fixtures.
- R9. `cargo test --workspace` passes, including the `docs_links` test.

### Acceptance Examples

| AE | Given | Then | Covers |
|---|---|---|---|
| AE1 | A map-form file with the keys `zeta` then `alpha` | Both sets are usable, with the key as their prefix, in the order `zeta`, `alpha` | R1 |
| AE2 | A list-form file | One problem that starts with `catalog-sets.yaml:`, no entries, nothing usable | R2 |
| AE3 | A file with the key `ops` twice | One parse problem that names `ops`, no entries, nothing usable | R4 |
| AE4 | An entry with `prefix: team` inside it | A parse problem that says `unknown field` and names `prefix` | R3 |
| AE5 | Keys `zeta`, `Team`, `alpha` | A problem that starts with `sets.Team:`. `zeta` and `alpha` stay usable | R5 |
| AE6 | Compose merges an approved registration with the owner's registrations into a new file | The file is in map form and parses back to the same sets in the same order | R7 |

### Scope Boundaries

- The set file format (`narsor-set.yaml`) does not change.
- No reader for the list form, no migration tool, no conversion hint in product messages and no deprecation warning.
- Consent ids do not change: `registration_id` hashes only `url` and `ref` (`crates/narsor-catalog-client/src/consent.rs`). The fetch, the sync and the approval flow do not change.
- The existing Polish history documents under `docs/brainstorms/` and `docs/plans/` are not edited.
- The decision log row D100 in `docs/dev/architecture.md` is a history record. It names the registration fields (`prefix`, `url`, …) and stays true, because the prefix is still part of a registration. It is not edited.
- Considered and not built: a special case for `sets:` with no value. A missing `sets` key and `sets: {}` give no sets. A null `sets:` behaves as serde gives it for the adapter. No fixture writes a null `sets:` alone, and an owner who writes it sees a problem at `catalog check`. Evidence that would change this: an owner tool or template that writes `sets:` with no entries.
- Considered and not built: a separate test that serializes `Registrations` in `narsor-model`. The compose test (U2) checks the only production writer from end to end.

#### Deferred to Follow-Up Work

- `RepositoryRegistry::set_credentials` (`crates/narsor-catalog/src/registry/store.rs`) merges the credentials of repeated prefixes with `entry(...).or_default().extend(...)`. After this change a prefix cannot repeat, so a plain insert would do. This is a cleanup only and does not change behaviour.

---

## Planning Contract

### Context and Research

**Readers and writers of `catalog-sets.yaml`**

| Place | Role | Effect of this change |
|---|---|---|
| `crates/narsor-model/src/domain/catalog_set.rs` `Registrations`, `RegisteredSet` | Parse, per-entry checks, module doc | Format, messages and doc change (U1) |
| `crates/narsor-catalog/src/sets/sync.rs` `ReadRegistrations::parse` | Entries with their problems, `usable()` | Remove the duplicate logic (U1) |
| `crates/narsor-catalog/src/validate.rs` `registrations()` | Approval check, uses `ReadRegistrations` | No code change |
| `crates/narsor-catalog/src/registry/store.rs` `set_credentials` | Runtime, uses `Registrations::parse`, fails closed | No code change |
| `crates/narsor-catalog/src/automations/catalog.rs` `AutomationCatalog::fetch_secrets` | Loose reader: `serde_yaml::Value`, `sets.as_sequence()?`, the `secret` of each item. Fails closed (`None`). Callers: the automation load, `validate.rs` (set components at approval), `crates/narsor-server/src/catalogue/staged.rs` (automation image records) | Code change: read `sets` as a mapping (U1, KTD5) |
| `crates/narsor-catalog-client/src/compose.rs` `write_registrations` | The only production writer: `serde_yaml::to_string(&Registrations { .. })` | Writes the map form through the adapter; new test (U2) |
| `crates/narsor-catalog-client/src/merge.rs` `says_the_same` | Compares `sets_of` as a `BTreeMap` | No change: order-insensitive by design |
| `crates/narsor-catalog-client/src/state.rs` `InstanceState.fetched` | Persists `RegisteredSet` (with `prefix`) in `state.json` | Must not change (KTD1) |

**Institutional learning.** `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md` says to classify each serde type that holds a changed field before the change. Here the same struct, `RegisteredSet`, is both the registration file entry and a persisted record in `state.json`, and it has `deny_unknown_fields`. If `prefix` leaves its serde shape, an old `state.json` that still contains `prefix` does not load. This shapes KTD1.

**Other evidence**

- The test in `crates/narsor-catalog-client/src/differences.rs` builds a `RegisteredSet` from JSON with a `prefix` key. It must keep working.
- `tests/integration/catalogue_validation.rs` copies `examples/catalog`. Narsor does not read `catalog-sets.yaml.example`, so the example changes no test result.

### Key Technical Decisions

- KTD1. **`RegisteredSet` keeps its `prefix` field and its derived serde shape.** It stays the in-memory and `state.json` type. Only the registration file uses a private entry type without `prefix`. This keeps `state.json`, the `differences.rs` test and every caller of `entry.set.prefix` (`validate.rs`, `compose.rs`, `sync.rs`, `store.rs`) unchanged.
- KTD2. **A serde `with` adapter on `Registrations::sets` maps between the YAML map and `Vec<RegisteredSet>`.** The map visitor reads entries in document order into a private `deny_unknown_fields` struct (`url`, `ref` with the existing `blank_as_none`, `file`, `secret`, `credentials`), then builds each `RegisteredSet` with the key as `prefix`. The serializer writes a map in `Vec` order, with the field rules of today (`ref`, `secret` and `credentials` left out when empty). The `Vec` keeps the file order without a new dependency, and every caller keeps its type.
- KTD3. **The visitor rejects a repeated key itself.** It keeps the keys it has seen and returns a custom serde error such as `sets: the prefix 'ops' occurs twice` at the second occurrence. serde_yaml can add a position to the text. If serde_yaml finds the repetition first, its own message also names the key, and that satisfies R4. The test asserts only that the problem starts with `catalog-sets.yaml:` and names the key.
- KTD4. **Only the file-level messages get the `sets.<prefix>: ` lead.** `Registrations::problems` puts `sets.<prefix>: ` before each `RegisteredSet::problems` item. The per-entry list in `RegistrationEntry.problems` stays without a lead, as it is today, because `validate.rs` already attaches it to `CatalogSource::Set(prefix)`.
- KTD5. **`AutomationCatalog::fetch_secrets` stays a loose reader, but of the map form.** It reads `sets` as a mapping and takes the `secret` of each value. An entry with another problem (an unknown field, a missing `url`) still names its secret, as today. A sequence or any other shape of `sets` gives `None`, so the boundary fails closed, which matches R2. It does not switch to `Registrations::parse`: a strict parse would drop every fetch secret when one entry has a typo.

### Assumptions

- **The prefix problem keeps its `prefix:` label**, so the file-level text is `sets.Team: prefix: 'Team' is not valid: …`. Option not taken: drop the label, so the text is `sets.Team: 'Team' is not valid: …`. The scope says the per-entry checks stay as they are, and AE5 fixes only the start of the message.
- **The duplicate check lives in the deserializer and not in `Registrations::problems`.** Option not taken: parse into a list of pairs and report the repetition as an entry problem. The scope requires a parse error of the file, with no entry usable.
- **`RegisteredSet` is not reshaped** (KTD1). Options not taken: (a) remove `prefix` and use an ordered map such as `IndexMap<String, RegisteredSet>`, which changes `state.json` and every caller, and needs a dependency with its serde feature in `narsor-model`; (b) mark `prefix` with `#[serde(skip)]`, which removes it from `state.json` and breaks the JSON test in `differences.rs`.
- **`docs/operations/updates.md` gets a short section for this break** (U4). `docs/dev/writing-docs.md` requires an Updates section with the update order and the rollback for every change of stored data. The registration file is stored in the owner's folder and in each approved version. This section is documentation of the break. It is not a migration tool or a conversion hint in the product, which the scope excludes.
- **The update order is "server and all clients together".** A newer client sends the map form, which an older server cannot parse at approval. An older client sends the list form, which a newer server refuses. The implementer checks this text against the code while writing U4.
- **The fixture in `tests/integration/cli_english_sweep.rs` swaps its duplicate `ops` entry for another entry problem.** A repeated key now makes the whole file unusable, and then the test finds no usable set. A `file: ../narsor-set.yaml` entry keeps the two problems that the test needs.

### Open Questions

#### Deferred to Implementation

- The exact text of the custom duplicate error, and whether serde_yaml or the visitor reports the repetition first (KTD3).
- Whether `write_registrations` needs any code change. The adapter should be enough, because it serializes `Registrations` (U2).
- The exact runtime effects of an approved list-form file on a server after the update, for the U4 text. From reading the code: `set_credentials` allows no set credentials, and after U1 `fetch_secrets` gives `None` for a list, so set automations that declare secrets do not run (test `a_set_automation_with_secrets_does_not_run_while_the_fetch_secrets_are_unknown`). The same effects follow when an owner restores a version approved before the update: `CatalogueStore::restore_previous` (`crates/narsor-server/src/catalogue/store.rs`) does not validate the version again.

---

## Implementation Units

### U1. The registration file is a map keyed by prefix

**Goal:** `Registrations` reads and writes the map form, rejects repeated keys and `prefix:` fields, and names entry problems `sets.<prefix>`.

**Requirements:** R1, R2, R3, R4, R5, R6

**Dependencies:** none

**Files:**
- `crates/narsor-model/src/domain/catalog_set.rs` (adapter, private entry type, `Registrations::problems`, module doc, tests)
- `crates/narsor-catalog/src/sets/sync.rs` (`ReadRegistrations::parse`, tests)
- `crates/narsor-catalog/src/automations/catalog.rs` (`AutomationCatalog::fetch_secrets`, one test assertion)

**Approach:**
1. Add the private entry type and the `with` adapter on `Registrations::sets` (KTD1, KTD2, KTD3). Keep `#[serde(default)]` on `sets` and `deny_unknown_fields` on `Registrations`. Keep `RegisteredSet`'s derive and attributes as they are.
2. Change `Registrations::problems` so that each item starts with `sets.<prefix>: `, and remove its duplicate check (KTD4, R6).
3. In `ReadRegistrations::parse`, remove the `duplicated` set and the `the prefix is registered twice` push. The entry problems come from `RegisteredSet::problems` alone.
4. Change the module doc example of the registration file to the map form.
5. Change `AutomationCatalog::fetch_secrets` to read `sets` as a mapping and take the `secret` of each value (KTD5). Keep its other rules: a missing file or a missing `sets` gives no secrets, and a `secret` that is not a string gives `None`.

**Patterns to follow:** `blank_as_none` in the same file for the field-level serde helper. `SetFile::read` for a `serde_yaml` error prefixed with the file name.

**Test scenarios** (in `catalog_set.rs`; this unit-level seam catches format and message errors, but not how a caller uses the entries):
- Rewrite `a_valid_registration_without_ref_or_secret_reads` as a map-form test: the keys `zeta` then `alpha`, one with `ref: '  '`. Assert no problems, the prefixes `["zeta", "alpha"]` in this order (this catches a sorted map), and `git_ref` and `secret` as `None`. Covers AE1.
- Rewrite `a_bad_registration_entry_is_a_problem` as a table: a valid `team` entry next to a key of `Team`, `-x`, or 33 × `a`. Assert exactly one problem, which starts with `sets.<key>: prefix:`. Keep the blank case `team: {url: ' ', file: '', secret: '../token'}`: assert 3 problems, each starting with `sets.team: `. Remove the `registered twice` row. Covers AE5 for the message.

**Test scenarios** (in the tests module of `sync.rs`; this seam catches what callers see through `entries`, `usable()` and `problems`):
- New table test `a_registration_file_in_another_shape_has_no_usable_set`, one row per input:
  - the list form: the problem starts with `catalog-sets.yaml:`. Covers AE2.
  - the key `ops` twice: the problem names `ops`. Covers AE3.
  - an entry with `prefix: team`: the problem contains `unknown field` and `prefix`. Covers AE4.
  - For every row, assert `entries` is empty, `usable()` yields nothing, and `problems` has exactly one item.
- New test `a_bad_key_leaves_the_other_sets_usable`: the keys `zeta`, `Team`, `alpha`. Assert that `usable()` gives the prefixes `["zeta", "alpha"]` in this order, that `problems` is exactly one item starting with `sets.Team:`, and that the `Team` entry has a non-empty `problems`. Covers AE1 (usable, in order) and AE5.

**Test scenarios** (in the tests module of `automations/catalog.rs`; this seam catches a fetch-secret reader that still expects a list, which no other test sees):
- In `a_bad_set_file_is_a_problem_of_its_item_named_by_the_set_path`, rewrite the fixture to `sets:\n  other: {url: u, file: f.yaml, secret: team-git, typo: x}\n`. Tighten the assertion on the `leaky` automation from `contains("fetch secret")` to the specific reason that names `team-git` as the fetch secret of a registration. Today the loose check also matches `the fetch secrets of catalog-sets.yaml cannot be read`, so it passes when `fetch_secrets` gives `None`. The tightened assertion fails unless the map is read and the secret of an entry with a typo is still found (KTD5).

**Verification:** the five tests pass. No source file contains `registered twice` (`sets[` stays only in unrelated code).

### U2. Compose writes the map form

**Goal:** prove that the registration file that compose writes when it merges registrations is in map form and parses back to the same sets.

**Requirements:** R7

**Dependencies:** U1

**Files:**
- `crates/narsor-catalog-client/src/compose.rs` (test; a code change only if the adapter is not enough)

**Approach:** `write_registrations` already serializes `Registrations { sets: registered }`, so U1's adapter changes its output. Change the code only if the test shows the opposite.

**Patterns to follow:** the existing `compose.rs` test module (`copy_of`, `Files`, `FileEntry::new`). `Selection { without }` from `crates/narsor-catalog-client/src/choice.rs`.

**Test scenarios** (this seam catches a writer that bypasses the adapter. It does not cover the owner's text kept as it is, which `tests/integration/catalogue_approval.rs` covers):
- New test `a_merged_registration_file_is_written_in_map_form`:
  - **Given:** the owner's folder registers `zeta` with a new URL, then `alpha`. The active version registers `zeta` with the old URL. The selection leaves out `Choice::Set("zeta")`.
  - **Then:** the composed `catalog-sets.yaml` differs from both inputs. `Registrations::parse` of it succeeds, which a list-form text cannot do. It gives the old `zeta` registration, then the owner's `alpha`, equal to the expected `RegisteredSet` values in this order. Covers AE6.

**Verification:** the test passes, and it fails if U1's serializer writes a list.

### U3. Test fixtures in map form

**Goal:** every fixture that writes `catalog-sets.yaml` uses the map form and keeps what it tests.

**Requirements:** R8, R9

**Dependencies:** U1

**Files:**
- `crates/narsor-catalog/src/automations/catalog.rs`: the inline file at `a_set_automation_with_secrets_does_not_run_while_the_fetch_secrets_are_unknown` becomes `sets:\n  team: {secret: 42}\n`. A number as the secret still makes `fetch_secrets` give `None`, and `sets: [` stays as broken YAML. U1 owns the other fixture in this file.
- `crates/narsor-exec/src/tasks/mod.rs` (`catalog_with_set_repository`)
- `tests/integration/environment_support/mod.rs` (the helper appends `  <prefix>: {url: '…', file: narsor-set.yaml}` below `sets:`)
- `tests/integration/catalogue_validation.rs` (two registration fixtures, and `sets: []` becomes `sets: {}`, so that the file parses and `sets/team` is still `not registered`)
- `tests/integration/catalogue_approval.rs` (two fixtures, including the commented `# our team` text whose bytes the test compares)
- `tests/integration/catalogue_images.rs`
- `tests/integration/automations_catalog.rs`
- `tests/integration/environment.rs`
- `tests/integration/registry.rs`
- `tests/integration/cli_english_sweep.rs` (see Assumptions: replace the duplicate `ops` with an entry with `file: ../narsor-set.yaml`, keep `Bad_Prefix`)

**Approach:** a mechanical rewrite of each list-form fixture to the map form, with the same values. Before each edit, read what the test asserts, so that a fixture that must fail to parse still fails for its intended reason.

**Test expectation:** none. These are fixtures of existing tests, and the existing assertions are the check.

**Verification:** `grep -rn -- '- prefix:'` and `grep -rn -- '- {prefix'` find nothing in `crates/`, `tests/` and `src/`, except in the history under `docs/plans` and `docs/brainstorms`. The tests above pass.

### U4. Documentation and example

**Goal:** every document that shows or describes the registration file states the map form, and the update notes describe the break.

**Requirements:** R8, R9

**Dependencies:** U1

**Files:**
- `docs/user/catalogue.md`, section "Register a set": the YAML example in map form. In the field table, the `prefix` row becomes "the key of the entry": its rule, and that a key that occurs twice makes the file unusable. The mermaid label `prefix, url, ref, file` can stay.
- `docs/dev/domain-model.md` §2.13 CatalogSet: "Attributes of a registration" says that the prefix is the key of the entry in `sets`, and lists the other fields.
- `examples/catalog/catalog-sets.yaml.example`: the active and the commented `ops` entries in map form. Change the comment `unique` to state that a key may occur only once.
- `docs/operations/updates.md`: a new section at the top, "Update to catalog sets keyed by their prefix", in the shape of the existing sections:
  - **What changes:** a small table of the before and after form. A list-form file is a problem at `catalog check` and at approval.
  - **Before or after the update:** rewrite the file into the map form.
  - **Update order:** the server and every client together, then rewrite the file and approve the full catalogue with `narsor-cli catalog approve`, without `--without`.
  - **After the update:** do not restore a version that was approved before the update. A restore does not check the version again, so it activates a list-form file. To go back, rewrite the file and approve.
  - **Rollback:** install the previous version. Then restore the version that was approved before the update, or write the list form again and approve.
  - State what an active list-form file does on the server after the update (set credentials, set automations with secrets) only as far as the implementer confirms it in the code (see Open Questions).

**Approach:** follow `docs/dev/writing-docs.md`. Describe the current state, and use "now" or "no longer" only in `updates.md`. Keep one place per topic: `catalogue.md` owns the format, and the other pages link to it.

**Test expectation:** none beyond the `docs_links` test, which checks the links and anchors of the changed pages.

**Verification:** `grep -rn -- '- prefix:' docs/user docs/dev docs/operations examples` finds nothing. `docs_links` passes.

---

## Verification Contract

| Check | Command | Proves |
|---|---|---|
| Unit tests of the format | `cargo test -p narsor-model catalog_set` | U1 (AE1, AE5 message) |
| Unit tests of the reader | `cargo test -p narsor-catalog sets::sync` | U1 (AE2, AE3, AE4, AE5) |
| Fetch-secret reader | `cargo test -p narsor-catalog automations::catalog` | U1 (KTD5) |
| Compose writer | `cargo test -p narsor-catalog-client compose` | U2 (AE6) |
| Whole workspace, including `docs_links` and the integration fixtures | `cargo test --workspace` | R9, U3, U4 |
| No list form left | `grep -rn -- '- prefix:' docs/user docs/dev docs/operations examples crates tests src` | R8 |

The `#[ignore]` tests are not needed: no process lifecycle, `claude` call or cluster behaviour changes.

## Definition of Done

- AE1–AE6 each have a passing test as named in U1 and U2.
- `cargo test --workspace` passes (R9).
- The grep in the Verification Contract finds no list-form fixture, document or example (R8).
- No `registered twice` text and no `sets[<index>]` message remain in the code (R6).
- `fetch_secrets` reads the map form, and the tightened assertion in `a_bad_set_file_is_a_problem_of_its_item_named_by_the_set_path` passes (KTD5).
- `state.json` and `RegisteredSet`'s serde shape are unchanged (KTD1): the `differences.rs` JSON test passes without edits.
- No code from an approach that was not used remains in the diff.
