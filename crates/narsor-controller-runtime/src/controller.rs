//! The generic environment controller: reconciles a backend with the
//! control plane's desired task runner state over the controller protocol
//! (R3-R5, R12-R14, R34, R37; KTD1-KTD3).
//!
//! # One step
//!
//! 1. **Hold the lease.** Acquire the backend's fenced lease, renew it at a
//!    third of its validity, heartbeat in between. Another controller's
//!    unexpired lease puts this one in standby: it does not touch the
//!    backend at all until it holds the lease itself.
//! 2. **Know the whole desired state** and acknowledge every generation in
//!    it. The controller keeps it in a cache (KTD2): after it acquires the
//!    lease, after `forget_all`, when the cached state was read under
//!    another lease epoch and every [`ControllerConfig::full_read_interval`]
//!    it reads all of it; otherwise it reads only what changed since the
//!    response it applied last — usually nothing, and usually during the
//!    long-poll between steps, so the step itself reads nothing at all. A
//!    task that left the desired state comes as a `Forget`, and a full read
//!    prunes whatever it does not name. Reading everything after a restart
//!    or a lease change is what makes a restart, a reconnect and a lease
//!    handoff the same, boring case: the controller never relies on
//!    remembering what it did, only on what the control plane wants and what
//!    the backend shows (R14).
//! 3. **Reconcile every cached task**, every step, whether its desired state
//!    changed or not: observe its resources by deterministic
//!    identity, act, report. The rules are those of
//!    [`DesiredAction`]; in short — report `StartAccepted` before creating
//!    anything, never create a workload while one of the task's exists,
//!    never recreate a lost one on its own (a replacement needs a new
//!    desired generation), remove a live runner's compute only after its
//!    safe-point acknowledgement, and report archive complete only once
//!    workload and storage are gone.
//!
//! Between steps it sleeps briefly while something is in progress (a
//! runner starting, a deletion finishing, a safe point awaited) and
//! otherwise long-polls for new commands, which also paces the periodic
//! observation that notices a dead workload. While it holds the lease, a
//! backend event ([`ExecutionBackend::changed`]: a runner exited, a
//! container or a Pod changed) ends the wait at once (R4). An event is only
//! a reason to observe now: the step that follows checks the lease, observes
//! and reports exactly as a periodic one, so an event never confirms a loss
//! and never hurries a reader's replacement.
//!
//! # The reader
//!
//! A stopped or interrupted task an owner is reading has a read-only runner
//! beside nothing (D63): [`DesiredCommand::reader_needed`] says so, and the
//! controller starts one as a workload of its own — under its own name, with
//! a credential of its own for the task's current generation — and removes it
//! when the control plane stops asking. It takes no slot and is not the
//! task's workload: a dead reader is no lost workload and is never reported;
//! while the lease lasts it is replaced, not more often than
//! [`ControllerConfig::reader_restart_interval`]. The order that matters is
//! R15's: before a task's work is started or provisioned, or its storage
//! archived, the reader is removed and confirmed gone; and a reader never
//! starts while a working runner of the task may live.
//!
//! # What a lost connection means
//!
//! Nothing about the workloads. A controller that cannot reach the control
//! plane stops acting and retries; it never reports a runner lost because
//! *it* lost contact, and the runners keep working on their own channel
//! (R5, R14). After reconnecting it renews its lease if nobody took over —
//! or finds itself fenced and goes to standby — and reconciles from scratch.
//!
//! # What a lost observation means
//!
//! When the backend itself cannot be observed, a workload that should be
//! running is reported `WorkloadLost { state_known: false }` (→ Unknown)
//! after [`ControllerConfig::observe_failures_before_unknown`] consecutive
//! failures. A dead or vanished workload is reported
//! `WorkloadLost { state_known: true }` (→ Interrupted) at once — whatever
//! its exit code.
//!
//! An Unknown task's workload is observed again at the idle pace, as a
//! running one is (R3). Only a workload seen gone or terminated while the
//! task's storage is still there is reported `LossConfirmed`
//! (→ Interrupted). A live workload, one still being deleted, another
//! failed observation and missing storage all leave the task Unknown: a
//! runner that may still be working, or a task whose work is gone, is not
//! something to resume.
//!
//! # A launch that waits
//!
//! Right after the launch spec of a working runner is fetched, the backend
//! decides about the launch ([`ExecutionBackend::pre_launch`]). A launch it
//! makes wait (the SSH host key of a repository not yet recorded) issues no
//! runner credential and creates nothing; the task is not lost, its status
//! detail says what it waits for, and the launch is tried again after
//! [`ControllerConfig::launch_retry_interval`]. A backend that finds the same
//! at creation ([`BackendErrorKind::Waiting`]) is handled the same way.
//!
//! # What a start is made from
//!
//! A task that starts on a backend that runs images gets the files and the
//! `start` scripts of the components that are both in its image and in the
//! active catalogue version, also when its environment is pinned
//! ([`crate::component_start`]). Profile, image and components come in one
//! answer of the server ([`ControllerLink::active_runtime`]), so that they
//! are of one version. When a file in it is gone meanwhile, the controller
//! asks for a new answer. A file with a wrong hash stops the start.
//!
//! When the active version changes, and every [`COPIES_INTERVAL`], the
//! controller lets the backend create the copies of the new components and
//! remove the ones that nothing uses any more
//! ([`ExecutionBackend::keep_component_copies`]). In the same pass it lets the
//! backend remove its old images ([`ExecutionBackend::collect_images`]), but
//! only for a new active version and every [`IMAGES_INTERVAL`].
//!
//! # The task egress allowlist
//!
//! Each heartbeat answer names the revision of the instance's effective
//! task egress allowlist. When it is not the revision written last, the
//! controller reads the list ([`ControllerLink::task_egress`]) and lets the
//! backend write it where the filters of running task Pods read it
//! ([`ExecutionBackend::keep_task_egress`]). A failed read or write is
//! logged and tried again at the next heartbeat.
//!
//! The controller never replaces a lost workload by itself (R13). A
//! replacement comes only with a new desired generation: an owner's
//! `start`/`resume`, or the control plane's resume policy, which acts on
//! Interrupted tasks alone.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::time::Duration;

use chrono::Utc;
use tokio::time::Instant;

use crate::automation_worker::AutomationWorkers;
use crate::backend::{
    BackendError, BackendErrorKind, ExecutionBackend, PreLaunch, ProvisioningFailureCause, Removal,
    RunnerCredential, TaskObservation, TaskResources, WorkloadLaunch, WorkloadPhase, WorkloadState,
    WorkloadTermination,
};
use crate::component_start::{ComponentCopy, ComponentFiles, FetchProblem, LaunchStart};
use crate::environment::{published_image, requested_profile};
use crate::launch_specs::{verify_launch_spec, LaunchSpecs};
use narsor_model::domain::{ResolvedEnvironment, TaskLaunchSpec};
use narsor_protocol::controller::{
    AckResponse, ActiveRuntime, ActiveRuntimeQuery, CatalogueVersionId,
    ClaimSecretRequestsResponse, CommandAck, CommandsResponse, ControllerTaskEgress, DesiredAction,
    DesiredCommand, EnvironmentReport, EnvironmentReportResponse, HeartbeatRequest,
    HeartbeatResponse, ImageCapability, LeaseView, Observation, ObservedSummary,
    ObserverWorkerCredentialRequest, ObserverWorkerCredentialResponse, RemainingResource,
    ReportRequest, ReportResponse, ResourceIdentity, ResourcePart, RunnerCredentialRequest,
    RunnerCredentialResponse, RunnerState, RuntimeKind, SecretOutcome,
};
use narsor_protocol::identifier::TaskId;
use narsor_protocol::launch::unrunnable_launch_spec_version;
use narsor_shared::api_error::ClientError;
use serde_json::Value;

/// Refusal codes that mean "this controller no longer holds the lease".
const LEASE_CODES: [&str; 4] = [
    "stale_lease",
    "lease_expired",
    "lease_not_held",
    "lease_held",
];

/// The controller's way to the control plane: the controller protocol.
///
/// [`ControllerClient`] is the production implementation (HTTP, outbound
/// from the backend's environment). The trait exists so tests can sever and
/// restore the connection ([`crate::testkit::SeverableLink`]) without
/// changing a line of the controller.
pub trait ControllerLink: Send + Sync + 'static {
    /// `POST /controller/v1/lease`.
    fn acquire_lease(
        &self,
        ttl_secs: Option<u64>,
    ) -> impl Future<Output = Result<LeaseView, ClientError>> + Send;
    /// `POST /controller/v1/lease/renew`.
    fn renew_lease(
        &self,
        epoch: u64,
        ttl_secs: Option<u64>,
    ) -> impl Future<Output = Result<LeaseView, ClientError>> + Send;
    /// `POST /controller/v1/lease/release`.
    fn release_lease(
        &self,
        epoch: u64,
    ) -> impl Future<Output = Result<LeaseView, ClientError>> + Send;
    /// `POST /controller/v1/heartbeat`, carrying `report` (the image
    /// capability).
    fn heartbeat(
        &self,
        report: &HeartbeatRequest,
    ) -> impl Future<Output = Result<HeartbeatResponse, ClientError>> + Send;
    /// `GET /controller/v1/runtime`: the profile of `query`, the image of
    /// the runner and the component starts, all of the active catalogue.
    fn active_runtime(
        &self,
        query: &ActiveRuntimeQuery,
    ) -> impl Future<Output = Result<ActiveRuntime, ClientError>> + Send;
    /// `GET /controller/v1/task-egress`: the effective task egress
    /// allowlist of the instance and its revision.
    fn task_egress(&self)
        -> impl Future<Output = Result<ControllerTaskEgress, ClientError>> + Send;
    /// `POST /controller/v1/secret-requests/claim`: the owner's secret
    /// requests that wait, with their values. Only the lease holder may.
    fn claim_secret_requests(
        &self,
    ) -> impl Future<Output = Result<ClaimSecretRequestsResponse, ClientError>> + Send;
    /// `POST /controller/v1/secret-requests/{id}/result`: what the backend
    /// did with one claimed request. It carries no value.
    fn send_secret_result(
        &self,
        id: &str,
        outcome: &SecretOutcome,
    ) -> impl Future<Output = Result<(), ClientError>> + Send;
    /// `GET /controller/v1/component-files/{sha256}`: one component file or
    /// `start` script, not checked against its hash. Refused with
    /// `component_file_gone` when no kept version has it.
    fn component_file(
        &self,
        sha256: &str,
    ) -> impl Future<Output = Result<Vec<u8>, ClientError>> + Send;
    /// `GET /controller/v1/commands`: the whole desired state without
    /// `since`, else what changed since the response with that cursor,
    /// waiting up to `wait_secs` for a change.
    fn commands(
        &self,
        wait_secs: u64,
        since: Option<u64>,
    ) -> impl Future<Output = Result<CommandsResponse, ClientError>> + Send;
    /// `POST /controller/v1/acks`.
    fn acknowledge(
        &self,
        acks: Vec<CommandAck>,
    ) -> impl Future<Output = Result<AckResponse, ClientError>> + Send;
    /// `POST /controller/v1/reports`.
    fn report(
        &self,
        report: &ReportRequest,
    ) -> impl Future<Output = Result<ReportResponse, ClientError>> + Send;
    /// `POST /controller/v1/tasks/:task_id/runner-credentials`.
    fn issue_runner_credential(
        &self,
        task_id: &str,
        request: &RunnerCredentialRequest,
    ) -> impl Future<Output = Result<RunnerCredentialResponse, ClientError>> + Send;
    /// `POST /controller/v1/tasks/:task_id/reader-credentials`: the
    /// credential of a read-only runner (D63). Refused with
    /// `reader_not_wanted` unless the control plane wants a reader for the
    /// task right now.
    fn issue_reader_credential(
        &self,
        task_id: &str,
        request: &RunnerCredentialRequest,
    ) -> impl Future<Output = Result<RunnerCredentialResponse, ClientError>> + Send;
    /// `GET /controller/v1/tasks/:task_id/launch-spec?generation=N`: the
    /// task's sealed launch spec, as JSON. Refused with `stale_generation`
    /// once the task moved past `generation`.
    fn fetch_launch_spec(
        &self,
        task_id: &str,
        generation: u64,
    ) -> impl Future<Output = Result<Value, ClientError>> + Send;
    /// `PUT /controller/v1/tasks/:task_id/environment`: pins the
    /// environment the controller assembled for a task whose spec leaves
    /// it to the controller. Refused with `stale_generation` once the task
    /// moved past the report's generation.
    fn report_environment(
        &self,
        task_id: &str,
        report: &EnvironmentReport,
    ) -> impl Future<Output = Result<EnvironmentReportResponse, ClientError>> + Send;
    /// `POST /controller/v1/observer-worker-credentials`: the credential of
    /// one automation worker incarnation; it replaces the one before.
    /// Refused unless this controller must run the worker.
    fn issue_observer_worker_credential(
        &self,
        request: &ObserverWorkerCredentialRequest,
    ) -> impl Future<Output = Result<ObserverWorkerCredentialResponse, ClientError>> + Send;
    /// `POST /controller/v1/observer-worker-credentials/revoke`: ends the
    /// credential of an incarnation; one already replaced is no error.
    fn revoke_observer_worker_credential(
        &self,
        request: &ObserverWorkerCredentialRequest,
    ) -> impl Future<Output = Result<(), ClientError>> + Send;
}

/// Longest time a stopping controller spends on removing its automation
/// worker: with the lease release after it, inside a supervisor's stop
/// timeout of ten seconds.
const WORKER_STOP_TIMEOUT: Duration = Duration::from_secs(4);

/// How often the backend's copies of components are looked at while the
/// active catalogue version stays the same: a copy that a container still
/// used goes away after it.
const COPIES_INTERVAL: Duration = Duration::from_secs(60);

/// How often the old images are looked at while the active catalogue version
/// stays the same. It is longer than [`COPIES_INTERVAL`]: a look lists every
/// image of the engine, and nothing waits for the space.
const IMAGES_INTERVAL: Duration = Duration::from_secs(3600);

/// How many answers about the active catalogue one start asks for while
/// each names files that an activation removed meanwhile.
const MAX_ANSWERS: usize = 5;

/// Timing and policy of a controller.
#[derive(Debug, Clone)]
pub struct ControllerConfig {
    /// The control-plane URL handed to runners. Not necessarily the one the
    /// controller itself uses: a runner reaches the control plane from
    /// inside the workload's network.
    pub runner_control_plane_url: String,
    /// Validity asked for the lease; renewed at a third of it.
    pub lease_ttl: Duration,
    /// Longest wait for new commands while nothing is in progress — also
    /// how often a running workload is observed.
    pub poll_wait: Duration,
    /// Pause between steps while something is in progress.
    pub settle_interval: Duration,
    /// Pause before retrying an unreachable control plane or a lease held
    /// by another controller.
    pub retry_interval: Duration,
    /// Least time between heartbeats.
    pub heartbeat_interval: Duration,
    /// Consecutive failed observations of a task that should be running
    /// before it is reported Unknown (R13). At least 1.
    pub observe_failures_before_unknown: u32,
    /// Least time between two attempts to start a task's read-only runner
    /// after one died or could not start: a reader that cannot read (its
    /// storage is busy, its image will not start) is not restarted in a
    /// tight loop while the owner's lease lasts.
    pub reader_restart_interval: Duration,
    /// How often the whole desired state is read even though nothing
    /// suggests the cached one is wrong: a safety net under the incremental
    /// reads (KTD2). Five minutes by default — rare enough that an idle
    /// backend's traffic stays near nothing, often enough that a change an
    /// incremental read could ever miss is caught within minutes.
    pub full_read_interval: Duration,
    /// How long a launch the backend makes wait ([`PreLaunch::Wait`]) waits
    /// before it is tried again: ten seconds by default, slow enough that a
    /// task waiting for a host that does not answer costs nearly nothing.
    pub launch_retry_interval: Duration,
}

impl ControllerConfig {
    /// The default policy, handing runners `runner_control_plane_url`.
    pub fn new(runner_control_plane_url: impl Into<String>) -> Self {
        Self {
            runner_control_plane_url: runner_control_plane_url.into(),
            lease_ttl: Duration::from_secs(60),
            poll_wait: Duration::from_secs(10),
            settle_interval: Duration::from_millis(500),
            retry_interval: Duration::from_secs(2),
            heartbeat_interval: Duration::from_secs(15),
            observe_failures_before_unknown: 3,
            reader_restart_interval: Duration::from_secs(5),
            full_read_interval: Duration::from_secs(300),
            launch_retry_interval: Duration::from_secs(10),
        }
    }

    fn lease_ttl_secs(&self) -> u64 {
        self.lease_ttl.as_secs().max(1)
    }

    fn renew_after(&self) -> Duration {
        Duration::from_secs(self.lease_ttl_secs()) / 3
    }
}

/// What one [`Controller::step`] ended in, which decides how long to wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    /// Every task is where it should be; wait for new commands.
    Idle,
    /// Something is in progress; look again soon.
    Settling,
    /// Nothing is in progress, but the backend makes a launch wait (see
    /// [`ControllerConfig::launch_retry_interval`]).
    Waiting,
    /// Another controller holds the lease (or this identity cannot act);
    /// nothing was touched.
    Standby,
    /// The control plane could not be reached; nothing was inferred.
    Disconnected,
}

/// Where the controller stands, for operators and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControllerStatus {
    /// Not holding the lease.
    Standby,
    /// Holding the lease at this epoch.
    Active {
        /// Fencing epoch.
        epoch: u64,
    },
}

/// Why a step stopped early. Neither says anything about workloads.
#[derive(Debug)]
pub(crate) enum Interrupt {
    /// The control plane is unreachable.
    Disconnected(String),
    /// The lease is gone (taken over, expired and fenced, revoked).
    Fenced(String),
}

/// A protocol call that did not succeed.
enum CallError {
    Interrupt(Interrupt),
    /// The control plane refused: the desired state moved on, re-read it.
    Refused(String),
}

impl From<ClientError> for CallError {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Unavailable(message) | ClientError::Server(message) => {
                Self::Interrupt(Interrupt::Disconnected(message))
            }
            // A revoked identity can no longer act; it must not touch the
            // backend any more than a fenced one.
            ClientError::Unauthorized
            | ClientError::Forbidden
            | ClientError::Credential(_)
            | ClientError::LoginNeeded { .. } => {
                Self::Interrupt(Interrupt::Fenced("controller credential refused".into()))
            }
            ClientError::Refused { code, message } if LEASE_CODES.contains(&code.as_str()) => {
                Self::Interrupt(Interrupt::Fenced(format!("{code}: {message}")))
            }
            ClientError::Refused { code, message }
            | ClientError::Request { code, message }
            | ClientError::Degraded { code, message, .. } => {
                Self::Refused(format!("{code}: {message}"))
            }
            ClientError::Conflict => Self::Refused("conflict".into()),
            ClientError::NotFound => Self::Refused("task not found for this backend".into()),
        }
    }
}

/// Splits a call's failure: a refusal is the inner `Err`; losing the
/// control plane or the lease ends the pass.
pub(crate) fn refusal_of<T>(
    result: Result<T, ClientError>,
) -> Result<Result<T, String>, Interrupt> {
    match result.map_err(CallError::from) {
        Ok(value) => Ok(Ok(value)),
        Err(CallError::Refused(reason)) => Ok(Err(reason)),
        Err(CallError::Interrupt(interrupt)) => Err(interrupt),
    }
}

/// Whether an environment the controller assembles is pinned as the task's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pin {
    /// For the task's runner: the control plane pins it before it is used.
    Pin,
    /// For a reader only: neither reported nor kept, so a pending refresh
    /// stays for the next start.
    ReaderOnly,
}

/// Why no launch spec is at hand.
enum SpecMissing {
    /// The fetch was refused (a stale generation, for one): the desired
    /// state moved on, re-read it.
    Refused,
    /// The spec is malformed or its content does not match the command's
    /// digest: nothing may be created from it.
    Invalid,
    /// The controller cannot assemble the task's environment: what is
    /// missing or wrong, for the owner.
    Environment(String),
    /// The spec reads, but this build does not run its version (a
    /// stored-only version): why, for the owner. Only [`Pin::Pin`] asks.
    Unrunnable(String),
    /// The backend makes the launch wait ([`PreLaunch::Wait`]): the status
    /// detail. Only [`Pin::Pin`] asks.
    Waiting(String),
    /// The backend refuses the launch ([`PreLaunch::Refuse`]): why, for the
    /// owner. Only [`Pin::Pin`] asks.
    Rejected(String),
}

/// What a task starts from, all of one catalogue version.
struct ActiveStart {
    runtime: ActiveRuntime,
    /// The components of the runner; empty when they were not asked for.
    components: Vec<ComponentCopy>,
}

impl ActiveStart {
    /// What a workload in `environment` gets of it.
    fn of(self, environment: &ResolvedEnvironment) -> LaunchStart {
        let in_image = |copy: &ComponentCopy| {
            let name = &copy.manifest().component;
            let installed = &environment.image_components;
            installed.iter().any(|component| component.name == *name)
        };
        let active_image = self
            .runtime
            .image
            .as_ref()
            .and_then(|published| published_image(&published.record.image).ok());
        LaunchStart {
            version: self.runtime.version,
            components: self.components.into_iter().filter(in_image).collect(),
            image_outdated: match (&environment.base_image, active_image) {
                (Some(own), Some(active)) => own.pinned != active.pinned,
                _ => false,
            },
        }
    }
}

/// How one task's reconciliation ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Progress {
    Settled,
    Settling,
    /// A launch waits for the backend's computer.
    Waiting,
}

/// The lease this controller holds.
#[derive(Debug, Clone, Copy)]
struct HeldLease {
    epoch: u64,
    renewed_at: Instant,
    heartbeat_at: Instant,
}

/// A generic controller driving one backend.
pub struct Controller<B, L> {
    backend: B,
    link: L,
    config: ControllerConfig,
    lease: Option<HeldLease>,
    /// Generations already acknowledged, to avoid resending them.
    acknowledged: HashMap<TaskId, u64>,
    /// Consecutive failed observations per task.
    observe_failures: HashMap<TaskId, u32>,
    /// The last status report per task, so an unchanged one is not resent.
    last_status: HashMap<TaskId, (u64, ObservedSummary, Option<ResourceIdentity>)>,
    /// Tasks whose runner was seen gone during a pause while the desired
    /// state did not yet show its safe point: judged again on a desired
    /// state read after that observation.
    exited_before_ack: HashSet<TaskId>,
    /// Tasks whose loss confirmation the control plane refused (one that
    /// predates `LossConfirmed`): said once at warn, then only at debug.
    loss_confirmation_refused: OncePerTask,
    /// Tasks seen to have no reader, and none started since: their reader is
    /// not looked for again until one is wanted, so a backend holding many
    /// stopped tasks is not asked about each one's reader at every step.
    readers_clear: HashSet<TaskId>,
    /// When a task's reader may be started again (see
    /// [`ControllerConfig::reader_restart_interval`]).
    reader_retry_at: HashMap<TaskId, Instant>,
    /// When a task whose launch the backend made wait is tried again (see
    /// [`ControllerConfig::launch_retry_interval`]).
    launch_retry_at: HashMap<TaskId, Instant>,
    /// The launch specs fetched and verified, shared with a backend that
    /// needs them after creation (KTD4). A verified spec of a generation
    /// never changes, so a lease change keeps them.
    launch_specs: LaunchSpecs,
    /// The desired state as last read (KTD2), every task of which is
    /// reconciled at every step.
    desired: DesiredCache,
    /// The last commands response applied said that the owner's secret
    /// requests wait: the next step claims and does them.
    secret_requests_waiting: bool,
    /// The report the last heartbeat sent: a different one is sent at
    /// once, without waiting for the heartbeat interval.
    last_report: Option<HeartbeatRequest>,
    /// The instance's automation workers, for a backend that runs them.
    automation_workers: AutomationWorkers,
    /// The component files fetched so far.
    component_files: ComponentFiles,
    /// The active catalogue version, as the last heartbeat said.
    catalogue: Option<CatalogueVersionId>,
    /// For which version, and when, the backend's copies of components were
    /// brought in line last.
    copies_kept: Option<(Option<CatalogueVersionId>, Instant)>,
    /// The same for the old images. It stays as it is while the images that
    /// are needed are not all known, so the next pass tries again.
    images_collected: Option<(Option<CatalogueVersionId>, Instant)>,
    /// The revision of the task egress allowlist that the backend wrote
    /// last; a heartbeat that names another one has it read and written.
    task_egress_written: Option<String>,
}

/// The cached desired state and where it was read.
#[derive(Debug, Default)]
struct DesiredCache {
    commands: BTreeMap<TaskId, DesiredCommand>,
    /// The cursor of the response applied last; `None` until a full read.
    cursor: Option<u64>,
    /// The lease epoch the state was read under.
    lease_epoch: Option<u64>,
    /// When the whole desired state was read last.
    full_read_at: Option<Instant>,
    /// Whether the long-poll since the last step brought the cache up to
    /// date, so the next step needs no read of its own.
    fresh: bool,
}

impl DesiredCache {
    /// Whether the next read must be a full one.
    fn needs_full_read(&self, epoch: u64, interval: Duration) -> bool {
        self.cursor.is_none()
            || self.lease_epoch != Some(epoch)
            || self.full_read_at.is_none_or(|at| at.elapsed() >= interval)
    }

    /// Takes a response in; true when tasks may have left the cache (a full
    /// read, or a `Forget`), so what is kept about them is pruned.
    fn apply(&mut self, response: CommandsResponse) -> bool {
        let mut forgot = response.full;
        if response.full {
            self.commands = response
                .commands
                .into_iter()
                .filter(|command| command.action != DesiredAction::Forget)
                .map(|command| (command.task_id.clone(), command))
                .collect();
            self.full_read_at = Some(Instant::now());
        } else {
            for command in response.commands {
                if command.action == DesiredAction::Forget {
                    forgot |= self.commands.remove(&command.task_id).is_some();
                } else {
                    self.commands.insert(command.task_id.clone(), command);
                }
            }
        }
        self.cursor = Some(response.cursor);
        self.lease_epoch = Some(response.lease_epoch);
        forgot
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

impl<B: ExecutionBackend, L: ControllerLink> Controller<B, L> {
    /// A controller for `backend` talking to the control plane over `link`.
    pub fn new(backend: B, link: L, config: ControllerConfig) -> Self {
        let launch_specs = backend.launch_specs().unwrap_or_default();
        Self {
            backend,
            link,
            config,
            lease: None,
            acknowledged: HashMap::new(),
            observe_failures: HashMap::new(),
            last_status: HashMap::new(),
            exited_before_ack: HashSet::new(),
            loss_confirmation_refused: OncePerTask::default(),
            readers_clear: HashSet::new(),
            reader_retry_at: HashMap::new(),
            launch_retry_at: HashMap::new(),
            launch_specs,
            desired: DesiredCache::default(),
            last_report: None,
            automation_workers: AutomationWorkers::default(),
            component_files: ComponentFiles::default(),
            catalogue: None,
            copies_kept: None,
            images_collected: None,
            task_egress_written: None,
            secret_requests_waiting: false,
        }
    }

    /// The backend it drives.
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Whether it holds the lease (as far as it knows).
    pub fn status(&self) -> ControllerStatus {
        match self.lease {
            Some(lease) => ControllerStatus::Active { epoch: lease.epoch },
            None => ControllerStatus::Standby,
        }
    }

    /// Runs until `shutdown` resolves, then gives the lease up so another
    /// controller can take over at once. Dropping (aborting) the future
    /// instead models a crash: the lease then lapses on its own.
    pub async fn run(mut self, shutdown: impl Future<Output = ()> + Send) {
        tokio::pin!(shutdown);
        loop {
            let outcome = tokio::select! {
                _ = &mut shutdown => break,
                outcome = self.step() => outcome,
            };
            tokio::select! {
                _ = &mut shutdown => break,
                _ = self.pause(outcome) => {}
            }
        }
        let stopped = tokio::time::timeout(
            WORKER_STOP_TIMEOUT,
            self.automation_workers.stop(&self.backend, &self.link),
        );
        if stopped.await.is_err() {
            tracing::warn!("controller: removing the automation workers took too long");
        }
        if let Some(lease) = self.lease.take() {
            if let Err(error) = self.link.release_lease(lease.epoch).await {
                tracing::debug!(%error, "controller: could not release the lease");
            }
        }
    }

    /// One reconciliation pass over every task of the backend.
    pub async fn step(&mut self) -> StepOutcome {
        match self.try_step().await {
            Ok(Progress::Settled) => StepOutcome::Idle,
            Ok(Progress::Settling) => StepOutcome::Settling,
            Ok(Progress::Waiting) => StepOutcome::Waiting,
            Err(Interrupt::Disconnected(reason)) => {
                tracing::warn!(%reason, "controller: control plane unreachable; holding still");
                StepOutcome::Disconnected
            }
            Err(Interrupt::Fenced(reason)) => {
                if self.lease.take().is_some() {
                    tracing::warn!(%reason, "controller: lease lost; standing by");
                }
                self.forget_all();
                StepOutcome::Standby
            }
        }
    }

    /// The wait after a step. While idle it long-polls for a change of the
    /// desired state, and a change it brings is applied to the cache at once.
    ///
    /// While it holds the lease, a backend event ([`ExecutionBackend::changed`])
    /// ends any wait early (R4): the next step then observes, as it would
    /// have at the periodic pace. A long-poll dropped this way applied
    /// nothing, so the cache is not fresh and that step reads what changed.
    /// In standby nothing is observed, so events are not listened to.
    async fn pause(&mut self, outcome: StepOutcome) {
        let listening = self.lease.is_some();
        let polled = match outcome {
            StepOutcome::Settling => {
                self.sleep_or_wake(self.config.settle_interval, listening)
                    .await;
                return;
            }
            StepOutcome::Standby | StepOutcome::Disconnected => {
                tokio::time::sleep(self.config.retry_interval).await;
                return;
            }
            StepOutcome::Idle | StepOutcome::Waiting => {
                // Never wait past the next renewal, nor past the next try of
                // a waiting launch.
                let until_renewal = self.lease.map_or(Duration::ZERO, |lease| {
                    (lease.renewed_at + self.config.renew_after())
                        .saturating_duration_since(Instant::now())
                });
                let mut wait = self.config.poll_wait.min(until_renewal);
                if outcome == StepOutcome::Waiting {
                    wait = wait.min(self.config.launch_retry_interval);
                }
                let wait_secs = wait.as_secs();
                if wait_secs == 0 || !listening {
                    self.sleep_or_wake(wait.max(self.config.settle_interval), listening)
                        .await;
                    return;
                }
                tokio::select! {
                    polled = self.link.commands(wait_secs, self.desired.cursor) => polled,
                    () = self.backend.changed() => {
                        tracing::debug!("controller: backend event; observing now");
                        return;
                    }
                }
            }
        };
        let epoch = self.lease.map(|lease| lease.epoch);
        match polled {
            // Read under another epoch, it is not this lease's to apply:
            // the next step finds out properly.
            Ok(response) if Some(response.lease_epoch) == epoch => {
                self.apply(response);
                self.desired.fresh = true;
            }
            Ok(_) => {}
            Err(error) => {
                // Whatever it was, the next step finds out properly.
                tracing::debug!(%error, "controller: long-poll failed");
                self.sleep_or_wake(self.config.settle_interval, true).await;
            }
        }
    }

    /// Sleeps for `duration`, or until a backend event when `listening`.
    async fn sleep_or_wake(&self, duration: Duration, listening: bool) {
        if !listening {
            tokio::time::sleep(duration).await;
            return;
        }
        tokio::select! {
            () = tokio::time::sleep(duration) => {}
            () = self.backend.changed() => {
                tracing::debug!("controller: backend event; observing now");
            }
        }
    }

    async fn try_step(&mut self) -> Result<Progress, Interrupt> {
        // Fresh only for the step right after the long-poll that read it.
        let fresh = std::mem::take(&mut self.desired.fresh);
        let epoch = self.ensure_lease().await?;
        let full = self
            .desired
            .needs_full_read(epoch, self.config.full_read_interval);
        if full || !fresh {
            let since = if full { None } else { self.desired.cursor };
            let response = self.call(self.link.commands(0, since)).await?;
            let Ok(response) = response else {
                return Ok(Progress::Settling);
            };
            if response.lease_epoch != epoch {
                return Err(Interrupt::Fenced(format!(
                    "commands were read under epoch {}, not {epoch}",
                    response.lease_epoch
                )));
            }
            self.apply(response);
        }
        if std::mem::take(&mut self.secret_requests_waiting) {
            self.serve_secret_requests().await?;
        }

        let commands: Vec<DesiredCommand> = self.desired.commands.values().cloned().collect();
        self.acknowledge(&commands).await?;
        let mut progress = Progress::Settled;
        for command in &commands {
            match self.reconcile(epoch, command).await? {
                Progress::Settling => progress = Progress::Settling,
                Progress::Waiting if progress == Progress::Settled => {
                    progress = Progress::Waiting;
                }
                _ => {}
            }
        }
        // Also for a backend that runs none: an earlier run of this
        // controller, in another mode, may have left one.
        let worker = self
            .automation_workers
            .reconcile(
                &self.backend,
                &self.link,
                &self.component_files,
                &self.config.runner_control_plane_url,
                Instant::now(),
            )
            .await?;
        if worker == Progress::Settling {
            progress = Progress::Settling;
        }
        self.keep_component_copies().await?;
        Ok(progress)
    }

    /// Whether the backend runs tasks in images, and so gives them the
    /// components of the active catalogue. One that cannot tell its images
    /// yet does: a task must not start without its files.
    fn runs_images(&self) -> bool {
        self.backend.image_capability() != Some(ImageCapability::None)
    }

    /// Brings the backend's copies of components and its old images in line
    /// with the versions of the catalogue, when that is due. A failure is
    /// tried again at the next time.
    async fn keep_component_copies(&mut self) -> Result<(), Interrupt> {
        let is_due = |last: &Option<(Option<CatalogueVersionId>, Instant)>, interval| {
            last.as_ref()
                .is_none_or(|(version, at)| *version != self.catalogue || at.elapsed() >= interval)
        };
        let collects_images = is_due(&self.images_collected, IMAGES_INTERVAL);
        if !is_due(&self.copies_kept, COPIES_INTERVAL) || !self.runs_images() {
            return Ok(());
        }
        self.copies_kept = Some((self.catalogue.clone(), Instant::now()));
        // Before the question to the server: a version that is sent in between
        // is in one of the two answers, or in both.
        let mut unsent = if collects_images {
            self.backend.unsent_images().await
        } else {
            BTreeMap::new()
        };
        let asked = self
            .link
            .active_runtime(&ActiveRuntimeQuery::default())
            .await;
        let active = match refusal_of(asked)? {
            Ok(active) => active,
            Err(reason) => {
                tracing::warn!(%reason, "controller: the active catalogue cannot be read");
                return Ok(());
            }
        };
        if let Some(mut kept) = active.kept_images.filter(|_| collects_images) {
            // Without both answers an image that is needed could go.
            if let Some(unsent) = unsent.remove(&kept.instance) {
                kept.images.extend(unsent);
                self.backend.collect_images(kept).await;
                self.images_collected = Some((self.catalogue.clone(), Instant::now()));
            }
        }
        // The copies of every runtime: the owner's and those of the sets.
        let of_sets = active
            .set_start
            .into_values()
            .flat_map(BTreeMap::into_values);
        let manifests: Vec<_> = active
            .start
            .into_values()
            .chain(of_sets)
            .flatten()
            .collect();
        let copies = match self.component_files.fetch(&self.link, &manifests).await? {
            Ok(copies) => copies,
            Err(problem) => {
                tracing::warn!(?problem, "controller: component files cannot be fetched");
                return Ok(());
            }
        };
        self.component_files.keep_only(&copies);
        if let Err(error) = self.backend.keep_component_copies(&copies).await {
            tracing::warn!(%error, "controller: the copies of components cannot be updated");
        }
        Ok(())
    }

    /// What the active catalogue starts the task `task_id` from: the image
    /// and the runner's components of the task's runtime, the profile, when
    /// one is named, and the components only when `with_components`. The
    /// error is for the owner.
    async fn active_start(
        &self,
        task_id: &TaskId,
        profile: Option<&str>,
        with_components: bool,
    ) -> Result<Result<ActiveStart, String>, Interrupt> {
        let query = ActiveRuntimeQuery {
            profile: profile.map(str::to_string),
            task: Some(task_id.clone()),
        };
        for _ in 0..MAX_ANSWERS {
            let runtime = match self.call(self.link.active_runtime(&query)).await? {
                Ok(runtime) => runtime,
                Err(reason) => {
                    return Ok(Err(format!(
                        "the active catalogue cannot be read: {reason}"
                    )))
                }
            };
            let manifests = match runtime.start.get(&RuntimeKind::Runner) {
                Some(manifests) if with_components => manifests.as_slice(),
                _ => &[],
            };
            match self.component_files.fetch(&self.link, manifests).await? {
                Ok(components) => {
                    return Ok(Ok(ActiveStart {
                        runtime,
                        components,
                    }))
                }
                Err(FetchProblem::Gone) => {}
                Err(FetchProblem::Refused(problem)) => return Ok(Err(problem)),
            }
        }
        // A step later the server answers again.
        Err(Interrupt::Disconnected(
            "the catalogue changed while its component files were read".into(),
        ))
    }

    /// The report of the next heartbeat.
    fn heartbeat_report(&self) -> HeartbeatRequest {
        let mut report = self.backend.heartbeat_report();
        if report.automation_worker.is_some() {
            let (owner, sets) = self.automation_workers.report();
            report.automation_worker = Some(owner);
            report.set_automation_workers = sets;
        }
        report
    }

    /// Sends `report` and takes in which automation workers the server
    /// wants, and a new task egress allowlist.
    async fn heartbeat(&mut self, report: HeartbeatRequest) -> Result<(), Interrupt> {
        if let Ok(answer) = self.call(self.link.heartbeat(&report)).await? {
            self.automation_workers
                .want(answer.automation_worker, answer.set_automation_workers);
            self.catalogue = answer.catalogue;
            if let Some(revision) = answer.task_egress {
                self.keep_task_egress(&revision).await?;
            }
        }
        self.last_report = Some(report);
        Ok(())
    }

    /// Reads the task egress allowlist and has the backend write it, when
    /// `revision`, the one the heartbeat named, is not the one written
    /// last. A failure is logged and tried again at the next heartbeat.
    async fn keep_task_egress(&mut self, revision: &str) -> Result<(), Interrupt> {
        if self.task_egress_written.as_deref() == Some(revision) {
            return Ok(());
        }
        let allowlist = match self.call(self.link.task_egress()).await? {
            Ok(allowlist) => allowlist,
            Err(reason) => {
                tracing::warn!(%reason, "controller: the task egress allowlist cannot be read");
                return Ok(());
            }
        };
        let url = &self.config.runner_control_plane_url;
        match self.backend.keep_task_egress(&allowlist, url).await {
            // The revision read, which a change since the heartbeat may
            // have made newer than the one it named.
            Ok(()) => self.task_egress_written = Some(allowlist.revision),
            Err(error) => {
                tracing::warn!(%error, "controller: the task egress allowlist cannot be written");
            }
        }
        Ok(())
    }

    /// Claims the owner's secret requests that wait and has the backend do
    /// each, in order, sending each outcome before the next. A request whose
    /// outcome cannot be sent is dropped: its owner gets a timeout and runs
    /// the command again. A value goes to the backend only; no log line
    /// carries it.
    async fn serve_secret_requests(&mut self) -> Result<(), Interrupt> {
        let requests = match self.call(self.link.claim_secret_requests()).await? {
            Ok(claimed) => claimed.requests,
            Err(reason) => {
                tracing::warn!(%reason, "controller: the secret requests cannot be claimed");
                return Ok(());
            }
        };
        for request in requests {
            let outcome = self.backend.secret(request.op).await;
            if let Err(reason) = self
                .call(self.link.send_secret_result(&request.id, &outcome))
                .await?
            {
                tracing::warn!(
                    request = %request.id,
                    %reason,
                    "controller: the outcome of a secret request cannot be sent"
                );
            }
        }
        Ok(())
    }

    /// Applies a read of the desired state to the cache. Tasks that left it
    /// (archived, or no longer admitted) take what this controller
    /// remembered about them along.
    fn apply(&mut self, response: CommandsResponse) {
        self.secret_requests_waiting = response.secret_requests;
        if !self.desired.apply(response) {
            return;
        }
        let live = &self.desired.commands;
        self.acknowledged.retain(|task, _| live.contains_key(task));
        self.observe_failures
            .retain(|task, _| live.contains_key(task));
        self.last_status.retain(|task, _| live.contains_key(task));
        self.exited_before_ack
            .retain(|task| live.contains_key(task));
        self.readers_clear.retain(|task| live.contains_key(task));
        self.reader_retry_at
            .retain(|task, _| live.contains_key(task));
        self.launch_retry_at
            .retain(|task, _| live.contains_key(task));
        self.launch_specs.retain(|task| live.contains_key(task));
    }

    /// Holds the lease: acquires, renews or heartbeats as due. A heartbeat
    /// is due when the interval has passed, or at once when the backend's
    /// report changed since the last one sent (a Docker daemon that stopped
    /// or started answering holds or releases admissions).
    async fn ensure_lease(&mut self) -> Result<u64, Interrupt> {
        let now = Instant::now();
        if let Some(mut lease) = self.lease {
            if now.duration_since(lease.renewed_at) < self.config.renew_after() {
                let report = self.heartbeat_report();
                if now.duration_since(lease.heartbeat_at) >= self.config.heartbeat_interval
                    || self.last_report.as_ref() != Some(&report)
                {
                    self.heartbeat(report).await?;
                    lease.heartbeat_at = now;
                    self.lease = Some(lease);
                }
                return Ok(lease.epoch);
            }
            let ttl = Some(self.config.lease_ttl_secs());
            match self.link.renew_lease(lease.epoch, ttl).await {
                Ok(view) => {
                    self.lease = Some(HeldLease {
                        epoch: view.epoch,
                        renewed_at: now,
                        // A renewal is no heartbeat: only a heartbeat's
                        // answer says which automation worker is wanted.
                        heartbeat_at: lease.heartbeat_at,
                    });
                    return Ok(view.epoch);
                }
                Err(error) => match CallError::from(error) {
                    CallError::Interrupt(Interrupt::Fenced(reason)) => {
                        tracing::warn!(%reason, "controller: lease could not be renewed");
                        self.lease = None;
                        self.forget_all();
                    }
                    CallError::Interrupt(interrupt) => return Err(interrupt),
                    CallError::Refused(reason) => return Err(Interrupt::Fenced(reason)),
                },
            }
        }

        // The report goes first: the server admits tasks when it grants the
        // lease, and it must not admit them on what an earlier run of this
        // controller reported (a Docker that answered then and does not now).
        let report = self.heartbeat_report();
        let reported = self.last_report.as_ref() != Some(&report);
        if reported {
            self.heartbeat(report).await?;
        }
        let view = match self
            .link
            .acquire_lease(Some(self.config.lease_ttl_secs()))
            .await
        {
            Ok(view) => view,
            Err(error) => {
                return Err(match CallError::from(error) {
                    CallError::Interrupt(interrupt) => interrupt,
                    CallError::Refused(reason) => Interrupt::Fenced(reason),
                })
            }
        };
        tracing::info!(
            epoch = view.epoch,
            "controller: lease acquired; reconciling every task"
        );
        self.forget_all();
        self.lease = Some(HeldLease {
            epoch: view.epoch,
            renewed_at: now,
            // Sent just now with the report; else due at once: the first
            // heartbeat reports the image capability, which decides whether
            // new tasks wait for a published image.
            heartbeat_at: if reported {
                now
            } else {
                now.checked_sub(self.config.heartbeat_interval)
                    .unwrap_or(now)
            },
        });
        Ok(view.epoch)
    }

    async fn acknowledge(&mut self, commands: &[DesiredCommand]) -> Result<(), Interrupt> {
        let acks: Vec<CommandAck> = commands
            .iter()
            .filter(|command| {
                self.acknowledged
                    .get(&command.task_id)
                    .is_none_or(|acked| *acked < command.generation)
            })
            .map(|command| CommandAck {
                task_id: command.task_id.to_string(),
                generation: command.generation,
            })
            .collect();
        if acks.is_empty() {
            return Ok(());
        }
        // A refused acknowledgement (a generation that moved on meanwhile)
        // is retried with the next read; nothing depends on it but wakeups.
        if self
            .call(self.link.acknowledge(acks.clone()))
            .await?
            .is_ok()
        {
            for ack in acks {
                if let Ok(task_id) = TaskId::parse(ack.task_id) {
                    self.acknowledged.insert(task_id, ack.generation);
                }
            }
        }
        Ok(())
    }

    /// Makes one task's backend resources match its desired action.
    async fn reconcile(
        &mut self,
        epoch: u64,
        command: &DesiredCommand,
    ) -> Result<Progress, Interrupt> {
        let task = match self
            .backend
            .resources(&command.task_id, &command.resource_key)
        {
            Ok(task) => task,
            Err(error) => {
                tracing::error!(task = %command.task_id, %error, "controller: cannot name the task's resources");
                return Ok(Progress::Settled);
            }
        };
        let context = TaskContext {
            epoch,
            command,
            task,
        };
        // A reader and a working runner never share a task's storage (R15):
        // whatever creates the task's work compute, or deletes its storage,
        // finds the reader gone first — removed, and confirmed gone.
        if matches!(
            command.action,
            DesiredAction::Start | DesiredAction::Provision | DesiredAction::Archive
        ) {
            if let Err(why) = self.reader_cleared(&context).await {
                // A reader that stays keeps the storage too: an archive
                // says so, the other actions wait in silence.
                if command.action == DesiredAction::Archive {
                    self.report_archive_held_by_reader(&context, &why).await?;
                }
                return Ok(Progress::Settling);
            }
        }
        match command.action {
            DesiredAction::Start => self.start(&context).await,
            DesiredAction::Provision => self.provision(&context).await,
            DesiredAction::Run => self.keep_running(&context).await,
            DesiredAction::PauseAtSafePoint => self.pause_at_safe_point(&context).await,
            DesiredAction::KeepPaused => {
                // No compute may exist; only then may a reader.
                match self.keep_paused(&context).await? {
                    Progress::Settled => self.tend_reader(&context, false).await,
                    settling => Ok(settling),
                }
            }
            // Unknown: is the runner really gone? Nothing here creates or
            // removes anything; a confirmed loss only makes the task
            // Interrupted.
            DesiredAction::Hold if command.runner_state == RunnerState::Unknown => {
                self.confirm_loss(&context).await
            }
            // Interrupted: the owner or the resume policy decides (R13). A
            // dead runner's workload goes — its end is in the loss report —
            // and no reader starts while any working workload is there.
            DesiredAction::Hold => match self.remove_dead_work(&context).await? {
                Progress::Settled => self.tend_reader(&context, true).await,
                settling => Ok(settling),
            },
            DesiredAction::Archive => self.archive(&context).await,
            // Never cached: applying a read drops the task instead.
            DesiredAction::Forget => Ok(Progress::Settled),
        }
    }

    /// Queued: take the start over — and create nothing before the control
    /// plane accepted that, so an archive racing the start cannot leak a
    /// resource.
    async fn start(&mut self, context: &TaskContext<'_>) -> Result<Progress, Interrupt> {
        let summary = ObservedSummary {
            detail: Some("start accepted".into()),
            ..ObservedSummary::default()
        };
        let accepted = self
            .report(context, Observation::StartAccepted, None, summary)
            .await?;
        match accepted {
            Some(response) if response.runner_state == RunnerState::Provisioning => {
                let provisioning = DesiredCommand {
                    runner_state: RunnerState::Provisioning,
                    action: DesiredAction::Provision,
                    ..context.command.clone()
                };
                let next = TaskContext {
                    command: &provisioning,
                    ..context.clone()
                };
                self.provision(&next).await
            }
            _ => Ok(Progress::Settling),
        }
    }

    /// Provisioning: reconcile the task's workload by identity, create one
    /// only when none exists, report the runner ready once it reported.
    async fn provision(&mut self, context: &TaskContext<'_>) -> Result<Progress, Interrupt> {
        let Some(observed) = self.observe(context, true).await? else {
            return Ok(Progress::Settling);
        };
        let generation = context.command.generation;
        match &observed.workload {
            Some(workload) if workload.launch_generation == generation => {
                if !workload.phase.is_alive() {
                    // The platform's reason the workload never started is
                    // the loss's reason, not the timeout (#308).
                    let detail = match &workload.problem {
                        Some(problem) => {
                            format!("the runner's workload could not start: {}", problem.message)
                        }
                        None => format!(
                            "the runner's workload {} before it was ready",
                            workload.phase
                        ),
                    };
                    return self.lost(context, &observed, true, detail).await;
                }
                if runner_reported(context.command, workload) {
                    self.report(
                        context,
                        Observation::RunnerReady,
                        Some(workload),
                        summary(&observed, "runner ready"),
                    )
                    .await?;
                    return Ok(Progress::Settled);
                }
                let detail = match &workload.problem {
                    Some(problem) => format!("waiting for the runner: {}", problem.message),
                    None => "waiting for the runner".to_string(),
                };
                self.report_status(context, &observed, &detail).await?;
                Ok(Progress::Settling)
            }
            Some(workload) if workload.launch_generation < generation => {
                // A superseded launch (a dead or paused incarnation): it goes
                // first, so a task never has two workloads (R7). Removal is
                // idempotent and repeated until the workload is gone, so a
                // deletion that stalls is pushed again rather than waited on.
                self.release(context).await;
                Ok(Progress::Settling)
            }
            // Launched for a generation newer than this view: re-read.
            Some(_) => Ok(Progress::Settling),
            None => self.launch(context, &observed).await,
        }
    }

    /// Creates the workload of the current generation.
    async fn launch(
        &mut self,
        context: &TaskContext<'_>,
        observed: &TaskObservation,
    ) -> Result<Progress, Interrupt> {
        let command = context.command;
        match observed.storage {
            crate::backend::StorageState::Deleting => return Ok(Progress::Settling),
            crate::backend::StorageState::Absent
                if command.generation > 1 && command.runner.is_some() =>
            {
                // A runner worked on storage that is gone: a fresh one would
                // silently restart the task from nothing (R13).
                let detail = "task storage is missing; the task's work cannot be continued";
                return self.lost(context, observed, false, detail.into()).await;
            }
            _ => {}
        }
        if self
            .launch_retry_at
            .get(&command.task_id)
            .is_some_and(|at| Instant::now() < *at)
        {
            return Ok(Progress::Waiting);
        }
        // Fetched only now that a workload is to be created; a refusal or a
        // spec that is not the command's creates nothing.
        let (launch_spec, active) = match self.launch_spec(context, Pin::Pin).await? {
            Ok(spec) => spec,
            Err(SpecMissing::Refused) => return Ok(Progress::Settling),
            // Nothing is issued or created, and the task is not lost.
            Err(SpecMissing::Waiting(detail)) => {
                return self.launch_waits(context, observed, &detail).await;
            }
            Err(SpecMissing::Rejected(reason)) => {
                let detail = format!("the backend refused the workload: {reason}");
                return self.lost(context, observed, true, detail).await;
            }
            Err(SpecMissing::Invalid) => return Ok(Progress::Settled),
            // Nothing is created: the task stops with the problem.
            Err(SpecMissing::Environment(problem)) => {
                let detail = format!("environment problem: {problem}");
                return self.lost(context, observed, true, detail).await;
            }
            Err(SpecMissing::Unrunnable(problem)) => {
                return self.lost(context, observed, true, problem).await;
            }
        };
        self.launch_retry_at.remove(&command.task_id);
        let start = match self
            .launch_start(&command.task_id, &launch_spec, active)
            .await?
        {
            Ok(start) => start,
            Err(problem) => {
                let detail = format!("environment problem: {problem}");
                return self.lost(context, observed, true, detail).await;
            }
        };

        let incarnation = new_incarnation(&context.task.workload, command.generation);
        let issued = self
            .call(self.link.issue_runner_credential(
                command.task_id.as_str(),
                &RunnerCredentialRequest {
                    lease_epoch: context.epoch,
                    generation: command.generation,
                    incarnation: incarnation.clone(),
                },
            ))
            .await?;
        let Ok(issued) = issued else {
            return Ok(Progress::Settling);
        };
        let launch = WorkloadLaunch {
            task_id: command.task_id.clone(),
            generation: command.generation,
            incarnation,
            lease_epoch: context.epoch,
            launch_spec,
            control_plane_url: self.config.runner_control_plane_url.clone(),
            egress_reporter: issued
                .egress
                .map(|grant| RunnerCredential::new(grant.reporter_credential)),
            credential: RunnerCredential::new(issued.credential),
            start,
        };
        let created = if observed.storage.exists() {
            self.backend.resume(&context.task, &launch).await
        } else {
            self.backend.provision(&context.task, &launch).await
        };
        match created {
            Ok(provisioned) => {
                let observed = TaskObservation {
                    workload: Some(provisioned.workload.clone()),
                    storage: crate::backend::StorageState::Present,
                };
                self.report_status(context, &observed, "workload created")
                    .await?;
                Ok(Progress::Settling)
            }
            Err(error) => self.launch_failed(context, observed, error).await,
        }
    }

    /// What the active version gives to the workload of `launch_spec`.
    /// `active` is the answer its environment was just assembled from; one
    /// that was pinned before gets the current answer.
    async fn launch_start(
        &self,
        task_id: &TaskId,
        launch_spec: &Value,
        active: Option<ActiveStart>,
    ) -> Result<Result<LaunchStart, String>, Interrupt> {
        if !self.runs_images() {
            return Ok(Ok(LaunchStart::default()));
        }
        let active = match active {
            Some(active) => active,
            None => match self.active_start(task_id, None, true).await? {
                Ok(active) => active,
                Err(problem) => return Ok(Err(problem)),
            },
        };
        let typed = serde_json::from_value::<TaskLaunchSpec>(launch_spec.clone())
            .map_err(|error| format!("the launch spec is malformed: {error}"));
        Ok(typed.map(|spec| {
            spec.pinned_environment()
                .map(|environment| active.of(environment))
                .unwrap_or_default()
        }))
    }

    async fn launch_failed(
        &mut self,
        context: &TaskContext<'_>,
        observed: &TaskObservation,
        error: BackendError,
    ) -> Result<Progress, Interrupt> {
        match error.kind {
            // Retried from a fresh observation: if the create did happen,
            // the next step finds the workload by its name.
            BackendErrorKind::Transient => {
                tracing::warn!(task = %context.command.task_id, %error, "controller: launch failed; retrying");
                Ok(Progress::Settling)
            }
            BackendErrorKind::Rejected => {
                let detail = format!("the backend refused the workload: {}", error.message);
                // A refusal whose cause the backend did not name is resumed
                // as before; a named one decides the resume policy (#308).
                self.lost_with_cause(context, observed, true, detail, error.cause)
                    .await
            }
            BackendErrorKind::StorageMissing => {
                self.lost(context, observed, false, error.message).await
            }
            BackendErrorKind::Waiting => self.launch_waits(context, observed, &error.message).await,
        }
    }

    /// A launch the backend makes wait: the status says what for, and the
    /// launch is tried again after the launch retry interval.
    async fn launch_waits(
        &mut self,
        context: &TaskContext<'_>,
        observed: &TaskObservation,
        detail: &str,
    ) -> Result<Progress, Interrupt> {
        tracing::debug!(task = %context.command.task_id, %detail, "controller: the launch waits");
        self.launch_retry_at.insert(
            context.command.task_id.clone(),
            Instant::now() + self.config.launch_retry_interval,
        );
        self.report_status(context, observed, detail).await?;
        Ok(Progress::Waiting)
    }

    /// Running: observe; a workload that is gone or dead is reported lost.
    /// It is never replaced here (R13): a replacement needs a new desired
    /// generation.
    async fn keep_running(&mut self, context: &TaskContext<'_>) -> Result<Progress, Interrupt> {
        let Some(observed) = self.observe(context, true).await? else {
            return Ok(Progress::Settling);
        };
        match &observed.workload {
            Some(workload)
                if workload.phase.is_alive()
                    && workload.launch_generation == context.command.generation =>
            {
                self.report_status(context, &observed, "running").await?;
                Ok(Progress::Settled)
            }
            Some(workload) => {
                let detail = format!("the runner's workload {}", workload.phase);
                self.lost(context, &observed, true, detail).await
            }
            None => {
                let detail = "the runner's workload disappeared".to_string();
                self.lost(context, &observed, true, detail).await
            }
        }
    }

    /// PauseRequested: wait for the runner's safe point, then remove only
    /// the compute and report the pause once it is gone (KTD2).
    async fn pause_at_safe_point(
        &mut self,
        context: &TaskContext<'_>,
    ) -> Result<Progress, Interrupt> {
        let acknowledged = context
            .command
            .runner
            .as_ref()
            .is_some_and(|runner| runner.safe_point_acknowledged);
        let Some(observed) = self.observe(context, true).await? else {
            return Ok(Progress::Settling);
        };
        let task_id = &context.command.task_id;
        if acknowledged {
            self.exited_before_ack.remove(task_id);
            if observed.workload.is_some()
                && !self
                    .release(context)
                    .await
                    .is_some_and(Removal::is_complete)
            {
                return Ok(Progress::Settling);
            }
            let paused = TaskObservation {
                workload: None,
                storage: observed.storage,
            };
            self.report(
                context,
                Observation::PausedAtSafePoint,
                None,
                summary(&paused, "paused at a safe point"),
            )
            .await?;
            return Ok(Progress::Settled);
        }
        match &observed.workload {
            // Still working towards the safe point.
            Some(workload) if workload.phase.is_alive() => Ok(Progress::Settling),
            // A runner exits 0 during a pause only after the control plane
            // accepted its safe point: this view of it is just older.
            Some(workload) if workload.phase == (WorkloadPhase::Exited { code: Some(0) }) => {
                Ok(Progress::Settling)
            }
            // A runner acknowledges its safe point and then exits, but the
            // desired state in hand was read before this observation: a
            // runner that is not this instance's child exits with no code
            // to tell, so a newer desired state decides. Only a gone runner
            // still unacknowledged after that is lost.
            Some(workload)
                if workload.phase == (WorkloadPhase::Exited { code: None })
                    && self.exited_before_ack.insert(task_id.clone()) =>
            {
                Ok(Progress::Settling)
            }
            Some(workload) => {
                let detail = format!(
                    "the runner's workload {} before a safe point",
                    workload.phase
                );
                self.lost(context, &observed, true, detail).await
            }
            None => {
                let detail = "the runner's workload disappeared before a safe point".to_string();
                self.lost(context, &observed, true, detail).await
            }
        }
    }

    /// Unknown: observe again, at the idle pace. Only a workload that is
    /// gone or terminated, with the task's storage still present, is a
    /// confirmed loss (→ Interrupted, which the resume policy may act on).
    ///
    /// Everything else leaves the task Unknown, with nothing reported: a
    /// live workload (a runner that may still work must not get a second
    /// one on its storage), one still being deleted (its node may not have
    /// let go of it yet), a failed observation (no second `WorkloadLost`),
    /// and storage that is gone or going (a resume could only end in
    /// another storage loss).
    async fn confirm_loss(&mut self, context: &TaskContext<'_>) -> Result<Progress, Interrupt> {
        let Some(observed) = self.observe(context, false).await? else {
            return Ok(Progress::Settled);
        };
        if observed.storage != crate::backend::StorageState::Present {
            return Ok(Progress::Settled);
        }
        let detail = match &observed.workload {
            None => "the runner's workload is gone".to_string(),
            Some(workload) if matches!(workload.phase, WorkloadPhase::Exited { .. }) => {
                format!("the runner's workload {}", workload.phase)
            }
            Some(_) => return Ok(Progress::Settled),
        };
        let task_id = &context.command.task_id;
        if self.loss_confirmation_refused.seen(task_id) {
            tracing::debug!(task = %task_id, %detail, "controller: loss confirmed again");
        } else {
            tracing::warn!(task = %task_id, %detail, "controller: loss confirmed");
        }
        let accepted = self
            .report(
                context,
                Observation::LossConfirmed,
                observed.workload.as_ref(),
                summary(&observed, &detail),
            )
            .await?;
        if accepted.is_some() {
            self.loss_confirmation_refused.forget(task_id);
        } else if self.loss_confirmation_refused.first(task_id) {
            tracing::warn!(
                task = %task_id,
                "controller: the control plane refused the loss confirmation (an older \
                 control plane?); the task stays unknown until its owner acts"
            );
        }
        Ok(Progress::Settled)
    }

    /// Interrupted: removes the working runner's workload once it is dead
    /// (#325). The loss report that made the task `Interrupted` already
    /// carries how it ended, and a start or resume creates it again under
    /// the same name; a live one stays (R13). `Settled` when no dead
    /// workload is left; a removal the backend refuses is reported with its
    /// cause, and no reader starts.
    async fn remove_dead_work(&mut self, context: &TaskContext<'_>) -> Result<Progress, Interrupt> {
        let Some(observed) = self.observe(context, false).await? else {
            // Nothing is known: `start_reader` observes again before it
            // starts anything.
            return Ok(Progress::Settled);
        };
        let Some(workload) = &observed.workload else {
            return Ok(Progress::Settled);
        };
        if !matches!(workload.phase, WorkloadPhase::Exited { .. }) {
            return Ok(Progress::Settled);
        }
        match self.backend.release_compute(&context.task).await {
            Ok(removal) if removal.is_complete() => Ok(Progress::Settled),
            Ok(_) => Ok(Progress::Settling),
            Err(error) => {
                let task_id = &context.command.task_id;
                tracing::warn!(task = %task_id, %error, "controller: removing the dead workload failed");
                let detail = format!(
                    "the runner's dead workload cannot be removed: {}",
                    error.message
                );
                self.report_status(context, &observed, &detail).await?;
                Ok(Progress::Settling)
            }
        }
    }

    /// Stopped: no compute may exist; storage stays.
    async fn keep_paused(&mut self, context: &TaskContext<'_>) -> Result<Progress, Interrupt> {
        let Some(observed) = self.observe(context, false).await? else {
            return Ok(Progress::Settling);
        };
        if observed.workload.is_none() {
            return Ok(Progress::Settled);
        }
        Ok(match self.release(context).await {
            Some(removal) if removal.is_complete() => Progress::Settled,
            _ => Progress::Settling,
        })
    }

    /// Brings the task's reader to what the control plane wants: one for a
    /// stopped or interrupted task an owner is reading, none otherwise (D63).
    ///
    /// A reader is a workload of its own — it is not the task's compute, it
    /// takes no slot, and `keep_paused` and `keep_running` neither remove it
    /// nor take its absence for a lost workload. A reader that died, or that
    /// belongs to an older generation, is replaced after a pause
    /// ([`ControllerConfig::reader_restart_interval`]); its failures are not
    /// reported — the control plane's read answers "starting" until a reader
    /// connects, and the owner asks again. `work_may_live` is true when the
    /// task's working runner may still be on the platform (Interrupted): no
    /// reader starts beside a working workload, alive or dead (#325).
    async fn tend_reader(
        &mut self,
        context: &TaskContext<'_>,
        work_may_live: bool,
    ) -> Result<Progress, Interrupt> {
        let command = context.command;
        let task_id = &command.task_id;
        if !command.reader_needed {
            return Ok(if self.clear_reader(context).await {
                Progress::Settled
            } else {
                Progress::Settling
            });
        }
        self.readers_clear.remove(task_id);
        let reader = match self.backend.observe_reader(&context.task).await {
            Ok(reader) => reader,
            Err(error) => {
                tracing::warn!(task = %task_id, %error, "controller: the reader cannot be observed");
                return Ok(Progress::Settling);
            }
        };
        match reader {
            Some(reader)
                if reader.phase.is_alive() && reader.launch_generation == command.generation =>
            {
                Ok(Progress::Settled)
            }
            Some(reader) => {
                // Dead, being deleted, or from an older generation (its
                // credential no longer works): it goes, a new one follows.
                if matches!(reader.phase, WorkloadPhase::Exited { .. }) {
                    tracing::debug!(task = %task_id, phase = %reader.phase, "controller: replacing the reader");
                    self.hold_reader_back(task_id);
                }
                self.stop_reader(context).await;
                Ok(Progress::Settling)
            }
            None => self.start_reader(context, work_may_live).await,
        }
    }

    /// Starts the task's reader, unless one started or died too recently, or
    /// a working workload of the task is still on the platform.
    async fn start_reader(
        &mut self,
        context: &TaskContext<'_>,
        work_may_live: bool,
    ) -> Result<Progress, Interrupt> {
        let command = context.command;
        let task_id = &command.task_id;
        if self
            .reader_retry_at
            .get(task_id)
            .is_some_and(|at| Instant::now() < *at)
        {
            return Ok(Progress::Settling);
        }
        if work_may_live {
            match self.backend.observe(&context.task).await {
                Ok(observed) if observed.workload.is_some() => return Ok(Progress::Settling),
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(task = %task_id, %error, "controller: the task cannot be observed; no reader yet");
                    return Ok(Progress::Settling);
                }
            }
        }
        // A reader never pins: a pending refresh stays for the next start.
        let launch_spec = match self.launch_spec(context, Pin::ReaderOnly).await? {
            Ok((spec, _)) => spec,
            Err(SpecMissing::Refused) => return Ok(Progress::Settling),
            Err(SpecMissing::Environment(problem)) => {
                tracing::warn!(task = %task_id, %problem, "controller: no reader: the environment cannot be assembled");
                self.hold_reader_back(task_id);
                return Ok(Progress::Settling);
            }
            // A reader never asks whether the spec runs, nor the backend's
            // pre-launch decision.
            Err(
                SpecMissing::Invalid
                | SpecMissing::Unrunnable(_)
                | SpecMissing::Waiting(_)
                | SpecMissing::Rejected(_),
            ) => {
                self.hold_reader_back(task_id);
                return Ok(Progress::Settling);
            }
        };
        let incarnation = new_incarnation(&context.task.reader, command.generation);
        let issued = self
            .call(self.link.issue_reader_credential(
                task_id.as_str(),
                &RunnerCredentialRequest {
                    lease_epoch: context.epoch,
                    generation: command.generation,
                    incarnation: incarnation.clone(),
                },
            ))
            .await?;
        let issued = match issued {
            Ok(issued) => issued,
            // The owner stopped reading meanwhile: nothing to start.
            Err(reason) if reason.starts_with("reader_not_wanted") => return Ok(Progress::Settled),
            Err(reason) => {
                tracing::debug!(task = %task_id, %reason, "controller: no reader credential");
                return Ok(Progress::Settling);
            }
        };
        let launch = WorkloadLaunch {
            task_id: task_id.clone(),
            generation: command.generation,
            incarnation,
            lease_epoch: context.epoch,
            launch_spec,
            control_plane_url: self.config.runner_control_plane_url.clone(),
            egress_reporter: issued
                .egress
                .map(|grant| RunnerCredential::new(grant.reporter_credential)),
            credential: RunnerCredential::new(issued.credential),
            start: LaunchStart::default(),
        };
        match self.backend.start_reader(&context.task, &launch).await {
            Ok(started) => {
                self.reader_retry_at.remove(task_id);
                tracing::debug!(task = %task_id, created = started.created, "controller: reader started");
                Ok(Progress::Settled)
            }
            Err(error) => {
                tracing::warn!(task = %task_id, %error, "controller: the reader could not start");
                self.hold_reader_back(task_id);
                Ok(Progress::Settling)
            }
        }
    }

    /// Removes the task's reader and says whether it is gone — confirmed,
    /// not merely asked to go. A task with no reader is remembered as such.
    async fn clear_reader(&mut self, context: &TaskContext<'_>) -> bool {
        self.reader_cleared(context).await.is_ok()
    }

    /// [`Self::clear_reader`], with why the reader is not gone yet: the
    /// backend's error, or that its deletion has not finished.
    async fn reader_cleared(&mut self, context: &TaskContext<'_>) -> Result<(), String> {
        let task_id = &context.command.task_id;
        if self.readers_clear.contains(task_id) {
            return Ok(());
        }
        match self.backend.stop_reader(&context.task).await {
            Ok(removal) if removal.is_complete() => {
                self.readers_clear.insert(task_id.clone());
                Ok(())
            }
            Ok(_) => Err("still being deleted".to_string()),
            Err(error) => {
                tracing::warn!(task = %task_id, %error, "controller: removing the reader failed");
                Err(error.message)
            }
        }
    }

    /// An archive waits for a reader that does not go: the owner learns
    /// which part holds it.
    async fn report_archive_held_by_reader(
        &mut self,
        context: &TaskContext<'_>,
        why: &str,
    ) -> Result<(), Interrupt> {
        let observed = self
            .backend
            .observe(&context.task)
            .await
            .unwrap_or(TaskObservation {
                workload: None,
                storage: crate::backend::StorageState::Present,
            });
        let remaining = vec![self.backend.remaining(&context.task, ResourcePart::Reader)];
        let detail = format!("archive waiting for the reader: {why}");
        self.report_status_with(context, &observed, &detail, remaining)
            .await
    }

    /// Removes the task's reader; `None` when the backend failed.
    async fn stop_reader(&self, context: &TaskContext<'_>) -> Option<Removal> {
        match self.backend.stop_reader(&context.task).await {
            Ok(removal) => Some(removal),
            Err(error) => {
                tracing::warn!(task = %context.command.task_id, %error, "controller: removing the reader failed");
                None
            }
        }
    }

    fn hold_reader_back(&mut self, task_id: &TaskId) {
        self.reader_retry_at.insert(
            task_id.clone(),
            Instant::now() + self.config.reader_restart_interval,
        );
    }

    /// Archiving: delete workload and storage; report once both are gone.
    async fn archive(&mut self, context: &TaskContext<'_>) -> Result<Progress, Interrupt> {
        match self.backend.archive(&context.task).await {
            Ok(progress) if progress.is_complete() => {
                let gone = TaskObservation {
                    workload: None,
                    storage: crate::backend::StorageState::Absent,
                };
                self.report(
                    context,
                    Observation::ResourcesDeleted,
                    None,
                    summary(&gone, "workload and storage deleted"),
                )
                .await?;
                Ok(Progress::Settled)
            }
            Ok(progress) => {
                // A deletion that does not finish (a Pod stuck terminating)
                // is reported once, with the parts still there.
                let mut parts = Vec::new();
                if !progress.workload.is_complete() {
                    parts.push(ResourcePart::Workload);
                }
                if !progress.storage.is_complete() {
                    parts.push(ResourcePart::Storage);
                }
                let observed = TaskObservation {
                    workload: None,
                    storage: if progress.storage.is_complete() {
                        crate::backend::StorageState::Absent
                    } else {
                        crate::backend::StorageState::Deleting
                    },
                };
                let detail = format!(
                    "archive in progress: {} still being deleted",
                    parts_text(&parts)
                );
                let remaining = self.remaining_parts(context, &parts);
                self.report_status_with(context, &observed, &detail, remaining)
                    .await?;
                Ok(Progress::Settling)
            }
            Err(error) => {
                // Visible to the owner instead of a silent retry loop: a
                // refused deletion is a cleanup failure, not a success. What
                // is still there is observed, so the owner learns which part
                // remains; both when that fails too.
                tracing::warn!(task = %context.command.task_id, %error, "controller: archive failed");
                let (observed, parts) = match self.backend.observe(&context.task).await {
                    Ok(observed) => {
                        let mut parts = Vec::new();
                        if observed.workload.is_some() {
                            parts.push(ResourcePart::Workload);
                        }
                        if observed.storage.exists() {
                            parts.push(ResourcePart::Storage);
                        }
                        (observed, parts)
                    }
                    Err(_) => (
                        TaskObservation {
                            workload: None,
                            storage: crate::backend::StorageState::Present,
                        },
                        vec![ResourcePart::Workload, ResourcePart::Storage],
                    ),
                };
                let detail = format!("archive incomplete: {}", error.message);
                let remaining = self.remaining_parts(context, &parts);
                self.report_status_with(context, &observed, &detail, remaining)
                    .await?;
                Ok(Progress::Settling)
            }
        }
    }

    /// Observes the task; `None` after a failure. A task that should have a
    /// live workload (`expects_runner`) is reported Unknown once failures
    /// persist, and its step then counts as settled.
    async fn observe(
        &mut self,
        context: &TaskContext<'_>,
        expects_runner: bool,
    ) -> Result<Option<TaskObservation>, Interrupt> {
        let task_id = &context.command.task_id;
        match self.backend.observe(&context.task).await {
            Ok(observed) => {
                self.observe_failures.remove(task_id);
                // A backend that lost its spec (this controller restarted)
                // asked for it while observing.
                if self
                    .launch_specs
                    .is_requested(task_id, context.command.generation)
                {
                    let _ = self.launch_spec(context, Pin::Pin).await?;
                }
                // A backend about to start its runner long after creation
                // asked for a fresh credential while observing.
                if let Some(incarnation) = self
                    .launch_specs
                    .credential_request(task_id, context.command.generation)
                {
                    self.issue_fresh_credential(context, incarnation).await?;
                }
                Ok(Some(observed))
            }
            Err(error) => {
                let failures = self.observe_failures.entry(task_id.clone()).or_insert(0);
                *failures += 1;
                let failures = *failures;
                tracing::warn!(task = %task_id, %error, failures, "controller: observation failed");
                if expects_runner && failures >= self.config.observe_failures_before_unknown.max(1)
                {
                    // Nothing is known about either resource; the detail
                    // says so rather than the presence flags.
                    let summary = ObservedSummary {
                        detail: Some(format!("the backend cannot be observed: {}", error.message)),
                        ..ObservedSummary::default()
                    };
                    self.report(
                        context,
                        Observation::WorkloadLost { state_known: false },
                        None,
                        summary,
                    )
                    .await?;
                    self.observe_failures.remove(task_id);
                }
                Ok(None)
            }
        }
    }

    /// Issues a fresh credential for `incarnation`, the one a backend is
    /// about to start, and hands it to the backend. A refusal (a superseded
    /// generation, a lost lease) hands nothing: the request stays and the
    /// next observation tries again, or a newer command takes over. The
    /// credential is never logged.
    async fn issue_fresh_credential(
        &self,
        context: &TaskContext<'_>,
        incarnation: String,
    ) -> Result<(), Interrupt> {
        let command = context.command;
        let issued = self
            .call(self.link.issue_runner_credential(
                command.task_id.as_str(),
                &RunnerCredentialRequest {
                    lease_epoch: context.epoch,
                    generation: command.generation,
                    incarnation: incarnation.clone(),
                },
            ))
            .await?;
        match issued {
            Ok(issued) => self.launch_specs.provide_credential(
                &command.task_id,
                command.generation,
                &incarnation,
                RunnerCredential::new(issued.credential),
            ),
            Err(reason) => {
                tracing::debug!(task = %command.task_id, %reason, "controller: no fresh runner credential");
            }
        }
        Ok(())
    }

    /// The task's launch spec for the command's generation: the one fetched
    /// earlier, else fetched now and kept once its recomputed content digest
    /// equals the command's (KTD3). The spec itself is never logged.
    ///
    /// A spec that leaves the environment to the controller and carries none
    /// (the first start, or a refresh was asked for) gets one here: the
    /// backend assembles it from its own configuration, the control plane
    /// pins it, and only then is it kept with the spec. One that carries its
    /// pinned environment is used as it is.
    ///
    /// With [`Pin::ReaderOnly`] an environment assembled here is neither
    /// reported nor kept: it serves that one reader only.
    ///
    /// With [`Pin::Pin`] the spec is for a workload that runs the task, so a
    /// spec of a version this build reads but does not run (a stored-only
    /// version) is refused, kept or not. A reader takes it.
    ///
    /// Beside the spec: the answer that an environment was just assembled
    /// from, so that its components are of the same version.
    async fn launch_spec(
        &self,
        context: &TaskContext<'_>,
        pin: Pin,
    ) -> Result<Result<(Value, Option<ActiveStart>), SpecMissing>, Interrupt> {
        let command = context.command;
        let task_id = &command.task_id;
        let unrunnable = |version: Option<u64>| {
            let problem = unrunnable_launch_spec_version(version?)?;
            (pin == Pin::Pin).then(|| {
                tracing::error!(
                    task = %task_id,
                    generation = command.generation,
                    %problem,
                    "controller: refusing to run the task's launch spec; nothing is created"
                );
                SpecMissing::Unrunnable(problem)
            })
        };
        if let Some(spec) = self.launch_specs.get(task_id, command.generation) {
            let version = spec.get("version").and_then(Value::as_u64);
            if let Some(missing) = unrunnable(version) {
                return Ok(Err(missing));
            }
            // Asked again on every launch: a host key forgotten since the
            // spec was cached is recorded again before this one.
            if pin == Pin::Pin {
                if let Ok(typed) = serde_json::from_value::<TaskLaunchSpec>(spec.clone()) {
                    if let Some(missing) = self.pre_launch(task_id, &typed).await {
                        return Ok(Err(missing));
                    }
                }
            }
            return Ok(Ok((spec, None)));
        }
        let fetched = self
            .call(
                self.link
                    .fetch_launch_spec(task_id.as_str(), command.generation),
            )
            .await?;
        let fetched = match fetched {
            Ok(spec) => spec,
            Err(reason) => {
                tracing::debug!(task = %task_id, %reason, "controller: launch spec refused");
                return Ok(Err(SpecMissing::Refused));
            }
        };
        let spec = match verify_launch_spec(fetched, &command.launch_digest) {
            Ok(spec) => spec,
            Err(problem) => {
                tracing::error!(
                    task = %task_id,
                    generation = command.generation,
                    %problem,
                    "controller: refusing the task's launch spec; nothing is created"
                );
                return Ok(Err(SpecMissing::Invalid));
            }
        };
        if let Some(missing) = unrunnable(Some(u64::from(spec.version))) {
            return Ok(Err(missing));
        }
        // Before anything is assembled, reported, issued or created.
        if pin == Pin::Pin {
            if let Some(missing) = self.pre_launch(task_id, &spec).await {
                return Ok(Err(missing));
            }
        }
        let (spec, pinned, active) = match self.assemble_if_missing(context, spec, pin).await? {
            Ok(assembled) => assembled,
            Err(missing) => return Ok(Err(missing)),
        };
        let spec = serde_json::to_value(&spec).expect("a launch spec always serializes");
        if pinned {
            self.launch_specs
                .insert(task_id, command.generation, spec.clone());
        }
        Ok(Ok((spec, active)))
    }

    /// What the backend's [`ExecutionBackend::pre_launch`] says against the
    /// launch of `task_id` from `spec`, if anything.
    async fn pre_launch(&self, task_id: &TaskId, spec: &TaskLaunchSpec) -> Option<SpecMissing> {
        match self.backend.pre_launch(task_id, spec).await {
            PreLaunch::Proceed => None,
            PreLaunch::Wait { detail } => Some(SpecMissing::Waiting(detail)),
            PreLaunch::Refuse { reason } => {
                tracing::warn!(task = %task_id, %reason, "controller: the backend refuses the launch; nothing is created");
                Some(SpecMissing::Rejected(reason))
            }
        }
    }

    /// The verified `spec` with the environment the backend assembles for
    /// it, whether that environment is the task's pinned one, and the answer
    /// it was assembled from. With
    /// [`Pin::Pin`] the control plane pins it first; with
    /// [`Pin::ReaderOnly`] it is not reported. A spec that carries its
    /// environment (pinned, or assembled by the server) is returned as it is.
    async fn assemble_if_missing(
        &self,
        context: &TaskContext<'_>,
        spec: TaskLaunchSpec,
        pin: Pin,
    ) -> Result<Result<(TaskLaunchSpec, bool, Option<ActiveStart>), SpecMissing>, Interrupt> {
        let command = context.command;
        let task_id = &command.task_id;
        // A spec that carries its environment — pinned, or assembled by the
        // server before Phase B — is used as it is.
        if spec.pinned_environment().is_some() {
            return Ok(Ok((spec, true, None)));
        }
        // R25: old-spec compatibility — remove when every task created before
        // Phase B is archived or refreshed; see
        // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
        if !spec.is_controller_environment() {
            return Ok(Ok((spec, true, None)));
        }
        // Fetched for the backend, which makes no call to the control plane
        // itself (KTD4). The server holds a task that needs an image while
        // none is published (KTD3), so a missing one is the backend's
        // problem to name, not a reason to wait here. The components come
        // first: an environment is pinned only from an answer that still has
        // its files.
        let with_components = pin == Pin::Pin && self.runs_images();
        let profile = Some(requested_profile(&spec));
        let asked = self.active_start(task_id, profile, with_components);
        let active = match asked.await? {
            Ok(active) => active,
            Err(problem) => {
                tracing::warn!(task = %task_id, %problem, "controller: the task's environment cannot be assembled");
                return Ok(Err(SpecMissing::Environment(problem)));
            }
        };
        let environment = match self
            .backend
            .assemble_environment(task_id, &spec, &active.runtime)
            .await
        {
            Ok(environment) => environment,
            Err(problem) => {
                tracing::warn!(task = %task_id, %problem, "controller: the task's environment cannot be assembled");
                return Ok(Err(SpecMissing::Environment(problem)));
            }
        };
        if pin == Pin::ReaderOnly {
            return Ok(Ok((spec.with_environment(environment), false, None)));
        }
        let report = match serde_json::to_value(&environment) {
            Ok(environment) => EnvironmentReport {
                lease_epoch: context.epoch,
                generation: command.generation,
                environment,
            },
            Err(error) => {
                return Ok(Err(SpecMissing::Environment(format!(
                    "the environment cannot be written: {error}"
                ))))
            }
        };
        match self
            .call(self.link.report_environment(task_id.as_str(), &report))
            .await?
        {
            Ok(_) => Ok(Ok((spec.with_environment(environment), true, Some(active)))),
            Err(reason) => {
                tracing::debug!(task = %task_id, %reason, "controller: the environment was not pinned");
                Ok(Err(SpecMissing::Refused))
            }
        }
    }

    /// Removes the task's compute; `None` when the backend failed.
    async fn release(&self, context: &TaskContext<'_>) -> Option<Removal> {
        match self.backend.release_compute(&context.task).await {
            Ok(removal) => Some(removal),
            Err(error) => {
                tracing::warn!(task = %context.command.task_id, %error, "controller: removing compute failed");
                None
            }
        }
    }

    /// Reports an unexpected loss; the task then waits for the control
    /// plane's resume policy or its owner (D58).
    async fn lost(
        &mut self,
        context: &TaskContext<'_>,
        observed: &TaskObservation,
        state_known: bool,
        detail: String,
    ) -> Result<Progress, Interrupt> {
        self.lost_with_cause(context, observed, state_known, detail, None)
            .await
    }

    /// [`Self::lost`] naming why the backend could not provision the
    /// workload; `None` keeps the cause the observed workload carries.
    async fn lost_with_cause(
        &mut self,
        context: &TaskContext<'_>,
        observed: &TaskObservation,
        state_known: bool,
        detail: String,
        cause: Option<ProvisioningFailureCause>,
    ) -> Result<Progress, Interrupt> {
        tracing::warn!(task = %context.command.task_id, %detail, ?cause, "controller: workload lost");
        let mut summary = summary(observed, &detail);
        summary.cause = cause.or(summary.cause);
        self.report(
            context,
            Observation::WorkloadLost { state_known },
            observed.workload.as_ref(),
            summary,
        )
        .await?;
        Ok(Progress::Settled)
    }

    /// Reports a status refresh, unless it says what the last one said.
    async fn report_status(
        &mut self,
        context: &TaskContext<'_>,
        observed: &TaskObservation,
        detail: &str,
    ) -> Result<(), Interrupt> {
        self.report_status_with(context, observed, detail, Vec::new())
            .await
    }

    /// The backend's name and removal command of each of `parts`.
    fn remaining_parts(
        &self,
        context: &TaskContext<'_>,
        parts: &[ResourcePart],
    ) -> Vec<RemainingResource> {
        parts
            .iter()
            .map(|part| self.backend.remaining(&context.task, *part))
            .collect()
    }

    /// [`Self::report_status`] with the parts an archive left behind; a
    /// repeat of the same summary is dropped too.
    async fn report_status_with(
        &mut self,
        context: &TaskContext<'_>,
        observed: &TaskObservation,
        detail: &str,
        remaining: Vec<RemainingResource>,
    ) -> Result<(), Interrupt> {
        // A workload whose deletion has not finished is still there, even
        // when the backend gives no state for it.
        let workload_present = observed.workload.is_some()
            || remaining
                .iter()
                .any(|resource| resource.part == ResourcePart::Workload);
        let summary = ObservedSummary {
            workload_present,
            remaining,
            ..summary(observed, detail)
        };
        let resource = observed.workload.as_ref().map(resource_identity);
        let key = (context.command.generation, summary.clone(), resource);
        if self.last_status.get(&context.command.task_id) == Some(&key) {
            return Ok(());
        }
        if self
            .report(
                context,
                Observation::Status,
                observed.workload.as_ref(),
                summary,
            )
            .await?
            .is_some()
        {
            self.last_status
                .insert(context.command.task_id.clone(), key);
        }
        Ok(())
    }

    /// Sends one report; `None` when the control plane refused it (the
    /// desired state moved on and the next step re-reads it).
    async fn report(
        &mut self,
        context: &TaskContext<'_>,
        observation: Observation,
        workload: Option<&WorkloadState>,
        summary: ObservedSummary,
    ) -> Result<Option<ReportResponse>, Interrupt> {
        let request = ReportRequest {
            task_id: context.command.task_id.to_string(),
            lease_epoch: context.epoch,
            desired_generation: context.command.generation,
            observation,
            resource: workload.map(resource_identity),
            summary,
            observed_at: Utc::now(),
        };
        let response = self.call(self.link.report(&request)).await?;
        if let Err(reason) = &response {
            tracing::debug!(task = %context.command.task_id, ?observation, %reason, "controller: report refused");
        }
        Ok(response.ok())
    }

    /// Runs a protocol call: interrupts propagate, refusals are returned.
    async fn call<T>(
        &self,
        call: impl Future<Output = Result<T, ClientError>>,
    ) -> Result<Result<T, String>, Interrupt> {
        refusal_of(call.await)
    }

    /// Forgets everything remembered between steps: after a lease change the
    /// next step starts from the control plane (a full read) and the backend
    /// alone.
    fn forget_all(&mut self) {
        self.desired.clear();
        self.acknowledged.clear();
        self.observe_failures.clear();
        self.last_status.clear();
        self.loss_confirmation_refused.clear();
        self.readers_clear.clear();
        self.reader_retry_at.clear();
        self.launch_retry_at.clear();
        self.copies_kept = None;
        self.images_collected = None;
    }
}

/// Tasks something was already said about, so a log line repeated every
/// step is said loudly only once per task.
#[derive(Debug, Default)]
struct OncePerTask(HashSet<TaskId>);

impl OncePerTask {
    /// True the first time `task_id` is noted (until forgotten).
    fn first(&mut self, task_id: &TaskId) -> bool {
        self.0.insert(task_id.clone())
    }

    /// Whether `task_id` was noted.
    fn seen(&self, task_id: &TaskId) -> bool {
        self.0.contains(task_id)
    }

    /// Lets the next note of `task_id` be the first again.
    fn forget(&mut self, task_id: &TaskId) {
        self.0.remove(task_id);
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

/// One task's reconciliation inputs.
#[derive(Clone)]
struct TaskContext<'a> {
    epoch: u64,
    command: &'a DesiredCommand,
    task: TaskResources,
}

/// A fresh incarnation name for a workload of `pod_name` at `generation`.
fn new_incarnation(pod_name: &str, generation: u64) -> String {
    format!(
        "{pod_name}-g{generation}-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    )
}

/// Whether the workload's own runner incarnation reported to the control
/// plane — "the runner is up".
fn runner_reported(command: &DesiredCommand, workload: &WorkloadState) -> bool {
    command.runner.as_ref().is_some_and(|runner| {
        runner.incarnation == workload.incarnation && runner.launch_generation == command.generation
    })
}

fn resource_identity(workload: &WorkloadState) -> ResourceIdentity {
    ResourceIdentity {
        uid: workload.uid.clone(),
        resource_generation: workload.resource_generation,
    }
}

/// "the workload", "the storage" or "the workload and the storage".
fn parts_text(parts: &[ResourcePart]) -> String {
    let names: Vec<&str> = parts
        .iter()
        .map(|part| match part {
            ResourcePart::Workload => "the workload",
            ResourcePart::Reader => "the reader",
            ResourcePart::Storage | ResourcePart::Unrecognized => "the storage",
        })
        .collect();
    names.join(" and ")
}

/// The normalized, platform-free summary of an observation (KTD4).
/// The summary of `observed` with `detail`. It names the cause of the
/// workload's start problem, when the backend saw one.
fn summary(observed: &TaskObservation, detail: &str) -> ObservedSummary {
    ObservedSummary {
        workload_present: observed.workload.is_some(),
        storage_present: observed.storage.exists(),
        runner_status: None,
        detail: Some(detail.to_string()),
        cause: start_problem(observed).map(|problem| problem.cause),
        remaining: Vec::new(),
        termination: termination(observed),
    }
}

/// How the observed workload ended, when it did: what the backend recorded,
/// or at least the exit code (#325).
fn termination(observed: &TaskObservation) -> Option<WorkloadTermination> {
    let workload = observed.workload.as_ref()?;
    let WorkloadPhase::Exited { code } = workload.phase else {
        return None;
    };
    match &workload.termination {
        Some(termination) => Some(termination.clone()),
        None => code.map(|code| WorkloadTermination::new(Some(code), None, None)),
    }
}

/// Why the observed workload does not start, when the backend said.
fn start_problem(observed: &TaskObservation) -> Option<&crate::backend::StartProblem> {
    observed.workload.as_ref()?.problem.as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{
        ArchiveProgress, BackendResult, Provisioned, ReaderStart, StorageState, WakeListener,
        WakeSignal, WorkerInstance, WorkerLaunch, WorkerPhase,
    };
    use narsor_protocol::controller::{
        AutomationWorkerComponent, AutomationWorkerReport, ComponentStartManifest,
        EgressReporterGrant, ImageCapability, InstanceId, KeptImages, PublishedTaskImage,
        ReportResponse, RunnerProgress, RuntimeKey, SecretListing, SecretOp, SecretRequest,
        SecretRuntime, SecretValue, TaskImageReference, WantedAutomationWorker,
    };
    use std::collections::{BTreeSet, VecDeque};
    use std::sync::{Arc, Mutex};

    /// What a scripted platform and control plane did, in order.
    type Log = Arc<Mutex<Vec<String>>>;

    fn said(log: &Log) -> Vec<String> {
        log.lock().unwrap().clone()
    }

    fn position(log: &Log, entry: &str) -> Option<usize> {
        said(log).iter().position(|line| line == entry)
    }

    fn count(log: &Log, entry: &str) -> usize {
        said(log).iter().filter(|line| *line == entry).count()
    }

    /// What the log says of `step` of the worker of `key`: the step alone
    /// for the owner's worker, the step and the set for a set's.
    fn worker_line(step: &str, key: &RuntimeKey) -> String {
        match key.set() {
            None => step.to_string(),
            Some(prefix) => format!("{step} {prefix}"),
        }
    }

    fn workload(launch_generation: u64, phase: WorkloadPhase) -> WorkloadState {
        WorkloadState {
            uid: "uid".into(),
            resource_generation: 1,
            incarnation: "inc".into(),
            launch_generation,
            phase,
            problem: None,
            termination: None,
        }
    }

    /// A platform whose state the test sets and whose calls it reads back.
    #[derive(Clone)]
    struct StubBackend {
        log: Log,
        state: Arc<Mutex<StubState>>,
        specs: LaunchSpecs,
        /// What a platform event wakes.
        wake: WakeSignal,
        listener: Arc<WakeListener>,
    }

    struct StubState {
        work: Option<WorkloadState>,
        reader: Option<WorkloadState>,
        /// Reader removals that answer "in progress" before one completes.
        slow_removals: u32,
        /// Reader starts that fail before one works.
        failing_starts: u32,
        /// The launch spec of the last workload or reader created.
        launched_spec: Option<Value>,
        /// How many times a task was observed.
        observed: usize,
        /// Why the environment cannot be assembled, when it cannot.
        assembly_problem: Option<String>,
        /// The answer each assembly was given.
        assembled_with: Vec<ActiveRuntime>,
        /// What the last working launch got beside its spec.
        launched_start: Option<LaunchStart>,
        /// The components of each update of the copies.
        kept_copies: Vec<Vec<String>>,
        /// What the backend knows about unsent versions.
        unsent_images: BTreeMap<InstanceId, BTreeSet<String>>,
        /// The images that each collection of old ones had to keep.
        collected: Vec<KeptImages>,
        /// Whether the stub's Docker answers, as it reports it.
        docker_answers: Option<bool>,
        /// What the pre-launch decision says; `None` proceeds.
        pre_launch: Option<PreLaunch>,
        /// What the next provision fails with, once.
        provision_error: Option<BackendError>,
        /// Whether the platform runs the automation worker.
        runs_worker: bool,
        /// The owner's automation worker on the platform.
        worker: Option<WorkerInstance>,
        /// The automation worker of each set on the platform, by prefix.
        set_workers: BTreeMap<String, WorkerInstance>,
        /// What each creation of an automation worker fails with.
        worker_error: Option<BackendError>,
        /// Whether the platform cannot tell about the worker.
        worker_unknown: bool,
        /// Whether the creation of a worker never answers.
        worker_creation_hangs: bool,
        /// What every archive answers instead of removing both parts.
        archive_answer: Option<BackendResult<ArchiveProgress>>,
        /// What every observation fails with.
        observe_error: Option<BackendError>,
        /// What every reader removal fails with.
        reader_stop_error: Option<BackendError>,
        /// What every removal of the compute fails with.
        release_error: Option<BackendError>,
        /// The revision and the control-plane URL of each allowlist written.
        kept_task_egress: Vec<(String, String)>,
        /// Writes of the allowlist that fail before one works.
        failing_task_egress_writes: u32,
        /// The filter credential of each workload and reader launch.
        launched_reporters: Vec<Option<String>>,
        /// Each secret operation done, in order.
        secret_ops: Vec<SecretOp>,
    }

    impl StubBackend {
        fn new(log: &Log) -> Self {
            let wake = WakeSignal::new();
            Self {
                listener: Arc::new(wake.listen()),
                wake,
                log: Arc::clone(log),
                state: Arc::new(Mutex::new(StubState {
                    work: None,
                    reader: None,
                    slow_removals: 0,
                    failing_starts: 0,
                    launched_spec: None,
                    observed: 0,
                    assembly_problem: None,
                    assembled_with: Vec::new(),
                    launched_start: None,
                    kept_copies: Vec::new(),
                    unsent_images: BTreeMap::new(),
                    collected: Vec::new(),
                    docker_answers: None,
                    pre_launch: None,
                    provision_error: None,
                    runs_worker: false,
                    worker: None,
                    set_workers: BTreeMap::new(),
                    worker_error: None,
                    worker_unknown: false,
                    worker_creation_hangs: false,
                    archive_answer: None,
                    observe_error: None,
                    reader_stop_error: None,
                    release_error: None,
                    kept_task_egress: Vec::new(),
                    failing_task_egress_writes: 0,
                    launched_reporters: Vec::new(),
                    secret_ops: Vec::new(),
                })),
                specs: LaunchSpecs::default(),
            }
        }

        fn state(&self) -> std::sync::MutexGuard<'_, StubState> {
            self.state.lock().unwrap()
        }

        fn say(&self, entry: &str) {
            self.log.lock().unwrap().push(entry.to_string());
        }
    }

    impl ExecutionBackend for StubBackend {
        async fn assemble_environment(
            &self,
            _task_id: &TaskId,
            _spec: &TaskLaunchSpec,
            active: &ActiveRuntime,
        ) -> Result<narsor_model::domain::ResolvedEnvironment, String> {
            self.say("assemble_environment");
            self.state().assembled_with.push(active.clone());
            match self.state().assembly_problem.clone() {
                Some(problem) => Err(problem),
                None => Ok(narsor_model::domain::ResolvedEnvironment::harness_only(
                    "claude-code",
                )),
            }
        }
        async fn keep_component_copies(&self, active: &[ComponentCopy]) -> BackendResult<()> {
            let names = active.iter().map(|copy| copy.manifest().component.clone());
            self.state().kept_copies.push(names.collect());
            Ok(())
        }
        async fn secret(&self, op: SecretOp) -> SecretOutcome {
            let outcome = match &op {
                SecretOp::Set { name, .. } => SecretOutcome::Stored {
                    store: format!("stub {name}"),
                },
                SecretOp::Remove { name, .. } => SecretOutcome::Removed {
                    store: format!("stub {name}"),
                },
                SecretOp::List => SecretOutcome::Listed {
                    runner: SecretListing::default(),
                    automation: None,
                },
            };
            self.state().secret_ops.push(op);
            outcome
        }
        async fn keep_task_egress(
            &self,
            allowlist: &ControllerTaskEgress,
            control_plane_url: &str,
        ) -> BackendResult<()> {
            let mut state = self.state();
            if state.failing_task_egress_writes > 0 {
                state.failing_task_egress_writes -= 1;
                return Err(BackendError::transient("injected failure"));
            }
            let written = (allowlist.revision.clone(), control_plane_url.to_string());
            state.kept_task_egress.push(written);
            Ok(())
        }
        async fn unsent_images(&self) -> BTreeMap<InstanceId, BTreeSet<String>> {
            self.state().unsent_images.clone()
        }
        async fn collect_images(&self, kept: KeptImages) {
            self.state().collected.push(kept);
        }
        fn launch_specs(&self) -> Option<LaunchSpecs> {
            Some(self.specs.clone())
        }
        async fn pre_launch(&self, _task_id: &TaskId, _spec: &TaskLaunchSpec) -> PreLaunch {
            self.say("pre_launch");
            self.state()
                .pre_launch
                .clone()
                .unwrap_or(PreLaunch::Proceed)
        }
        fn image_capability(&self) -> Option<ImageCapability> {
            Some(stub_capability())
        }
        fn docker_answers(&self) -> Option<bool> {
            self.state().docker_answers
        }
        fn runs_automation_worker(&self) -> bool {
            self.state().runs_worker
        }
        async fn observe_automation_workers(
            &self,
        ) -> BackendResult<BTreeMap<RuntimeKey, WorkerInstance>> {
            let state = self.state();
            if state.worker_unknown {
                return Err(BackendError::transient("no answer"));
            }
            let owner = state
                .worker
                .clone()
                .map(|worker| (RuntimeKey::owner(RuntimeKind::Automation), worker));
            let sets = state.set_workers.iter().map(|(prefix, worker)| {
                let key = RuntimeKey::of_set(prefix.clone(), RuntimeKind::Automation);
                (key, worker.clone())
            });
            Ok(owner.into_iter().chain(sets).collect())
        }
        async fn create_automation_worker(
            &self,
            key: &RuntimeKey,
            launch: &WorkerLaunch,
        ) -> BackendResult<()> {
            self.say(&worker_line("create_worker", key));
            if self.state().worker_creation_hangs {
                std::future::pending::<()>().await;
            }
            let mut state = self.state();
            let instance = WorkerInstance {
                identity: launch.worker.identity.clone(),
                incarnation: launch.incarnation.clone(),
                image: launch.worker.image.clone(),
                phase: WorkerPhase::Starting,
            };
            let before = match key.set() {
                None => state.worker.replace(instance),
                Some(prefix) => state.set_workers.insert(prefix.to_string(), instance),
            };
            assert_eq!(before, None, "never two workers of one runtime");
            state.worker_error.clone().map_or(Ok(()), Err)
        }
        /// Like a Pod: deletion is asked for, and the test ends it.
        async fn remove_automation_worker(&self, key: &RuntimeKey) -> BackendResult<Removal> {
            self.say(&worker_line("remove_worker", key));
            let mut state = self.state();
            let worker = match key.set() {
                None => state.worker.as_mut(),
                Some(prefix) => state.set_workers.get_mut(prefix),
            };
            if let Some(worker) = worker {
                worker.phase = WorkerPhase::Removing;
            }
            Ok(Removal::Initiated)
        }
        fn resources(&self, task_id: &TaskId, key: &str) -> BackendResult<TaskResources> {
            Ok(TaskResources {
                task_id: task_id.clone(),
                resource_key: key.into(),
                workload: format!("w-{key}"),
                reader: format!("r-{key}"),
                storage: format!("s-{key}"),
            })
        }
        async fn observe(&self, _task: &TaskResources) -> BackendResult<TaskObservation> {
            self.state().observed += 1;
            if let Some(error) = self.state().observe_error.clone() {
                return Err(error);
            }
            Ok(TaskObservation {
                workload: self.state().work.clone(),
                storage: StorageState::Present,
            })
        }
        async fn provision(
            &self,
            _task: &TaskResources,
            launch: &WorkloadLaunch,
        ) -> BackendResult<Provisioned> {
            self.say("provision");
            if let Some(error) = self.state().provision_error.take() {
                return Err(error);
            }
            let created = workload(launch.generation, WorkloadPhase::Running);
            self.state().work = Some(created.clone());
            self.state().launched_start = Some(launch.start.clone());
            self.state().launched_spec = Some(launch.launch_spec.clone());
            self.state().launched_reporters.push(
                launch
                    .egress_reporter
                    .as_ref()
                    .map(|reporter| reporter.expose().to_string()),
            );
            Ok(Provisioned {
                workload: created,
                created_workload: true,
                created_storage: false,
            })
        }
        async fn resume(
            &self,
            task: &TaskResources,
            launch: &WorkloadLaunch,
        ) -> BackendResult<Provisioned> {
            self.say("resume");
            self.provision(task, launch).await
        }
        async fn release_compute(&self, _task: &TaskResources) -> BackendResult<Removal> {
            self.say("release_compute");
            if let Some(error) = self.state().release_error.clone() {
                return Err(error);
            }
            Ok(match self.state().work.take() {
                Some(_) => Removal::Removed,
                None => Removal::AlreadyAbsent,
            })
        }
        async fn archive(&self, _task: &TaskResources) -> BackendResult<ArchiveProgress> {
            self.say("archive");
            if let Some(answer) = self.state().archive_answer.clone() {
                return answer;
            }
            self.state().work = None;
            Ok(ArchiveProgress {
                workload: Removal::AlreadyAbsent,
                storage: Removal::Removed,
            })
        }
        async fn observe_reader(
            &self,
            _task: &TaskResources,
        ) -> BackendResult<Option<WorkloadState>> {
            Ok(self.state().reader.clone())
        }
        async fn start_reader(
            &self,
            _task: &TaskResources,
            launch: &WorkloadLaunch,
        ) -> BackendResult<ReaderStart> {
            self.say("start_reader");
            let mut state = self.state();
            if state.failing_starts > 0 {
                state.failing_starts -= 1;
                return Err(BackendError::rejected("the reader will not start"));
            }
            let started = workload(launch.generation, WorkloadPhase::Running);
            state.reader = Some(started.clone());
            state.launched_spec = Some(launch.launch_spec.clone());
            state.launched_reporters.push(
                launch
                    .egress_reporter
                    .as_ref()
                    .map(|reporter| reporter.expose().to_string()),
            );
            Ok(ReaderStart {
                workload: started,
                created: true,
            })
        }
        async fn changed(&self) {
            self.listener.woken().await;
        }
        fn remaining(&self, task: &TaskResources, part: ResourcePart) -> RemainingResource {
            let name = match part {
                ResourcePart::Workload => &task.workload,
                ResourcePart::Reader => &task.reader,
                _ => &task.storage,
            };
            RemainingResource {
                part,
                name: name.clone(),
                removal: Some(format!("remove {name}")),
            }
        }
        async fn stop_reader(&self, _task: &TaskResources) -> BackendResult<Removal> {
            self.say("stop_reader");
            let mut state = self.state();
            if let Some(error) = state.reader_stop_error.clone() {
                return Err(error);
            }
            if state.reader.is_none() {
                return Ok(Removal::AlreadyAbsent);
            }
            if state.slow_removals > 0 {
                state.slow_removals -= 1;
                return Ok(Removal::InProgress);
            }
            state.reader = None;
            Ok(Removal::Removed)
        }
    }

    /// A control plane that serves a scripted desired state: in full without
    /// a cursor (or with one it did not hand out last), else what changed
    /// since its last answer.
    #[derive(Clone)]
    struct StubLink {
        log: Log,
        commands: Arc<Mutex<Vec<DesiredCommand>>>,
        /// What it answered last, under which cursor.
        delivered: Arc<Mutex<(u64, BTreeMap<TaskId, DesiredCommand>)>>,
        /// Every read: whether it was full and how many commands it carried.
        reads: Arc<Mutex<Vec<(bool, usize)>>>,
        /// The lease epoch it grants and reads under.
        epoch: Arc<Mutex<u64>>,
        /// Whether the control plane refuses a reader credential.
        refuse_reader: Arc<Mutex<bool>>,
        /// The filter credential it issues with each runner and reader
        /// credential; `None` while the filter is off.
        egress_reporter: Arc<Mutex<Option<String>>>,
        /// What launch-spec fetches answer before they serve `spec`.
        fetch_failures: Arc<Mutex<VecDeque<ClientError>>>,
        /// The launch spec the control plane serves.
        spec: Arc<Mutex<Value>>,
        /// Whether a long-poll waits all its time (else it answers at once).
        long_polls_wait: Arc<Mutex<bool>>,
        /// Whether another controller holds the lease.
        held_elsewhere: Arc<Mutex<bool>>,
        /// How many times the lease was asked for.
        acquires: Arc<Mutex<usize>>,
        /// How many heartbeats had been sent at each lease acquisition.
        heartbeats_at_acquire: Arc<Mutex<Vec<usize>>>,
        /// Every heartbeat's report.
        heartbeats: Arc<Mutex<Vec<HeartbeatRequest>>>,
        /// What the control plane says of its active catalogue.
        active: Arc<Mutex<ActiveRuntime>>,
        /// Answers it gives before `active`, once each.
        earlier_answers: Arc<Mutex<VecDeque<ActiveRuntime>>>,
        /// What it answers instead of `active` for a question about one
        /// task: the runtime of that task.
        task_answers: Arc<Mutex<BTreeMap<TaskId, ActiveRuntime>>>,
        /// The component files it serves, by the hash asked for.
        component_files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
        /// The owner's automation worker the control plane wants of this
        /// controller.
        wanted_worker: Arc<Mutex<Option<WantedAutomationWorker>>>,
        /// The automation worker of each set it wants, by prefix.
        wanted_set_workers: Arc<Mutex<BTreeMap<String, WantedAutomationWorker>>>,
        /// Whether it refuses the credential of an automation worker.
        refuse_worker: Arc<Mutex<bool>>,
        /// The definition the last credential of a worker was asked for.
        worker_definition: Arc<Mutex<Option<String>>>,
        /// The effective task egress allowlist it serves; `None` like an
        /// older server.
        task_egress: Arc<Mutex<Option<ControllerTaskEgress>>>,
        /// How many times the allowlist was read.
        task_egress_reads: Arc<Mutex<usize>>,
        /// The owner's secret requests that wait; a commands response says
        /// so while there are any, and a claim takes them all.
        secret_requests: Arc<Mutex<Vec<SecretRequest>>>,
        /// How many times the secret requests were claimed.
        secret_claims: Arc<Mutex<usize>>,
        /// The outcome of each secret request sent, by request id.
        secret_results: Arc<Mutex<Vec<(String, SecretOutcome)>>>,
    }

    impl StubLink {
        fn say(&self, entry: &str) {
            self.log.lock().unwrap().push(entry.to_string());
        }

        /// Makes `command` the whole desired state.
        fn set(&self, command: DesiredCommand) {
            *self.commands.lock().unwrap() = vec![command];
        }

        fn reads(&self) -> Vec<(bool, usize)> {
            self.reads.lock().unwrap().clone()
        }

        fn lease(&self) -> LeaseView {
            lease(*self.epoch.lock().unwrap())
        }
    }

    fn stub_capability() -> ImageCapability {
        ImageCapability::Registry {
            user: narsor_protocol::controller::ImageUser {
                uid: 1000,
                gid: 1000,
            },
        }
    }

    fn lease(epoch: u64) -> LeaseView {
        LeaseView {
            controller_id: "c".into(),
            epoch,
            acquired_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::minutes(1),
        }
    }

    impl ControllerLink for StubLink {
        async fn acquire_lease(&self, _ttl: Option<u64>) -> Result<LeaseView, ClientError> {
            *self.acquires.lock().unwrap() += 1;
            self.heartbeats_at_acquire
                .lock()
                .unwrap()
                .push(self.heartbeats.lock().unwrap().len());
            if *self.held_elsewhere.lock().unwrap() {
                return Err(ClientError::Refused {
                    code: "lease_held".into(),
                    message: "another controller holds it".into(),
                });
            }
            Ok(self.lease())
        }
        async fn renew_lease(
            &self,
            _epoch: u64,
            _ttl: Option<u64>,
        ) -> Result<LeaseView, ClientError> {
            Ok(self.lease())
        }
        async fn release_lease(&self, _epoch: u64) -> Result<LeaseView, ClientError> {
            Ok(self.lease())
        }
        async fn heartbeat(
            &self,
            report: &HeartbeatRequest,
        ) -> Result<HeartbeatResponse, ClientError> {
            self.heartbeats.lock().unwrap().push(report.clone());
            Ok(HeartbeatResponse {
                automation_worker: self.wanted_worker.lock().unwrap().clone(),
                set_automation_workers: self.wanted_set_workers.lock().unwrap().clone(),
                catalogue: self.active.lock().unwrap().version.clone(),
                controller_id: "c".into(),
                server_time: Utc::now(),
                lease: Some(self.lease()),
                task_egress: self
                    .task_egress
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|allowlist| allowlist.revision.clone()),
            })
        }
        async fn active_runtime(
            &self,
            query: &ActiveRuntimeQuery,
        ) -> Result<ActiveRuntime, ClientError> {
            if let Some(earlier) = self.earlier_answers.lock().unwrap().pop_front() {
                return Ok(earlier);
            }
            let of_task = query
                .task
                .as_ref()
                .and_then(|task| self.task_answers.lock().unwrap().get(task).cloned());
            Ok(of_task.unwrap_or_else(|| self.active.lock().unwrap().clone()))
        }
        async fn claim_secret_requests(&self) -> Result<ClaimSecretRequestsResponse, ClientError> {
            *self.secret_claims.lock().unwrap() += 1;
            Ok(ClaimSecretRequestsResponse {
                requests: std::mem::take(&mut *self.secret_requests.lock().unwrap()),
            })
        }
        async fn send_secret_result(
            &self,
            id: &str,
            outcome: &SecretOutcome,
        ) -> Result<(), ClientError> {
            self.secret_results
                .lock()
                .unwrap()
                .push((id.to_string(), outcome.clone()));
            Ok(())
        }
        async fn task_egress(&self) -> Result<ControllerTaskEgress, ClientError> {
            *self.task_egress_reads.lock().unwrap() += 1;
            Ok(self.task_egress.lock().unwrap().clone().unwrap_or_default())
        }
        async fn component_file(&self, sha256: &str) -> Result<Vec<u8>, ClientError> {
            let known = self.component_files.lock().unwrap().get(sha256).cloned();
            known.ok_or_else(|| ClientError::Refused {
                code: "component_file_gone".into(),
                message: "no kept version has it".into(),
            })
        }
        async fn commands(
            &self,
            wait: u64,
            since: Option<u64>,
        ) -> Result<CommandsResponse, ClientError> {
            let long_poll_waits = *self.long_polls_wait.lock().unwrap();
            if wait > 0 && long_poll_waits {
                tokio::time::sleep(Duration::from_secs(wait)).await;
            }
            let current = self.commands.lock().unwrap().clone();
            let mut delivered = self.delivered.lock().unwrap();
            let full = since != Some(delivered.0);
            let commands: Vec<DesiredCommand> = if full {
                current.clone()
            } else {
                let changed = current
                    .iter()
                    .filter(|c| delivered.1.get(&c.task_id) != Some(*c))
                    .cloned();
                let gone = delivered
                    .1
                    .values()
                    .filter(|d| !current.iter().any(|c| c.task_id == d.task_id))
                    .map(|d| DesiredCommand {
                        action: DesiredAction::Forget,
                        ..d.clone()
                    });
                changed.chain(gone).collect()
            };
            delivered.0 += 1;
            delivered.1 = current
                .into_iter()
                .map(|c| (c.task_id.clone(), c))
                .collect();
            self.reads.lock().unwrap().push((full, commands.len()));
            Ok(CommandsResponse {
                lease_epoch: *self.epoch.lock().unwrap(),
                cursor: delivered.0,
                full,
                commands,
                secret_requests: !self.secret_requests.lock().unwrap().is_empty(),
            })
        }
        async fn acknowledge(&self, acks: Vec<CommandAck>) -> Result<AckResponse, ClientError> {
            Ok(AckResponse { acknowledged: acks })
        }
        async fn report(&self, report: &ReportRequest) -> Result<ReportResponse, ClientError> {
            self.say(&format!("report {:?}", report.observation));
            if let Some(detail) = &report.summary.detail {
                self.say(&format!("detail {detail}"));
            }
            if let Some(cause) = report.summary.cause {
                self.say(&format!("cause {cause:?}"));
            }
            if !report.summary.remaining.is_empty() {
                self.say(&format!(
                    "workload_present {}",
                    report.summary.workload_present
                ));
            }
            for part in &report.summary.remaining {
                self.say(&format!(
                    "remaining {:?} {} | {}",
                    part.part,
                    part.name,
                    part.removal.as_deref().unwrap_or("")
                ));
            }
            Ok(ReportResponse {
                applied: true,
                runner_state: match report.observation {
                    Observation::StartAccepted => RunnerState::Provisioning,
                    _ => self
                        .commands
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|c| c.task_id.as_str() == report.task_id)
                        .map_or(RunnerState::Archived, |c| c.runner_state),
                },
                generation: report.desired_generation,
            })
        }
        async fn issue_runner_credential(
            &self,
            task_id: &str,
            request: &RunnerCredentialRequest,
        ) -> Result<RunnerCredentialResponse, ClientError> {
            self.say("issue_runner_credential");
            Ok(self.credential(task_id, request))
        }
        async fn issue_reader_credential(
            &self,
            task_id: &str,
            request: &RunnerCredentialRequest,
        ) -> Result<RunnerCredentialResponse, ClientError> {
            self.say("issue_reader_credential");
            if *self.refuse_reader.lock().unwrap() {
                return Err(ClientError::Refused {
                    code: "reader_not_wanted".into(),
                    message: "nobody is reading it".into(),
                });
            }
            Ok(self.credential(task_id, request))
        }
        async fn fetch_launch_spec(
            &self,
            _task_id: &str,
            _generation: u64,
        ) -> Result<Value, ClientError> {
            self.say("fetch_launch_spec");
            if let Some(error) = self.fetch_failures.lock().unwrap().pop_front() {
                return Err(error);
            }
            Ok(self.spec.lock().unwrap().clone())
        }
        async fn report_environment(
            &self,
            _task_id: &str,
            report: &EnvironmentReport,
        ) -> Result<EnvironmentReportResponse, ClientError> {
            self.say("report_environment");
            Ok(EnvironmentReportResponse {
                environment_identity: report.environment["identity"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            })
        }
        async fn issue_observer_worker_credential(
            &self,
            request: &ObserverWorkerCredentialRequest,
        ) -> Result<ObserverWorkerCredentialResponse, ClientError> {
            if *self.refuse_worker.lock().unwrap() {
                return Err(ClientError::Refused {
                    code: "automation_worker_not_wanted".into(),
                    message: "no worker of yours".into(),
                });
            }
            self.say(&match &request.set {
                None => "issue_worker_credential".to_string(),
                Some(prefix) => format!("issue_worker_credential {prefix}"),
            });
            self.worker_definition
                .lock()
                .unwrap()
                .clone_from(&request.definition);
            Ok(ObserverWorkerCredentialResponse {
                incarnation: request.incarnation.clone(),
                credential: "nsw.test".into(),
            })
        }
        async fn revoke_observer_worker_credential(
            &self,
            request: &ObserverWorkerCredentialRequest,
        ) -> Result<(), ClientError> {
            self.say(&match &request.set {
                None => "revoke_worker_credential".to_string(),
                Some(prefix) => format!("revoke_worker_credential {prefix}"),
            });
            Ok(())
        }
    }

    impl StubLink {
        fn credential(
            &self,
            task_id: &str,
            request: &RunnerCredentialRequest,
        ) -> RunnerCredentialResponse {
            let egress = self.egress_reporter.lock().unwrap().clone();
            RunnerCredentialResponse {
                task_id: TaskId::parse(task_id).unwrap(),
                generation: request.generation,
                incarnation: request.incarnation.clone(),
                credential: "nsr.test".into(),
                expires_at: Utc::now() + chrono::Duration::minutes(5),
                egress: egress.map(|reporter_credential| EgressReporterGrant {
                    reporter_credential,
                }),
            }
        }
    }

    fn launch_spec() -> narsor_model::domain::TaskLaunchSpec {
        use narsor_model::domain::{
            ResolvedEnvironment, ResourceProfile, TaskLaunchSpec, TaskWorkspace,
        };
        TaskLaunchSpec::new(
            "wf",
            1,
            serde_json::json!({}),
            TaskWorkspace::none(),
            ResolvedEnvironment::harness_only("claude-code"),
            ResourceProfile::new(1000, 2048),
        )
    }

    fn desired(
        runner_state: RunnerState,
        action: DesiredAction,
        reader_needed: bool,
    ) -> DesiredCommand {
        DesiredCommand {
            task_id: TaskId::parse("task-1").unwrap(),
            generation: 2,
            runner_state,
            action,
            resource_key: "task-1".into(),
            launch_digest: launch_spec().digest,
            runner: None,
            reader_needed,
        }
    }

    struct Rig {
        log: Log,
        backend: StubBackend,
        link: StubLink,
        controller: Controller<StubBackend, StubLink>,
    }

    impl Rig {
        fn new(command: DesiredCommand) -> Self {
            Self::with_config(command, |_| {})
        }

        /// Makes `commands` the whole desired state.
        fn desire(&self, commands: Vec<DesiredCommand>) {
            *self.link.commands.lock().unwrap() = commands;
        }

        fn observed(&self) -> usize {
            self.backend.state().observed
        }

        /// Runs the controller on its own, as `run` does in production,
        /// with long-polls that wait their time; dropping the handle stops
        /// it.
        fn run(self) -> Running {
            *self.link.long_polls_wait.lock().unwrap() = true;
            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
            tokio::spawn(self.controller.run(async {
                let _ = stopped.await;
            }));
            Running {
                log: self.log,
                backend: self.backend,
                link: self.link,
                _stop: stop,
            }
        }

        fn with_restart_interval(command: DesiredCommand, interval: Duration) -> Self {
            Self::with_config(command, |config| config.reader_restart_interval = interval)
        }

        fn with_config(
            command: DesiredCommand,
            configure: impl FnOnce(&mut ControllerConfig),
        ) -> Self {
            let log: Log = Arc::default();
            let backend = StubBackend::new(&log);
            let link = StubLink {
                log: Arc::clone(&log),
                commands: Arc::new(Mutex::new(vec![command])),
                delivered: Arc::default(),
                reads: Arc::default(),
                epoch: Arc::new(Mutex::new(1)),
                refuse_reader: Arc::new(Mutex::new(false)),
                egress_reporter: Arc::default(),
                fetch_failures: Arc::default(),
                spec: Arc::new(Mutex::new(serde_json::to_value(launch_spec()).unwrap())),
                long_polls_wait: Arc::default(),
                held_elsewhere: Arc::default(),
                acquires: Arc::default(),
                heartbeats_at_acquire: Arc::default(),
                heartbeats: Arc::default(),
                active: Arc::default(),
                earlier_answers: Arc::default(),
                task_answers: Arc::default(),
                component_files: Arc::default(),
                wanted_worker: Arc::default(),
                wanted_set_workers: Arc::default(),
                refuse_worker: Arc::default(),
                worker_definition: Arc::default(),
                task_egress: Arc::default(),
                task_egress_reads: Arc::default(),
                secret_requests: Arc::default(),
                secret_claims: Arc::default(),
                secret_results: Arc::default(),
            };
            let mut config = ControllerConfig::new("http://cp.test");
            config.reader_restart_interval = Duration::from_secs(60);
            configure(&mut config);
            Self {
                controller: Controller::new(backend.clone(), link.clone(), config),
                log,
                backend,
                link,
            }
        }
    }

    /// A [`Rig`]'s controller running on its own.
    struct Running {
        log: Log,
        backend: StubBackend,
        link: StubLink,
        _stop: tokio::sync::oneshot::Sender<()>,
    }

    impl Running {
        /// The platform saw a change.
        fn event(&self) {
            self.backend.wake.wake();
        }

        fn reported(&self, observation: &str) -> bool {
            said(&self.log)
                .iter()
                .any(|line| line.starts_with(&format!("report {observation}")))
        }
    }

    /// The automation worker of the image `digit` with `components`.
    fn wanted_worker(
        digit: char,
        components: Vec<AutomationWorkerComponent>,
    ) -> WantedAutomationWorker {
        WantedAutomationWorker {
            image: TaskImageReference::Registry {
                reference: format!("registry.test/task@sha256:{}", digit.to_string().repeat(64)),
            },
            components,
            start: Vec::new(),
            script_secrets: None,
            version: None,
        }
    }

    /// The rig of a platform that runs the automation worker, wanted from
    /// the image `digit`; nothing else to do.
    fn worker_rig(digit: char) -> Rig {
        let rig = Rig::new(desired(RunnerState::Stopped, DesiredAction::Hold, false));
        rig.backend.state().runs_worker = true;
        rig.want_worker(digit);
        rig
    }

    impl Rig {
        fn want_worker(&self, digit: char) {
            self.want_worker_with(digit, Vec::new());
        }

        fn want_worker_with(&self, digit: char, components: Vec<AutomationWorkerComponent>) {
            *self.link.wanted_worker.lock().unwrap() = Some(wanted_worker(digit, components));
        }

        /// Wants the worker of the set `prefix` from the image `digit`;
        /// `None` wants it no more.
        fn want_set_worker(&self, prefix: &str, digit: Option<char>) {
            let mut wanted = self.link.wanted_set_workers.lock().unwrap();
            match digit {
                Some(digit) => wanted.insert(prefix.to_string(), wanted_worker(digit, Vec::new())),
                None => wanted.remove(prefix),
            };
        }

        fn set_worker_image(&self, prefix: &str) -> Option<String> {
            let state = self.backend.state();
            state.set_workers.get(prefix).map(|w| w.image.clone())
        }

        fn reported_set_workers(&self) -> BTreeMap<String, AutomationWorkerReport> {
            let heartbeats = self.link.heartbeats.lock().unwrap();
            heartbeats.last().unwrap().set_automation_workers.clone()
        }

        /// Steps through `duration`, a second at a time.
        async fn steps_for(&mut self, duration: Duration) {
            for _ in 0..duration.as_secs() {
                self.controller.step().await;
                tokio::time::advance(Duration::from_secs(1)).await;
            }
        }

        fn worker_phase(&self, phase: WorkerPhase) {
            self.backend
                .state()
                .worker
                .as_mut()
                .expect("a worker")
                .phase = phase;
        }

        fn worker_image(&self) -> Option<String> {
            self.backend
                .state()
                .worker
                .as_ref()
                .map(|w| w.image.clone())
        }

        fn worker_said(&self) -> Vec<String> {
            said(&self.log)
                .into_iter()
                .filter(|line| line.contains("worker"))
                .collect()
        }

        fn reported_worker(&self) -> Option<AutomationWorkerReport> {
            let heartbeats = self.link.heartbeats.lock().unwrap();
            heartbeats.last().unwrap().automation_worker.clone()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_image_replaces_the_worker_only_once_the_old_one_is_gone() {
        let mut rig = worker_rig('a');
        rig.steps_for(Duration::from_secs(2)).await;
        rig.worker_phase(WorkerPhase::Running);
        rig.steps_for(Duration::from_secs(30)).await;
        assert_eq!(
            rig.worker_said(),
            ["issue_worker_credential", "create_worker"],
            "one worker, left alone"
        );
        assert_eq!(
            rig.reported_worker(),
            Some(AutomationWorkerReport::default())
        );

        rig.want_worker('b');
        rig.steps_for(Duration::from_secs(30)).await;
        assert!(rig.worker_image().unwrap().contains("aaa"), "still going");
        rig.backend.state().worker = None;
        rig.steps_for(Duration::from_secs(1)).await;

        assert!(rig.worker_image().unwrap().contains("bbb"));
        assert_eq!(
            rig.worker_said()[2..],
            [
                "remove_worker",
                "revoke_worker_credential",
                "issue_worker_credential",
                "create_worker"
            ]
        );

        // Nothing is wanted any more (automations off, say).
        *rig.link.wanted_worker.lock().unwrap() = None;
        rig.steps_for(Duration::from_secs(30)).await;
        rig.backend.state().worker = None;
        rig.steps_for(Duration::from_secs(30)).await;
        assert_eq!(rig.worker_image(), None);
        assert_eq!(
            rig.worker_said()[6..],
            ["remove_worker", "revoke_worker_credential"]
        );

        // A new image of a set's runtime replaces only that set's worker.
        rig.want_worker('b');
        rig.want_set_worker("team", Some('c'));
        rig.steps_for(Duration::from_secs(30)).await;
        assert!(rig.set_worker_image("team").unwrap().contains("ccc"));
        rig.want_set_worker("team", Some('d'));
        rig.steps_for(Duration::from_secs(30)).await;
        assert!(
            rig.set_worker_image("team").unwrap().contains("ccc"),
            "still going"
        );
        rig.backend.state().set_workers.clear();
        rig.steps_for(Duration::from_secs(1)).await;
        assert!(rig.set_worker_image("team").unwrap().contains("ddd"));
        assert!(rig.worker_image().unwrap().contains("bbb"));
        assert_eq!(count(&rig.log, "create_worker"), 3, "the owner's: a, b, b");
        assert_eq!(count(&rig.log, "remove_worker"), 2);
        assert_eq!(count(&rig.log, "create_worker team"), 2);
        assert_eq!(count(&rig.log, "remove_worker team"), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_worker_per_runtime_is_created_and_one_no_longer_wanted_is_removed() {
        let mut rig = worker_rig('a');
        rig.want_set_worker("team", Some('c'));
        rig.steps_for(Duration::from_secs(2)).await;
        rig.worker_phase(WorkerPhase::Running);
        rig.steps_for(Duration::from_secs(30)).await;
        assert!(rig.worker_image().unwrap().contains("aaa"));
        assert!(rig.set_worker_image("team").unwrap().contains("ccc"));
        assert_eq!(
            rig.reported_set_workers(),
            BTreeMap::from([("team".to_string(), AutomationWorkerReport::default())])
        );

        rig.want_set_worker("team", None);
        rig.steps_for(Duration::from_secs(30)).await;
        rig.backend.state().set_workers.clear();
        rig.steps_for(Duration::from_secs(30)).await;

        assert_eq!(rig.set_worker_image("team"), None);
        let mut said = rig.worker_said();
        said.sort();
        assert_eq!(
            said,
            [
                "create_worker",
                "create_worker team",
                "issue_worker_credential",
                "issue_worker_credential team",
                "remove_worker team",
                "revoke_worker_credential team",
            ],
            "the owner's worker is left alone"
        );
        assert!(rig.worker_image().unwrap().contains("aaa"));
        assert_eq!(rig.reported_set_workers(), BTreeMap::new());
    }

    #[tokio::test(start_paused = true)]
    async fn a_version_that_changes_only_the_secrets_or_the_files_replaces_the_worker() {
        let glab = vec![
            serde_json::from_value::<AutomationWorkerComponent>(serde_json::json!({
                "name": "glab",
                "secrets": [{ "name": "gitlab-token", "env": "GITLAB_TOKEN" }],
            }))
            .unwrap(),
        ];
        let mut rig = worker_rig('a');
        rig.steps_for(Duration::from_secs(2)).await;
        let mut created = 1;
        for start in [Vec::new(), vec![rig.serves("glab", b"cp config \"$HOME\"")]] {
            rig.worker_phase(WorkerPhase::Running);
            rig.want_worker_with('a', glab.clone());
            rig.link
                .wanted_worker
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .start = start;
            rig.steps_for(Duration::from_secs(30)).await;
            assert_eq!(count(&rig.log, "remove_worker"), created);
            rig.backend.state().worker = None;
            rig.steps_for(Duration::from_secs(2)).await;
            created += 1;
            assert_eq!(count(&rig.log, "create_worker"), created);
            let running = rig
                .backend
                .state()
                .worker
                .as_ref()
                .unwrap()
                .identity
                .clone();
            let told = rig.link.worker_definition.lock().unwrap().clone();
            assert_eq!(told, Some(running), "the server knows what the worker has");
        }

        // The same publication again changes nothing.
        rig.worker_phase(WorkerPhase::Running);
        rig.steps_for(Duration::from_secs(30)).await;
        assert_eq!(count(&rig.log, "create_worker"), created);
        assert!(rig.worker_image().unwrap().contains("aaa"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_worker_of_an_earlier_controller_is_removed_before_a_new_one_is_created() {
        let mut rig = worker_rig('a');
        rig.backend.state().worker = Some(WorkerInstance {
            incarnation: "left-behind".into(),
            image: format!("registry.test/task@sha256:{}", "a".repeat(64)),
            identity: String::new(),
            phase: WorkerPhase::Running,
        });

        rig.steps_for(Duration::from_secs(3)).await;
        assert_eq!(count(&rig.log, "create_worker"), 0);
        rig.backend.state().worker = None;
        rig.steps_for(Duration::from_secs(1)).await;

        assert_eq!(count(&rig.log, "create_worker"), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_worker_that_keeps_ending_is_replaced_after_growing_pauses_with_its_reason_reported()
    {
        let mut rig = worker_rig('a');
        let mut replaced_after = Vec::new();
        for attempt in 1..=3 {
            let started = Instant::now();
            while count(&rig.log, "create_worker") < attempt {
                rig.steps_for(Duration::from_secs(1)).await;
            }
            replaced_after.push(started.elapsed().as_secs());
            rig.worker_phase(WorkerPhase::Ended {
                problem: "needs glibc 2.39".into(),
            });
            rig.steps_for(Duration::from_secs(1)).await;
            rig.backend.state().worker = None;
        }

        assert!(
            replaced_after[1] >= 4 && replaced_after[2] >= 2 * replaced_after[1],
            "{replaced_after:?}"
        );
        rig.steps_for(Duration::from_secs(1)).await;
        assert_eq!(
            rig.reported_worker().unwrap().problem.as_deref(),
            Some("needs glibc 2.39")
        );

        // A worker that stays up clears the reason.
        rig.steps_for(Duration::from_secs(30)).await;
        rig.worker_phase(WorkerPhase::Running);
        rig.steps_for(Duration::from_secs(90)).await;
        assert_eq!(
            rig.reported_worker(),
            Some(AutomationWorkerReport::default())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_credential_or_a_failed_creation_leaves_no_worker_and_is_reported() {
        let mut rig = worker_rig('a');
        *rig.link.refuse_worker.lock().unwrap() = true;
        rig.steps_for(Duration::from_secs(20)).await;
        assert_eq!(count(&rig.log, "create_worker"), 0);
        let problem = rig.reported_worker().unwrap().problem.unwrap();
        assert!(problem.contains("credential"), "{problem}");

        *rig.link.refuse_worker.lock().unwrap() = false;
        rig.backend.state().worker_error = Some(BackendError::transient("quota exceeded"));
        while count(&rig.log, "create_worker") == 0 {
            rig.steps_for(Duration::from_secs(1)).await;
        }
        rig.steps_for(Duration::from_secs(1)).await;
        rig.backend.state().worker = None;
        rig.steps_for(Duration::from_secs(1)).await;
        assert_eq!(
            rig.worker_said()[1..],
            ["create_worker", "remove_worker", "revoke_worker_credential"]
        );
        let problem = rig.reported_worker().unwrap().problem.unwrap();
        assert!(problem.contains("quota exceeded"), "{problem}");
    }

    #[tokio::test(start_paused = true)]
    async fn no_worker_is_created_while_the_platform_cannot_tell_whether_one_lives() {
        let mut rig = worker_rig('a');
        rig.backend.state().worker_unknown = true;
        rig.steps_for(Duration::from_secs(30)).await;
        assert_eq!(rig.worker_said(), Vec::<String>::new());

        rig.backend.state().worker_unknown = false;
        rig.steps_for(Duration::from_secs(1)).await;
        assert_eq!(count(&rig.log, "create_worker"), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_controller_stopped_while_it_creates_the_worker_still_removes_and_revokes_it() {
        let rig = worker_rig('a');
        rig.backend.state().worker_creation_hangs = true;
        let running = rig.run();
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(count(&running.log, "create_worker"), 1);
        let log = Arc::clone(&running.log);

        drop(running);
        tokio::time::sleep(Duration::from_secs(1)).await;

        assert_eq!(count(&log, "remove_worker"), 1);
        assert_eq!(count(&log, "revoke_worker_credential"), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_short_lease_still_learns_which_worker_is_wanted() {
        let mut rig = Rig::with_config(
            desired(RunnerState::Stopped, DesiredAction::Hold, false),
            |config| config.lease_ttl = Duration::from_secs(30),
        );
        rig.backend.state().runs_worker = true;
        rig.steps_for(Duration::from_secs(12)).await;
        rig.want_worker('a');

        rig.steps_for(Duration::from_secs(30)).await;

        assert_eq!(count(&rig.log, "create_worker"), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_controller_that_stops_takes_its_worker_and_the_credential_along() {
        let rig = worker_rig('a');
        let running = rig.run();
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(count(&running.log, "create_worker"), 1);
        let (log, backend) = (Arc::clone(&running.log), running.backend.clone());

        drop(running);
        tokio::time::sleep(Duration::from_secs(1)).await;

        assert_eq!(
            backend.state().worker.as_ref().map(|w| w.phase.clone()),
            Some(WorkerPhase::Removing)
        );
        assert_eq!(count(&log, "revoke_worker_credential"), 1);
    }

    /// R4: a runner that exits is reported lost at the event, not at the
    /// next periodic observation a `poll_wait` later.
    #[tokio::test(start_paused = true)]
    async fn a_runner_exit_is_reported_long_before_the_next_periodic_observation() {
        let rig = Rig::new(desired(RunnerState::Running, DesiredAction::Run, false));
        rig.backend.state().work = Some(workload(2, WorkloadPhase::Running));
        let running = rig.run();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!running.reported("WorkloadLost"));

        running.backend.state().work = Some(workload(2, WorkloadPhase::Exited { code: Some(1) }));
        running.event();
        tokio::time::sleep(Duration::from_millis(100)).await;

        assert!(
            running.reported("WorkloadLost"),
            "reported at the event, {:?}",
            said(&running.log)
        );
    }

    /// D58: an event only makes the controller observe; a workload still
    /// being deleted is not a confirmed loss, however it was noticed.
    #[tokio::test(start_paused = true)]
    async fn an_event_alone_never_confirms_a_loss() {
        let rig = Rig::new(desired(RunnerState::Unknown, DesiredAction::Hold, false));
        rig.backend.state().work = Some(workload(2, WorkloadPhase::Deleting));
        let running = rig.run();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let before = running.backend.state().observed;

        running.event();
        tokio::time::sleep(Duration::from_millis(100)).await;

        assert!(
            running.backend.state().observed > before,
            "observed at the event"
        );
        assert!(
            !running.reported("LossConfirmed"),
            "{:?}",
            said(&running.log)
        );
    }

    /// In standby the backend is not this controller's to touch: events
    /// neither reach it nor hurry the lease attempts, which keep the pace
    /// they keep without events.
    #[tokio::test(start_paused = true)]
    async fn events_in_standby_touch_nothing() {
        let mut lease_attempts = Vec::new();
        for events in [false, true] {
            let rig = Rig::new(desired(RunnerState::Running, DesiredAction::Run, false));
            *rig.link.held_elsewhere.lock().unwrap() = true;
            let running = rig.run();

            for _ in 0..10 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if events {
                    running.event();
                }
            }

            assert_eq!(running.backend.state().observed, 0, "events: {events}");
            lease_attempts.push(*running.link.acquires.lock().unwrap());
        }
        assert_eq!(lease_attempts[0], lease_attempts[1], "{lease_attempts:?}");
    }

    /// A reader's deaths wake the controller like any event, yet a dying
    /// reader is replaced at most once per `reader_restart_interval`.
    #[tokio::test(start_paused = true)]
    async fn a_burst_of_reader_deaths_replaces_the_reader_once_per_restart_interval() {
        let rig = Rig::with_restart_interval(
            desired(RunnerState::Stopped, DesiredAction::KeepPaused, true),
            Duration::from_secs(5),
        );
        let running = rig.run();

        // Whatever reader lives dies, every 200 ms, for 12 s.
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if let Some(reader) = running.backend.state().reader.as_mut() {
                reader.phase = WorkloadPhase::Exited { code: Some(1) };
            }
            running.event();
        }

        assert_eq!(
            count(&running.log, "start_reader"),
            3,
            "at 0 s and about 5 s and 10 s"
        );
        assert!(!running.reported("WorkloadLost"), "a reader is no workload");
    }

    /// The server decides per Pod whether it gets the egress filter: the
    /// filter credential it issues with a runner or reader credential
    /// reaches the backend with that launch, and no credential means no
    /// filter.
    #[tokio::test]
    async fn a_launch_carries_the_filter_credential_exactly_when_the_server_issues_one() {
        for issued in [None, Some("nsf.task-1.secret".to_string())] {
            let mut work = Rig::new(desired(RunnerState::Queued, DesiredAction::Start, false));
            *work.link.egress_reporter.lock().unwrap() = issued.clone();
            work.controller.step().await;
            work.link.set(desired(
                RunnerState::Provisioning,
                DesiredAction::Provision,
                false,
            ));
            work.controller.step().await;

            let mut read = Rig::new(desired(
                RunnerState::Stopped,
                DesiredAction::KeepPaused,
                true,
            ));
            *read.link.egress_reporter.lock().unwrap() = issued.clone();
            read.controller.step().await;

            for (what, rig) in [("workload", &work), ("reader", &read)] {
                assert_eq!(
                    rig.backend.state().launched_reporters,
                    [issued.clone()],
                    "{what}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_reader_is_started_for_a_stopped_task_an_owner_reads() {
        let mut rig = Rig::new(desired(
            RunnerState::Stopped,
            DesiredAction::KeepPaused,
            true,
        ));

        rig.controller.step().await;

        assert_eq!(
            said(&rig.log),
            [
                "fetch_launch_spec",
                "issue_reader_credential",
                "start_reader"
            ],
            "no report: a reader says nothing about the task"
        );
        let reader = rig.backend.state().reader.clone().expect("a reader");
        assert_eq!(
            reader.launch_generation, 2,
            "bound to the current generation"
        );
        // Wanted and running: a later step starts nothing more.
        rig.controller.step().await;
        assert_eq!(count(&rig.log, "start_reader"), 1);
        assert_eq!(count(&rig.log, "stop_reader"), 0, "keep-paused spares it");
    }

    #[tokio::test]
    async fn an_unwanted_reader_is_removed_and_a_task_without_one_is_not_asked_again() {
        let mut rig = Rig::new(desired(
            RunnerState::Stopped,
            DesiredAction::KeepPaused,
            false,
        ));
        rig.backend.state().reader = Some(workload(2, WorkloadPhase::Running));

        rig.controller.step().await;
        assert!(rig.backend.state().reader.is_none());
        assert_eq!(count(&rig.log, "stop_reader"), 1);

        rig.controller.step().await;
        rig.controller.step().await;
        assert_eq!(count(&rig.log, "stop_reader"), 1, "known to have none");
    }

    #[tokio::test]
    async fn the_work_starts_only_after_the_reader_is_confirmed_gone() {
        let mut rig = Rig::new(desired(RunnerState::Queued, DesiredAction::Start, false));
        rig.backend.state().reader = Some(workload(2, WorkloadPhase::Running));
        rig.backend.state().slow_removals = 2;

        for _ in 0..2 {
            rig.controller.step().await;
            assert_eq!(count(&rig.log, "provision"), 0, "{:?}", said(&rig.log));
            assert_eq!(count(&rig.log, "report StartAccepted"), 0);
        }
        rig.controller.step().await;

        let log = said(&rig.log);
        let removed = log.iter().rposition(|l| l == "stop_reader").unwrap();
        let accepted = position(&rig.log, "report StartAccepted").expect("accepted");
        let provisioned = position(&rig.log, "provision").expect("provisioned");
        assert!(removed < accepted && accepted < provisioned, "{log:?}");
        assert!(rig.backend.state().reader.is_none());
    }

    #[tokio::test]
    async fn an_archive_removes_the_reader_before_the_storage() {
        let mut rig = Rig::new(desired(
            RunnerState::Archiving,
            DesiredAction::Archive,
            false,
        ));
        rig.backend.state().reader = Some(workload(2, WorkloadPhase::Running));
        rig.backend.state().slow_removals = 1;

        rig.controller.step().await;
        assert_eq!(count(&rig.log, "archive"), 0);
        rig.controller.step().await;

        let removed = said(&rig.log)
            .iter()
            .rposition(|l| l == "stop_reader")
            .unwrap();
        assert!(removed < position(&rig.log, "archive").expect("archived"));
        assert!(position(&rig.log, "report ResourcesDeleted").is_some());
    }

    /// The `remaining` lines of every report.
    fn remaining_said(log: &Log) -> Vec<String> {
        said(log)
            .into_iter()
            .filter(|line| line.starts_with("remaining "))
            .collect()
    }

    fn archiving() -> Rig {
        Rig::new(desired(
            RunnerState::Archiving,
            DesiredAction::Archive,
            false,
        ))
    }

    #[tokio::test]
    async fn a_failed_archive_reports_the_parts_that_remain_with_the_error() {
        // Covers AE4 (data part).
        let rig = archiving();
        rig.backend.state().archive_answer = Some(Err(BackendError::rejected("permission denied")));
        let mut rig = rig;

        rig.controller.step().await;

        assert_eq!(count(&rig.log, "report Status"), 1);
        assert_eq!(
            count(&rig.log, "detail archive incomplete: permission denied"),
            1
        );
        assert_eq!(count(&rig.log, "workload_present false"), 1);
        assert_eq!(
            remaining_said(&rig.log),
            ["remaining Storage s-task-1 | remove s-task-1"]
        );
        assert_eq!(count(&rig.log, "report ResourcesDeleted"), 0);
    }

    #[tokio::test]
    async fn a_failed_archive_that_cannot_observe_lists_both_parts() {
        let mut rig = archiving();
        rig.backend.state().archive_answer = Some(Err(BackendError::transient("no answer")));
        rig.backend.state().observe_error = Some(BackendError::transient("no answer"));

        rig.controller.step().await;

        assert_eq!(
            remaining_said(&rig.log),
            [
                "remaining Workload w-task-1 | remove w-task-1",
                "remaining Storage s-task-1 | remove s-task-1"
            ]
        );
    }

    #[tokio::test]
    async fn an_archive_stuck_on_its_workload_reports_it_once() {
        let mut rig = archiving();
        rig.backend.state().archive_answer = Some(Ok(ArchiveProgress {
            workload: Removal::InProgress,
            storage: Removal::InProgress,
        }));

        rig.controller.step().await;
        rig.controller.step().await;

        assert_eq!(count(&rig.log, "report Status"), 1, "{:?}", said(&rig.log));
        assert!(said(&rig.log)
            .iter()
            .any(|line| line.starts_with("detail archive in progress: ")));
        // The workload is still being deleted, so it is still there.
        assert_eq!(count(&rig.log, "workload_present true"), 1);
        assert_eq!(
            remaining_said(&rig.log),
            [
                "remaining Workload w-task-1 | remove w-task-1",
                "remaining Storage s-task-1 | remove s-task-1"
            ]
        );
    }

    #[tokio::test]
    async fn an_archive_held_by_a_reader_that_will_not_go_reports_the_reader() {
        let mut rig = archiving();
        rig.backend.state().reader = Some(workload(2, WorkloadPhase::Running));
        rig.backend.state().reader_stop_error = Some(BackendError::rejected("node gone"));

        rig.controller.step().await;
        rig.controller.step().await;

        assert_eq!(count(&rig.log, "archive"), 0);
        assert_eq!(count(&rig.log, "report Status"), 1, "{:?}", said(&rig.log));
        assert_eq!(
            count(&rig.log, "detail archive waiting for the reader: node gone"),
            1
        );
        assert_eq!(
            remaining_said(&rig.log),
            ["remaining Reader r-task-1 | remove r-task-1"]
        );
    }

    #[tokio::test]
    async fn a_complete_archive_still_reports_resources_deleted() {
        // Covers AE1, AE2 (controller part): a workload whose runner does
        // not answer is deleted with the storage, and no runner is asked.
        let mut rig = archiving();
        rig.backend.state().work = Some(workload(2, WorkloadPhase::Running));

        rig.controller.step().await;

        assert!(position(&rig.log, "report ResourcesDeleted").is_some());
        assert!(remaining_said(&rig.log).is_empty());
        assert_eq!(count(&rig.log, "report Status"), 0);
    }

    #[tokio::test]
    async fn an_interrupted_tasks_live_workload_keeps_a_reader_from_starting() {
        let mut rig = Rig::new(desired(RunnerState::Interrupted, DesiredAction::Hold, true));
        rig.backend.state().work = Some(workload(1, WorkloadPhase::Running));

        rig.controller.step().await;
        assert_eq!(count(&rig.log, "start_reader"), 0, "{:?}", said(&rig.log));
        assert_eq!(count(&rig.log, "issue_reader_credential"), 0);

        assert_eq!(count(&rig.log, "release_compute"), 0, "a live one stays");
    }

    #[tokio::test]
    async fn a_dead_working_pod_is_removed_before_a_reader_starts() {
        // #325: the runner exited 3 (a missing secret); its Pod must not
        // stay beside the reader of the same task.
        let mut rig = Rig::new(desired(RunnerState::Interrupted, DesiredAction::Hold, true));
        rig.backend.state().work = Some(workload(1, WorkloadPhase::Exited { code: Some(3) }));

        rig.controller.step().await;
        rig.controller.step().await;

        let log = said(&rig.log);
        let released = position(&rig.log, "release_compute");
        assert!(released.is_some(), "the dead working Pod goes: {log:?}");
        assert!(rig.backend.state().work.is_none(), "{log:?}");
        // Once the dead Pod is gone, the interrupted task still gets its
        // reader, and only one.
        let started = position(&rig.log, "start_reader");
        assert!(
            started.is_some(),
            "a reader starts after the removal: {log:?}"
        );
        assert!(released < started, "no reader beside it: {log:?}");
        assert_eq!(count(&rig.log, "start_reader"), 1, "{log:?}");
    }

    #[tokio::test]
    async fn a_dead_working_pod_that_cannot_be_removed_keeps_the_reader_away() {
        let mut rig = Rig::new(desired(RunnerState::Interrupted, DesiredAction::Hold, true));
        rig.backend.state().work = Some(workload(1, WorkloadPhase::Exited { code: Some(3) }));
        rig.backend.state().release_error = Some(BackendError::rejected("pods is forbidden"));

        rig.controller.step().await;

        let log = said(&rig.log);
        assert_eq!(count(&rig.log, "start_reader"), 0, "{log:?}");
        assert_eq!(count(&rig.log, "provision"), 0, "{log:?}");
        assert_eq!(
            count(
                &rig.log,
                "detail the runner's dead workload cannot be removed: pods is forbidden"
            ),
            1,
            "{log:?}"
        );
    }

    #[tokio::test]
    async fn a_reader_the_control_plane_no_longer_wants_is_not_started() {
        let mut rig = Rig::new(desired(
            RunnerState::Stopped,
            DesiredAction::KeepPaused,
            true,
        ));
        *rig.link.refuse_reader.lock().unwrap() = true;

        rig.controller.step().await;

        assert_eq!(count(&rig.log, "issue_reader_credential"), 1);
        assert_eq!(count(&rig.log, "start_reader"), 0);
    }

    #[tokio::test]
    async fn a_failed_or_dead_reader_is_retried_only_after_the_restart_interval() {
        let mut rig = Rig::new(desired(
            RunnerState::Stopped,
            DesiredAction::KeepPaused,
            true,
        ));
        rig.backend.state().failing_starts = 1;

        rig.controller.step().await;
        rig.controller.step().await;
        rig.controller.step().await;
        assert_eq!(
            count(&rig.log, "start_reader"),
            1,
            "held back after a failure"
        );
        assert!(rig.backend.state().reader.is_none());

        // With no wait, the same failure is retried at once, and a reader
        // that then dies is replaced.
        let mut rig = Rig::with_restart_interval(
            desired(RunnerState::Stopped, DesiredAction::KeepPaused, true),
            Duration::ZERO,
        );
        rig.backend.state().failing_starts = 1;
        rig.controller.step().await;
        rig.controller.step().await;
        assert!(rig.backend.state().reader.is_some());
        rig.backend.state().reader = Some(workload(2, WorkloadPhase::Exited { code: Some(1) }));
        rig.controller.step().await;
        rig.controller.step().await;
        let replacement = rig.backend.state().reader.clone().unwrap();
        assert!(replacement.phase.is_alive());
        assert_eq!(count(&rig.log, "start_reader"), 3);
        assert!(
            !said(&rig.log)
                .iter()
                .any(|l| l.starts_with("report WorkloadLost")),
            "a reader's death is not reported: {:?}",
            said(&rig.log)
        );
    }

    #[tokio::test]
    async fn a_reader_of_an_older_generation_is_replaced_without_waiting() {
        let mut rig = Rig::new(desired(
            RunnerState::Stopped,
            DesiredAction::KeepPaused,
            true,
        ));
        rig.backend.state().reader = Some(workload(1, WorkloadPhase::Running));

        rig.controller.step().await;
        assert!(
            rig.backend.state().reader.is_none(),
            "its credential is stale"
        );
        rig.controller.step().await;

        let replacement = rig.backend.state().reader.clone().expect("a new reader");
        assert_eq!(replacement.launch_generation, 2);
    }

    fn spec_json() -> Value {
        serde_json::to_value(launch_spec()).unwrap()
    }

    #[tokio::test]
    async fn a_start_fetches_the_launch_spec_once_and_creates_the_workload_from_it() {
        let mut rig = Rig::new(desired(RunnerState::Queued, DesiredAction::Start, false));

        rig.controller.step().await;
        rig.link.set(desired(
            RunnerState::Provisioning,
            DesiredAction::Provision,
            false,
        ));
        rig.controller.step().await;

        assert_eq!(
            count(&rig.log, "fetch_launch_spec"),
            1,
            "{:?}",
            said(&rig.log)
        );
        assert_eq!(count(&rig.log, "provision"), 1);
        assert_eq!(rig.backend.state().launched_spec, Some(spec_json()));
        let accepted = position(&rig.log, "report StartAccepted").expect("accepted");
        assert!(accepted < position(&rig.log, "fetch_launch_spec").unwrap());
    }

    /// A spec that leaves the environment to the controller, served as the
    /// control plane serves it before the first start.
    fn controller_spec() -> TaskLaunchSpec {
        TaskLaunchSpec::for_controller(
            "wf",
            1,
            serde_json::json!({}),
            narsor_model::domain::TaskWorkspace::none(),
            narsor_model::domain::EnvironmentRequest::default(),
        )
    }

    /// A [`Rig`] whose control plane serves [`controller_spec`] for a task
    /// that is to be provisioned.
    fn controller_spec_rig() -> Rig {
        let spec = controller_spec();
        let mut command = desired(RunnerState::Provisioning, DesiredAction::Provision, false);
        command.launch_digest = spec.digest.clone();
        let rig = Rig::new(command);
        *rig.link.spec.lock().unwrap() = serde_json::to_value(&spec).unwrap();
        rig
    }

    #[tokio::test]
    async fn a_first_start_assembles_pins_and_launches_with_the_environment() {
        let mut rig = controller_spec_rig();

        rig.controller.step().await;

        let assembled = position(&rig.log, "assemble_environment").expect("assembled");
        let pinned = position(&rig.log, "report_environment").expect("pinned");
        let provisioned = position(&rig.log, "provision").expect("provisioned");
        assert!(
            assembled < pinned && pinned < provisioned,
            "{:?}",
            said(&rig.log)
        );
        let launched: TaskLaunchSpec =
            serde_json::from_value(rig.backend.state().launched_spec.clone().unwrap()).unwrap();
        let environment = launched.pinned_environment().expect("launched with it");
        assert!(environment.identity_is_valid());
        assert!(launched
            .check_pinned_digest(&controller_spec().digest)
            .is_ok());
    }

    /// The backend's image capability goes with the first heartbeat of a
    /// new lease, and the server's one answer reaches the backend's assembly:
    /// the backend itself makes no control-plane call.
    #[tokio::test]
    async fn the_capability_is_reported_and_the_active_runtime_reaches_assembly() {
        let mut rig = controller_spec_rig();
        let image = format!("r.example/t@sha256:{}", "a".repeat(64));
        let active = ActiveRuntime {
            profile: Some("version: 2".into()),
            image: Some(published(&image)),
            ..ActiveRuntime::default()
        };
        *rig.link.active.lock().unwrap() = active.clone();

        rig.controller.step().await;
        rig.controller.step().await;

        let heartbeats = rig.link.heartbeats.lock().unwrap().clone();
        assert_eq!(
            heartbeats
                .first()
                .and_then(|report| report.image_capability.clone()),
            Some(stub_capability())
        );
        assert_eq!(rig.backend.state().assembled_with, vec![active]);
        assert!(
            heartbeats
                .iter()
                .all(|report| report.docker_answers.is_none()),
            "a backend that runs no Docker reports nothing of it (R11)"
        );
    }

    fn published(image: &str) -> PublishedTaskImage {
        serde_json::from_value(serde_json::json!({
            "generation": 3,
            "published_at": Utc::now(),
            "record": {
                "version": 1,
                "image": {"kind": "registry", "reference": image},
                "user": "1000:1000",
                "base": {"reference": "debian:trixie-slim"},
                "definition_hash": "b".repeat(64),
            },
        }))
        .unwrap()
    }

    fn version(number: u64) -> Option<CatalogueVersionId> {
        Some(CatalogueVersionId {
            number,
            manifest_digest: format!("sha256:{number}"),
        })
    }

    impl Rig {
        /// Makes the control plane serve `script` as the `start` script of
        /// `component`.
        fn serves(&self, component: &str, script: &[u8]) -> ComponentStartManifest {
            let manifest = manifest_of(component, script);
            let sha256 = manifest.script.clone().unwrap();
            let mut files = self.link.component_files.lock().unwrap();
            files.insert(sha256, script.to_vec());
            manifest
        }

        /// The active version `number` starts the runner with `start`.
        fn activates(&self, number: u64, start: Vec<ComponentStartManifest>) -> ActiveRuntime {
            let active = ActiveRuntime {
                version: version(number),
                start: BTreeMap::from([(RuntimeKind::Runner, start)]),
                ..ActiveRuntime::default()
            };
            *self.link.active.lock().unwrap() = active.clone();
            active
        }
    }

    fn manifest_of(component: &str, script: &[u8]) -> ComponentStartManifest {
        narsor_catalog::worker_definition::start_manifest(
            &narsor_model::domain::runtime_catalog::ComponentStart {
                component: component.into(),
                script: Some(String::from_utf8(script.to_vec()).unwrap()),
                files: Vec::new(),
            },
        )
    }

    /// A [`Rig`] with a task to provision whose environment was pinned with
    /// the component glab.
    fn pinned_rig() -> Rig {
        let mut environment = ResolvedEnvironment::harness_only("claude-code");
        environment.image_components = vec![narsor_model::domain::PinnedImageComponent {
            name: "glab".into(),
            version: None,
        }];
        let rig = controller_spec_rig();
        let pinned = controller_spec().with_environment(environment.sealed());
        *rig.link.spec.lock().unwrap() = serde_json::to_value(&pinned).unwrap();
        rig
    }

    /// KTD8, KTD11: every start asks for the current components, only those
    /// in the task's image count, and a file that an activation removed
    /// meanwhile makes the controller ask again.
    #[tokio::test]
    async fn a_task_with_a_pinned_environment_starts_with_the_components_of_the_active_version() {
        let mut rig = pinned_rig();
        let served = rig.link.spec.lock().unwrap().clone();
        let removed = rig.activates(6, vec![manifest_of("glab", b"echo old")]);
        rig.link.earlier_answers.lock().unwrap().push_back(removed);
        let start = vec![
            rig.serves("not-in-the-image", b"exit 1"),
            rig.serves("glab", b"echo new"),
        ];
        rig.activates(7, start);

        rig.controller.step().await;

        let state = rig.backend.state();
        let launched = state.launched_start.as_ref().expect("launched");
        assert_eq!(launched.version, version(7));
        let scripts: Vec<_> = launched.components.iter().map(|c| c.script()).collect();
        assert_eq!(scripts, [Some(b"echo new".as_slice())]);
        assert_eq!(
            state.launched_spec.as_ref(),
            Some(&served),
            "the components are not part of the spec"
        );
        assert_eq!(count(&rig.log, "report_environment"), 0);
    }

    /// A `start` script can need a tool that only the current image has: the
    /// runner is told when the image of the task is another one than the
    /// current image of the task's own runtime (`c`, not the owner's `b`),
    /// until a refresh pins the current one.
    #[tokio::test]
    async fn a_task_is_told_that_its_image_is_older_than_the_scripts_until_its_refresh() {
        let image = |digit: &str| format!("r.example/t@sha256:{}", digit.repeat(64));
        // A new tag on the digest the task already pins is no change.
        let retagged =
            |digit: &str| format!("r.example/t:team-runner-x@sha256:{}", digit.repeat(64));
        for (pinned, retag, outdated) in [
            ("a", false, true),
            ("b", false, true),
            ("c", false, false),
            ("c", true, false),
        ] {
            let mut rig = pinned_rig();
            let mut spec: TaskLaunchSpec =
                serde_json::from_value(rig.link.spec.lock().unwrap().clone()).unwrap();
            let mut environment = spec.pinned_environment().unwrap().clone();
            let reference = TaskImageReference::Registry {
                reference: image(pinned),
            };
            environment.base_image = Some(published_image(&reference).unwrap());
            spec.environment = Some(environment.sealed());
            *rig.link.spec.lock().unwrap() = serde_json::to_value(&spec).unwrap();
            let glab = rig.serves("glab", b"glab --new-option");
            let mut active = rig.activates(2, vec![glab]);
            active.image = Some(published(&image("b")));
            *rig.link.active.lock().unwrap() = active.clone();
            let of_task = if retag { retagged("c") } else { image("c") };
            active.image = Some(published(&of_task));
            active.runtime = Some("team".into());
            let task_id = rig.link.commands.lock().unwrap()[0].task_id.clone();
            rig.link
                .task_answers
                .lock()
                .unwrap()
                .insert(task_id, active);

            rig.controller.step().await;

            let state = rig.backend.state();
            let start = state.launched_start.as_ref().expect("launched");
            assert_eq!(
                start.image_outdated, outdated,
                "image {pinned}, retagged {retag}"
            );
        }
    }

    #[tokio::test]
    async fn a_component_file_with_a_wrong_hash_stops_the_start() {
        let mut rig = pinned_rig();
        let manifest = rig.serves("glab", b"echo approved");
        let sha256 = manifest.script.clone().unwrap();
        rig.activates(1, vec![manifest]);
        let mut files = rig.link.component_files.lock().unwrap();
        files.insert(sha256, b"echo changed".to_vec());
        drop(files);

        rig.controller.step().await;

        assert_eq!(count(&rig.log, "provision"), 0);
        assert_eq!(
            count(&rig.log, "report WorkloadLost { state_known: true }"),
            1
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_activation_and_the_passing_of_time_update_the_copies_of_components() {
        let mut rig = Rig::new(desired(RunnerState::Stopped, DesiredAction::Hold, false));
        let glab = rig.serves("glab", b"echo");
        let mut active = rig.activates(1, vec![glab]);
        // A set runtime's components are kept as well.
        let rust = rig.serves("rust", b"echo");
        let of_set = BTreeMap::from([(RuntimeKind::Runner, vec![rust])]);
        active.set_start = BTreeMap::from([("team".to_string(), of_set)]);
        *rig.link.active.lock().unwrap() = active;
        rig.steps_for(Duration::from_secs(30)).await;
        assert_eq!(rig.backend.state().kept_copies, [["glab", "rust"]]);

        rig.activates(2, Vec::new());
        rig.steps_for(Duration::from_secs(30)).await;
        let kept = rig.backend.state().kept_copies.clone();
        assert_eq!(kept, [vec!["glab".to_string(), "rust".into()], Vec::new()]);

        // A copy that was still used then can go later.
        rig.steps_for(COPIES_INTERVAL).await;
        assert_eq!(rig.backend.state().kept_copies.len(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn no_image_is_removed_before_all_images_that_are_needed_are_known() {
        let mut rig = Rig::new(desired(RunnerState::Stopped, DesiredAction::Hold, false));
        let instance = InstanceId::generate();
        let kept = |image: &str| KeptImages {
            instance: instance.clone(),
            images: [image.to_string()].into(),
        };
        let mut unsent = BTreeMap::from([(InstanceId::generate(), BTreeSet::new())]);

        // The server does not know its images, then this computer does not
        // know the unsent ones of the instance.
        for (number, answer) in [(1, None), (2, Some(kept("approved")))] {
            let mut active = rig.activates(number, Vec::new());
            active.kept_images = answer;
            *rig.link.active.lock().unwrap() = active;
            rig.backend.state().unsent_images = unsent.clone();
            rig.steps_for(COPIES_INTERVAL).await;
            assert_eq!(rig.backend.state().collected, []);
        }

        unsent.insert(instance.clone(), kept("unsent").images);
        rig.backend.state().unsent_images = unsent;
        rig.steps_for(COPIES_INTERVAL).await;
        let mut both = kept("approved");
        both.images.insert("unsent".to_string());
        assert_eq!(rig.backend.state().collected, [both]);
    }

    #[tokio::test(start_paused = true)]
    async fn old_images_are_looked_at_for_each_new_version_and_then_once_an_hour() {
        let mut rig = Rig::new(desired(RunnerState::Stopped, DesiredAction::Hold, false));
        let instance = InstanceId::generate();
        rig.backend.state().unsent_images = [(instance.clone(), BTreeSet::new())].into();
        let activate = |rig: &mut Rig, number| {
            let mut active = rig.activates(number, Vec::new());
            active.kept_images = Some(KeptImages {
                instance: instance.clone(),
                images: BTreeSet::new(),
            });
            *rig.link.active.lock().unwrap() = active;
        };
        let looks = |rig: &Rig| rig.backend.state().collected.len();

        activate(&mut rig, 1);
        rig.steps_for(IMAGES_INTERVAL / 2).await;
        assert_eq!(looks(&rig), 1);
        activate(&mut rig, 2);
        rig.steps_for(IMAGES_INTERVAL / 2).await;
        assert_eq!(looks(&rig), 2);
        rig.steps_for(IMAGES_INTERVAL).await;
        assert_eq!(looks(&rig), 3);
    }

    /// Running filters see a new allowlist within the heartbeat interval
    /// and a kubelet refresh; the list itself is read only when a heartbeat
    /// names a revision that was not written yet. A failed write is tried
    /// again at the next heartbeat.
    #[tokio::test(start_paused = true)]
    async fn the_controller_fetches_the_allowlist_only_when_its_revision_changes() {
        let mut rig = Rig::new(desired(RunnerState::Stopped, DesiredAction::Hold, false));
        let serve = |rig: &Rig, revision: &str| {
            *rig.link.task_egress.lock().unwrap() = Some(ControllerTaskEgress {
                entries: Vec::new(),
                revision: revision.into(),
            });
        };
        let reads = |rig: &Rig| *rig.link.task_egress_reads.lock().unwrap();
        let kept = |rig: &Rig| -> Vec<String> {
            let state = rig.backend.state();
            state
                .kept_task_egress
                .iter()
                .map(|(revision, _)| revision.clone())
                .collect()
        };
        serve(&rig, "r1");
        rig.backend.state().failing_task_egress_writes = 1;

        rig.steps_for(Duration::from_secs(60)).await;
        assert_eq!((reads(&rig), kept(&rig)), (2, vec!["r1".to_string()]));

        serve(&rig, "r2");
        rig.steps_for(Duration::from_secs(60)).await;
        assert_eq!(reads(&rig), 3);
        assert_eq!(kept(&rig), ["r1", "r2"]);
        let url = rig.backend.state().kept_task_egress[1].1.clone();
        assert_eq!(url, "http://cp.test");
    }

    #[tokio::test]
    async fn a_flagged_commands_response_makes_the_controller_claim_and_answer_each_request() {
        let mut rig = Rig::new(desired(RunnerState::Stopped, DesiredAction::Hold, false));
        let set = SecretOp::Set {
            runtime: SecretRuntime::Runner,
            name: "gh".into(),
            value: SecretValue::new("MARKER-1f2e"),
        };
        *rig.link.secret_requests.lock().unwrap() = vec![
            SecretRequest {
                id: "secret-1".into(),
                op: set.clone(),
            },
            SecretRequest {
                id: "secret-2".into(),
                op: SecretOp::List,
            },
        ];

        rig.controller.step().await;

        assert_eq!(rig.backend.state().secret_ops, vec![set, SecretOp::List]);
        let results = rig.link.secret_results.lock().unwrap().clone();
        assert_eq!(
            results,
            vec![
                (
                    "secret-1".to_string(),
                    SecretOutcome::Stored {
                        store: "stub gh".into()
                    }
                ),
                (
                    "secret-2".to_string(),
                    SecretOutcome::Listed {
                        runner: SecretListing::default(),
                        automation: None
                    }
                ),
            ]
        );
        rig.controller.step().await;
        assert_eq!(
            *rig.link.secret_claims.lock().unwrap(),
            1,
            "no flag, no claim"
        );
    }

    #[tokio::test]
    async fn a_controller_in_standby_does_not_claim_secret_requests() {
        let mut rig = Rig::new(desired(RunnerState::Stopped, DesiredAction::Hold, false));
        *rig.link.held_elsewhere.lock().unwrap() = true;
        *rig.link.secret_requests.lock().unwrap() = vec![SecretRequest {
            id: "secret-1".into(),
            op: SecretOp::List,
        }];

        rig.controller.step().await;

        assert_eq!(*rig.link.secret_claims.lock().unwrap(), 0);
        assert!(rig.backend.state().secret_ops.is_empty());
    }

    /// R6, R7: a change of whether the backend's Docker answers is sent at
    /// the next step, without waiting for the heartbeat interval.
    #[tokio::test]
    async fn a_change_of_dockers_answer_is_reported_before_the_heartbeat_interval() {
        let mut rig = Rig::with_config(
            desired(RunnerState::Stopped, DesiredAction::KeepPaused, false),
            |config| config.heartbeat_interval = Duration::from_secs(3600),
        );
        rig.backend.state().docker_answers = Some(false);
        rig.controller.step().await;
        rig.controller.step().await;

        rig.backend.state().docker_answers = Some(true);
        rig.controller.step().await;

        let sent: Vec<Option<bool>> = rig
            .link
            .heartbeats
            .lock()
            .unwrap()
            .iter()
            .map(|report| report.docker_answers)
            .collect();
        assert_eq!(sent, vec![Some(false), Some(true)]);
    }

    /// The server admits tasks when it grants the lease: a controller that
    /// starts while its Docker does not answer reports that first, so no
    /// task is admitted on what an earlier run of it reported.
    #[tokio::test]
    async fn the_report_reaches_the_server_before_the_lease_is_acquired() {
        let mut rig = Rig::with_config(
            desired(RunnerState::Stopped, DesiredAction::KeepPaused, false),
            |config| config.heartbeat_interval = Duration::from_secs(3600),
        );
        rig.backend.state().docker_answers = Some(false);

        rig.controller.step().await;
        rig.controller.step().await;

        assert_eq!(*rig.link.heartbeats_at_acquire.lock().unwrap(), vec![1]);
        let sent: Vec<Option<bool>> = rig
            .link
            .heartbeats
            .lock()
            .unwrap()
            .iter()
            .map(|report| report.docker_answers)
            .collect();
        assert_eq!(sent, vec![Some(false)], "the same report is not sent twice");
    }

    /// A reader of a task whose environment is not pinned (a refresh is
    /// pending) gets one for itself only: nothing is reported, so the
    /// refresh stays for the next start, which assembles and pins anew.
    #[tokio::test]
    async fn a_reader_assembles_for_itself_and_leaves_the_pinning_to_the_next_start() {
        let mut rig = controller_spec_rig();
        rig.link.set(DesiredCommand {
            launch_digest: controller_spec().digest,
            ..desired(RunnerState::Stopped, DesiredAction::KeepPaused, true)
        });

        rig.controller.step().await;

        assert_eq!(count(&rig.log, "start_reader"), 1, "{:?}", said(&rig.log));
        assert_eq!(count(&rig.log, "report_environment"), 0);
        let read: TaskLaunchSpec =
            serde_json::from_value(rig.backend.state().launched_spec.clone().unwrap()).unwrap();
        assert!(read.pinned_environment().is_some(), "the reader has one");

        rig.link.set(DesiredCommand {
            launch_digest: controller_spec().digest,
            ..desired(RunnerState::Provisioning, DesiredAction::Provision, false)
        });
        rig.controller.step().await;
        rig.controller.step().await;

        assert_eq!(
            count(&rig.log, "report_environment"),
            1,
            "{:?}",
            said(&rig.log)
        );
        assert_eq!(count(&rig.log, "provision"), 1);
    }

    /// Covers AE5 at the loop: a launch the backend makes wait issues no
    /// runner credential, assembles and creates nothing and does not lose
    /// the task; its status names what it waits for. Once the backend lets
    /// it go on, the next try launches. A backend that finds the same at
    /// creation is waited on the same way.
    #[tokio::test]
    async fn a_waiting_launch_issues_nothing_loses_nothing_and_launches_once_let_go() {
        let mut rig = controller_spec_rig();
        rig.controller.config.launch_retry_interval = Duration::ZERO;
        let detail = "recording the SSH host key of git.example.com; the launch is tried again";
        rig.backend.state().pre_launch = Some(PreLaunch::Wait {
            detail: detail.into(),
        });

        assert_eq!(rig.controller.step().await, StepOutcome::Waiting);
        assert_eq!(rig.controller.step().await, StepOutcome::Waiting);

        for nothing in [
            "issue_runner_credential",
            "assemble_environment",
            "report_environment",
            "provision",
            "report WorkloadLost { state_known: true }",
        ] {
            assert_eq!(
                count(&rig.log, nothing),
                0,
                "{nothing}: {:?}",
                said(&rig.log)
            );
        }
        assert_eq!(count(&rig.log, "pre_launch"), 2, "asked again on every try");
        assert_eq!(
            count(&rig.log, &format!("detail {detail}")),
            1,
            "an unchanged status is reported once"
        );

        rig.backend.state().pre_launch = None;
        rig.backend.state().provision_error = Some(BackendError::waiting(detail));
        assert_eq!(rig.controller.step().await, StepOutcome::Waiting);
        assert_eq!(
            count(&rig.log, "report WorkloadLost { state_known: true }"),
            0
        );

        rig.controller.step().await;
        assert!(rig.backend.state().work.is_some(), "{:?}", said(&rig.log));
    }

    #[tokio::test]
    async fn a_launch_the_backend_refuses_before_it_stops_the_task_and_issues_nothing() {
        let mut rig = controller_spec_rig();
        rig.backend.state().pre_launch = Some(PreLaunch::Refuse {
            reason: "the controller has no ssh-keyscan".into(),
        });

        rig.controller.step().await;

        assert_eq!(count(&rig.log, "issue_runner_credential"), 0);
        assert_eq!(count(&rig.log, "provision"), 0);
        assert!(said(&rig.log).contains(&"report WorkloadLost { state_known: true }".to_string()));
    }

    /// #308: the cause of a failed provisioning reaches the control plane
    /// with the backend's message: from a refused launch, from a workload
    /// that waits to start, and from one that gave up before it was ready.
    #[tokio::test]
    async fn a_failed_provisioning_reports_its_cause_with_the_backends_message() {
        let mut rig = controller_spec_rig();
        rig.backend.state().provision_error = Some(BackendError::rejected_with(
            ProvisioningFailureCause::QuotaExceeded,
            "exceeded quota: narsor-quota",
        ));
        rig.controller.step().await;
        let said_now = said(&rig.log);
        assert!(said_now.contains(&"report WorkloadLost { state_known: true }".to_string()));
        assert!(
            said_now.contains(&"cause QuotaExceeded".to_string()),
            "{said_now:?}"
        );

        let problem = || {
            Some(crate::backend::StartProblem {
                cause: ProvisioningFailureCause::ImageUnavailable,
                message: "ImagePullBackOff: back-off pulling image".into(),
            })
        };
        let cases = [
            (
                WorkloadPhase::Starting,
                "report Status",
                "detail waiting for the runner: ",
            ),
            (
                WorkloadPhase::Exited { code: None },
                "report WorkloadLost { state_known: true }",
                "detail the runner's workload could not start: ",
            ),
        ];
        for (phase, report, detail) in cases {
            let mut rig = Rig::new(desired(
                RunnerState::Provisioning,
                DesiredAction::Provision,
                false,
            ));
            rig.backend.state().work = Some(WorkloadState {
                problem: problem(),
                ..workload(2, phase)
            });
            rig.controller.step().await;
            let said_now = said(&rig.log);
            assert!(said_now.contains(&report.to_string()), "{said_now:?}");
            assert!(
                said_now.contains(&format!("{detail}ImagePullBackOff: back-off pulling image")),
                "{said_now:?}"
            );
            assert!(
                said_now.contains(&"cause ImageUnavailable".to_string()),
                "{said_now:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_environment_problem_stops_the_task_and_creates_nothing() {
        let mut rig = controller_spec_rig();
        rig.backend.state().assembly_problem = Some("profile 'ops' is not defined".into());

        rig.controller.step().await;

        assert_eq!(count(&rig.log, "report_environment"), 0);
        assert_eq!(count(&rig.log, "issue_runner_credential"), 0);
        assert_eq!(count(&rig.log, "provision"), 0);
        assert!(said(&rig.log).contains(&"report WorkloadLost { state_known: true }".to_string()));
        assert!(said(&rig.log)
            .contains(&"detail environment problem: profile 'ops' is not defined".to_string()));
    }

    /// Covers R13 and R14: a task whose spec is of the stored-only version
    /// still gets a reader, but a start or resume of it creates nothing and
    /// stops the task with the reason, even with the spec the reader kept.
    #[tokio::test]
    async fn a_stored_only_spec_gets_a_reader_but_is_never_run() {
        let mut spec = launch_spec();
        spec.version = narsor_protocol::launch::STORED_ONLY_LAUNCH_SPEC_VERSION;
        spec.digest = spec.compute_digest();
        let command = |runner_state, action, reader_needed| DesiredCommand {
            launch_digest: spec.digest.clone(),
            ..desired(runner_state, action, reader_needed)
        };
        let mut rig = Rig::new(command(
            RunnerState::Stopped,
            DesiredAction::KeepPaused,
            true,
        ));
        *rig.link.spec.lock().unwrap() = serde_json::to_value(&spec).unwrap();

        rig.controller.step().await;

        assert_eq!(count(&rig.log, "start_reader"), 1, "{:?}", said(&rig.log));

        rig.link.set(command(
            RunnerState::Provisioning,
            DesiredAction::Provision,
            false,
        ));
        rig.controller.step().await;
        rig.controller.step().await;

        let said = said(&rig.log);
        assert_eq!(count(&rig.log, "issue_runner_credential"), 0, "{said:?}");
        assert_eq!(count(&rig.log, "provision"), 0, "{said:?}");
        assert_eq!(count(&rig.log, "resume"), 0, "{said:?}");
        assert!(said.contains(&"report WorkloadLost { state_known: true }".to_string()));
        assert!(
            said.iter().any(|line| line.starts_with("detail ")
                && line.contains("archive the task and create it again")),
            "{said:?}"
        );
    }

    #[tokio::test]
    async fn a_running_task_is_not_fetched() {
        let mut rig = Rig::new(desired(RunnerState::Running, DesiredAction::Run, false));
        rig.backend.state().work = Some(workload(2, WorkloadPhase::Running));

        rig.controller.step().await;
        rig.controller.step().await;

        assert_eq!(
            count(&rig.log, "fetch_launch_spec"),
            0,
            "{:?}",
            said(&rig.log)
        );
    }

    #[tokio::test]
    async fn a_failed_fetch_creates_nothing_and_the_next_step_tries_again() {
        let failures = [
            ClientError::Refused {
                code: "stale_generation".into(),
                message: "task 'task-1' is at generation 3, not 2".into(),
            },
            ClientError::Unavailable("connection reset".into()),
        ];
        for failure in failures {
            let name = failure.to_string();
            let mut rig = Rig::new(desired(RunnerState::Queued, DesiredAction::Start, false));
            rig.link.fetch_failures.lock().unwrap().push_back(failure);

            rig.controller.step().await;
            assert_eq!(count(&rig.log, "provision"), 0, "{name}");
            assert_eq!(count(&rig.log, "issue_runner_credential"), 0, "{name}");

            rig.link.set(desired(
                RunnerState::Provisioning,
                DesiredAction::Provision,
                false,
            ));
            rig.controller.step().await;
            assert_eq!(count(&rig.log, "fetch_launch_spec"), 2, "{name}");
            assert_eq!(count(&rig.log, "provision"), 1, "{name}");
            assert_eq!(count(&rig.log, "report StartAccepted"), 1, "{name}");
        }
    }

    #[tokio::test]
    async fn a_spec_whose_content_is_not_the_commands_creates_nothing() {
        let mut rig = Rig::new(desired(
            RunnerState::Provisioning,
            DesiredAction::Provision,
            false,
        ));
        // The spec's own digest field still claims the command's digest.
        let mut tampered = spec_json();
        tampered["inputs"] = serde_json::json!({ "feature": "tampered" });
        *rig.link.spec.lock().unwrap() = tampered;

        rig.controller.step().await;

        assert_eq!(count(&rig.log, "fetch_launch_spec"), 1);
        assert_eq!(count(&rig.log, "issue_runner_credential"), 0);
        assert_eq!(count(&rig.log, "provision"), 0);
    }

    #[tokio::test]
    async fn a_spec_the_backend_asks_for_is_fetched_once_at_the_next_observation() {
        let mut rig = Rig::new(desired(
            RunnerState::Provisioning,
            DesiredAction::Provision,
            false,
        ));
        let task = TaskId::parse("task-1").unwrap();
        rig.backend.state().work = Some(workload(2, WorkloadPhase::Starting));
        // A backend restarted with its image still building lost the spec.
        assert_eq!(rig.backend.specs.get_or_request(&task, 2), None);

        rig.controller.step().await;
        rig.controller.step().await;

        assert_eq!(count(&rig.log, "fetch_launch_spec"), 1);
        assert_eq!(rig.backend.specs.get(&task, 2), Some(spec_json()));
        assert_eq!(count(&rig.log, "provision"), 0);
    }

    /// A backend about to start its runner long after creation (an image
    /// build) asks for a fresh credential: the controller issues one for
    /// that incarnation at its next observation and hands it over once.
    #[tokio::test]
    async fn a_credential_the_backend_asks_for_is_issued_for_its_incarnation() {
        let mut rig = Rig::new(desired(
            RunnerState::Provisioning,
            DesiredAction::Provision,
            false,
        ));
        let task = TaskId::parse("task-1").unwrap();
        rig.backend.state().work = Some(workload(2, WorkloadPhase::Starting));
        let specs = &rig.backend.specs;
        assert!(specs
            .take_credential_or_request(&task, 2, "task-1-g2")
            .is_none());

        rig.controller.step().await;

        assert_eq!(count(&rig.log, "issue_runner_credential"), 1);
        assert_eq!(count(&rig.log, "provision"), 0);
        assert!(specs.credential_request(&task, 2).is_none());
        assert!(specs
            .take_credential_or_request(&task, 2, "task-1-g2")
            .is_some());
    }

    fn stopped(task: &str) -> DesiredCommand {
        DesiredCommand {
            task_id: TaskId::parse(task).unwrap(),
            resource_key: task.into(),
            ..desired(RunnerState::Stopped, DesiredAction::KeepPaused, false)
        }
    }

    fn progress(safe_point_acknowledged: bool) -> Option<RunnerProgress> {
        Some(RunnerProgress {
            incarnation: "inc".into(),
            launch_generation: 2,
            safe_point_acknowledged,
        })
    }

    /// KTD2: once the desired state is cached, an idle backend's reads carry
    /// no command — the step after a long-poll reads nothing at all — and
    /// every cached task is still observed at every step.
    #[tokio::test]
    async fn an_idle_step_transfers_no_commands_and_still_observes_every_task() {
        let mut rig = Rig::new(stopped("task-1"));
        rig.desire(vec![
            stopped("task-1"),
            stopped("task-2"),
            stopped("task-3"),
        ]);

        rig.controller.step().await;
        rig.controller.pause(StepOutcome::Idle).await;
        rig.controller.step().await;
        rig.controller.step().await;

        assert_eq!(
            rig.link.reads(),
            [(true, 3), (false, 0), (false, 0)],
            "a full read, the long-poll, no read after it, then an empty one"
        );
        assert_eq!(rig.observed(), 9, "three tasks, three steps");
    }

    /// R3: what changes with no new generation — runner progress, a safe
    /// point, a reader lease, an admission — reaches the cached command and
    /// the controller acts on it.
    #[tokio::test]
    async fn a_change_without_a_new_generation_is_acted_on() {
        let running = Some(workload(2, WorkloadPhase::Running));
        let cases = [
            (
                "runner ready",
                running.clone(),
                Some(desired(
                    RunnerState::Provisioning,
                    DesiredAction::Provision,
                    false,
                )),
                DesiredCommand {
                    runner: progress(false),
                    ..desired(RunnerState::Provisioning, DesiredAction::Provision, false)
                },
                "report RunnerReady",
            ),
            (
                "safe point acknowledged",
                running.clone(),
                Some(DesiredCommand {
                    runner: progress(false),
                    ..desired(
                        RunnerState::PauseRequested,
                        DesiredAction::PauseAtSafePoint,
                        false,
                    )
                }),
                DesiredCommand {
                    runner: progress(true),
                    ..desired(
                        RunnerState::PauseRequested,
                        DesiredAction::PauseAtSafePoint,
                        false,
                    )
                },
                "report PausedAtSafePoint",
            ),
            (
                "reader lease started",
                None,
                Some(desired(
                    RunnerState::Stopped,
                    DesiredAction::KeepPaused,
                    false,
                )),
                desired(RunnerState::Stopped, DesiredAction::KeepPaused, true),
                "start_reader",
            ),
            (
                "reader lease expired",
                None,
                Some(desired(
                    RunnerState::Stopped,
                    DesiredAction::KeepPaused,
                    true,
                )),
                desired(RunnerState::Stopped, DesiredAction::KeepPaused, false),
                "stop_reader",
            ),
            (
                "queued task admitted",
                None,
                None,
                desired(RunnerState::Queued, DesiredAction::Start, false),
                "report StartAccepted",
            ),
        ];
        for (name, work, before, after, acted) in cases {
            let mut rig = Rig::new(after.clone());
            rig.desire(before.into_iter().collect());
            rig.backend.state().work = work;

            rig.controller.step().await;
            rig.controller.step().await;
            assert_eq!(count(&rig.log, acted), 0, "{name}: {:?}", said(&rig.log));
            rig.link.set(after);
            rig.controller.step().await;

            assert_eq!(count(&rig.log, acted), 1, "{name}: {:?}", said(&rig.log));
            let reads = rig.link.reads();
            assert!(
                reads[1..].iter().all(|(full, _)| !full),
                "{name}: incremental reads only: {reads:?}"
            );
        }
    }

    /// A task that left the desired state is forgotten: it is no longer
    /// observed, and nothing is said about it again.
    #[tokio::test]
    async fn a_forgotten_task_leaves_the_cache() {
        let mut rig = Rig::new(stopped("task-1"));
        rig.desire(vec![stopped("task-1"), stopped("task-2")]);
        rig.controller.step().await;

        rig.desire(vec![stopped("task-1")]);
        rig.controller.step().await;
        let after_forget = rig.observed();
        rig.controller.step().await;

        assert_eq!(rig.link.reads(), [(true, 2), (false, 1), (false, 0)]);
        assert_eq!(after_forget, 2 + 1, "the forgotten task is not observed");
        assert_eq!(rig.observed(), 2 + 1 + 1);
    }

    /// KTD2: a lease epoch other than the cache's makes the next read full.
    #[tokio::test]
    async fn a_new_lease_epoch_reads_the_whole_desired_state() {
        let mut rig = Rig::new(stopped("task-1"));
        rig.controller.step().await;
        rig.controller.step().await;

        // Another controller held the lease meanwhile; this one reacquires.
        *rig.link.epoch.lock().unwrap() = 2;
        assert_eq!(rig.controller.step().await, StepOutcome::Standby);
        rig.controller.step().await;

        assert_eq!(
            rig.link.reads(),
            [(true, 1), (false, 0), (false, 0), (true, 1)]
        );
        assert_eq!(
            rig.controller.status(),
            ControllerStatus::Active { epoch: 2 }
        );
    }

    /// The periodic full read prunes a task whose departure an incremental
    /// read never said (a control plane that lost what it delivered).
    #[tokio::test]
    async fn the_full_read_interval_prunes_what_incremental_reads_missed() {
        let interval = Duration::from_millis(50);
        let mut rig = Rig::with_config(stopped("task-1"), |config| {
            config.full_read_interval = interval;
        });
        rig.desire(vec![stopped("task-1"), stopped("task-2")]);
        rig.controller.step().await;

        rig.desire(vec![stopped("task-1")]);
        rig.link
            .delivered
            .lock()
            .unwrap()
            .1
            .remove(&TaskId::parse("task-2").unwrap());
        rig.controller.step().await;
        assert_eq!(rig.observed(), 2 + 2, "still cached");
        tokio::time::sleep(interval).await;
        rig.controller.step().await;

        assert_eq!(rig.link.reads(), [(true, 2), (false, 0), (true, 1)]);
        assert_eq!(rig.observed(), 2 + 2 + 1, "pruned by the full read");
    }

    #[test]
    fn a_refusal_is_said_loudly_once_per_task_until_accepted() {
        let mut said = OncePerTask::default();
        let task = TaskId::parse("task-1").unwrap();
        let other = TaskId::parse("task-2").unwrap();

        assert!(!said.seen(&task));
        assert!(said.first(&task), "the first refusal warns");
        assert!(said.seen(&task));
        assert!(!said.first(&task), "a repeated one does not");
        assert!(said.first(&other), "another task warns on its own");

        said.forget(&task);
        assert!(said.first(&task), "after an accepted report it warns again");
        said.clear();
        assert!(!said.seen(&other));
    }
}
