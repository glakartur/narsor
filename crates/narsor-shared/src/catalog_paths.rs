//! The layout of the catalogue: what a deployment declares (workflows, the
//! repository registry, profiles, the runtime catalogue, automations).
//!
//! Shared by the server (through `narsor-store`) and the controllers, which
//! read the runtime catalogue and the profiles to assemble a task's
//! environment.

use std::path::{Path, PathBuf};

use narsor_protocol::controller::{RuntimeKey, RuntimeKind};

use crate::qualified_name::split_qualified;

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

/// Directory holding the two runtime definitions and the components, under
/// the catalogue root.
pub const RUNTIME_DIR: &str = "runtime";

/// The one definition file of older versions, inside [`RUNTIME_DIR`]. It is
/// refused with the steps of the migration.
pub const OLD_RUNTIME_FILES: [&str; 2] = ["runtime.yaml", "runtime.yml"];

/// Directory holding the components (one subdirectory each: definition and
/// scripts), inside [`RUNTIME_DIR`] and inside the copy of a catalog set.
pub const COMPONENTS_DIR: &str = "components";

/// The definition of a component, inside its own directory.
pub const COMPONENT_FILE: &str = "component.yaml";

/// The runtime file of `kind` that a catalog set may bring, inside the
/// [`RUNTIME_DIR`] of the set: `runner.yaml` or `automations.yaml`.
pub fn set_runtime_file_name(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Runner => "runner.yaml",
        RuntimeKind::Automation => "automations.yaml",
    }
}

/// The kind of the runtime that the file `name` inside the [`RUNTIME_DIR`]
/// of a catalog set defines; `None` for any other file.
pub fn set_runtime_kind(name: &str) -> Option<RuntimeKind> {
    RuntimeKind::ALL
        .into_iter()
        .find(|kind| set_runtime_file_name(*kind) == name)
}

/// The definition file of the runtime `key`, relative to the catalogue:
/// `runtime/runtime-runner.yaml` for the owner's, `sets/team/runtime/runner.yaml`
/// for a set's.
pub fn runtime_definition_path(key: &RuntimeKey) -> String {
    match key.set() {
        None => format!("{RUNTIME_DIR}/{}.yaml", key.kind().definition_name()),
        Some(prefix) => format!(
            "{SETS_DIR}/{prefix}/{RUNTIME_DIR}/{}",
            set_runtime_file_name(key.kind())
        ),
    }
}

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

    /// `{root}/runtime`: the runtime definitions and the components.
    pub fn runtime_dir(&self) -> PathBuf {
        self.root.join(RUNTIME_DIR)
    }

    /// `{root}/runtime/runtime-runner.yaml` or
    /// `{root}/runtime/runtime-automation.yaml`
    pub fn runtime_file(&self, kind: RuntimeKind) -> PathBuf {
        self.runtime_dir()
            .join(format!("{}.yaml", kind.definition_name()))
    }

    /// `{root}/runtime/components`
    pub fn runtime_components_dir(&self) -> PathBuf {
        self.runtime_dir().join(COMPONENTS_DIR)
    }

    /// The folder of the component `name`: `{root}/runtime/components/<name>`,
    /// or `{root}/sets/<prefix>/components/<name>` for one of a catalog set.
    pub fn component_dir(&self, name: &str) -> PathBuf {
        match split_qualified(name) {
            Some((prefix, plain)) => self
                .sets_dir()
                .join(prefix)
                .join(COMPONENTS_DIR)
                .join(plain),
            None => self.runtime_components_dir().join(name),
        }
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
