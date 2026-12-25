//! A launch resolver for service tests that create no task through it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chrono::DateTime;
use narsor_protocol::controller::{
    CatalogueContent, CatalogueManifest, RuntimeKey, RuntimeKind, TaskImageRecord,
    CATALOGUE_MANIFEST_FORMAT,
};

use crate::catalogue::CatalogueSnapshot;
use crate::domain::TaskLaunchSpec;
use crate::environment::{LaunchError, LaunchIntent, LaunchResolver};

/// Launches nothing, and serves the files under `catalog` as they are now, as
/// the approved version with the image records of `images`.
#[derive(Clone)]
pub(crate) struct NoLaunches {
    catalog: PathBuf,
    images: Arc<Mutex<BTreeMap<RuntimeKey, TaskImageRecord>>>,
}

impl NoLaunches {
    pub(crate) fn over(catalog: PathBuf) -> Self {
        Self {
            catalog,
            images: Arc::default(),
        }
    }

    /// A version without files.
    pub(crate) fn empty() -> Self {
        Self::over(PathBuf::from("/nonexistent/narsor-test-catalogue"))
    }

    /// Makes `record` the image of `kind` in the active version.
    pub(crate) fn set_image(&self, kind: RuntimeKind, record: TaskImageRecord) {
        self.images
            .lock()
            .unwrap()
            .insert(RuntimeKey::owner(kind), record);
    }
}

impl LaunchResolver for NoLaunches {
    fn catalogue(&self) -> Arc<CatalogueSnapshot> {
        let manifest = CatalogueManifest {
            format: CATALOGUE_MANIFEST_FORMAT,
            number: 1,
            base: None,
            activated_at: DateTime::UNIX_EPOCH,
            content: CatalogueContent {
                images: self.images.lock().unwrap().clone(),
                ..CatalogueContent::default()
            },
        };
        Arc::new(CatalogueSnapshot::of_version(
            self.catalog.clone(),
            manifest,
        ))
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
