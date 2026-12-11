//! Test doubles shared by the HTTP tests of the protocol routes.

use std::path::PathBuf;

use narsor_engine::automations::{
    AutomationCatalog, AutomationCatalogError, AutomationCatalogLoad, AutomationScript, HookPhase,
};
use narsor_engine::domain::{BackendId, WorkflowDefinition};
use narsor_engine::environment::{
    BackendRecord, LaunchError, LaunchIntent, LaunchResolver, ResolvedLaunch, SlotReleaseTimings,
};
use serde_json::json;

/// Launches nothing, and serves the automation catalogue under
/// `catalog`: these routes are tested on their gates and refusals.
pub(super) struct NoLaunches {
    pub(super) catalog: PathBuf,
}

impl LaunchResolver for NoLaunches {
    fn resolve(&self, _intent: &LaunchIntent) -> Result<ResolvedLaunch, LaunchError> {
        Err(LaunchError::UnknownBackend("k8s".to_string()))
    }

    fn resolve_environment(
        &self,
        backend: &BackendId,
        _spec: &narsor_engine::domain::TaskLaunchSpec,
    ) -> Result<narsor_engine::domain::ResolvedEnvironment, LaunchError> {
        Err(LaunchError::UnknownBackend(backend.to_string()))
    }

    fn check_backend(&self, backend: &BackendId) -> Result<(), LaunchError> {
        Err(LaunchError::UnknownBackend(backend.to_string()))
    }

    fn slot_release_timings(&self, backend: &BackendId) -> Result<SlotReleaseTimings, LaunchError> {
        Err(LaunchError::UnknownBackend(backend.to_string()))
    }

    fn configured_default_backend(&self) -> String {
        "k8s".to_string()
    }

    fn backend_record(&self, _backend: &BackendId) -> Result<Option<BackendRecord>, LaunchError> {
        Ok(None)
    }

    fn has_repository(&self, _id: &str) -> Result<bool, LaunchError> {
        Ok(false)
    }

    fn workflow_definition(&self, workflow_id: &str) -> Result<WorkflowDefinition, LaunchError> {
        if workflow_id == "triage" {
            Ok(triage())
        } else {
            Err(LaunchError::UnknownWorkflow {
                workflow: workflow_id.to_string(),
                message: "not in the catalogue".to_string(),
            })
        }
    }

    fn automation_catalog(&self) -> AutomationCatalogLoad {
        AutomationCatalog::new(&self.catalog).load()
    }

    fn automation_script(
        &self,
        automation: &str,
        phase: HookPhase,
    ) -> Result<AutomationScript, AutomationCatalogError> {
        AutomationCatalog::new(&self.catalog).script(automation, phase)
    }
}

/// The `triage` workflow the `jira-intake` queue creates tasks of.
pub(super) fn triage() -> WorkflowDefinition {
    serde_json::from_value(json!({
        "id": "triage",
        "name": "triage",
        "version": 1,
        "inputs": [{"name": "ticket", "required": true}],
        "states": {},
        "initial_state": "start",
    }))
    .unwrap()
}
