//! Records of catalogue automations: the runtime record of one (queue,
//! automation) pair (with its run in progress), the execution errors of its
//! runs and the entries of observer queues.
//!
//! Everything here is plain data. What a queue or an automation does comes
//! from the catalogue ([`crate::automations`]); this module keeps only what
//! the schedule learns at run time. The durable layout and the locks live
//! in [`super::store`]; the scheduling and the effect routes that mutate
//! these records belong to the control-plane service.
//!
//! Every field added after version 1 of a record carries `#[serde(default)]`,
//! so a record written by an older build still loads. Enums that a client may
//! read end in an `Unrecognized` fallback that this build never writes.

use super::{AutomationKey, ObserverError, Result, ScheduleConfig};
use crate::automations::HookPhase;
use crate::domain::observer_name::qualified_queue_name_problem;
use crate::domain::TaskId;
use chrono::{DateTime, Utc};
use narsor_catalog::digest::sha256_hex;
pub use narsor_protocol::controller::ObserverMode;
use narsor_protocol::controller::{
    GateWatch, GateWatchChoice, GateWatchVariable, OwnerRef, RuntimeKey,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Current schema version of [`AutomationRecord`].
pub const AUTOMATION_RECORD_VERSION: u32 = 1;
/// Current schema version of [`RunFailure`].
pub const RUN_FAILURE_VERSION: u32 = 1;
/// Current schema version of [`QueueEntry`].
pub const QUEUE_ENTRY_VERSION: u32 = 1;

/// Longest episode id of a queue entry.
pub const MAX_EPISODE_LEN: usize = 128;
/// Most params of a queue entry.
pub const MAX_ENTRY_PARAMS: usize = 64;
/// Most bytes of a queue entry's params, names and values together.
pub const MAX_ENTRY_PARAMS_BYTES: usize = 16 * 1024;

// ---------------------------------------------------------------------------
// Identifiers
// ---------------------------------------------------------------------------

/// The separator of the parts of a [`RunId`]: no queue or automation name
/// holds it, qualified or not. On the wire a run id is one path segment,
/// with the `/` of a qualified name percent-encoded.
const RUN_ID_SEPARATOR: char = '~';

/// One run of one (queue, automation) pair:
/// `{queue}~{automation}~{sequence}`, on the wire as that string.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RunId {
    /// The pair.
    pub key: AutomationKey,
    /// The run's sequence number within the pair, from 1.
    pub sequence: u64,
}

impl RunId {
    /// The run `sequence` of `key`.
    pub fn new(key: AutomationKey, sequence: u64) -> Self {
        Self { key, sequence }
    }

    /// Parses `{queue}~{automation}~{sequence}`.
    pub fn parse(value: &str) -> Result<Self> {
        let refusal = || ObserverError::invalid("run id", format!("'{value}' is not a run id"));
        let mut parts = value.split(RUN_ID_SEPARATOR);
        let (Some(queue), Some(automation), Some(sequence), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(refusal());
        };
        let key = AutomationKey::new(queue, automation).map_err(|_| refusal())?;
        if sequence.is_empty() || !sequence.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(refusal());
        }
        let sequence = sequence.parse().map_err(|_| refusal())?;
        Ok(Self::new(key, sequence))
    }
}

impl TryFrom<String> for RunId {
    type Error = ObserverError;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl From<RunId> for String {
    fn from(value: RunId) -> Self {
        value.to_string()
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}{RUN_ID_SEPARATOR}{}{RUN_ID_SEPARATOR}{}",
            self.key.queue, self.key.automation, self.sequence
        )
    }
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// The runtime record of a (queue, automation) pair
// ---------------------------------------------------------------------------

/// Where a (queue, automation) pair stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationState {
    /// Runs on the queue's schedule. `needs_attention` is a state of older
    /// builds (a run over the removed task limit): such a pair runs again.
    #[default]
    #[serde(alias = "needs_attention")]
    Active,
    /// Too many runs in a row failed (R16): stopped until the pair's
    /// catalogue definition changes.
    Error,
    /// A state from a newer build. Never written by this one.
    #[serde(other)]
    Unrecognized,
}

impl AutomationState {
    /// Whether the pair waits for a change of its catalogue definition.
    pub fn is_stopped(self) -> bool {
        matches!(self, Self::Error)
    }
}

/// The latest finished run, as the queue view shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRun {
    /// Its sequence number.
    pub sequence: u64,
    /// How it ended.
    pub status: RunStatus,
    /// When it ended.
    pub finished_at: DateTime<Utc>,
    /// Why it failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The run a worker claimed and did not report yet, as the pair's record
/// holds it. Nothing else of a run is stored unless it fails
/// ([`RunFailure`]); its input is built at the claim and handed to the
/// worker only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveRun {
    /// Sequence number within the pair, from 1.
    pub sequence: u64,
    /// The script phase it runs. Only a `check` run answers a gate.
    pub phase: HookPhase,
    /// `sha256:` digest of the script text it runs, as the catalogue held
    /// it at the claim.
    pub script_digest: String,
    /// The fingerprint of the pair's definition at the claim: what the
    /// pair stops with when this run stops it.
    #[serde(default)]
    pub definition_digest: String,
    /// When a worker claimed it.
    pub claimed_at: DateTime<Utc>,
    /// No result by then: the run is lost and its token stops working.
    pub deadline: DateTime<Utc>,
    /// `sha256:` digest of the run token.
    pub token_digest: String,
    /// The queue entry the run checks, for an `on_episodes` queue (one
    /// entry per run, R30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<RunEntry>,
    /// For an `out` run, the exit generation of the gate at the claim
    /// (`GateAutomation::exit_generation`): its end counts only for that
    /// exit. `None` for other runs and in a record from before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_generation: Option<u64>,
    /// The automation runtime whose worker claimed the run: only that
    /// worker may report it, and only its loss ends it, even after an
    /// activation gives the automation to another runtime. `None` in a
    /// record from before it: the active catalogue decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeKey>,
}

/// The queue entry one run checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunEntry {
    /// The entry's id, for the run's error (R23).
    pub entry_id: String,
    /// The task waiting at the gate.
    pub task_id: TaskId,
    /// The wait episode the entry is for: an answer of the run must name it.
    pub episode: String,
}

impl From<&QueueEntry> for RunEntry {
    fn from(entry: &QueueEntry) -> Self {
        Self {
            entry_id: entry.entry_id.clone(),
            task_id: entry.task_id.clone(),
            episode: entry.episode.clone(),
        }
    }
}

impl ActiveRun {
    /// The run's id within `key`.
    pub fn run_id(&self, key: &AutomationKey) -> RunId {
        RunId::new(key.clone(), self.sequence)
    }

    /// Whether the run passed its deadline at `now`: lost, its token spent.
    pub fn is_past_deadline(&self, now: DateTime<Utc>) -> bool {
        now >= self.deadline
    }
}

/// The durable runtime record of one (queue, automation) pair:
/// `observer-queues/automations/{queue}/{automation}/state.json`.
///
/// Created on the first pass that finds the pair in the catalogue, deleted
/// on a pass that finds it gone and no run in progress (R2). The
/// configuration is never here: the catalogue holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationRecord {
    /// Schema version, [`AUTOMATION_RECORD_VERSION`].
    pub record_version: u32,
    /// The pair.
    #[serde(flatten)]
    pub key: AutomationKey,
    /// When it was created.
    pub created_at: DateTime<Utc>,
    /// When it was last changed.
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
    /// Incremented by every save.
    #[serde(default)]
    pub revision: u64,
    /// Where it stands.
    #[serde(default)]
    pub state: AutomationState,
    /// The fingerprint of the pair's definition when it stopped
    /// (`needs_attention`, `error`): the queue file, `automation.yaml` and
    /// the `check` script ([`crate::automations::pair_definition_digest`]).
    /// A change of any of them puts it back on its schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_definition_digest: Option<String>,
    /// The state the last successful run returned, handed to the next one.
    #[serde(default)]
    pub script_state: Option<serde_json::Value>,
    /// Whether a run has succeeded since the record was created.
    #[serde(default)]
    pub first_run_done: bool,
    /// When the next scheduled run is due.
    #[serde(default)]
    pub next_run_at: Option<DateTime<Utc>>,
    /// Set when a scheduled run became due and no worker claimed it yet:
    /// the "run due" flag, and since when it is up.
    #[serde(default)]
    pub run_due_since: Option<DateTime<Utc>>,
    /// The ids of the queue entries still to check in the current round of
    /// an `on_episodes` queue, in order: each run takes the first (R30).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entry_round: Vec<String>,
    /// The scheduled run in progress (`check`), if any: at most one per
    /// pair.
    #[serde(default)]
    pub active_run: Option<ActiveRun>,
    /// The entry or exit script run in progress (`in`, `out`) for one
    /// queue entry, if any: at most one per pair, next to the scheduled
    /// run. It shares the pair's run sequence, but not its schedule, its
    /// round, its backoff or its failure count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_hook: Option<ActiveRun>,
    /// When a worker last claimed a run.
    #[serde(default)]
    pub last_claim_at: Option<DateTime<Utc>>,
    /// Sequence number of the latest run created; the next one is one more.
    #[serde(default)]
    pub last_run_sequence: u64,
    /// The latest finished run.
    #[serde(default)]
    pub last_run: Option<LastRun>,
    /// When a run of this pair for each queue entry (by id) last ended,
    /// whatever its outcome: what the queues view shows of an entry next to
    /// its newest error (R23). Holds the entries of the current round only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub entry_last_runs: BTreeMap<String, DateTime<Utc>>,
    /// Failed runs in a row since the last success.
    #[serde(default)]
    pub consecutive_failures: u32,
}

impl AutomationRecord {
    /// A new active record, due at once.
    pub fn new(key: AutomationKey, now: DateTime<Utc>) -> Self {
        Self {
            record_version: AUTOMATION_RECORD_VERSION,
            key,
            created_at: now,
            updated_at: None,
            revision: 0,
            state: AutomationState::Active,
            stopped_definition_digest: None,
            script_state: None,
            first_run_done: false,
            next_run_at: None,
            run_due_since: None,
            entry_round: Vec::new(),
            active_run: None,
            active_hook: None,
            last_claim_at: None,
            last_run_sequence: 0,
            last_run: None,
            entry_last_runs: BTreeMap::new(),
            consecutive_failures: 0,
        }
    }

    /// The pair's runs in progress: the scheduled one, then the hook one.
    pub fn runs_in_progress(&self) -> impl Iterator<Item = &ActiveRun> {
        [self.active_run.as_ref(), self.active_hook.as_ref()]
            .into_iter()
            .flatten()
    }

    /// The pair's run in progress with `sequence`, scheduled or hook.
    pub fn run_in_progress(&self, sequence: u64) -> Option<&ActiveRun> {
        self.runs_in_progress()
            .find(|active| active.sequence == sequence)
    }

    /// [`Self::run_in_progress`], to change it.
    pub fn run_in_progress_mut(&mut self, sequence: u64) -> Option<&mut ActiveRun> {
        [self.active_run.as_mut(), self.active_hook.as_mut()]
            .into_iter()
            .flatten()
            .find(|active| active.sequence == sequence)
    }

    /// Since when a scheduled run waits for a worker to claim it; `None`
    /// when none waits (a run in progress does not wait).
    pub fn waiting_for_claim_since(&self) -> Option<DateTime<Utc>> {
        self.run_due_since.filter(|_| self.active_run.is_none())
    }

    /// Whether a run waited for a claim past `schedule`'s next fire at
    /// `now`: no worker seems to be polling, which the queue views warn
    /// about.
    pub fn worker_missing(&self, schedule: &ScheduleConfig, now: DateTime<Utc>) -> bool {
        self.waiting_for_claim_since()
            .is_some_and(|since| now > schedule.next_after(since))
    }
}

// ---------------------------------------------------------------------------
// Runs
// ---------------------------------------------------------------------------

/// How a run ended, or that it did not yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Claimed by a worker; no result yet.
    #[default]
    Running,
    /// The script ended as the contract allows: exit 0 with a valid output
    /// document (an observer that creates tasks), or exit 0 or 1 (a run
    /// for a queue entry).
    Succeeded,
    /// The script exited with another code.
    Failed,
    /// The script ran past its time limit.
    TimedOut,
    /// The script exited 0 but its output broke the contract.
    InvalidOutput,
    /// The worker could not run the script (a missing secret, say).
    WorkerError,
    /// No result came before the run's deadline: the worker was lost. Not a
    /// failure of the script, so it does not count towards the error state.
    Lost,
    /// A status from a newer build. Never written by this one.
    #[serde(other)]
    Unrecognized,
}

impl RunStatus {
    /// The status as the wire and the files write it (`timed_out`, say).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::InvalidOutput => "invalid_output",
            Self::WorkerError => "worker_error",
            Self::Lost => "lost",
            Self::Unrecognized => "unrecognized",
        }
    }
}

/// The execution error of one run:
/// `observer-queues/automations/{queue}/{automation}/errors/{sequence:08}.json`.
///
/// Written only for a run that did not succeed (a failure, an invalid
/// output, a time-out, a worker error) or was lost. A successful run leaves
/// no file. The store keeps one error per level: the newest of the pair's
/// runs with no queue entry, and the newest of each queue entry still on
/// the pair's queue; a successful run of the level clears it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunFailure {
    /// Schema version, [`RUN_FAILURE_VERSION`].
    pub record_version: u32,
    /// The pair.
    #[serde(flatten)]
    pub key: AutomationKey,
    /// Sequence number of the run within the pair.
    pub sequence: u64,
    /// The script phase it ran.
    pub phase: HookPhase,
    /// `sha256:` digest of the script text it ran; empty when the script
    /// could not be read at the claim.
    #[serde(default)]
    pub script_digest: String,
    /// When a worker claimed it.
    pub claimed_at: DateTime<Utc>,
    /// When it ended (the result came, or it was found lost).
    pub finished_at: DateTime<Utc>,
    /// Why it ended so: never [`RunStatus::Running`] or
    /// [`RunStatus::Succeeded`].
    pub status: RunStatus,
    /// The script's exit code, when it exited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// What went wrong.
    pub error: String,
    /// The script's stdout as the worker sent it (masked, bounded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    /// The script's stderr as the worker sent it (masked, bounded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    /// The queue entry the run checked, for an `on_episodes` run. A newer
    /// error of the same entry replaces this one (R23).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
}

impl RunFailure {
    /// The run's id.
    pub fn run_id(&self) -> RunId {
        RunId::new(self.key.clone(), self.sequence)
    }

    /// The error of the `phase` run `sequence` of `key` whose script could
    /// not be read at the claim (`at`): a failed run with no script digest
    /// and no output.
    pub fn at_claim(
        key: &AutomationKey,
        phase: HookPhase,
        sequence: u64,
        entry: Option<&RunEntry>,
        at: DateTime<Utc>,
        error: impl Into<String>,
    ) -> Self {
        Self {
            record_version: RUN_FAILURE_VERSION,
            key: key.clone(),
            sequence,
            phase,
            script_digest: String::new(),
            claimed_at: at,
            finished_at: at,
            status: RunStatus::Failed,
            exit_code: None,
            error: error.into(),
            stdout: None,
            stderr: None,
            entry_id: entry.map(|entry| entry.entry_id.clone()),
        }
    }

    /// The error of the run `active` of `key` that ended at `finished_at`
    /// with `status`, with no output ([`Self::with_output`] adds it).
    pub fn for_run(
        key: &AutomationKey,
        active: &ActiveRun,
        finished_at: DateTime<Utc>,
        status: RunStatus,
        exit_code: Option<i32>,
        error: impl Into<String>,
    ) -> Self {
        Self {
            script_digest: active.script_digest.clone(),
            claimed_at: active.claimed_at,
            status,
            exit_code,
            ..Self::at_claim(
                key,
                active.phase,
                active.sequence,
                active.entry.as_ref(),
                finished_at,
                error,
            )
        }
    }

    /// The error with the script's stdout and stderr as the worker sent
    /// them.
    pub fn with_output(mut self, stdout: String, stderr: String) -> Self {
        self.stdout = Some(stdout);
        self.stderr = Some(stderr);
        self
    }
}

// ---------------------------------------------------------------------------
// Queue entries
// ---------------------------------------------------------------------------

/// One wait episode of a `decision` gate on an observer queue:
/// `observer-queues/entries/{entry_id}.json`.
///
/// Keyed by task and episode (KTD-4): one episode has one entry, and a new
/// episode of the same gate (a review loop) has a new one. The entry keeps
/// the task's owner; the queue is a catalogue queue. The entry holds what the
/// gate reported when the episode began: the rendered params and the
/// choices and variables an answer may use. It is never changed, only
/// created and removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEntry {
    /// Schema version, [`QUEUE_ENTRY_VERSION`].
    pub record_version: u32,
    /// [`queue_entry_id`] of the task and episode.
    pub entry_id: String,
    /// The task's owner: the namespace of the queue.
    pub owner: OwnerRef,
    /// The queue, as the gate's `watch` names it.
    pub queue: String,
    /// The task waiting at the gate.
    pub task_id: TaskId,
    /// The wait episode: the id of the gate's pending input request.
    pub episode: String,
    /// The workflow state of the gate.
    pub step: String,
    /// The gate's rendered params.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
    /// The gate's choices.
    #[serde(default)]
    pub choices: Vec<GateWatchChoice>,
    /// The variables an answer may give.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<GateWatchVariable>,
    /// When it was added: the episode's start as the control plane saw it.
    pub created_at: DateTime<Utc>,
}

impl QueueEntry {
    /// The entry of episode `episode` of the task `task_id` of `owner`,
    /// waiting at the gate `gate` reported.
    pub fn from_gate(
        owner: OwnerRef,
        task_id: TaskId,
        episode: impl Into<String>,
        gate: &GateWatch,
        now: DateTime<Utc>,
    ) -> Self {
        let episode = episode.into();
        Self {
            record_version: QUEUE_ENTRY_VERSION,
            entry_id: queue_entry_id(&task_id, &episode),
            owner,
            queue: gate.queue.clone(),
            task_id,
            episode,
            step: gate.step.clone(),
            params: gate.params.clone(),
            choices: gate.choices.clone(),
            variables: gate.variables.clone(),
            created_at: now,
        }
    }

    /// Whether the entry is in `owner`'s queue `queue`.
    pub fn is_in(&self, owner: &OwnerRef, queue: &str) -> bool {
        &self.owner == owner && self.queue == queue
    }

    /// Refuses an id that is not the entry's own, a bad queue name, an
    /// empty or oversized episode, or oversized params.
    pub fn validate(&self) -> Result<()> {
        let refusal = |reason: String| ObserverError::invalid("queue entry", reason);
        if self.entry_id != queue_entry_id(&self.task_id, &self.episode) {
            return Err(refusal(
                "the entry id does not match its task and episode".into(),
            ));
        }
        if let Some(reason) = qualified_queue_name_problem(&self.queue) {
            return Err(ObserverError::invalid("queue", reason));
        }
        if self.episode.is_empty()
            || self.episode.len() > MAX_EPISODE_LEN
            || self.episode.chars().any(char::is_control)
        {
            return Err(refusal(format!(
                "the episode must have 1-{MAX_EPISODE_LEN} characters and no control characters"
            )));
        }
        if self.step.is_empty() {
            return Err(refusal("the step must be named".into()));
        }
        let params_bytes: usize = self
            .params
            .iter()
            .map(|(name, value)| name.len() + value.len())
            .sum();
        if self.params.len() > MAX_ENTRY_PARAMS || params_bytes > MAX_ENTRY_PARAMS_BYTES {
            return Err(refusal(format!(
                "at most {MAX_ENTRY_PARAMS} params of {MAX_ENTRY_PARAMS_BYTES} bytes together"
            )));
        }
        Ok(())
    }
}

/// The id of the queue entry of `task_id` and `episode`: stable for the
/// pair, different for a new episode of the same task (AE3).
pub fn queue_entry_id(task_id: &TaskId, episode: &str) -> String {
    // A task id never holds a newline.
    sha256_hex(format!("{task_id}\n{episode}").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_id_round_trips_with_dotted_names_and_refuses_garbage() {
        let key = AutomationKey::new("mr.review", "gitlab-mr.label").unwrap();
        let run = RunId::new(key, 42);
        assert_eq!(run.to_string(), "mr.review~gitlab-mr.label~42");
        assert_eq!(RunId::parse("mr.review~gitlab-mr.label~42").unwrap(), run);
        assert_eq!(
            serde_json::to_value(&run).unwrap(),
            "mr.review~gitlab-mr.label~42"
        );
        for value in [
            "q~a",
            "q~a~",
            "q~a~x",
            "~a~1",
            "q~~1",
            "q~a~+4",
            "q~a~1~2",
            "Q/x~a~1",
            "q/x/y~a~1",
            "q~.a~1",
            "q~a/~1",
            "q~/a~1",
        ] {
            assert!(RunId::parse(value).is_err(), "{value}");
        }
    }

    #[test]
    fn a_qualified_pair_round_trips_through_its_run_id() {
        let key = AutomationKey::new("team/review", "team/ci-green").unwrap();
        let run = RunId::new(key.clone(), 7);

        assert_eq!(run.to_string(), "team/review~team/ci-green~7");
        assert_eq!(RunId::parse(&run.to_string()).unwrap(), run);
        assert!(AutomationKey::new("team/review", "Team/ci-green").is_err());
    }

    #[test]
    fn a_queue_entry_id_is_stable_per_episode_and_new_for_the_next() {
        let task = TaskId::parse("task-1").unwrap();
        let first = queue_entry_id(&task, "input-1");
        assert_eq!(first, queue_entry_id(&task, "input-1"));
        assert_ne!(first, queue_entry_id(&task, "input-2"));
        assert_ne!(
            first,
            queue_entry_id(&TaskId::parse("task-2").unwrap(), "input-1")
        );
        assert_eq!(first.len(), 64);
    }

    #[test]
    fn a_pair_stopped_by_the_removed_task_limit_reads_as_active() {
        let state: AutomationState = serde_json::from_str("\"needs_attention\"").unwrap();
        assert_eq!(state, AutomationState::Active);
        assert!(!state.is_stopped());
    }

    fn gate() -> GateWatch {
        GateWatch {
            step: "review_work".into(),
            queue: "mr-review".into(),
            params: [("mr_url".to_string(), "https://x/1".to_string())].into(),
            choices: vec![GateWatchChoice {
                name: "check_feedback".into(),
                description: None,
                requires_variables: Vec::new(),
            }],
            variables: Vec::new(),
        }
    }

    #[test]
    fn a_queue_entry_takes_the_gate_and_checks_itself() {
        let now = Utc::now();
        let task = TaskId::parse("task-1").unwrap();
        let owner = OwnerRef("alice".into());
        let entry = QueueEntry::from_gate(owner.clone(), task.clone(), "input-1", &gate(), now);
        assert!(entry.validate().is_ok());
        assert!(entry.is_in(&owner, "mr-review"));
        assert!(!entry.is_in(&OwnerRef("bob".into()), "mr-review"));
        assert_eq!(entry.params["mr_url"], "https://x/1");

        let mut forged = entry.clone();
        forged.episode = "input-2".into();
        assert!(forged.validate().is_err());
        let blank = QueueEntry::from_gate(owner.clone(), task.clone(), "", &gate(), now);
        assert!(blank.validate().is_err());
        let mut bad_queue = gate();
        bad_queue.queue = "no spaces".into();
        let entry = QueueEntry::from_gate(owner.clone(), task.clone(), "input-1", &bad_queue, now);
        assert!(entry.validate().is_err());
        let mut big = gate();
        big.params = (0..=MAX_ENTRY_PARAMS)
            .map(|index| (format!("p{index}"), String::new()))
            .collect();
        let entry = QueueEntry::from_gate(owner, task, "input-1", &big, now);
        assert!(entry.validate().is_err());
    }
}
