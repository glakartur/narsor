//! Test doubles shared by the HTTP tests of the protocol routes.

use std::path::PathBuf;

use narsor_engine::automations::{
    AutomationCatalog, AutomationCatalogError, AutomationCatalogLoad, AutomationScript, HookPhase,
};
use narsor_engine::domain::WorkflowDefinition;
use narsor_engine::environment::{LaunchError, LaunchIntent, LaunchResolver};
use serde_json::json;

/// Launches nothing, and serves the automation catalogue under
/// `catalog`: these routes are tested on their gates and refusals.
pub(crate) struct NoLaunches {
    pub(crate) catalog: PathBuf,
}

/// The refusal of a resolver that launches nothing.
fn no_launch() -> LaunchError {
    LaunchError::UnsupportedWorkspace("this test launches no task".to_string())
}

impl LaunchResolver for NoLaunches {
    fn resolve(
        &self,
        _intent: &LaunchIntent,
    ) -> Result<narsor_engine::domain::TaskLaunchSpec, LaunchError> {
        Err(no_launch())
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

    fn set_fetch_secrets(&self) -> Option<std::collections::BTreeSet<String>> {
        AutomationCatalog::new(&self.catalog).fetch_secrets()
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
