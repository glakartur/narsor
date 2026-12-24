//! The directories of `narsor-controller local`, below the state and work
//! roots it is given (KTD6, KTD7).
//!
//! ```text
//! {state}/narsor-controller-local/    ControllerStatePaths
//!     credential, credential.lock     the controller identity and its lock
//!     controller-id                   the image label of this controller (KTD8)
//!     secrets/                        the token store (Docker mode)
//!     images/                         task image cache entries (Docker mode)
//!     tasks/{storage}.json            per-task records (KTD14)
//!     environments/{task}.json        identities assembled per task (remote)
//!     repository-addresses.json       approved and pending repository
//!                                     addresses (remote, `approve` mode)
//!     automation-worker/              the credential and the secrets copy of
//!                                     the automation worker (Docker mode)
//!     ssh/known_hosts                 the SSH host keys of the tasks'
//!                                     repository hosts (Docker mode, remote)
//! {work}/narsor-controller-local/     ControllerWorkPaths
//!     storage/{storage}/              task storage
//!     workloads/{workload}/           one live workload per task
//!     readers/{reader}/               the task's read-only runner (D63)
//!     components/{digest}/            the files and the `start` script of a
//!                                     component (Docker mode)
//! ```
//!
//! Each type is built from a *root* and appends only this controller's
//! directory name ([`CONTROLLER_DIR`]): whoever starts the controller hands
//! it the roots and never constructs these paths itself.

use std::path::{Path, PathBuf};

/// The controller's own directory below the state root and below the work
/// root.
pub const CONTROLLER_DIR: &str = "narsor-controller-local";

/// `root` made absolute against the current directory, once: container
/// mounts and workdirs need absolute host paths. An absolute root, or one
/// that cannot be made absolute, is kept as it is.
fn absolute(root: &Path) -> PathBuf {
    if root.is_absolute() {
        return root.to_path_buf();
    }
    std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf())
}

/// The controller's state: `{state}/narsor-controller-local/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerStatePaths {
    dir: PathBuf,
}

impl ControllerStatePaths {
    /// The controller's state below the state root `state_root`.
    pub fn new(state_root: impl AsRef<Path>) -> Self {
        Self {
            dir: absolute(state_root.as_ref()).join(CONTROLLER_DIR),
        }
    }

    /// The controller's state directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `credential`: the controller identity, written on enrollment.
    pub fn credential_file(&self) -> PathBuf {
        self.dir.join("credential")
    }

    /// `credential.lock`: held while a controller uses the credential.
    pub fn credential_lock_file(&self) -> PathBuf {
        self.dir.join("credential.lock")
    }

    /// `controller-id`: the [`CONTROLLER_LABEL`] value of the images this
    /// controller builds (KTD8).
    ///
    /// [`CONTROLLER_LABEL`]: super::container::image::CONTROLLER_LABEL
    pub fn controller_id_file(&self) -> PathBuf {
        self.dir.join("controller-id")
    }

    /// `secrets/`: the token store (KTD10).
    pub fn secrets_dir(&self) -> PathBuf {
        self.dir.join("secrets")
    }

    /// `images/`: per sealed image definition hash, the cache entry an older
    /// controller wrote (`<hash>.json`, the image it names) and the time a
    /// task last asked for that image (`<hash>.requested`).
    pub fn images_dir(&self) -> PathBuf {
        self.dir.join("images")
    }

    /// `tasks/`: the per-task records (KTD14).
    pub fn tasks_dir(&self) -> PathBuf {
        self.dir.join("tasks")
    }

    /// `environments/`: per task, the identities of the environments this
    /// controller assembled, kept for a control plane beyond this machine.
    pub fn environments_dir(&self) -> PathBuf {
        self.dir.join("environments")
    }

    /// `automation-worker/`: what the automation worker's container mounts,
    /// and no task's does.
    pub fn automation_worker_dir(&self) -> PathBuf {
        self.dir.join("automation-worker")
    }

    /// `repository-addresses.json`: the repository addresses approved on
    /// this computer and those waiting for an approval (R15).
    pub fn repository_addresses_file(&self) -> PathBuf {
        self.dir.join("repository-addresses.json")
    }
}

impl ControllerStatePaths {
    /// `ssh/known_hosts`: the SSH host keys this controller recorded for
    /// its tasks' repository hosts ([`crate::ssh_host_keys`]).
    pub fn ssh_known_hosts_file(&self) -> PathBuf {
        self.dir.join("ssh").join("known_hosts")
    }
}

/// The controller's work: `{work}/narsor-controller-local/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerWorkPaths {
    dir: PathBuf,
}

impl ControllerWorkPaths {
    /// The controller's work below the work root `work_root`.
    pub fn new(work_root: impl AsRef<Path>) -> Self {
        Self {
            dir: absolute(work_root.as_ref()).join(CONTROLLER_DIR),
        }
    }

    /// The controller's work directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `storage/`: one task storage per task.
    pub fn storage_dir(&self) -> PathBuf {
        self.dir.join("storage")
    }

    /// `workloads/`: one directory per live working runner.
    pub fn workloads_dir(&self) -> PathBuf {
        self.dir.join("workloads")
    }

    /// `readers/`: one directory per live read-only runner.
    pub fn readers_dir(&self) -> PathBuf {
        self.dir.join("readers")
    }

    /// `components/`: the copies of components that containers mount.
    pub fn components_dir(&self) -> PathBuf {
        self.dir.join("components")
    }
}
