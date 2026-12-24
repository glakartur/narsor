//! The automation worker in the Docker work mode: one container that runs
//! the automations' scripts from the published image of
//! `runtime-automation`.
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
//!     worker.json         the incarnation, the image, the identity and the
//!                         host files of the container
//!     mount/credential    its credential (0600)
//!     mount/secrets/      a copy of the server's secrets directory (0700)
//!     mount/home/<index>  a copy of each host file or directory that the
//!                         components put into HOME (0700, files 0600)
//! ```
//!
//! The copies follow the originals while the worker runs, so a changed
//! secret or host file reaches the next script. A bind mount would not: a
//! program that replaces a file leaves the mount with the old one. A host
//! file is copied only when this computer's own `runtime-automation` asks
//! for it ([`check_home_sources`]), checked again before every copy; one
//! that may not or cannot be copied any more is taken away, and the worker
//! reports that it is gone. When to create, replace and remove the worker is
//! the generic controller's ([`narsor_controller_runtime::Controller`]).
//!
//! [`ControllerStatePaths::automation_worker_dir`]: crate::local::paths::ControllerStatePaths::automation_worker_dir

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{MutexGuard, PoisonError};

use narsor_controller_runtime::backend::{
    BackendError, BackendResult, Removal, WorkerInstance, WorkerLaunch, WorkerPhase, WorkerSpec,
};
use narsor_model::domain::PinnedImageComponent;
use narsor_protocol::controller::RuntimeKind;
use narsor_shared::home_files::{mirror_home_source, mirror_secrets, remove_any};
use serde::{Deserialize, Serialize};

use super::docker::{ContainerState, Mount, RunRequest};
use super::image::{controller_id, ImageRequest, ImageState, MANAGED_LABEL};
use super::secrets::create_private_dir;
use super::{
    docker_error, home_source, loader_problem, passed_env, unreachable, ContainerMode,
    ContainerRunners, LOG_TAIL,
};
use crate::automation_worker as worker_end;
use crate::local::backend::check_home_sources;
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
    /// The components whose host files the worker gets.
    #[serde(default)]
    home: Vec<PinnedImageComponent>,
}

/// One host file or directory for the scripts' HOME.
struct HostFiles {
    source: PathBuf,
    /// Where the scripts expect it, below HOME.
    target: String,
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

    /// The copies of the host files, each named by its index.
    fn home(&self) -> PathBuf {
        self.mount().join("home")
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

    pub(in crate::local) fn prepare_worker(&self, worker: &WorkerSpec) -> BackendResult<()> {
        let mode = self.worker_mode()?;
        self.check_programs()?;
        // A controller that the server starts always has the directory.
        if mode.automation_secrets.is_none() && !worker.secrets.is_empty() {
            return Err(BackendError::rejected(
                "runtime-automation has secrets, and this controller does not know their \
                 directory: start `narsor-controller local` with `--automation-secrets-dir \
                 <directory>`",
            ));
        }
        self.host_files(mode, &worker.home)
            .map_err(BackendError::rejected)?;
        let images = &mode.images;
        let image = &worker.image;
        match images.prepare(RuntimeKind::Automation, image, ImageRequest::Waiting) {
            ImageState::Ready(_) => Ok(()),
            ImageState::Pending => Err(BackendError::waiting(
                "the image of runtime-automation is being pulled",
            )),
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

    /// The host files that `components` put into HOME, in order; an error
    /// when this computer does not agree to one of them.
    fn host_files(
        &self,
        mode: &ContainerMode,
        components: &[PinnedImageComponent],
    ) -> Result<Vec<HostFiles>, String> {
        if components.is_empty() {
            return Ok(Vec::new());
        }
        let config = self.config.environment.as_ref().ok_or(
            "runtime-automation copies host files into HOME, and this controller has no \
             catalogue to confirm them with",
        )?;
        check_home_sources(
            components,
            &config.catalog_dir,
            RuntimeKind::Automation,
            self.config.own_environments_only,
        )?;
        let protected = self.protected(mode);
        components
            .iter()
            .flat_map(|component| component.home.iter().map(move |home| (component, home)))
            .map(|(component, home)| {
                Ok(HostFiles {
                    source: home_source(mode, &protected, &component.name, home)?,
                    target: home.to.clone(),
                })
            })
            .collect()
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
                self.follow_secrets(&files);
                self.follow_host_files(&files, &record.home);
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

    pub(in crate::local) fn create_worker(&self, launch: &WorkerLaunch) -> BackendResult<()> {
        let _changes = self.lock_worker();
        let mode = self.worker_mode()?;
        let worker = &launch.worker;
        self.check_programs()?;
        let host_files = self
            .host_files(mode, &worker.home)
            .map_err(BackendError::rejected)?;
        let image = match mode.images.prepare(
            RuntimeKind::Automation,
            &worker.image,
            ImageRequest::Waiting,
        ) {
            ImageState::Ready(id) => id,
            ImageState::Pending | ImageState::Failed(_) => {
                return Err(BackendError::transient(
                    "the image of runtime-automation is gone again",
                ))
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
            let unreadable = mirror_secrets(source, &files.secrets()).map_err(|error| {
                BackendError::transient(format!(
                    "cannot copy the automations' secrets of {}: {error}",
                    source.display()
                ))
            })?;
            warn_unreadable(&unreadable);
        }
        if !host_files.is_empty() {
            create_private_dir(&files.home())
                .map_err(|error| BackendError::transient(error.to_string()))?;
        }
        for (index, host) in host_files.iter().enumerate() {
            mirror_home_source(&host.source, &files.home().join(index.to_string())).map_err(
                |error| {
                    BackendError::rejected(format!(
                        "cannot copy {} for the automations: {error}",
                        host.source.display()
                    ))
                },
            )?;
        }
        let record = WorkerRecord {
            incarnation: launch.incarnation.clone(),
            image: worker.image.clone(),
            identity: worker.identity.clone(),
            home: worker.home.clone(),
        };
        let text = serde_json::to_vec(&record).map_err(|error| written(error.into()))?;
        fs::write(files.record(), text).map_err(written)?;
        let request = self.worker_request(mode, launch, &files, &host_files, image);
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
        host_files: &[HostFiles],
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
        for (index, host) in host_files.iter().enumerate() {
            args.push("--home-source".to_string());
            args.push(format!("{DIR_IN_CONTAINER}/home/{index}={}", host.target));
        }
        let program = |name: &str| Mount {
            source: self.config.program.with_file_name(name),
            target: Path::new(PROGRAMS_IN_CONTAINER).join(name),
            read_only: true,
        };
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
        match mirror_secrets(source, &files.secrets()) {
            Ok(unreadable) => warn_unreadable(&unreadable),
            Err(error) => {
                tracing::warn!(%error, dir = %source.display(), "local backend: cannot copy the automations' secrets");
            }
        }
    }

    /// Brings the running worker's copies of the host files of `components`
    /// up to date. One that may not or cannot be copied is taken away: the
    /// worker then runs no script and says so.
    fn follow_host_files(&self, files: &WorkerFiles, components: &[PinnedImageComponent]) {
        let Some(mode) = self.config.container_mode.as_ref() else {
            return;
        };
        for (index, home) in components.iter().flat_map(split_home).enumerate() {
            let copy = files.home().join(index.to_string());
            let copied = self
                .host_files(mode, std::slice::from_ref(&home))
                .and_then(|hosts| {
                    hosts.iter().try_for_each(|host| {
                        mirror_home_source(&host.source, &copy).map_err(|error| error.to_string())
                    })
                });
            let Err(problem) = copied else {
                continue;
            };
            // Said once, when the copy goes away, not at every look.
            if fs::symlink_metadata(&copy).is_err() {
                continue;
            }
            tracing::warn!(%problem, "local backend: cannot copy a host file for the automations");
            if let Err(error) = remove_any(&copy) {
                tracing::warn!(%error, "local backend: cannot remove a copied host file");
            }
        }
    }
}

/// `component` once per host file, so that one of them can fail alone.
fn split_home(component: &PinnedImageComponent) -> impl Iterator<Item = PinnedImageComponent> + '_ {
    component.home.iter().map(|home| PinnedImageComponent {
        home: vec![home.clone()],
        ..component.clone()
    })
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
