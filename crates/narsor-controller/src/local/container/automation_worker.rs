//! The automation workers in the Docker work mode: one container for each
//! automation runtime with a published image — the owner's
//! `runtime-automation` and the automation runtime of each catalog set that
//! brings one — that runs the scripts of that runtime's automations.
//!
//! The worker and `narsor-cli` are the host's, installed next to the
//! controller and mounted read-only, as the runner is for a task. The
//! container reaches the server at the controller's own loopback URL: it
//! uses the host network, like a task's.
//!
//! What a worker needs is one directory of the controller's state
//! ([`ControllerStatePaths::automation_worker_dir`] for the owner's worker,
//! [`ControllerStatePaths::set_automation_worker_dir`] for a set's), which no
//! task's container can mount:
//!
//! ```text
//! automation-worker/      automation-worker-set-<prefix>/ for a set's
//!     worker.json         the incarnation, the image, the identity, the
//!                         secrets it may see and the components of the
//!                         container
//!     mount/credential    its credential (0600)
//!     mount/secrets/      a copy of the server's secrets directory (0700):
//!                         of the secrets its scripts may read only
//! ```
//!
//! The copy of the secrets follows the originals while the worker runs, so a
//! changed secret reaches the next script. A bind mount would not: a program
//! that replaces a file leaves the mount with the old one. Scripts run as
//! the worker's user, so a worker that got every secret would give a set's
//! script the owner's. The files and `start` scripts of the components are
//! mounted beside it, like in a task's container
//! ([`super::component_copies`]). When to create, replace and remove the
//! workers is the generic controller's
//! ([`narsor_controller_runtime::Controller`]).
//!
//! [`ControllerStatePaths::automation_worker_dir`]: crate::local::paths::ControllerStatePaths::automation_worker_dir
//! [`ControllerStatePaths::set_automation_worker_dir`]: crate::local::paths::ControllerStatePaths::set_automation_worker_dir

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{MutexGuard, PoisonError};

use narsor_controller_runtime::backend::{
    BackendError, BackendResult, Removal, WorkerInstance, WorkerLaunch, WorkerPhase, WorkerSpec,
};
use narsor_protocol::controller::{RuntimeKey, RuntimeKind};
use narsor_protocol::identifier::set_prefix_problem;
use narsor_shared::home_files::{mirror_listed_secrets, mirror_secrets};
use serde::{Deserialize, Serialize};

use super::docker::{ContainerState, Mount, RunRequest};
use super::image::{controller_id, ImageRequest, ImageState, MANAGED_LABEL};
use super::secrets::create_private_dir;
use super::{
    docker_error, loader_problem, passed_env, unreachable, ContainerMode, ContainerRunners,
    StartRecord, LOG_TAIL,
};
use crate::automation_worker as worker_end;
use crate::local::paths::SET_AUTOMATION_WORKER_DIR_START;
use crate::local::workload::{io_error, write_credential};

/// The program of the worker, next to the runner on the host.
const WORKER: &str = "narsor-observer-worker";

/// The program scripts talk to Narsor with, next to the worker.
const CLI: &str = "narsor-cli";

/// Where it is mounted.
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
    /// [`WorkerSpec::identity`]; empty from an older controller.
    #[serde(default)]
    identity: String,
    /// [`WorkerSpec::visible_secrets`]; `None`, also from an older
    /// controller, for every secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    visible_secrets: Option<BTreeSet<String>>,
    #[serde(default)]
    start: StartRecord,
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

    /// The files of the worker of the automation runtime `key`.
    fn worker_files(&self, key: &RuntimeKey) -> WorkerFiles {
        let state = &self.config.state;
        WorkerFiles {
            dir: match key.set() {
                None => state.automation_worker_dir(),
                Some(prefix) => state.set_automation_worker_dir(prefix),
            },
        }
    }

    /// The container's name of the worker of `key`: one per controller, as
    /// two controllers can share a Docker daemon, with the set of a set's
    /// worker.
    fn worker_name(&self, key: &RuntimeKey) -> String {
        let name = format!(
            "narsor-automation-worker-{}",
            controller_id(&self.config.state)
        );
        match key.set() {
            None => name,
            Some(prefix) => format!("{name}-set-{prefix}-w"),
        }
    }

    /// The runtimes whose worker this controller may have created: the
    /// owner's, and each set with a directory of a worker.
    fn worker_runtimes(&self) -> Vec<RuntimeKey> {
        let mut keys = vec![RuntimeKey::owner(RuntimeKind::Automation)];
        let entries = fs::read_dir(self.config.state.dir()).into_iter().flatten();
        let mut sets: Vec<String> = entries
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter_map(|name| {
                let prefix = name.strip_prefix(SET_AUTOMATION_WORKER_DIR_START)?;
                set_prefix_problem(prefix)
                    .is_none()
                    .then(|| prefix.to_string())
            })
            .collect();
        sets.sort();
        keys.extend(
            sets.into_iter()
                .map(|prefix| RuntimeKey::of_set(prefix, RuntimeKind::Automation)),
        );
        keys
    }

    /// The records of the workers this controller created last.
    fn worker_records(&self) -> impl Iterator<Item = WorkerRecord> {
        let files: Vec<WorkerFiles> = self
            .worker_runtimes()
            .iter()
            .map(|key| self.worker_files(key))
            .collect();
        files.into_iter().filter_map(|files| files.read_record())
    }

    /// The images of the workers this controller created last, which
    /// garbage collection keeps.
    pub(super) fn worker_images(&self) -> impl Iterator<Item = String> {
        self.worker_records().map(|record| record.image)
    }

    /// The components of the workers this controller created last, whose
    /// files they mount.
    pub(super) fn worker_starts(&self) -> impl Iterator<Item = StartRecord> {
        self.worker_records().map(|record| record.start)
    }

    pub(in crate::local) fn prepare_worker(
        &self,
        key: &RuntimeKey,
        worker: &WorkerSpec,
    ) -> BackendResult<()> {
        let mode = self.worker_mode()?;
        self.check_programs()?;
        // A controller that the server starts always has the directory.
        if mode.automation_secrets.is_none() && !worker.secrets.is_empty() {
            return Err(BackendError::rejected(format!(
                "{key} has secrets, and this controller does not know their directory: start \
                 `narsor-controller local` with `--automation-secrets-dir <directory>`"
            )));
        }
        let images = &mode.images;
        let image = &worker.image;
        match images.prepare(RuntimeKind::Automation, image, ImageRequest::Waiting) {
            ImageState::Ready(_) => Ok(()),
            ImageState::Pending => Err(BackendError::waiting(format!(
                "the image of {key} is being pulled"
            ))),
            ImageState::Failed(problem) => {
                // A failed pull is remembered until somebody asks anew.
                images.prepare(RuntimeKind::Automation, image, ImageRequest::Launch);
                Err(BackendError::transient(problem))
            }
        }
    }

    /// Refuses to start without a program the container gets from the host:
    /// Docker would put an empty directory in the place of a missing file.
    fn check_programs(&self) -> BackendResult<()> {
        for name in [WORKER, CLI] {
            let program = self.config.program.with_file_name(name);
            if !program.is_file() {
                return Err(BackendError::rejected(format!(
                    "the automation worker needs {}, which does not exist: install {name} of this \
                     version next to narsor-controller (dist/install.sh does)",
                    program.display()
                )));
            }
        }
        Ok(())
    }

    /// Every worker of this controller, by its runtime.
    pub(in crate::local) fn observe_workers(
        &self,
    ) -> BackendResult<BTreeMap<RuntimeKey, WorkerInstance>> {
        let mut workers = BTreeMap::new();
        for key in self.worker_runtimes() {
            if let Some(worker) = self.observe_worker(&key)? {
                workers.insert(key, worker);
            }
        }
        Ok(workers)
    }

    fn observe_worker(&self, key: &RuntimeKey) -> BackendResult<Option<WorkerInstance>> {
        let files = self.worker_files(key);
        // The process mode runs no worker, and looks only for one that the
        // Docker mode left.
        if self.config.container_mode.is_none() && !files.dir.exists() {
            return Ok(None);
        }
        let docker = self.docker()?;
        let name = self.worker_name(key);
        let state = docker
            .inspect_container(&name)
            .map_err(|error| docker_error(&error))?;
        // Without a record the container is nobody's, and gets replaced.
        let record = files.read_record().unwrap_or_default();
        let phase = match state {
            ContainerState::Missing => {
                files.remove()?;
                return Ok(None);
            }
            ContainerState::Unreachable(message) => return Err(unreachable(&message)),
            ContainerState::Starting => WorkerPhase::Starting,
            ContainerState::Running => {
                self.follow_secrets(&files, record.visible_secrets.as_ref());
                WorkerPhase::Running
            }
            ContainerState::Exited(code) => WorkerPhase::Ended {
                problem: end_of(code, docker.container_logs(&name, LOG_TAIL).ok()),
            },
        };
        Ok(Some(WorkerInstance {
            incarnation: record.incarnation,
            image: record.image,
            identity: record.identity,
            phase,
        }))
    }

    pub(in crate::local) fn create_worker(
        &self,
        key: &RuntimeKey,
        launch: &WorkerLaunch,
    ) -> BackendResult<()> {
        let _changes = self.lock_worker();
        let mode = self.worker_mode()?;
        let worker = &launch.worker;
        self.check_programs()?;
        let image = match mode.images.prepare(
            RuntimeKind::Automation,
            &worker.image,
            ImageRequest::Waiting,
        ) {
            ImageState::Ready(id) => id,
            ImageState::Pending | ImageState::Failed(_) => {
                return Err(BackendError::transient(format!(
                    "the image of {key} is gone again"
                )))
            }
        };
        let files = self.worker_files(key);
        files.remove()?;
        let written = |error: io::Error| io_error("write the automation worker's files", error);
        for dir in [files.dir.clone(), files.mount()] {
            create_private_dir(&dir).map_err(|error| BackendError::transient(error.to_string()))?;
        }
        write_credential(&files.mount(), &launch.credential).map_err(written)?;
        if let Some(source) = &mode.automation_secrets {
            let visible = worker.visible_secrets.as_ref();
            let unreadable = copy_secrets(source, &files, visible).map_err(|error| {
                BackendError::transient(format!(
                    "cannot copy the automations' secrets of {}: {error}",
                    source.display()
                ))
            })?;
            warn_unreadable(&unreadable);
        }
        let record = WorkerRecord {
            incarnation: launch.incarnation.clone(),
            image: worker.image.clone(),
            identity: worker.identity.clone(),
            visible_secrets: worker.visible_secrets.clone(),
            start: StartRecord::new(worker.version.as_ref(), &launch.components),
        };
        let text = serde_json::to_vec(&record).map_err(|error| written(error.into()))?;
        {
            let changes = self.components.lock();
            self.components.create(&changes, &launch.components)?;
            fs::write(files.record(), text).map_err(written)?;
        }
        let request = self.worker_request(key, mode, launch, &files, &record.start, image);
        self.docker()?
            .run_container(&request)
            .map_err(|error| BackendError::transient(format!("cannot start it: {error}")))?;
        Ok(())
    }

    pub(in crate::local) fn remove_worker(&self, key: &RuntimeKey) -> BackendResult<Removal> {
        let _changes = self.lock_worker();
        self.docker()?
            .remove_container(&self.worker_name(key))
            .map_err(|error| docker_error(&error))?;
        self.worker_files(key).remove()?;
        Ok(Removal::Removed)
    }

    fn worker_request(
        &self,
        key: &RuntimeKey,
        mode: &ContainerMode,
        launch: &WorkerLaunch,
        files: &WorkerFiles,
        start: &StartRecord,
        image: String,
    ) -> RunRequest {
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
        for secret in &launch.worker.secrets {
            args.push("--deliver-secret".to_string());
            args.push(secret.to_string());
        }
        let (components, component_args) = self.components.mounts(start);
        args.extend(component_args);
        let program = |name: &str| Mount {
            source: self.config.program.with_file_name(name),
            target: Path::new(PROGRAMS_IN_CONTAINER).join(name),
            read_only: true,
        };
        let mut env = passed_env(std::env::vars_os(), &self.config.env);
        env.push(("HOME".to_string(), HOME_IN_CONTAINER.to_string()));
        let mut mounts = vec![
            program(WORKER),
            program(CLI),
            Mount {
                source: files.mount(),
                target: DIR_IN_CONTAINER.into(),
                read_only: true,
            },
        ];
        mounts.extend(components);
        RunRequest {
            name: self.worker_name(key),
            image,
            labels: BTreeMap::from([
                (MANAGED_LABEL.to_string(), "true".to_string()),
                (COMPONENT_LABEL.0.to_string(), COMPONENT_LABEL.1.to_string()),
            ]),
            user: mode.user,
            mounts,
            memory_dirs: vec![HOME_IN_CONTAINER.into()],
            env,
            workdir: None,
            program: format!("{PROGRAMS_IN_CONTAINER}/{WORKER}"),
            args,
        }
    }

    /// Brings the running worker's copy of the secrets it may see
    /// (`visible`) up to date. A failure leaves the worker with what it has.
    fn follow_secrets(&self, files: &WorkerFiles, visible: Option<&BTreeSet<String>>) {
        let Some(source) = self
            .config
            .container_mode
            .as_ref()
            .and_then(|mode| mode.automation_secrets.as_ref())
        else {
            return;
        };
        match copy_secrets(source, files, visible) {
            Ok(unreadable) => warn_unreadable(&unreadable),
            Err(error) => {
                tracing::warn!(%error, dir = %source.display(), "local backend: cannot copy the automations' secrets");
            }
        }
    }
}

/// Makes the copy of the secrets of the worker of `files` those of
/// `source` that it may see: `visible`, or all of them for `None`.
fn copy_secrets(
    source: &Path,
    files: &WorkerFiles,
    visible: Option<&BTreeSet<String>>,
) -> Result<Vec<(String, io::Error)>, narsor_shared::home_files::FileError> {
    match visible {
        Some(names) => mirror_listed_secrets(source, &files.secrets(), names),
        None => mirror_secrets(source, &files.secrets()),
    }
}

fn warn_unreadable(secrets: &[(String, io::Error)]) {
    for (secret, error) in secrets {
        tracing::warn!(%error, %secret, "local backend: cannot read a secret of the automations");
    }
}

/// Why the worker's container ended with `code`, from what it wrote.
fn end_of(code: i32, logs: Option<String>) -> String {
    let logs = logs.unwrap_or_default();
    let program = format!("{PROGRAMS_IN_CONTAINER}/{WORKER}");
    loader_problem(&logs, "automation worker", &program)
        .unwrap_or_else(|| worker_end::end_of("its container", Some(code), Some(&logs)))
}
