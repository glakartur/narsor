//! Owner-facing task summary, queue and attention DTOs.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::api::{ExecutionStatusDto, TaskUsage, Timeline};
use crate::controller::{
    ArchiveTombstone, ControllerPresence, GateAutomationPhase, InputView, ObservationView,
    OperatorCommandView, PanelOffer, ResumeState, RunnerState, RunnerView, StepView,
    TaskActionOffer, TaskImageAccess, TransitionOffer,
};
use crate::display::WorkspaceHeader;

/// The stage of a task's work as the owner sees it, worked out by the control
/// plane from the runner state, the runner's last execution status and the
/// resume policy. Clients show it and never work it out themselves.
///
/// A client that meets a state it does not know reads `Unrecognized`, which
/// is also what a summary from before the field existed reads.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Running,
    HumanNeeded,
    Paused,
    Finished,
    Error,
    Archived,
    #[default]
    #[serde(other)]
    Unrecognized,
}

/// Scheduler verdict for a queued task, as exposed to its owner.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QueueView {
    pub reason: QueueReason,
    pub message: String,
    pub since: DateTime<Utc>,
}

/// Normalized summary of an owned task.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskSummary {
    pub task_id: crate::identifier::TaskId,
    #[serde(alias = "lifecycle")]
    pub runner_state: RunnerState,
    /// What the owner sees; see [`TaskState`].
    #[serde(default)]
    pub state: TaskState,
    /// Whether the task occupies one of the server's capacity slots.
    #[serde(default)]
    pub holds_slot: bool,
    pub generation: u64,
    pub revision: u64,
    /// 1-based position in the server's queue of tasks that are not archived,
    /// computed by the server; 0 for an archived task.
    pub rank: u32,
    pub created_at: DateTime<Utc>,
    /// When the task entered its current owner-visible state, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_since: Option<DateTime<Utc>>,
    pub queue_sequence: u64,
    pub workflow_id: String,
    pub workflow_version: u32,
    pub launch_digest: String,
    /// Identity of the task's environment; `None` until the controller
    /// assembled it at the first start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_identity: Option<String>,
    /// The task image the pinned environment runs: a `repository@sha256:…`
    /// reference or a local image id. `None` until the environment is
    /// assembled, and for an environment without an image. A client
    /// compares it with the published record to find tasks on an older
    /// image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_image: Option<String>,
    /// The secrets of the pinned environment, to compare
    /// with the published record like [`Self::task_image`]. `None` without
    /// an image, and from a server before the field: a client then compares
    /// the image only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_image_access: Option<TaskImageAccess>,
    pub archive: Option<ArchiveTombstone>,
    pub observation: Option<ObservationView>,
    pub runner: Option<RunnerView>,
    pub controller: Option<ControllerPresence>,
    pub inputs: Vec<InputView>,
    #[serde(default)]
    pub operator_commands: Vec<OperatorCommandView>,
    #[serde(default)]
    pub attention: Vec<AttentionItem>,
    #[serde(default)]
    pub queue: Option<QueueView>,
    /// The header values of the task's workspaces, in the workflow's order.
    #[serde(default)]
    pub workspaces: Vec<WorkspaceHeader>,
    /// Ticket the operator gave the task, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
    /// Title of the task: the operator's, else the one the conductor
    /// generated, if either exists yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_transitions: Option<TransitionOffer>,
    /// Whether the task waits for the owner in a state that frees its slot
    /// and the owner may free it now. `false` from a server before the field.
    #[serde(default)]
    pub slot_release_pending: bool,
    /// Every step of the workflow, for the states in which the owner may
    /// choose one. `None` where the owner cannot, or from a server before the
    /// field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<StepView>>,
    /// What the owner can do to the task now, and why not where it cannot.
    /// `None` when the server did not say (a server from before the field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<Vec<TaskActionOffer>>,
    /// The forms the owner's panel offers now, and which one opens first.
    /// `None` when the server did not say (a server from before the field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<PanelOffer>,
    #[serde(default)]
    pub resume: ResumeState,
    /// Why the control plane paused the task, while the state is `Paused`
    /// for a reason other than the owner's decision. `None` for an owner's
    /// pause and from a server before the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<PauseReason>,
    /// Whether the owner's stop holds the task: it was stopped, and it has
    /// not been continued yet. While the runner has not reached its safe
    /// point (`PauseRequested`), the control plane takes no answer of a
    /// person at a watched gate. `false` from a server before the field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owner_stop: bool,
    /// The observer queue entry of the wait episode the task waits in now
    /// (R21): a client shows one mark while it is there. `None` while the
    /// task waits at no gate with a `watch` block, when the control plane
    /// keeps no entry for its episode, and from a server before the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_entry: Option<TaskQueueEntryView>,
    /// Where the entry (`in`) and exit (`out`) scripts of the watched gate
    /// the task waits at stand (R20): a control-plane overlay a client
    /// applies to the gate's position of the runner timeline. `None` while
    /// the gate has no such scripts, and from a server before the field: a
    /// client then shows the runner status unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_automation: Option<TaskGateAutomationView>,
    /// The exit of the watched gate that was ordered and that the runner has
    /// not taken; a stop by the owner cancels it. `None` without one, and
    /// from a server before the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordered_exit: Option<GateExitView>,
    /// What an archived task's run used and when it ended, worked out from the
    /// timeline the task shows (the same one its header adds up). `None` for a
    /// task that is not archived and from a server before the field: a client
    /// then knows neither, and shows no cost and the archive time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_run: Option<ArchivedRunTotals>,
    pub as_of: DateTime<Utc>,
}

impl TaskSummary {
    /// Whether the owner's stop still holds the task: no script of its gate
    /// runs until a person continues it. A task that ended is not held.
    pub fn held_by_owner_stop(&self) -> bool {
        self.owner_stop && !matches!(self.state, TaskState::Finished | TaskState::Archived)
    }
}

/// The totals of an archived task's run, for a list that must not read the
/// timeline of every task.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ArchivedRunTotals {
    /// The sum of the usage of the run ([`crate::api::sum`]); `None` when the
    /// task has no timeline or none of it reported any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TaskUsage>,
    /// When the last step of the run ended: the latest end of the positions
    /// of its timeline. `None` when no position has an end. It is the nearest
    /// the record has to the moment the workflow reached its end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    /// How the task ended, as the server recorded it; `None` for a task
    /// archived before the outcome was kept and from a server before the
    /// field: a client then shows "unknown".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<TaskOutcomeView>,
}

/// How an archived task ended. `state` is the workflow state the runner
/// last reported; `status` is set for a `terminal` outcome only.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskOutcomeView {
    pub kind: TaskOutcomeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TerminalStatusView>,
    /// The owner archived the task by force. A fact about the archive, not
    /// about how the run ended, so it sits beside the kind. Absent when
    /// false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forced: bool,
}

/// The kind of a [`TaskOutcomeView`]. A client that meets a kind it does
/// not know reads `Unrecognized` and shows "unknown".
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutcomeKind {
    /// The run reached a terminal state of its workflow.
    Terminal,
    /// The task was archived while stopped short of a terminal state.
    Stopped,
    /// The run failed short of a terminal state, or its workload was lost.
    Error,
    /// The task was archived in any other state short of a terminal one.
    Unfinished,
    #[serde(other)]
    Unrecognized,
}

/// The status a workflow declares for the terminal state a task ended in.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TerminalStatusView {
    Completed,
    Failed,
    Cancelled,
    #[serde(other)]
    Unrecognized,
}

/// Why the control plane paused a task.
///
/// A client that meets a reason it does not know reads `Unrecognized` and
/// shows a plain pause.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum PauseReason {
    /// The harness's usage limit is used up: the control plane resumes the
    /// task by itself at `resumes_at`.
    UsageLimit {
        harness: String,
        /// When the control plane plans to resume the task: after the
        /// limit resets, or at the next try when the reset time is not
        /// known.
        resumes_at: DateTime<Utc>,
    },
    #[serde(other)]
    Unrecognized,
}

/// The observer queue entry of a task's current wait episode, as the task
/// view shows it (R21). Observer runs report nothing to the task: this is
/// what the control plane knows from its own entries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskQueueEntryView {
    /// The queue the gate's `watch` names.
    pub queue: String,
    /// The workflow state of the gate.
    pub step: String,
    /// The wait episode: the id of the gate's pending input request.
    pub episode: String,
    /// When the control plane added the entry.
    pub since: DateTime<Utc>,
}

/// The entry and exit scripts of a task's watched gate in its current wait
/// episode, as the task view shows them (R20).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskGateAutomationView {
    /// The workflow state of the gate: the step whose latest position the
    /// overlay applies to.
    pub step: String,
    /// The queue the gate's `watch` names.
    pub queue: String,
    /// The wait episode.
    pub episode: String,
    /// Where the episode stands; `entry_failed` shows the step as failed.
    pub phase: GateAutomationPhase,
    /// Why the scripts cannot currently run, such as a missing task image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// The scripts of the episode, `in` first, in the queue file's order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<GateHookView>,
    /// The exit held while the exit scripts run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<GateExitView>,
}

/// One entry or exit script of one automation in a wait episode.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GateHookView {
    /// The automation.
    pub automation: String,
    /// The script phase: `in` or `out`.
    pub hook: String,
    /// `pending`, `succeeded`, `failed` or `skipped`.
    pub status: String,
    /// Attempts that ended.
    pub attempts: u32,
    /// Most attempts the script gets in the episode.
    pub max_attempts: u32,
    /// Why the latest attempt failed (bounded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Every ended attempt, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log: Vec<GateHookAttemptView>,
    /// The catalogue file a pending script waits for: it cannot be used
    /// now, so the script neither runs nor is skipped until an operator
    /// fixes or removes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<String>,
}

/// One ended attempt of an entry or exit script.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GateHookAttemptView {
    /// The attempt, from 1.
    pub attempt: u32,
    /// When it ended.
    pub at: DateTime<Utc>,
    /// Why it failed; `None` when it succeeded or was skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Why no script ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    /// When the next automatic attempt runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<DateTime<Utc>>,
}

/// An exit of a watched gate: the one its exit scripts hold
/// ([`TaskGateAutomationView::exit`], R11), or the one that was ordered and
/// that the runner has not taken ([`TaskSummary::ordered_exit`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GateExitView {
    /// The choice; `None` for a restart of the step, and when the task ended
    /// at the gate or the runner left it by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    /// Who chose it: `person`, `automation`, `operator`, `task_end`,
    /// `runner`.
    pub author: String,
    /// Whether the task is stopped and the exit waits for its resume: no
    /// runner is there to take it. `false` from a server before the field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waits_for_resume: bool,
}

/// `GET /control/v1/tasks` response.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskListResponse {
    pub tasks: Vec<TaskSummary>,
    pub cursor: String,
}

/// Scheduling verdict for a queued task.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "reason")]
pub enum QueueReason {
    Admitted,
    WaitingForCapacity {
        position: u32,
        running: u32,
        limit: u32,
    },
    ControllerOffline,
    /// No catalogue is approved on the server yet: the task starts after the
    /// first approval.
    CatalogueMissing,
    /// The controller runs task images, and the active catalogue has none
    /// for the runner: the task starts after the approval of one that has.
    TaskImageMissing,
    /// The controller's Docker daemon does not answer: no task can start
    /// in the local Docker mode until it does.
    DockerNotAnswering,
    /// No longer produced: the server has one backend. Kept so that a
    /// stored event or record of an older server still reads.
    BackendUnknown {
        detail: String,
    },
    /// A reason from a newer server.
    #[serde(other)]
    Unrecognized,
}

impl QueueReason {
    /// A one-line explanation for a person reading a task summary.
    pub fn describe(&self) -> String {
        match self {
            Self::Admitted => "admitted; waiting for the controller to start it".into(),
            Self::WaitingForCapacity { running, limit, .. } => {
                format!("waiting for capacity: {running} of {limit} slots in use")
            }
            Self::ControllerOffline => "waiting for the backend's controller to come online".into(),
            Self::CatalogueMissing => {
                "waiting for an approved catalogue (narsor-cli catalog approve)".into()
            }
            Self::TaskImageMissing => {
                "waiting for a catalogue with a task image (narsor-cli catalog approve)".into()
            }
            Self::DockerNotAnswering => "waiting for Docker on the controller".into(),
            Self::BackendUnknown { detail } => format!("cannot be scheduled: {detail}"),
            Self::Unrecognized => "waiting".into(),
        }
    }
}

/// Category of a task's current wait on its owner.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    Question,
    Approval,
    Problem,
    EntryLimit,
    FailedStep,
    ConductorProposal,
    ProvisioningFailed,
    #[serde(other)]
    Unrecognized,
}

/// Metadata about one thing a task waits on its owner to resolve.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AttentionItem {
    pub kind: AttentionKind,
    #[serde(default)]
    pub state_id: Option<String>,
    pub since: DateTime<Utc>,
    pub waiting_id: String,
}

/// Freshness of a value the control plane only observed.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Freshness {
    Live,
    Stale,
}

/// Latest runner-reported timeline for an owned control-plane task.
///
/// Identifiers and execution status are represented by protocol values so
/// clients do not need the server's validated domain types.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TimelineResponse {
    pub task_id: String,
    pub freshness: Freshness,
    pub observed_at: Option<DateTime<Utc>>,
    pub timeline: Option<Timeline>,
    #[serde(default)]
    pub execution_status: Option<ExecutionStatusDto>,
    #[serde(default)]
    pub current_state: Option<String>,
    #[serde(default)]
    pub current_position: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A response from a server before the field, and totals that carry only
    /// a cost, read back with nothing made up.
    #[test]
    fn archived_run_totals_read_back_from_what_an_older_server_sends() {
        let totals: ArchivedRunTotals = serde_json::from_str("{}").unwrap();
        assert_eq!(totals, ArchivedRunTotals::default());

        let totals: ArchivedRunTotals =
            serde_json::from_str(r#"{"usage":{"cost_usd":0.5}}"#).unwrap();
        let usage = totals.usage.expect("usage");
        assert_eq!(usage.cost_usd, Some(0.5));
        assert_eq!((usage.total, usage.conductor_cost_usd), (None, None));
        assert_eq!(totals.ended_at, None);
        assert_eq!(totals.outcome, None);
    }

    /// The outcome has the shape the web client reads, and a kind or a
    /// status from a newer server reads as `Unrecognized` instead of failing
    /// the whole list.
    #[test]
    fn an_outcome_keeps_its_wire_shape_and_tolerates_what_a_newer_server_sends() {
        let terminal = TaskOutcomeView {
            kind: TaskOutcomeKind::Terminal,
            state: Some("rejected".into()),
            status: Some(TerminalStatusView::Failed),
            forced: false,
        };
        assert_eq!(
            serde_json::to_value(&terminal).unwrap(),
            serde_json::json!({"kind": "terminal", "state": "rejected", "status": "failed"})
        );
        assert_eq!(
            serde_json::to_value(TaskOutcomeView {
                kind: TaskOutcomeKind::Stopped,
                state: None,
                status: None,
                forced: false,
            })
            .unwrap(),
            serde_json::json!({"kind": "stopped"})
        );

        let newer: ArchivedRunTotals = serde_json::from_str(
            r#"{"outcome":{"kind":"vanished","state":"x","status":"exploded"}}"#,
        )
        .unwrap();
        let outcome = newer.outcome.expect("an outcome");
        assert_eq!(outcome.kind, TaskOutcomeKind::Unrecognized);
        assert_eq!(outcome.status, Some(TerminalStatusView::Unrecognized));
    }

    /// The forced marker rides on the outcome and is absent when not set,
    /// so an unforced outcome reads and writes as before.
    #[test]
    fn a_forced_outcome_says_so_and_an_unforced_one_looks_as_before() {
        let outcome = |forced| TaskOutcomeView {
            kind: TaskOutcomeKind::Stopped,
            state: None,
            status: None,
            forced,
        };
        assert_eq!(
            serde_json::to_value(outcome(true)).unwrap(),
            serde_json::json!({"kind": "stopped", "forced": true})
        );
        assert_eq!(
            serde_json::to_value(outcome(false)).unwrap(),
            serde_json::json!({"kind": "stopped"})
        );
        let old: TaskOutcomeView = serde_json::from_str(r#"{"kind":"stopped"}"#).unwrap();
        assert_eq!(old, outcome(false));
    }

    /// A queue reason of a newer server, with fields this client does not
    /// know, reads as `Unrecognized` instead of failing the whole summary.
    #[test]
    fn a_queue_reason_from_a_newer_server_reads_as_unrecognized() {
        let missing: QueueReason =
            serde_json::from_str(r#"{"reason":"task_image_missing"}"#).unwrap();
        assert_eq!(missing, QueueReason::TaskImageMissing);
        let docker: QueueReason =
            serde_json::from_str(r#"{"reason":"docker_not_answering"}"#).unwrap();
        assert_eq!(docker, QueueReason::DockerNotAnswering);
        let newer: QueueReason =
            serde_json::from_str(r#"{"reason":"waiting_for_quota","quota":3}"#).unwrap();
        assert_eq!(newer, QueueReason::Unrecognized);
    }
}
