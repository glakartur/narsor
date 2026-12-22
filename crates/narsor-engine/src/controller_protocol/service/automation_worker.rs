//! Where the automation worker — the program that runs the automations'
//! scripts — runs, and why scripts wait when it cannot.
//!
//! | The controller that starts tasks | Worker |
//! | --- | --- |
//! | reports that it can run the worker | the controller's, from the published task image |
//! | does not (process mode, an older controller, none yet) | the server's child process |
//!
//! `server.observer.placement` overrides the table
//! ([`AutomationWorkerPolicy::placement`]). The answer is read at every use,
//! so a controller that changes what it reports moves the worker without a
//! restart of the server.

use std::sync::{MutexGuard, PoisonError};

use chrono::{DateTime, Duration, Utc};
use narsor_protocol::controller::{AutomationWorkerReport, RuntimeKind, WantedAutomationWorker};
use narsor_protocol::display::without_unsafe_chars;

use crate::controller_protocol::credentials::{BearerToken, ControllerRecord};
use crate::controller_protocol::error::ProtocolResult;
use crate::controller_protocol::service::ProtocolService;

/// Why scripts wait before the first publication of a task image.
pub(crate) const TASK_IMAGE_MISSING: &str =
    "publish a task image before automation scripts can run in task-image mode";

/// Why scripts wait when the configured placement has no controller for it.
const NO_CAPABLE_CONTROLLER: &str = "server.observer.placement is 'task_image', but the \
     controller cannot run the automation worker: automation scripts wait. Remove the setting, \
     or use a controller that runs task images";

/// Longest problem of the worker kept from a controller's report, in
/// characters.
const MAX_WORKER_PROBLEM: usize = 500;

/// Who runs the automation worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerPlacement {
    /// The server, as its child process.
    Server,
    /// The controller, from the published task image.
    TaskImage,
}

/// What the server's configuration says of the automation worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationWorkerPolicy {
    /// Whether automations run at all (`server.observer.enabled`).
    pub enabled: bool,
    /// Who must run the worker; `None` follows the controller's report.
    pub placement: Option<WorkerPlacement>,
    /// Why the server itself cannot run the worker, for the owner; `None`
    /// when it can.
    pub server_problem: Option<String>,
}

impl Default for AutomationWorkerPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            placement: None,
            server_problem: None,
        }
    }
}

/// How long after a controller's worker was given up its last script can
/// still run, when nobody confirmed that the worker is gone: the time limit
/// of a script and the margin of a run's deadline.
const LEFT_WORKER_LIMIT: Duration = Duration::minutes(6);

/// What the hand-over of the worker between the server and a controller
/// remembers.
#[derive(Debug, Default)]
pub(crate) struct WorkerGate {
    /// Since when a controller's worker may outlive its right to run.
    pub(crate) left_at: Option<DateTime<Utc>>,
    /// The last worker a controller was told to run.
    last_wanted: Option<(String, WantedAutomationWorker)>,
}

/// Who runs the worker now.
enum WorkerSite {
    /// Nobody: automations are off.
    Off,
    /// The server's child process.
    Server,
    /// This controller.
    Controller(Box<ControllerRecord>),
    /// Nobody can: the configured placement has no controller for it.
    Nowhere,
}

impl ProtocolService {
    /// Returns the service with the automation worker as `policy` says.
    pub fn with_automation_worker(mut self, policy: AutomationWorkerPolicy) -> Self {
        self.automation_worker = policy;
        self
    }

    fn worker_site(&self) -> ProtocolResult<WorkerSite> {
        let policy = &self.automation_worker;
        if !policy.enabled {
            return Ok(WorkerSite::Off);
        }
        if policy.placement == Some(WorkerPlacement::Server) {
            return Ok(WorkerSite::Server);
        }
        let capable = self
            .target_controller()?
            .filter(|record| record.automation_worker.is_some());
        Ok(match (capable, policy.placement) {
            (Some(record), _) => WorkerSite::Controller(Box::new(record)),
            (None, Some(WorkerPlacement::TaskImage)) => WorkerSite::Nowhere,
            (None, _) => WorkerSite::Server,
        })
    }

    /// Whether the server must run the automation worker as its child now.
    ///
    /// When it takes over from a controller, it waits until that controller
    /// gave the worker's credential back, which it does once the worker is
    /// gone, or until no script of that worker can still run
    /// ([`LEFT_WORKER_LIMIT`]).
    pub fn server_runs_automation_worker(&self) -> ProtocolResult<bool> {
        self.server_may_run_worker(&mut self.lock_worker_gate())
    }

    fn server_may_run_worker(&self, gate: &mut WorkerGate) -> ProtocolResult<bool> {
        if !matches!(self.worker_site()?, WorkerSite::Server)
            || self.automation_worker.server_problem.is_some()
        {
            return Ok(false);
        }
        let now = self.control.now();
        // One that cannot be read may be a live worker's too.
        if !matches!(
            self.credentials.observer_worker_session_controller(),
            Ok(None)
        ) {
            gate.left_at.get_or_insert(now);
        }
        Ok(gate
            .left_at
            .is_none_or(|left| now - left >= LEFT_WORKER_LIMIT))
    }

    pub(crate) fn lock_worker_gate(&self) -> MutexGuard<'_, WorkerGate> {
        self.worker_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A new key for the server's own worker, shown this once; the key
    /// issued before stops working and its runs are lost. `None` when the
    /// server must not run the worker.
    pub fn issue_observer_worker_key(&self) -> Option<BearerToken> {
        let mut gate = self.lock_worker_gate();
        match self.server_may_run_worker(&mut gate) {
            Ok(true) => {}
            Ok(false) => return None,
            Err(error) => {
                tracing::warn!(%error, "automations: cannot tell where the worker runs");
                return None;
            }
        }
        gate.left_at = None;
        let key = self.observer_worker_key.issue();
        if let Err(error) = self.credentials.clear_observer_worker_session() {
            tracing::warn!(%error, "automations: cannot clear the controller worker credential");
        }
        self.lose_runs_of_ended_worker();
        Some(key)
    }

    /// Ends the key of the server's own worker once its process is gone:
    /// only then a controller may start one.
    pub fn retire_observer_worker_key(&self) {
        let _gate = self.lock_worker_gate();
        if self.observer_worker_key.is_active() {
            self.observer_worker_key.revoke();
            self.lose_runs_of_ended_worker();
        }
    }

    pub(crate) fn lose_runs_of_ended_worker(&self) {
        if let Err(error) = self.lose_worker_runs() {
            tracing::warn!(%error, "automations: cannot end the runs of the replaced worker");
        }
    }

    /// Whether the worker is the one of the controller `controller_id`.
    pub(crate) fn controller_runs_automation_worker(
        &self,
        controller_id: &str,
    ) -> ProtocolResult<bool> {
        Ok(matches!(
            self.worker_site()?,
            WorkerSite::Controller(record) if record.controller_id == controller_id
        ))
    }

    /// The worker the controller `controller_id` must keep running: none
    /// while no task image is published, somebody else runs it, or the
    /// server's own worker is not gone yet. When the state cannot be read
    /// the last answer stands, so a passing error ends no healthy worker.
    pub(crate) fn wanted_automation_worker(
        &self,
        controller_id: &str,
    ) -> Option<WantedAutomationWorker> {
        let mut gate = self.lock_worker_gate();
        match self.read_wanted_worker(controller_id) {
            Ok(wanted) => {
                gate.last_wanted = wanted
                    .clone()
                    .map(|wanted| (controller_id.to_string(), wanted));
                wanted
            }
            Err(error) => {
                tracing::warn!(%error, "automations: cannot tell which worker is wanted");
                gate.last_wanted
                    .as_ref()
                    .filter(|(controller, _)| controller == controller_id)
                    .map(|(_, wanted)| wanted.clone())
            }
        }
    }

    fn read_wanted_worker(
        &self,
        controller_id: &str,
    ) -> ProtocolResult<Option<WantedAutomationWorker>> {
        if self.observer_worker_key.is_active()
            || !self.controller_runs_automation_worker(controller_id)?
        {
            return Ok(None);
        }
        Ok(self
            .published_task_image(RuntimeKind::Runner)?
            .map(|published| WantedAutomationWorker {
                image: published.record.image,
            }))
    }

    /// Why no automation script may run now; `None` when scripts may run.
    /// While it says something no run falls due, nothing is claimed and
    /// nothing counts as a failure. A store error is logged and holds
    /// nothing back.
    pub(crate) fn automation_hold(&self) -> Option<String> {
        self.logged_worker_site()
            .and_then(|site| self.hold_at(&site))
    }

    /// What the owner must know of the automation worker: why scripts wait,
    /// else why the controller's worker does not run.
    pub(crate) fn automation_worker_problem(&self) -> Option<String> {
        let site = self.logged_worker_site()?;
        self.hold_at(&site).or(match site {
            WorkerSite::Controller(record) => record
                .automation_worker
                .and_then(|report| report.problem)
                .map(|problem| format!("the automation worker does not run: {problem}")),
            _ => None,
        })
    }

    fn logged_worker_site(&self) -> Option<WorkerSite> {
        self.worker_site()
            .inspect_err(|error| {
                tracing::warn!(%error, "automations: cannot tell where the worker runs");
            })
            .ok()
    }

    fn hold_at(&self, site: &WorkerSite) -> Option<String> {
        match site {
            WorkerSite::Off => None,
            WorkerSite::Server => self.automation_worker.server_problem.clone(),
            WorkerSite::Nowhere => Some(NO_CAPABLE_CONTROLLER.to_string()),
            WorkerSite::Controller(_) => {
                (!self.task_image_published()).then(|| TASK_IMAGE_MISSING.to_string())
            }
        }
    }
}

/// `report` as the server keeps it: its problem is shown to the owner, so
/// it is one bounded line without control characters.
pub(crate) fn stored_worker_report(report: AutomationWorkerReport) -> AutomationWorkerReport {
    AutomationWorkerReport {
        problem: report.problem.map(|problem| {
            without_unsafe_chars(&problem)
                .chars()
                .take(MAX_WORKER_PROBLEM)
                .collect()
        }),
    }
}
