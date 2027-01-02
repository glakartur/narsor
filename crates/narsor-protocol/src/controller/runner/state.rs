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
    /// Parts an archive could not delete yet, as the controller found them.
    /// Empty outside an archive that has not completed, and from an older
    /// controller.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remaining: Vec<RemainingResource>,
    /// How the runner's workload ended, as the backend recorded it: on a
    /// lost workload whose runner terminated. Absent from an older
    /// controller and from a backend that cannot tell (#325).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub termination: Option<WorkloadTermination>,
}

/// How a runner's workload ended, as the backend recorded it before the
/// controller removed the workload (#325).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkloadTermination {
    /// The runner's exit code, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Why it ended, as one word of the backend (for example `Error`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The last lines the runner wrote, shortened to
    /// [`WorkloadTermination::MESSAGE_LIMIT`] bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl WorkloadTermination {
    /// The most bytes of `message` that are kept: the end of the text,
    /// where the runner wrote why it stopped.
    pub const MESSAGE_LIMIT: usize = 2048;

    /// A termination with `message` shortened to its last
    /// [`Self::MESSAGE_LIMIT`] bytes and blank texts dropped.
    pub fn new(exit_code: Option<i32>, reason: Option<String>, message: Option<String>) -> Self {
        let blank = |text: &Option<String>| text.as_deref().is_none_or(|t| t.trim().is_empty());
        let reason = if blank(&reason) { None } else { reason };
        let message = if blank(&message) {
            None
        } else {
            message.map(|text| last_bytes(text.trim_end(), Self::MESSAGE_LIMIT))
        };
        Self {
            exit_code,
            reason,
            message,
        }
    }
}

/// The last `limit` bytes of `text`, cut at a character boundary.
fn last_bytes(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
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

/// A task resource an archive has not deleted yet.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemainingResource {
    pub part: ResourcePart,
    /// What the backend calls it, for example `Pod narsor-…` or
    /// `directory /…`.
    pub name: String,
    /// A command that removes it by hand, for a person with access to the
    /// backend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removal: Option<String>,
}

/// The kind of a [`RemainingResource`]. A part a client does not know
/// reads as `Unrecognized`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ResourcePart {
    /// The runner's Pod, container or process.
    Workload,
    /// The task's volume or directory.
    Storage,
    /// The read-only reader that keeps the storage mounted.
    Reader,
    #[serde(other)]
    Unrecognized,
}

/// Archive tombstone recording the accepted request and resource cleanup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArchiveTombstone {
    pub idempotency_key: String,
    pub generation: u64,
    pub requested_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub resources_never_created: bool,
    /// The owner archived by force: the offer check and the gate's `out`
    /// scripts were skipped. Absent when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forced: bool,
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
    /// How the runner's workload ended, when the backend recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub termination: Option<WorkloadTermination>,
    /// The problem the runner reported before it was lost, when it reported
    /// one (for example `secret_unavailable`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_problem: Option<RunnerProblem>,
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

/// Runner problem code: a secret the task declares is not mounted or not
/// deliverable. Another attempt meets it again until the owner sets the
/// value, so the resume policy does not retry it (#325).
pub const RUNNER_PROBLEM_SECRET_UNAVAILABLE: &str = "secret_unavailable";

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

#[cfg(test)]
mod tests {
    use super::*;

    /// A summary of an older controller has no parts, a part of a newer
    /// controller does not fail the summary, and an empty list is not sent.
    #[test]
    fn remaining_parts_read_back_from_old_and_newer_controllers() {
        let old: ObservedSummary = serde_json::from_str(
            r#"{"workload_present":false,"storage_present":true,"runner_status":null,"detail":null}"#,
        )
        .unwrap();
        assert!(old.remaining.is_empty());
        assert!(serde_json::to_value(&old)
            .unwrap()
            .get("remaining")
            .is_none());

        let summary = ObservedSummary {
            remaining: vec![
                RemainingResource {
                    part: ResourcePart::Workload,
                    name: "Pod narsor-t-1".into(),
                    removal: Some("kubectl delete pod narsor-t-1".into()),
                },
                RemainingResource {
                    part: ResourcePart::Storage,
                    name: "PVC narsor-t-1".into(),
                    removal: None,
                },
                RemainingResource {
                    part: ResourcePart::Reader,
                    name: "Pod narsor-t-1-reader".into(),
                    removal: None,
                },
            ],
            ..old
        };
        let json = serde_json::to_string(&summary).unwrap();
        assert_eq!(
            serde_json::from_str::<ObservedSummary>(&json).unwrap(),
            summary
        );

        let newer: ObservedSummary = serde_json::from_str(
            r#"{"workload_present":false,"storage_present":false,"runner_status":null,"detail":null,
                "remaining":[{"part":"gpu","name":"GPU 0"}]}"#,
        )
        .unwrap();
        assert_eq!(newer.remaining[0].part, ResourcePart::Unrecognized);
        assert_eq!(newer.remaining[0].name, "GPU 0");
    }

    /// The forced marker is absent from an unforced tombstone, so an
    /// older record reads as unforced.
    #[test]
    fn an_unforced_tombstone_keeps_its_shape() {
        let old: ArchiveTombstone = serde_json::from_str(
            r#"{"idempotency_key":"k","generation":1,"requested_at":"2026-01-01T00:00:00Z","completed_at":null,"resources_never_created":false}"#,
        )
        .unwrap();
        assert!(!old.forced);
        assert!(serde_json::to_value(&old).unwrap().get("forced").is_none());
    }
}
