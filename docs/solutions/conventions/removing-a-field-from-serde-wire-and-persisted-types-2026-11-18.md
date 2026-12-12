---
title: "Removing a field from serde wire and persisted types"
date: 2026-11-18
last_updated: 2026-12-12
category: conventions
module: narsor-protocol, narsor-engine/observers, narsor-model/environment, narsor-web, src/cli, src/tui
problem_type: convention
component: tooling
severity: medium
applies_when:
  - "A field is removed from a protocol request, view or response type"
  - "A field is removed from a type that is stored on disk (records, configs)"
  - "A removed field is part of the bytes that a content hash covers (an identity or digest of stored data)"
  - "A field is removed from a script or runner contract that has a version number"
  - "A change touches crates/narsor-web/ui/js"
tags:
  - serde
  - deny-unknown-fields
  - wire-compat
  - persisted-records
  - content-hash
  - launch-spec-digest
  - version-skew
  - contract-version
  - web-ui
  - node-tests
---

# Removing a field from serde wire and persisted types

## Context

The observer `source` field was removed from every layer at once: the
engine model, `CreateObserverRequest`, `ObserverView`, the script stdin
document, the CLI, the TUI, the web UI, the docs and the tests (PR
glakartur/narsor#112, plan
`docs/plans/2026-11-18-001-refactor-remove-observer-source-field-plan.md`).
The compiler finds every Rust use of the field. It does not tell you how
each serde type behaves for data and clients of the old version. Each kind
of type fails in a different way, and one part of the repository (the web
UI Node tests) is not checked by `cargo test`.

## Guidance

Before you remove the field, classify each type that holds it. Each kind
has a different effect on old data and old clients:

| Kind of type | serde attribute | Effect of the removal | What to do |
|---|---|---|---|
| Request that the server reads (`CreateObserverRequest`) | `#[serde(deny_unknown_fields)]` | An old client that still sends the field gets `400 invalid_request` (`unknown field ...`). | Keep `deny_unknown_fields` for a hard removal. Add a test that sends the old field and expects the refusal. |
| View or response that the client reads (`ObserverView`) | no `deny_unknown_fields` | A new client reads an old server without problems. An **old** client that declared the field as a required `String` cannot read a new server. The whole `Vec<ObserverView>` fails, so list, show and queue views break. | Ship the server and the clients together. Add an update-order section to `docs/operations/updates.md`. |
| Record stored on disk (`ObserverConfig`, `ObserverRecord`) | no `deny_unknown_fields` | Old records load, and serde ignores the stale key. The next save removes it. No migration and no `record_version` bump are necessary. | Add a store test that loads an old-shape record and checks that the saved file has no key. This test stops a later `deny_unknown_fields` from breaking old data directories without notice. |
| Stored data that a content hash covers (`ResolvedEnvironment`, `ResolvedImage` inside `TaskLaunchSpec`) | hand-written `Serialize` | The hash input changes. `TaskLaunchSpec::digest_is_valid` and `check_pinned_digest` refuse every stored task whose bytes differ. | Write back the stored bytes unchanged. See "Fields that a content hash covers" below. |
| Versioned script contract (`ScriptInput`, `contract_version`) | — | A script that reads the field gets `null` and no error. | Decide whether to bump the version. A bump stops every approved script until it is saved and approved again. Here the version stayed `2`, and the user docs say that `observer.source` is gone. |

### Fields that a content hash covers

`ResolvedEnvironment::compute_identity` hashes `serde_json::to_value(self)`,
and `TaskLaunchSpec::compute_digest` embeds the whole `environment`
(`crates/narsor-model/src/domain/environment.rs`,
`crates/narsor-model/src/domain/task.rs`). For such a type, "serde ignores
the stale key" is not enough: every stored value of the removed key must be
written back byte for byte, or the stored task stops verifying.

- **Keep the stored value, do not write an assumed constant.** Keep a
  private field that holds the stored value as opaque data, and serialize it
  back unchanged. Default it to empty, so a new value writes what the old
  code wrote for "nothing":

  ```rust
  /// The per-step images, now removed, of a task created before: kept as
  /// stored and written back unchanged, so its identity and launch-spec
  /// digest still verify. Never read; empty for a new environment.
  #[serde(default, rename = "step_images")]
  stored_step_images: BTreeMap<String, serde_json::Value>,
  ```

- **Write a constant only with proof.** A constant is safe only when every
  writer of the old code, in every shipped configuration, wrote that one
  value. Check the writers in the base commit, not the plan. Example:
  `ResolvedImage` still writes `tag_resolved: false`. That is safe, because
  the base code wrote `true` only through an image resolver, and the only
  resolver that production wired (`NoTagResolution`) refused every tag. Only
  tests used `StaticImageResolver` through `with_image_resolver`.
- **Capture one fixture per historic value shape.** Generate each fixture
  with the base code, with its pinned digest, and test that it loads and
  passes `digest_is_valid` and `check_pinned_digest`. A fixture with only the
  default (empty) value does not find this defect: also capture one with a
  non-empty value.

Then remove the field and follow the compiler errors. Do not keep the
field with `#[serde(skip)]` or a deprecated alias: that makes a second
removal necessary later.

After the Rust build is clean, search the parts that the compiler does not
check:

```sh
# JS, docs, shell and JSON fixtures in tests
grep -rn '"source"\|\.source\b\|--source' crates/narsor-web docs/user workflows tests
# The web UI unit tests: cargo test and CI do not run them
node --test crates/narsor-web/ui-tests/*.mjs
```

## Why This Matters

- `cargo test --workspace` passed while
  `crates/narsor-web/ui-tests/queues.test.mjs` still expected `source` in
  the create form. Only a code review found it. CI does not run the Node UI
  tests, so a JS regression in `crates/narsor-web/ui` stays green.
- The view-type failure only appears with **mixed versions**. All tests run
  one build against itself, so no test can show that an old CLI breaks on a
  new server. Only the update notes can protect the operator.
- The persisted-record compatibility depends on an attribute that is
  *absent*. Without a test, someone can add `deny_unknown_fields` to a
  record type later, and every data directory with old records stops
  loading.

- The removal of `ResolvedEnvironment.step_images` (plan
  `docs/plans/2026-12-12-0018-refactor-k8s-deployment-security-policy-plan.md`,
  KTD3) first wrote the constant `step_images: {}`. The plan assumed that
  every stored launch spec had an empty map. That was false: the local
  `process` work mode never refused `states.<id>.image`, and the docker and
  Kubernetes backends refused it only at launch, after task creation had
  stored the spec. So tasks with a non-empty map existed, and their identity
  and digest stopped verifying. The fixture test passed, because its fixture
  had an empty map. Only a code review found the defect.

## When to Apply

- When you remove or rename a field on a type in `narsor-protocol`, or on
  any type that is stored on disk or sent to a script.
- When the removed field is inside data that an identity, digest or other
  content hash covers.
- When you edit `crates/narsor-web/ui/js`: run the Node tests, because
  `cargo test` does not.

## Examples

A test that keeps the hard removal (protocol unit test):

```rust
let old_client = serde_json::json!({"name": "jira-new", "source": "jira"});
let error = serde_json::from_value::<super::CreateObserverRequest>(old_client).unwrap_err();
assert!(error.to_string().contains("unknown field `source`"), "{error}");
```

A store test that proves an old record loads and loses the key on save:

```rust
let lock = store.lock(&jira).unwrap();
store.save(&lock, &mut saved, now()).unwrap();
let raw: serde_json::Value = serde_json::from_slice(
    &fs::read(root.paths().observer_record_file(jira.as_str())).unwrap(),
).unwrap();
// The removed `source` label of an older record goes with the next save.
assert!(raw["config"].get("source").is_none());
```

A fixture test for stored, hashed data
(`tests/integration/launch_spec_contract.rs`, fixtures
`tests/fixtures/persisted/launch_spec_before_step_images_removal.json` and
`launch_spec_with_step_images_before_removal.json`, both generated with the
code before the removal):

```rust
let stored =
    include_str!("../fixtures/persisted/launch_spec_with_step_images_before_removal.json");
let pinned = serde_json::from_str::<serde_json::Value>(stored).unwrap()["digest"]
    .as_str()
    .unwrap()
    .to_owned();
let spec: TaskLaunchSpec = serde_json::from_str(stored).expect("the stored spec loads");
assert!(spec.digest_is_valid());
assert_eq!(spec.check_pinned_digest(&pinned), Ok(()));
```

A removed CLI option is a plain clap error (exit code `2`). Test it with
`Cli::try_parse_from`, because the test helper panics on parse errors:

```rust
let error = Cli::try_parse_from(["narsor-cli", "observer", "create", "gitlab-mr", "--source", "gitlab"])
    .unwrap_err();
assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
assert_eq!(error.exit_code(), 2);
```

## Related

- `docs/operations/updates.md`, section "Update that removes the observer
  source field": the update-order note for this change.
- `docs/solutions/design-patterns/output-contract-once-per-session-runtime-marker-2026-11-12.md`:
  a different serde persistence question (a runtime-only field that must
  stay out of stored definitions).

Sources: PR glakartur/narsor#112. Hashed-field section:
review fix on branch `refactor/k8s-deployment-security-policy` (PR not
merged as of this writing).
