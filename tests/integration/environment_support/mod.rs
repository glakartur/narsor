//! A minimal, valid environment catalogue for tests that create remote
//! tasks through the control plane (U6).
//!
//! Since U6 every create request is resolved against configuration before
//! anything is stored, so a test that only cares about orchestration still
//! needs a runtime bundle and a workflow. This module writes
//! exactly that under a catalogue root and builds the resolver the control
//! plane uses.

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

/// Workflows seeded by [`seed_catalog`], all at version 1.
pub const WORKFLOWS: [&str; 2] = ["implement-feature", "wf"];

/// A digest made of one repeated hex character.
pub fn digest(ch: char) -> String {
    format!("sha256:{}", ch.to_string().repeat(64))
}

/// The base image of the `task_image` that [`seed_task_image`] adds.
pub fn task_image_base() -> String {
    format!("ghcr.io/acme/dev@{}", digest('a'))
}

/// Adds a `task_image` with only a pinned base, [`task_image_base`], to the
/// runtime catalogue under `root`, keeping the rest: a controller that runs
/// images then runs every task in that base.
pub fn seed_task_image(root: &Path) {
    let path = root.join("runtime/runtime.yaml");
    let mut runtime: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&path).expect("runtime.yaml")).unwrap();
    runtime["task_image"] =
        serde_yaml::from_str(&format!("base: \"{}\"", task_image_base())).expect("a task image");
    std::fs::write(&path, serde_yaml::to_string(&runtime).unwrap()).expect("write runtime.yaml");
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
            bundle: Some(ImageSpec::pinned(format!(
                "ghcr.io/narsor/runtime@{}",
                digest('b')
            ))),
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

/// `spec` with the environment the controller of `config` assembles for
/// it, as the control plane pins it.
pub fn pinned(
    spec: &TaskLaunchSpec,
    config: &EnvironmentConfig,
) -> Result<TaskLaunchSpec, EnvironmentProblem> {
    assemble(spec, config).map(|environment| spec.clone().with_environment(environment))
}
