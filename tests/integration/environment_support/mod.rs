//! A minimal, valid environment catalogue for tests that create remote
//! tasks through the control plane (U6).
//!
//! Since U6 every create request is resolved against configuration before
//! anything is stored, so a test that only cares about orchestration still
//! needs a backend, a runtime bundle and a workflow with an image. This
//! module writes exactly that under a catalogue root and builds the
//! resolver the control plane uses.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use narsor_controller_runtime::environment::{
    assemble, CatalogLayout, ControllerKind, EnvironmentConfig, EnvironmentProblem, ResourceLimits,
    SecretLocator,
};
use narsor_engine::domain::{ImageSpec, ResourceProfile, SecretDelivery, TaskLaunchSpec};
use narsor_engine::environment::{
    BackendLimits, BackendRecord, BackendSecret, EnvironmentCatalog, LaunchResolver, RecordKind,
    RuntimeCatalog, SecretDeliveryMode, ServerController,
};
use narsor_engine::launch::{
    CatalogLaunchResolver, HarnessDefaults, OwnerDefaults, StaticHarnessDefaults,
};
use narsor_engine::workflows::WorkflowResolver;

/// The one backend seeded by [`seed_catalog`]: a server has one backend.
pub const BACKEND: &str = "k8s";

/// Workflows seeded by [`seed_catalog`], all at version 1.
pub const WORKFLOWS: [&str; 2] = ["implement-feature", "wf"];

/// A digest made of one repeated hex character.
pub fn digest(ch: char) -> String {
    format!("sha256:{}", ch.to_string().repeat(64))
}

/// The base image every seeded workflow pins in `globals.image`.
pub fn workflow_image() -> String {
    format!("ghcr.io/acme/dev@{}", digest('a'))
}

/// A Kubernetes backend record with a GitHub token on its allow list.
pub fn backend(id: &str) -> BackendRecord {
    let mut record = BackendRecord::new(
        id,
        RecordKind::Kubernetes,
        BackendLimits::new(
            ResourceProfile::new(1000, 2048),
            Some(ResourceProfile::new(4000, 8192)),
        ),
    );
    record.secret_delivery = SecretDeliveryMode::Platform;
    record.secrets = vec![BackendSecret {
        name: "github-token".to_string(),
        tool: "gh".to_string(),
        key: "narsor-github/token".to_string(),
        delivery: SecretDelivery::Env("GH_TOKEN".to_string()),
    }];
    record
}

/// Saves a local workstation backend `id` that names no harnesses into the
/// catalogue at `root` as the server's one backend, removing every other
/// backend file: a task on it needs no image and no runtime bundle.
pub fn local_backend(root: &Path, id: &str) {
    let catalog = EnvironmentCatalog::new(root);
    for other in catalog.backend_ids().unwrap() {
        for extension in ["yaml", "yml"] {
            let _ =
                std::fs::remove_file(root.join("backends").join(format!("{other}.{extension}")));
        }
    }
    let mut local = BackendRecord::new(id, RecordKind::Local, backend("x").limits);
    local.harnesses = Vec::new();
    catalog.save_backend(&local).unwrap();
}

/// A workflow with one script step and a pinned image.
pub fn workflow_yaml(name: &str, image: Option<&str>) -> String {
    let globals = image
        .map(|image| format!("globals:\n  image: \"{image}\"\n"))
        .unwrap_or_default();
    format!(
        "name: {name}\nversion: 1\n{globals}states:\n  work:\n    action:\n      type: script\n      \
         command: \"true\"\n    choices: [success]\n    transitions:\n      success: done\n  \
         done:\n    description: finished\nterminal_states: [done]\n"
    )
}

/// Writes backends, the runtime catalogue and the workflows under `root`.
pub fn seed_catalog(root: &Path) {
    let catalog = EnvironmentCatalog::new(root);
    catalog
        .save_backend(&backend(BACKEND))
        .expect("save backend");
    catalog
        .save_runtime(&RuntimeCatalog {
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
        })
        .expect("save runtime");
    let workflows = root.join("workflows");
    std::fs::create_dir_all(&workflows).expect("workflows dir");
    for name in WORKFLOWS {
        std::fs::write(
            workflows.join(format!("{name}.yaml")),
            workflow_yaml(name, Some(&workflow_image())),
        )
        .expect("write workflow");
    }
}

/// The catalogue resolver over `root`, for a server whose tasks an external
/// controller runs: its one backend is the one file in `backends/`.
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
    .with_controller(ServerController::External)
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

/// Lets backend `id` run only `harnesses` from now on.
pub fn restrict_harnesses(root: &Path, id: &str, harnesses: &[&str]) {
    let mut record = backend(id);
    record.harnesses = harnesses.iter().map(|name| name.to_string()).collect();
    EnvironmentCatalog::new(root)
        .save_backend(&record)
        .expect("save backend");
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
