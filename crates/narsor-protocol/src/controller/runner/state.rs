//! Runner state, observations and resume policy values.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::api::ExecutionStatusDto;
use crate::controller::{Freshness, PendingInputRefView};

/// State of a task's runner and its resources (slot, workload, storage) as
/// stored and exposed by the control plane. Older records and events spell
/// `Stopped` as `paused`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RunnerState {
    Queued,
    Provisioning,
    Running,
    PauseRequested,
    #[serde(alias = "paused")]
    Stopped,
    Interrupted,
    Unknown,
    Archiving,
    Archived,
}

impl RunnerState {
    /// True for `Archiving` and `Archived`.
    pub fn is_archival(self) -> bool {
        matches!(self, Self::Archiving | Self::Archived)
    }
}

/// Lifecycle-relevant fact a controller reported to the control plane.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Observation {
    StartAccepted,
    RunnerReady,
    PausedAtSafePoint,
    WorkloadLost {
        state_known: bool,
    },
    LossConfirmed,
    ResourcesDeleted,
    Status,
    #[serde(other)]
    Unrecognized,
}

/// Identity of the backend resource an observation is about.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResourceIdentity {
    pub uid: String,
    pub resource_generation: u64,
}

/// Normalized summary of the last controller observation.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ObservedSummary {
    pub workload_present: bool,
    pub storage_present: bool,
    pub runner_status: Option<ExecutionStatusDto>,
    pub detail: Option<String>,
    /// Why the backend could not provision the workload, when it knows: on
    /// a lost workload, and on a status while the workload still waits to
    /// start. `detail` keeps the backend's own message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<ProvisioningFailureCause>,
}

/// Why a backend could not provision a task's workload, in words that do not
/// depend on the backend (#308). Each backend maps its own errors to it;
/// nothing outside the controller reads backend error text. A cause this
/// build does not know reads as [`Self::Unknown`].
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ProvisioningFailureCause {
    /// A resource quota of the backend has no room for the workload.
    QuotaExceeded,
    /// The image of the workload cannot be pulled or does not exist.
    ImageUnavailable,
    /// No node can take the workload now.
    Unschedulable,
    /// The backend refused the workload for another reason.
    Refused,
    /// The backend did not say why.
    #[default]
    #[serde(other)]
    Unknown,
}

impl ProvisioningFailureCause {
    /// Whether another attempt fails the same way until somebody changes
    /// something: the resume policy does not retry such a loss by itself.
    pub fn is_permanent(self) -> bool {
        matches!(
            self,
            Self::QuotaExceeded | Self::ImageUnavailable | Self::Refused
        )
    }
}

/// Archive tombstone recording the accepted request and resource cleanup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArchiveTombstone {
    pub idempotency_key: String,
    pub generation: u64,
    pub requested_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub resources_never_created: bool,
}

/// Resume-policy state for a task after workload loss.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ResumeState {
    pub consecutive_losses: u32,
    pub next_attempt_at: Option<DateTime<Utc>>,
    pub last_loss: Option<WorkloadLoss>,
    pub exhausted: Option<ResumeExhaustion>,
    pub uncounted_losses: u32,
    pub last_loss_uncounted: bool,
}

impl ResumeState {
    /// True when no workload loss is remembered.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Where and when a task lost its workload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkloadLoss {
    pub from: RunnerState,
    pub at: DateTime<Utc>,
    pub lease_epoch: u64,
    #[serde(default)]
    pub reason: Option<String>,
    /// Why the backend could not provision the workload, when it said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<ProvisioningFailureCause>,
}

/// Why the resume policy gave up.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResumeExhaustion {
    pub reason: String,
    pub at: DateTime<Utc>,
    #[serde(default)]
    pub announced: bool,
}

/// Engine cursor reported by a runner, without execution internals.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionCursor {
    pub execution_id: Option<String>,
    pub current_state: Option<String>,
    pub action_execution_id: Option<String>,
    /// The action type of the step the cursor is in, as the timeline says.
    #[serde(default)]
    pub current_action_type: Option<String>,
    /// Who decides the step when it is a `decision`.
    #[serde(default)]
    pub current_decision_by: Option<String>,
}

/// A default harness a task cannot follow.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HarnessUnavailable {
    pub harness: String,
    pub kept: String,
    pub reason: String,
}

/// A condition that keeps a runner from doing its work.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunnerProblem {
    pub code: String,
    pub message: String,
}

/// Last controller observation exposed in an owner task summary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ObservationView {
    pub observation: Observation,
    pub summary: ObservedSummary,
    pub resource: Option<ResourceIdentity>,
    pub observed_at: DateTime<Utc>,
    pub received_at: DateTime<Utc>,
    pub freshness: Freshness,
}

/// Last runner snapshot exposed in an owner task summary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunnerView {
    pub incarnation: String,
    pub execution_status: ExecutionStatusDto,
    pub execution_cursor: ExecutionCursor,
    pub event_cursor: u64,
    pub pending_input: Option<PendingInputRefView>,
    pub safe_point: bool,
    #[serde(default)]
    pub problem: Option<RunnerProblem>,
    #[serde(default)]
    pub conductor_available: bool,
    #[serde(default)]
    pub conductor_unavailable_reason: Option<String>,
    /// Whether the current step has a harness session the owner's message
    /// would continue (rather than start a new session with). `false` also
    /// from a runner that does not say.
    #[serde(default)]
    pub agent_session_resumable: bool,
    #[serde(default)]
    pub default_harness_unavailable: Option<HarnessUnavailable>,
    pub observed_at: DateTime<Utc>,
    pub received_at: DateTime<Utc>,
    pub last_contact_at: Option<DateTime<Utc>>,
    pub freshness: Freshness,
}

impl RunnerView {
    /// When the runner was last heard from: the newer of its last contact
    /// and its last snapshot. A heartbeat that changes nothing moves only
    /// the contact, so the snapshot time alone grows old on an idle task.
    pub fn last_heard_at(&self) -> DateTime<Utc> {
        newer_of_contact(self.observed_at, self.last_contact_at)
    }
}

/// The newer of a report time and the runner's last contact; the report
/// time when the session has no contact time.
pub fn newer_of_contact(
    observed_at: DateTime<Utc>,
    last_contact_at: Option<DateTime<Utc>>,
) -> DateTime<Utc> {
    last_contact_at.map_or(observed_at, |contact| contact.max(observed_at))
}
