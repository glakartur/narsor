# K8s platform, plan E: task image build and harness profile edit — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Kubernetes user builds their task image (harness included) on
their own computer or in CI with `narsor-cli image build --push
<registry-prefix>`, and edits the harness profile Secret with
`narsor-cli harness-profile edit`; the controller never runs a harness
again.

**Architecture:** The Docker CLI transport and the build half of the local
Docker mode move out of `narsor-controller` into a new crate
`narsor-docker`, which `narsor-cli` also links. The runtime catalogue types
move from `narsor-engine` to `narsor-model` so `narsor-cli` can read and
seal `runtime.yaml`. `image build` builds the same Dockerfile the local
controller builds, pushes it, and writes `task_image.built: { image,
fingerprint }` back into `runtime.yaml` with a text edit that keeps
comments. Launch resolution on an image backend uses `built.image` when its
`fingerprint` matches the fingerprint of the current `task_image` in
`runtime.yaml`, maps component secrets to backend secrets and refuses
`home`. The profile edit session moves to `narsor-cli`, writes the Secret
through `kubectl` with the user's kube credentials, and the controller
subcommand and its Role's Secret `update` right go away.

**Tech Stack:** Rust 2021 (clap, serde_yaml, serde_json, sha2), the `docker`
CLI, the `kubectl` CLI, Kubernetes RBAC YAML.

**Spec:** `docs/superpowers/specs/2026-12-08-k8s-multi-user-platform-design.md`
(decisions "The controller never runs a harness", "No harness in release
artifacts", "Task images are built outside the cluster from the same
`runtime.yaml` (variant 3)"; section "Roles"; rollout step E). This is plan
E of six (A images, B internal listener + charts, C `narsor-admin`, D `auth
login`, E this plan, F gateway + sleep).

**Depends on:**
- Plan A (implemented): image `task-base` runs as uid/gid 1000; the backend
  default `run_as_user`/`run_as_group` is 1000
  (`crates/narsor-controller/src/kubernetes/manifest.rs:162-165`).
- Plan B only for names: the backend config ConfigMap (this plan defaults
  to `narsor-controller-config`, key `backend.yaml`, as
  `deploy/kubernetes/controller.yaml:24-29`) and the catalogue ConfigMap
  key `runtime.yaml` → `runtime/runtime.yaml`
  (`docs/operations/remote-backends.md:315-330`). If plan B has landed,
  Task 6 also applies to `deploy/helm/narsor-instance/templates/`. No other
  plan depends on this one beyond the contract names below.

**Contract names kept:** `narsor-cli image build --push <registry-prefix>`,
`task_image.built`, `narsor-cli harness-profile edit`; removal of
`narsor-controller kubernetes edit-claude-profile`.

## Global Constraints

- Everything in English (AGENTS.md): code, comments, docs, CLI messages.
  Commit format `<gitmoji> [NARSOR] <type>(<scope>): <summary>`; commit
  steps run only when Artur has asked for commits in this execution,
  otherwise stage only.
- No part with Kubernetes rights runs a harness or code from a profile: no
  harness code path remains in `narsor-controller`.
- No harness in release artifacts: this plan adds no harness to any image or
  archive; the harness comes from a `runtime.yaml` component.
- Images on Kubernetes are referenced by digest (`name@sha256:<64 hex>`);
  `task_image.built.image` is always a digest reference.
- Task images run as non-root; the build adds a passwd/group entry for
  `--user`, default `1000:1000` (the backend default).
- Secret values never appear on a command line, in a log or in an error:
  `kubectl` gets Secret objects on stdin only.
- Universal product: no registry, kube distribution or auth plugin is
  assumed; `docker` and `kubectl` use the user's own login and context.
- Tests follow AGENTS.md: behaviour, table-driven, fakes only at the Docker
  and kubectl boundary. `cargo test --workspace` passes before each task is
  reported done.
- The local Docker mode keeps its behaviour: `TaskImageConfig::seal` output
  (and so every local environment identity) does not change.

## Review Focus

1. A `runtime.yaml` full of comments (the example catalogue's) — `image
   build` must keep every comment and every other value; only
   `task_image.built` changes. Pinned by Task 4's `record_built` table and
   the happy-path test asserting the file's comments survive.
2. A component or the base edited after the last build — task creation on
   Kubernetes must refuse with "build again", not run the old image.
   Pinned by Task 2's `task_image_stale` case.
3. A component secret that the backend does not register — the refusal must
   name the secret and the component, not fail later in the Pod. Pinned by
   Task 2's `unregistered_secret` case.
4. A first profile edit, when the profile Secret does not exist yet — the
   session must create it, not fail. Pinned by Task 5's
   `a_missing_profile_secret_is_created` test.
5. A push to a registry the user is not logged in to — the error names the
   registry and `docker login`, and `runtime.yaml` stays unchanged. Pinned
   by Task 4's push-failure test.

---

### Task 1: Runtime catalogue types in `narsor-model`, with the built record

**Files:**
- Create: `crates/narsor-model/src/domain/runtime_catalog.rs` (moved from
  `crates/narsor-engine/src/environment/profile.rs:145-557` with its tests
  `:559-689`: `RuntimeCatalog`, `TaskImageConfig`, `ComponentConfig`,
  `ScriptSource`, `ComponentSecretConfig`, `HomeSourceConfig`,
  `reserved_env_problem`, `is_component_name`, `is_relative_inside`,
  `home_from_problem`)
- Modify: `crates/narsor-model/src/domain/mod.rs` (`pub mod
  runtime_catalog;`)
- Modify: `crates/narsor-engine/src/environment/profile.rs` (keep the module
  doc and `Profile*`; `pub use narsor_model::domain::runtime_catalog::*;`
  so every existing path still compiles)

**Interfaces:**
- Produces (in `narsor_model::domain::runtime_catalog`):
  - `pub struct BuiltTaskImage { pub image: String, pub fingerprint: String }`
    (`#[serde(deny_unknown_fields)]`), YAML
    `built: { image: "<repo>@sha256:<64 hex>", fingerprint: "<64 hex>" }`.
  - `TaskImageConfig.built: Option<BuiltTaskImage>`
    (`#[serde(default, skip_serializing_if = "Option::is_none")]`).
  - `impl TaskImageConfig { pub fn fingerprint(&self) -> String }` — the
    `canonical_sha256` (`crates/narsor-model/src/domain/environment.rs:62`)
    of `{"base": base.reference, "components": [{"name", "install",
    "version"}]}`, where `install`/`version` are the serialized
    `ScriptSource` (path or inline text). Secrets, `home` and `built` are
    not part of it: they do not change the image. Script *file contents* are
    not part of it either: the control plane on Kubernetes has no component
    scripts (`docs/operations/remote-backends.md:334-336`).

- [ ] **Step 1: Move the types** with their tests, unchanged, and re-export
  from `narsor-engine`. Run `cargo test -p narsor-model -p narsor-engine`.
  Expected: PASS (pure move).

- [ ] **Step 2: Write the failing tests** in `runtime_catalog.rs`:
  - `the_fingerprint_follows_what_the_image_is_built_from` — table over a
    base definition: changing `base`, a component `name`, an `install` path,
    an inline `install` text, a `version` script, or the component order
    changes `fingerprint()`; adding a secret, a `home` entry or a `built`
    record does not.
  - `a_built_record_must_name_a_digest_and_a_fingerprint` — table:
    `built.image: ghcr.io/a/t:1` → a problem containing `task_image.built.image`;
    `built.fingerprint: abc` → a problem containing
    `task_image.built.fingerprint`; a valid record → no problem.
  - `sealing_ignores_the_built_record` — `seal(dir)` of a definition with
    and without `built` returns equal `TaskImage`s.

- [ ] **Step 3: Run them.** Expected: FAIL (`built` unknown field,
  `fingerprint` missing).

- [ ] **Step 4: Implement** `BuiltTaskImage`, the field, `fingerprint()`, and
  the checks in `TaskImageConfig::problems` (`ImageReference::parse` with a
  required digest; fingerprint = 64 lower-case hex).

- [ ] **Step 5: Run** `cargo test -p narsor-model -p narsor-engine`.
  Expected: PASS.

- [ ] **Step 6: Commit** — `♻️ [NARSOR] refactor(model): runtime catalogue types in narsor-model, task_image.built record`.

### Task 2: Launch resolution uses the built task image on image backends

**Files:**
- Modify: `crates/narsor-engine/src/launch.rs:836-851` (the
  `TaskImageNeedsBuild` branch), `:915-921` (secret collection),
  `:1061-1085` (`SecretSet`)
- Modify: `crates/narsor-engine/src/environment/resolver.rs:151-167`
  (messages, new variants), `:260` (codes)
- Test: `tests/integration/environment.rs` (replace
  `a_global_task_image_with_components_is_refused_on_an_image_backend`,
  `:492-505`)

**Interfaces:**
- Consumes: `TaskImageConfig::built`, `TaskImageConfig::fingerprint()`
  (Task 1).
- Produces (`LaunchError`, codes in brackets):
  - `TaskImageNeedsBuild { backend, workflow }` [`task_image_needs_build`],
    message now names `narsor-cli image build --push <registry-prefix>` and
    still names `globals.image`.
  - `TaskImageStale { backend, workflow, image }` [`task_image_stale`]:
    "the built task image '{image}' in runtime.yaml was built from another
    task_image (its base or components changed): run `narsor-cli image build
    --push <registry-prefix>` again and update the catalogue".
  - `TaskImageHomeUnsupported { backend, component }`
    [`task_image_home_unsupported`]: "component '{component}' copies host
    files into HOME ('home'), which backend '{backend}' cannot do: it has no
    host to copy from. Install the files in the image or deliver them as a
    secret file".
  - `SecretSet::require_delivered(&mut self, backend_id: &BackendId,
    backend: &BackendRecord, name: &str, delivery: &SecretDelivery,
    wanted_by: &str) -> Result<(), LaunchError>`.

Rules, in the branch where the global task image is the task's image on a
backend whose `kind.runs_container_images()`:
1. no components → `task_image.base`, as today;
2. components, no `built` → `TaskImageNeedsBuild`;
3. components, `built.fingerprint != fingerprint()` → `TaskImageStale`;
4. any component with `home` → `TaskImageHomeUnsupported` (checked before 3,
   so a stale image with `home` says what to fix first);
5. otherwise `resolve_image("runtime.yaml task_image.built.image",
   &ImageSpec::pinned(built.image), ImageSource::GlobalTaskImage)`;
6. in cases 1 and 5, every `task_image.secrets` entry and every component
   secret is required from the backend with `require_delivered`, `wanted_by`
   = `runtime.yaml task_image` or `runtime.yaml task_image component
   '<name>'`. The reference takes the backend's `key` and the **entry's**
   delivery (the image knows where its tool reads the value). A name already
   in the set with another delivery → `LaunchError::InvalidRuntime(vec!["secret
   '<name>' is delivered as <a> and as <b>"])`.

- [ ] **Step 1: Write the failing table test**
  `a_global_task_image_on_an_image_backend_needs_a_current_build` in
  `tests/integration/environment.rs`, using `global_task_image` (`:424`)
  and `two_repository_root` (`:411`). Rows (components snippet → expected):
  - one component, no `built` → `task_image_needs_build`, message contains
    `narsor-cli image build` and `globals.image`;
  - one component, `built` with a wrong fingerprint → `task_image_stale`,
    message contains the built image reference;
  - one component, `built` with the fingerprint of the definition (compute
    it in the test from the parsed `runtime.yaml`) → OK, `base_image.pinned`
    equals `built.image`, `source == ImageSource::GlobalTaskImage`;
  - one component with `home` and a current `built` →
    `task_image_home_unsupported`, message contains the component name.

- [ ] **Step 2: Write the failing test**
  `task_image_secrets_come_from_the_backend_with_the_image_delivery`: the
  backend registers `claude-token` (key `narsor-claude/token`, delivery
  `env: OTHER`); the current built image has component `claude-code` with
  `{ name: claude-token, env: CLAUDE_CODE_OAUTH_TOKEN }`. Assert the spec's
  `environment.secrets` holds `SecretReference { name: "claude-token", key:
  "narsor-claude/token", delivery: Env("CLAUDE_CODE_OAUTH_TOKEN"), .. }`.
  Second case: component secret `gitlab-token` not registered →
  `unregistered_secret`, message contains `gitlab-token` and
  `component 'glab'`.

- [ ] **Step 3: Run** `cargo test --test integration environment::`.
  Expected: FAIL.

- [ ] **Step 4: Implement** the rules above in `launch.rs` and the variants
  and codes in `resolver.rs`.

- [ ] **Step 5: Run** `cargo test --workspace`. Expected: PASS (the
  refresh-environment and orchestration tests use components only on the
  local backend).

- [ ] **Step 6: Commit** — `✨ [NARSOR] feat(engine): image backends run the built task image and map its secrets`.

### Task 3: Crate `narsor-docker` — Docker transport and task image build

**Files:**
- Create: `crates/narsor-docker/Cargo.toml` (deps: `narsor-model`,
  `serde`, `serde_json`, `sha2`, `libc`, `chrono`, `uuid`, `tracing`)
- Create: `crates/narsor-docker/src/lib.rs`
- Move: `crates/narsor-controller/src/local/container/docker.rs` →
  `crates/narsor-docker/src/docker.rs`;
  `.../container/docker_fake.rs` → `crates/narsor-docker/src/docker_fake.rs`
- Create: `crates/narsor-docker/src/task_image.rs` — moved from
  `crates/narsor-controller/src/local/container/image.rs`:
  `MANAGED_LABEL`, `DEFINITION_LABEL`, `BUILT_AT_LABEL`, `SCRIPTS_IN_IMAGE`,
  `IMAGE_USER`, `VERSION_SCRIPT_ENV`, `version_arg`, `script_file`,
  `script_in_image`, `build_args`, `dockerfile`, `write_context`,
  `check_definition`, `build_failure`, `is_network_failure`, `ScriptError`,
  `run_version_script`, `kill_group` (`:20-100`, `:700-1000`) and their tests
  (`the_dockerfile_adds_the_host_user_then_one_layer_per_component`,
  `a_version_script_sees_no_controller_environment_and_its_output_is_capped`,
  `only_a_daemon_or_registry_that_did_not_answer_makes_a_build_retryable`)
- Modify: `crates/narsor-controller/src/local/container/mod.rs` (`pub use
  narsor_docker::{docker, docker_fake};` so
  `narsor_controller::local::container::docker::…` paths keep working),
  `.../container/image.rs` (use the moved helpers; `JobFailure` becomes
  `narsor_docker::task_image::BuildFailure`)
- Modify: root `Cargo.toml` (workspace member), `crates/narsor-controller/Cargo.toml`

**Interfaces:**
- Produces (`narsor_docker::task_image`):
  - `pub struct BuildFailure { pub message: String, pub retryable: bool }`
  - `pub fn check_versions(image: &TaskImage, previous: &BTreeMap<String,
    String>, timeout: Duration, cap: usize) -> BTreeMap<String, String>` (the
    body of `Job::check_versions`, `image.rs:622-650`, made free)
  - `pub fn build(docker: &dyn DockerTransport, context: &Path, image:
    &TaskImage, user: UserIds, versions: &BTreeMap<String, String>, tag:
    String, labels: BTreeMap<String, String>) -> Result<ImageInfo,
    BuildFailure>` (the body of `Job::build_in`, `image.rs:668-704`; it
    removes `context` when done)
- Produces (`narsor_docker::docker`):
  - `DockerTransport::push_image(&self, reference: &str) ->
    DockerResult<String>` — pushes the tag, returns
    `<repository>@sha256:<64 hex>` from `docker image inspect --format
    '{{json .RepoDigests}}'`; `DockerCli` uses `docker_long` (15 min).
  - `pub(crate) fn repo_digest_for(tag: &str, repo_digests_json: &str) ->
    Option<String>` — the entry whose repository equals the tag's.
  - `FakeDocker`: `DockerCall::Push(String)`, `push_image` returns
    `<repository>@sha256:` + sha256 of the image id;
    `pub fn fail_pushes(&self, message: Option<&str>)`.

- [ ] **Step 1: Move the files** and helpers; keep `TaskImageBuilds` and its
  cache, refresh and garbage collection in `narsor-controller`. Run
  `cargo test --workspace`. Expected: PASS (pure move).

- [ ] **Step 2: Write the failing tests** in `docker.rs`:
  `the_pushed_digest_is_the_one_of_the_tags_repository` — table for
  `repo_digest_for`: one matching entry → it; entries of two repositories →
  the tag's; none → `None`; tag with a registry port
  (`localhost:5000/x/narsor-task-image:t`) → matched by repository, not
  split at the port. In `docker_fake.rs` tests: `fail_pushes(Some("denied"))`
  makes `push_image` return an error containing `denied`.

- [ ] **Step 3: Run** `cargo test -p narsor-docker`. Expected: FAIL.

- [ ] **Step 4: Implement** `push_image`, `repo_digest_for`, the fake.

- [ ] **Step 5: Run** `cargo test --workspace`. Expected: PASS.

- [ ] **Step 6: Commit** — `♻️ [NARSOR] refactor(docker): Docker transport and task image build in narsor-docker, with push`.

### Task 4: `narsor-cli image build --push <registry-prefix>`

**Files:**
- Modify: root `Cargo.toml` (`narsor-model`, `narsor-docker` in
  `[dependencies]`)
- Modify: `src/cli/mod.rs:371-377` (`ImageCommand::Build(ImageBuildArgs)`),
  `:681-683` (dispatch with `config.catalog_dir()`)
- Create: `src/cli/commands/image_build.rs`; modify `src/cli/commands.rs:23`
  (`mod image_build;` and its `pub use`)
- Test: `tests/integration/cli_image_build.rs`, declared in
  `tests/integration/main.rs`

**Interfaces:**
- Consumes: `RuntimeCatalog`, `TaskImageConfig::{problems, seal,
  fingerprint}`, `BuiltTaskImage` (Task 1); `narsor_docker::task_image::{
  check_versions, build}`, `DockerTransport::{pull_image, inspect_image,
  push_image}`, `DockerCli` (Task 3).
- Produces:
  - `pub struct ImageBuildArgs { push: String /* --push, required,
    REGISTRY_PREFIX */, runtime: Option<PathBuf> /* --runtime FILE, default
    {catalog}/runtime/runtime.yaml */, user: String /* --user UID:GID,
    default "1000:1000" */ }`
  - `pub fn image_build(catalog: &Path, args: &ImageBuildArgs) -> Result<()>`
    (production: `DockerCli::default()`)
  - `pub fn image_build_with(docker: &dyn DockerTransport, catalog: &Path,
    args: &ImageBuildArgs, context_parent: &Path) -> Result<BuiltTaskImage>`
  - `pub fn record_built(text: &str, built: &BuiltTaskImage) ->
    Result<String, String>`

Behaviour of `image_build_with`, in order (each refusal is a usage error,
exit 2; a Docker failure is exit 1):
1. read the file; a missing file says to define `task_image` in
   `{catalog}/runtime/runtime.yaml` (an old catalogue with `runtime.yaml` at
   the root is refused with a pointer to `docs/user/local-docker.md`);
2. parse `RuntimeCatalog`; any `problems()` → refuse, all listed;
3. no `task_image` or no components → refuse: "nothing to build: a task
   image without components runs its base; name the base by digest";
4. a component with `home` → a warning on stderr (Kubernetes refuses it,
   Task 2) — the build goes on, the image is still usable locally;
5. `--push` + `/narsor-task-image:<tag>` must parse as an image reference
   (lower-case); `<tag>` = first 12 hex of the fingerprint + `-` + first 12
   hex of sha256 over the base image id and the version outputs;
6. `seal(script_dir)`, `check_versions` (60 s, 1 KiB, as the controller),
   `pull_image(base)` (failure: warn, use a local copy), `build` with labels
   `io.narsor.managed=true`, `io.narsor.fingerprint=<fp>`,
   `io.narsor.built-at=<RFC 3339>` (no `io.narsor.controller`: the local
   controller's garbage collection never removes it);
7. `push_image`; a failure → exit 1, message names the registry prefix and
   `docker login <registry>`, the file is not touched;
8. `record_built`, write the file through a temporary file and rename;
9. print the digest reference and the next step: "copy runtime.yaml to the
   catalogue of the control plane (on Kubernetes the `runtime.yaml` key of
   the catalogue ConfigMap) and add the registry to `allowed_registries`".

`record_built` (text edit, so comments survive): find the top-level line
`task_image:`; refuse a flow mapping (`task_image: {`) with a message that
shows the `built:` line to add by hand; the child indentation is that of the
first following non-blank, non-comment line; replace an existing child line
`built:` (and the deeper-indented lines after it) or insert after
`task_image:` the line `<indent>built: { image: "<ref>", fingerprint:
"<hex>" }`. Then parse old and new text: the new `task_image.built` must
equal `built` and both catalogues with `built` cleared must be equal;
otherwise refuse and print the line to add by hand.

- [ ] **Step 1: Write the failing table test**
  `the_built_record_is_written_and_everything_else_kept` for
  `record_built`: (a) the example catalogue text
  (`examples/catalog/runtime/runtime.yaml`) → every original comment line is
  still present, the parsed `built` equals the input; (b) a text with an old
  single-line `built:` → replaced, only one `built:` line; (c) a block-style
  old `built:` with two indented lines → replaced; (d) `task_image: { base:
  x }` → `Err` containing `built:`.

- [ ] **Step 2: Write the failing test**
  `an_image_build_pushes_and_records_the_digest`: catalogue with the example
  `runtime.yaml` plus inline scripts (`install: { inline: "true" }`,
  `version: { inline: "echo 1.2.3" }`), `FakeDocker`, `--push
  registry.example/team`. Assert: one build, its Dockerfile adds uid 1000,
  its build args contain `NARSOR_<NAME>_VERSION=1.2.3`; one push of a
  `registry.example/team/narsor-task-image:` tag; the file now parses with
  `built.image` starting with `registry.example/team/narsor-task-image@sha256:`
  and `built.fingerprint == task_image.fingerprint()`; the file's comments
  are still there.

- [ ] **Step 3: Write the failing test**
  `a_failed_push_names_the_registry_and_leaves_runtime_yaml_alone`:
  `fail_pushes(Some("denied: requested access to the resource is denied"))`
  → error contains `registry.example/team` and `docker login`; the file's
  bytes are unchanged.

- [ ] **Step 4: Run** `cargo test --test integration cli_image_build`.
  Expected: FAIL.

- [ ] **Step 5: Implement** the command, the clap variant (help text: "Builds
  the task image of runtime.yaml for a backend that runs images, pushes it
  to REGISTRY_PREFIX and records its digest in runtime.yaml"), and
  `record_built`.

- [ ] **Step 6: Run** `cargo test --workspace`. Expected: PASS.

- [ ] **Step 7: Commit** — `✨ [NARSOR] feat(cli): image build --push records the task image digest in runtime.yaml`.

### Task 5: `narsor-cli harness-profile edit`; the controller subcommand goes

**Files:**
- Create: `crates/narsor-shared/src/claude_profile.rs` (moved from
  `crates/narsor-controller/src/kubernetes/manifest.rs:85` `DEFAULT_PROFILE_FILE`,
  `:315-345` mapping parsing; `is_secret_key` from
  `crates/narsor-controller/src/kubernetes/names.rs:115-123`, re-exported
  there); modify `crates/narsor-shared/src/lib.rs`
- Move: `crates/narsor-controller/src/profile_edit.rs` →
  `src/cli/harness_profile/session.rs` (unchanged, tests included)
- Create: `src/cli/harness_profile/mod.rs` (the command flow, moved from
  `crates/narsor-controller/src/controller.rs:378-539`: `run_claude`,
  `report_changes`, `confirm`, `HARNESS_ENVS`), `src/cli/harness_profile/kubectl.rs`
- Modify: `src/cli/mod.rs` (`Command::HarnessProfile { command:
  HarnessProfileCommand }`, dispatch, `runs_on_broken_config` → `true`: it
  reads no Narsor configuration)
- Modify: `crates/narsor-controller/src/controller.rs` — delete
  `KubernetesCommand` (`:243-248`), `KubernetesArgs.command`, `EditProfileArgs`
  (`:270-302`), `edit_profile_command`, `edit_profile`, `edit_profile_with`,
  `run_claude`, `report_changes`, `confirm`, `HARNESS_ENVS`, the module doc
  section "Editing the Claude profile" (`:20-30`) and the
  `edit-claude-profile` mention in `ConnectionArgs`' doc (`:84-88`);
  `crates/narsor-controller/src/lib.rs:7` (`pub mod profile_edit;` goes)
- Modify: `crates/narsor-controller/src/kubernetes/mod.rs:192-251` — delete
  `read_claude_profile`, `write_claude_profile`, `claude_profile_secret`
- Modify: `crates/narsor-controller/src/kubernetes/manifest.rs` —
  `claude_profile_mappings` and `problems` call
  `narsor_shared::claude_profile`
- Modify: `tests/integration/kubernetes_adapter.rs:547-724` (the profile
  edit section goes), `tests/integration/kubernetes_support/mod.rs:322`
  (`seed_profile_secret` goes)
- Test: `tests/integration/harness_profile_edit.rs`, declared in
  `tests/integration/main.rs`

**Interfaces:**
- Produces (`narsor_shared::claude_profile`):
  `pub const DEFAULT_PROFILE_FILE: &str = "settings.json";`
  `pub fn parse_mapping(mapping: &str) -> Option<(&str, &str)>`;
  `pub fn profile_mappings(files: &[String]) -> Vec<(String, String)>`;
  `pub fn is_secret_key(key: &str) -> bool`;
  `pub struct ProfileSecretSettings { pub namespace: Option<String>, pub
  claude_profile_secret: Option<String>, pub claude_profile_files:
  Vec<String> }` (serde, unknown fields **ignored**, so it reads the
  controller's `backend.yaml` whatever else it holds).
- Produces (`narsor::cli::harness_profile`):
  - `pub struct HarnessProfileEditArgs { backend_config: Option<PathBuf>
    /* --backend-config FILE */, config_map: String /* --config-map,
    default "narsor-controller-config", key backend.yaml */, namespace:
    Option<String>, context: Option<String>, kubectl: PathBuf /* default
    "kubectl" */, claude_command: PathBuf /* default "claude" */,
    session_parent: Option<PathBuf>, yes: bool }`
  - `pub async fn edit(args: HarnessProfileEditArgs) -> Result<(), CliError>`
  - `kubectl::Kubectl { program, context, namespace }` with
    `get(&self, kind: &str, name: &str) -> Result<Option<Value>, CliError>`
    (`get <kind> <name> -o json --ignore-not-found`; empty output = `None`),
    `create(&self, object: &Value)` and `replace(&self, object: &Value)`
    (`create|replace -f -`, the object on stdin), each with `--context` and
    `--namespace` when set; a failure carries kubectl's stderr.

Flow of `edit` (the old flow, with kubectl in place of the controller's API
client): settings from `--backend-config` or the ConfigMap's `backend.yaml`;
namespace = `--namespace`, else the settings' `namespace`, else kubectl's
context default; no `claude_profile_secret` → usage error naming the
ConfigMap or file; read the Secret (absent = empty data); `EditSession::open`;
run Claude Code (same scrubbed environment, `CLAUDE_CONFIG_DIR`, private
`HOME`); `changes`, `report_changes`, `--yes` refusal when a warning exists,
`confirm`; write: the read Secret with `data` keys updated and
`metadata.resourceVersion` removed → `replace` (last write wins, as today);
an absent Secret → `create` of `{apiVersion: v1, kind: Secret, type: Opaque,
metadata: {name}, data}`. The message after saving: "task Pods take it at
their next start".

Test helpers: a fake `kubectl` shell script that answers `get configmap` and
`get secret` from files in the test directory and saves the stdin of
`create`/`replace` with the verb as the file name; a fake `claude` script as
in today's `tests/integration/kubernetes_adapter.rs:564-588`.

- [ ] **Step 1: Write the failing tests** in
  `tests/integration/harness_profile_edit.rs` (ported from
  `kubernetes_adapter.rs:598-724`):
  - `an_edit_session_saves_changed_profile_files_to_the_secret` — the
    harness sees a private `HOME`, no `ANTHROPIC_API_KEY`, the old login;
    after it: the replaced object has `settings` and `auth` updated, key
    `unmapped` kept, no `resourceVersion`, no `projects/` or history key.
  - `a_change_that_runs_programs_is_never_saved_unseen` — `--yes` with a
    `hooks` change → usage error, nothing replaced.
  - `an_unchanged_profile_is_not_written` — no `replace`, no `create`.
  - `a_missing_profile_secret_is_created` — `get secret` empty → one
    `create` with the edited keys, `type: Opaque`.
  - `a_failing_kubectl_is_reported_and_the_session_is_removed` — `replace`
    exits 1 with `Forbidden` on stderr → error contains `Forbidden`; the
    session parent holds no `narsor-profile-edit-*` directory.
  - `a_backend_without_a_profile_secret_is_refused` — usage error naming
    `claude_profile_secret`.

- [ ] **Step 2: Run** `cargo test --test integration harness_profile_edit`.
  Expected: FAIL (command missing).

- [ ] **Step 3: Implement** the move, `claude_profile.rs`, `kubectl.rs` and
  the flow; delete the controller code listed above.

- [ ] **Step 4: Check the removal** — `grep -rn "edit-claude-profile\|profile_edit\|read_claude_profile" crates src tests`.
  Expected: no match outside comments that say it was removed (there should
  be none).

- [ ] **Step 5: Run** `cargo test --workspace`. Expected: PASS.

- [ ] **Step 6: Commit** — `🔥 [NARSOR] feat(cli): harness-profile edit on the user's computer; remove edit-claude-profile from the controller`.

### Task 6: The controller loses its profile Secret rights

**Files:**
- Modify: `deploy/kubernetes/controller-rbac.yaml:12-16` (comment),
  `:41-44` (the `resourceNames: ["narsor-claude-profile"]` get/update rule
  goes — nothing in the controller reads or writes it after Task 5; the
  kubelet mounts it into task Pods)
- Modify: `deploy/kubernetes/controller.yaml:17-21` (comment now points at
  `narsor-cli harness-profile edit`), `:123-124`
  (`NARSOR_PROFILE_EDIT_DIR` goes), `:137-139` (memory limit `1Gi` →
  `256Mi`, its comment goes; the edit session was the reason)
- Modify, if plan B has landed: the same rule, env and limit in
  `deploy/helm/narsor-instance/templates/`
- Test: `tests/integration/deploy_manifests.rs`

- [ ] **Step 1: Write the failing test**
  `the_controller_can_neither_read_nor_update_a_secret` in
  `deploy_manifests.rs`: parse every `Role` named `narsor-controller` in
  `controller-rbac.yaml` (and the chart template when it exists); assert
  that no rule on `secrets` has a verb other than `create`, and that
  `controller.yaml` contains neither `edit-claude-profile` nor
  `NARSOR_PROFILE_EDIT_DIR`.

- [ ] **Step 2: Run** `cargo test --test integration deploy_manifests`.
  Expected: FAIL.

- [ ] **Step 3: Edit the manifests.**

- [ ] **Step 4: Run** `cargo test --workspace`. Expected: PASS.

- [ ] **Step 5: Commit** — `🔒 [NARSOR] fix(deploy): the controller no longer reads or updates the profile Secret`.

### Task 7: Documentation

**Files:**
- Modify: `docs/operations/remote-backends.md` — §3 "Task image precedence"
  (`:270-300`: item 4 becomes "the built task image when it has components,
  its base otherwise"; `task_image_needs_build`, `task_image_stale`,
  `task_image_home_unsupported`); §3 "The catalogue in a ConfigMap"
  (`:334-336`: components need `built`, scripts stay on the build machine);
  §4 Secrets (component and image secrets are backend secrets: register
  each name in `backends/<id>.yaml` `secrets`, add its `secret-name/key`
  to `allowed_secrets` and the admission ConfigMap; the delivery comes from
  `runtime.yaml`); §5 profile section (`:495-535` rewritten for
  `narsor-cli harness-profile edit`: needs `kubectl` with rights to get,
  create and update Secrets and get ConfigMaps in the namespace — the
  namespace `admin` role has them — and Claude Code on the user's
  computer; same steps 1–4; the controller Role no longer names the
  Secret)
- Modify: `docs/user/local-docker.md` — a section "The same image on
  Kubernetes" after "Updates" (`:190`): `narsor-cli image build --push`,
  what `built` means, that a later edit of `base` or a component asks for a
  new build while a changed script *file* or a new upstream version does
  not (rebuild when you want it), `home` refused there, `--user`
- Modify: `docs/user/cli.md:514-519` — `image build`, `harness-profile edit`
- Modify: `docs/dev/architecture.md` — D68 (`:79`): `kubernetes` no longer
  has `edit-claude-profile`; D81 KTD9 text: a built task image on image
  backends; a new row D91 "Task images and the harness profile on the
  user's computer" (decision, rejected alternatives: in-cluster build,
  scripts at Pod start, the controller as profile writer; consequences:
  `fingerprint` covers `runtime.yaml` only)
- Modify: `docs/dev/components.md` — `narsor-docker` in the crate table
  (`:7-25`) and dependency table (`:72`), `narsor-cli` → `docker`,
  `kubectl` rows in the runtime table (`:141`)
- Modify: `docs/follow-ups/2026-10-18-odroczone-uprawnienia-harnessu-pozostale-prace.md`
  — one English line at the top: superseded by plan E, the controller no
  longer runs a harness (the Polish text stays as history)

- [ ] **Step 1: Write the sections** above.

- [ ] **Step 2: Run** `cargo test --workspace` (`docs_links` checks the
  links, `cli_english_sweep` the texts). Expected: PASS.

- [ ] **Step 3: Commit** — `📝 [NARSOR] docs: image build for Kubernetes, harness profile edit on the user's computer`.

---

## Self-review

- **Spec coverage:** controller runs no harness → Tasks 5–6; no harness in
  artifacts → nothing added (Global Constraints); `image build --push`
  reuses the local build → Tasks 3–4; digest recorded in `runtime.yaml` →
  Task 4; Kubernetes uses it → Task 2; component `secrets` → backend
  Secrets → Task 2; `home` refused → Task 2; `harness-profile edit` with the
  user's kube credentials, same diff and warnings → Task 5; docs → Task 7.
- **Known limitation, written in Task 7:** the control plane cannot see
  component script files, so `fingerprint` detects edits of `runtime.yaml`
  only; an edited script file needs a manual rebuild.
- **Types:** `BuiltTaskImage { image, fingerprint }`,
  `TaskImageConfig::fingerprint()`, `narsor_docker::task_image::{build,
  check_versions, BuildFailure}`, `DockerTransport::push_image`,
  `record_built`, `Kubectl::{get, create, replace}` are used with the same
  names in every task.
