//! The local adapter: `narsor-runner` as a child process of the host, or in
//! a Docker container (the Docker work mode), task storage as a local
//! directory (U4).
//!
//! This is how the local machine becomes a backend like any other: the same
//! control-plane runner state, the same controller, the same contract suite.
//! The existing daemon's `/executions` path is untouched — it keeps running
//! the Engine in-process with its own recovery; this adapter is the
//! lifecycle-managed route to the very same Engine, through the portable
//! runner (U3).
//!
//! This module is the task lifecycle every kind of runner shares: storage,
//! workload records, creation, observation, removal and archive. What lives
//! on disk is described in `local::workload`; how a runner runs is the
//! business of `ProcessRunners` (`local::process`) and `ContainerRunners`
//! ([`super::container`]). Runners run in their own
//! process group (or container) and survive the controller, like a Pod
//! survives its controller (R14); removing compute kills the group or
//! removes the container.
//!
//! # Which runner
//!
//! - Creating a working runner follows the *configured* mode: a container
//!   in the Docker work mode ([`LocalBackendConfig::container_mode`]), else
//!   a host process.
//! - Observing and removing a workload follow the kind of its *record*,
//!   never the configured mode: a controller restarted in the other mode
//!   still observes and removes what the previous one left.
//! - The read-only runner (D63) is a host process in both modes.
//!
//! # Waking the controller
//!
//! The controller waits on [`ExecutionBackend::changed`] between steps
//! (R4). The first wait starts what wakes it: a `SIGCHLD` listener for the
//! runners this instance starts, and in the Docker mode a follower of the
//! managed containers' events. Both only wake; the next observation tells
//! what changed.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Once};

use narsor_controller_runtime::backend::{
    ArchiveProgress, BackendError, BackendResult, ExecutionBackend, PreLaunch, Provisioned,
    ReaderStart, Removal, StorageState, TaskObservation, TaskResources, WakeListener, WakeSignal,
    WorkerInstance, WorkerLaunch, WorkerSpec, WorkloadLaunch, WorkloadState,
};
use narsor_controller_runtime::component_start::ComponentCopy;
use narsor_controller_runtime::environment::{
    assemble, ControllerKind, EnvironmentConfig, SecretLocator,
};
use narsor_controller_runtime::LaunchSpecs;
use narsor_model::domain::{ResolvedEnvironment, TaskId, TaskLaunchSpec};
use narsor_protocol::controller::{
    ActiveRuntime, ImageCapability, ImageUser, InstanceId, KeptImages, RemainingResource,
    ResourcePart, RuntimeKey, SecretListing, SecretOp, SecretOutcome, SecretRuntime,
};

use super::container::docker::DockerTransport;
use super::container::secrets::SecretStore;
use super::container::{ContainerMode, ContainerRunners};
use super::docker_check::{DockerCheck, DockerCheckIntervals};
use super::paths::{ControllerStatePaths, ControllerWorkPaths};
use super::process::ProcessRunners;
use super::workload::{io_error, Look, Role, WorkloadKind, WorkloadRecord, WorkloadStore};
use crate::ssh_host_keys::SshHostKeys;

/// Configuration of a [`LocalBackend`].
#[derive(Debug, Clone)]
pub struct LocalBackendConfig {
    /// The controller's state directory: per-task records.
    pub state: ControllerStatePaths,
    /// The controller's work directory: task storages and workloads.
    pub work: ControllerWorkPaths,
    /// The standalone `narsor-runner` executable.
    pub program: PathBuf,
    /// Extra arguments appended to every `narsor-runner` process invocation
    /// (timing knobs, for instance). A container runner gets
    /// [`ContainerMode::runner_args`] instead.
    pub runner_args: Vec<OsString>,
    /// Environment variables set for every runner, on top of the
    /// controller's own environment less its `NARSOR_*` settings; a
    /// container gets them on top of a short allowlist (KTD7).
    pub env: Vec<(OsString, OsString)>,
    /// How containers are observed and removed, in either mode: a container
    /// a Docker-mode controller left behind is still removed by a
    /// process-mode one. `None` leaves such a container unobservable.
    pub docker: Option<Arc<dyn DockerTransport>>,
    /// The Docker work mode: working runners run in containers. `None` runs
    /// them as host processes.
    pub container_mode: Option<ContainerMode>,
    /// What the controller assembles a task's environment with, beside the
    /// answer of the server: its allowed workspace directories, none by
    /// default.
    pub environment: EnvironmentConfig,
    /// How often the Docker work mode checks its daemon in the background
    /// ([`LocalBackend::check_docker`]).
    pub docker_check: DockerCheckIntervals,
    /// The SSH host keys Narsor owns (the Docker mode): the store the
    /// controller records them in before a launch, and gives the containers.
    /// `None` leaves host keys to the user's own SSH setup (the process
    /// mode).
    pub ssh_host_keys: Option<SshHostKeys>,
}

impl LocalBackendConfig {
    /// Runners started from the `narsor-runner` sibling of the current
    /// executable. The server and runner binaries are installed together.
    pub fn new(state: ControllerStatePaths, work: ControllerWorkPaths) -> io::Result<Self> {
        let current_exe = std::env::current_exe()?;
        let runner_name = if cfg!(windows) {
            "narsor-runner.exe"
        } else {
            "narsor-runner"
        };
        let parent = current_exe.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "current executable has no parent")
        })?;
        Ok(Self::with_program(state, work, parent.join(runner_name)))
    }

    /// Runners started from the explicit executable `program`.
    pub fn with_program(
        state: ControllerStatePaths,
        work: ControllerWorkPaths,
        program: impl Into<PathBuf>,
    ) -> Self {
        Self {
            state,
            work,
            program: program.into(),
            runner_args: Vec::new(),
            env: Vec::new(),
            docker: None,
            container_mode: None,
            environment: EnvironmentConfig {
                kind: ControllerKind::Local {
                    workspace_roots: Vec::new(),
                },
                secret_locator: SecretLocator::ByName,
            },
            docker_check: DockerCheckIntervals::default(),
            ssh_host_keys: None,
        }
    }
}

/// The local adapter. Cloning shares the process table.
#[derive(Debug, Clone)]
pub struct LocalBackend {
    pub(super) config: Arc<LocalBackendConfig>,
    pub(super) store: WorkloadStore,
    /// Host-process runners: every reader, and the working runners of the
    /// process mode.
    pub(super) process: ProcessRunners,
    /// Container runners: the working runners of the Docker mode.
    containers: ContainerRunners,
    /// The launch specs a container waiting for its image starts from,
    /// shared with the controller (KTD4).
    launch_specs: LaunchSpecs,
    /// What a runner exit or a container event wakes (R4).
    wake: WakeSignal,
    listener: Arc<WakeListener>,
    /// Starts what wakes it, once, at the first wait.
    following: Arc<Once>,
    /// Whether the Docker daemon of the Docker mode answers, and its last
    /// id read (`docker info`).
    docker_check: DockerCheck,
}

impl LocalBackend {
    /// An adapter over the controller's state and work directories.
    pub fn new(config: LocalBackendConfig) -> Self {
        let config = Arc::new(config);
        let store = WorkloadStore::new(config.state.clone(), config.work.clone());
        let launch_specs = LaunchSpecs::default();
        let wake = WakeSignal::new();
        let docker_check = DockerCheck::new(wake.clone(), config.docker_check);
        Self {
            listener: Arc::new(wake.listen()),
            wake,
            following: Arc::new(Once::new()),
            process: ProcessRunners::new(config.clone(), store.clone()),
            containers: ContainerRunners::new(
                config.clone(),
                store.clone(),
                launch_specs.clone(),
                docker_check.clone(),
            ),
            docker_check,
            launch_specs,
            store,
            config,
        }
    }

    /// The pid of the task's runner while it runs as a host process — what
    /// a test kills to model the host losing the workload.
    pub fn runner_pid(&self, task: &TaskResources) -> Option<u32> {
        self.process.live_pid(task, Role::Work)
    }

    /// The pid of the task's read-only runner while it runs.
    pub fn reader_pid(&self, task: &TaskResources) -> Option<u32> {
        self.process.live_pid(task, Role::Read)
    }

    /// Where the task's storage lives.
    pub fn storage_dir(&self, task: &TaskResources) -> PathBuf {
        self.store.storage_dir(task)
    }

    /// In the Docker mode, checks the daemon now (a blocking call), then
    /// keeps checking it on a thread of its own (see
    /// [`super::docker_check`]). Nothing in the process mode. Run at
    /// controller start, before the first heartbeat.
    pub fn check_docker(&self) {
        if let (Some(_), Some(docker)) = (&self.config.container_mode, &self.config.docker) {
            self.docker_check.start(Arc::clone(docker));
        }
    }

    /// Whether the Docker daemon of the Docker mode answered its last
    /// check; `None` in the process mode and before the first check.
    pub fn docker_answers(&self) -> Option<bool> {
        self.config.container_mode.as_ref()?;
        self.docker_check.state().reading().answers
    }

    /// What task image this controller runs (KTD2): none in the process
    /// mode; in the Docker mode images of its daemon or a registry, built
    /// for the host user it runs containers as. The last daemon id read
    /// counts, also while the daemon does not answer. `None` while no id
    /// was ever read; with `ask` it is read now (a blocking call whose
    /// result the check records), else only what was read before counts.
    pub fn docker_capability(&self, ask: bool) -> Option<ImageCapability> {
        let Some(mode) = &self.config.container_mode else {
            return Some(ImageCapability::None);
        };
        let daemon_id = match self.docker_check.state().reading().daemon_id {
            Some(id) => id,
            None if ask => {
                let docker = self.config.docker.as_ref()?;
                match docker.daemon_id() {
                    Ok(id) => {
                        self.docker_check.answered(Some(id.clone()));
                        id
                    }
                    Err(error) => {
                        tracing::warn!(%error, "local backend: cannot read the Docker daemon's id");
                        self.docker_check.failed();
                        return None;
                    }
                }
            }
            None => return None,
        };
        Some(ImageCapability::Docker {
            daemon_id,
            user: ImageUser {
                uid: mode.user.uid,
                gid: mode.user.gid,
            },
        })
    }

    /// The workload's phase, following the kind of its record.
    fn look(
        &self,
        task: &TaskResources,
        role: Role,
        record: &WorkloadRecord,
    ) -> BackendResult<Look> {
        match &record.kind {
            WorkloadKind::Process { pid, start_ticks } => {
                self.process.look(task, role, record, *pid, *start_ticks)
            }
            WorkloadKind::Container { container } => {
                self.containers.look(task, role, record, container)
            }
        }
    }

    fn observe_workload(
        &self,
        task: &TaskResources,
        role: Role,
    ) -> BackendResult<Option<WorkloadState>> {
        let Some(record) = self.store.read_record(task, role)? else {
            return Ok(None);
        };
        let Look { phase, updated } = self.look(task, role, &record)?;
        let record = match updated {
            Some(mut updated) => {
                updated.resource_generation = record.resource_generation + 1;
                if let Err(error) = self.store.write_record(task, role, &updated) {
                    // A concurrent removal took the workload while what it
                    // learned was being written back: it is gone, not
                    // unobservable.
                    if !self.store.workload_dir(task, role).exists() {
                        return Ok(None);
                    }
                    return Err(error);
                }
                updated
            }
            None => record,
        };
        let problem = record.start_problem();
        Ok(phase.map(|phase| WorkloadState {
            uid: record.uid,
            resource_generation: record.resource_generation,
            incarnation: record.incarnation,
            launch_generation: record.launch_generation,
            phase,
            problem,
            termination: None,
        }))
    }

    fn storage_state(&self, task: &TaskResources) -> StorageState {
        if self.storage_dir(task).is_dir() {
            StorageState::Present
        } else {
            StorageState::Absent
        }
    }

    pub(super) fn create(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
        create_storage: bool,
    ) -> BackendResult<Provisioned> {
        let spec = read_launch_spec(launch)?;
        let storage = self.storage_dir(task);
        let created_storage = !storage.is_dir();
        if created_storage && !create_storage {
            return Err(BackendError::storage_missing(format!(
                "task storage '{}' does not exist",
                storage.display()
            )));
        }
        if !created_storage {
            if let Some(existing) = self.observe_workload(task, Role::Work)? {
                return Ok(Provisioned {
                    workload: existing,
                    created_workload: false,
                    created_storage,
                });
            }
        }
        // Everything the Docker mode can refuse is refused before anything
        // of the task is created; there is no fallback to a host process.
        let container = match &self.config.container_mode {
            Some(mode) => Some((mode, self.containers.preflight(mode, task, &spec)?)),
            None => None,
        };
        if created_storage {
            fs::create_dir_all(&storage)
                .map_err(|error| io_error("create the task storage", error))?;
        }
        let workload = match container {
            Some((mode, image)) => match self.containers.create(mode, task, launch, &image) {
                Ok(workload) => workload,
                Err(error) => {
                    // A refusal leaves no new task storage behind.
                    if created_storage {
                        let _ = fs::remove_dir_all(&storage);
                    }
                    return Err(error);
                }
            },
            None => match self.process.start_working(task, launch, &storage, &spec) {
                Ok(workload) => workload,
                Err(error) => {
                    // A refusal leaves no new task storage behind.
                    if created_storage {
                        let _ = fs::remove_dir_all(&storage);
                    }
                    return Err(error);
                }
            },
        };
        Ok(Provisioned {
            workload,
            created_workload: true,
            created_storage,
        })
    }

    /// Starts the task's read-only runner on its existing storage.
    fn create_reader(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> BackendResult<ReaderStart> {
        read_launch_spec(launch)?;
        let storage = self.storage_dir(task);
        if !storage.is_dir() {
            // A reader never creates storage: there would be nothing to read.
            return Err(BackendError::storage_missing(format!(
                "task storage '{}' does not exist",
                storage.display()
            )));
        }
        if let Some(existing) = self.observe_workload(task, Role::Read)? {
            return Ok(ReaderStart {
                workload: existing,
                created: false,
            });
        }
        // A host process in both modes (D63).
        let workload = self
            .process
            .spawn(task, Role::Read, launch, &storage, None)?;
        Ok(ReaderStart {
            workload,
            created: true,
        })
    }

    pub(super) fn remove_workload(
        &self,
        task: &TaskResources,
        role: Role,
    ) -> BackendResult<Removal> {
        let dir = self.store.workload_dir(task, role);
        let Some(record) = self.store.read_record(task, role)? else {
            // A staging leftover or an empty directory is not a workload.
            let _ = fs::remove_dir_all(dir.with_extension("staging"));
            return Ok(if dir.exists() {
                fs::remove_dir_all(&dir).map_err(|error| io_error("remove the workload", error))?;
                Removal::Removed
            } else {
                Removal::AlreadyAbsent
            });
        };
        let gone = match &record.kind {
            WorkloadKind::Process { pid, start_ticks } => {
                self.process.stop(task, role, &record, *pid, *start_ticks)?
            }
            WorkloadKind::Container { container } => {
                self.containers.remove(container)?;
                true
            }
        };
        if !gone {
            return Ok(Removal::Initiated);
        }
        // The secrets directory of a container goes with the workload.
        fs::remove_dir_all(&dir).map_err(|error| io_error("remove the workload", error))?;
        Ok(Removal::Removed)
    }

    fn archive_task(&self, task: &TaskResources) -> BackendResult<ArchiveProgress> {
        let workload = self.remove_workload(task, Role::Work)?;
        if !workload.is_complete() {
            // Never delete storage under a runner that may still write it.
            return Ok(ArchiveProgress {
                workload,
                storage: Removal::InProgress,
            });
        }
        let dir = self.storage_dir(task);
        let storage = if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|error| io_error("delete the task storage", error))?;
            Removal::Removed
        } else {
            Removal::AlreadyAbsent
        };
        // The per-task record lives as long as the storage (KTD14).
        self.store
            .remove_task_record(task)
            .map_err(|error| io_error("delete the task record", error))?;
        Ok(ArchiveProgress { workload, storage })
    }

    /// Runs `call` on a blocking thread: a workload call may wait for a
    /// killed process or call the `docker` CLI, which must not hold up the
    /// async runtime.
    async fn off_thread<T: Send + 'static>(
        &self,
        call: impl FnOnce(&Self) -> BackendResult<T> + Send + 'static,
    ) -> BackendResult<T> {
        let backend = self.clone();
        tokio::task::spawn_blocking(move || call(&backend))
            .await
            .map_err(|error| {
                BackendError::transient(format!("a local backend call failed: {error}"))
            })?
    }

    /// [`ExecutionBackend::assemble_environment`] on the calling thread: it
    /// asks Docker.
    fn assemble_here(
        &self,
        spec: &TaskLaunchSpec,
        active: &ActiveRuntime,
    ) -> Result<ResolvedEnvironment, String> {
        let capability = self.docker_capability(true).ok_or_else(|| {
            "the docker work mode cannot read the id of its Docker daemon, which tells \
             whether a published local image is in it; check that Docker runs"
                .to_string()
        })?;
        assemble(spec, &self.config.environment, &capability, active)
            .map_err(|problem| problem.to_string())
    }
}

/// Does `op` on the token store `store`.
fn token_store_secret(store: &SecretStore, op: SecretOp) -> SecretOutcome {
    let label = format!(
        "the token store of the local controller ({})",
        store.dir().display()
    );
    let failed = |error: super::container::secrets::SecretError| SecretOutcome::Failed {
        message: error.to_string(),
    };
    let automation = || SecretOutcome::Failed {
        message: "the server keeps the automations' secrets of a local backend; this controller \
                  does not"
            .into(),
    };
    match op {
        SecretOp::Set {
            runtime: SecretRuntime::Runner,
            name,
            value,
        } => match store.set(&name, value.expose()) {
            Ok(()) => SecretOutcome::Stored { store: label },
            Err(error) => failed(error),
        },
        SecretOp::Remove {
            runtime: SecretRuntime::Runner,
            name,
        } => match store.remove(&name) {
            Ok(()) => SecretOutcome::Removed { store: label },
            Err(error) => failed(error),
        },
        SecretOp::List => match store.names() {
            Ok(names) => SecretOutcome::Listed {
                runner: SecretListing {
                    store: label,
                    names,
                    problem: None,
                },
                automation: None,
            },
            Err(error) => failed(error),
        },
        SecretOp::Set {
            runtime: SecretRuntime::Automation,
            ..
        }
        | SecretOp::Remove {
            runtime: SecretRuntime::Automation,
            ..
        } => automation(),
    }
}

/// The launch spec of `launch`, refused when it is malformed.
fn read_launch_spec(launch: &WorkloadLaunch) -> BackendResult<TaskLaunchSpec> {
    serde_json::from_value(launch.launch_spec.clone())
        .map_err(|error| BackendError::rejected(format!("the launch spec is malformed: {error}")))
}

impl ExecutionBackend for LocalBackend {
    /// The tasks' secrets go to the token store, in either work mode. The
    /// server keeps the automations' secrets of a local backend itself and
    /// never sends them here.
    async fn secret(&self, op: SecretOp) -> SecretOutcome {
        let store = SecretStore::of(&self.config.state);
        tokio::task::spawn_blocking(move || token_store_secret(&store, op))
            .await
            .unwrap_or_else(|error| SecretOutcome::Failed {
                message: format!("the token store could not be used: {error}"),
            })
    }

    async fn assemble_environment(
        &self,
        _task_id: &TaskId,
        spec: &TaskLaunchSpec,
        active: &ActiveRuntime,
    ) -> Result<ResolvedEnvironment, String> {
        let (spec, active) = (spec.clone(), active.clone());
        self.off_thread(move |backend| Ok(backend.assemble_here(&spec, &active)))
            .await
            .map_err(|error| error.to_string())?
    }

    fn image_capability(&self) -> Option<ImageCapability> {
        self.docker_capability(false)
    }

    fn docker_answers(&self) -> Option<bool> {
        LocalBackend::docker_answers(self)
    }

    /// Where Narsor owns the SSH host keys: the keys of the task's hosts not
    /// recorded yet, scanned in the background
    /// ([`SshHostKeys::record_missing`]).
    async fn pre_launch(&self, _task_id: &TaskId, spec: &TaskLaunchSpec) -> PreLaunch {
        let Some(keys) = self.config.ssh_host_keys.clone() else {
            return PreLaunch::Proceed;
        };
        let spec = spec.clone();
        tokio::task::spawn_blocking(move || keys.record_missing(&spec))
            .await
            .unwrap_or_else(|error| PreLaunch::Wait {
                detail: format!("the SSH host key scan failed: {error}"),
            })
    }

    fn launch_specs(&self) -> Option<LaunchSpecs> {
        Some(self.launch_specs.clone())
    }

    async fn changed(&self) {
        self.following.call_once(|| {
            self.process.follow_exits(self.wake.clone());
            self.containers.follow_events(self.wake.clone());
        });
        self.listener.woken().await;
    }

    fn resources(&self, task_id: &TaskId, resource_key: &str) -> BackendResult<TaskResources> {
        // A task id is one safe path component; nothing else is accepted.
        let key = TaskId::parse(resource_key)
            .map_err(|error| BackendError::rejected(error.to_string()))?;
        Ok(TaskResources {
            task_id: task_id.clone(),
            resource_key: resource_key.to_string(),
            workload: key.to_string(),
            // Another directory, and another name, than the workload's.
            reader: format!("{key}-reader"),
            storage: key.to_string(),
        })
    }

    async fn observe(&self, task: &TaskResources) -> BackendResult<TaskObservation> {
        let task = task.clone();
        self.off_thread(move |backend| {
            Ok(TaskObservation {
                workload: backend.observe_workload(&task, Role::Work)?,
                storage: backend.storage_state(&task),
            })
        })
        .await
    }

    async fn provision(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> BackendResult<Provisioned> {
        let (task, launch) = (task.clone(), launch.clone());
        self.off_thread(move |backend| backend.create(&task, &launch, true))
            .await
    }

    async fn resume(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> BackendResult<Provisioned> {
        let (task, launch) = (task.clone(), launch.clone());
        self.off_thread(move |backend| backend.create(&task, &launch, false))
            .await
    }

    async fn release_compute(&self, task: &TaskResources) -> BackendResult<Removal> {
        let task = task.clone();
        self.off_thread(move |backend| backend.remove_workload(&task, Role::Work))
            .await
    }

    async fn archive(&self, task: &TaskResources) -> BackendResult<ArchiveProgress> {
        let task = task.clone();
        self.off_thread(move |backend| backend.archive_task(&task))
            .await
    }

    async fn observe_reader(&self, task: &TaskResources) -> BackendResult<Option<WorkloadState>> {
        let task = task.clone();
        self.off_thread(move |backend| backend.observe_workload(&task, Role::Read))
            .await
    }

    async fn start_reader(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> BackendResult<ReaderStart> {
        let (task, launch) = (task.clone(), launch.clone());
        self.off_thread(move |backend| backend.create_reader(&task, &launch))
            .await
    }

    /// The runner's process group (`kill -s KILL`, a form `sh` and `bash`
    /// both accept) while it is still the workload's, or the container
    /// (`docker rm -f`) its record names, each followed by the workload
    /// directory the archive also removes (`rm -rf`); else that directory
    /// alone. The directory goes only after the kill or `docker rm -f`
    /// succeeds (`&&`): it holds the record the controller needs to finish
    /// the removal itself. The storage part is the storage directory alone
    /// (`rm -rf`).
    fn remaining(&self, task: &TaskResources, part: ResourcePart) -> RemainingResource {
        let directory = |dir: PathBuf| {
            let dir = dir.display().to_string();
            let removal = format!("rm -rf {}", super::shell_quoted(&dir));
            (format!("directory {dir}"), removal)
        };
        let (name, removal) = match part {
            ResourcePart::Workload | ResourcePart::Reader => {
                let (role, runner) = match part {
                    ResourcePart::Reader => (Role::Read, "reader"),
                    _ => (Role::Work, "runner"),
                };
                let (dir_name, dir_removal) = directory(self.store.workload_dir(task, role));
                match self.store.read_record(task, role) {
                    Ok(Some(record)) => match &record.kind {
                        // A pid whose group is no longer the workload's may
                        // name another process by now: never signal it.
                        WorkloadKind::Process { pid, start_ticks }
                            if super::process::workload_group_alive(
                                &record,
                                *pid,
                                *start_ticks,
                            ) =>
                        {
                            (
                                format!("{runner} process group {pid} and {dir_name}"),
                                format!("kill -s KILL -- -{pid} && {dir_removal}"),
                            )
                        }
                        WorkloadKind::Process { .. } => (dir_name, dir_removal),
                        WorkloadKind::Container { container } => (
                            format!("container {} and {dir_name}", container.name),
                            format!(
                                "docker rm -f {} && {dir_removal}",
                                super::shell_quoted(&container.name)
                            ),
                        ),
                    },
                    _ => (dir_name, dir_removal),
                }
            }
            ResourcePart::Storage | ResourcePart::Unrecognized => directory(self.storage_dir(task)),
        };
        RemainingResource {
            part,
            name,
            removal: Some(removal),
        }
    }

    async fn stop_reader(&self, task: &TaskResources) -> BackendResult<Removal> {
        let task = task.clone();
        self.off_thread(move |backend| backend.remove_workload(&task, Role::Read))
            .await
    }

    async fn keep_component_copies(&self, active: &[ComponentCopy]) -> BackendResult<()> {
        let active = active.to_vec();
        self.off_thread(move |backend| backend.containers.keep_component_copies(&active))
            .await
    }

    async fn unsent_images(&self) -> BTreeMap<InstanceId, BTreeSet<String>> {
        let read = self.off_thread(|backend| Ok(backend.containers.unsent_images()));
        read.await.unwrap_or_default()
    }

    async fn collect_images(&self, kept: KeptImages) {
        let collected = self.off_thread(move |backend| {
            backend.containers.collect_images(&kept);
            Ok(())
        });
        if let Err(error) = collected.await {
            tracing::warn!(%error, "local backend: cannot collect task images");
        }
    }

    /// In the Docker mode; the process mode runs no task image.
    fn runs_automation_worker(&self) -> bool {
        self.config.container_mode.is_some()
    }

    async fn prepare_automation_worker(
        &self,
        key: &RuntimeKey,
        worker: &WorkerSpec,
    ) -> BackendResult<()> {
        let (key, worker) = (key.clone(), worker.clone());
        self.off_thread(move |backend| backend.containers.prepare_worker(&key, &worker))
            .await
    }

    async fn observe_automation_workers(
        &self,
    ) -> BackendResult<BTreeMap<RuntimeKey, WorkerInstance>> {
        self.off_thread(|backend| backend.containers.observe_workers())
            .await
    }

    async fn create_automation_worker(
        &self,
        key: &RuntimeKey,
        launch: &WorkerLaunch,
    ) -> BackendResult<()> {
        let (key, launch) = (key.clone(), launch.clone());
        self.off_thread(move |backend| backend.containers.create_worker(&key, &launch))
            .await
    }

    async fn remove_automation_worker(&self, key: &RuntimeKey) -> BackendResult<Removal> {
        let key = key.clone();
        self.off_thread(move |backend| backend.containers.remove_worker(&key))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::test_support::Scratch;
    use narsor_protocol::controller::{
        SecretListing, SecretOp, SecretOutcome, SecretRuntime, SecretValue,
    };

    #[tokio::test]
    async fn a_local_controller_stores_removes_and_lists_runner_secrets_in_its_token_store() {
        let scratch = Scratch::new();
        let backend = &scratch.backend;
        let file = backend.config.state.secrets_dir().join("gh");
        let set = SecretOp::Set {
            runtime: SecretRuntime::Runner,
            name: "gh".into(),
            value: SecretValue::new("ghp-value"),
        };
        let remove = || SecretOp::Remove {
            runtime: SecretRuntime::Runner,
            name: "gh".into(),
        };

        let stored = backend.secret(set).await;
        assert_eq!(fs::read_to_string(&file).unwrap(), "ghp-value");
        let listed = backend.secret(SecretOp::List).await;
        let removed = backend.secret(remove()).await;
        let removed_again = backend.secret(remove()).await;

        let store = format!(
            "the token store of the local controller ({})",
            backend.config.state.secrets_dir().display()
        );
        assert_eq!(
            stored,
            SecretOutcome::Stored {
                store: store.clone()
            }
        );
        assert_eq!(
            listed,
            SecretOutcome::Listed {
                runner: SecretListing {
                    store: store.clone(),
                    names: vec!["gh".into()],
                    problem: None,
                },
                automation: None,
            }
        );
        assert!(!file.exists());
        for outcome in [removed, removed_again] {
            assert_eq!(
                outcome,
                SecretOutcome::Removed {
                    store: store.clone()
                }
            );
        }
    }

    #[tokio::test]
    async fn an_automation_operation_is_not_done_by_the_local_controller() {
        let scratch = Scratch::new();

        let outcome = scratch
            .backend
            .secret(SecretOp::Set {
                runtime: SecretRuntime::Automation,
                name: "x".into(),
                value: SecretValue::new("v"),
            })
            .await;

        assert!(
            matches!(outcome, SecretOutcome::Failed { .. }),
            "{outcome:?}"
        );
        assert!(!scratch.backend.config.state.secrets_dir().exists());
    }

    #[test]
    fn removal_commands_fit_the_work_mode() {
        use narsor_protocol::controller::ResourcePart;
        let scratch = Scratch::new();
        let task = scratch.task();
        let record = |kind| WorkloadRecord {
            uid: "uid-1".into(),
            resource_generation: 1,
            incarnation: "task-1-g1".into(),
            launch_generation: 1,
            kind,
            exited: None,
        };
        let removal = |part| {
            let remaining = scratch.backend.remaining(&task, part);
            (remaining.name, remaining.removal.expect("a command"))
        };
        let storage = scratch.backend.storage_dir(&task).display().to_string();
        let workload = scratch.backend.store.workload_dir(&task, Role::Work);
        fs::create_dir_all(&workload).unwrap();
        let workload = workload.display().to_string();
        assert_eq!(
            removal(ResourcePart::Storage),
            (
                format!("directory {storage}"),
                format!("rm -rf '{storage}'")
            )
        );

        // A live pid stands in for a runner that did not go.
        let pid = std::process::id();
        let ticks = super::super::process::process_start_ticks(pid).expect("a start time");
        let container: super::super::workload::ContainerRecord = serde_json::from_value(
            serde_json::json!({"name": "narsor-uid-1", "control_plane": "http://cp"}),
        )
        .unwrap();
        // A child in its own group with the workload's mark stands in for
        // what a dead runner left; it is killed and reaped when the test ends.
        struct Reaped(std::process::Child);
        impl Drop for Reaped {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let member = Reaped({
            use std::os::unix::process::CommandExt;
            std::process::Command::new("sleep")
                .arg("60")
                .process_group(0)
                .env(super::super::workload::WORKLOAD_MARK_ENV, "uid-1")
                .spawn()
                .expect("a group member")
        });
        let leader = member.0.id();
        let leader_ticks =
            super::super::process::process_start_ticks(leader).expect("a start time");
        let cases = [
            (
                "a live runner: its group and its directory",
                WorkloadKind::Process {
                    pid,
                    start_ticks: Some(ticks),
                },
                format!("runner process group {pid} and directory {workload}"),
                format!("kill -s KILL -- -{pid} && rm -rf '{workload}'"),
            ),
            (
                "a dead runner with a marked member left: its group and its directory",
                WorkloadKind::Process {
                    pid: leader,
                    start_ticks: Some(leader_ticks + 1),
                },
                format!("runner process group {leader} and directory {workload}"),
                format!("kill -s KILL -- -{leader} && rm -rf '{workload}'"),
            ),
            (
                "a reused pid: never signalled, only the directory",
                WorkloadKind::Process {
                    pid,
                    start_ticks: Some(ticks + 1),
                },
                format!("directory {workload}"),
                format!("rm -rf '{workload}'"),
            ),
            (
                "a container and its directory",
                WorkloadKind::Container { container },
                format!("container narsor-uid-1 and directory {workload}"),
                format!("docker rm -f 'narsor-uid-1' && rm -rf '{workload}'"),
            ),
        ];
        for (case, kind, name, command) in cases {
            scratch
                .backend
                .store
                .write_record(&task, Role::Work, &record(kind))
                .unwrap();
            assert_eq!(removal(ResourcePart::Workload), (name, command), "{case}");
        }
    }

    #[tokio::test]
    async fn a_reader_needs_storage_and_never_creates_it() {
        let scratch = Scratch::new();
        let task = scratch.task();

        let refused = scratch
            .backend
            .start_reader(&task, &scratch.launch("task-1-reader-g1"))
            .await
            .expect_err("no storage to read");

        assert_eq!(
            refused.kind,
            narsor_controller_runtime::backend::BackendErrorKind::StorageMissing
        );
        assert!(
            !scratch.backend.storage_dir(&task).exists(),
            "nothing created"
        );
        assert!(scratch
            .backend
            .observe_reader(&task)
            .await
            .unwrap()
            .is_none());
        assert!(!scratch
            .backend
            .config
            .work
            .readers_dir()
            .join(&task.reader)
            .exists());
    }

    #[test]
    fn a_reader_has_its_own_name_directory_and_flag() {
        let scratch = Scratch::new();
        let task = scratch.task();
        assert_ne!(task.reader, task.workload);
        let reader_dir = scratch.backend.store.workload_dir(&task, Role::Read);
        assert!(reader_dir.starts_with(scratch.backend.config.work.readers_dir()));
        assert_ne!(
            reader_dir,
            scratch.backend.store.workload_dir(&task, Role::Work)
        );

        let launch = scratch.launch("task-1-reader-g1");
        let storage = scratch.backend.storage_dir(&task);
        let args = |role| {
            let dir = scratch.backend.store.workload_dir(&task, role);
            scratch
                .backend
                .process
                .runner_args(role, &launch, &dir, &storage)
                .unwrap()
        };
        assert!(args(Role::Read).iter().any(|arg| arg == "--read-only"));
        assert!(!args(Role::Work).iter().any(|arg| arg == "--read-only"));
    }
}
