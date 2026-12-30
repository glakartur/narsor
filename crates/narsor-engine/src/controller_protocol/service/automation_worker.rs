//! Where the automation workers — the programs that run the automations'
//! scripts — run, and why scripts wait when they cannot.
//!
//! | The controller that starts tasks | Workers |
//! | --- | --- |
//! | reports that it can run workers | the controller's: one for each automation runtime with a published image that runs at least one automation |
//! | does not (process mode, an older controller, none yet) | one child process of the server, for every script |
//!
//! `server.observer.placement` overrides the table
//! ([`AutomationWorkerPolicy::placement`]). The answer is read at every use,
//! so a controller that changes what it reports moves the workers without a
//! restart of the server.
//!
//! A controller runs one worker for the owner's `runtime-automation` and one
//! for each catalog set whose automation runtime has an image. A script runs
//! in the worker of [`CatalogueSnapshot::automation_runtime_of`] its
//! automation: a set without an automation image runs its scripts in the
//! owner's worker. That one rule decides what a worker claims, which
//! results and ends it may report ([`WorkerScope`]) and which scripts its
//! holds keep back.
//!
//! Scripts of a controller's worker wait ([`ProtocolService::automation_holds`]),
//! and nothing counts as a failure, while
//!
//! 1. its runtime is not published;
//! 2. the worker is too old to say whether it has the secrets the runtime
//!    declares: its claim has no body;
//! 3. the worker says that a secret has no value or that it cannot prepare
//!    its environment, the `start` scripts of the components included.
//!
//! A claim is decided from its own body. The queue views, the schedule and
//! the sleep verdict use the last claim of the current worker of each
//! runtime ([`WorkerClaim`]); without one — the worker is new, or the
//! server started again — they hold nothing back, and the next claim
//! decides.
//!
//! A controller's worker also gets no script of an approved catalogue version
//! while it runs from another definition than that version has for its
//! runtime ([`ProtocolService::hold_of_definition`]): after an activation, the
//! old worker must not run a new script. Only the claims wait for this. Runs
//! still fall due and keep the instance awake, because the controller
//! replaces the worker by itself.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{MutexGuard, PoisonError};

use chrono::{DateTime, Duration, Utc};
use narsor_protocol::controller::{
    AutomationWorkerComponent, AutomationWorkerReport, ImageCapability, ObserverClaimRequest,
    RuntimeKey, RuntimeKind, TaskImageRecord, WantedAutomationWorker,
};
use narsor_protocol::display::without_unsafe_chars;

use crate::catalogue::CatalogueSnapshot;
use crate::controller_protocol::credentials::{BearerToken, ControllerRecord};
use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::domain::is_reference_name;
use crate::observers::ActiveRun;

/// Why the scripts of the automation runtime `key` wait before its first
/// publication.
pub(crate) fn runtime_missing(key: &RuntimeKey) -> String {
    format!(
        "{key} is not published: automation scripts wait. Approve a catalogue with it: \
         `narsor-cli catalog approve`"
    )
}

/// Why scripts wait for a worker of `key` that does not say what it has.
fn worker_too_old(key: &RuntimeKey) -> String {
    format!(
        "the automation worker is older than this server and cannot get the secrets of \
         {key}: automation scripts wait. Update the controller to the version of the server"
    )
}

/// The Kubernetes Secret with the values of the automations' secrets.
const KUBERNETES_SECRET: &str = "narsor-observer-secrets";

/// Most missing secrets named to the owner.
const MAX_MISSING_SECRETS: usize = 20;

/// Why scripts wait when the configured placement has no controller for it.
const NO_CAPABLE_CONTROLLER: &str = "server.observer.placement is 'task_image', but the \
     controller cannot run the automation worker: automation scripts wait. Remove the setting, \
     or use a controller that runs task images";

/// Why the worker of `key` of a controller gets no script of the active
/// version.
fn worker_of_other_definition(key: &RuntimeKey) -> String {
    format!(
        "the automation worker does not run from the {key} of the active catalogue version: \
         automation scripts wait until the controller has replaced it"
    )
}

/// The worker of `key`, as the owner reads of it.
fn worker_name(key: &RuntimeKey) -> String {
    match key.set() {
        None => "the automation worker".to_string(),
        Some(_) => format!("the automation worker of {key}"),
    }
}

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

/// What the hand-over of the workers between the server and a controller
/// remembers.
#[derive(Debug, Default)]
pub(crate) struct WorkerGate {
    /// Since when a controller's worker may outlive its right to run.
    pub(crate) left_at: Option<DateTime<Utc>>,
    /// The workers a controller was told to run last.
    last_wanted: Option<(String, WantedWorkers)>,
}

/// The workers the server wants a controller to run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WantedWorkers {
    /// The worker of the owner's `runtime-automation`.
    pub(crate) owner: Option<WantedAutomationWorker>,
    /// The worker of each set's automation runtime, by set prefix.
    pub(crate) sets: BTreeMap<String, WantedAutomationWorker>,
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

/// Which runs a worker claims, and may report the result and the end of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerScope {
    /// The server's own worker: every run.
    Every,
    /// A controller's worker of one automation runtime: the runs of that
    /// runtime only.
    Runtime(RuntimeKey),
}

impl WorkerScope {
    /// Whether this worker runs the scripts of `automation` in `catalogue`.
    pub fn takes(&self, catalogue: &CatalogueSnapshot, automation: &str) -> bool {
        match self {
            Self::Every => true,
            Self::Runtime(key) => catalogue.automation_runtime_of(automation) == *key,
        }
    }

    /// Whether `run`, a run of `automation` in progress, is this worker's
    /// to report and to lose: the runtime that claimed it decides, not the
    /// one `catalogue` gives the automation now. A run from before that was
    /// recorded falls back to [`Self::takes`].
    pub fn owns(&self, catalogue: &CatalogueSnapshot, automation: &str, run: &ActiveRun) -> bool {
        match (self, &run.runtime) {
            (Self::Every, _) => true,
            (Self::Runtime(key), Some(claimed)) => claimed == key,
            (Self::Runtime(_), None) => self.takes(catalogue, automation),
        }
    }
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
            self.credentials.observer_worker_session_controllers(),
            Ok(controllers) if controllers.is_empty()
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
        if let Err(error) = self.credentials.clear_observer_worker_sessions() {
            tracing::warn!(%error, "automations: cannot clear the controller worker credentials");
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

    /// Ends the runs in progress of every worker: the server's worker, or
    /// all of a controller, is gone.
    pub(crate) fn lose_runs_of_ended_worker(&self) {
        if let Err(error) = self.lose_worker_runs(&WorkerScope::Every) {
            tracing::warn!(%error, "automations: cannot end the runs of the replaced worker");
        }
    }

    /// Whether the workers are the ones of the controller `controller_id`.
    pub(crate) fn controller_runs_automation_worker(
        &self,
        controller_id: &str,
    ) -> ProtocolResult<bool> {
        Ok(matches!(
            self.worker_site()?,
            WorkerSite::Controller(record) if record.controller_id == controller_id
        ))
    }

    /// The workers the controller `controller_id` must keep running: one for
    /// each automation runtime with a published image that runs at least one
    /// automation; none while somebody
    /// else runs them, or the server's own worker is not gone yet. When the
    /// state cannot be read the last answer stands, so a passing error ends
    /// no healthy worker.
    pub(crate) fn wanted_automation_workers(&self, controller_id: &str) -> WantedWorkers {
        let mut gate = self.lock_worker_gate();
        match self.read_wanted_workers(controller_id) {
            Ok(wanted) => {
                gate.last_wanted = Some((controller_id.to_string(), wanted.clone()));
                wanted
            }
            Err(error) => {
                tracing::warn!(%error, "automations: cannot tell which workers are wanted");
                gate.last_wanted
                    .as_ref()
                    .filter(|(controller, _)| controller == controller_id)
                    .map(|(_, wanted)| wanted.clone())
                    .unwrap_or_default()
            }
        }
    }

    fn read_wanted_workers(&self, controller_id: &str) -> ProtocolResult<WantedWorkers> {
        let mut wanted = WantedWorkers::default();
        if self.observer_worker_key.is_active()
            || !self.controller_runs_automation_worker(controller_id)?
        {
            return Ok(wanted);
        }
        let catalogue = self.catalogue();
        let Some(version) = catalogue.version() else {
            return Ok(wanted);
        };
        let in_use: BTreeSet<RuntimeKey> = catalogue
            .automations()
            .automations
            .keys()
            .map(|name| catalogue.automation_runtime_of(name))
            .collect();
        for key in version.runtimes_with_image(RuntimeKind::Automation) {
            if !in_use.contains(&key) {
                continue;
            }
            let Some(published) = catalogue.image(&key) else {
                continue;
            };
            let worker = WantedAutomationWorker {
                components: AutomationWorkerComponent::of_record(&published.record),
                image: published.record.image,
                start: catalogue
                    .start_manifests(&key)
                    .map_err(|error| ProtocolError::Internal(error.to_string()))?,
                script_secrets: Some(catalogue.automation_secrets(&key)),
                version: Some(version.id().clone()),
            };
            match key.set() {
                None => wanted.owner = Some(worker),
                Some(prefix) => {
                    wanted.sets.insert(prefix.to_string(), worker);
                }
            }
        }
        Ok(wanted)
    }

    /// The automation runtimes whose scripts may be run: the owner's and
    /// each one with an image in `catalogue`.
    fn automation_runtimes(catalogue: &CatalogueSnapshot) -> Vec<RuntimeKey> {
        let mut keys = vec![RuntimeKey::owner(RuntimeKind::Automation)];
        if let Some(version) = catalogue.version() {
            keys.extend(
                version
                    .runtimes_with_image(RuntimeKind::Automation)
                    .into_iter()
                    .filter(|key| !key.is_owner()),
            );
        }
        keys
    }

    /// Why no script of each automation runtime of `catalogue` (the owner's
    /// and those of the sets with an image) may run now; `None` for a
    /// runtime whose scripts may run. While it says something none of
    /// those runs falls due, nothing is claimed and nothing counts as a
    /// failure. A store error is logged and holds nothing back.
    pub(crate) fn automation_holds(
        &self,
        catalogue: &CatalogueSnapshot,
    ) -> BTreeMap<RuntimeKey, Option<String>> {
        let site = self.logged_worker_site();
        Self::automation_runtimes(catalogue)
            .into_iter()
            .map(|key| {
                let hold = site.as_ref().and_then(|site| {
                    self.hold_at(catalogue, site, &key, self.last_worker_claim(&key).as_ref())
                });
                (key, hold)
            })
            .collect()
    }

    /// Notes what the worker of `key` that holds the current credential says
    /// in a claim, for the views, and returns why this claim gets no run.
    /// The caller holds the worker gate, so the credential does not change.
    pub(crate) fn hold_of_claim(
        &self,
        catalogue: &CatalogueSnapshot,
        key: &RuntimeKey,
        body: Option<&ObserverClaimRequest>,
    ) -> Option<String> {
        let site = self.logged_worker_site()?;
        let claim = self
            .current_worker_incarnation(key)
            .filter(|_| matches!(site, WorkerSite::Controller(_)))
            .map(|incarnation| WorkerClaim {
                incarnation,
                body: body.map(cleaned_claim),
            });
        let hold = self.hold_at(catalogue, &site, key, claim.as_ref());
        let mut claims = self.lock_worker_claims();
        match claim {
            Some(claim) => claims.insert(key.clone(), claim),
            None => claims.remove(key),
        };
        hold
    }

    /// Forgets what the workers of the controllers said: the server's own
    /// worker claims.
    pub(crate) fn forget_worker_claims(&self) {
        self.lock_worker_claims().clear();
    }

    /// Why the worker of `key` that holds the current credential gets no
    /// script of `catalogue`: it was created from another definition than
    /// that version has for its runtime. Without a version, and for the
    /// server's own worker, which runs from no definition, there is no
    /// reason. What cannot be read counts as another definition: the next
    /// claim looks again.
    pub(crate) fn hold_of_definition(
        &self,
        catalogue: &CatalogueSnapshot,
        key: &RuntimeKey,
    ) -> Option<String> {
        if self.observer_worker_key.is_active() {
            return None;
        }
        let other = match catalogue.automation_worker_definition(key) {
            Ok(None) => false,
            Ok(Some(definition)) => self
                .credentials
                .observer_worker_session_lacks(key, definition)
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "automations: cannot read the worker credential");
                    true
                }),
            Err(error) => {
                tracing::warn!(%error, runtime = %key, "automations: cannot read the automation runtime of the active version");
                true
            }
        };
        other.then(|| worker_of_other_definition(key))
    }

    /// What the current worker of `key` said in its last claim.
    fn last_worker_claim(&self, key: &RuntimeKey) -> Option<WorkerClaim> {
        let claim = self.lock_worker_claims().get(key).cloned()?;
        (self.current_worker_incarnation(key)? == claim.incarnation).then_some(claim)
    }

    fn current_worker_incarnation(&self, key: &RuntimeKey) -> Option<String> {
        self.credentials
            .observer_worker_session_incarnation(key)
            .inspect_err(|error| {
                tracing::warn!(%error, "automations: cannot read the worker credential");
            })
            .ok()
            .flatten()
    }

    fn lock_worker_claims(&self) -> MutexGuard<'_, BTreeMap<RuntimeKey, WorkerClaim>> {
        self.worker_claims
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// What the owner must know of the workers that run the scripts of
    /// `automations` (of the owner's worker when there are none): why
    /// scripts wait, else why the controller's worker does not run, else
    /// that it runs from another definition than the active one. The first
    /// worker with a problem tells it.
    pub(crate) fn automation_worker_problem(
        &self,
        catalogue: &CatalogueSnapshot,
        automations: &[String],
    ) -> Option<String> {
        let site = self.logged_worker_site()?;
        let mut keys: Vec<RuntimeKey> = automations
            .iter()
            .map(|automation| catalogue.automation_runtime_of(automation))
            .collect();
        if keys.is_empty() {
            keys.push(RuntimeKey::owner(RuntimeKind::Automation));
        }
        keys.sort();
        keys.dedup();
        keys.iter().find_map(|key| {
            let hold = self.hold_at(catalogue, &site, key, self.last_worker_claim(key).as_ref());
            hold.or_else(|| match &site {
                WorkerSite::Controller(record) => worker_report(record, key)
                    .and_then(|report| report.problem.clone())
                    .map(|problem| format!("{} does not run: {problem}", worker_name(key)))
                    .or_else(|| self.hold_of_definition(catalogue, key)),
                _ => None,
            })
        })
    }

    fn logged_worker_site(&self) -> Option<WorkerSite> {
        self.worker_site()
            .inspect_err(|error| {
                tracing::warn!(%error, "automations: cannot tell where the worker runs");
            })
            .ok()
    }

    /// Why the scripts of `key` wait with the worker at `site` that said
    /// `claim` last.
    fn hold_at(
        &self,
        catalogue: &CatalogueSnapshot,
        site: &WorkerSite,
        key: &RuntimeKey,
        claim: Option<&WorkerClaim>,
    ) -> Option<String> {
        match site {
            WorkerSite::Off => None,
            WorkerSite::Server => self.automation_worker.server_problem.clone(),
            WorkerSite::Nowhere => Some(NO_CAPABLE_CONTROLLER.to_string()),
            WorkerSite::Controller(controller) => {
                let Some(published) = catalogue.image(key) else {
                    return Some(runtime_missing(key));
                };
                hold_of_worker(key, &published.record, claim?.body.as_ref(), controller)
            }
        }
    }
}

/// What `controller` said in its last heartbeat of its worker of `key`.
fn worker_report<'a>(
    controller: &'a ControllerRecord,
    key: &RuntimeKey,
) -> Option<&'a AutomationWorkerReport> {
    match key.set() {
        None => controller.automation_worker.as_ref(),
        Some(prefix) => controller.set_automation_workers.get(prefix),
    }
}

/// Why the worker of `key` of `controller`, running `record`, can run no
/// script now, from the `body` of its claim.
fn hold_of_worker(
    key: &RuntimeKey,
    record: &TaskImageRecord,
    body: Option<&ObserverClaimRequest>,
    controller: &ControllerRecord,
) -> Option<String> {
    let Some(body) = body else {
        return (!AutomationWorkerComponent::of_record(record).is_empty())
            .then(|| worker_too_old(key));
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
            format!("the secret '{name}' of {key} has no value: {step}")
        })
        .collect();
    let more = body.missing_secrets.len().saturating_sub(reasons.len());
    if more > 0 {
        reasons.push(format!("{more} more secrets have no value"));
    }
    if let Some(problem) = &body.problem {
        reasons.push(format!("{key} cannot be prepared: {problem}"));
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
