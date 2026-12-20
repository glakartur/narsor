//! A minimal, valid environment catalogue for tests that create remote
//! tasks through the control plane (U6).
//!
//! Since U6 every create request is resolved against configuration before
//! anything is stored, so a test that only cares about orchestration still
//! needs a workflow. This module writes exactly that under a catalogue root
//! and builds the resolver the control plane uses. The task image a
//! controller runs comes from the record the owner published: here a file
//! beside the catalogue ([`publish`]), which [`pinned`] hands to the
//! controller's assembly as the controller would fetch it.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use narsor_controller_runtime::environment::{
    assemble, CatalogLayout, ControllerKind, EnvironmentConfig, EnvironmentProblem, ResourceLimits,
    SecretLocator,
};
use narsor_engine::domain::{ImageSpec, ResourceProfile, TaskLaunchSpec};
use narsor_engine::environment::{LaunchResolver, ProfileRecord, RuntimeCatalog};
use narsor_engine::launch::{
    CatalogLaunchResolver, HarnessDefaults, OwnerDefaults, StaticHarnessDefaults,
};
use narsor_engine::workflows::WorkflowResolver;
use narsor_protocol::controller::{ImageCapability, ImageUser, TaskImageRecord};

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
/// [`TASK_USER`], with the tool `gh` and no component.
pub fn published_record() -> TaskImageRecord {
    serde_json::from_value(serde_json::json!({
        "version": 1,
        "image": {"kind": "registry", "reference": task_image_base()},
        "user": TASK_USER,
        "base": {"reference": "debian:trixie-slim"},
        "tools": {"gh": format!("ghcr.io/narsor/tools/gh@{}", digest('c'))},
        "definition_hash": "e".repeat(64),
    }))
    .expect("a record")
}

/// The file the record published for the catalogue at `root` is kept in.
fn published_file(root: &Path) -> PathBuf {
    root.join("published-task-image.json")
}

/// Publishes `record` for the catalogue at `root`.
pub fn publish(root: &Path, record: &TaskImageRecord) {
    std::fs::write(
        published_file(root),
        serde_json::to_vec(record).expect("a record serializes"),
    )
    .expect("write the published record");
}

/// The record published for the catalogue at `root`, `None` before
/// [`publish`].
pub fn published(root: &Path) -> Option<TaskImageRecord> {
    let bytes = std::fs::read(published_file(root)).ok()?;
    Some(serde_json::from_slice(&bytes).expect("a published record"))
}

/// Publishes [`published_record`] for the catalogue at `root`: a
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

/// Writes `runtime` to `{root}/runtime/runtime.yaml`.
pub fn write_runtime(root: &Path, runtime: &RuntimeCatalog) {
    write_yaml(root, "runtime/runtime.yaml", runtime);
}

/// Writes the runtime catalogue and the workflows under `root`.
pub fn seed_catalog(root: &Path) {
    write_runtime(
        root,
        &RuntimeCatalog {
            tools: [(
                "gh".to_string(),
                ImageSpec::pinned(format!("ghcr.io/narsor/tools/gh@{}", digest('c'))),
            )]
            .into_iter()
            .collect(),
            task_image: None,
        },
    );
    let workflows = root.join("workflows");
    std::fs::create_dir_all(&workflows).expect("workflows dir");
    for name in WORKFLOWS {
        std::fs::write(workflows.join(format!("{name}.yaml")), workflow_yaml(name))
            .expect("write workflow");
    }
}

/// The catalogue resolver over `root`.
pub fn resolver(root: &Path) -> CatalogLaunchResolver {
    resolver_with(
        root,
        Arc::new(StaticHarnessDefaults::builtin("claude-code")),
    )
}

/// Like [`resolver`], with the harness defaults of `harness` — a live
/// selector makes the control plane hand running tasks its default (U7).
pub fn resolver_with(root: &Path, harness: Arc<dyn HarnessDefaults>) -> CatalogLaunchResolver {
    CatalogLaunchResolver::new(
        root,
        WorkflowResolver::with_user_dir(root, None),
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

/// What a Kubernetes controller assembles environments from, over the
/// catalogue directory at `root`: default task resources of 1 CPU and
/// 2 GiB, at most 4 CPUs and 8 GiB, secrets in [`TASK_SECRET`].
pub fn kubernetes_environment(root: &Path) -> EnvironmentConfig {
    EnvironmentConfig {
        catalog_dir: root.to_path_buf(),
        catalog_layout: CatalogLayout::Tree,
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

/// What a local controller assembles environments from, over the catalogue
/// directory at `root`, allowing workspaces below `workspace_roots`.
pub fn local_environment(root: &Path, workspace_roots: Vec<PathBuf>) -> EnvironmentConfig {
    EnvironmentConfig {
        catalog_dir: root.to_path_buf(),
        catalog_layout: CatalogLayout::Tree,
        kind: ControllerKind::Local { workspace_roots },
        secret_locator: SecretLocator::ByName,
    }
}

/// `spec` with the environment the controller of `config` and `capability`
/// assembles for it from the record published for its catalogue, as the
/// control plane pins it.
pub fn pinned(
    spec: &TaskLaunchSpec,
    config: &EnvironmentConfig,
    capability: &ImageCapability,
) -> Result<TaskLaunchSpec, EnvironmentProblem> {
    assemble(
        spec,
        config,
        capability,
        published(&config.catalog_dir).as_ref(),
    )
    .map(|environment| spec.clone().with_environment(environment))
}
