---
title: Set Component Local Files - Plan
type: feat
date: 2026-12-28
topic: set-component-local-files
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Set Component Local Files - Plan

## Goal Capsule

- **Objective:** A catalog set can ship a component that gets the owner's personal files (for example `~/.claude/AGENTS.md` or a `~/.claude/skills/` directory). The owner needs no hand-copied local component, and the set still works the same in Docker mode and on Kubernetes.
- **Means:** Proposal A of the issue. A set component declares named file slots, and the owner maps each slot to a local path in the set's registration. At a check and at an approval, the client reads the mapped paths on the owner's computer and puts their content into the component's `files/` in the approved version (KTD1, KTD2).
- **Product authority:** GitHub issue #296 and the scoping dialogue of 2026-12-28. Proposals B, C and D of the issue are not active scope. The Product Contract wins on behavior; the KTDs win on mechanism.
- **Execution profile:** one pull request, units U1 to U6 in order. No unit needs a separate PR under the project's rules.
- **Stop conditions:** stop and report if putting slot content into `files/` needs a change of `narsor-catalog/src/layout.rs`, of the server's catalogue store, or of any controller crate (that would break R17 and KTD1).
- **Who finishes:** the implementing agent runs `cargo test --workspace` and `node --test crates/narsor-web/ui-tests/*.mjs`, and commits on the working branch. No push without a request.
- **Open blockers:** none.

---

## Product Contract

### Summary

A set component can declare `local_files` slots, each with a target below its files folder. The owner maps a slot to a local file or directory under `local_files` of the set's entry in `catalog-sets.yaml`. The client adds the mapped content to the approved version, so it reaches tasks through the existing component-files transport: a controller directory in Docker mode and an immutable ConfigMap on Kubernetes.

### Problem Frame

Since `home` was removed (R30 of `docs/brainstorms/2026-12-23-approve-catalogue-from-laptop-requirements.md`, KTD11 of `docs/plans/2026-12-23-2336-feat-approve-catalogue-from-laptop-plan.md`), a component's files come only from its `files/` folder in the approved catalogue. A set's `files/` is the same for every user, so personal files cannot be in a set. The workaround is a set runtime that names a component missing from the set, so that each owner supplies a hand-copied local component. This needs a manual step, cannot mix shared and personal files in one component, does not get set updates, and needs a new copy after every change of the personal file. The rule from 0.72 must stay: no controller reads the owner's computer; only the client does, at a check or an approval.

### Requirements

**Slot declaration (set author)**

- R1. A set component's `component.yaml` can declare `local_files`, a list of slots. Each slot has a `name`, a `to` target (a relative path below the component's files directory), and `optional` (default `false`).
- R2. A `to` target that is absolute, contains `..` or `~`, or is not a normalized relative path is a problem of the component. A target that overlaps a file of the component's `files/` or another slot's target is a problem of the component.
- R3. `local_files` is accepted only in a component of a catalog set. In the owner's own component it is a problem that says to put the files in `files/`.
- R4. A component whose only content is slots is valid, the same as a component with only `files/`.

**Mapping (owner)**

- R5. A set's entry in `catalog-sets.yaml` can have `local_files`: a map from the set's component name to a map from slot name to a local path. Only the owner names local paths; the set cannot name or widen one.
- R6. A local path is absolute or starts with `~/`, which means the owner's home directory. Any other path is a problem of the registration that names the key.
- R7. A mapping for a component or slot that the set does not declare is a warning in the proposal that names the key. It does not block the approval.
- R8. The owner's mapping is the consent to send the mapped content. A set can read no local file without one, and the client asks for no extra consent.

**Reading the content (client)**

- R9. The client reads mapped content only on the owner's computer, at a check and at an approval of a selection that includes the set. When the set is left out of an approval, the approved slot content stays as it is.
- R10. A mapped file goes to the slot's `to`. A mapped directory goes below `to` with its relative paths. The executable bit is kept.
- R11. The client follows a mapped path that is itself a symbolic link. Inside a mapped directory, the client follows a symbolic link whose target stays inside the mapped directory. A link that points outside it is a problem.
- R12. An entry that is not a regular file, directory or allowed link (for example a socket or a FIFO) is a problem. The editor files that the catalogue folder skips today are skipped here too.
- R13. The 512 KiB limit for a component covers its `files/`, its `start` script and the content of all its slots together.
- R14. A slot with `optional: false` that has no mapping, or whose mapped path does not exist, is a problem that blocks the approval. It names the set, the component, the slot and the registration key to add. An optional slot with no mapping or a missing path is empty and is not a problem.

**Approval and display**

- R15. Slot content is part of the set's files in the approved version. A change of a mapped local file is a change of the catalogue. It shows in `catalog diff` and in the proposal as a difference of the set, and it builds no image.
- R16. The approval proposal lists the slots of each set component. Each line shows the slot, its target, the mapped local path and the state: mapped, unmapped (optional), missing, or problem. The CLI (`narsor-cli catalog`), the TUI and the web show this list from the same proposal data.
- R17. Docker mode and Kubernetes deliver slot content the same way as `files/` today. The controller, the Pod and the ConfigMap need no new mechanism.

**Documentation**

- R18. The user documentation describes slots and mappings in one place. It updates every older description of component files and of the `claude-home` workaround, and it keeps the warning that these files must hold no credentials. The `docs_links` test passes.

### Acceptance Examples

- AE1. **Covers R1, R5, R9, R10, R15, R17.** A set component `claude-home` declares the slot `agents` with the target `.claude/AGENTS.md`, and the owner maps it to `~/.claude/AGENTS.md`. When the owner approves, the file is in the component's files in the approved version, and a task's `start` script finds it below `NARSOR_COMPONENT_FILES` in Docker mode.
- AE2. **Covers R15.** After the owner changes `~/.claude/AGENTS.md`, a check shows the change as a difference of the set, and the approval builds no image.
- AE3. **Covers R10, R11.** A slot is mapped to a directory with a nested file, an executable file and an inside symbolic link. All three are in the approved files with their paths and modes. A link to a target outside the directory makes a problem that names the link.
- AE4. **Covers R14.** A required slot with no mapping blocks the approval, and the problem names the set, the component, the slot and the key to add. An optional slot without a mapping does not block it, and the proposal shows it as unmapped.
- AE5. **Covers R2.** A target `../x`, `/etc/x` or `~/x` is refused as a problem of the set component.
- AE6. **Covers R13.** A mapped directory that brings the component above 512 KiB is a problem that names the component.
- AE7. **Covers R16.** The text of `narsor-cli catalog` and the proposal in the TUI and the web list each slot with its target, local path and state.

### Scope Boundaries

- Not in scope: optional components in a runtime (proposal C), an owner overlay of a set component's files (B), owner components added to set runtimes (D).
- Not in scope: `local_files` in the owner's own components, which already have `files/`.
- Not in scope: a CLI command or UI form to edit mappings. The owner edits `catalog-sets.yaml`.
- Not in scope: a controller that reads files of its host, and any change to the transport of component files.

### Key Decisions

- Slots hold a file or a directory (session-settled: chosen by the owner over one file per slot).
- The slot list is in the shared proposal for the CLI, the TUI and the web (session-settled: chosen by the owner over differences and problems only).
- The owner's mapping is the consent. A change of content shows in the diff, as for `files/`.
- An approval from another computer of the owner reads that computer's files. If an optional path is missing there, the approval shows the removal as a difference and does not refuse it.

### Outstanding Questions

- [Resolved in planning] The exact display text of the slot states, and where the warning of R7 appears in each interface: see KTD7.

Product Contract preservation: Product Contract unchanged. The one deferred question is resolved by KTD7.

---

## Planning Contract

### Current state (verified in the code)

- The approved version is a flat map of files (`crates/narsor-catalog-client/src/files.rs`, `Files`). A set's copy lives at `sets/<prefix>/…`; a set component's files are at `sets/<prefix>/components/<name>/files/…`.
- `compose` (`crates/narsor-catalog-client/src/compose.rs`) takes, for a chosen set, the newer of the approved copy and the fetched copy (`newest`). A left-out set keeps its approved copy (`copy_set`).
- `draft` (`crates/narsor-catalog-client/src/draft.rs`) stages the composed files, runs `narsor_catalog::validate::validate` on the staged directory, and builds the `Proposal`. Every approval drafts again, and the proposal id covers the content digest, so a changed local file changes the id.
- The server checks the uploaded version with the same `validate` (`crates/narsor-server/src/catalogue/staged.rs`), and reads component files with `load_runtime` → `read_component_files` (`crates/narsor-model/src/domain/runtime_catalog.rs`). `VersionStart` in `crates/narsor-engine/src/catalogue.rs` turns them into `ComponentStartManifest`s for the controllers. Content in `files/` therefore reaches Docker mode and the Kubernetes ConfigMap with no new code.
- `component.yaml` (`ComponentConfig`) and the registration entry (`RegistrationEntry` in `crates/narsor-model/src/domain/catalog_set.rs`) both use `deny_unknown_fields`: the new keys must be added to the model, else every reader refuses them.
- `files/` changes build no image: `images::need` hashes only the image part (`definition_hash`), not `start` or `files`.
- The fetch consent (`registration_id` in `crates/narsor-catalog-client/src/consent.rs`) and `has_same_origin` in `compose.rs` use only `url`, `ref` and `file`. A new mapping therefore asks for no new consent and causes no new fetch.
- The editor-file rule exists once, in `is_of_an_editor` in `crates/narsor-catalog-client/src/folder.rs`.
- No document of `docs/` describes the `claude-home` workaround by name. The behavior it relies on is in `docs/user/catalogue.md` ("Runtimes of a set": a plain name falls back to a local component) and `docs/user/local-docker.md` ("The start script and its files").

### Key Technical Decisions

- KTD1. **Slot content goes into the component's `files/` in the approved version.** A slot with `to: .claude/AGENTS.md` of component `claude-home` in set `team` gives `sets/team/components/claude-home/files/.claude/AGENTS.md`. The layout, the server store, `VersionStart` and the controllers stay as they are (R17). Rejected: a separate subtree such as `sets/<prefix>/local-files/…`, which needs a layout change, a merge step in `load_component`, and a server change for the same delivery.
- KTD2. **Strip, then fill.** `compose` removes, from the approved copy of each chosen set, every file below a slot target that the copy's own `component.yaml` declares, before `newest` compares the copies. After `compose`, a new client step fills the slots of each chosen set from the owner's disk. A left-out set keeps its approved copy with its slot content (R9). Without the strip, an approved copy of the same commit would differ from the fetched one, and stale slot content of a now-unmapped optional slot would stay.
- KTD3. **The model owns the declaration and the checks that hold on any copy.** `runtime_catalog.rs` parses `local_files` and refuses, as a problem of `component.yaml`: a bad slot name, a duplicate name, a bad target (R2: empty, absolute, `.`, `..`, a `~` part, a `.git` part), two slots whose targets overlap (equal, or one below the other), and `local_files` in an owner component (R3). A component with only slots is valid (R4). The server runs the same checks on the uploaded version.
- KTD4. **The overlap with the set's own `files/` is a client check on the fetched copy.** In the approved version, slot content is in `files/`, so the server cannot tell it from git content. The client checks the fetched copy, which is pure git content, before the fill. When the client has no fetched copy of the same origin, the check is skipped. R2 still holds: a set copy enters an approved version only through an approval that took it from a fetched copy, and that approval ran this check on the same commit and the same declarations.
- KTD5. **The mapping is a field of `RegisteredSet`.** `local_files: BTreeMap<component, BTreeMap<slot, path>>`, `serde(default)`, left out when empty. `RegisteredSet::problems` refuses a path that is not absolute and does not start with `~/` (R6), naming the key `sets.<prefix>.local_files.<component>.<slot>`. The field takes no part in `has_same_origin` or `registration_id`. The approved `catalog-sets.yaml` keeps the mapping, as it keeps every other key of the owner's file.
- KTD6. **One reader in a new client module `local_files.rs`.** It resolves `~/` against a home directory from `ClientOptions` (new field, filled from `HOME` in `ClientOptions::of`; tests give a temporary directory). It follows the mapped path itself. In a directory it reads entries with `symlink_metadata`, follows a link only when its canonical target is inside the canonical mapped directory, and refuses a link that points outside, a link loop (a directory link whose canonical target the walk has entered before) and a special file (R11, R12). It skips editor files with `is_of_an_editor` and skips `.git` entries, as the catalogue folder does. It keeps the executable bit (R10). It stops reading when the component's `files/`, `start` and slot bytes pass `MAX_COMPONENT_START_BYTES`, and reports a problem that names the component (R13). The staged `validate` keeps its own 512 KiB check as the last guard.
- KTD8. **Slot content takes no part in the script consent.** `component_id` in `crates/narsor-catalog-client/src/consent.rs` hashes every file of a component, `files/` included, and `waiting_components` shows them all as script texts. Both leave out the files below the slot targets of the component (the same paths the strip of KTD2 finds). Without this, each edit of a mapped file of a set component with `install` or `version` would ask for the run-scripts consent again and show the owner's personal files as scripts, against R8.
- KTD7. **The proposal gets a slot list and a warning list.** `Proposal.local_files: Vec<LocalFileView>` with `set`, `component` (qualified), `slot`, `target`, `local_path` (as the owner wrote it, or none) and `state`. `state` is one of four values, with this display text:

  | State | Text | When | Blocks |
  | --- | --- | --- | --- |
  | `mapped` | `mapped` | the path was read | no |
  | `unmapped_optional` | `unmapped (optional)` | optional slot without a mapping, or its path does not exist | no |
  | `missing` | `missing` | required slot without a mapping, or its path does not exist | yes |
  | `problem` | `problem` | the read was refused (link outside, special file, size, no home directory, unreadable) | yes |

  A blocking state also adds a `ProblemView` to `proposal.problems` on the file `sets/<prefix>/components/<component>/component.yaml`, so the existing blocker "the catalogue is not valid" applies. The `missing` text names the set, the component, the slot and the key `sets.<prefix>.local_files.<component>.<slot>` in `catalog-sets.yaml` (R14). `Proposal.local_file_warnings: Vec<Shown>` holds the R7 warnings ("`sets.team.local_files.claude-home.agnets`: the set declares no slot 'agnets' for component 'claude-home'"). The CLI and the TUI show both lists in `catalog_text::marked_proposal` under "Local files:"; the web shows them in one card "Local files of set components".

### High-Level Technical Design

```mermaid
flowchart TB
  folder["owner folder<br/>catalog-sets.yaml with local_files"] --> compose
  fetched["fetched set copy<br/>(git content)"] --> compose
  active["approved copy<br/>(git + old slot content)"] --> strip["strip slot targets<br/>(KTD2)"]
  strip --> compose["compose: newest copy per chosen set"]
  compose --> fill["local_files::fill<br/>overlap check (KTD4), read disk (KTD6)"]
  disk["owner's files<br/>~/.claude/…"] --> fill
  fill --> stage["stage + validate<br/>(model checks, KTD3)"]
  stage --> proposal["Proposal: differences,<br/>local_files, warnings, problems"]
  stage --> upload["approval: one commit"]
  upload --> server["server: validate, VersionStart<br/>(unchanged)"]
  server --> ctl["controllers: files/ as today<br/>(unchanged)"]
```

Slot state decision for one declared slot:

```mermaid
flowchart TB
  a{"mapping in<br/>catalog-sets.yaml?"} -- no --> o1{"optional?"}
  o1 -- yes --> u["unmapped (optional)"]
  o1 -- no --> m["missing (blocks)"]
  a -- yes --> b{"path exists?"}
  b -- no --> o1
  b -- yes --> c{"read accepted?"}
  c -- yes --> ok["mapped"]
  c -- no --> p["problem (blocks)"]
```

### Assumptions

- **Slot names follow the component-name rule** (`component_name_problem` for a plain name). Not taken: free text, which would make the registration key hard to write and to name in a message.
- **`.git` entries in a mapped directory are skipped, as the catalogue folder skips them.** Not taken: a problem, which `place_of` would raise for every `.git` path and which would block the common case of a skills directory that is a git checkout.
- **A link inside a mapped directory that points to an inside directory is followed; a link to a directory the walk has already entered is a loop and a problem.** Not taken: refusing all directory links, which the scope does not ask for.
- **The overlap check of KTD4 runs only when a fetched copy of the same origin exists.** Not taken: storing a marker of slot content in the approved version, which changes the data format for an edge case (a set never fetched on this computer, approved on another).
- **The mapping goes into the approved `catalog-sets.yaml`.** The local paths are no secret and the file is the owner's. Not taken: removing `local_files` from the approved registration, which makes the approved file differ from the owner's file and causes a difference at every approval.
- **Every proposal the client computes counts as a check in the sense of R9, so slot reading happens whenever the client drafts a proposal: `catalog status`, `catalog diff`, `catalog check`, the TUI and web views and their background checks, and `catalog approve`.** All of them run on the owner's computer, which is what R9 protects. Not taken: reading only in `catalog check` and `catalog approve`, which would show a proposal whose differences and id do not match what the approval then sends.
- **When `HOME` is not set, a `~/` mapping is a `problem`.** An absolute mapping still works.
- **The `docs_links` test covers the new anchors.** The new section in `docs/user/catalogue.md` gets one anchor that other pages link to.

### Sequencing

U1 (model) → U2 (registration) → U3 (reader) → U4 (compose and draft) → U5 (CLI, TUI, web) → U6 (documentation). U3 and U2 do not depend on each other; U4 needs both.

---

## Implementation Units

### U1. Slot declaration in component.yaml

- **Goal:** `component.yaml` accepts `local_files`, and every reader of a component checks it.
- **Requirements:** R1, R2 (target syntax and slot overlap), R3, R4; KTD3.
- **Dependencies:** none.
- **Files:**
  - `crates/narsor-model/src/domain/runtime_catalog.rs` (modify: `ComponentConfig.local_files`, a public `LocalFileSlot { name, to, optional }`, a public parser of the slots from the text of a `component.yaml` for the client, the checks in `seal`, and the R4 rule in the "neither an install script nor…" check).
  - `crates/narsor-model/src/domain/runtime_catalog.rs` `mod tests` (test).
  - `tests/integration/catalogue_validation.rs` (test).
- **Approach:**
  1. `seal` gets whether the component is of a set (a qualified name). For an owner component, any `local_files` is one problem: "local_files is only for a component of a catalog set; put the files in files/".
  2. A target is checked with `is_relative_inside` plus a refusal of a `~` part and a `.git` part. Overlap: equal targets, or one target is a parent path of another.
  3. A component with at least one slot counts as having content.
- **Patterns to follow:** `ComponentSecretConfig::check` and its problem texts; `ScriptSource::text` for path refusals.
- **Test scenarios:**
  - `runtime_catalog.rs` tests, table-driven: targets `../x`, `/etc/x`, `~/x`, `a/../b`, `` (empty), `.git/config` each give a problem of the component that names the slot and the target. Covers AE5.
  - Two slots with targets `.claude` and `.claude/AGENTS.md` give an overlap problem; `.claude/a` and `.claude/b` give none.
  - A set component with only `local_files` (one optional slot) loads; an owner component with `local_files` gives the R3 problem.
  - `catalogue_validation.rs`: a staged catalogue whose set component has a slot with target `../x` fails `validate` with a problem on `sets/team/components/<c>/component.yaml`. Covers AE5 at the seam the server also uses.
- **Verification:** the model and the server's `validate` refuse every R2/R3 case; a valid slot declaration loads in both runtimes.

### U2. Mapping in catalog-sets.yaml

- **Goal:** the registration entry accepts `local_files`, and a bad local path is a problem of the registration.
- **Requirements:** R5, R6; KTD5.
- **Dependencies:** none.
- **Files:**
  - `crates/narsor-model/src/domain/catalog_set.rs` (modify: `RegistrationEntry`, `RegisteredSet`, `sets_by_prefix`, `RegisteredSet::problems`, module doc example).
  - Every `RegisteredSet { … }` literal (10 sites, found with a search) gets the field.
  - `crates/narsor-model/src/domain/catalog_set.rs` `mod tests` (test).
- **Approach:** a path is accepted when it is absolute or starts with `~/`. The problem names `sets.<prefix>.local_files.<component>.<slot>`. Keep the map order stable (`BTreeMap`) so a written file is deterministic.
- **Patterns to follow:** the `credentials` field (`default`, `skip_serializing_if`) and its problem text; `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md` for a field that persisted state (`InstanceState.fetched`) also carries.
- **Test scenarios:**
  - A registration with `local_files: {claude-home: {agents: ~/.claude/AGENTS.md, skills: /home/me/skills}}` parses, has no problem, and writes back in map form with the same mapping.
  - Paths `relative/x`, `~x`, `` each give one problem that names the full key.
  - A state file written before this change (an entry without `local_files`) still reads.
- **Verification:** `Registrations::parse` and `problems` accept R5 and refuse every R6 case.

### U3. Reading the mapped content

- **Goal:** one function reads one slot from the owner's disk under the rules of R10–R13.
- **Requirements:** R10, R11, R12, R13; KTD6.
- **Dependencies:** none (U1 supplies the slot type; the reader can take name and target as plain values until U1 lands).
- **Files:**
  - `crates/narsor-catalog-client/src/local_files.rs` (create: the reader and its in-module tests).
  - `crates/narsor-catalog-client/src/folder.rs` (modify: make `is_of_an_editor` visible in the crate).
  - `crates/narsor-catalog-client/src/lib.rs` (modify: module and module table).
- **Approach:**
  1. Expand `~/` against the given home; none given → problem.
  2. `metadata` (follows) on the mapped path: not found → absent; file → one file at `to`; directory → walk; other → problem.
  3. Walk with `symlink_metadata`, and record the canonical path of each directory entered. A link: canonicalize, accept only inside the canonical root; a directory link whose target was entered before is a loop problem that names the link. A special file: problem naming its path below the mapped directory.
  4. Each result path is `<to>/<relative>` and must pass `place_of` for the component's path; a non-UTF-8 name is a problem.
  5. Count bytes against a budget the caller gives (512 KiB minus the component's `files/` and `start`); stop at the first byte over and report "component '<qualified>': the files, the local files and the 'start' script have more than 512 KiB together".
- **Execution note:** write the in-module tests first; they need only a temporary directory.
- **Patterns to follow:** `read_component_files` in `runtime_catalog.rs` (walk, executable bit) and `read_no_follow` in `folder.rs`.
- **Test scenarios** (all in `local_files.rs` tests, with a temporary home):
  - A mapped file `~/.claude/AGENTS.md` with target `.claude/AGENTS.md` gives one file at that path with its content.
  - Covers AE3. A directory with `a/b/nested.md`, an executable `run.sh` and a link `alias.md -> a/b/nested.md` gives `<to>/a/b/nested.md`, `<to>/run.sh` (executable) and `<to>/alias.md` with the content of the target.
  - Covers AE3. A link `out -> /etc/hostname` in the directory is a problem that names `out`; nothing of the slot is returned.
  - The mapped path itself is a link to a directory outside the home: it is followed and read.
  - A FIFO in the directory is a problem; `notes.md~`, `.#x` and `.git/` are skipped without a problem.
  - A link `loop -> .` is a problem, and so is the sibling cycle `x/l1 -> ../y`, `y/l2 -> ../x`; the walk ends in both cases.
  - Covers AE6. A directory with 600 KiB, with the budget of an empty component, is a problem that names the component, and the reader stops before it reads all files.
  - A mapping `~/x` with no home is a problem; a missing path is "absent", not a problem.
- **Verification:** every rule of R10–R13 has one passing case.

### U4. Strip, fill and the proposal data

- **Goal:** a check and an approval put the slot content into the composed catalogue, and the proposal carries the slot list, the warnings and the problems.
- **Requirements:** R7, R8, R9, R14, R15, R16 (data), R17; KTD1, KTD2, KTD4, KTD7, KTD8.
- **Dependencies:** U1, U2, U3.
- **Files:**
  - `crates/narsor-catalog-client/src/compose.rs` (modify: strip the approved copy of a chosen set before `newest`).
  - `crates/narsor-catalog-client/src/local_files.rs` (modify: `fill` over the chosen sets of the composed files: declarations, mapping, overlap check on the fetched copy, reader, insertion, views, problems, warnings).
  - `crates/narsor-catalog-client/src/draft.rs` (modify: call `fill` after `compose`, before `stage`; add the problems and the views to the `Proposal`).
  - `crates/narsor-catalog-client/src/overview.rs` (modify: `LocalFileView`, `LocalFileState`, `Proposal.local_files`, `Proposal.local_file_warnings`; export in `lib.rs`).
  - `crates/narsor-catalog-client/src/client.rs` (modify: `ClientOptions.home`, filled in `ClientOptions::of`; pass to `Situation`).
  - `crates/narsor-catalog-client/src/consent.rs` (modify: KTD8).
  - `tests/integration/catalogue_images.rs`, `tests/integration/catalogue_approval.rs`, `tests/integration/cli_catalog.rs` (modify: the new `ClientOptions` field; `ClientOptions::of` is the only other place that builds it).
  - `tests/integration/catalogue_approval.rs` (test).
  - `tests/integration/catalogue_versions.rs` or `catalogue_approval.rs` (test, see AE1 scenario).
- **Approach:**
  1. `compose`: for a chosen set, parse the slots of each component of the approved copy and drop its files below `components/<c>/files/<to>` before `newest`. A left-out set is copied as it is.
  2. `fill`: for each chosen set in the composed files, read the slots from the chosen copy's `component.yaml` files, read the mapping from the composed `catalog-sets.yaml`, run the KTD4 check against `parts.fetched[prefix]` when its origin matches, then read each mapped slot (U3) and insert the files. Emit one `LocalFileView` per declared slot and one warning per undeclared mapping key (R7).
  3. `draft`: append `fill`'s problems to `problems` as `ValidationProblem`s on the component's `component.yaml`, so the existing blocker applies.
- **Patterns to follow:** `copy_set` and `set_files` in `compose.rs`; `unused_components` for a list field of `Proposal`; `ProblemView::from(ValidationProblem)`.
- **Test scenarios** (`tests/integration/catalogue_approval.rs`, using `fill_with_set`, `fetch_set` and a set component `claude-home` with `local_files`; the seam catches the whole client flow with a fake server and misses a real container start):
  - Covers AE1. Slot `agents` → `~/.claude/AGENTS.md` (temp home). After `approve`, the active version has `sets/team/components/claude-home/files/.claude/AGENTS.md` with the file's content, and the server's start manifest of `team/runtime-runner` lists `.claude/AGENTS.md` for `team/claude-home` (the hash of the content).
  - Covers AE2. After the approval, change the local file: the next proposal shows a changed item `component 'team/claude-home'` in the source `set 'team'`, the image view says the approved image stays, and the approval builds nothing (`computer.builds()` unchanged).
  - Covers AE4. A required slot with no mapping: the proposal has a `missing` view, a problem whose text contains `team`, `claude-home`, the slot and `sets.team.local_files.claude-home.agents`, and the "not valid" blocker. With `optional: true` instead: state `unmapped (optional)`, no problem, the approval succeeds.
  - After a first approval, change an own workflow and the local file, then approve with the set left out (`Selection::without(team)`): the new version has the own change and the old slot content (R9).
  - A mapping `sets.team.local_files.claude-home.agnets` gives one warning and no blocker (R7).
  - An approved optional slot whose local path is then removed: the next proposal shows the file as removed in the set's differences, and the approval is possible (Key Decision on another computer).
  - The set's git `files/` has `.claude/AGENTS.md` and a slot targets `.claude`: a problem of the set component (KTD4).
  - A set component with `install` and a mapped slot: after the owner agreed to its scripts, a change of the mapped file leaves the component out of `proposal.waiting` (KTD8, R8).
- **Verification:** AE1, AE2 and AE4 pass through the public client API; a left-out set keeps its slot content.

### U5. The slot list in narsor-cli, the TUI and the web

- **Goal:** every client shows the slots with their state, and the R7 warnings.
- **Requirements:** R16; KTD7. Covers AE7.
- **Dependencies:** U4.
- **Files:**
  - `src/cli/catalog_text.rs` (modify: a "Local files:" part in `marked_proposal`, after the images; the TUI uses the same text in `src/tui/task_app/catalogue.rs`).
  - `crates/narsor-web/ui/js/ui/catalogue.js` (modify: a card "Local files of set components" with one row per slot and the warnings).
  - `tests/integration/cli_catalog.rs` (test).
  - `crates/narsor-web/ui-tests/catalogue.test.mjs` (test; add `local_files: [], local_file_warnings: []` to the `proposal` fixture).
- **Approach:** one line per slot: `  team/claude-home agents -> .claude/AGENTS.md: ~/.claude/AGENTS.md (mapped)`; without a mapping the path part reads `no mapping`. Warnings follow under "Warnings of local files:". In all three clients the block shows when the slot list or the warning list is not empty, and only then; the web card holds both lists. The web renders every value as text, never as markup.
- **Patterns to follow:** `unused` and `secrets` in `catalog_text.rs`; the `Lines` and `Secrets` components in `catalogue.js`.
- **Test scenarios:**
  - Covers AE7. `cli_catalog.rs`: `catalog diff` for a set with one mapped and one unmapped optional slot prints both lines with `(mapped)` and `(unmapped (optional))`, the target and the local path. The TUI shows this same text, so no separate TUI test is added.
  - `cli_catalog.rs` and `catalogue.test.mjs`: a proposal with one R7 warning and no declared slot still shows the block with the warning.
  - Covers AE7. `catalogue.test.mjs`: a proposal with a `missing` and a `mapped` slot renders a "Local files of set components" card with both rows and their state text; a slot path that holds `<b>` is shown as text.
- **Verification:** the three clients show the same four state texts from the same proposal data.

### U6. User and developer documentation

- **Goal:** one place describes slots and mappings, and every older description agrees with it.
- **Requirements:** R18.
- **Dependencies:** U1–U5 (the texts quote the final messages and keys).
- **Files:**
  - `docs/user/catalogue.md` (modify: new subsection "Local files of a set component" under "Components", with the `component.yaml` and `catalog-sets.yaml` examples, a table of the four states, the link and size rules, the left-out rule, the "another computer" rule, and the credentials warning).
  - `docs/user/local-docker.md` (modify: "The start script and its files": the limit row says the 512 KiB also cover local files of a set component, and one sentence links to the new subsection; "The component file": `local_files` in the key table, refused for an own component).
  - `docs/user/task-image.md` (modify: "Changes without an image build" lists a change of a mapped local file).
  - `docs/user/cli.md` (modify: `catalog` — the proposal also lists the local files of set components).
  - `docs/user/tui.md` and `docs/user/web.md` (modify: one line each that the proposal shows the slots, linking to the new subsection).
  - `examples/catalog/catalog-sets.yaml.example` (modify: a commented `local_files` example and the set-file comment for a component with slots).
  - `docs/dev/components.md` (modify: the `narsor-catalog-client` row names `local_files.rs`).
  - `crates/narsor-catalog-client/src/lib.rs` (module table, done in U3).
- **Approach:** write under `docs/dev/writing-docs.md`: one place per topic, tables over prose, English. The "claude-home" workaround has no description in `docs/` today; the new subsection states that a set component with slots replaces a hand-copied local component. Keep the warning: the files must hold no credential, every task that uses the component can read them, and Narsor does not mask them.
- **Test expectation:** `tests/integration/docs_links.rs` passes with the new anchor and links. No other test: documentation only.
- **Verification:** a search of `docs/user` for `files/` and "512 KiB" finds no text that contradicts R13 or the new subsection.

---

## Scope Boundaries (planning)

### Considered and not built

- A consent prompt before the first read of a local path: R8 makes the mapping the consent. Evidence that would change this: an owner report of a set that read a file without a mapping (impossible by construction).
- A marker in the approved version that tells slot content from git content: only needed for the KTD4 edge case. Evidence that would change this: a real case of a set approved only from a computer that never fetched it.
- A cap on the time of a read of a large mapped directory: the byte budget of KTD6 already stops the read.
- A refusal of known credential files such as `~/.claude/.credentials.json` in a mapped directory: R8 makes the owner's mapping the consent, and the proposal shows each added file with its text in the set's differences before the approval. The U6 warning names this file. Evidence that would change this: an owner who approved such a file without seeing it.

### Deferred to Follow-Up Work

- A CLI command or a form to edit mappings (out of scope by the Product Contract).
- `local_files` for owner components, and proposals B, C and D of issue #296.

---

## Risks

| Risk | Mitigation |
| --- | --- |
| The strip of KTD2 removes git files below a target of a set that overlaps | KTD4 makes that overlap a problem on the fetched copy before the fill. |
| A mapped home directory holds a credential that then reaches every task | The warning in U6; the owner chooses each path. |
| Background checks of the TUI and the web read large directories often | The byte budget stops the read at 512 KiB per component. |
| A server of an older release gets a version with `local_files` | Its `validate` refuses the unknown key, so the approval fails with a visible problem and nothing is activated. Client and server ship in one release. |

---

## Verification Contract

| Gate | Command | Proves |
| --- | --- | --- |
| Unit and integration tests | `cargo test --workspace` | U1–U5 scenarios, `docs_links` (U6) |
| Web UI tests | `node --test crates/narsor-web/ui-tests/*.mjs` | U5 web scenarios |
| Build | `cargo build --workspace --bins` | the new `ClientOptions` field at every site |

No `#[ignore]`d test is needed: AE1 is proven at the start-manifest seam, which existing tests (`tests/integration/catalogue_versions.rs`, `crates/narsor-controller/src/local/container/tests.rs`) already connect to `NARSOR_COMPONENT_FILES` in a container.

---

## Definition of Done

- Every U1–U6 test scenario exists and passes; AE1–AE7 each have at least one test marked `Covers AE<N>`.
- `cargo test --workspace` and the web UI tests pass.
- No change in `crates/narsor-controller*`, `crates/narsor-server/src/catalogue/`, `crates/narsor-engine/src/catalogue.rs` or `crates/narsor-catalog/src/layout.rs`.
- The documents of U6 are updated and agree with the final message texts.
- No dead code from abandoned attempts is left in the diff.
