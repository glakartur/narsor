//! The protocol's server-side handling, independent of HTTP.
//!
//! [`ProtocolService`] is the one door owners, controllers and runners go
//! through to the [`ControlPlane`]: it scopes every request to the caller
//! (an owner sees only its tasks, a controller the server's, a runner
//! only its own incarnation's), turns records into the normalized wire
//! views, and announces every accepted mutation on an in-process channel —
//! which is what wakes long-polls and live event streams.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use std::time::Duration as StdDuration;

use chrono::Duration;
use tokio::sync::{broadcast, watch};

mod automation_worker;
pub use automation_worker::{AutomationWorkerPolicy, WorkerPlacement, WorkerScope};
mod enrollment;
pub use enrollment::BootstrapOutcome;
mod lease;
mod observers;
mod operator;
mod reads;
mod runner_channel;
mod scheduling;
mod secrets;
pub use secrets::SecretRequestError;
mod sleep;
pub use sleep::{BusyReason, SleepVerdict};
mod task_egress;
pub use task_egress::EffectiveEgressAllowlist;
mod task_image;
pub use task_image::image_problems;
mod tasks;
#[cfg(test)]
mod test_launches;
#[cfg(test)]
mod tests;

use super::credentials::{
    ControllerAuthenticator, CredentialStore, ObserverWorkerKey, RunnerAuthenticator,
};
use super::error::{ProtocolError, ProtocolResult};
use super::wire::*;
use crate::automations::CatalogProblem;
use crate::catalogue::CatalogueSnapshot;
use crate::domain::TaskId;
use crate::environment::LaunchResolver;
use crate::materials::{MaterialLimits, MaterialStore};
use crate::observers::ObserverStore;
use crate::orchestration::{ControlPlane, OwnerRef, ResumePolicy};
use crate::persistence::read_stats::{self, IoStats};
use crate::persistence::{TaskEgressAttemptsStore, TaskEgressStore};
use reads::Relay;

/// Converts a configured period; one too large for the calendar counts as
/// the largest one.
fn chrono_duration(period: StdDuration) -> Duration {
    Duration::from_std(period).unwrap_or(Duration::MAX)
}

pub use observers::{
    retry_delay_secs, ClaimedObserverRun, ObserverPass, RunOutcome, RunReport,
    MAX_CONSECUTIVE_FAILURES, MAX_EFFECT_DATA_BYTES, MAX_RETRY_DELAY_SECS, MAX_STORED_LOG_BYTES,
    RUN_DEADLINE_MARGIN_SECS, SCRIPT_TIMEOUT_SECS,
};
pub use reads::ReaderLeasePass;
pub use scheduling::{AutoResumePass, SlotReleasePass, SlotReleaseTimings, UsageResumePass};
pub(crate) use tasks::archived_summary;
pub use tasks::{task_actions, task_panel, task_workspaces};

/// The owner every request authenticated by the local daemon token acts
/// as. Trusted loopback mode has exactly one owner; network mode uses the
/// verified OIDC `(issuer, subject)` instead
/// ([`crate::auth::OidcIdentity::owner_ref`]).
pub const LOCAL_OWNER: &str = "local";

/// Who the installation owner is right now: the owner of the tasks an
/// `always` queue creates (A4). `None` while a network installation is
/// unclaimed.
pub type InstallationOwner = Arc<dyn Fn() -> Option<OwnerRef> + Send + Sync>;

/// How many change notifications may queue for a slow listener before it
/// lags — a lagging listener rescans instead of losing anything.
const CHANGE_CHANNEL_CAPACITY: usize = 256;

/// Raw bytes a relayed conversation page holds when the owner asks for no
/// particular budget, and the most it may ask for. Smaller than the local
/// API's budget: every page crosses two network hops.
const DEFAULT_PAGE_BUDGET: u64 = 256 * 1024;
const MAX_PAGE_BUDGET: u64 = 1024 * 1024;

/// Events a relayed or stored read returns when the owner asks for no
/// particular number, and the most it may ask for.
const DEFAULT_EVENTS_LIMIT: u32 = 500;
const MAX_EVENTS_LIMIT: u32 = 2000;

/// Conversation page requests owners are waiting on (KTD4's relay).
type PageRelay = Relay<ConversationPageRequest, ConversationPage>;

/// Execution event requests owners are waiting on (U4), relayed the same way.
type EventsRelay = Relay<ExecutionEventsRequest, ExecutionEventsPage>;

/// Conductor-state requests owners are waiting on (U5), relayed the same way.
type ConductorRelay = Relay<ConductorReadRequest, crate::conductor::ConductorView>;

/// Execution-details requests owners are waiting on, relayed the same way.
type DetailsRelay = Relay<ExecutionDetailsRequest, ExecutionDetails>;

type StateRelay = Relay<ExecutionStateRequest, ExecutionState>;

/// How long an owner's secret request waits for the controller, unless the
/// configuration says otherwise. The owner client waits longer, so the owner
/// reads the server's answer rather than a client timeout.
pub const SECRET_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Timing policy of the protocol.
#[derive(Debug, Clone)]
pub struct ProtocolConfig {
    /// Lease validity when the controller does not ask for one.
    pub default_lease_ttl: Duration,
    /// Longest lease validity granted.
    pub max_lease_ttl: Duration,
    /// Validity of a runner credential, from issue or renewal.
    pub runner_credential_ttl: Duration,
    /// How long after its expiry a runner credential may still be renewed
    /// (and only renewed): longer than a host sleeps or the control plane
    /// is down, after which the runner could never be heard again.
    pub runner_renewal_grace: Duration,
    /// Enrollment code validity when the operator does not ask for one.
    pub default_enrollment_ttl: Duration,
    /// Longest enrollment code validity granted.
    pub max_enrollment_ttl: Duration,
    /// A runner not heard from for longer is shown stale.
    pub runner_stale_after: Duration,
    /// A controller without a heartbeat for longer is shown stale.
    pub controller_stale_after: Duration,
    /// Longest long-poll a controller or runner may ask for.
    pub max_long_poll: std::time::Duration,
    /// How long an owner waits for the live runner to upload a requested
    /// conversation page or events page before the relay gives up.
    pub conversation_page_timeout: std::time::Duration,
    /// How workload losses are counted for the automatic resume: the
    /// attempts' delays (their number is the limit) and the stability
    /// window. Installed on the service's control plane.
    pub resume: ResumePolicy,
    /// Whether the control plane frees the slot of a task whose work ended
    /// or waits for its owner (D62). On everywhere but in tests that hold a
    /// finished task's runner alive on purpose to look at it.
    pub slot_release: bool,
    /// How long a read of a stopped task waits for its read-only runner to
    /// connect before it answers "starting" and leaves the retry to the
    /// client (D63).
    pub reader_connect_wait: std::time::Duration,
    /// How long a runner waits before it retries after the control plane
    /// answered `503` (sent as `Retry-After`, in whole seconds).
    pub store_retry_after: std::time::Duration,
    /// How long the observer worker's claim waits for a due run before it
    /// answers "nothing" (U6). Below the worker's request timeout.
    pub observer_claim_wait: std::time::Duration,
    /// How long a runner request waits for each of its store steps (and the
    /// long-poll for each of its checks) before it answers `503`
    /// `slow_store`. Half of the runner's own request timeout. The work is
    /// not cancelled: it ends later and keeps its admission permit until
    /// then.
    pub runner_request_limit: std::time::Duration,
    /// Most runner requests in flight in the whole process. A request over
    /// the limit gets `503` `overloaded` at once.
    pub runner_max_in_flight: usize,
    /// Most runner requests in flight for one task. Keeps one stuck task
    /// from using the limit of the process.
    pub runner_max_in_flight_per_task: usize,
    /// When a slot is freed and when a task that waits for a usage limit is
    /// resumed: the server settings, read once at start.
    pub slot_release_timings: SlotReleaseTimings,
    /// How long an owner's secret request waits for the controller's
    /// outcome before it is dropped.
    pub secret_request_timeout: std::time::Duration,
}

impl Default for ProtocolConfig {
    fn default() -> Self {
        Self {
            default_lease_ttl: Duration::seconds(60),
            max_lease_ttl: Duration::minutes(10),
            runner_credential_ttl: Duration::minutes(15),
            runner_renewal_grace: Duration::hours(24),
            default_enrollment_ttl: Duration::minutes(15),
            max_enrollment_ttl: Duration::hours(24),
            runner_stale_after: Duration::seconds(90),
            controller_stale_after: Duration::seconds(90),
            max_long_poll: std::time::Duration::from_secs(30),
            conversation_page_timeout: std::time::Duration::from_secs(20),
            resume: ResumePolicy::default(),
            slot_release: true,
            reader_connect_wait: std::time::Duration::from_secs(2),
            store_retry_after: std::time::Duration::from_secs(5),
            observer_claim_wait: std::time::Duration::from_secs(25),
            runner_request_limit: std::time::Duration::from_secs(5),
            runner_max_in_flight: 128,
            runner_max_in_flight_per_task: 4,
            slot_release_timings: SlotReleaseTimings::default(),
            secret_request_timeout: SECRET_REQUEST_TIMEOUT,
        }
    }
}

/// Server-side protocol handling over one [`ControlPlane`].
pub struct ProtocolService {
    control: ControlPlane,
    credentials: CredentialStore,
    controller_auth: Arc<dyn ControllerAuthenticator>,
    runner_auth: Arc<dyn RunnerAuthenticator>,
    config: ProtocolConfig,
    changes: broadcast::Sender<TaskId>,
    launch: Arc<dyn LaunchResolver>,
    pages: Mutex<PageRelay>,
    event_reads: Mutex<EventsRelay>,
    conductor_reads: Mutex<ConductorRelay>,
    detail_reads: Mutex<DetailsRelay>,
    state_reads: Mutex<StateRelay>,
    materials: MaterialStore,
    observers: ObserverStore,
    /// Where the automation worker runs, as the configuration asks.
    automation_worker: AutomationWorkerPolicy,
    /// Held while the worker's credential changes hands and while a claim is
    /// checked and recorded.
    worker_gate: Mutex<automation_worker::WorkerGate>,
    /// What each worker of the controller said in its last claim, by its
    /// automation runtime, in memory only.
    worker_claims:
        Mutex<BTreeMap<narsor_protocol::controller::RuntimeKey, automation_worker::WorkerClaim>>,
    /// The digest of the observer worker's key, in memory only (D5).
    observer_worker_key: ObserverWorkerKey,
    /// The owner of the tasks the automations of `always` queues create.
    installation_owner: InstallationOwner,
    /// The catalogue problems of automations and queues the log reported
    /// last: a problem is logged once per change, not on every pass.
    logged_catalog_problems: Mutex<Vec<CatalogProblem>>,
    /// The queue entries removed since the last cleanup of their errors, as
    /// (queue, entry id), in memory only. A removal often holds a pair's
    /// lock and `entries.lock`, so it only notes the entry here; the public
    /// method that removed it deletes the errors once it holds no lock
    /// ([`ProtocolService::forget_left_entries`]).
    left_entries: Mutex<Vec<(String, String)>>,
    /// Wakes the observer worker's waiting claim when a run may have become
    /// due; `true` once the server releases waiting claims for good (its
    /// shutdown). See [`ProtocolService::claim_observer_run_waiting`].
    observer_claims: watch::Sender<bool>,
    harness_usages: scheduling::HarnessUsages,
    /// Most tasks processed at once; `None` for no limit.
    max_concurrent_tasks: Mutex<Option<u32>>,
    /// The desired state delivered to each controller, in memory only.
    deliveries: runner_channel::Deliveries,
    /// The runner requests in flight, for the admission limits.
    runner_admission: runner_channel::RunnerAdmission,
    /// The owner's task egress settings.
    task_egress: TaskEgressStore,
    /// The blocked attempts that the task egress filters reported.
    task_egress_attempts: TaskEgressAttemptsStore,
    /// The platform administrator made the task egress filter required.
    task_egress_required: bool,
    /// Counts the changes of what the effective task egress allowlist is
    /// made of: the owner's settings and the active catalogue version.
    task_egress_changes: watch::Sender<u64>,
    /// The owner's secret requests that wait for the controller, in memory
    /// only.
    secret_requests: secrets::SecretRequests,
    /// The directory of the automations' secrets, which the server writes
    /// itself on a local backend.
    automation_secrets: Option<narsor_shared::automation_secrets::AutomationSecretsDir>,
}

impl std::fmt::Debug for ProtocolService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProtocolService")
            .field("control", &self.control)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// The limit of tasks processed at once when nothing sets one.
pub const DEFAULT_MAX_CONCURRENT_TASKS: u32 = 1;

impl ProtocolService {
    /// A service with the default policy and file-backed bearer credentials.
    ///
    /// `launch` turns every create request into a backend and a sealed
    /// launch spec (U6); there is no default, because a control plane that
    /// accepted unresolved launches would pin tasks to nothing.
    pub fn new(control: ControlPlane, launch: Arc<dyn LaunchResolver>) -> Self {
        Self::with_config(control, launch, ProtocolConfig::default())
    }

    /// A service with an explicit policy.
    ///
    /// The config's [`ProtocolConfig::resume`] replaces the control plane's
    /// own resume policy, so the service and every report it accepts count
    /// losses alike.
    pub fn with_config(
        control: ControlPlane,
        launch: Arc<dyn LaunchResolver>,
        config: ProtocolConfig,
    ) -> Self {
        let control = control.with_resume_policy(config.resume.clone());
        let credentials = CredentialStore::new(control.clone());
        let (changes, _) = broadcast::channel(CHANGE_CHANNEL_CAPACITY);
        let materials = MaterialStore::new(control.store().paths(), MaterialLimits::default());
        let observers = ObserverStore::new(control.store().paths().clone());
        let task_egress = TaskEgressStore::new(control.store().paths());
        let task_egress_attempts = TaskEgressAttemptsStore::new(control.store().paths());
        Self {
            task_egress,
            task_egress_attempts,
            task_egress_required: false,
            task_egress_changes: watch::Sender::new(0),
            secret_requests: secrets::SecretRequests::default(),
            automation_secrets: None,
            materials,
            observers,
            automation_worker: AutomationWorkerPolicy::default(),
            worker_gate: Mutex::default(),
            worker_claims: Mutex::default(),
            observer_worker_key: ObserverWorkerKey::default(),
            installation_owner: Arc::new(|| Some(OwnerRef::new(LOCAL_OWNER))),
            logged_catalog_problems: Mutex::new(Vec::new()),
            left_entries: Mutex::new(Vec::new()),
            observer_claims: watch::Sender::new(false),
            controller_auth: Arc::new(credentials.clone()),
            runner_auth: Arc::new(credentials.clone()),
            control,
            credentials,
            changes,
            launch,
            pages: Mutex::new(PageRelay::default()),
            event_reads: Mutex::new(EventsRelay::default()),
            conductor_reads: Mutex::new(ConductorRelay::default()),
            detail_reads: Mutex::new(DetailsRelay::default()),
            state_reads: Mutex::new(StateRelay::default()),
            harness_usages: Mutex::default(),
            max_concurrent_tasks: Mutex::new(Some(DEFAULT_MAX_CONCURRENT_TASKS)),
            deliveries: runner_channel::Deliveries::default(),
            runner_admission: runner_channel::RunnerAdmission::new(
                config.runner_max_in_flight,
                config.runner_max_in_flight_per_task,
            ),
            config,
        }
    }

    /// Returns the service with a limit of tasks processed at once across
    /// all backends, `None` for no limit.
    pub fn with_max_concurrent_tasks(self, limit: Option<u32>) -> Self {
        *self.lock_max_concurrent_tasks() = limit;
        self
    }

    /// Returns the service with the task egress filter required by the
    /// platform administrator (`server.task_egress.required`): the owner
    /// cannot turn it off.
    pub fn with_task_egress_required(mut self, required: bool) -> Self {
        self.task_egress_required = required;
        self
    }

    /// Returns the service with another source of the installation owner
    /// than the trusted mode's [`LOCAL_OWNER`]: a network server's claimed
    /// owner, read at each use.
    pub fn with_installation_owner(mut self, owner: InstallationOwner) -> Self {
        self.installation_owner = owner;
        self
    }

    /// The catalogue for one operation that starts now. The operation takes
    /// it once and passes it down; an admission pass of the scheduler is an
    /// operation of its own.
    pub fn catalogue(&self) -> Arc<CatalogueSnapshot> {
        self.launch.catalogue()
    }

    /// The control plane.
    pub fn control_plane(&self) -> &ControlPlane {
        &self.control
    }

    /// The observers' file store, on the control plane's state root.
    pub fn observers(&self) -> &ObserverStore {
        &self.observers
    }

    /// The credential store.
    pub fn credentials(&self) -> &CredentialStore {
        &self.credentials
    }

    /// The policy in force.
    pub fn config(&self) -> &ProtocolConfig {
        &self.config
    }

    /// Change notifications: the id of every task whose record changed.
    ///
    /// A notification carries no event — listeners re-read the durable log
    /// from their own cursor, so a lagged or duplicated notification can
    /// never make them skip or repeat one.
    pub fn subscribe(&self) -> broadcast::Receiver<TaskId> {
        self.changes.subscribe()
    }

    /// Announces that `task_id`'s record changed. Public so an in-process
    /// writer that mutates the [`ControlPlane`] directly (U4's local
    /// adapter) wakes streams and long-polls too.
    pub fn notify(&self, task_id: &TaskId) {
        // No receiver is not an error: nobody is listening right now.
        let _ = self.changes.send(task_id.clone());
    }

    /// Runs store work of an owner or controller request on the blocking
    /// pool, so that a wait for a task's lock holds a blocking thread and
    /// never an async worker. Unlike a runner step, it has no admission and
    /// no time limit: an owner read of a locked task may wait.
    ///
    /// Inside [`measure_request`], what the work read, wrote and waited for
    /// counts toward the request.
    pub async fn run_blocking<T>(
        self: &Arc<Self>,
        work: impl FnOnce(&ProtocolService) -> ProtocolResult<T> + Send + 'static,
    ) -> ProtocolResult<T>
    where
        T: Send + 'static,
    {
        let service = Arc::clone(self);
        // Outside a measured request there is nothing to add to.
        let request_io = REQUEST_IO.try_with(RequestIo::clone).ok();
        // The work logs to the caller's subscriber, also a scoped one.
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        tokio::task::spawn_blocking(move || {
            let _logs = tracing::dispatcher::set_default(&dispatch);
            let (result, io) = read_stats::measure(|| work(&service));
            // Added here, on the blocking thread: a request whose client
            // left still counts the work it started.
            if let Some(request_io) = request_io {
                request_io.add(&io);
            }
            result
        })
        .await
        .map_err(ProtocolError::from)?
    }
}

tokio::task_local! {
    /// What the blocking work of the request in this task read, wrote and
    /// waited for so far.
    static REQUEST_IO: RequestIo;
}

/// What the blocking work of one request read, wrote and waited for. The
/// request and each piece of its blocking work hold it, so that work which
/// goes on after the request was dropped still counts.
#[derive(Clone, Default)]
pub struct RequestIo(Arc<RequestIoShared>);

/// What runs with the final counts of a request once its work has ended.
type SettledReport = Box<dyn FnOnce(IoStats) + Send>;

#[derive(Default)]
struct RequestIoShared {
    stats: Mutex<IoStats>,
    settled: Mutex<Option<SettledReport>>,
}

impl RequestIo {
    /// What the finished blocking work read, wrote and waited for so far.
    pub fn stats(&self) -> IoStats {
        *self
            .0
            .stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn add(&self, io: &IoStats) {
        self.0
            .stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .add(io);
    }

    /// Gives up this handle and runs `report` with the final counts once no
    /// blocking work of the request runs any more: at once when none does,
    /// else on the thread of the last work to end.
    pub fn when_settled(self, report: impl FnOnce(IoStats) + Send + 'static) {
        *self
            .0
            .settled
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Box::new(report));
    }
}

impl Drop for RequestIoShared {
    fn drop(&mut self) {
        let settled = self
            .settled
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(report) = settled {
            let stats = *self
                .stats
                .get_mut()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            report(stats);
        }
    }
}

/// Runs `request` and returns its output with what all of its
/// [`ProtocolService::run_blocking`] work read, wrote and waited for.
pub async fn measure_request<F: std::future::Future>(request: F) -> (F::Output, IoStats) {
    let io = RequestIo::default();
    let output = measure_request_into(io.clone(), request).await;
    (output, io.stats())
}

/// Runs `request` and adds to `io` what all of its
/// [`ProtocolService::run_blocking`] work reads, writes and waits for —
/// also the work that ends after `request` was dropped. The server
/// measures each owner request with it.
pub async fn measure_request_into<F: std::future::Future>(io: RequestIo, request: F) -> F::Output {
    REQUEST_IO.scope(io, request).await
}

fn parse_identifier<T>(parsed: Result<T, crate::domain::InvalidIdentifier>) -> ProtocolResult<T> {
    parsed.map_err(|error| ProtocolError::bad_request("invalid_identifier", error.to_string()))
}
