//! Test doubles shared by the HTTP tests of the protocol routes.

use std::path::PathBuf;
use std::sync::Arc;

use narsor_engine::catalogue::{CatalogueHandle, CatalogueSnapshot, LiveCatalogue};
use narsor_engine::domain::TaskLaunchSpec;
use narsor_engine::environment::{LaunchError, LaunchIntent, LaunchResolver};
use narsor_engine::workflows::WorkflowResolver;

/// Launches nothing, and serves the catalogue under `catalog`: these routes
/// are tested on their gates and refusals.
pub(crate) struct NoLaunches {
    pub(crate) catalog: PathBuf,
}

impl LaunchResolver for NoLaunches {
    fn catalogue(&self) -> Arc<CatalogueSnapshot> {
        let workflows = WorkflowResolver::with_user_dir(&self.catalog, None);
        LiveCatalogue::new(&self.catalog, workflows).snapshot()
    }

    fn resolve(
        &self,
        _catalogue: &CatalogueSnapshot,
        _intent: &LaunchIntent,
    ) -> Result<TaskLaunchSpec, LaunchError> {
        Err(LaunchError::UnsupportedWorkspace(
            "this test launches no task".to_string(),
        ))
    }
}
