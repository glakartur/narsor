//! The copies of components that the containers of the Docker work mode mount
//! read-only: their files and `start` scripts, as the controller fetched them
//! (KTD11).
//!
//! ```text
//! {work}/components/<digest>/    one copy for all containers
//!     component.json             `narsor_shared::component_start`
//!     start
//!     files/<path>
//! ```
//!
//! A copy belongs to no task. It is written once, never changed, and removed
//! when the active catalogue version does not have it and no container uses
//! it. Who uses a copy stands in the records: that of a workload is written
//! while its container still waits for the image, so a restarted controller
//! starts the container with the components of the original start.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use narsor_controller_runtime::backend::{BackendError, BackendResult};
use narsor_controller_runtime::component_start::ComponentCopy;
use narsor_protocol::controller::CatalogueVersionId;
use narsor_shared::component_start::{FILES_DIR, MANIFEST_FILE, SCRIPT_FILE};
use narsor_shared::home_files::{create_private_dir, remove_any, write_private};
use serde::{Deserialize, Serialize};

use super::docker::Mount;
use super::ContainerRunners;
use crate::local::workload::{io_error, WorkloadKind};

/// Where a container finds the components, one directory each, numbered in
/// the order their scripts run.
const COMPONENTS_IN_CONTAINER: &str = "/run/narsor/components";

/// The directory of the copies, and what a change of it holds: nobody removes
/// a copy between its creation and the record that names it.
#[derive(Debug, Clone)]
pub(super) struct ComponentCopies {
    dir: PathBuf,
    changes: Arc<Mutex<()>>,
}

/// What a container got from its components, as its record keeps it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(in crate::local) struct StartRecord {
    /// The catalogue version the components are of.
    #[serde(default)]
    version: Option<CatalogueVersionId>,
    /// In the order the scripts run.
    #[serde(default)]
    components: Vec<ComponentRecord>,
}

/// One component of a container.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ComponentRecord {
    name: String,
    /// [`ComponentCopy::digest`].
    digest: String,
}

impl StartRecord {
    pub(super) fn new(version: Option<&CatalogueVersionId>, components: &[ComponentCopy]) -> Self {
        Self {
            version: version.cloned(),
            components: components
                .iter()
                .map(|copy| ComponentRecord {
                    name: copy.manifest().component.clone(),
                    digest: copy.digest().to_string(),
                })
                .collect(),
        }
    }

    fn digests(&self) -> impl Iterator<Item = &str> {
        self.components.iter().map(|copy| copy.digest.as_str())
    }
}

impl ComponentCopies {
    pub(super) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            changes: Arc::default(),
        }
    }

    /// Held from the creation of copies until a record names them, and while
    /// copies are removed.
    pub(super) fn lock(&self) -> MutexGuard<'_, ()> {
        self.changes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes the copies of `components` that do not exist yet.
    pub(super) fn create(
        &self,
        _changes: &MutexGuard<'_, ()>,
        components: &[ComponentCopy],
    ) -> BackendResult<()> {
        components.iter().try_for_each(|component| {
            self.write(component).map_err(|error| {
                BackendError::transient(format!(
                    "cannot write the files of the component '{}': {error}",
                    component.manifest().component
                ))
            })
        })
    }

    fn write(&self, component: &ComponentCopy) -> io::Result<()> {
        let dir = self.path(component.digest());
        if dir.is_dir() {
            return Ok(());
        }
        // Complete before it gets its name: what exists is never half a copy.
        let staging = dir.with_extension("staging");
        remove_any(&staging).map_err(io::Error::other)?;
        let write = |path: &str, bytes: &[u8], executable| {
            write_private(&staging.join(path), bytes, executable).map_err(io::Error::other)
        };
        create_private_dir(&staging.join(FILES_DIR)).map_err(io::Error::other)?;
        write(
            MANIFEST_FILE,
            &serde_json::to_vec_pretty(component.manifest())?,
            false,
        )?;
        if let Some(script) = component.script() {
            write(SCRIPT_FILE, script, false)?;
        }
        for (path, executable, bytes) in component.files() {
            write(&format!("{FILES_DIR}/{path}"), bytes, executable)?;
        }
        fs::rename(&staging, &dir)
    }

    /// Removes every copy that `used` does not have.
    fn remove_others(
        &self,
        _changes: &MutexGuard<'_, ()>,
        used: &HashSet<String>,
    ) -> io::Result<()> {
        let entries = match fs::read_dir(&self.dir) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let kept = entry
                .file_name()
                .to_str()
                .is_some_and(|name| used.contains(name));
            if !kept {
                remove_any(&entry.path()).map_err(io::Error::other)?;
            }
        }
        Ok(())
    }

    /// The mounts of the components of `start` and the arguments that name
    /// them to the runner or to the automation worker.
    pub(super) fn mounts(&self, start: &StartRecord) -> (Vec<Mount>, Vec<String>) {
        let mut args = Vec::new();
        let mounts = start
            .digests()
            .enumerate()
            .map(|(index, digest)| {
                let target = format!("{COMPONENTS_IN_CONTAINER}/{index}");
                args.extend(["--component-start".to_string(), target.clone()]);
                Mount {
                    source: self.path(digest),
                    target: target.into(),
                    read_only: true,
                }
            })
            .collect();
        (mounts, args)
    }

    fn path(&self, digest: &str) -> PathBuf {
        self.dir.join(directory_name(digest))
    }
}

/// The digest without its `sha256:`, which a mount could not name.
fn directory_name(digest: &str) -> &str {
    digest.strip_prefix("sha256:").unwrap_or(digest)
}

impl ContainerRunners {
    /// Creates the missing copies of `active`, then removes each copy that
    /// neither `active` nor a container has.
    pub(in crate::local) fn keep_component_copies(
        &self,
        active: &[ComponentCopy],
    ) -> BackendResult<()> {
        let changes = self.components.lock();
        self.components.create(&changes, active)?;
        let workloads = self
            .store
            .work_records()
            .filter(|record| record.exited.is_none())
            .filter_map(|record| match record.kind {
                WorkloadKind::Container { container } => Some(container.start),
                WorkloadKind::Process { .. } => None,
            });
        let used = workloads
            .chain(self.worker_starts())
            .flat_map(|start| {
                start
                    .digests()
                    .map(|digest| directory_name(digest).to_string())
                    .collect::<Vec<_>>()
            })
            .chain(
                active
                    .iter()
                    .map(|copy| directory_name(copy.digest()).to_string()),
            )
            .collect();
        self.components
            .remove_others(&changes, &used)
            .map_err(|error| io_error("remove the unused files of components", error))
    }
}
