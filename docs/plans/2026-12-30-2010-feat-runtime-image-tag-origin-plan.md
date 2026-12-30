---
title: Runtime Image Tag by Origin - Plan
type: feat
date: 2026-12-30
topic: runtime-image-tag-origin
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Runtime Image Tag by Origin - Plan

## Goal Capsule

- **Objective:** A person who reads an image reference in a registry, in a Pod or in the local engine can see where the runtime came from: the owner's catalogue (`local`) or a catalog set (its prefix). The repository already shows the kind, so the tag does not repeat it.
- **Means:** `build_image` writes the tag `<origin>-<hash12>-<id12>`, where origin is the set prefix or `local` (KTD1). The set prefix `local` is reserved so that the two origins cannot look the same (KTD2).
- **Product authority:** the confirmed scope of this task (route: change), restated in the Product Contract. The Product Contract wins on behavior; the KTDs win on mechanism.
- **Execution profile:** one pull request, units U1 to U3 in order.
- **Stop conditions:** stop and report if any code turns out to parse the tag of a runtime image (the plan relies on there being none), or if a change to `set_prefix_problem` in `narsor-protocol` seems necessary.
- **Who finishes:** the implementing agent runs `cargo test --workspace` and commits on the working branch. No push without a request.
- **Open blockers:** none.

---

## Product Contract

### Summary

A runtime image gets the tag `<origin>-<hash12>-<id12>` in the repository of its kind. The origin is the set prefix for a set's runtime and `local` for the owner's runtimes. This applies to pushed images and to images the local engine keeps. A `catalog-sets.yaml` entry with the prefix `local` is refused with an entry problem. Images built before the change keep their old tags and still work.

### Problem Frame

The tag today begins with the runtime key: `runner-…`, `automation-…`, `team-runner-…`. The repositories `narsor-runner-image` and `narsor-automation-image` already carry the kind, so the kind is said twice. The owner's images have no origin marker at all, so a person cannot tell an owner image from a set image without knowing every set prefix.

### Requirements

**Image tag**

- R1. The tag of a runtime image is `<origin>-<hash12>-<id12>` in the repository of its kind, for a push and for a local-engine build.
- R2. The origin of the owner's runtimes is `local`. The origin of a set's runtime is its set prefix.
- R3. The tag does not contain the runtime kind.

**Reserved prefix**

- R4. A `catalog-sets.yaml` entry with the key `local` has a prefix problem that says `local` is reserved for the owner's catalog. Other valid prefixes, for example `team`, get no new problem.

**Compatibility and documentation**

- R5. Images and references built before the change keep their tags and keep working. Nothing is re-tagged or removed.
- R6. `docs/user/task-image.md`, `docs/user/catalogue.md` and `docs/operations/updates.md` describe the new tag and the reserved prefix.

### Acceptance Examples

- AE1. **Covers R1, R2, R3.** Given the owner's catalogue with a runner and an automation runtime, when an approval pushes both, then each tag starts with `local-` and contains neither `runner-` nor `automation-`.
- AE2. **Covers R1, R2, R3.** Given a set registered as `team` with an automation runtime, when an approval pushes it, then the reference is `<prefix>/narsor-automation-image:team-<hash12>-<id12>@sha256:<digest>`.
- AE3. **Covers R4.** Given `catalog-sets.yaml` with the entries `team` and `local`, when the registrations are checked, then `sets.local` has one problem that starts with `prefix:` and `team` has none.

### Scope Boundaries

- Not in scope: re-tagging or removing images that are already pushed or kept by the local engine (R5).
- Not in scope: changes to repository names, digest references, or how an image is found (the active version stores the reference or the local image id, not a tag that is read back).
- Not in scope: changes to the shared `set_prefix_problem` rule in `crates/narsor-protocol/src/identifier.rs`. `local` stays a valid prefix for qualified names in general; only the registration refuses it (KTD2).
- Considered and not built: a check that refuses an already-approved set `local/...` runtime key in a stored active version. No such key can come from a registration after this change, and an old one keeps working because nothing reads the tag back. Evidence that would change this: a known instance with a set registered as `local`.

#### Deferred to Follow-Up Work

- Clean-up of old tags in registries (`runner-…`, `automation-…`, `<prefix>-<kind>-…`): an operator task, outside this change.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **The origin comes from `RuntimeKey::set()`, with `local` for `None`.** `build_image` in `crates/narsor-catalog-client/src/images/local.rs` replaces `key.wire().replace('/', "-")` with the set prefix or `local`. The registry prefix stays in front for a push, unchanged. This keeps one place that builds the tag. The `id12` part still makes every build unique, so two builds never share a tag.
- KTD2. **The reservation lives in `RegisteredSet::problems`, not in `set_prefix_problem`.** The scope names `CatalogSetEntry::problems`; the type in `crates/narsor-model/src/domain/catalog_set.rs` is `RegisteredSet` and its `problems` is the entry check. The problem is pushed as `prefix: 'local' is reserved for the owner's catalog`, after the existing `set_prefix_problem` check, so `Registrations::problems` reports it as `sets.local: prefix: …` and `ReadRegistrations` in `crates/narsor-catalog/src/sets/sync.rs` treats the entry like any other entry with a bad prefix.
- KTD3. **One public constant for the word `local`.** Put a public constant (for example `OWNER_ORIGIN`, the exact name is the implementer's choice) next to `RegisteredSet` in `crates/narsor-model/src/domain/catalog_set.rs`. `build_image` uses it too; `narsor-catalog-client` already depends on `narsor-model`. Then the tag and the reservation cannot use different words.

### Assumptions

- **No code reads the tag back.** Checked: the active version stores `TaskImageReference::Registry { reference }` or `TaskImageReference::Local { id, daemon_id }`; the only tag check outside the build is the Kubernetes pin check in `crates/narsor-controller/src/kubernetes/manifest.rs`, which compares the digest. Old tags therefore keep working (R5). Not taken: a migration of stored references, which nothing needs.
- **`CatalogSetEntry` in the scope means `RegisteredSet`.** The file has no `CatalogSetEntry`; `RegisteredSet::problems` is the per-entry check the scope describes. Not taken: a new type with the scoped name, which would add a second entry check.
- **A set registered as `local` is refused, not renamed automatically.** The owner renames it in `catalog-sets.yaml` (no known use today). Not taken: an automatic rename or a warning only, because a warning would leave tags where a set image and an owner image look the same.
- **The reservation is exact and case-sensitive.** `Local` is already refused by `set_prefix_problem` (upper case). Prefixes such as `local-tools` stay valid; their tags start with `local-tools-`, which a reader can still tell apart because the owner's tag continues with 12 hex characters. Not taken: reserving every prefix that starts with `local`, which the scope does not ask for.
- **The tests stay in the integration file.** `local.rs` has no unit-test module, and the existing tag assertions live in `tests/integration/catalogue_images.rs` with `FakeDocker`. Not taken: a new unit test for a tag helper, which would test a private function.

### Sources

- `crates/narsor-catalog-client/src/images/local.rs` — `build_image`, the tag comment "A set's runtime `team/runner` is `team-runner` in the tag".
- `crates/narsor-protocol/src/controller/task_image.rs` — `RuntimeKey::set()`, `RuntimeKey::wire()`.
- `crates/narsor-model/src/domain/catalog_set.rs` — `RegisteredSet::problems`, `Registrations::problems`, test `a_bad_registration_entry_is_a_problem_named_by_its_key`.
- `docs/plans/2026-12-29-1823-feat-runtime-image-repositories-plan.md` — the previous change that introduced the repositories by kind and the tag in the reference.

---

## Implementation Units

### U1. Tag by origin in the build

- **Goal:** the build gives the tag `<origin>-<hash12>-<id12>` (R1, R2, R3).
- **Requirements:** R1, R2, R3, R5; KTD1, KTD3.
- **Dependencies:** U2 for the constant (KTD3). If U2 lands later, U1 may first use the literal and U2 replaces it.
- **Files:**
  - `crates/narsor-catalog-client/src/images/local.rs` (modify `build_image` and its tag comment)
  - `tests/integration/catalogue_images.rs` (modify two tests)
- **Approach:**
  1. Compute the origin from `key.set()`, falling back to the constant of KTD3.
  2. Build the name as `<repository of the kind>:<origin>-<hash12>-<id12>`; keep the `<registry prefix>/` part for a push.
  3. Update the comment above the tag to give the new shape and one example of each origin.
- **Patterns to follow:** the existing `parts` helper and `ImageReference::parse` in `each_runtime_kind_is_pushed_to_its_own_repository_where_the_owner_says`.
- **Test scenarios** (in `tests/integration/catalogue_images.rs`; this seam catches the tag that really reaches the registry reference through `FakeDocker`, and misses a real registry's tag rules, which `ImageReference::parse` approximates):
  - Covers AE1. `each_runtime_kind_is_pushed_to_its_own_repository_where_the_owner_says`: replace `tag.starts_with("{kind}-")` with: the tag starts with `local-`, does not contain `runner-` or `automation-`, and after `local-` has two `-`-separated parts of 12 characters each (hash, id). The loop already runs for both kinds and for two registry settings.
  - Covers AE2. `a_set_automation_runtime_is_pushed_to_the_automation_repository_with_its_set_in_the_tag`: replace `starts_with("team-automation-")` with: the tag starts with `team-`, does not contain `automation`, and after `team-` has two parts of 12 characters. The repository and digest assertions stay.
  - Covers AE1 for the local engine. `only_a_runtime_whose_definition_changed_gets_a_new_image` (Docker target, no registry): after the first approval it already asserts `docker_fake.builds().len() == 2`. Add: the set of `BuildRequest::tag` values has one tag that starts with `narsor-runner-image:local-` and one that starts with `narsor-automation-image:local-`, and neither has a registry prefix or contains `runner-` or `automation-` after the `:`.
- **Verification:** the three assertions pass, and no other test in the workspace expects a tag that starts with the kind.

### U2. Reserve the set prefix `local`

- **Goal:** a registration with the key `local` has a prefix problem (R4).
- **Requirements:** R4; KTD2, KTD3.
- **Dependencies:** none.
- **Files:**
  - `crates/narsor-model/src/domain/catalog_set.rs` (modify `RegisteredSet::problems`, add the constant, extend a test)
- **Approach:**
  1. Add the public constant of KTD3 with a doc comment: the origin of the owner's runtimes in image tags, reserved as a set prefix.
  2. In `RegisteredSet::problems`, when `set_prefix_problem` gives no problem and the prefix equals the constant, push `prefix: 'local' is reserved for the owner's catalog`.
  3. Update the module doc comment where it lists the prefix rules, if it lists them.
- **Patterns to follow:** the existing `prefix:` problem in `RegisteredSet::problems`.
- **Test scenarios** (in the `tests` module of `crates/narsor-model/src/domain/catalog_set.rs`; this seam catches the entry check and its `sets.<key>:` naming, and misses the client output, which already shows every registration problem through the same path):
  - Covers AE3. `a_bad_registration_entry_is_a_problem_named_by_its_key`: add `local` to the table of bad keys. The test already asserts that the file with `team` and the bad key has exactly one problem and that it starts with `sets.<key>: prefix:`, which also proves `team` has none. Add one assertion that the `local` problem contains `reserved`.
- **Verification:** the test passes, and `a_valid_registration_without_ref_or_secret_reads` still passes unchanged.

### U3. Documentation

- **Goal:** the user and operator docs describe the new tag and the reserved prefix (R5, R6).
- **Requirements:** R5, R6.
- **Dependencies:** U1, U2 (the docs describe their behavior).
- **Files:**
  - `docs/user/task-image.md` — section "The image names in a registry": change the sentence "The tag shows the runtime, the build hash and the image id" to name the origin (`local` or the set prefix). In the table, the references become `<prefix>/narsor-runner-image:local-<hash12>-<id12>@sha256:<digest>`, `<prefix>/narsor-automation-image:local-<hash12>-<id12>@sha256:<digest>`, and for the set row `<prefix>/narsor-runner-image:team-<hash12>-<id12>@sha256:<digest>`. Add one sentence that an image of the local engine has the same name without the registry prefix.
  - `docs/user/catalogue.md` — the row *the key of the entry* (prefix rules, near "1–32 characters of `[a-z0-9-]`"): add "`local` is reserved for the owner's catalog."
  - `docs/operations/updates.md` — a new section at the top, before "Update to runtime image repositories by kind", for example "Update to runtime image tags by origin": a short "What changes" table (tag before and after, for the owner and for a set), then "After the update": new builds get new tags, old images keep their old tags and still work, nothing is cleaned up, and a set registered as `local` is refused until the owner renames its key in `catalog-sets.yaml`. Link to the task-image section.
- **Approach:** follow `docs/dev/writing-docs.md`: one place per topic (the tag format is stated in `task-image.md`; `updates.md` links to it), tables over prose.
- **Test expectation:** the `docs_links` test in `tests/integration/main.rs` passes with the new link.
- **Verification:** a grep of `docs/user`, `docs/operations` and `docs/install` finds no other tag example of the shape `runner-<hash12>`, `automation-<hash12>` or `<set>-<kind>-<hash12>`. Checked during planning: only `docs/user/task-image.md` has them.

---

## Verification Contract

| Gate | Command | Proves |
| --- | --- | --- |
| Workspace tests | `cargo test --workspace` | U1, U2 tests and `docs_links` (U3); no other test expects the old tag |
| Docs search | grep of `docs/user`, `docs/operations`, `docs/install` for the old tag shapes | No stale tag description (U3) |

No `#[ignore]`d test is needed: the tag reaches only `FakeDocker` in these tests.

---

## Definition of Done

- AE1, AE2 and AE3 hold through the tests named in U1 and U2.
- `docs/user/task-image.md`, `docs/user/catalogue.md` and `docs/operations/updates.md` describe the change; `docs_links` passes.
- `cargo test --workspace` passes.
- The diff has no code from abandoned attempts and no change to `set_prefix_problem`, repository names or image lookup.
