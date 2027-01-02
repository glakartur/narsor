//! Platform-neutral contract shared by execution backends and the reconciler.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;

use std::fmt;

use crate::component_start::{ComponentCopy, LaunchStart};
use crate::environment::published_image;
use crate::launch_specs::LaunchSpecs;
use narsor_catalog::worker_definition::worker_definition;
use narsor_model::domain::runtime_catalog::start_manifest_problem;
use narsor_model::domain::{is_reference_name, ResolvedEnvironment, SecretGrant, TaskLaunchSpec};
pub use narsor_protocol::controller::ProvisioningFailureCause;
pub use narsor_protocol::controller::WorkloadTermination;
use narsor_protocol::controller::{
    is_automation_secret_env, ActiveRuntime, AutomationWorkerReport, CatalogueVersionId,
    ComponentStartManifest, ControllerTaskEgress, HeartbeatRequest, ImageCapability, InstanceId,
    KeptImages, RemainingResource, ResourcePart, RuntimeKey, SecretOp, SecretOutcome,
    WantedAutomationWorker,
};
use narsor_protocol::display::without_unsafe_chars;
use narsor_protocol::identifier::TaskId;
use narsor_protocol::launch::{unsupported_launch_spec_version, LaunchSpecEnvelope};
use serde_json::Value;

/// The deterministic names of one task's backend resources (R7).
///
/// Derived from the task alone, never from time or chance: whoever asks for
/// the same task gets the same names, which is what lets reconciliation find
/// a resource instead of duplicating it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TaskResources {
    /// The task.
    pub task_id: TaskId,
    /// The control plane's resource key the names were derived from.
    pub resource_key: String,
    /// Name of the compute resource (a Pod, a process slot).
    pub workload: String,
    /// Name of the read-only runner's compute resource (D63): deterministic
    /// like the others and never the workload's name, so a reader and a
    /// working runner are two resources the platform keeps apart, and one of
    /// them is never mistaken for the other.
    pub reader: String,
    /// Name of the task storage (a PVC, a directory).
    pub storage: String,
}

/// Where a workload stands, normalized across platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkloadPhase {
    /// Created, not yet running (an image pull, a scheduling wait).
    Starting,
    /// Running.
    Running,
    /// Terminated. `code` is the runner's exit code, `None` when it was
    /// killed by a signal or the platform cannot tell (see
    /// [`crate::runner::cli`] for the codes).
    Exited {
        /// Exit code, when known.
        code: Option<i32>,
    },
    /// Deletion was requested and is not finished.
    Deleting,
}

impl WorkloadPhase {
    /// Whether the workload is (about to be) running.
    pub fn is_alive(self) -> bool {
        matches!(self, Self::Starting | Self::Running)
    }
}

impl fmt::Display for WorkloadPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Starting => f.write_str("starting"),
            Self::Running => f.write_str("running"),
            Self::Exited { code: Some(code) } => write!(f, "exited with code {code}"),
            Self::Exited { code: None } => f.write_str("terminated without an exit code"),
            Self::Deleting => f.write_str("being deleted"),
        }
    }
}

/// One observed workload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkloadState {
    /// Platform-assigned id of this incarnation of the resource (a Pod UID);
    /// a replacement has a new one.
    pub uid: String,
    /// Monotonic version of this resource, so reports about it are ordered.
    pub resource_generation: u64,
    /// Runner incarnation the workload was created for — what its runner
    /// credential is bound to.
    pub incarnation: String,
    /// Desired generation it was launched at. Older than the task's current
    /// generation means a superseded launch that must go before a new one.
    pub launch_generation: u64,
    /// Where it stands.
    pub phase: WorkloadPhase,
    /// Why it does not start, when the platform says (an image it cannot
    /// pull, no node for it): read while it is `Starting`, and kept when it
    /// gives up before it was ready.
    pub problem: Option<StartProblem>,
    /// How the runner ended, when it is `Exited` and the platform recorded
    /// it (the exit reason and the last lines the runner wrote). The
    /// controller reports it with the loss before it removes the workload
    /// (#325). `None` from a backend that cannot tell.
    pub termination: Option<WorkloadTermination>,
}

/// Why a workload does not start, in the backend-neutral cause and the
/// platform's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartProblem {
    /// What kind of problem it is.
    pub cause: ProvisioningFailureCause,
    /// The platform's message, for humans; holds no secret.
    pub message: String,
}

/// Whether task storage exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageState {
    /// No storage under the task's name.
    Absent,
    /// Storage exists.
    Present,
    /// Deletion was requested and is not finished.
    Deleting,
}

impl StorageState {
    /// Whether anything of the storage remains.
    pub fn exists(self) -> bool {
        !matches!(self, Self::Absent)
    }
}

/// Everything the backend currently holds for one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskObservation {
    /// The workload, if one exists under the task's name.
    pub workload: Option<WorkloadState>,
    /// The task storage.
    pub storage: StorageState,
}

/// A runner credential on its way into a workload.
///
/// A bearer secret: it is only ever handed to the platform's own secret
/// mechanism (a read-only file, a Secret volume) and never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct RunnerCredential(String);

impl RunnerCredential {
    /// Wraps a credential issued by the control plane.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret itself, for writing it where the runner reads it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RunnerCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RunnerCredential(<redacted>)")
    }
}

/// What a new workload needs to start its runner (see
/// [`crate::runner::cli`] for the invocation contract).
#[derive(Debug, Clone, PartialEq)]
pub struct WorkloadLaunch {
    /// The task.
    pub task_id: TaskId,
    /// Desired generation it is launched for.
    pub generation: u64,
    /// Runner incarnation the credential is bound to.
    pub incarnation: String,
    /// Fencing epoch of the lease the launching controller held. Recorded
    /// on the workload (KTD2) so a platform-side reader — an operator, an
    /// admission policy, a later controller — can tell which lease holder
    /// created it; an adapter may also refuse to act over a workload a newer
    /// lease holder created.
    pub lease_epoch: u64,
    /// The immutable launch input the controller verified. A backend checks
    /// and plans with it; the runner gets only its digest
    /// ([`Self::launch_digest`]) and fetches the spec itself (R5).
    pub launch_spec: Value,
    /// Base URL the runner reaches the control plane at.
    pub control_plane_url: String,
    /// The incarnation's credential, mounted read-only outside storage.
    pub credential: RunnerCredential,
    /// The credential of the workload's egress filter, which the control
    /// plane issues with the runner's or reader's credential exactly when
    /// the filter is on. A backend that filters task egress adds the filter
    /// exactly when it is present, and gives it only to the filter, never to
    /// the runner.
    pub egress_reporter: Option<RunnerCredential>,
    /// What the components of the active catalogue version bring to this
    /// start. A backend that runs images gives it to the runner beside the
    /// spec; it never becomes part of the pinned environment. Empty for a
    /// reader, which runs no script.
    pub start: LaunchStart,
}

impl WorkloadLaunch {
    /// The content digest of the launch spec, recomputed: the value the
    /// runner is passed (`--launch-digest`) and checks the spec it fetches
    /// against (KTD3). The controller checked it equals its command's.
    pub fn launch_digest(&self) -> BackendResult<String> {
        self.typed_spec().map(|spec| spec.compute_digest())
    }

    /// The identity of the environment the controller assembled or the
    /// control plane pinned, for a spec that leaves the environment to the
    /// controller: the value the runner is passed (`--environment-digest`)
    /// and checks the environment it fetches against. `None` for a spec the
    /// server assembled, whose digest covers its environment. A controller
    /// spec without an environment is refused: nothing may start on it.
    pub fn environment_digest(&self) -> BackendResult<Option<String>> {
        let spec = self.typed_spec()?;
        // R25: old-spec compatibility — remove when every task created before
        // Phase B is archived or refreshed; see
        // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
        if !spec.is_controller_environment() {
            return Ok(None);
        }
        let pin = spec
            .environment_pin()
            .ok_or_else(|| BackendError::rejected("the task's environment is not assembled yet"))?;
        if !spec
            .pinned_environment()
            .is_some_and(|environment| environment.identity_is_valid())
        {
            return Err(BackendError::rejected(
                "the task's environment does not match its identity",
            ));
        }
        Ok(Some(pin.to_owned()))
    }

    fn typed_spec(&self) -> BackendResult<TaskLaunchSpec> {
        serde_json::from_value::<TaskLaunchSpec>(self.launch_spec.clone()).map_err(|error| {
            BackendError::rejected(format!("the launch spec is malformed: {error}"))
        })
    }
}

/// An automation worker the server wants: the image of its automation
/// runtime, what the worker hands to every script, which secrets it may see
/// and what its components bring to its start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSpec {
    /// The published image of the automations, pinned (`repository@digest`).
    pub image: String,
    /// What a Kubernetes Pod pulls: the published reference with its tag
    /// (`repository:tag@digest`), or [`Self::image`] for an older record.
    pub reference: String,
    /// The secrets of the components, by name; never a value.
    pub secrets: Vec<SecretGrant>,
    /// The names of all secrets its scripts may read: those of the
    /// components and those the automations of its runtime declare. No
    /// other secret reaches the worker. `None` from an older server, which
    /// does not say: the worker then sees every secret of the automations.
    pub visible_secrets: Option<BTreeSet<String>>,
    /// The files and `start` scripts of the components, in the order the
    /// scripts run.
    pub start: Vec<ComponentStartManifest>,
    /// The catalogue version all of it is from; not part of
    /// [`Self::identity`], so a version that changes nothing here replaces
    /// no worker.
    pub version: Option<CatalogueVersionId>,
    /// Tells two wanted workers apart ([`worker_definition`]): a worker with
    /// another identity is replaced, and the server gives the scripts of the
    /// active catalogue version only to a worker with its identity.
    pub identity: String,
}

impl WorkerSpec {
    /// `wanted`, checked: it comes from the server. The error names what
    /// cannot be used.
    pub fn of(wanted: &WantedAutomationWorker) -> Result<Self, String> {
        let image = published_image(&wanted.image).map_err(|problem| problem.to_string())?;
        let mut secrets = Vec::new();
        for component in &wanted.components {
            let refused = |problem: String| {
                format!(
                    "the component '{}' of runtime-automation cannot be used: {problem}",
                    component.name
                )
            };
            for secret in &component.secrets {
                let grant = match (&secret.env, &secret.file) {
                    (Some(env), None) if is_automation_secret_env(env) => {
                        format!("{}=env:{env}", secret.name)
                    }
                    (None, Some(file)) => format!("{}=file:{file}", secret.name),
                    _ => {
                        return Err(refused(format!(
                            "the secret '{}' has no delivery that a script can get",
                            secret.name
                        )))
                    }
                };
                secrets.push(grant.parse().map_err(refused)?);
            }
        }
        if let Some(problem) = wanted.start.iter().find_map(start_manifest_problem) {
            return Err(format!("runtime-automation cannot be used: {problem}"));
        }
        let script_secrets = wanted.script_secrets.as_deref().unwrap_or_default();
        if let Some(name) = script_secrets.iter().find(|name| !is_reference_name(name)) {
            return Err(format!(
                "runtime-automation cannot be used: the secret name '{}' is not one plain \
                 file name",
                without_unsafe_chars(name)
            ));
        }
        let visible_secrets = wanted.script_secrets.as_ref().map(|names| {
            let components = secrets.iter().map(|grant: &SecretGrant| grant.name.clone());
            names.iter().cloned().chain(components).collect()
        });
        Ok(Self {
            reference: image.pull_reference().to_string(),
            image: image.pinned,
            secrets,
            visible_secrets,
            identity: worker_definition(
                &wanted.image,
                &wanted.components,
                &wanted.start,
                script_secrets,
            ),
            start: wanted.start.clone(),
            version: wanted.version.clone(),
        })
    }
}

/// What a new automation worker needs to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerLaunch {
    /// The incarnation the credential is bound to.
    pub incarnation: String,
    /// What it runs from and hands to the scripts.
    pub worker: WorkerSpec,
    /// The components of [`WorkerSpec::start`], with their content.
    pub components: Vec<ComponentCopy>,
    /// Base URL the worker and its scripts reach the control plane at.
    pub control_plane_url: String,
    /// The incarnation's credential.
    pub credential: RunnerCredential,
}

/// An automation worker as the platform shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerInstance {
    /// The incarnation it was created for.
    pub incarnation: String,
    /// The pinned image it was created from ([`WorkerSpec::image`]).
    pub image: String,
    /// [`WorkerSpec::identity`] of what it was created from; empty when it
    /// is not known (a worker of an older controller).
    pub identity: String,
    /// Where it stands.
    pub phase: WorkerPhase,
}

/// Where an automation worker stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerPhase {
    /// Created; not running yet.
    Starting,
    /// Its program runs.
    Running,
    /// Its program ended, or did not start in time.
    Ended {
        /// Why, for the owner; holds no secret.
        problem: String,
    },
    /// Being deleted.
    Removing,
}

/// Validates the versioned top-level launch contract without importing the
/// engine's persisted domain model. Platform adapters still validate the
/// full nested spec before creating resources.
pub fn validate_launch_input(value: &Value) -> Result<(), String> {
    let input: LaunchSpecEnvelope = serde_json::from_value(value.clone())
        .map_err(|error| format!("control plane returned an invalid launch spec: {error}"))?;
    if let Some(problem) = unsupported_launch_spec_version(u64::from(input.version)) {
        return Err(problem);
    }
    if input.workflow_id.is_empty() || input.workflow_version == 0 || input.digest.is_empty() {
        return Err("task launch spec has an invalid workflow identity or digest".into());
    }
    Ok(())
}

/// What [`ExecutionBackend::provision`] or [`ExecutionBackend::resume`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provisioned {
    /// The workload under the task's name afterwards.
    pub workload: WorkloadState,
    /// False when a workload of that name already existed and was returned
    /// as is (reconciliation, not a duplicate).
    pub created_workload: bool,
    /// Whether task storage was created by this call.
    pub created_storage: bool,
}

/// What [`ExecutionBackend::start_reader`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderStart {
    /// The reader under the task's reader name afterwards.
    pub workload: WorkloadState,
    /// False when a reader of that name already existed and was returned as
    /// is.
    pub created: bool,
}

/// What a removal did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// The resource existed and is gone now.
    Removed,
    /// The resource existed; deletion started and is not finished.
    Initiated,
    /// Deletion had been started before and is still not finished.
    InProgress,
    /// Nothing under that name: already clean.
    AlreadyAbsent,
}

impl Removal {
    /// Whether the resource is gone.
    pub fn is_complete(self) -> bool {
        matches!(self, Self::Removed | Self::AlreadyAbsent)
    }

    /// Whether this call issued the deletion (counted once per resource).
    pub fn issued(self) -> bool {
        matches!(self, Self::Removed | Self::Initiated)
    }
}

/// What [`ExecutionBackend::archive`] did to each resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveProgress {
    /// The workload.
    pub workload: Removal,
    /// The task storage.
    pub storage: Removal,
}

impl ArchiveProgress {
    /// Both resources are gone: archive may be reported complete.
    pub fn is_complete(&self) -> bool {
        self.workload.is_complete() && self.storage.is_complete()
    }
}

/// How a backend operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendErrorKind {
    /// Worth retrying as is (a timeout, an unreachable platform API).
    Transient,
    /// The platform refused for good (invalid shape, quota, missing image).
    Rejected,
    /// A relaunch found no task storage: the work it should continue is
    /// gone, and a fresh storage would silently restart it (R13).
    StorageMissing,
    /// The launch waits for something the backend does not have yet (an image
    /// that is still fetched): nothing was created, the task is not lost, and
    /// the launch is tried again later. The message says what it waits for.
    Waiting,
}

/// A failed backend operation. The message is for humans and must not hold
/// secrets.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{kind:?}: {message}")]
pub struct BackendError {
    /// How it failed.
    pub kind: BackendErrorKind,
    /// What happened.
    pub message: String,
    /// Why a workload could not be provisioned, when the backend knows: set
    /// on a [`BackendErrorKind::Rejected`] launch.
    pub cause: Option<ProvisioningFailureCause>,
}

impl BackendError {
    /// A retryable failure.
    pub fn transient(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::Transient,
            message: message.into(),
            cause: None,
        }
    }

    /// A permanent refusal.
    pub fn rejected(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::Rejected,
            message: message.into(),
            cause: None,
        }
    }

    /// A permanent refusal whose cause the backend knows.
    pub fn rejected_with(cause: ProvisioningFailureCause, message: impl Into<String>) -> Self {
        Self {
            cause: Some(cause),
            ..Self::rejected(message)
        }
    }

    /// A relaunch without storage.
    pub fn storage_missing(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::StorageMissing,
            message: message.into(),
            cause: None,
        }
    }

    /// A launch that waits (see [`BackendErrorKind::Waiting`]).
    pub fn waiting(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::Waiting,
            message: message.into(),
            cause: None,
        }
    }
}

/// What [`ExecutionBackend::pre_launch`] decides about a task's launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreLaunch {
    /// Go on: issue the runner credential and create the workload.
    Proceed,
    /// Not yet: nothing is issued or created, the task is not lost, and the
    /// launch is tried again later. `detail` is the task's status detail.
    Wait {
        /// What the launch waits for, for the owner.
        detail: String,
    },
    /// Never: the task stops with `reason`, as for a rejected workload.
    Refuse {
        /// Why, for the owner; holds no secret.
        reason: String,
    },
}

/// Result of a backend operation.
pub type BackendResult<T> = Result<T, BackendError>;

/// One execution platform, as the generic controller drives it.
///
/// Every operation is idempotent and safe to repeat after a crash or a lost
/// response: the controller observes before it acts and retries what it
/// could not confirm. An adapter never decides runner state — it never
/// recreates a lost workload, never removes compute on its own and never
/// deletes storage outside [`Self::archive`].
pub trait ExecutionBackend: Send + Sync + 'static {
    /// The task's resource names, derived from its resource key alone.
    ///
    /// Must be deterministic and injective over keys: two tasks never share
    /// a name (AE1). Refuses a key the platform cannot name safely.
    fn resources(&self, task_id: &TaskId, resource_key: &str) -> BackendResult<TaskResources>;

    /// What exists for the task right now.
    fn observe(
        &self,
        task: &TaskResources,
    ) -> impl Future<Output = BackendResult<TaskObservation>> + Send;

    /// The first start: creates the task storage when absent, then the
    /// workload. A workload that already exists under the task's name is
    /// returned unchanged (`created_workload: false`), never duplicated.
    fn provision(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> impl Future<Output = BackendResult<Provisioned>> + Send;

    /// A relaunch after pause or an owner's start/resume: creates the
    /// workload on the *existing* storage, failing with
    /// [`BackendErrorKind::StorageMissing`] when there is none.
    fn resume(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> impl Future<Output = BackendResult<Provisioned>> + Send;

    /// Removes the workload and keeps the storage — the stop-at-safe-point
    /// primitive, also used to clear a dead or superseded workload before a
    /// relaunch. The controller calls it for a live runner only after the
    /// runner acknowledged a safe point.
    fn release_compute(
        &self,
        task: &TaskResources,
    ) -> impl Future<Output = BackendResult<Removal>> + Send;

    /// Removes workload and storage (R34). Absent resources count as
    /// removed; complete only once both are gone.
    fn archive(
        &self,
        task: &TaskResources,
    ) -> impl Future<Output = BackendResult<ArchiveProgress>> + Send;

    /// The task's read-only runner, if one exists under its reader name
    /// (D63). The reader is a workload of its own: it is never the task's
    /// [`TaskObservation::workload`], and it neither takes a slot nor counts
    /// as the task's compute.
    fn observe_reader(
        &self,
        task: &TaskResources,
    ) -> impl Future<Output = BackendResult<Option<WorkloadState>>> + Send;

    /// Starts a read-only runner on the task's *existing* storage: the
    /// launch's runner invocation plus `--read-only` (see
    /// [`crate::runner::cli`]), with storage mounted read-only where the
    /// platform can. Fails with [`BackendErrorKind::StorageMissing`] when
    /// there is no storage — a reader never creates one. A reader that
    /// already exists is returned unchanged. The controller never calls it
    /// while a working runner of the task lives (R15).
    fn start_reader(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> impl Future<Output = BackendResult<ReaderStart>> + Send;

    /// What a person with access to the platform calls `part` of the task,
    /// and a command that removes it by hand, for an owner whose archive
    /// leaves it behind. By default the resource name without a command.
    fn remaining(&self, task: &TaskResources, part: ResourcePart) -> RemainingResource {
        let name = match part {
            ResourcePart::Workload => format!("workload {}", task.workload),
            ResourcePart::Reader => format!("reader {}", task.reader),
            ResourcePart::Storage | ResourcePart::Unrecognized => {
                format!("storage {}", task.storage)
            }
        };
        RemainingResource {
            part,
            name,
            removal: None,
        }
    }

    /// Removes the task's reader and nothing else: the workload and the
    /// storage stay. Idempotent; complete once the reader is gone.
    fn stop_reader(
        &self,
        task: &TaskResources,
    ) -> impl Future<Output = BackendResult<Removal>> + Send;

    /// Assembles and seals the environment of `spec`, the launch spec of
    /// `task_id` that leaves it to the controller, from the backend's own
    /// configuration and `active`, the profile and the image of the server's
    /// active catalogue, which the controller fetched for it
    /// (`crate::environment::assemble`). A backend makes no call to the
    /// control plane itself. The error names what is missing or wrong, for
    /// the owner: the task stops with it and nothing is created.
    fn assemble_environment(
        &self,
        task_id: &TaskId,
        spec: &TaskLaunchSpec,
        active: &ActiveRuntime,
    ) -> impl Future<Output = Result<ResolvedEnvironment, String>> + Send;

    /// What task image the backend can run, reported with every heartbeat
    /// (KTD2): the server derives the publication target from it and holds
    /// new tasks while an image is needed and none is published. `None`
    /// (the default) reports nothing, which never holds a task.
    fn image_capability(&self) -> Option<ImageCapability> {
        None
    }

    /// Whether the backend's Docker daemon answers, reported with every
    /// heartbeat next to [`Self::image_capability`]: while it reports
    /// `Some(false)` the server holds new admissions. `None` (the default)
    /// reports nothing, which never holds a task: a backend that runs no
    /// Docker.
    fn docker_answers(&self) -> Option<bool> {
        None
    }

    /// The report every heartbeat of this backend's controller sends.
    fn heartbeat_report(&self) -> HeartbeatRequest {
        HeartbeatRequest {
            image_capability: self.image_capability(),
            docker_answers: self.docker_answers(),
            automation_worker: self
                .runs_automation_worker()
                .then(AutomationWorkerReport::default),
            ..HeartbeatRequest::default()
        }
    }

    /// Brings the copies of components on the platform in line with
    /// `active`, all components of both runtimes of the active version. It
    /// first creates the missing copies. Then it removes each copy that is
    /// neither in `active` nor used by a container; one that is still used
    /// goes at a later call. A copy belongs to no task: it stays when the
    /// last task that used it goes. The operations that create a workload or
    /// the worker make the copies they need themselves, and no copy is
    /// removed between its creation and the creation of its container.
    ///
    /// Nothing to do by default, for a backend that runs no image.
    fn keep_component_copies(
        &self,
        _active: &[ComponentCopy],
    ) -> impl Future<Output = BackendResult<()>> + Send {
        async { Ok(()) }
    }

    /// Writes `allowlist`, the instance's effective task egress allowlist,
    /// where the egress filters of the task Pods read it, with the server
    /// of `control_plane_url` (the URL handed to runners), which a task can
    /// always reach. Running filters pick the change up without a restart.
    /// The controller calls it when a heartbeat names a revision other
    /// than the one last written, and again at the next heartbeat after a
    /// failure.
    ///
    /// Nothing to do by default, for a backend whose tasks have no filter
    /// (the local backends).
    fn keep_task_egress(
        &self,
        _allowlist: &ControllerTaskEgress,
        _control_plane_url: &str,
    ) -> impl Future<Output = BackendResult<()>> + Send {
        async { Ok(()) }
    }

    /// Does one secret operation of the owner on the backend's store and
    /// says what happened. The value of a set is used for the write only:
    /// it is never logged, kept or part of the outcome.
    ///
    /// By default `Failed`, for a backend that keeps no secrets.
    fn secret(&self, op: SecretOp) -> impl Future<Output = SecretOutcome> + Send {
        drop(op);
        async {
            SecretOutcome::Failed {
                message: "this controller cannot store secrets".into(),
            }
        }
    }

    /// The images that finished but unsent versions of this computer need,
    /// for each instance where that is known. None by default, for a backend
    /// that keeps no images.
    fn unsent_images(&self) -> impl Future<Output = BTreeMap<InstanceId, BTreeSet<String>>> + Send {
        async { BTreeMap::new() }
    }

    /// Removes the old images of `kept.instance` and of this controller that
    /// neither `kept` nor anything on the platform names. A failure is only
    /// logged. Nothing to do by default.
    fn collect_images(&self, _kept: KeptImages) -> impl Future<Output = ()> + Send {
        async {}
    }

    /// Whether the backend can run the instance's automation workers from
    /// the published images of the automation runtimes. False by default.
    fn runs_automation_worker(&self) -> bool {
        false
    }

    /// Checks that `worker`, the worker of the automation runtime `key`,
    /// can run here and makes sure its image is at hand, before a
    /// credential is issued for it; [`BackendErrorKind::Waiting`] while the
    /// image is fetched. Nothing to do by default.
    fn prepare_automation_worker(
        &self,
        _key: &RuntimeKey,
        _worker: &WorkerSpec,
    ) -> impl Future<Output = BackendResult<()>> + Send {
        async { Ok(()) }
    }

    /// This instance's automation workers on the platform, by their
    /// automation runtime, those an earlier run of the controller left
    /// included.
    fn observe_automation_workers(
        &self,
    ) -> impl Future<Output = BackendResult<BTreeMap<RuntimeKey, WorkerInstance>>> + Send {
        async { Ok(BTreeMap::new()) }
    }

    /// Creates the automation worker of the runtime `key`. Called only
    /// after [`Self::observe_automation_workers`] found none of it.
    fn create_automation_worker(
        &self,
        _key: &RuntimeKey,
        _launch: &WorkerLaunch,
    ) -> impl Future<Output = BackendResult<()>> + Send {
        async {
            Err(BackendError::rejected(
                "this backend runs no automation worker",
            ))
        }
    }

    /// Removes the automation worker of the runtime `key` with everything
    /// only it had, its credential included. Idempotent.
    fn remove_automation_worker(
        &self,
        _key: &RuntimeKey,
    ) -> impl Future<Output = BackendResult<Removal>> + Send {
        async { Ok(Removal::AlreadyAbsent) }
    }

    /// Decides about the launch of `task_id`'s working runner from `spec`,
    /// the verified launch spec as fetched (before the controller assembles
    /// an environment for it). Called before a runner credential is issued
    /// and before anything is created, on every launch. A backend that records
    /// the SSH host keys of the task's repositories records the missing ones
    /// here, and makes the launch wait until it has them.
    /// [`PreLaunch::Proceed`] by default.
    fn pre_launch(
        &self,
        _task_id: &TaskId,
        _spec: &TaskLaunchSpec,
    ) -> impl Future<Output = PreLaunch> + Send {
        async { PreLaunch::Proceed }
    }

    /// The launch-spec cache of a backend that needs a task's spec after
    /// [`Self::provision`] or [`Self::resume`] returned (KTD4). The
    /// controller fills it with every spec it verified, and fetches the ones
    /// the backend asks for ([`LaunchSpecs::get_or_request`]) when it next
    /// observes their task. `None` (the default): the launch is enough.
    fn launch_specs(&self) -> Option<LaunchSpecs> {
        None
    }

    /// Resolves when the backend saw a change worth observing again since
    /// it last resolved: a runner process exited, a container or a Pod
    /// changed (R4, KTD5). The controller only wakes on it and runs its next
    /// step early; the step observes, checks its lease and reports as
    /// always, so an event never confirms a loss by itself. A change seen
    /// while nobody waits is kept for the next wait. Must be cancel-safe:
    /// the controller drops it whenever the long-poll or a sleep ends first.
    ///
    /// Never resolves by default: the controller then observes at its
    /// periodic pace alone. An adapter with a native event source holds a
    /// [`WakeSignal`], hands its clones to whatever follows the platform's
    /// events, and answers here with its [`WakeListener::woken`].
    fn changed(&self) -> impl Future<Output = ()> + Send {
        std::future::pending()
    }
}

/// The producer side of a backend's wake (see
/// [`ExecutionBackend::changed`]): whatever follows the platform's events
/// (a signal handler, an event stream) calls [`Self::wake`]. Cloning shares
/// it; every [`WakeListener`] subscribed to it sees every wake.
#[derive(Debug, Clone)]
pub struct WakeSignal(Arc<tokio::sync::watch::Sender<u64>>);

impl Default for WakeSignal {
    fn default() -> Self {
        Self(Arc::new(tokio::sync::watch::Sender::new(0)))
    }
}

impl WakeSignal {
    /// A signal nobody listens to yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Tells every listener the backend saw a change.
    pub fn wake(&self) {
        self.0.send_modify(|wakes| *wakes = wakes.wrapping_add(1));
    }

    /// A listener that sees the wakes from now on.
    pub fn listen(&self) -> WakeListener {
        WakeListener(tokio::sync::Mutex::new(self.0.subscribe()))
    }

    /// Whether no listener is left: an event follower can stop.
    pub fn unheard(&self) -> bool {
        self.0.receiver_count() == 0
    }

    /// Resolves once no listener is left: an event follower waiting on a
    /// quiet stream can stop without waiting for its next event.
    pub async fn deserted(&self) {
        self.0.closed().await;
    }
}

/// The consumer side of a [`WakeSignal`]: what a backend's
/// [`ExecutionBackend::changed`] waits on.
#[derive(Debug)]
pub struct WakeListener(tokio::sync::Mutex<tokio::sync::watch::Receiver<u64>>);

impl WakeListener {
    /// Resolves at the first wake this listener has not seen yet; a wake
    /// that came while nobody waited resolves it at once. Cancel-safe.
    pub async fn woken(&self) {
        let mut receiver = self.0.lock().await;
        if receiver.changed().await.is_err() {
            // Every signal is gone: nothing will ever wake it.
            std::future::pending::<()>().await;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::validate_launch_input;
    use narsor_protocol::launch::TASK_LAUNCH_SPEC_VERSION;
    use serde_json::{json, Value};

    fn spec() -> Value {
        json!({
            "version": TASK_LAUNCH_SPEC_VERSION,
            "workflow_id": "example-workflow",
            "workflow_version": 1,
            "inputs": {},
            "workspace": {},
            "environment": {},
            "resources": {},
            "definition": null,
            "ticket": "NAR-001",
            "title": "Poprawa formularza",
            "digest": "sha256:abc",
        })
    }

    /// A worker sees the secrets of its components and of its runtime's
    /// automations only; a server that does not name them leaves it every
    /// secret, and an empty list changes no identity of an older worker.
    #[test]
    fn a_worker_sees_only_the_secrets_its_server_names() {
        use super::WorkerSpec;
        use narsor_protocol::controller::WantedAutomationWorker;
        use std::collections::BTreeSet;
        let wanted = |script_secrets: Value| -> WorkerSpec {
            let mut wanted = json!({
                "image": {
                    "kind": "registry",
                    "reference": format!(
                        "registry.test/narsor-automation-image:automation-abc@sha256:{}",
                        "c".repeat(64)
                    ),
                },
                "components": [{
                    "name": "glab",
                    "secrets": [{ "name": "gitlab-token", "env": "GITLAB_TOKEN" }],
                }],
            });
            if !script_secrets.is_null() {
                wanted["script_secrets"] = script_secrets;
            }
            let wanted: WantedAutomationWorker = serde_json::from_value(wanted).unwrap();
            WorkerSpec::of(&wanted).unwrap()
        };

        let named = wanted(json!(["jira-token"]));
        let unnamed = wanted(Value::Null);

        let expected: BTreeSet<String> = ["gitlab-token", "jira-token"].map(String::from).into();
        assert_eq!(named.visible_secrets, Some(expected));
        assert_eq!(unnamed.visible_secrets, None);
        assert_ne!(named.identity, unnamed.identity);
        assert_eq!(wanted(json!([])).identity, unnamed.identity);
        // A tagged record: Kubernetes pulls it as published, the local
        // Docker mode keeps the pinned form.
        let hex = "c".repeat(64);
        assert_eq!(
            named.reference,
            format!("registry.test/narsor-automation-image:automation-abc@sha256:{hex}")
        );
        assert_eq!(
            named.image,
            format!("registry.test/narsor-automation-image@sha256:{hex}")
        );
    }

    #[test]
    fn launch_input_with_ticket_and_title_is_accepted() {
        assert_eq!(validate_launch_input(&spec()), Ok(()));
    }

    #[test]
    fn launch_input_without_ticket_title_and_definition_is_accepted() {
        let mut value = spec();
        let fields = value.as_object_mut().unwrap();
        for key in ["ticket", "title", "definition"] {
            fields.remove(key);
        }
        assert_eq!(validate_launch_input(&value), Ok(()));
    }

    #[test]
    fn other_version_is_refused() {
        let mut value = spec();
        value["version"] = json!(TASK_LAUNCH_SPEC_VERSION + 1);
        let error = validate_launch_input(&value).unwrap_err();
        assert!(error.contains("newer Narsor build"), "{error}");
    }

    #[test]
    fn empty_digest_is_refused() {
        let mut value = spec();
        value["digest"] = json!("");
        assert!(validate_launch_input(&value).is_err());
    }

    #[test]
    fn unknown_field_is_refused_by_name() {
        let mut value = spec();
        value["surprise"] = json!(1);
        let error = validate_launch_input(&value).unwrap_err();
        assert!(error.contains("surprise"), "{error}");
    }
}
