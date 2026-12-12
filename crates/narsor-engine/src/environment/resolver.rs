//! The launch resolver contract: what a create-task request asks for
//! ([`LaunchIntent`]), what it resolves to (a [`TaskLaunchSpec`]), why it can
//! be refused ([`LaunchError`]), and the [`LaunchResolver`] trait the control
//! plane calls.
//!
//! The implementation over the catalogue, the repository registry and the
//! workflow resolver is `crate::launch::CatalogLaunchResolver`; it lives
//! above this module so the configuration does not depend on the engine or
//! the workspace provisioner.

use std::collections::BTreeMap;

use serde_json::Value;
use thiserror::Error;
use tokio::sync::watch;

pub use narsor_protocol::controller::TaskDefaultHarness;
pub use narsor_protocol::controller::WorkspaceRequest;

use crate::automations::{
    AutomationCatalogError, AutomationCatalogLoad, AutomationScript, HookPhase,
};
use crate::domain::{
    GitIdentityError, ImageError, InvalidIdentifier, ResourceProfile, TaskLaunchSpec,
    WorkflowDefinition,
};
use crate::registry::RegistryError;

use super::backend::SlotReleaseTimings;
use super::catalog::CatalogError;

/// What the owner asked for, before anything is resolved.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LaunchIntent {
    /// Workflow to run.
    pub workflow_id: String,
    /// The workflow version the owner expects.
    pub workflow_version: u32,
    /// Workflow inputs.
    pub inputs: Value,
    /// What the owner chose for the workspaces of the workflow, by
    /// workspace name: a repository and branch for one the workflow leaves to
    /// be chosen, a pinned commit (R39) for any Git workspace.
    pub workspaces: BTreeMap<String, WorkspaceRequest>,
    /// Explicit profile.
    pub profile: Option<String>,
    /// Explicit harness.
    pub harness: Option<String>,
    /// Explicit resources.
    pub resources: Option<ResourceProfile>,
    /// Ticket, already normalized.
    pub ticket: Option<String>,
    /// Title, already normalized.
    pub title: Option<String>,
}

/// Why a request did not resolve. Every message is free of secret values —
/// there are none to leak: only references are ever read.
#[derive(Debug, Error)]
pub enum LaunchError {
    /// A malformed identifier.
    #[error(transparent)]
    InvalidBackendId(#[from] InvalidIdentifier),
    /// The backend record is unusable (limits, secrets, harnesses…).
    #[error("backend '{id}' is misconfigured: {}", problems.join("; "))]
    InvalidBackend {
        /// Backend id.
        id: String,
        /// Every problem.
        problems: Vec<String>,
    },
    /// The workflow cannot be found or loaded.
    #[error("workflow '{workflow}' cannot be loaded: {message}")]
    UnknownWorkflow {
        /// Workflow id.
        workflow: String,
        /// Why not.
        message: String,
    },
    /// The workflow does not validate.
    #[error("workflow '{workflow}' is invalid: {}", problems.join("; "))]
    InvalidWorkflow {
        /// Workflow id.
        workflow: String,
        /// Every validation error.
        problems: Vec<String>,
    },
    /// The catalogue holds another version of the workflow.
    #[error("workflow '{workflow}' is at version {available}, not the requested {requested}")]
    WorkflowVersionMismatch {
        /// Workflow id.
        workflow: String,
        /// Requested version.
        requested: u32,
        /// Version the catalogue has.
        available: u32,
    },
    /// The inputs are not an object, or a template over them fails.
    #[error("invalid inputs: {0}")]
    InvalidInputs(String),
    /// The workspace names a repository nobody registered.
    #[error("repository '{0}' is not registered; a remote task needs a registered repository")]
    UnknownRepository(String),
    /// The workspace cannot travel to the backend.
    #[error("unsupported workspace: {0}")]
    UnsupportedWorkspace(String),
    /// What the owner chose for the workspaces does not fit the workflow.
    #[error("invalid workspace choice: {0}")]
    InvalidWorkspaceChoice(String),
    /// A commit that is not a full object id.
    #[error(transparent)]
    InvalidCommit(#[from] GitIdentityError),
    /// An image reference is malformed or not pinned to a digest.
    #[error("{field}: {error}")]
    InvalidImage {
        /// Where it is configured.
        field: String,
        /// What is wrong.
        error: ImageError,
    },
    /// The harness is unknown to this build.
    #[error("unsupported harness '{harness}': {reason}")]
    UnsupportedHarness {
        /// Harness name.
        harness: String,
        /// Why.
        reason: String,
    },
    /// The requested resources are unusable.
    #[error("invalid resources: {0}")]
    InvalidResources(String),
    /// A catalogue file is broken.
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    /// A repository entry is broken.
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

impl LaunchError {
    /// Stable machine-readable reason code for the API.
    pub fn code(&self) -> &'static str {
        match self {
            LaunchError::InvalidBackendId(_) => "invalid_identifier",
            LaunchError::InvalidBackend { .. } => "invalid_backend",
            LaunchError::UnknownWorkflow { .. } => "unknown_workflow",
            LaunchError::InvalidWorkflow { .. } => "invalid_workflow",
            LaunchError::WorkflowVersionMismatch { .. } => "workflow_version_mismatch",
            LaunchError::InvalidInputs(_) => "invalid_inputs",
            LaunchError::UnknownRepository(_) => "unknown_repository",
            LaunchError::UnsupportedWorkspace(_) => "unsupported_workspace",
            LaunchError::InvalidWorkspaceChoice(_) => "invalid_workspace_choice",
            LaunchError::InvalidCommit(_) => "invalid_commit",
            LaunchError::InvalidImage { .. } => "invalid_image",
            LaunchError::UnsupportedHarness { .. } => "unsupported_harness",
            LaunchError::InvalidResources(_) => "invalid_resources",
            LaunchError::Catalog(_) | LaunchError::Registry(_) => "invalid_configuration",
        }
    }

    /// Whether this is a server-side storage failure rather than something
    /// the owner or operator can fix by changing a request or a file.
    pub fn is_internal(&self) -> bool {
        matches!(
            self,
            LaunchError::Catalog(CatalogError::Storage { .. })
                | LaunchError::Registry(RegistryError::Storage { .. })
        )
    }
}

/// Turns a create-task request into a launch spec, against the server's one
/// backend record (see [`super::ServerController`]).
pub trait LaunchResolver: Send + Sync {
    /// Resolves and validates `intent` into the sealed launch spec, reading
    /// but never writing.
    fn resolve(&self, intent: &LaunchIntent) -> Result<TaskLaunchSpec, LaunchError>;

    /// The slot-release periods of the server's backend record, read fresh
    /// from configuration on every call.
    fn slot_release_timings(&self) -> Result<SlotReleaseTimings, LaunchError>;

    /// The installation's live default harness as it applies to the
    /// server's tasks (U7): the name when the backend runs it, why not when
    /// it does not. `None` when there is no live default to follow (no
    /// selector) or the backend's record cannot be read — never an error,
    /// so a runner's poll is never refused for it.
    fn default_harness(&self) -> Option<TaskDefaultHarness> {
        None
    }

    /// A receiver woken whenever the live default harness changes, so a
    /// waiting runner hears of it at once; `None` when there is none.
    fn default_harness_changes(&self) -> Option<watch::Receiver<u64>> {
        None
    }

    /// Whether the repository registry holds an entry `id`. A resolver
    /// without a registry holds none.
    fn has_repository(&self, id: &str) -> Result<bool, LaunchError>;

    /// The catalogue's valid definition of workflow `workflow_id`, as a
    /// task create request would run it: an automation's task create
    /// without a version takes its version. A resolver without a catalogue
    /// knows no workflow.
    fn workflow_definition(&self, workflow_id: &str) -> Result<WorkflowDefinition, LaunchError> {
        Err(LaunchError::UnknownWorkflow {
            workflow: workflow_id.to_string(),
            message: "this server has no workflow catalogue".to_string(),
        })
    }

    /// The catalogue's automations and queues, read now (no cache), with a
    /// problem for each file that cannot be used. A resolver without a
    /// catalogue has none.
    fn automation_catalog(&self) -> AutomationCatalogLoad {
        AutomationCatalogLoad::default()
    }

    /// The text of `automation`'s `phase` script as the catalogue holds it
    /// now, read when a run is claimed.
    fn automation_script(
        &self,
        automation: &str,
        phase: HookPhase,
    ) -> Result<AutomationScript, AutomationCatalogError> {
        let _ = (automation, phase);
        Err(AutomationCatalogError::NoCatalogue)
    }
}
