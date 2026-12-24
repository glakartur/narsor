//! Where the automation worker — the program that runs the automations'
//! scripts — runs, and why scripts wait when it cannot.
//!
//! | The controller that starts tasks | Worker |
//! | --- | --- |
//! | reports that it can run the worker | the controller's, from the published image of `runtime-automation` |
//! | does not (process mode, an older controller, none yet) | the server's child process |
//!
//! `server.observer.placement` overrides the table
//! ([`AutomationWorkerPolicy::placement`]). The answer is read at every use,
//! so a controller that changes what it reports moves the worker without a
//! restart of the server.
//!
//! Scripts of a controller's worker wait ([`ProtocolService::automation_hold`]),
//! and nothing counts as a failure, while
//!
//! 1. `runtime-automation` is not published;
//! 2. the worker is too old to say whether it has the secrets the runtime
//!    declares: its claim has no body;
//! 3. the worker says that a secret has no value or that it cannot prepare
//!    its environment, the `start` scripts of the components included.
//!
//! A claim is decided from its own body. The queue views, the schedule and
//! the sleep verdict use the last claim of the current worker
//! ([`WorkerClaim`]); without one — the worker is new, or the server
//! started again — they hold nothing back, and the next claim decides.
//!
//! A controller's worker also gets no script of an approved catalogue version
//! while it runs from another definition than that version has
//! ([`ProtocolService::hold_of_definition`]): after an activation, the old
//! worker must not run a new script. Only the claims wait for this. Runs still
//! fall due and keep the instance awake, because the controller replaces the
//! worker by itself.

use std::sync::{MutexGuard, PoisonError};

use chrono::{DateTime, Duration, Utc};
use narsor_protocol::controller::{
    AutomationWorkerComponent, AutomationWorkerReport, ImageCapability, ObserverClaimRequest,
    RuntimeKind, TaskImageRecord, WantedAutomationWorker,
};
use narsor_protocol::display::without_unsafe_chars;

use crate::catalogue::CatalogueSnapshot;
use crate::controller_protocol::credentials::{BearerToken, ControllerRecord};
use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::domain::is_reference_name;

/// Why scripts wait before the first publication of `runtime-automation`.
pub(crate) const AUTOMATION_RUNTIME_MISSING: &str =
    "runtime-automation is not published: automation scripts wait. Build and publish it with \
     `narsor-cli image build --runtime automation`";

/// Why scripts wait for a worker that does not say what it has.
const WORKER_TOO_OLD: &str = "the automation worker is older than this server and cannot get the \
     secrets of runtime-automation: automation scripts wait. Update the controller \
     to the version of the server";

/// The Kubernetes Secret with the values of the automations' secrets.
const KUBERNETES_SECRET: &str = "narsor-observer-secrets";

/// Most missing secrets named to the owner.
const MAX_MISSING_SECRETS: usize = 20;

/// Why scripts wait when the configured placement has no controller for it.
const NO_CAPABLE_CONTROLLER: &str = "server.observer.placement is 'task_image', but the \
     controller cannot run the automation worker: automation scripts wait. Remove the setting, \
     or use a controller that runs task images";

/// Why the worker of a controller gets no script of the active version.
const WORKER_OF_OTHER_DEFINITION: &str = "the automation worker does not run from the \
     runtime-automation of the active catalogue version: automation scripts wait until the \
     controller has replaced it";

/// Longest problem of the worker kept from a controller's report, in
/// characters. The end of the output of a `start` script must fit.
const MAX_WORKER_PROBLEM: usize = 1500;

/// Who runs the automation worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerPlacement {
    /// The server, as its child process.
    Server,
    /// The controller, from the published image of `runtime-automation`.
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

/// What the worker of a controller said in a claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkerClaim {
    /// The worker, as its credential names it: what an earlier one said
    /// means nothing.
    incarnation: String,
    /// The body of the claim, cleaned; `None` from a worker older than the
    /// body.
    body: Option<ObserverClaimRequest>,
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
    /// while `runtime-automation` is not published, somebody else runs it, or the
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
        let catalogue = self.catalogue();
        let Some(published) = self.image_record(&catalogue, RuntimeKind::Automation)? else {
            return Ok(None);
        };
        Ok(Some(WantedAutomationWorker {
            components: AutomationWorkerComponent::of_record(&published.record),
            image: published.record.image,
            start: catalogue
                .start_manifests(RuntimeKind::Automation)
                .map_err(|error| ProtocolError::Internal(error.to_string()))?,
            version: catalogue.version().map(|version| version.id().clone()),
        }))
    }

    /// Why no automation script may run now; `None` when scripts may run.
    /// While it says something no run falls due, nothing is claimed and
    /// nothing counts as a failure. A store error is logged and holds
    /// nothing back.
    pub(crate) fn automation_hold(&self, catalogue: &CatalogueSnapshot) -> Option<String> {
        self.logged_worker_site()
            .and_then(|site| self.hold_at(catalogue, &site, self.last_worker_claim().as_ref()))
    }

    /// Notes what the worker that holds the current credential says in a
    /// claim, for the views, and returns why this claim gets no run. The
    /// caller holds the worker gate, so the credential does not change.
    pub(crate) fn hold_of_claim(
        &self,
        catalogue: &CatalogueSnapshot,
        body: Option<&ObserverClaimRequest>,
    ) -> Option<String> {
        let site = self.logged_worker_site()?;
        // The server's own worker gets nothing of a runtime.
        let claim = self
            .current_worker_incarnation()
            .filter(|_| matches!(site, WorkerSite::Controller(_)))
            .map(|incarnation| WorkerClaim {
                incarnation,
                body: body.map(cleaned_claim),
            });
        let hold = self.hold_at(catalogue, &site, claim.as_ref());
        *self.lock_worker_claim() = claim;
        hold
    }

    /// Why the worker that holds the current credential gets no script of
    /// `catalogue`: it was created from another definition than that version
    /// has. Without a version, and for the server's own worker, which runs
    /// from no definition, there is no reason. What cannot be read counts as
    /// another definition: the next claim looks again.
    pub(crate) fn hold_of_definition(&self, catalogue: &CatalogueSnapshot) -> Option<String> {
        if self.observer_worker_key.is_active() {
            return None;
        }
        let other = match catalogue.automation_worker_definition() {
            Ok(None) => false,
            Ok(Some(definition)) => self
                .credentials
                .observer_worker_session_lacks(definition)
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "automations: cannot read the worker credential");
                    true
                }),
            Err(error) => {
                tracing::warn!(%error, "automations: cannot read runtime-automation of the active version");
                true
            }
        };
        other.then(|| WORKER_OF_OTHER_DEFINITION.to_string())
    }

    /// What the current worker said in its last claim.
    fn last_worker_claim(&self) -> Option<WorkerClaim> {
        let claim = self.lock_worker_claim().clone()?;
        (self.current_worker_incarnation()? == claim.incarnation).then_some(claim)
    }

    fn current_worker_incarnation(&self) -> Option<String> {
        self.credentials
            .observer_worker_session_incarnation()
            .inspect_err(|error| {
                tracing::warn!(%error, "automations: cannot read the worker credential");
            })
            .ok()
            .flatten()
    }

    fn lock_worker_claim(&self) -> MutexGuard<'_, Option<WorkerClaim>> {
        self.worker_claim
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// What the owner must know of the automation worker: why scripts wait,
    /// else why the controller's worker does not run, else that it runs from
    /// another definition than the active one.
    pub(crate) fn automation_worker_problem(
        &self,
        catalogue: &CatalogueSnapshot,
    ) -> Option<String> {
        let site = self.logged_worker_site()?;
        let hold = self.hold_at(catalogue, &site, self.last_worker_claim().as_ref());
        hold.or(match site {
            WorkerSite::Controller(record) => record
                .automation_worker
                .and_then(|report| report.problem)
                .map(|problem| format!("the automation worker does not run: {problem}"))
                .or_else(|| self.hold_of_definition(catalogue)),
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

    /// Why scripts wait with the worker at `site` that said `claim` last.
    fn hold_at(
        &self,
        catalogue: &CatalogueSnapshot,
        site: &WorkerSite,
        claim: Option<&WorkerClaim>,
    ) -> Option<String> {
        match site {
            WorkerSite::Off => None,
            WorkerSite::Server => self.automation_worker.server_problem.clone(),
            WorkerSite::Nowhere => Some(NO_CAPABLE_CONTROLLER.to_string()),
            WorkerSite::Controller(controller) => {
                match self.image_record(catalogue, RuntimeKind::Automation) {
                    Ok(None) => Some(AUTOMATION_RUNTIME_MISSING.to_string()),
                    Ok(Some(published)) => {
                        hold_of_worker(&published.record, claim?.body.as_ref(), controller)
                    }
                    Err(error) => {
                        tracing::warn!(%error, "automations: cannot read the published runtime");
                        None
                    }
                }
            }
        }
    }
}

/// Why the worker of `controller`, running `record`, can run no script now,
/// from the `body` of its claim.
fn hold_of_worker(
    record: &TaskImageRecord,
    body: Option<&ObserverClaimRequest>,
    controller: &ControllerRecord,
) -> Option<String> {
    let Some(body) = body else {
        return (!AutomationWorkerComponent::of_record(record).is_empty())
            .then(|| WORKER_TOO_OLD.to_string());
    };
    let kubernetes = matches!(
        controller.image_capability,
        Some(ImageCapability::Registry { .. })
    );
    let shown = body.missing_secrets.iter().take(MAX_MISSING_SECRETS);
    let mut reasons: Vec<String> = shown
        .map(|name| {
            let step = if kubernetes {
                format!("add the key '{name}' to the Secret '{KUBERNETES_SECRET}'")
            } else {
                format!("store it with `narsor-cli secret set {name} --runtime automation`")
            };
            format!("the secret '{name}' of runtime-automation has no value: {step}")
        })
        .collect();
    let more = body.missing_secrets.len().saturating_sub(reasons.len());
    if more > 0 {
        reasons.push(format!("{more} more secrets have no value"));
    }
    if let Some(problem) = &body.problem {
        reasons.push(format!("runtime-automation cannot be prepared: {problem}"));
    }
    (!reasons.is_empty()).then(|| format!("automation scripts wait: {}", reasons.join("; ")))
}

/// `body` as the server keeps and shows it: names and text of a remote
/// party. A name that cannot be a secret's still counts as missing.
fn cleaned_claim(body: &ObserverClaimRequest) -> ObserverClaimRequest {
    ObserverClaimRequest {
        missing_secrets: body
            .missing_secrets
            .iter()
            .map(|name| {
                if is_reference_name(name) {
                    name.clone()
                } else {
                    "(unreadable name)".to_string()
                }
            })
            .collect(),
        problem: body.problem.as_deref().map(shown_problem),
    }
}

/// `problem` of a remote party as the owner sees it: one bounded line
/// without control characters.
fn shown_problem(problem: &str) -> String {
    without_unsafe_chars(problem)
        .chars()
        .take(MAX_WORKER_PROBLEM)
        .collect()
}

/// `report` as the server keeps it.
pub(crate) fn stored_worker_report(report: AutomationWorkerReport) -> AutomationWorkerReport {
    AutomationWorkerReport {
        problem: report.problem.as_deref().map(shown_problem),
    }
}
