//! Keeps the instance's automation workers: the workloads that run the
//! automations' scripts, one from the published image of each automation
//! runtime — the owner's `runtime-automation` and the automation runtime of
//! each catalog set that brings one.
//!
//! The server says in every heartbeat answer which workers this controller
//! must run, from which image, which secrets each hands to the scripts and
//! may see, and which files and `start` scripts its components bring to its
//! start. All of it together is a worker's identity
//! ([`WorkerSpec::identity`]). The rules are the same on every platform and
//! for every runtime; a backend only observes, creates and removes
//! ([`ExecutionBackend::observe_automation_workers`] and the operations next
//! to it).
//!
//! | Found | Wanted | Step |
//! | --- | --- | --- |
//! | nothing | no | none |
//! | nothing | yes | issue a credential, create the worker |
//! | a worker of this controller, with the wanted identity | yes | leave it |
//! | any other worker (another image, other secrets, an earlier controller's) | any | remove it, create only once it is gone |
//! | a worker that ended | yes | remove it, create again after a pause |
//!
//! A worker whose runtime the server no longer names (a set lost its
//! automation runtime) is not wanted, so it is removed like any other. Two
//! workers of one runtime never exist at once: a worker is created only in a
//! pass that found none of its runtime. Every removed worker's credential is
//! revoked. The pause after a failure doubles from [`FIRST_PAUSE`] to
//! [`LONGEST_PAUSE`] and starts over once a worker ran for
//! [`HEALTHY_AFTER`]; until then the reason of the last failure is reported
//! to the server.

use std::collections::BTreeMap;
use std::time::Duration;

use tokio::time::Instant;

use narsor_protocol::controller::{
    AutomationWorkerReport, ObserverWorkerCredentialRequest, RuntimeKey, RuntimeKind,
    WantedAutomationWorker,
};
use narsor_protocol::identifier::set_prefix_problem;

use crate::backend::{
    BackendError, BackendErrorKind, ExecutionBackend, RunnerCredential, WorkerInstance,
    WorkerLaunch, WorkerPhase, WorkerSpec,
};
use crate::component_start::{ComponentFiles, FetchProblem};
use crate::controller::{refusal_of, ControllerLink, Interrupt, Progress};

/// Pause after the first failure of a worker.
const FIRST_PAUSE: Duration = Duration::from_secs(5);

/// Longest pause between two workers.
const LONGEST_PAUSE: Duration = Duration::from_secs(5 * 60);

/// A worker that ran this long is healthy: its earlier failures count no
/// more.
const HEALTHY_AFTER: Duration = Duration::from_secs(60);

/// What a controller remembers of its automation workers between passes,
/// by their automation runtime.
#[derive(Debug)]
pub(crate) struct AutomationWorkers {
    /// The owner's worker always has its place: the first pass looks for
    /// workers an earlier run left.
    workers: BTreeMap<RuntimeKey, AutomationWorker>,
}

impl Default for AutomationWorkers {
    fn default() -> Self {
        Self {
            workers: BTreeMap::from([(owner(), AutomationWorker::default())]),
        }
    }
}

/// The owner's automation runtime.
fn owner() -> RuntimeKey {
    RuntimeKey::owner(RuntimeKind::Automation)
}

impl AutomationWorkers {
    /// What the next heartbeat says of the owner's worker and of the worker
    /// of each set the server wants one of, or that has a problem.
    pub(crate) fn report(
        &self,
    ) -> (
        AutomationWorkerReport,
        BTreeMap<String, AutomationWorkerReport>,
    ) {
        let owner = self
            .workers
            .get(&owner())
            .map(AutomationWorker::report)
            .unwrap_or_default();
        let sets = self
            .workers
            .iter()
            .filter(|(_, worker)| worker.wanted.is_some() || worker.problem.is_some())
            .filter_map(|(key, worker)| Some((key.set()?.to_string(), worker.report())))
            .collect();
        (owner, sets)
    }

    /// Takes in what the server wants: `owner` for the owner's runtime and
    /// `sets` by set prefix. A runtime it does not name is wanted no more.
    pub(crate) fn want(
        &mut self,
        owner_worker: Option<WantedAutomationWorker>,
        sets: BTreeMap<String, WantedAutomationWorker>,
    ) {
        let mut wanted = BTreeMap::from([(owner(), owner_worker)]);
        for (prefix, worker) in sets {
            if let Some(problem) = set_prefix_problem(&prefix) {
                tracing::warn!(%problem, "controller: the server named a set worker that cannot be");
                continue;
            }
            wanted.insert(
                RuntimeKey::of_set(prefix, RuntimeKind::Automation),
                Some(worker),
            );
        }
        for (key, worker) in &mut self.workers {
            if !wanted.contains_key(key) {
                worker.want(None);
                // Nobody waits for it: nothing to tell.
                worker.problem = None;
            }
        }
        for (key, worker) in wanted {
            self.workers.entry(key).or_default().want(worker);
        }
    }

    /// One pass: brings the platform one step closer to what is wanted, for
    /// every runtime.
    pub(crate) async fn reconcile<B: ExecutionBackend, L: ControllerLink>(
        &mut self,
        backend: &B,
        link: &L,
        files: &ComponentFiles,
        control_plane_url: &str,
        now: Instant,
    ) -> Result<Progress, Interrupt> {
        if self.workers.values().all(AutomationWorker::idle) {
            return Ok(Progress::Settled);
        }
        let mut found = match backend.observe_automation_workers().await {
            Ok(found) => found,
            // Cannot tell: nothing is created beside a worker that may live.
            Err(error) => {
                tracing::warn!(%error, "controller: cannot observe the automation workers");
                for worker in self.workers.values_mut() {
                    worker.problem = Some(error.message.clone());
                }
                return Ok(Progress::Settled);
            }
        };
        for key in found.keys() {
            self.workers.entry(key.clone()).or_default();
        }
        let mut progress = Progress::Settled;
        for (key, worker) in &mut self.workers {
            let observed = found.remove(key);
            let step = worker
                .reconcile(key, observed, backend, link, files, control_plane_url, now)
                .await?;
            if step == Progress::Settling {
                progress = Progress::Settling;
            }
        }
        self.workers
            .retain(|key, worker| key.is_owner() || !worker.idle() || worker.problem.is_some());
        Ok(progress)
    }

    /// Removes the workers of a controller that stops, and their
    /// credentials.
    pub(crate) async fn stop<B: ExecutionBackend, L: ControllerLink>(
        &mut self,
        backend: &B,
        link: &L,
    ) {
        for (key, worker) in &mut self.workers {
            worker.stop(key, backend, link).await;
        }
    }
}

/// What a controller remembers of the automation worker of one runtime
/// between passes.
#[derive(Debug, Default)]
struct AutomationWorker {
    /// The wanted worker; `None`: no worker.
    wanted: Option<WorkerSpec>,
    /// The incarnation this controller created and did not give up.
    current: Option<String>,
    /// The incarnation whose credential is revoked once the worker is gone;
    /// also one whose creation did not end yet.
    to_revoke: Option<String>,
    /// Whether the platform is known to hold no worker.
    absent: bool,
    running_since: Option<Instant>,
    failures: u32,
    retry_at: Option<Instant>,
    /// Why the wanted worker does not run.
    problem: Option<String>,
}

impl AutomationWorker {
    /// What the next heartbeat says of the worker.
    fn report(&self) -> AutomationWorkerReport {
        AutomationWorkerReport {
            problem: self.problem.clone(),
        }
    }

    /// Whether there is nothing to do: none is wanted, the platform holds
    /// none and no credential waits for its revocation.
    fn idle(&self) -> bool {
        self.wanted.is_none() && self.absent && self.to_revoke.is_none()
    }

    /// Takes in what the server wants. Another worker is tried at once,
    /// whatever the last one failed with.
    fn want(&mut self, wanted: Option<WantedAutomationWorker>) {
        let wanted = match wanted.as_ref().map(WorkerSpec::of).transpose() {
            Ok(wanted) => wanted,
            Err(problem) => {
                self.wanted = None;
                self.problem = Some(problem);
                return;
            }
        };
        if self.wanted != wanted {
            self.failures = 0;
            self.retry_at = None;
            self.problem = None;
            self.wanted = wanted;
        }
    }

    /// One pass for the worker of `key`, which the platform shows as
    /// `observed`: brings the platform one step closer to what is wanted.
    #[allow(clippy::too_many_arguments)]
    async fn reconcile<B: ExecutionBackend, L: ControllerLink>(
        &mut self,
        key: &RuntimeKey,
        observed: Option<WorkerInstance>,
        backend: &B,
        link: &L,
        files: &ComponentFiles,
        control_plane_url: &str,
        now: Instant,
    ) -> Result<Progress, Interrupt> {
        match observed {
            Some(worker) => {
                self.absent = false;
                Ok(self.tend(key, backend, worker, now).await)
            }
            None => {
                self.absent = true;
                self.replace(key, backend, link, files, control_plane_url, now)
                    .await
            }
        }
    }

    /// Removes the worker of `key` of a controller that stops, and its
    /// credential.
    async fn stop<B: ExecutionBackend, L: ControllerLink>(
        &mut self,
        key: &RuntimeKey,
        backend: &B,
        link: &L,
    ) {
        let Some(incarnation) = self.current.take().or(self.to_revoke.take()) else {
            return;
        };
        // Together: a slow platform must not use up the time to revoke.
        let request = credential_request(key, incarnation, None);
        let (removed, revoked) = tokio::join!(
            backend.remove_automation_worker(key),
            link.revoke_observer_worker_credential(&request)
        );
        if let Err(error) = removed {
            tracing::warn!(%error, runtime = %key, "controller: cannot remove the automation worker");
        }
        if let Err(error) = revoked {
            tracing::warn!(%error, runtime = %key, "controller: cannot revoke the automation worker's credential");
        }
    }

    /// Leaves the wanted worker alone and removes any other.
    async fn tend<B: ExecutionBackend>(
        &mut self,
        key: &RuntimeKey,
        backend: &B,
        worker: WorkerInstance,
        now: Instant,
    ) -> Progress {
        let keep = self.current.as_ref() == Some(&worker.incarnation)
            && self.wanted.as_ref().map(|wanted| &wanted.identity) == Some(&worker.identity);
        let removing = worker.phase == WorkerPhase::Removing;
        if keep {
            match worker.phase {
                WorkerPhase::Starting => return Progress::Settled,
                WorkerPhase::Running => {
                    self.note_running(now);
                    return Progress::Settled;
                }
                WorkerPhase::Ended { problem } => self.failed(problem, now),
                WorkerPhase::Removing => self.failed("it was deleted".to_string(), now),
            }
        }
        self.give_up(worker.incarnation);
        if removing {
            return Progress::Settling;
        }
        match backend.remove_automation_worker(key).await {
            Ok(_) => Progress::Settling,
            Err(error) => {
                tracing::warn!(%error, runtime = %key, "controller: cannot remove the automation worker");
                self.problem = Some(error.message);
                Progress::Settled
            }
        }
    }

    /// With no worker on the platform: revokes the last one's credential
    /// and creates the wanted one.
    async fn replace<B: ExecutionBackend, L: ControllerLink>(
        &mut self,
        key: &RuntimeKey,
        backend: &B,
        link: &L,
        files: &ComponentFiles,
        control_plane_url: &str,
        now: Instant,
    ) -> Result<Progress, Interrupt> {
        if let Some(vanished) = self.current.clone() {
            self.give_up(vanished);
            self.failed("it vanished".to_string(), now);
        }
        if let Some(incarnation) = self.to_revoke.clone() {
            let request = credential_request(key, incarnation, None);
            if let Err(reason) = refusal_of(link.revoke_observer_worker_credential(&request).await)?
            {
                tracing::warn!(%reason, "controller: the automation worker's credential was not revoked");
            }
            self.to_revoke = None;
        }
        let Some(worker) = self.wanted.clone() else {
            return Ok(Progress::Settled);
        };
        if self.retry_at.is_some_and(|at| now < at) {
            return Ok(Progress::Settled);
        }
        match backend.prepare_automation_worker(key, &worker).await {
            Ok(()) => {}
            Err(BackendError {
                kind: BackendErrorKind::Waiting,
                ..
            }) => return Ok(Progress::Settled),
            Err(error) => {
                self.failed(error.message, now);
                return Ok(Progress::Settled);
            }
        }
        let components = match files.fetch(link, &worker.start).await? {
            Ok(components) => components,
            // The next heartbeat says what is wanted now.
            Err(FetchProblem::Gone) => return Ok(Progress::Settled),
            Err(FetchProblem::Refused(problem)) => {
                self.failed(problem, now);
                return Ok(Progress::Settled);
            }
        };
        let incarnation = format!("automation-worker-{}", uuid::Uuid::new_v4().simple());
        let request = credential_request(key, incarnation.clone(), Some(worker.identity.clone()));
        // Before the call: a controller that stops from here on revokes it and
        // removes what the creation may still make.
        self.to_revoke = Some(incarnation.clone());
        let issued = match refusal_of(link.issue_observer_worker_credential(&request).await)? {
            Ok(issued) => issued,
            Err(reason) => {
                self.to_revoke = None;
                self.failed(format!("the server refused its credential: {reason}"), now);
                return Ok(Progress::Settled);
            }
        };
        let launch = WorkerLaunch {
            incarnation: incarnation.clone(),
            worker,
            components,
            control_plane_url: control_plane_url.to_string(),
            credential: RunnerCredential::new(issued.credential),
        };
        self.absent = false;
        match backend.create_automation_worker(key, &launch).await {
            Ok(()) => {
                tracing::info!(runtime = %key, image = %launch.worker.image, "controller: created the automation worker");
                self.to_revoke = None;
                self.current = Some(incarnation);
                Ok(Progress::Settled)
            }
            // What was created of it is not this controller's current
            // worker, so the next pass removes it and revokes.
            Err(error) => {
                self.failed(error.message, now);
                Ok(Progress::Settling)
            }
        }
    }

    fn give_up(&mut self, incarnation: String) {
        self.current = None;
        self.running_since = None;
        self.to_revoke = Some(incarnation);
    }

    fn note_running(&mut self, now: Instant) {
        let since = *self.running_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= HEALTHY_AFTER {
            self.failures = 0;
            self.retry_at = None;
            self.problem = None;
        }
    }

    fn failed(&mut self, problem: String, now: Instant) {
        let pause = FIRST_PAUSE
            .saturating_mul(2u32.saturating_pow(self.failures))
            .min(LONGEST_PAUSE);
        self.failures = self.failures.saturating_add(1);
        self.retry_at = Some(now + pause);
        tracing::warn!(%problem, retry_in_secs = pause.as_secs(), "controller: an automation worker does not run");
        self.problem = Some(problem);
    }
}

/// The request for, or the revocation of, the credential of `incarnation`
/// of the worker of `key`.
fn credential_request(
    key: &RuntimeKey,
    incarnation: String,
    definition: Option<String>,
) -> ObserverWorkerCredentialRequest {
    ObserverWorkerCredentialRequest {
        incarnation,
        definition,
        set: key.set().map(str::to_string),
    }
}
