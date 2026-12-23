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
use narsor_controller_runtime::environment::{assemble, EnvironmentConfig};
use narsor_controller_runtime::LaunchSpecs;
use narsor_model::domain::runtime_catalog::load_home_sources;
use narsor_model::domain::{PinnedImageComponent, ResolvedEnvironment, TaskId, TaskLaunchSpec};
use narsor_protocol::controller::{ImageCapability, ImageUser, RuntimeKind, TaskImageRecord};

use super::container::docker::DockerTransport;
use super::container::secrets::SecretStore;
use super::container::{ContainerMode, ContainerRunners};
use super::docker_check::{DockerCheck, DockerCheckIntervals};
use super::paths::{ControllerStatePaths, ControllerWorkPaths};
use super::process::ProcessRunners;
use super::workload::{io_error, Look, Role, WorkloadKind, WorkloadRecord, WorkloadStore};
use crate::ssh_host_keys::SshHostKeys;

/// A check of every launch spec before anything of its task is created:
/// `Err` refuses the task with that problem. What a controller serving a
/// control plane it does not trust sets (R17).
///
/// It may also carry the repository address rule, which can make a launch
/// wait rather than fail ([`PreLaunch`]): the backend's
/// [`ExecutionBackend::pre_launch`] applies it before the runner credential
/// is issued, and the creation of a working runner applies it again.
#[derive(Clone)]
pub struct LaunchCheck {
    check: Arc<LaunchCheckFn>,
    addresses: Option<Arc<AddressCheckFn>>,
}

/// The function of a [`LaunchCheck`].
type LaunchCheckFn = dyn Fn(&TaskLaunchSpec) -> Result<(), String> + Send + Sync;

/// The repository address rule of a [`LaunchCheck`].
type AddressCheckFn = dyn Fn(&TaskLaunchSpec) -> PreLaunch + Send + Sync;

impl LaunchCheck {
    /// A check running `check`.
    pub fn new(
        check: impl Fn(&TaskLaunchSpec) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            check: Arc::new(check),
            addresses: None,
        }
    }

    /// The same check, with `addresses` deciding whether a working runner
    /// may clone the spec's repositories.
    pub fn with_addresses(
        mut self,
        addresses: impl Fn(&TaskLaunchSpec) -> PreLaunch + Send + Sync + 'static,
    ) -> Self {
        self.addresses = Some(Arc::new(addresses));
        self
    }

    /// The address rule's decision; [`PreLaunch::Proceed`] without one.
    fn addresses(&self, spec: &TaskLaunchSpec) -> PreLaunch {
        self.addresses
            .as_ref()
            .map_or(PreLaunch::Proceed, |addresses| addresses(spec))
    }
}

impl std::fmt::Debug for LaunchCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LaunchCheck")
    }
}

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
    /// Run on every launch spec before its task's storage or workload is
    /// created; none by default.
    pub launch_check: Option<LaunchCheck>,
    /// Whether runners inherit none of the user's credential variables
    /// ([`is_user_credential`](super::process::is_user_credential)):
    /// harness logins, Git and forge credentials. Set for a control plane
    /// beyond this machine with a private HOME (R17).
    pub withhold_user_credentials: bool,
    /// How containers are observed and removed, in either mode: a container
    /// a Docker-mode controller left behind is still removed by a
    /// process-mode one. `None` leaves such a container unobservable.
    pub docker: Option<Arc<dyn DockerTransport>>,
    /// The Docker work mode: working runners run in containers. `None` runs
    /// them as host processes.
    pub container_mode: Option<ContainerMode>,
    /// What the controller assembles a task's environment from: its
    /// catalogue and its allowed workspace directories. `None` refuses every
    /// task whose environment the controller assembles.
    pub environment: Option<EnvironmentConfig>,
    /// With a control plane beyond this machine: the token store every
    /// secret an assembled environment declares must be in, so a task never
    /// names a credential this controller does not hold (R17).
    pub stored_secrets_only: Option<SecretStore>,
    /// With a control plane beyond this machine: a pinned environment is
    /// used only when this controller assembled it for the task itself, so
    /// the server cannot hand it one of its own. Every identity assembled
    /// is recorded in the state directory, and survives a restart.
    pub own_environments_only: bool,
    /// How often the Docker work mode checks its daemon in the background
    /// ([`LocalBackend::check_docker`]).
    pub docker_check: DockerCheckIntervals,
    /// Where Narsor owns the SSH host keys of a working runner's clone (the
    /// Docker mode, and a control plane beyond this machine): the store the
    /// controller records them in before a launch, and gives the runner.
    /// `None` leaves host keys to the user's own SSH setup (a trusted
    /// process-mode task).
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
            launch_check: None,
            withhold_user_credentials: false,
            docker: None,
            container_mode: None,
            environment: None,
            stored_secrets_only: None,
            own_environments_only: false,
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

    /// Removes the task images no root keeps (KTD12); nothing outside the
    /// Docker mode. Run at controller start; a failure is only logged.
    pub fn collect_image_garbage(&self) {
        self.containers.collect_image_garbage();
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
        Ok(phase.map(|phase| WorkloadState {
            uid: record.uid,
            resource_generation: record.resource_generation,
            incarnation: record.incarnation,
            launch_generation: record.launch_generation,
            phase,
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
        let spec = self.checked_spec(launch, Role::Work)?;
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
        self.checked_spec(launch, Role::Read)?;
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

    /// The launch spec, refused when it is malformed or fails the
    /// configured [`LaunchCheck`].
    ///
    /// For a working runner the address rule applies again, behind
    /// [`ExecutionBackend::pre_launch`]: an address not approved (an
    /// approval withdrawn in between) makes the launch wait
    /// ([`BackendError::waiting`]), never fail the task. A reader clones
    /// nothing, so the rule does not hold it back.
    fn checked_spec(&self, launch: &WorkloadLaunch, role: Role) -> BackendResult<TaskLaunchSpec> {
        let spec = serde_json::from_value::<TaskLaunchSpec>(launch.launch_spec.clone()).map_err(
            |error| BackendError::rejected(format!("the launch spec is malformed: {error}")),
        )?;
        if let Some(launch_check) = &self.config.launch_check {
            (launch_check.check)(&spec).map_err(BackendError::rejected)?;
            if role == Role::Work {
                match launch_check.addresses(&spec) {
                    PreLaunch::Proceed => {}
                    PreLaunch::Wait { detail } => return Err(BackendError::waiting(detail)),
                    PreLaunch::Refuse { reason } => return Err(BackendError::rejected(reason)),
                }
            }
        }
        Ok(spec)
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
        self.store
            .remove_pinned_environment(&task.task_id)
            .map_err(|error| io_error("delete the task's environment record", error))?;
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
    /// reads the catalogue and the token store.
    fn assemble_here(
        &self,
        spec: &TaskLaunchSpec,
        task_image: Option<&TaskImageRecord>,
    ) -> Result<ResolvedEnvironment, String> {
        let config = self.config.environment.as_ref().ok_or_else(|| {
            format!(
                "this local controller has no catalogue to assemble the task's environment \
                 from; set {}",
                narsor_shared::config::SettingKey::LocalControllerCatalog
            )
        })?;
        let capability = self.docker_capability(true).ok_or_else(|| {
            "the docker work mode cannot read the id of its Docker daemon, which tells \
             whether a published local image is in it; check that Docker runs"
                .to_string()
        })?;
        let environment = assemble(spec, config, &capability, task_image)
            .map_err(|problem| problem.to_string())?;
        check_home_sources(
            &environment.image_components,
            &config.catalog_dir,
            RuntimeKind::Runner,
            self.config.own_environments_only,
        )?;
        if let Some(store) = &self.config.stored_secrets_only {
            for secret in &environment.secrets {
                let stored = store
                    .contains(&secret.name)
                    .map_err(|error| format!("secret '{}': {error}", secret.name))?;
                if !stored {
                    return Err(format!(
                        "secret '{}' is not in this controller's token store; a control plane \
                         beyond this machine gets only the secrets stored here. Store it with \
                         `narsor-cli secret set {} --runtime runner`",
                        secret.name, secret.name
                    ));
                }
            }
        }
        // The checks of every launch run on the spec as it will start. The
        // address rule is not one of them: it decided before the assembly
        // (`pre_launch`) and decides again at creation.
        if let Some(launch_check) = &self.config.launch_check {
            (launch_check.check)(&spec.clone().with_environment(environment.clone()))?;
        }
        Ok(environment)
    }
}

/// Refuses host files the published record of `runtime` asks to copy into
/// HOME, of a task or of the automations' scripts, unless this controller's
/// own definition asks for them: the record comes from the server, and a
/// `home` source is a path on this computer. Each `home` entry of a
/// component must be one of the same component in `runtime` in the catalogue
/// at `catalog_dir`, the definition the one-shot build of this computer
/// reads. A problem of another component refuses nothing. With a control
/// plane beyond this machine (`remote`) no `home` source is accepted at all.
pub(super) fn check_home_sources(
    components: &[PinnedImageComponent],
    catalog_dir: &std::path::Path,
    runtime: RuntimeKind,
    remote: bool,
) -> Result<(), String> {
    let name = runtime.definition_name();
    let Some(first) = components
        .iter()
        .find(|component| !component.home.is_empty())
    else {
        return Ok(());
    };
    if remote {
        return Err(format!(
            "the published {name} copies host files into HOME (component '{}'), which a \
             control plane beyond this machine may not ask for",
            first.name
        ));
    }
    let names = components
        .iter()
        .filter(|component| !component.home.is_empty())
        .map(|component| component.name.as_str())
        .collect();
    let local = load_home_sources(catalog_dir, runtime, &names).map_err(|error| {
        format!(
            "the published {name} copies host files into HOME (component '{}'), and this \
             computer's own definition cannot confirm it: {error}",
            first.name
        )
    })?;
    let next = match runtime {
        RuntimeKind::Runner => {
            "publish an image built from it, then run `narsor-cli task refresh-env`"
        }
        RuntimeKind::Automation => {
            "publish an image built from it with `narsor-cli image build --runtime automation`"
        }
    };
    for component in components {
        let own = local.get(&component.name);
        let unknown = component
            .home
            .iter()
            .find(|home| !own.is_some_and(|own| own.contains(home)));
        if let Some(home) = unknown {
            return Err(format!(
                "the published {name} copies '{}' into HOME for component '{}', which \
                 this computer's {name} in {} does not ask for: {next}",
                home.from,
                component.name,
                catalog_dir.display()
            ));
        }
    }
    Ok(())
}

impl ExecutionBackend for LocalBackend {
    async fn assemble_environment(
        &self,
        _task_id: &TaskId,
        spec: &TaskLaunchSpec,
        task_image: Option<&TaskImageRecord>,
    ) -> Result<ResolvedEnvironment, String> {
        let spec = spec.clone();
        let task_image = task_image.cloned();
        self.off_thread(move |backend| Ok(backend.assemble_here(&spec, task_image.as_ref())))
            .await
            .map_err(|error| error.to_string())?
    }

    fn image_capability(&self) -> Option<ImageCapability> {
        self.docker_capability(false)
    }

    fn docker_answers(&self) -> Option<bool> {
        LocalBackend::docker_answers(self)
    }

    /// With a control plane beyond this machine, records `identity` as the
    /// task's one pinned environment before it is reported.
    fn environment_pinned(&self, task_id: &TaskId, identity: &str) -> Result<(), String> {
        if !self.config.own_environments_only {
            return Ok(());
        }
        self.store
            .record_pinned_environment(task_id, identity)
            .map_err(|error| format!("the pinned environment cannot be recorded: {error}"))
    }

    /// With a control plane beyond this machine, only the environment this
    /// controller last pinned for the task: neither one it never assembled
    /// nor an earlier one it superseded.
    ///
    /// A spec the server assembled before Phase B keeps its stored
    /// environment as planned: like before Phase B, only the untrusted-server
    /// checks of every launch ([`LaunchCheck`]) apply to it.
    fn check_pinned_environment(
        &self,
        task_id: &TaskId,
        spec: &TaskLaunchSpec,
    ) -> Result<(), String> {
        if !self.config.own_environments_only {
            return Ok(());
        }
        let pinned = self.store.pinned_environment(task_id).map_err(|error| {
            format!("the record of the pinned environment cannot be read: {error}")
        })?;
        // R25: old-spec compatibility — remove when every task created before
        // Phase B is archived or refreshed; see
        // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
        // A task this controller already pinned an environment for is no
        // longer an old one: an old-shape spec for it is a downgrade.
        if !spec.is_controller_environment() {
            return match pinned {
                None => Ok(()),
                Some(_) => Err(format!(
                    "the control plane served task {task_id} in the shape of a task created \
                     before Phase B, but this controller already pinned an environment for it; \
                     refresh the task's environment (narsor-cli task refresh-env {task_id})"
                )),
            };
        }
        let Some(environment) = spec.pinned_environment() else {
            return Ok(());
        };
        if environment.identity_is_valid()
            && pinned.as_deref() == Some(environment.identity.as_str())
        {
            return Ok(());
        }
        Err(format!(
            "the control plane pinned environment {} for this task, which is not the one this \
             controller last assembled for it; refresh the task's environment \
             (narsor-cli task refresh-env {task_id})",
            environment.identity
        ))
    }

    /// With a control plane beyond this machine: the repository address
    /// rule ([`LaunchCheck::with_addresses`]). Then, where Narsor owns the
    /// SSH host keys, the keys of the task's hosts not recorded yet (scanned
    /// in the background, [`SshHostKeys::record_missing`]): only after the
    /// address rule let the launch go, so no host the user did not approve
    /// is ever contacted.
    async fn pre_launch(&self, _task_id: &TaskId, spec: &TaskLaunchSpec) -> PreLaunch {
        let addresses = self
            .config
            .launch_check
            .as_ref()
            .map_or(PreLaunch::Proceed, |check| check.addresses(spec));
        if addresses != PreLaunch::Proceed {
            return addresses;
        }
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

    async fn stop_reader(&self, task: &TaskResources) -> BackendResult<Removal> {
        let task = task.clone();
        self.off_thread(move |backend| backend.remove_workload(&task, Role::Read))
            .await
    }

    /// In the Docker mode; the process mode runs no task image.
    fn runs_automation_worker(&self) -> bool {
        self.config.container_mode.is_some()
    }

    async fn prepare_automation_worker(&self, worker: &WorkerSpec) -> BackendResult<()> {
        let worker = worker.clone();
        self.off_thread(move |backend| backend.containers.prepare_worker(&worker))
            .await
    }

    async fn observe_automation_worker(&self) -> BackendResult<Option<WorkerInstance>> {
        self.off_thread(|backend| backend.containers.observe_worker())
            .await
    }

    async fn create_automation_worker(&self, launch: &WorkerLaunch) -> BackendResult<()> {
        let launch = launch.clone();
        self.off_thread(move |backend| backend.containers.create_worker(&launch))
            .await
    }

    async fn remove_automation_worker(&self) -> BackendResult<Removal> {
        self.off_thread(|backend| backend.containers.remove_worker())
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::test_support::Scratch;

    /// With a control plane beyond this machine the controller assembles
    /// only from what it holds itself: a profile its catalogue does not
    /// define, or a secret its token store does not hold, is a problem and
    /// no environment (and no secret) comes of it.
    #[tokio::test]
    async fn a_remote_control_plane_gets_only_the_profiles_and_secrets_held_here() {
        use narsor_controller_runtime::environment::{
            CatalogLayout, ControllerKind, SecretLocator,
        };
        use narsor_model::domain::{EnvironmentRequest, ProfileRequest, TaskWorkspace};

        let mut scratch = Scratch::new();
        let catalog = scratch.root.join("catalog");
        fs::create_dir_all(catalog.join("profiles")).unwrap();
        fs::write(
            catalog.join("profiles/dev.yaml"),
            "version: 1\nsecrets:\n  - { name: github-token, env: GH_TOKEN, tool: gh }\n",
        )
        .unwrap();
        let store = SecretStore::of(&scratch.backend.config.state);
        let mut config = (*scratch.backend.config).clone();
        config.environment = Some(EnvironmentConfig {
            catalog_dir: catalog,
            catalog_layout: CatalogLayout::Tree,
            kind: ControllerKind::Local {
                workspace_roots: Vec::new(),
            },
            secret_locator: SecretLocator::ByName,
        });
        config.stored_secrets_only = Some(store.clone());
        scratch.backend = LocalBackend::new(config);
        let spec = |profile: &str| {
            TaskLaunchSpec::for_controller(
                "wf",
                1,
                serde_json::json!({}),
                TaskWorkspace::none(),
                EnvironmentRequest {
                    profile: Some(ProfileRequest::new(profile, true)),
                    default_harness: Some("claude-code".to_string()),
                    ..EnvironmentRequest::default()
                },
            )
        };

        let task_id = TaskId::parse("task-1").unwrap();
        let unknown = scratch
            .backend
            .assemble_environment(&task_id, &spec("ops"), None)
            .await
            .unwrap_err();
        assert!(unknown.contains("'ops'"), "{unknown}");
        let unstored = scratch
            .backend
            .assemble_environment(&task_id, &spec("dev"), None)
            .await
            .unwrap_err();
        assert!(
            unstored.contains("github-token") && unstored.contains("token store"),
            "{unstored}"
        );

        store.set("github-token", "ghp_test").unwrap();
        let environment = scratch
            .backend
            .assemble_environment(&task_id, &spec("dev"), None)
            .await
            .expect("held here");
        assert_eq!(environment.secrets[0].key, "github-token");
    }

    /// A `home` source of the published record is a path on this computer
    /// that the server chose: only one this computer's own definition names
    /// for the component is accepted, and none with a remote control plane.
    #[test]
    fn a_home_source_the_local_definition_does_not_name_is_refused() {
        use narsor_model::domain::{HomeSource, PinnedImageComponent};
        let scratch = Scratch::new();
        let catalog = scratch.root.join("catalog");
        fs::create_dir_all(catalog.join("runtime/components/glab")).unwrap();
        fs::write(
            catalog.join("runtime/runtime-runner.yaml"),
            "base: debian:trixie-slim\ncomponents: [glab, team/lint]\n",
        )
        .unwrap();
        let component = catalog.join("runtime/components/glab/component.yaml");
        fs::write(
            &component,
            "install: { inline: \"true\" }\n\
             home: [{ from: ~/.config/glab-cli, to: .config/glab-cli }]\n",
        )
        .unwrap();
        // What others push to a catalog set stops no copy.
        let of_set = catalog.join("sets/team/components/lint");
        fs::create_dir_all(&of_set).unwrap();
        fs::write(of_set.join("component.yaml"), "install: [broken").unwrap();
        let with_home = |from: &str| {
            [PinnedImageComponent {
                name: "glab".into(),
                version: None,
                home: vec![HomeSource {
                    from: from.into(),
                    to: ".config/glab-cli".into(),
                }],
            }]
        };

        let check = |from: &str, runtime, remote| {
            check_home_sources(&with_home(from), &catalog, runtime, remote)
        };
        assert_eq!(
            check("~/.config/glab-cli", RuntimeKind::Runner, false),
            Ok(())
        );
        let foreign = check("~/.ssh", RuntimeKind::Runner, false).unwrap_err();
        assert!(
            foreign.contains("~/.ssh") && foreign.contains("'glab'"),
            "{foreign}"
        );
        // What the runner's definition allows says nothing of the scripts.
        let other = check("~/.config/glab-cli", RuntimeKind::Automation, false).unwrap_err();
        assert!(other.contains("runtime-automation"), "{other}");
        let remote = check("~/.config/glab-cli", RuntimeKind::Runner, true).unwrap_err();
        assert!(remote.contains("beyond this machine"), "{remote}");

        let refused = || check("~/.config/glab-cli", RuntimeKind::Runner, false).unwrap_err();
        fs::write(&component, "home: [broken").unwrap();
        let unreadable = refused();
        assert!(unreadable.contains("component 'glab'"), "{unreadable}");
        fs::write(
            catalog.join("runtime/runtime-runner.yaml"),
            "base: debian:trixie-slim\ncomponents: []\n",
        )
        .unwrap();
        let unlisted = refused();
        assert!(unlisted.contains("does not ask for"), "{unlisted}");
        fs::write(catalog.join("runtime/runtime.yaml"), "").unwrap();
        let old = refused();
        assert!(old.contains("older Narsor"), "{old}");
    }

    /// With a control plane beyond this machine a pinned environment is
    /// used only when it is the one this controller last pinned for that
    /// task — also after a restart — never one the server made up, took
    /// from another task, or rolled back to after a newer pin. A task
    /// created before Phase B keeps its stored environment (R25).
    #[tokio::test]
    async fn only_the_environment_this_controller_last_pinned_for_the_task_is_used() {
        use narsor_controller_runtime::environment::{
            CatalogLayout, ControllerKind, SecretLocator,
        };
        use narsor_model::domain::{EnvironmentRequest, TaskWorkspace};

        let mut scratch = Scratch::new();
        let mut config = (*scratch.backend.config).clone();
        config.environment = Some(EnvironmentConfig {
            catalog_dir: scratch.root.join("catalog"),
            catalog_layout: CatalogLayout::Tree,
            kind: ControllerKind::Local {
                workspace_roots: Vec::new(),
            },
            secret_locator: SecretLocator::ByName,
        });
        config.own_environments_only = true;
        scratch.backend = LocalBackend::new(config.clone());
        let spec = TaskLaunchSpec::for_controller(
            "wf",
            1,
            serde_json::json!({}),
            TaskWorkspace::none(),
            EnvironmentRequest {
                default_harness: Some("claude-code".to_string()),
                ..EnvironmentRequest::default()
            },
        );
        let (task_1, task_2) = (
            TaskId::parse("task-1").unwrap(),
            TaskId::parse("task-2").unwrap(),
        );
        let assembled = scratch
            .backend
            .assemble_environment(&task_1, &spec, None)
            .await
            .expect("assembled");
        scratch
            .backend
            .environment_pinned(&task_1, &assembled.identity)
            .expect("recorded");
        let pinned = spec.clone().with_environment(assembled);

        let restarted = LocalBackend::new(config);
        assert_eq!(restarted.check_pinned_environment(&task_1, &pinned), Ok(()));
        let made_up = spec.with_environment(ResolvedEnvironment::harness_only("codex"));
        let newer = ResolvedEnvironment::harness_only("codex").sealed();
        let (task_3, old_pin) = (TaskId::parse("task-3").unwrap(), pinned.clone());
        restarted
            .environment_pinned(&task_3, old_pin.environment_identity().unwrap())
            .unwrap();
        restarted
            .environment_pinned(&task_3, &newer.identity)
            .unwrap();
        for (case, task_id, spec) in [
            ("made up by the server", &task_1, &made_up),
            ("assembled for another task", &task_2, &pinned),
            ("superseded by a newer pin", &task_3, &old_pin),
        ] {
            let problem = restarted
                .check_pinned_environment(task_id, spec)
                .expect_err(case);
            assert!(
                problem.contains(&format!("narsor-cli task refresh-env {task_id}")),
                "{case}: {problem}"
            );
        }

        // R25: a task created before Phase B keeps its stored environment;
        // only the untrusted-server checks of every launch apply to it.
        let old_task = TaskLaunchSpec::new(
            "wf",
            1,
            serde_json::json!({}),
            TaskWorkspace::none(),
            ResolvedEnvironment::harness_only("codex"),
            narsor_model::domain::ResourceProfile::new(1000, 2048),
        );
        assert_eq!(
            restarted.check_pinned_environment(&task_2, &old_task),
            Ok(())
        );
    }

    #[tokio::test]
    async fn a_launch_the_check_refuses_creates_nothing() {
        let mut scratch = Scratch::new();
        let mut config = (*scratch.backend.config).clone();
        config.launch_check = Some(LaunchCheck::new(|spec| {
            Err(format!(
                "workflow '{}' is not allowed here",
                spec.workflow_id
            ))
        }));
        scratch.backend = LocalBackend::new(config);
        let task = scratch.task();

        let refused = scratch
            .backend
            .provision(&task, &scratch.launch("task-1-g1"))
            .await
            .expect_err("refused by the check");

        assert!(
            refused.to_string().contains("'wf' is not allowed here"),
            "{refused}"
        );
        assert!(!scratch.backend.storage_dir(&task).exists(), "no storage");
        assert!(
            !scratch
                .backend
                .store
                .workload_dir(&task, Role::Work)
                .exists(),
            "no workload"
        );
        assert!(!scratch.root.join("args").exists(), "no runner");
    }

    /// The second layer of the address rule: an address that waits at
    /// creation (an approval withdrawn after the pre-launch decision) makes
    /// the launch wait, creates nothing and leaves a reader alone.
    #[tokio::test]
    async fn an_address_waiting_at_creation_waits_and_creates_nothing() {
        let mut scratch = Scratch::new();
        let mut config = (*scratch.backend.config).clone();
        config.launch_check =
            Some(
                LaunchCheck::new(|_| Ok(())).with_addresses(|_| PreLaunch::Wait {
                    detail: "waiting for approval".into(),
                }),
            );
        scratch.backend = LocalBackend::new(config);
        let task = scratch.task();
        let launch = scratch.launch("task-1-g1");

        let waiting = scratch
            .backend
            .provision(&task, &launch)
            .await
            .expect_err("the launch waits");

        assert_eq!(
            waiting.kind,
            narsor_controller_runtime::backend::BackendErrorKind::Waiting
        );
        assert!(!scratch.backend.storage_dir(&task).exists(), "no storage");
        assert!(!scratch.root.join("args").exists(), "no runner");
        assert!(scratch.backend.checked_spec(&launch, Role::Read).is_ok());
    }

    /// A scanner that records the hosts it was asked for.
    #[derive(Debug, Default)]
    struct CountingScanner(std::sync::Mutex<Vec<String>>);

    impl crate::ssh_host_keys::HostKeyScanner for CountingScanner {
        fn scan(
            &self,
            host: &str,
            _port: u16,
        ) -> Result<Vec<String>, crate::ssh_host_keys::ScanError> {
            self.0.lock().unwrap().push(host.to_string());
            Ok(vec![format!("{host} ssh-ed25519 AAAAkey")])
        }
    }

    /// The SSH host of a task is scanned only once its address may be
    /// cloned, and the runner started for it gets the recorded key.
    #[tokio::test]
    async fn an_ssh_host_is_scanned_only_after_its_address_is_approved() {
        let mut scratch = Scratch::new();
        let approved = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let scanner = Arc::new(CountingScanner::default());
        let mut config = (*scratch.backend.config).clone();
        config.launch_check = Some(LaunchCheck::new(|_| Ok(())).with_addresses({
            let approved = Arc::clone(&approved);
            move |_| {
                if approved.load(std::sync::atomic::Ordering::SeqCst) {
                    PreLaunch::Proceed
                } else {
                    PreLaunch::Wait {
                        detail: "waiting for approval".into(),
                    }
                }
            }
        }));
        config.ssh_host_keys = Some(SshHostKeys::with_scanner(
            config.state.ssh_known_hosts_file(),
            "narsor-cli ssh-host-key forget",
            scanner.clone(),
        ));
        scratch.backend = LocalBackend::new(config);
        let task = scratch.task();
        let spec = crate::local::untrusted::tests::git_spec("git@git.example.com:team/a.git");
        let mut launch = scratch.launch("task-1-g1");
        launch.launch_spec = serde_json::to_value(&spec).unwrap();

        let waiting = scratch.backend.pre_launch(&task.task_id, &spec).await;
        assert!(matches!(waiting, PreLaunch::Wait { .. }), "{waiting:?}");
        assert!(
            scanner.0.lock().unwrap().is_empty(),
            "no unapproved host is contacted"
        );

        approved.store(true, std::sync::atomic::Ordering::SeqCst);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut outcome = scratch.backend.pre_launch(&task.task_id, &spec).await;
        while outcome != PreLaunch::Proceed && std::time::Instant::now() < deadline {
            assert!(matches!(outcome, PreLaunch::Wait { .. }), "{outcome:?}");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            outcome = scratch.backend.pre_launch(&task.task_id, &spec).await;
        }
        assert_eq!(outcome, PreLaunch::Proceed);
        assert_eq!(*scanner.0.lock().unwrap(), ["git.example.com"]);

        scratch.backend.provision(&task, &launch).await.unwrap();
        let file = scratch.root.join("args");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !file.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let args = fs::read_to_string(&file).unwrap();
        assert!(
            args.contains(
                "--ssh-forget-command narsor-cli ssh-host-key forget \
                 --ssh-known-host git.example.com ssh-ed25519 AAAAkey"
            ),
            "{args}"
        );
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
