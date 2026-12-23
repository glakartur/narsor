//! A launch resolver for service tests that create no task through it.

use std::path::PathBuf;
use std::sync::Arc;

use crate::catalogue::{CatalogueHandle, CatalogueSnapshot, LiveCatalogue};
use crate::domain::TaskLaunchSpec;
use crate::environment::{LaunchError, LaunchIntent, LaunchResolver};
use crate::workflows::WorkflowResolver;

/// Resolves no launch, and serves the catalogue under `catalog`, if any.
#[derive(Default)]
pub(crate) struct NoLaunches {
    pub(crate) catalog: Option<PathBuf>,
}

impl LaunchResolver for NoLaunches {
    fn catalogue(&self) -> Arc<CatalogueSnapshot> {
        let directory = self
            .catalog
            .clone()
            .unwrap_or_else(|| PathBuf::from("/nonexistent/narsor-test-catalogue"));
        let workflows = WorkflowResolver::with_user_dir(&directory, None);
        LiveCatalogue::new(directory, workflows).snapshot()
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
