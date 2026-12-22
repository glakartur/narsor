//! The automation worker in the Docker work mode: one container that runs
//! the automations' scripts from the published task image.
//!
//! The worker and `narsor-cli` are the host's, installed next to the
//! controller and mounted read-only, as the runner is for a task. The
//! container reaches the server at the controller's own loopback URL: it
//! uses the host network, like a task's.
//!
//! What it needs is one directory of the controller's state
//! ([`ControllerStatePaths::automation_worker_dir`]), which no task's
//! container can mount:
//!
//! ```text
//! automation-worker/
//!     worker.json         the incarnation and the image of the container
//!     mount/credential    its credential (0600)
//!     mount/secrets/      a copy of the server's secrets directory (0700)
//! ```
//!
//! The copy follows the original while the worker runs, so a changed secret
//! reaches the next script. When to create, replace and remove the worker is
//! the generic controller's ([`narsor_controller_runtime::Controller`]).
//!
//! [`ControllerStatePaths::automation_worker_dir`]: crate::local::paths::ControllerStatePaths::automation_worker_dir

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{MutexGuard, PoisonError};

use narsor_controller_runtime::backend::{
    BackendError, BackendResult, Removal, WorkerInstance, WorkerLaunch, WorkerPhase,
};
use serde::{Deserialize, Serialize};

use super::docker::{ContainerState, Mount, RunRequest};
use super::image::{controller_id, ImageRequest, ImageState, MANAGED_LABEL};
use super::secrets::{create_private_dir, write_atomically};
use super::{
    docker_error, loader_problem, passed_env, unreachable, ContainerMode, ContainerRunners,
    LOG_TAIL,
};
use crate::automation_worker as worker_end;
use crate::local::workload::{io_error, write_credential};

/// The program of the worker, next to the runner on the host.
const WORKER: &str = "narsor-observer-worker";

/// The program the scripts act with, next to the runner on the host.
const CLI: &str = "narsor-cli";

/// Where both are mounted; the worker puts it first on the scripts' `PATH`.
const PROGRAMS_IN_CONTAINER: &str = "/opt/narsor/bin";

/// Where the worker's directory is mounted.
const DIR_IN_CONTAINER: &str = "/run/narsor/automation-worker";

/// The worker's writable HOME, in memory: scripts keep tool logins there.
const HOME_IN_CONTAINER: &str = "/run/narsor/automation-home";

/// The label that tells the worker from the tasks' containers.
const COMPONENT_LABEL: (&str, &str) = ("io.narsor.component", "automation-worker");

/// What `worker.json` holds.
#[derive(Debug, Default, Serialize, Deserialize)]
struct WorkerRecord {
    incarnation: String,
    /// The pinned reference the worker was created from.
    image: String,
}

/// The files of the worker below its directory.
struct WorkerFiles {
    dir: PathBuf,
}

impl WorkerFiles {
    fn record(&self) -> PathBuf {
        self.dir.join("worker.json")
    }

    fn mount(&self) -> PathBuf {
        self.dir.join("mount")
    }

    fn secrets(&self) -> PathBuf {
        self.mount().join("secrets")
    }

    fn read_record(&self) -> Option<WorkerRecord> {
        serde_json::from_slice(&fs::read(self.record()).ok()?).ok()
    }

    fn remove(&self) -> BackendResult<()> {
        match fs::remove_dir_all(&self.dir) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(io_error("remove the automation worker's files", error))
            }
            _ => Ok(()),
        }
    }
}

impl ContainerRunners {
    fn worker_mode(&self) -> BackendResult<&ContainerMode> {
        self.config.container_mode.as_ref().ok_or_else(|| {
            BackendError::rejected("the automation worker needs the docker work mode")
        })
    }

    fn lock_worker(&self) -> MutexGuard<'_, ()> {
        self.worker_changes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn worker_files(&self) -> WorkerFiles {
        WorkerFiles {
            dir: self.config.state.automation_worker_dir(),
        }
    }

    /// The container's name: one per controller, as two controllers can
    /// share a Docker daemon.
    fn worker_name(&self) -> String {
        format!(
            "narsor-automation-worker-{}",
            controller_id(&self.config.state)
        )
    }

    /// The image of the worker this controller created last, which garbage
    /// collection keeps.
    pub(super) fn worker_image(&self) -> Option<String> {
        self.worker_files().read_record().map(|record| record.image)
    }

    pub(in crate::local) fn prepare_worker(&self, image: &str) -> BackendResult<()> {
        let images = &self.worker_mode()?.images;
        match images.prepare(image, ImageRequest::Waiting) {
            ImageState::Ready(_) => Ok(()),
            ImageState::Pending => Err(BackendError::waiting("the task image is being pulled")),
            ImageState::Failed(problem) => {
                // A failed pull is remembered until somebody asks anew.
                images.prepare(image, ImageRequest::Launch);
                Err(BackendError::transient(problem))
            }
        }
    }

    pub(in crate::local) fn observe_worker(&self) -> BackendResult<Option<WorkerInstance>> {
        let files = self.worker_files();
        // The process mode runs no worker, and looks only for one that the
        // Docker mode left.
        if self.config.container_mode.is_none() && !files.dir.exists() {
            return Ok(None);
        }
        let docker = self.docker()?;
        let name = self.worker_name();
        let state = docker
            .inspect_container(&name)
            .map_err(|error| docker_error(&error))?;
        let phase = match state {
            ContainerState::Missing => {
                files.remove()?;
                return Ok(None);
            }
            ContainerState::Unreachable(message) => return Err(unreachable(&message)),
            ContainerState::Starting => WorkerPhase::Starting,
            ContainerState::Running => {
                self.follow_secrets(&files);
                WorkerPhase::Running
            }
            ContainerState::Exited(code) => WorkerPhase::Ended {
                problem: end_of(code, docker.container_logs(&name, LOG_TAIL).ok()),
            },
        };
        // Without a record the container is nobody's, and gets replaced.
        let record = files.read_record().unwrap_or_default();
        Ok(Some(WorkerInstance {
            incarnation: record.incarnation,
            image: record.image,
            phase,
        }))
    }

    pub(in crate::local) fn create_worker(&self, launch: &WorkerLaunch) -> BackendResult<()> {
        let _changes = self.lock_worker();
        let mode = self.worker_mode()?;
        let image = match mode.images.prepare(&launch.image, ImageRequest::Waiting) {
            ImageState::Ready(id) => id,
            ImageState::Pending | ImageState::Failed(_) => {
                return Err(BackendError::transient("the task image is gone again"))
            }
        };
        let files = self.worker_files();
        files.remove()?;
        let written = |error: io::Error| io_error("write the automation worker's files", error);
        for dir in [files.dir.clone(), files.mount()] {
            create_private_dir(&dir).map_err(|error| BackendError::transient(error.to_string()))?;
        }
        write_credential(&files.mount(), &launch.credential).map_err(written)?;
        if let Some(source) = &mode.automation_secrets {
            mirror_secrets(source, &files.secrets()).map_err(|error| {
                BackendError::transient(format!(
                    "cannot copy the automations' secrets of {}: {error}",
                    source.display()
                ))
            })?;
        }
        let record = WorkerRecord {
            incarnation: launch.incarnation.clone(),
            image: launch.image.clone(),
        };
        let text = serde_json::to_vec(&record).map_err(|error| written(error.into()))?;
        fs::write(files.record(), text).map_err(written)?;
        let request = self.worker_request(mode, launch, &files, image);
        self.docker()?
            .run_container(&request)
            .map_err(|error| BackendError::transient(format!("cannot start it: {error}")))?;
        Ok(())
    }

    pub(in crate::local) fn remove_worker(&self) -> BackendResult<Removal> {
        let _changes = self.lock_worker();
        self.docker()?
            .remove_container(&self.worker_name())
            .map_err(|error| docker_error(&error))?;
        self.worker_files().remove()?;
        Ok(Removal::Removed)
    }

    fn worker_request(
        &self,
        mode: &ContainerMode,
        launch: &WorkerLaunch,
        files: &WorkerFiles,
        image: String,
    ) -> RunRequest {
        let program = |name: &str| Mount {
            source: self.config.program.with_file_name(name),
            target: Path::new(PROGRAMS_IN_CONTAINER).join(name),
            read_only: true,
        };
        let mut args = vec![
            "--server".to_string(),
            launch.control_plane_url.clone(),
            "--credential-file".to_string(),
            format!("{DIR_IN_CONTAINER}/credential"),
            "--insecure-same-user".to_string(),
        ];
        if mode.automation_secrets.is_some() {
            args.push("--secrets-dir".to_string());
            args.push(format!("{DIR_IN_CONTAINER}/secrets"));
        }
        let mut env = passed_env(std::env::vars_os(), &self.config.env);
        env.push(("HOME".to_string(), HOME_IN_CONTAINER.to_string()));
        RunRequest {
            name: self.worker_name(),
            image,
            labels: BTreeMap::from([
                (MANAGED_LABEL.to_string(), "true".to_string()),
                (COMPONENT_LABEL.0.to_string(), COMPONENT_LABEL.1.to_string()),
            ]),
            user: mode.user,
            mounts: vec![
                program(WORKER),
                program(CLI),
                Mount {
                    source: files.mount(),
                    target: DIR_IN_CONTAINER.into(),
                    read_only: true,
                },
            ],
            memory_dirs: vec![HOME_IN_CONTAINER.into()],
            env,
            workdir: None,
            program: format!("{PROGRAMS_IN_CONTAINER}/{WORKER}"),
            args,
        }
    }

    /// Brings the running worker's copy of the secrets up to date. A
    /// failure leaves the worker with what it has.
    fn follow_secrets(&self, files: &WorkerFiles) {
        let Some(source) = self
            .config
            .container_mode
            .as_ref()
            .and_then(|mode| mode.automation_secrets.as_ref())
        else {
            return;
        };
        if let Err(error) = mirror_secrets(source, &files.secrets()) {
            tracing::warn!(%error, dir = %source.display(), "local backend: cannot copy the automations' secrets");
        }
    }
}

/// Makes the files of `copy` (0700, each file 0600) those of `source`:
/// changed ones are replaced whole, and one that is gone or cannot be read
/// any more is removed, so a secret the owner took away never stays. A
/// `source` that does not exist has no files.
fn mirror_secrets(source: &Path, copy: &Path) -> io::Result<()> {
    create_private_dir(copy).map_err(io::Error::other)?;
    let entries = match fs::read_dir(source) {
        Ok(entries) => entries.collect::<io::Result<Vec<_>>>()?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let mut names = BTreeSet::new();
    for entry in entries {
        // A hidden entry is no secret: an editor's file, a mount's versions.
        let Some(name) = entry
            .file_name()
            .to_str()
            .filter(|name| !name.starts_with('.'))
            .map(str::to_string)
        else {
            continue;
        };
        if !fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_file()) {
            continue;
        }
        let value = match fs::read(entry.path()) {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(%error, secret = %name, "local backend: cannot read a secret of the automations");
                continue;
            }
        };
        if fs::read(copy.join(&name)).ok().as_ref() != Some(&value) {
            write_atomically(copy, &name, &value).map_err(io::Error::other)?;
        }
        names.insert(name);
    }
    for entry in fs::read_dir(copy)? {
        let entry = entry?;
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| names.contains(name))
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// Why the worker's container ended with `code`, from what it wrote.
fn end_of(code: i32, logs: Option<String>) -> String {
    let logs = logs.unwrap_or_default();
    let program = format!("{PROGRAMS_IN_CONTAINER}/{WORKER}");
    loader_problem(&logs, "automation worker", &program)
        .unwrap_or_else(|| worker_end::end_of("its container", Some(code), Some(&logs)))
}
