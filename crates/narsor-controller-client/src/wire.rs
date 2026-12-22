//! Wire types of the control-plane protocol, version [`PROTOCOL_VERSION`].
//!
//! Three audiences, three path prefixes:
//!
//! * `/control/v1/…` — owners (TUI, CLI, Web): normalized task summaries,
//!   owner commands, input, the durable event stream (KTD4);
//! * `/controller/v1/…` — environment controllers: enrollment, heartbeat,
//!   lease, desired commands, acknowledgements, reports (KTD3);
//! * `/runner/v1/…` — task runners: snapshots, the input long-poll,
//!   credential renewal (KTD3).
//!
//! Records the control plane already persists ([`TaskEvent`],
//! [`CommandReceipt`]…) travel as they are stored — the transport changes,
//! never the shape. A runner snapshot travels as [`RunnerSnapshotRequest`];
//! `crate::orchestration::RunnerSnapshot` converts to and from it.
//!
//! This module depends only on `narsor_model::domain` and `narsor-protocol`; views
//! built from control-plane records live on the server side. Identifiers in *requests* are plain
//! strings validated by the handler, so a malformed one is a typed `400`
//! rather than a body-parsing rejection.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub use narsor_protocol::controller::ConductorReadResponse;
pub use narsor_protocol::controller::{
    AckRequest, AckResponse, AcquireLeaseRequest, ArchiveTombstone, ArchivedRunTotals,
    CapabilitiesView, CloneDraft, CommandAck, CommandActor, CommandReceipt, CommandsQuery,
    CommandsResponse, ConcurrencyLimitView, ConductorReadQuery, ConductorReadRequest,
    ControlEventEnvelope, ControllerListResponse, ControllerPresence, ControllerView,
    ConversationAttemptSummary, ConversationPageAccepted, ConversationPageQuery,
    ConversationPageRequest, ConversationResponse, ConversationUnavailableReason,
    CreateEnrollmentRequest, CreateRepositoryRequest, CreateTaskRequest, DeliveredInput,
    DeliveredOperatorCommand, DesiredAction, DesiredCommand, EnrollRequest, EnrollResponse,
    EnrollmentResponse, EnvironmentDiff, EnvironmentRefreshResult, EnvironmentReport,
    EnvironmentReportResponse, ExecutionCursor, ExecutionDetails, ExecutionDetailsRequest,
    ExecutionDetailsResponse, ExecutionEventsPage, ExecutionEventsQuery, ExecutionEventsRequest,
    ExecutionEventsResponse, ExecutionEventsSource, ExecutionState, ExecutionStateRequest,
    ExecutionStateResponse, Freshness, GateExitView, GateHookAttemptView, GateHookView,
    HarnessUnavailable, HeartbeatResponse, InputAckRequest, InputAckResponse, InputUpdate,
    InputView, LaunchRequest, LaunchSpecQuery, LeaseEpochRequest, LeaseView, MaterialChange,
    MoveTaskRequest, MoveTaskTarget, ObservationView, ObservedSummary, ObserverDecideRequest,
    ObserverEffectOutcome, ObserverEffectResponse, OperatorCommand, OperatorCommandAckRequest,
    OperatorCommandAckResponse, OperatorCommandView, OwnerCommand, OwnerCommandRequest,
    OwnerCommandResponse, OwnerRef, PanelChoice, PanelForm, PanelFormKind, PanelOffer, PauseReason,
    PendingInputRefView, QueueView, RefreshEnvironmentRequest, RefreshEnvironmentResponse,
    RelayFailure, ReportRequest, ReportResponse, RepositoryBranchesResponse,
    RepositoryListResponse, RepositoryView, ResourceIdentity, ResourceProfileRequest,
    ResumeExhaustion, ResumeState, RotateKeyRequest, RotateKeyResponse, RunnerCredentialRequest,
    RunnerCredentialResponse, RunnerDirective, RunnerLaunchView, RunnerPollQuery,
    RunnerPollResponse, RunnerProblem, RunnerProgress, RunnerRenewResponse, RunnerSnapshotRequest,
    RunnerSnapshotResponse, RunnerState, RunnerView, SetConcurrencyLimitRequest, StateSection,
    StepKind, StepView, SubmitCommentRequest, SubmitCommentResponse, SubmitInputRequest,
    SubmitInputResponse, SubmitOperatorCommandRequest, SubmitOperatorCommandResponse, TaskActionId,
    TaskActionOffer, TaskActionOption, TaskEvent, TaskEventKind, TaskGateAutomationView,
    TaskListResponse, TaskOutcomeKind, TaskOutcomeView, TaskProvenance, TaskQueueEntryView,
    TaskState, TaskSummary, TerminalStatusView, TimelineResponse, TransitionExit, TransitionOffer,
    ValidateWorkflowRequest, ValidateWorkflowResponse, WorkflowInputType, WorkflowInputView,
    WorkflowListResponse, WorkflowSource, WorkflowSourceRequest, WorkflowSourceResponse,
    WorkflowView, WorkflowWorkspaceView, WorkspaceRequest, CONVERSATION_READER_STARTING,
    CONVERSATION_RECORD_UNREADABLE, CONVERSATION_RECORD_UNREADABLE_PREFIX,
    CONVERSATION_UNAVAILABLE,
};

use narsor_model::domain::TaskId;
pub use narsor_protocol::controller::TaskDefaultHarness;
pub use narsor_protocol::controller::{
    usage_window_length, HarnessUsageReport, HarnessUsageResponse, HarnessUsageView, UsageLimit,
    UsageStatus, MAX_USAGE_LIMITS, USAGE_STATE_LIFETIME,
};
pub use narsor_protocol::controller::{
    CatalogProblemView, ObserverClaimRequest, ObserverClaimResponse, ObserverLastRunView,
    ObserverMode, ObserverQueueListResponse, ObserverQueueSummary, ObserverQueueView,
    ObserverRunErrorView, ObserverRunOutcome, ObserverRunReport, ObserverRunResultResponse,
    ObserverSecretRef, ObserverWorkerCredentialRequest, ObserverWorkerCredentialResponse,
    ObserverWorkerRun, QueueAutomationView, QueueEntryAutomationView, QueueEntryErrorView,
    QueueEntryView, OBSERVER_WORKER_KEY_ENV,
};
pub use narsor_protocol::controller::{
    HeartbeatRequest, ImageCapability, ImageUser, PublishTaskImageRequest, PublishedTaskImage,
    TaskImageRecord, TaskImageReference, TaskImageStatus, TASK_IMAGE_GENERATION_CONFLICT_CODE,
    TASK_IMAGE_INVALID_CODE,
};

/// Version of this protocol; part of every path (`…/v1/…`).
pub const PROTOCOL_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// Owner side (KTD4)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Controller side (KTD3)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Runner side (KTD3)
// ---------------------------------------------------------------------------

/// One page of an attempt's raw conversation — the shape the local API
/// serves, so a client renders a remote page exactly like a local one.
pub type ConversationPage = narsor_protocol::api::ConversationResponse;

// ---------------------------------------------------------------------------
// Stream cursor
// ---------------------------------------------------------------------------

/// Position in the control-plane event stream: the last sequence seen of
/// every task.
///
/// Each task's log is gapless and ordered, so "everything after this
/// cursor" is well defined per task, and a reconnect repeats none of it —
/// no global sequence (and no extra file every mutation would have to
/// update under a global lock) is needed for the few tasks one installation
/// runs. The stream of all tasks covers the active ones only: a task that is
/// archived while the client is away sends no event there. Text form:
/// `task-a:5,task-b:3`; task ids never contain `:` or `,`.
/// The empty string is the start of the stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamCursor(BTreeMap<TaskId, u64>);

impl StreamCursor {
    /// The position of `task_id` (0 = nothing seen).
    pub fn position(&self, task_id: &TaskId) -> u64 {
        self.0.get(task_id).copied().unwrap_or(0)
    }

    /// Moves `task_id` forward to `sequence`; never backwards.
    pub fn advance(&mut self, task_id: &TaskId, sequence: u64) {
        let entry = self.0.entry(task_id.clone()).or_insert(0);
        *entry = (*entry).max(sequence);
    }
}

impl fmt::Display for StreamCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for (task_id, sequence) in &self.0 {
            if !first {
                f.write_str(",")?;
            }
            first = false;
            write!(f, "{task_id}:{sequence}")?;
        }
        Ok(())
    }
}

/// A cursor that does not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid stream cursor '{0}'")]
pub struct InvalidCursor(pub String);

impl FromStr for StreamCursor {
    type Err = InvalidCursor;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut cursor = Self::default();
        for part in text.split(',').filter(|part| !part.is_empty()) {
            let invalid = || InvalidCursor(text.to_string());
            let (task, sequence) = part.rsplit_once(':').ok_or_else(invalid)?;
            let task_id = TaskId::parse(task).map_err(|_| invalid())?;
            let sequence = sequence.parse::<u64>().map_err(|_| invalid())?;
            cursor.advance(&task_id, sequence);
        }
        Ok(cursor)
    }
}

/// `GET /control/v1/events/stream` query.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamQuery {
    /// Resume after this cursor; overrides `Last-Event-ID`.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Only this task's events.
    #[serde(default)]
    pub task_id: Option<String>,
}

/// `GET /control/v1/tasks/:task_id/events` query.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventsAfterQuery {
    /// Only events with a greater sequence.
    #[serde(default)]
    pub after: u64,
}

// ---------------------------------------------------------------------------
// Catalogue, repositories, history and capabilities (U6)
// ---------------------------------------------------------------------------

/// `GET /control/v1/tasks` query.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskListQuery {
    /// `true`: only archived tasks (archiving or archived), newest archive
    /// first — the Historia. `false`: only the others, in queue order.
    /// Absent: every task, as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

/// `POST /runner/v1/materials/:material_id/ack`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaterialAckRequest {
    /// The digest of the manifest the runner wrote.
    pub manifest_digest: String,
}

/// `POST /runner/v1/materials/:material_id/ack` response.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaterialAckResponse {
    /// The material.
    pub material_id: String,
    /// When it was first acknowledged.
    pub delivered_at: DateTime<Utc>,
}
