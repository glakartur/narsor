---
title: Runtime Image Repositories by Kind - Plan
type: feat
date: 2026-12-29
topic: runtime-image-repositories
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Runtime Image Repositories by Kind - Plan

## Goal Capsule

- **Objective:** A person who looks at the registry, or at a Pod, can see which runtime an image belongs to. Today the images of `runtime-runner` and `runtime-automation` share one repository, `narsor-task-image`, and differ only by tag and digest. The pushed reference also drops the tag, so the Pod shows only `repository@sha256:…`.
- **Means:** Each runtime kind gets its own fixed repository (`narsor-runner-image`, `narsor-automation-image`) below the same registry prefix. The push result keeps the tag: `<prefix>/<repo>:<tag>@sha256:<digest>`. Kubernetes gives this reference unchanged to the task Pod and to the automation worker Pod. The digest still pins the image.
- **Product authority:** the confirmed scope of this task (route: change), quoted in the Product Contract below. The Product Contract wins on behavior; the KTDs win on mechanism.
- **Execution profile:** one pull request, units U1 to U5 in order.
- **Stop conditions:** stop and report if the change needs a new field in a wire message, in `TaskImageRecord`, or in `ResolvedImage`; or if an old record (`…/narsor-task-image@sha256:…`) starts to fail validation, assembly or the Kubernetes pin check.
- **Who finishes:** the implementing agent runs `cargo test --workspace` and commits on the working branch. No push without a request.
- **Open blockers:** none.

---

## Product Contract

### Summary

The approval builds the image of a runner runtime into `<prefix>/narsor-runner-image` and the image of an automation runtime into `<prefix>/narsor-automation-image`. A catalog set runtime goes to the repository of its kind. After a push, the record has the reference `<prefix>/<repo>:<tag>@sha256:<digest>`. The task Pod and the automation worker Pod on Kubernetes use this reference as it is. Old records keep working.

### Problem Frame

Both runtime images build correctly, but they share the repository `narsor-task-image`. An operator who reads the registry or a Pod spec cannot tell a runner image from an automation image without the tag, and the stored reference has no tag at all (`pushed_digest` in `crates/narsor-docker/src/docker.rs` returns `<repository>@<digest>`). This is not a bug; it is a change of naming and of the reference format.

### Requirements

- R1. The repository of a runtime image follows the kind of the runtime: `narsor-runner-image` for `runtime-runner`, `narsor-automation-image` for `runtime-automation`. The build no longer uses the name `narsor-task-image` (`IMAGE_NAME` and the `registry_prefix` validation in `crates/narsor-catalog-client/src/images/local.rs`).
- R2. A catalog set runtime (for example `team/runner`) goes to the repository of its kind. The tag keeps its form: `<runtime key with '/' replaced by '-'>-<hash12>-<id12>`, for example `team-runner-…`.
- R3. After a push, the image record has the reference `<prefix>/<repo>:<tag>@sha256:<digest>`, not `<prefix>/<repo>@sha256:<digest>`. The task Pod and the automation worker Pod on Kubernetes get this reference unchanged.
- R4. The digest still pins the image. The Kubernetes controller and the task environment assembly still refuse a reference without a digest.
- R5. Tests and documentation that describe the image name or the reference format are updated.

### Acceptance Examples

- AE1. An approval with two runtimes and a push to a registry makes two repositories: `<prefix>/narsor-runner-image` and `<prefix>/narsor-automation-image` (test with the fake Docker in `narsor-catalog-client`'s integration test).
- AE2. The record of the published runner image has the reference `<prefix>/narsor-runner-image:runner-<hash>-<id>@sha256:<64 hex>`. The record of the automation image has `<prefix>/narsor-automation-image:automation-…@sha256:…`.
- AE3. The automation runtime of the set `team` has the reference `<prefix>/narsor-automation-image:team-automation-…@sha256:…`.
- AE4. `pushed_digest` returns `repo:tag@digest` on both paths: from the `docker push` output and from `RepoDigests` (test in `narsor-docker`).
- AE5. An automation worker Pod on Kubernetes with a `repo:tag@sha256:…` reference passes the pin check. A reference without a digest is still refused.
- AE6. A record with a reference in the old format (`…/narsor-task-image@sha256:…`) is still accepted and runs.
- AE7. `cargo test --workspace` passes.

### Scope Boundaries

Out of scope (from the confirmed scope):

- Republishing or migrating images that are already approved. Old records keep working; the new names appear at the next build.
- Image records of the local Docker mode without a push (the record holds an image id and a daemon id). The local tag changes with the repository name; the record does not change.
- A runtime without components that uses its base image as it is (its reference stays the base image, `ready_image` in `local.rs`).
- Removing the digest requirement; changes to Kyverno, Helm or the Narsor release images (`narsor-admin`).
- A new setting for the repository names.

### Key Decisions

- The repository names are fixed constants. There is no setting (session-settled: confirmed scope).
- Both repositories use the same registry prefix: `client.image.registry`, else the prefix of the last push (session-settled: confirmed scope).
- The reference field stays one string; no wire format or schema changes (session-settled: confirmed scope).

### Outstanding Questions

None blocking. See `Assumptions`.

Product Contract preservation: written from the confirmed scope by `ce-plan`; no upstream brainstorm.

---

## Planning Contract

### Current state (verified in the code)

| Place | Today |
| --- | --- |
| `crates/narsor-catalog-client/src/images/local.rs:46` | `const IMAGE_NAME: &str = "narsor-task-image";` one repository for every runtime. |
| `local.rs` `build_image` (around line 498) | Tag `{IMAGE_NAME}:{key with '/'→'-'}-{hash12}-{id12}`, prefixed with `<prefix>/` on a push; then `docker.push_image(&tag)` and `TaskImageReference::Registry { reference }`. |
| `local.rs` `registry_prefix` (line 585) | Checks that `{prefix}/{IMAGE_NAME}:probe` parses as an `ImageReference`. |
| `crates/narsor-docker/src/docker.rs` `pushed_digest` (line 1074) | Returns `{repository_of(tag)}@{digest}` from the push output or from the one matching `RepoDigests` entry. |
| `docker.rs` `podman_push` (line 747) | Third path: returns `{repository_of(reference)}@{digest}` from `--digestfile`. |
| `crates/narsor-docker/src/docker_fake.rs` `push_image` (line 499) | Returns `{repository_of(reference)}@sha256:<sha256 of the image id>`. |
| `crates/narsor-docker/src/docker.rs` trait doc (line 256) | "returns the pushed image by digest, `<repository>@sha256:<64 hex>`". |
| `crates/narsor-model/src/domain/task_image_record.rs` `pinned_reference_problem` | `ImageSpec::pinned(reference).check()`: accepts any reference with a digest, tag or not. No change needed. |
| `crates/narsor-model/src/domain/environment.rs` `ImageReference::parse` / `pinned` | Parses `repository[:tag][@sha256:…]`; `pinned(&digest)` returns `repository@digest` (drops the tag). |
| `crates/narsor-controller-runtime/src/environment/images.rs` `published_image` | A registry record becomes `ResolvedImage { reference: <record reference>, pinned: repository@digest, … }`. So after this change `reference` holds the tag and `pinned` does not. |
| `crates/narsor-controller/src/kubernetes/manifest.rs` `check_image` (line 223) | The task Pod's base image, the runtime bundle and each tool use `image.pinned`, and a tag is refused (`parsed.tag.is_some()`). |
| `crates/narsor-controller-runtime/src/backend.rs` `WorkerSpec::of` (line 258) | `WorkerSpec.image = published_image(..).pinned` (`repository@digest`). Shared by the local Docker worker and the Kubernetes worker. |
| `crates/narsor-controller/src/kubernetes/automation_worker.rs` `pinned` (line 265) / `create_worker` | Checks `ImageSpec::pinned(..).check()` (a tag is already allowed); the Pod's container image and the `narsor.dev/task-image` annotation are `launch.worker.image`. |
| `crates/narsor-controller-runtime/src/controller.rs:481` | `image_outdated` compares `own.pinned != active.pinned` (`repository@digest`). |
| `crates/narsor-controller/src/local/container/mod.rs` `run_image` | The local Docker mode runs `image.pinned`. Local image preparation and garbage collection key on these strings. |
| `docs/operations/cluster-contract.md:432` | The sample admission policy matches `@sha256:[0-9a-f]{64}$`: a `repo:tag@sha256:…` reference still passes. |

### Key Technical Decisions

- **KTD1. The repository comes from `RuntimeKey::kind()`.** Replace `IMAGE_NAME` with a function `repository_name(kind: RuntimeKind) -> &'static str` (two constants, `RUNNER_IMAGE_NAME = "narsor-runner-image"` and `AUTOMATION_IMAGE_NAME = "narsor-automation-image"`). `build_image` uses `repository_name(key.kind())`. A set runtime `team/automation` thus goes to `narsor-automation-image` with the tag `team-automation-<hash12>-<id12>` (R1, R2). The local tag (no push) changes to the same repository names (scope: the local record does not change).
- **KTD2. The registry prefix check probes both names.** `registry_prefix` checks that `{prefix}/{name}:probe` parses for each of the two names. One helper loops over `[RuntimeKind::Runner, RuntimeKind::Automation]`; the error text stays as it is.
- **KTD3. The push functions return `repo:tag@digest`.** `pushed_digest` keeps its matching rule (it finds the digest of the repository of the tag, Docker Hub names normalised), but formats the result as `{tag}@{digest}`, where `tag` is the full reference that was pushed. `podman_push` and `FakeDocker::push_image` change the same way, so the three paths agree. The trait doc of `push_image` says `<repository>:<tag>@sha256:<64 hex>`. The function name `pushed_digest` stays (rename is noise); its doc comment changes.
  - A reference passed to `push_image` without a tag (not a case Narsor makes) gives `repository@digest` as before, because the tag is part of the input only when present.
- **KTD4. Kubernetes uses the published reference, not a rebuilt `repository@digest`.** Add `ResolvedImage::pull_reference(&self) -> &str` in `narsor-model`: it returns `reference` when `reference` parses as an `ImageReference` whose digest equals `self.digest`; otherwise `pinned`. Rationale:
  - `ResolvedImage.reference` already holds the record reference (with the tag after this change), and `pinned` stays `repository@digest`. No field changes, no new serialized bytes, so the environment identity and the launch-spec digest of stored tasks do not change.
  - Historic stored images (`ImageSource::Repository`, `Workflow`, `GlobalTaskImage`) may have a tag-only `reference` with the digest kept apart; the fallback to `pinned` keeps them working.
  - Old records (`…/narsor-task-image@sha256:…`) give `reference == pinned`, so the Pod is the same as before (AE6).
- **KTD5. Only the task Pod's base image accepts a tag on Kubernetes.** In `manifest.rs`, the base image uses `pull_reference()` and a check that requires a digest equal to `image.digest` and allows a tag. The runtime bundle and the tools keep the strict `repository@digest` check: they are not runtime images (scope).
- **KTD6. The automation worker carries both forms.** `WorkerSpec` gets a new field `reference: String` = `published_image(..).pull_reference()`. The Kubernetes worker Pod's container image is `launch.worker.reference`; the `narsor.dev/task-image` annotation and `WorkerSpec.image` stay `pinned`. The local Docker worker keeps `WorkerSpec.image`. `WorkerSpec` is an in-process struct (not a wire type), so a field is cheap. `create_worker` runs its existing `pinned(..)` check on `reference` too (AE5).
- **KTD7. "Outdated" compares only the pinned digest form.** `image_outdated` keeps `own.pinned != active.pinned`. A new tag on the same digest does not make a running task outdated (assumption of the scope). No code change; one test documents it.
- **KTD8. The local Docker mode stays on `pinned`.** `run_image` and the local worker use `repository@digest` as today. Their image preparation, pull state and garbage collection key on these strings; changing them is outside the scope (which names only Kubernetes Pods).

### High-Level Technical Design

```mermaid
flowchart LR
    approve["approval (client)<br/>build_image"] -- "tag = prefix/narsor-{kind}-image:key-hash-id" --> push["push_image<br/>(docker / podman / fake)"]
    push -- "prefix/repo:tag@sha256:d" --> record["TaskImageRecord<br/>image.reference"]
    record --> resolve["published_image<br/>ResolvedImage"]
    resolve -- "reference = repo:tag@d<br/>pinned = repo@d" --> k8s["Kubernetes: pull_reference()<br/>task Pod, worker Pod"]
    resolve -- "pinned = repo@d" --> local["local Docker mode<br/>(unchanged)"]
    class approve,push,record narsor
    class k8s focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
```

Directional sketch of `pull_reference` (not an implementation spec):

```text
pull_reference(image):
    if parse(image.reference) has digest == image.digest: return image.reference
    else: return image.pinned
```

### Assumptions

| Assumption | Options not taken, and why |
| --- | --- |
| The repository names are the fixed constants `narsor-runner-image` and `narsor-automation-image`; no setting. | A setting: out of scope (confirmed). |
| Both repositories share one registry prefix (`client.image.registry`, else the last prefix used). | A prefix per kind: needs a setting; out of scope. |
| The prefix check validates that a reference parses with each new name (KTD2). | Check only one name: both names have the same character set today, but probing both keeps the check true if a name changes. |
| The reference field stays one string; no wire or schema change. | A separate `tag` field: would change the record format; not needed. |
| Kubernetes reads the tagged reference through `ResolvedImage::pull_reference()` (KTD4), not by changing `ResolvedImage.pinned`. | Make `published_image` set `pinned` to the full reference: changes the documented meaning of `pinned` (`repository@digest`), changes the local Docker run string and its image cache keys, and makes a re-tag of the same digest count as outdated. Rejected. Use `reference` for every Kubernetes image: would also pass a tagged bundle or tool reference; out of scope. |
| The worker gets a new in-process field `WorkerSpec.reference` (KTD6). | Change `WorkerSpec.image` for both backends: would change the local Docker worker's image string and its pull and garbage-collection keys. Rejected. |
| `image_outdated` keeps comparing `pinned` (KTD7): a change of only the tag or the repository name of the same digest does not make a running task outdated. | Compare `reference`: would flag a re-tag; contradicts the scope. |
| The Podman push path changes with the Docker paths (KTD3). | Leave Podman on `repo@digest`: two formats for the same action; R3 says "after a push". |
| The local tag (no push) uses the new repository names too. | Keep `narsor-task-image` locally: scope says the local tag changes with the repository name. |
| A registry that needs a repository to exist before a push (for example Amazon ECR) needs the two new repositories created by the operator. Documented in Updates; no code. | Auto-create repositories: needs registry APIs; out of scope. |
| The Kyverno site profile and the sample admission policy (`@sha256:[0-9a-f]{64}$`) accept `repo:tag@sha256:…`; no change. | — (verified by the scope and by `docs/operations/cluster-contract.md:432`). |

### Sequencing

U1 (docker push format) → U2 (repository names in the client) → U3 (Kubernetes reads the tagged reference) → U4 (backward compatibility and outdated tests) → U5 (documentation). U1 and U2 can be one commit each; U3 depends on U1 only for the end-to-end meaning, not for compile.

---

## Implementation Units

### U1. The push returns `repo:tag@digest`

**Goal:** R3 (record side), AE4.

**Files:**
- `crates/narsor-docker/src/docker.rs`: `pushed_digest` formats `{tag}@{digest}` on both paths; `podman_push` returns `{reference}@{digest}`; doc comments of `push_image` (trait, line 256) and of `pushed_digest`.
- `crates/narsor-docker/src/docker_fake.rs`: `push_image` returns `{reference}@sha256:<hex>`.

**Approach:** keep `repository_of` and `normalised_repository` for matching `RepoDigests`; only the formatted result changes. Do not add the tag twice: the input `tag` is already `<repository>:<tag>`.

**Tests:**
- `crates/narsor-docker/src/docker.rs`, `the_pushed_digest_is_the_one_of_this_push_of_the_tags_repository` (rename to `the_pushed_reference_keeps_the_tag_and_the_digest_of_this_push`): update the table. Every `Some(..)` expectation becomes `{tag}@{digest}`, for example `registry.example/team/narsor-runner-image:t@sha256:aaa…`. Cover: push-output path; Docker Hub push-output path (`docker.io/team/narsor-runner-image:t@…`); `RepoDigests` path with Docker Hub normalisation; `RepoDigests` path with a registry port (`localhost:5000/x/narsor-runner-image:t@…`). Keep the `None` rows (two digests, `[]`, `null`, wrong host). Use the new repository names in the fixtures.
- `crates/narsor-docker/src/docker_fake.rs`, `a_push_returns_a_digest_of_the_tags_repository_or_the_failure_set` (rename to `a_push_returns_the_tag_with_its_digest_or_the_failure_set`): strip prefix `localhost:5000/team/narsor-runner-image:abc@sha256:` and assert 64 hex characters.
- Podman: no unit test exists for `podman_push` (it needs a real process). Extract the formatting into the same helper as `pushed_digest` if that is natural, so the table test covers it; otherwise leave it covered by review.

**Done when:** the two tests pass with the new format.

### U2. One repository per runtime kind

**Goal:** R1, R2, AE1, AE2, AE3.

**Files:**
- `crates/narsor-catalog-client/src/images/local.rs`: replace `IMAGE_NAME` with `RUNNER_IMAGE_NAME`, `AUTOMATION_IMAGE_NAME` and `repository_name(kind)`; `build_image` uses `repository_name(key.kind())`; `registry_prefix` probes both names (KTD2); update the doc comments that name `IMAGE_NAME`.
- `tests/integration/catalogue_images.rs`: tests below.

**Approach:** `RuntimeKey::kind()` (`crates/narsor-protocol/src/controller/task_image.rs:126`) already gives the kind of an owner or set runtime. The tag expression stays as it is.

**Tests (`tests/integration/catalogue_images.rs`, fake Docker):**
- `an_image_for_another_computer_is_pushed_where_the_owner_says` (rename to `each_runtime_kind_is_pushed_to_its_own_repository_where_the_owner_says`): keep the refusal checks. Replace the `prefix` helper with one that returns `(repository, tag, digest)` by parsing the reference (`ImageReference::parse`). For each loop pass assert (AE1, AE2):
  - the runner record's repository is `registry.example/team/narsor-runner-image`, its tag starts with `runner-`, and its digest is `sha256:` + 64 hex;
  - the automation record's repository is `registry.example/team/narsor-automation-image`, its tag starts with `automation-`;
  - the reference string is exactly `{repository}:{tag}@{digest}` (no tag dropped).
  The loop already installs both runtimes (`Computer::fill`), so both records exist after `is_approved`; read them from `instance.active().await.content.images` by `RuntimeKind::Runner.into()` and `RuntimeKind::Automation.into()`.
  Also assert `docker_fake.calls()` contains a `DockerCall::Push` whose argument starts with each of the two repositories.
- New: `a_set_automation_runtime_is_pushed_to_the_automation_repository_with_its_set_in_the_tag` (AE3). Register a set `team` with an automation runtime that has one component, push to `registry.example/team`, and assert the record of key `team/automation` has repository `registry.example/team/narsor-automation-image` and a tag that starts with `team-automation-`. Reuse the set fixtures of `tests/integration/catalogue_approval.rs`: `SetRepository` (`pub(crate)`, line 301; it is also the set fetcher for `SET_URL`) and the registration of `fill_with_set` (line 513). `tests/integration/cli_catalog.rs` `catalog_status_names_a_new_set_image_with_its_set` shows the set file with `runtimes: {runner: …, automation: …}`; it uses a fake image engine, so this test must stay in `catalogue_images.rs`, which has the real `LocalEngine` with `FakeDocker`. Pass the `SetRepository` as the `FetcherFor` of `Computer::new`. If the set setup exceeds ~15 lines, add a small helper on `Computer`.
- No separate test for KTD2: the existing refusal case (`me:hunter2@…`) and the success cases cover `registry_prefix`.

**Done when:** both tests pass; `grep -rn narsor-task-image crates/narsor-catalog-client` has no hit.

### U3. Kubernetes gives the Pods the tagged reference

**Goal:** R3 (Pod side), R4, AE5.

**Files:**
- `crates/narsor-model/src/domain/environment.rs`: `ResolvedImage::pull_reference()` (KTD4) with a doc comment.
- `crates/narsor-controller/src/kubernetes/manifest.rs`: the base image uses `pull_reference()` and a check that requires `digest == image.digest` and allows a tag (KTD5). The bundle and tools keep `check_image` as it is. Update the error text for the base image to say "is not pinned by the digest {digest}".
- `crates/narsor-controller-runtime/src/backend.rs`: `WorkerSpec.reference` (KTD6), filled in `WorkerSpec::of`.
- `crates/narsor-controller/src/kubernetes/automation_worker.rs`: `create_worker` checks and uses `launch.worker.reference` for the worker container image; the annotation keeps `launch.worker.image`.
- Every `WorkerSpec { .. }` literal: `crates/narsor-controller-runtime/src/backend.rs` tests, `crates/narsor-controller/src/kubernetes/automation_worker.rs` tests, `crates/narsor-controller/src/local/container/tests.rs`, `tests/integration/kubernetes_adapter.rs` (`worker_launch`).

**Tests:**
- `crates/narsor-model/src/domain/environment.rs` tests, new table test `the_pull_reference_keeps_the_published_tag_only_when_it_pins_the_same_digest`: rows (a) reference `r.example/x/narsor-runner-image:runner-abc@sha256:A`, digest A → that reference; (b) reference `r.example/x/narsor-task-image@sha256:A` → same as `pinned` (AE6); (c) historic reference `debian:trixie` (no digest), pinned `debian@sha256:A` → pinned; (d) reference with digest B but `digest` A → pinned.
- `tests/integration/kubernetes_adapter.rs`, `two_tasks_share_pinned_images_but_nothing_writable` or the nearest test that builds a task Pod from `image(..)` (line 54): add a case where the base image `reference` is `registry.test/x/narsor-runner-image:runner-abc@sha256:…` and assert the main container's `image` equals that string. New test `a_task_pod_refuses_a_base_image_whose_reference_digest_does_not_match` is not needed: `pull_reference` falls back to `pinned` in that case, and the strict check on the fallback stays covered by the existing tests.
- `tests/integration/kubernetes_adapter.rs`, `the_automation_worker_is_one_pod_of_the_published_image_owned_by_the_controllers` (AE5): set `worker_launch` so `reference` is `registry.test/x/narsor-automation-image:automation-abc@sha256:c…` and `image` is `registry.test/x/narsor-automation-image@sha256:c…`; assert the worker container's `image` is the tagged reference and the `narsor.dev/task-image` annotation is the pinned one.
- `tests/integration/kubernetes_adapter.rs`, new `an_automation_worker_without_a_digest_is_refused` (AE5, second half): `reference` `registry.test/x/narsor-automation-image:automation-abc` (no digest) → `create_worker` returns a rejection that names the reference, and no Pod is created. Check first whether an existing test already covers the refusal with `image`; if so, extend that test to set `reference` instead of adding one.
- `crates/narsor-controller-runtime/src/backend.rs` tests: in the existing `WorkerSpec::of` test (the `wanted` helper at line 855), assert `reference` is the record reference and `image` is `repository@digest` for a tagged record.

**Done when:** the tests above pass and the local container tests are unchanged apart from the new field in struct literals.

### U4. Old records and the outdated check

**Goal:** AE6, KTD7.

**Files:** tests only.

**Tests:**
- `crates/narsor-controller-runtime/src/environment/tests.rs`, `a_kubernetes_task_pins_the_published_image_and_the_configured_bundle`: keep the old-format `registry_record` (`pinned("task-image", 'a')`, no tag) and its `base.pinned` assertion (AE6: old record still assembles). Add a second record with a tagged reference (for example a `tagged_registry_record` helper) and assert `base.reference` is the tagged string, `base.pinned` is `repository@digest`, and `base.pull_reference()` is the tagged string.
- `tests/integration/kubernetes_adapter.rs`, `an_image_without_a_digest_is_an_environment_problem_naming_it`: unchanged; it still proves R4 for assembly.
- No new test in `crates/narsor-model/src/domain/task_image_record.rs`: `pinned_reference_problem` does not change, and the U2 push test proves end to end that a tagged record passes `record_problems` (the build calls it before it returns the record).
- `crates/narsor-controller-runtime/src/controller.rs`, `a_task_is_told_that_its_image_is_older_than_the_scripts_until_its_refresh` (line 3917): add a row in which the task pins `r.example/t@sha256:ccc…` (old form) and the active image of its runtime is `r.example/t:team-runner-x@sha256:ccc…` (same digest, new tag); expected `outdated == false` (KTD7). The `image` closure gets a variant with a tag.

**Done when:** the tests pass.

### U5. Documentation

**Goal:** R5.

**Files and changes:**
- `docs/user/task-image.md`, section "Where a build goes": add a short table: runtime kind → repository (`narsor-runner-image`, `narsor-automation-image`), both below the registry prefix; a set runtime goes to the repository of its kind with the set in the tag; the reference form `<prefix>/<repo>:<tag>@sha256:<digest>`. Change the row "Builds for a registry, pushes, and names the image by its digest" to "… names the image by its tag and digest". This page is the one place for the topic (`docs/dev/writing-docs.md`).
- `docs/user/configuration.md`, row `client.image.registry` (line 219): add "below it, the images go to `narsor-runner-image` and `narsor-automation-image`" and a link to the section above. Keep it to one sentence.
- `docs/operations/updates.md`: new section at the top, "Update to runtime image repositories by kind": What changes (table: repository, reference form; before/after); Before the update: on a registry that needs a repository to exist before a push, create `<prefix>/narsor-runner-image` and `<prefix>/narsor-automation-image` and give the approving users push access; an admission policy that allows images by repository name must allow the two names; After the update: old images keep running, the next approval pushes to the new repositories, the old repository can be cleaned after no task uses its images; Rollback: an older controller reads the new reference (it parses `repo:tag@digest` and runs `repo@digest`); an older client pushes to `narsor-task-image` again.
- `docs/user/kubernetes.md` line 49 and `docs/operations/container-images.md` line 115: read the sentences; change only if they name the repository or the reference form (expected: no change, they link).
- `docs/dev/components.md`, `docs/dev/architecture.md`: no change expected; grep for `narsor-task-image` and `repository@digest` and update any hit.
- Historic plans under `docs/plans/` and `docs/superpowers/plans/` that name `narsor-task-image`: no change (history).

**Tests:** the existing `docs_links` test passes (new anchors are linked correctly).

**Done when:** `grep -rn "narsor-task-image" README.md docs/README.md docs/install docs/user docs/operations` has no hit except the Updates section, and `docs_links` passes.

---

## Scope Boundaries (planning)

### Considered and not built

- Changing `ResolvedImage.pinned` to the full reference (see Assumptions).
- A tagged reference for the local Docker mode's `run_image` and worker (KTD8).
- A tagged reference for the runtime bundle and tool images (KTD5).

### Deferred to Follow-Up Work

- The local Docker mode on another computer could also run the tagged reference for readability in `docker ps`. Needs a review of local image preparation and garbage collection keys.
- A `narsor-admin` or `narsor-cli` helper that lists images still in the old `narsor-task-image` repository, so an operator knows when the repository can be removed.

## Risks

| Risk | Mitigation |
| --- | --- |
| A registry refuses a push to a repository that does not exist (ECR). | Updates section tells operators to create both repositories first; the push error already says to check access. |
| An admission policy that matches image names by repository blocks the new names. | Updates section; the sample policy in `cluster-contract.md` matches only the digest suffix. |
| `pull_reference` returns a reference whose digest differs from `digest`. | It checks digest equality and falls back to `pinned`; the base-image check also checks it. |
| Running worker Pods are replaced because the image string changed. | Worker replacement keys on `identity` (unchanged); old records give the same reference; the annotation stays `pinned`. |
| Docker Hub short names in `pushed_digest`. | The tag that was pushed is returned as given (`docker.io/team/...`), the same host form the owner set as the prefix. Table test covers it. |

## Verification Contract

| Check | Proves |
| --- | --- |
| `cargo test --workspace` | AE7 and every unit test above. |
| `tests/integration/catalogue_images.rs` push tests | AE1, AE2, AE3. |
| `crates/narsor-docker` `pushed_digest` and fake push tests | AE4. |
| `tests/integration/kubernetes_adapter.rs` worker and task Pod tests | AE5, R3 (Pod side), R4. |
| Old-format record rows in `environment/tests.rs` and `environment.rs` | AE6. |
| `docs_links` test and the grep in U5 | R5. |

## Definition of Done

- U1 to U5 are done; `cargo test --workspace` passes.
- No product code names `narsor-task-image`.
- No change to wire types, `TaskImageRecord` or the serialized form of `ResolvedImage`.
- Changes committed on the working branch; no push.
