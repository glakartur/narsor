//! The layout of the catalogue: what a deployment declares (workflows, the
//! repository registry, profiles, the runtime catalogue, automations).
//!
//! Shared by the server (through `narsor-store`) and the controllers, which
//! read the runtime catalogue and the profiles to assemble a task's
//! environment.

use std::path::{Path, PathBuf};

/// Directory holding workflow definitions, under the catalogue root.
pub const WORKFLOWS_DIR: &str = "workflows";

/// Directory holding registry entries, under the catalogue root.
pub const REPOSITORIES_DIR: &str = "repositories";

/// Directory holding user profiles, under the catalogue root.
pub const PROFILES_DIR: &str = "profiles";

/// Directory holding automations (one subdirectory each: definition and
/// scripts), under the catalogue root.
pub const AUTOMATIONS_DIR: &str = "automations";

/// Directory holding queue definitions, under the catalogue root.
pub const QUEUES_DIR: &str = "queues";

/// Directory holding the runtime catalogue and the component scripts of
/// the task image, under the catalogue root.
pub const RUNTIME_DIR: &str = "runtime";

/// The runtime catalogue (runtime bundle, tool packages, task image), inside
/// [`RUNTIME_DIR`]. Older catalogues keep it at the catalogue root.
pub const RUNTIME_FILE: &str = "runtime.yaml";

/// Directory holding the component scripts of the task image, inside
/// [`RUNTIME_DIR`]. Older catalogues keep it at the catalogue root.
pub const COMPONENTS_DIR: &str = "components";

/// Directory holding the local copies of the shared catalog sets (one
/// entry per registered prefix), under the catalogue root.
pub const SETS_DIR: &str = "sets";

/// The registration file of the shared catalog sets, at the catalogue root.
pub const CATALOG_SETS_FILE: &str = "catalog-sets.yaml";

/// Resolves every path of the *catalogue* below a configurable root.
///
/// What a deployment declares: the workflow definitions and the repository
/// registry. Written rarely and from outside, read by every process, and the
/// one root that is meant to be shared between them — mounted read-only if the
/// deployment wishes, because nothing here is written while a task runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogPaths {
    root: PathBuf,
}

impl CatalogPaths {
    /// Creates a layout rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The catalogue root itself.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `{root}/workflows`
    pub fn workflows_dir(&self) -> PathBuf {
        self.root.join(WORKFLOWS_DIR)
    }

    /// `{root}/repositories`
    pub fn repositories_dir(&self) -> PathBuf {
        self.root.join(REPOSITORIES_DIR)
    }

    /// `{root}/profiles`
    pub fn profiles_dir(&self) -> PathBuf {
        self.root.join(PROFILES_DIR)
    }

    /// `{root}/automations`
    pub fn automations_dir(&self) -> PathBuf {
        self.root.join(AUTOMATIONS_DIR)
    }

    /// `{root}/queues`
    pub fn queues_dir(&self) -> PathBuf {
        self.root.join(QUEUES_DIR)
    }

    /// `{root}/runtime`: the runtime catalogue and its scripts.
    pub fn runtime_dir(&self) -> PathBuf {
        self.root.join(RUNTIME_DIR)
    }

    /// `{root}/runtime/runtime.yaml`
    pub fn runtime_file(&self) -> PathBuf {
        self.runtime_dir().join(RUNTIME_FILE)
    }

    /// `{root}/runtime/components`
    pub fn runtime_components_dir(&self) -> PathBuf {
        self.runtime_dir().join(COMPONENTS_DIR)
    }

    /// `{root}/sets`: the local copies of the shared catalog sets.
    pub fn sets_dir(&self) -> PathBuf {
        self.root.join(SETS_DIR)
    }

    /// `{root}/catalog-sets.yaml`: the registered shared catalog sets.
    pub fn catalog_sets_file(&self) -> PathBuf {
        self.root.join(CATALOG_SETS_FILE)
    }
}

impl Default for CatalogPaths {
    fn default() -> Self {
        Self::new(crate::config::settings::DEFAULT_ROOT)
    }
}
