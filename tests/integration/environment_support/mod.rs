//! A minimal, valid environment catalogue for tests that create remote
//! tasks through the control plane (U6).
//!
//! Since U6 every create request is resolved against configuration before
//! anything is stored, so a test that only cares about orchestration still
//! needs a workflow. This module writes exactly that under a catalogue root,
//! approves it as an owner does, and builds the resolver the control plane
//! uses. A later change of a file counts only after the next [`approve`]. The
//! image records of an approval are files beside the catalogue ([`publish`]).
//! [`active`] is what the server answers a controller from both.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use narsor_catalog::digest::sha256_hex;
use narsor_catalog::profiles::CatalogReader;
use narsor_catalog::sets::store::SET_META_FILE;
use narsor_catalog::sets::SetMeta;
use narsor_controller_runtime::environment::{
    assemble, requested_profile, ControllerKind, EnvironmentConfig, EnvironmentProblem,
    ResourceLimits, SecretLocator,
};
use narsor_engine::catalogue::CatalogueHandle as _;
use narsor_engine::domain::{ResourceProfile, TaskLaunchSpec};
use narsor_engine::environment::{LaunchResolver, ProfileRecord};
use narsor_engine::launch::{
    CatalogLaunchResolver, HarnessDefaults, OwnerDefaults, StaticHarnessDefaults,
};
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::controller::{
    ActiveRuntime, CatalogueCommitResponse, CatalogueContent, CatalogueFile, CatalogueFileBytes,
    CatalogueSetOrigin, ImageCapability, ImageUser, PublishedTaskImage, RuntimeKey, RuntimeKind,
    TaskImageRecord,
};
use narsor_server::catalogue::CatalogueStore;
use narsor_shared::catalog_paths::{
    runtime_definition_path, AUTOMATIONS_DIR, CATALOG_SETS_FILE, PROFILES_DIR, QUEUES_DIR,
    REPOSITORIES_DIR, RUNTIME_DIR, SETS_DIR, WORKFLOWS_DIR,
};

/// Workflows seeded by [`seed_catalog`], all at version 1.
pub const WORKFLOWS: [&str; 2] = ["implement-feature", "wf"];

/// A digest made of one repeated hex character.
pub fn digest(ch: char) -> String {
    format!("sha256:{}", ch.to_string().repeat(64))
}

/// The image of the record [`seed_task_image`] publishes.
pub fn task_image_base() -> String {
    format!("ghcr.io/acme/dev@{}", digest('a'))
}

/// The runtime bundle of [`kubernetes_environment`].
pub fn runtime_bundle() -> String {
    format!("ghcr.io/narsor/runtime@{}", digest('b'))
}

/// The task user of [`kubernetes_environment`] and of the published records.
pub const TASK_USER: ImageUser = ImageUser {
    uid: 1000,
    gid: 1000,
};

/// What a Kubernetes controller of [`kubernetes_environment`] runs.
pub const KUBERNETES_CAPABILITY: ImageCapability = ImageCapability::Registry { user: TASK_USER };

/// A published record of the registry image [`task_image_base`], built for
/// [`TASK_USER`], with no component.
pub fn published_record() -> TaskImageRecord {
    serde_json::from_value(serde_json::json!({
        "version": 1,
        "image": {"kind": "registry", "reference": task_image_base()},
        "user": TASK_USER,
        "base": {"reference": "debian:trixie-slim"},
        "definition_hash": "e".repeat(64),
    }))
    .expect("a record")
}

/// The prefix of the files with the image records an approval takes.
const RECORD_FILE_PREFIX: &str = "record-of-";

/// The file with the image record of the runtime `key` that an approval of
/// the catalogue at `root` takes: `record-of-runtime-runner.json` for the
/// owner's, `record-of-team--runtime-runner.json` for the set `team`'s.
fn record_file(root: &Path, key: &RuntimeKey) -> PathBuf {
    let name = key.to_string().replace('/', "--");
    root.join(format!("{RECORD_FILE_PREFIX}{name}.json"))
}

/// Gives the catalogue at `root` the task image `record`.
pub fn publish(root: &Path, record: &TaskImageRecord) {
    publish_for(root, RuntimeKind::Runner, record);
}

/// Gives the catalogue at `root` the owner's image `record` of `kind`
/// ([`publish_runtime`]).
pub fn publish_for(root: &Path, kind: RuntimeKind, record: &TaskImageRecord) {
    publish_runtime(root, &kind.into(), record);
}

/// Gives the catalogue at `root` the image `record` of the runtime `key`,
/// with a definition of that runtime when it has none, and approves both
/// when a server is over the catalogue ([`resolver`]).
pub fn publish_runtime(root: &Path, key: &RuntimeKey, record: &TaskImageRecord) {
    let record = serde_json::to_vec(record).expect("a record serializes");
    fs::write(record_file(root, key), record).expect("write the record");
    let definition = root.join(runtime_definition_path(key));
    if !definition.exists() {
        fs::create_dir_all(definition.parent().expect("a parent")).expect("runtime dir");
        fs::write(definition, "base: debian:trixie-slim\n").expect("write the definition");
    }
    approve_served(root);
}

/// Takes the runtime `key` out of the catalogue at `root`: its definition
/// and its image record, and approves that when a server is over the
/// catalogue.
pub fn unpublish_runtime(root: &Path, key: &RuntimeKey) {
    fs::remove_file(record_file(root, key)).expect("remove the record");
    fs::remove_file(root.join(runtime_definition_path(key))).expect("remove the definition");
    approve_served(root);
}

/// The task image of the catalogue at `root`, `None` before [`publish`].
pub fn published(root: &Path) -> Option<TaskImageRecord> {
    let bytes = fs::read(record_file(root, &RuntimeKind::Runner.into())).ok()?;
    Some(serde_json::from_slice(&bytes).expect("an image record"))
}

/// Every image record given by [`publish_runtime`], by its runtime.
fn records_of(root: &Path) -> BTreeMap<RuntimeKey, TaskImageRecord> {
    let mut records = BTreeMap::new();
    for name in names_in(root) {
        let Some(runtime) = name
            .strip_prefix(RECORD_FILE_PREFIX)
            .and_then(|rest| rest.strip_suffix(".json"))
        else {
            continue;
        };
        let key = RuntimeKey::from_name(&runtime.replace("--", "/")).expect("a runtime name");
        let bytes = fs::read(root.join(&name)).expect("an image record file");
        records.insert(
            key,
            serde_json::from_slice(&bytes).expect("an image record"),
        );
    }
    records
}

/// The version stores that servers of this process use, by the root of the
/// catalogue. A second store over the same state would not see what the
/// first one activates.
static STORES: Mutex<BTreeMap<PathBuf, Weak<CatalogueStore>>> = Mutex::new(BTreeMap::new());

fn live_store(root: &Path) -> Option<Arc<CatalogueStore>> {
    STORES.lock().unwrap().get(root)?.upgrade()
}

/// The version store in the server state at `root`: the one in use, else as
/// a start of the server opens it.
pub fn store(root: &Path) -> Arc<CatalogueStore> {
    let mut stores = STORES.lock().unwrap();
    if let Some(store) = stores.get(root).and_then(Weak::upgrade) {
        return store;
    }
    let opened = CatalogueStore::open(ServerStatePaths::new(root)).expect("the version store");
    let opened = Arc::new(opened);
    stores.insert(root.to_path_buf(), Arc::downgrade(&opened));
    opened
}

/// Approves the catalogue at `root`, as it is now, on top of the active
/// version.
pub fn approve(root: &Path) -> CatalogueCommitResponse {
    let store = store(root);
    let (content, files) = catalogue_of(root);
    let staged = store.stage().expect("a place for the files");
    for (path, bytes) in &files {
        staged
            .add_file(path, &bytes.0, content.files[path].executable)
            .expect("a file of a catalogue");
    }
    let verified = staged.verify(content).expect("a valid catalogue");
    let active = store.status().active_id().cloned();
    store
        .commit(active.as_ref(), verified)
        .expect("the approval")
}

/// [`approve`], when a server is over the catalogue ([`resolver`]). Before
/// that, the start of the server approves everything at once.
pub fn approve_served(root: &Path) {
    if live_store(root).is_some() {
        approve(root);
    }
}

/// The files of the active version. A test damages one here, because an
/// approval refuses a file that cannot be used.
pub fn active_files(root: &Path) -> PathBuf {
    store(root).snapshot().directory().to_path_buf()
}

/// Makes `sets/<prefix>/` at `root` the copy of a registered catalog set.
pub fn register_set(root: &Path, prefix: &str) {
    let url = format!("https://git.example.com/{prefix}/catalog.git");
    let meta = SetMeta {
        name: prefix.to_string(),
        description: None,
        url: url.clone(),
        git_ref: None,
        commit: "0123456789ab".to_string(),
        fetched_at: chrono::Utc::now(),
        egress: Vec::new(),
    };
    let copy = root.join(SETS_DIR).join(prefix);
    fs::create_dir_all(&copy).expect("the copy of the set");
    fs::write(
        copy.join(SET_META_FILE),
        serde_json::to_vec(&meta).expect("the origin serializes"),
    )
    .expect("write set.json");
    let file = root.join(CATALOG_SETS_FILE);
    let mut registrations = fs::read_to_string(&file).unwrap_or_else(|_| "sets:\n".to_string());
    registrations.push_str(&format!(
        "  {prefix}: {{url: '{url}', file: narsor-set.yaml}}\n"
    ));
    fs::write(file, registrations).expect("register the set");
}

/// What a client sends to approve the catalogue at `root`. Other entries
/// below `root`, such as the state of a server, are no part of it.
pub fn catalogue_of(root: &Path) -> (CatalogueContent, BTreeMap<String, CatalogueFileBytes>) {
    let mut content = CatalogueContent::default();
    let mut files = BTreeMap::new();
    let mut pending: Vec<String> = [
        AUTOMATIONS_DIR,
        CATALOG_SETS_FILE,
        PROFILES_DIR,
        QUEUES_DIR,
        REPOSITORIES_DIR,
        RUNTIME_DIR,
        WORKFLOWS_DIR,
    ]
    .map(String::from)
    .into();
    // Without the generations of the set store; the link of a set is read as
    // its folder.
    for name in names_in(&root.join(SETS_DIR)) {
        if name.starts_with('.') {
            continue;
        }
        let set = format!("{SETS_DIR}/{name}");
        let meta = fs::read(root.join(&set).join(SET_META_FILE)).expect("set.json");
        let meta: SetMeta = serde_json::from_slice(&meta).expect("the origin of a set");
        let origin = CatalogueSetOrigin {
            repository: meta.url,
            git_ref: meta.git_ref,
            commit: meta.commit,
        };
        content.sets.insert(name, origin);
        pending.push(set);
    }
    while let Some(path) = pending.pop() {
        let at = root.join(&path);
        let Ok(metadata) = fs::metadata(&at) else {
            continue;
        };
        if metadata.is_dir() {
            pending.extend(names_in(&at).iter().map(|name| format!("{path}/{name}")));
            continue;
        }
        let bytes = fs::read(&at).expect("a file of the catalogue");
        let file = CatalogueFile {
            sha256: sha256_hex(&bytes),
            executable: metadata.permissions().mode() & 0o100 != 0,
        };
        content.files.insert(path.clone(), file);
        files.insert(path, CatalogueFileBytes(bytes));
    }
    content.images = records_of(root);
    (content, files)
}

fn names_in(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

/// Gives the catalogue at `root` the image [`published_record`]: a
/// controller that runs images then runs every task in
/// [`task_image_base`].
pub fn seed_task_image(root: &Path) {
    publish(root, &published_record());
}

/// A workflow with one script step.
pub fn workflow_yaml(name: &str) -> String {
    format!(
        "schema: v2\nname: {name}\nversion: 1\nstates:\n  work:\n    action:\n      \
         type: script\n      command: \"true\"\n    choices:\n      success: {{ next: done }}\n  \
         done:\n    description: finished\nterminal_states:\n  done: completed\n"
    )
}

/// Writes `entry` as YAML to `root/relative`, creating its directory.
fn write_yaml(root: &Path, relative: &str, entry: &impl serde::Serialize) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("catalogue dir");
    std::fs::write(&path, serde_yaml::to_string(entry).expect("yaml")).expect("write entry");
}

/// Writes `profile` to `{root}/profiles/{id}.yaml`.
pub fn write_profile(root: &Path, profile: &ProfileRecord) {
    write_yaml(root, &format!("profiles/{}.yaml", profile.id), profile);
}

/// Writes the workflows under `root`.
pub fn seed_catalog(root: &Path) {
    let workflows = root.join("workflows");
    std::fs::create_dir_all(&workflows).expect("workflows dir");
    for name in WORKFLOWS {
        std::fs::write(workflows.join(format!("{name}.yaml")), workflow_yaml(name))
            .expect("write workflow");
    }
}

/// The resolver of a server whose owner approved the catalogue at `root`, as
/// it is now.
pub fn resolver(root: &Path) -> CatalogLaunchResolver {
    resolver_with(
        root,
        Arc::new(StaticHarnessDefaults::builtin("claude-code")),
    )
}

/// Like [`resolver`], with the harness defaults of `harness` — a live
/// selector makes the control plane hand running tasks its default (U7).
pub fn resolver_with(root: &Path, harness: Arc<dyn HarnessDefaults>) -> CatalogLaunchResolver {
    // Held until the resolver holds it, so that both use the same one.
    let store = store(root);
    approve(root);
    CatalogLaunchResolver::new(
        store,
        OwnerDefaults {
            default_profile: "default".to_string(),
        },
        harness,
    )
}

/// Seeds `root` and returns its resolver, ready for `ProtocolService::new`.
pub fn seeded_catalog_resolver(root: &Path) -> Arc<CatalogLaunchResolver> {
    seed_catalog(root);
    Arc::new(resolver(root))
}

/// Seeds `root` and returns its resolver over the harness defaults of
/// `harness`.
pub fn seeded_catalog_resolver_with(
    root: &Path,
    harness: Arc<dyn HarnessDefaults>,
) -> Arc<CatalogLaunchResolver> {
    seed_catalog(root);
    Arc::new(resolver_with(root, harness))
}

pub fn seeded_resolver(root: &Path) -> Arc<dyn LaunchResolver> {
    seeded_catalog_resolver(root)
}

/// The task Secret of [`kubernetes_environment`].
pub const TASK_SECRET: &str = "narsor-task-secrets";

/// What a Kubernetes controller assembles environments with: default task resources of 1 CPU and
/// 2 GiB, at most 4 CPUs and 8 GiB, secrets in [`TASK_SECRET`].
pub fn kubernetes_environment() -> EnvironmentConfig {
    EnvironmentConfig {
        kind: ControllerKind::Images {
            resources: ResourceLimits {
                default: ResourceProfile::new(1000, 2048),
                max: ResourceProfile::new(4000, 8192),
            },
            runtime_bundle: Some(runtime_bundle()),
        },
        secret_locator: SecretLocator::InSecret(TASK_SECRET.to_string()),
    }
}

/// What a local controller assembles environments with, allowing workspaces
/// below `workspace_roots`.
pub fn local_environment(workspace_roots: Vec<PathBuf>) -> EnvironmentConfig {
    EnvironmentConfig {
        kind: ControllerKind::Local { workspace_roots },
        secret_locator: SecretLocator::ByName,
    }
}

/// What the server answers the controller that assembles the environment of
/// `spec` from the catalogue at `root`: the text of its profile and the
/// record published for the catalogue.
pub fn active(root: &Path, spec: &TaskLaunchSpec) -> ActiveRuntime {
    ActiveRuntime {
        profile: CatalogReader::new(root)
            .profile_text(requested_profile(spec))
            .expect("the profile file is readable"),
        image: published(root).map(|record| PublishedTaskImage {
            generation: 1,
            published_at: chrono::Utc::now(),
            record,
        }),
        ..ActiveRuntime::default()
    }
}

/// `spec` with the environment the controller of `config` and `capability`
/// assembles for it from the catalogue at `root`, as the control plane pins
/// it.
pub fn pinned(
    root: &Path,
    spec: &TaskLaunchSpec,
    config: &EnvironmentConfig,
    capability: &ImageCapability,
) -> Result<TaskLaunchSpec, EnvironmentProblem> {
    assemble(spec, config, capability, &active(root, spec))
        .map(|environment| spec.clone().with_environment(environment))
}
