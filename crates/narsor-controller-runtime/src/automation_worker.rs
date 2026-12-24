//! Keeps the instance's one automation worker: the workload that runs the
//! automations' scripts from the published image of `runtime-automation`.
//!
//! The server says in every heartbeat answer whether this controller must
//! run a worker, from which image, which secrets it hands to the scripts, and
//! which files and `start` scripts its components bring to its start. All of
//! it together is the worker's identity ([`WorkerSpec::identity`]). The rules are the same on every
//! platform; a backend only observes, creates and removes
//! ([`ExecutionBackend::observe_automation_worker`] and the operations next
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
//! Two workers never exist at once: a worker is created only in a pass that
//! found none. Every removed worker's credential is revoked. The pause
//! after a failure doubles from [`FIRST_PAUSE`] to [`LONGEST_PAUSE`] and
//! starts over once a worker ran for [`HEALTHY_AFTER`]; until then the
//! reason of the last failure is reported to the server.

use std::time::Duration;

use tokio::time::Instant;

use narsor_protocol::controller::{
    AutomationWorkerReport, ObserverWorkerCredentialRequest, WantedAutomationWorker,
};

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

/// What a controller remembers of the automation worker between passes.
#[derive(Debug, Default)]
pub(crate) struct AutomationWorker {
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
    pub(crate) fn report(&self) -> AutomationWorkerReport {
        AutomationWorkerReport {
            problem: self.problem.clone(),
        }
    }

    /// Takes in what the server wants. Another worker is tried at once,
    /// whatever the last one failed with.
    pub(crate) fn want(&mut self, wanted: Option<WantedAutomationWorker>) {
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

    /// One pass: brings the platform one step closer to what is wanted.
    pub(crate) async fn reconcile<B: ExecutionBackend, L: ControllerLink>(
        &mut self,
        backend: &B,
        link: &L,
        files: &ComponentFiles,
        control_plane_url: &str,
        now: Instant,
    ) -> Result<Progress, Interrupt> {
        if self.wanted.is_none() && self.absent && self.to_revoke.is_none() {
            return Ok(Progress::Settled);
        }
        match backend.observe_automation_worker().await {
            Ok(Some(worker)) => {
                self.absent = false;
                Ok(self.tend(backend, worker, now).await)
            }
            Ok(None) => {
                self.absent = true;
                self.replace(backend, link, files, control_plane_url, now)
                    .await
            }
            // Cannot tell: nothing is created beside a worker that may live.
            Err(error) => {
                tracing::warn!(%error, "controller: cannot observe the automation worker");
                self.problem = Some(error.message);
                Ok(Progress::Settled)
            }
        }
    }

    /// Removes the worker of a controller that stops, and its credential.
    pub(crate) async fn stop<B: ExecutionBackend, L: ControllerLink>(
        &mut self,
        backend: &B,
        link: &L,
    ) {
        let Some(incarnation) = self.current.take().or(self.to_revoke.take()) else {
            return;
        };
        // Together: a slow platform must not use up the time to revoke.
        let request = ObserverWorkerCredentialRequest {
            incarnation,
            definition: None,
        };
        let (removed, revoked) = tokio::join!(
            backend.remove_automation_worker(),
            link.revoke_observer_worker_credential(&request)
        );
        if let Err(error) = removed {
            tracing::warn!(%error, "controller: cannot remove the automation worker");
        }
        if let Err(error) = revoked {
            tracing::warn!(%error, "controller: cannot revoke the automation worker's credential");
        }
    }

    /// Leaves the wanted worker alone and removes any other.
    async fn tend<B: ExecutionBackend>(
        &mut self,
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
        match backend.remove_automation_worker().await {
            Ok(_) => Progress::Settling,
            Err(error) => {
                tracing::warn!(%error, "controller: cannot remove the automation worker");
                self.problem = Some(error.message);
                Progress::Settled
            }
        }
    }

    /// With no worker on the platform: revokes the last one's credential
    /// and creates the wanted one.
    async fn replace<B: ExecutionBackend, L: ControllerLink>(
        &mut self,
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
            let request = ObserverWorkerCredentialRequest {
                incarnation,
                definition: None,
            };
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
        match backend.prepare_automation_worker(&worker).await {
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
        let request = ObserverWorkerCredentialRequest {
            incarnation: incarnation.clone(),
            definition: Some(worker.identity.clone()),
        };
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
        match backend.create_automation_worker(&launch).await {
            Ok(()) => {
                tracing::info!(image = %launch.worker.image, "controller: created the automation worker");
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
        tracing::warn!(%problem, retry_in_secs = pause.as_secs(), "controller: the automation worker does not run");
        self.problem = Some(problem);
    }
}
