//! A launch resolver for service tests that create no task through it.

use std::path::PathBuf;

use crate::automations::{
    AutomationCatalog, AutomationCatalogError, AutomationCatalogLoad, AutomationScript, HookPhase,
};
use crate::domain::{ResolvedEnvironment, TaskLaunchSpec, WorkflowDefinition};
use crate::environment::{LaunchError, LaunchIntent, LaunchResolver, SlotReleaseTimings};

/// Resolves no launch. Serves the automation catalogue under `catalog`, if
/// any, and knows only `workflows`.
#[derive(Default)]
pub(crate) struct NoLaunches {
    pub(crate) catalog: Option<PathBuf>,
    pub(crate) workflows: Vec<WorkflowDefinition>,
}

/// The refusal of a resolver without a backend record.
fn no_backend() -> LaunchError {
    LaunchError::InvalidBackend {
        id: "k8s".to_string(),
        problems: vec!["this test has no backend".to_string()],
    }
}

impl LaunchResolver for NoLaunches {
    fn resolve(&self, _intent: &LaunchIntent) -> Result<TaskLaunchSpec, LaunchError> {
        Err(no_backend())
    }

    fn resolve_environment(
        &self,
        _spec: &TaskLaunchSpec,
    ) -> Result<ResolvedEnvironment, LaunchError> {
        Err(no_backend())
    }

    fn slot_release_timings(&self) -> Result<SlotReleaseTimings, LaunchError> {
        Err(no_backend())
    }

    fn has_repository(&self, _id: &str) -> Result<bool, LaunchError> {
        Ok(false)
    }

    fn workflow_definition(&self, workflow_id: &str) -> Result<WorkflowDefinition, LaunchError> {
        self.workflows
            .iter()
            .find(|workflow| workflow.id == workflow_id)
            .cloned()
            .ok_or_else(|| LaunchError::UnknownWorkflow {
                workflow: workflow_id.to_string(),
                message: "not in the catalogue".to_string(),
            })
    }

    fn automation_catalog(&self) -> AutomationCatalogLoad {
        self.catalog
            .as_ref()
            .map(|catalog| AutomationCatalog::new(catalog).load())
            .unwrap_or_default()
    }

    fn automation_script(
        &self,
        automation: &str,
        phase: HookPhase,
    ) -> Result<AutomationScript, AutomationCatalogError> {
        match &self.catalog {
            Some(catalog) => AutomationCatalog::new(catalog).script(automation, phase),
            None => Err(AutomationCatalogError::NoCatalogue),
        }
    }
}
