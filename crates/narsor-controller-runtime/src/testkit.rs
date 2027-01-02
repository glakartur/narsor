//! Instruments that turn *any* adapter into a contract-test subject (U4).
//!
//! * [`Probed`] wraps an [`ExecutionBackend`], counts what it really did
//!   (creations, deletions — the "exactly once" of archive and of reconnect)
//!   and injects platform faults: failed or lost provisioning, failed
//!   observations, slow deletions. Faults are injected *in front of* the
//!   adapter, so the same scenario means the same thing for the fake, the
//!   local and the Kubernetes adapter.
//! * [`SeverableLink`] wraps a [`ControllerLink`] and can cut the
//!   controller off the control plane and reconnect it, without touching
//!   the backend or the runners.
//!
//! Production code never uses either; they live in the library so that
//! every adapter's integration tests (`tests/backend_contract.rs`, U5's
//! `tests/kubernetes_adapter.rs`, which uses the adapter owned by
//! `narsor-controller`) share one implementation.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::backend::{
    ArchiveProgress, BackendError, BackendErrorKind, BackendResult, ExecutionBackend, Provisioned,
    ReaderStart, Removal, TaskObservation, TaskResources, WorkerInstance, WorkerLaunch, WorkerSpec,
    WorkloadLaunch, WorkloadPhase, WorkloadState,
};
use crate::component_start::ComponentCopy;
use crate::controller::ControllerLink;
use narsor_protocol::controller::{
    AckResponse, ActiveRuntime, ActiveRuntimeQuery, CommandAck, CommandsResponse,
    EnvironmentReport, EnvironmentReportResponse, HeartbeatResponse, InstanceId, KeptImages,
    LeaseView, ObserverWorkerCredentialRequest, ObserverWorkerCredentialResponse, ReportRequest,
    ReportResponse, RunnerCredentialRequest, RunnerCredentialResponse, RuntimeKey,
};
use narsor_protocol::identifier::TaskId;
use narsor_shared::api_error::ClientError;

/// What a [`Probed`] adapter really did, per kind of effect.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProbeCounters {
    /// Workloads created (a returned existing one is not counted).
    pub workloads_created: u64,
    /// Task storages created.
    pub storages_created: u64,
    /// Workload deletions issued (each removal of a present workload once).
    pub workload_deletions: u64,
    /// Storage deletions issued.
    pub storage_deletions: u64,
    /// Launches (provision or resume) attempted while a workload of the
    /// task still existed. A correct controller never does that: it is how
    /// a second workload would come to be (R7).
    pub launches_over_existing: u64,
    /// `provision` calls that reached the adapter.
    pub provision_calls: u64,
    /// `resume` calls that reached the adapter.
    pub resume_calls: u64,
    /// `observe` calls, including failed ones.
    pub observe_calls: u64,
    /// Readers created (a returned existing one is not counted).
    pub readers_created: u64,
    /// Reader deletions issued (each removal of a present reader once).
    pub reader_deletions: u64,
    /// `start_reader` calls that reached the adapter.
    pub reader_start_calls: u64,
    /// Work launches (provision or resume) attempted while a reader of the
    /// task still existed. A correct controller never does that (R15).
    pub launches_over_reader: u64,
    /// Readers started while a working runner of the task was on the
    /// platform, alive or dead. A correct controller never does that (R15,
    /// #325).
    pub readers_over_workload: u64,
    /// Archives attempted while a reader of the task still existed: the
    /// reader goes before the storage under it (R15).
    pub archives_over_reader: u64,
}

impl ProbeCounters {
    /// Whether the probe ever saw a task's reader and working runner exist
    /// at once, or a reader under an archive — the invariant of R15: two
    /// runners never share one storage.
    pub fn never_two_runners_on_one_storage(&self) -> bool {
        self.launches_over_reader == 0
            && self.readers_over_workload == 0
            && self.archives_over_reader == 0
            && self.launches_over_existing == 0
    }
}

/// Faults to inject, consumed as calls arrive.
#[derive(Debug, Default)]
struct Faults {
    /// Launches to fail before reaching the adapter, with how.
    failing_launches: Vec<BackendErrorKind>,
    /// Launches that reach the adapter but whose answer is lost (a timeout
    /// after the create happened).
    lost_launch_answers: u32,
    /// Observations to fail.
    failing_observes: u32,
    /// Reader starts to fail before reaching the adapter, with how.
    failing_reader_starts: Vec<BackendErrorKind>,
    /// Extra removal calls every deletion takes before it really happens.
    deletion_delay: u32,
}

#[derive(Debug, Default)]
struct ProbeState {
    counters: ProbeCounters,
    faults: Faults,
    /// Deletions under way: resource name → removal calls still to wait.
    pending_deletions: HashMap<String, u32>,
    /// Resources whose deletion this probe already counted.
    deleting: HashSet<String>,
}

/// An adapter with counters and fault injection in front of it.
///
/// Clones share counters and faults; [`Self::sharing`] puts another
/// adapter instance (a second controller's view of the same platform)
/// behind the same probe.
#[derive(Debug, Clone)]
pub struct Probed<B> {
    inner: B,
    state: Arc<Mutex<ProbeState>>,
}

impl<B: ExecutionBackend> Probed<B> {
    /// Wraps `inner` with zeroed counters and no faults.
    pub fn new(inner: B) -> Self {
        Self {
            inner,
            state: Arc::new(Mutex::new(ProbeState::default())),
        }
    }

    /// Wraps `inner` behind this probe's counters and faults.
    pub fn sharing<C: ExecutionBackend>(&self, inner: C) -> Probed<C> {
        Probed {
            inner,
            state: Arc::clone(&self.state),
        }
    }

    /// The wrapped adapter.
    pub fn inner(&self) -> &B {
        &self.inner
    }

    /// The counters so far.
    pub fn counters(&self) -> ProbeCounters {
        self.lock().counters.clone()
    }

    /// The next launches fail with these kinds, in order, without reaching
    /// the adapter.
    pub fn fail_launches(&self, kinds: impl IntoIterator<Item = BackendErrorKind>) {
        self.lock().faults.failing_launches.extend(kinds);
    }

    /// The next `count` launches reach the adapter, but their answers are
    /// lost on the way back (reported as transient failures).
    pub fn lose_launch_answers(&self, count: u32) {
        self.lock().faults.lost_launch_answers += count;
    }

    /// The next reader starts fail with these kinds, in order, without
    /// reaching the adapter.
    pub fn fail_reader_starts(&self, kinds: impl IntoIterator<Item = BackendErrorKind>) {
        self.lock().faults.failing_reader_starts.extend(kinds);
    }

    /// The next `count` observations fail transiently.
    pub fn fail_observes(&self, count: u32) {
        self.lock().faults.failing_observes += count;
    }

    /// Every deletion from now on takes `calls` extra removal calls, during
    /// which the resource is observed as being deleted.
    pub fn delay_deletions(&self, calls: u32) {
        self.lock().faults.deletion_delay = calls;
    }

    /// Removes every injected fault (deletions already under way finish on
    /// their own schedule).
    pub fn clear_faults(&self) {
        self.lock().faults = Faults::default();
    }

    fn lock(&self) -> MutexGuard<'_, ProbeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The delay gate of one removal call for `name` (the resource
    /// exists): `None` to go ahead now, or the answer of a deletion the
    /// probe is still holding back.
    fn delay(&self, name: &str) -> Option<Removal> {
        let mut state = self.lock();
        let delay = state.faults.deletion_delay;
        let already_deleting = state.deleting.contains(name);
        match state.pending_deletions.get_mut(name) {
            Some(0) => {
                state.pending_deletions.remove(name);
                None
            }
            Some(remaining) => {
                *remaining -= 1;
                Some(Removal::InProgress)
            }
            None if delay > 0 && !already_deleting => {
                state.pending_deletions.insert(name.to_string(), delay - 1);
                Some(Removal::Initiated)
            }
            None => None,
        }
    }

    /// Forgets a deletion whose resource is gone.
    fn forget(&self, name: &str) {
        let mut state = self.lock();
        state.pending_deletions.remove(name);
        state.deleting.remove(name);
        state.deleting.remove(&format!("{name}/storage"));
    }

    /// Counts what a removal did, issuing each resource's deletion once.
    fn count_removal(&self, name: &str, removal: Removal, storage: bool) {
        let mut state = self.lock();
        // An adapter may name its storage as it names its workload (the
        // local one does): the two deletions are counted apart.
        let name = if storage {
            format!("{name}/storage")
        } else {
            name.to_string()
        };
        let name = name.as_str();
        if removal.issued() && state.deleting.insert(name.to_string()) {
            if storage {
                state.counters.storage_deletions += 1;
            } else {
                state.counters.workload_deletions += 1;
            }
        }
        if removal.is_complete() {
            state.deleting.remove(name);
        }
    }

    /// [`Self::count_removal`] for a reader.
    fn count_reader_removal(&self, name: &str, removal: Removal) {
        let mut state = self.lock();
        if removal.issued() && state.deleting.insert(name.to_string()) {
            state.counters.reader_deletions += 1;
        }
        if removal.is_complete() {
            state.deleting.remove(name);
        }
    }

    async fn launch(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
        resume: bool,
    ) -> BackendResult<Provisioned> {
        {
            let mut state = self.lock();
            if resume {
                state.counters.resume_calls += 1;
            } else {
                state.counters.provision_calls += 1;
            }
            if !state.faults.failing_launches.is_empty() {
                let kind = state.faults.failing_launches.remove(0);
                return Err(BackendError {
                    kind,
                    message: "injected launch failure".into(),
                    cause: None,
                });
            }
        }
        if self
            .inner
            .observe(task)
            .await
            .is_ok_and(|o| o.workload.is_some())
        {
            self.lock().counters.launches_over_existing += 1;
        }
        if self
            .inner
            .observe_reader(task)
            .await
            .is_ok_and(|r| r.is_some())
        {
            self.lock().counters.launches_over_reader += 1;
        }
        let result = if resume {
            self.inner.resume(task, launch).await
        } else {
            self.inner.provision(task, launch).await
        };
        let mut state = self.lock();
        if let Ok(provisioned) = &result {
            if provisioned.created_workload {
                state.counters.workloads_created += 1;
            }
            if provisioned.created_storage {
                state.counters.storages_created += 1;
            }
        }
        if result.is_ok() && state.faults.lost_launch_answers > 0 {
            state.faults.lost_launch_answers -= 1;
            return Err(BackendError::transient("injected lost answer"));
        }
        result
    }
}

impl<B: ExecutionBackend> ExecutionBackend for Probed<B> {
    fn secret(
        &self,
        op: narsor_protocol::controller::SecretOp,
    ) -> impl std::future::Future<Output = narsor_protocol::controller::SecretOutcome> + Send {
        self.inner.secret(op)
    }

    async fn assemble_environment(
        &self,
        task_id: &TaskId,
        spec: &narsor_model::domain::TaskLaunchSpec,
        active: &ActiveRuntime,
    ) -> Result<narsor_model::domain::ResolvedEnvironment, String> {
        self.inner.assemble_environment(task_id, spec, active).await
    }

    async fn keep_component_copies(&self, active: &[ComponentCopy]) -> BackendResult<()> {
        self.inner.keep_component_copies(active).await
    }

    async fn keep_task_egress(
        &self,
        allowlist: &narsor_protocol::controller::ControllerTaskEgress,
        control_plane_url: &str,
    ) -> BackendResult<()> {
        self.inner
            .keep_task_egress(allowlist, control_plane_url)
            .await
    }

    async fn unsent_images(&self) -> BTreeMap<InstanceId, BTreeSet<String>> {
        self.inner.unsent_images().await
    }

    async fn collect_images(&self, kept: KeptImages) {
        self.inner.collect_images(kept).await;
    }

    fn image_capability(&self) -> Option<narsor_protocol::controller::ImageCapability> {
        self.inner.image_capability()
    }

    fn docker_answers(&self) -> Option<bool> {
        self.inner.docker_answers()
    }

    fn runs_automation_worker(&self) -> bool {
        self.inner.runs_automation_worker()
    }

    async fn prepare_automation_worker(
        &self,
        key: &RuntimeKey,
        worker: &WorkerSpec,
    ) -> BackendResult<()> {
        self.inner.prepare_automation_worker(key, worker).await
    }

    async fn observe_automation_workers(
        &self,
    ) -> BackendResult<BTreeMap<RuntimeKey, WorkerInstance>> {
        self.inner.observe_automation_workers().await
    }

    async fn create_automation_worker(
        &self,
        key: &RuntimeKey,
        launch: &WorkerLaunch,
    ) -> BackendResult<()> {
        self.inner.create_automation_worker(key, launch).await
    }

    async fn remove_automation_worker(&self, key: &RuntimeKey) -> BackendResult<Removal> {
        self.inner.remove_automation_worker(key).await
    }

    fn launch_specs(&self) -> Option<crate::launch_specs::LaunchSpecs> {
        self.inner.launch_specs()
    }

    fn changed(&self) -> impl std::future::Future<Output = ()> + Send {
        self.inner.changed()
    }

    fn resources(&self, task_id: &TaskId, resource_key: &str) -> BackendResult<TaskResources> {
        self.inner.resources(task_id, resource_key)
    }

    async fn observe(&self, task: &TaskResources) -> BackendResult<TaskObservation> {
        {
            let mut state = self.lock();
            state.counters.observe_calls += 1;
            if state.faults.failing_observes > 0 {
                state.faults.failing_observes -= 1;
                return Err(BackendError::transient("injected observation failure"));
            }
        }
        let mut observed = self.inner.observe(task).await?;
        let state = self.lock();
        // A deletion the probe is still delaying shows as one in progress.
        if state.pending_deletions.contains_key(&task.workload) {
            if let Some(workload) = &mut observed.workload {
                workload.phase = WorkloadPhase::Deleting;
            }
        }
        Ok(observed)
    }

    async fn provision(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> BackendResult<Provisioned> {
        self.launch(task, launch, false).await
    }

    async fn resume(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> BackendResult<Provisioned> {
        self.launch(task, launch, true).await
    }

    async fn release_compute(&self, task: &TaskResources) -> BackendResult<Removal> {
        if self.inner.observe(task).await?.workload.is_none() {
            self.forget(&task.workload);
        } else if let Some(answer) = self.delay(&task.workload) {
            self.count_removal(&task.workload, answer, false);
            return Ok(answer);
        }
        let removal = self.inner.release_compute(task).await?;
        self.count_removal(&task.workload, removal, false);
        Ok(removal)
    }

    async fn archive(&self, task: &TaskResources) -> BackendResult<ArchiveProgress> {
        let observed = self.inner.observe(task).await?;
        if self.inner.observe_reader(task).await?.is_some() {
            self.lock().counters.archives_over_reader += 1;
        }
        if observed.workload.is_none() && !observed.storage.exists() {
            self.forget(&task.workload);
            self.forget(&task.storage);
        } else if let Some(answer) = self.delay(&task.workload) {
            // One gate for both resources: archive is one deletion.
            if observed.workload.is_some() {
                self.count_removal(&task.workload, answer, false);
            }
            if observed.storage.exists() {
                self.count_removal(&task.storage, answer, true);
            }
            return Ok(ArchiveProgress {
                workload: answer,
                storage: answer,
            });
        }
        let progress = self.inner.archive(task).await?;
        self.count_removal(&task.workload, progress.workload, false);
        self.count_removal(&task.storage, progress.storage, true);
        Ok(progress)
    }

    async fn observe_reader(&self, task: &TaskResources) -> BackendResult<Option<WorkloadState>> {
        let mut observed = self.inner.observe_reader(task).await?;
        // A deletion the probe is still delaying shows as one in progress.
        if self.lock().pending_deletions.contains_key(&task.reader) {
            if let Some(reader) = &mut observed {
                reader.phase = WorkloadPhase::Deleting;
            }
        }
        Ok(observed)
    }

    async fn start_reader(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> BackendResult<ReaderStart> {
        {
            let mut state = self.lock();
            state.counters.reader_start_calls += 1;
            if !state.faults.failing_reader_starts.is_empty() {
                let kind = state.faults.failing_reader_starts.remove(0);
                return Err(BackendError {
                    kind,
                    message: "injected reader start failure".into(),
                    cause: None,
                });
            }
        }
        if self
            .inner
            .observe(task)
            .await
            .is_ok_and(|o| o.workload.is_some())
        {
            self.lock().counters.readers_over_workload += 1;
        }
        let result = self.inner.start_reader(task, launch).await;
        if let Ok(started) = &result {
            if started.created {
                self.lock().counters.readers_created += 1;
            }
        }
        result
    }

    fn remaining(
        &self,
        task: &TaskResources,
        part: narsor_protocol::controller::ResourcePart,
    ) -> narsor_protocol::controller::RemainingResource {
        self.inner.remaining(task, part)
    }

    async fn stop_reader(&self, task: &TaskResources) -> BackendResult<Removal> {
        if self.inner.observe_reader(task).await?.is_none() {
            self.forget(&task.reader);
        } else if let Some(answer) = self.delay(&task.reader) {
            self.count_reader_removal(&task.reader, answer);
            return Ok(answer);
        }
        let removal = self.inner.stop_reader(task).await?;
        self.count_reader_removal(&task.reader, removal);
        Ok(removal)
    }
}

/// A [`ControllerLink`] that can be cut off and reconnected.
///
/// While severed, every call fails as the control plane being unreachable
/// ([`ClientError::Unavailable`]) — the controller's view of a network
/// partition. Clones share the switch.
#[derive(Debug, Clone)]
pub struct SeverableLink<L> {
    inner: L,
    connected: Arc<AtomicBool>,
}

impl<L> SeverableLink<L> {
    /// A connected link over `inner`.
    pub fn new(inner: L) -> Self {
        Self {
            inner,
            connected: Arc::new(AtomicBool::new(true)),
        }
    }

    /// Cuts the controller off.
    pub fn sever(&self) {
        self.connected.store(false, Ordering::SeqCst);
    }

    /// Reconnects it.
    pub fn restore(&self) {
        self.connected.store(true, Ordering::SeqCst);
    }

    fn check(&self) -> Result<(), ClientError> {
        if self.connected.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(ClientError::Unavailable("link severed".into()))
        }
    }
}

impl<L: ControllerLink> ControllerLink for SeverableLink<L> {
    async fn acquire_lease(&self, ttl_secs: Option<u64>) -> Result<LeaseView, ClientError> {
        self.check()?;
        self.inner.acquire_lease(ttl_secs).await
    }

    async fn renew_lease(
        &self,
        epoch: u64,
        ttl_secs: Option<u64>,
    ) -> Result<LeaseView, ClientError> {
        self.check()?;
        self.inner.renew_lease(epoch, ttl_secs).await
    }

    async fn release_lease(&self, epoch: u64) -> Result<LeaseView, ClientError> {
        self.check()?;
        self.inner.release_lease(epoch).await
    }

    async fn heartbeat(
        &self,
        report: &narsor_protocol::controller::HeartbeatRequest,
    ) -> Result<HeartbeatResponse, ClientError> {
        self.check()?;
        self.inner.heartbeat(report).await
    }

    async fn active_runtime(
        &self,
        query: &ActiveRuntimeQuery,
    ) -> Result<ActiveRuntime, ClientError> {
        self.check()?;
        self.inner.active_runtime(query).await
    }

    async fn task_egress(
        &self,
    ) -> Result<narsor_protocol::controller::ControllerTaskEgress, ClientError> {
        self.check()?;
        self.inner.task_egress().await
    }

    async fn claim_secret_requests(
        &self,
    ) -> Result<narsor_protocol::controller::ClaimSecretRequestsResponse, ClientError> {
        self.check()?;
        self.inner.claim_secret_requests().await
    }

    async fn send_secret_result(
        &self,
        id: &str,
        outcome: &narsor_protocol::controller::SecretOutcome,
    ) -> Result<(), ClientError> {
        self.check()?;
        self.inner.send_secret_result(id, outcome).await
    }

    async fn component_file(&self, sha256: &str) -> Result<Vec<u8>, ClientError> {
        self.check()?;
        self.inner.component_file(sha256).await
    }

    async fn commands(
        &self,
        wait_secs: u64,
        since: Option<u64>,
    ) -> Result<CommandsResponse, ClientError> {
        self.check()?;
        let response = self.inner.commands(wait_secs, since).await;
        // A long-poll that outlived the partition must not deliver.
        self.check()?;
        response
    }

    async fn acknowledge(&self, acks: Vec<CommandAck>) -> Result<AckResponse, ClientError> {
        self.check()?;
        self.inner.acknowledge(acks).await
    }

    async fn report(&self, report: &ReportRequest) -> Result<ReportResponse, ClientError> {
        self.check()?;
        self.inner.report(report).await
    }

    async fn issue_runner_credential(
        &self,
        task_id: &str,
        request: &RunnerCredentialRequest,
    ) -> Result<RunnerCredentialResponse, ClientError> {
        self.check()?;
        self.inner.issue_runner_credential(task_id, request).await
    }

    async fn issue_reader_credential(
        &self,
        task_id: &str,
        request: &RunnerCredentialRequest,
    ) -> Result<RunnerCredentialResponse, ClientError> {
        self.check()?;
        self.inner.issue_reader_credential(task_id, request).await
    }

    async fn fetch_launch_spec(
        &self,
        task_id: &str,
        generation: u64,
    ) -> Result<serde_json::Value, ClientError> {
        self.check()?;
        self.inner.fetch_launch_spec(task_id, generation).await
    }

    async fn report_environment(
        &self,
        task_id: &str,
        report: &EnvironmentReport,
    ) -> Result<EnvironmentReportResponse, ClientError> {
        self.check()?;
        self.inner.report_environment(task_id, report).await
    }

    async fn issue_observer_worker_credential(
        &self,
        request: &ObserverWorkerCredentialRequest,
    ) -> Result<ObserverWorkerCredentialResponse, ClientError> {
        self.check()?;
        self.inner.issue_observer_worker_credential(request).await
    }

    async fn revoke_observer_worker_credential(
        &self,
        request: &ObserverWorkerCredentialRequest,
    ) -> Result<(), ClientError> {
        self.check()?;
        self.inner.revoke_observer_worker_credential(request).await
    }
}
