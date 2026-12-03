//! Event model
//!
//! Represents events in the workflow execution history.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::{ConductorPurposeDto, ConductorTriggerDto, ProblemKindDto, RequiredValue};
use crate::chat::SubagentRef;

/// Unique identifier for an event
pub type EventId = String;

/// An event in the workflow execution history
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    /// Unique identifier
    pub id: EventId,

    /// ID of the workflow execution this event belongs to
    pub workflow_execution_id: String,

    /// When the event occurred
    pub timestamp: DateTime<Utc>,

    /// The event data
    pub data: EventData,

    /// Sequence number (for ordering)
    pub sequence: u64,
}

/// Types of events that can occur
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventData {
    // Workflow lifecycle events
    WorkflowStarted {
        workflow_id: String,
        workflow_version: u32,
        inputs: serde_json::Value,
    },
    WorkflowPaused {
        reason: String,
    },
    WorkflowResumed,
    WorkflowCompleted {
        result: serde_json::Value,
    },
    WorkflowFailed {
        error: String,
    },
    WorkflowCancelled {
        reason: String,
    },

    // State events
    StateEntered {
        state_id: String,
    },
    StateExited {
        state_id: String,
        output_label: String,
    },

    // Action events
    ActionStarted {
        action_execution_id: String,
        state_id: String,
        action_type: String,
        /// Who decides a `decision` step (`conductor` or `human`); `None`
        /// for every other kind. `#[serde(default)]` so a log written before
        /// the field existed still deserializes.
        #[serde(default)]
        decision_by: Option<String>,
    },
    ActionCompleted {
        action_execution_id: String,
        output_label: String,
        /// Why the action made its choice, when it said.
        ///
        /// `#[serde(default)]` on this and the next two fields so an event
        /// log written before they existed still deserializes, with nothing
        /// said, kept or warned about.
        #[serde(default)]
        reason: Option<String>,
        /// What the action kept outside its step's definitions (R5): never
        /// interpreted, only recorded.
        #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
        additional_data: serde_json::Map<String, serde_json::Value>,
        /// What the engine noticed about the answer without rejecting it,
        /// such as a variable the step does not define (KTD5).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        warnings: Vec<String>,
    },
    ActionFailed {
        action_execution_id: String,
        error: String,
        /// The kind of error, when the action named one.
        ///
        /// `#[serde(default)]` so an event log written before this field
        /// existed still deserializes, with `None` standing for "unknown".
        #[serde(default)]
        error_type: Option<String>,
    },
    /// A failed attempt that still has retries left (R4, R7, R11).
    ///
    /// Emitted right after the failed attempt and before the backoff sleep, so
    /// an operator watching the log sees the failure the moment it happens
    /// rather than only after the delay. The attempt that exhausts the retry
    /// budget does **not** get one of these — it goes straight to
    /// [`EventData::ActionFailed`], since there is no retry to announce.
    ActionAttemptFailed {
        /// The attempt that failed.
        action_execution_id: String,
        /// The state whose action failed.
        state_id: String,
        /// The error message, same as `ActionFailed` would carry if this were
        /// the last attempt.
        error: String,
        /// How long the engine will wait before the next attempt starts.
        retry_in_ms: u64,
    },
    ActionRetrying {
        action_execution_id: String,
        retry_count: u32,
        /// The state whose action is being retried.
        ///
        /// `#[serde(default)]` so an event log written before this field
        /// existed still deserializes, with `None` standing for "unknown".
        #[serde(default)]
        state_id: Option<String>,
    },
    /// An agent attempt ended without an output label the state accepts
    /// (KTD7): no JSON object, no `output`, or a label the state does not
    /// declare.
    ///
    /// A format error, not an action failure: it closes the attempt (D23 and
    /// the conversation sweep treat it like `ActionCompleted`/`ActionFailed`)
    /// without consuming the state's `retry_policy`. What follows is a
    /// reprompt ([`EventData::OutputReprompted`]) or `ActionFailed`.
    ActionOutputRejected {
        /// The attempt whose output was rejected.
        action_execution_id: String,
        /// The state whose action ran.
        state_id: String,
        /// Why the output was rejected.
        reason: String,
        /// The end of the agent's answer.
        #[serde(default)]
        answer_tail: Option<String>,
    },
    /// The harness of an attempt stopped because its subscription usage
    /// limit is exhausted. The attempt is not over and not failed: the
    /// execution is parked and the same attempt goes on in the same harness
    /// session once the limit resets ([`EventData::ActionResumedAfterUsageLimit`]).
    ActionWaitingForUsageLimit {
        action_execution_id: String,
        state_id: String,
        harness: String,
        harness_session_id: String,
        /// When the exhausted window resets, when the harness said.
        #[serde(default)]
        resets_at: Option<DateTime<Utc>>,
    },
    /// An attempt that waited for the usage limit goes on, in the same
    /// harness session and under the same `action_execution_id`. Not a new
    /// attempt and not a retry.
    ActionResumedAfterUsageLimit {
        action_execution_id: String,
        state_id: String,
    },
    /// A new attempt asks the agent of a rejected attempt for its output label
    /// again, by resuming its harness session (KTD7).
    ///
    /// Opens an attempt the way `ActionRetrying` does, with a fresh
    /// `action_execution_id` (D24), but it is deliberately not a retry: the
    /// state's `retry_policy` counter does not move.
    OutputReprompted {
        /// The new attempt.
        action_execution_id: String,
        /// The attempt whose output was rejected.
        previous_attempt: String,
        /// The state whose action is asked again.
        state_id: String,
        /// Who asked.
        by: RepromptedBy,
    },

    // Agent events
    AgentSessionStarted {
        session_id: String,
        harness: String,
        /// The action attempt this session belongs to.
        ///
        /// `#[serde(default)]` so an event log written before this field
        /// existed still deserializes, with `None` standing for "unknown".
        #[serde(default)]
        action_execution_id: Option<String>,
        /// The harness session this run resumed, if `resume_session` named one
        /// (D18).
        #[serde(default)]
        resumed_session: Option<String>,
        /// The model the run was asked for, when the workflow or the
        /// harness arguments name one. A harness left to its default says
        /// nothing here.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// The reasoning effort the run was asked for, likewise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },
    AgentSessionCompleted {
        session_id: String,
        /// The action attempt this session belongs to.
        #[serde(default)]
        action_execution_id: Option<String>,
        /// The harness's own session id, captured from its output.
        #[serde(default)]
        harness_session_id: Option<String>,
    },
    AgentSessionFailed {
        session_id: String,
        error: String,
        /// The action attempt this session belongs to.
        #[serde(default)]
        action_execution_id: Option<String>,
        /// The harness's own session id, when the harness reported one before
        /// failing.
        #[serde(default)]
        harness_session_id: Option<String>,
    },
    /// A permission denial that did not stop the step: the agent finished
    /// with a usable answer, or the denied call came from a subagent.
    PermissionDeniedIgnored {
        session_id: String,
        /// The action attempt this session belongs to.
        #[serde(default)]
        action_execution_id: Option<String>,
        tool_name: String,
        tool_use_id: String,
        /// The key parameter of the denied call on one line.
        summary: String,
        reason: Option<String>,
        /// The subagent that made the call; `None` for the main agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<SubagentRef>,
    },
    AgentMessage {
        session_id: String,
        content: String,
        role: String,
        /// The action attempt this message belongs to.
        #[serde(default)]
        action_execution_id: Option<String>,
    },

    // Decision events
    DecisionRequested {
        provider: String,
    },
    DecisionMade {
        provider: String,
        output_label: String,
        reasoning: Option<String>,
    },

    // Human interaction events
    HumanInputRequested {
        instruction: String,
        /// Why the agent or script step the request follows made its
        /// choice. `#[serde(default)]` so an event log written before this
        /// field still reads.
        #[serde(default)]
        reason: Option<String>,
        /// The values that choice required.
        #[serde(default)]
        required_values: Vec<RequiredValue>,
        /// The end of that step's answer.
        #[serde(default)]
        answer_tail: Option<String>,
        /// The key of the pending input this request opened (KTD9): a
        /// delivery carrying another key answers a request that is gone.
        #[serde(default)]
        episode: Option<String>,
    },
    /// A pending input stopped waiting: it was answered, or something else
    /// closed it (KTD9, R5).
    ///
    /// Every field but `input` is `#[serde(default)]`, so an event log
    /// written before they existed still reads — as an answer from the
    /// operator, which is all an input could be closed by back then.
    HumanInputReceived {
        /// The form's field values; empty when the input was closed without
        /// an answer, or answered with a label alone.
        input: serde_json::Value,
        /// Who closed it.
        #[serde(default)]
        answered_by: Option<AnsweredBy>,
        /// How it was closed; `None` in older logs means answered.
        #[serde(default)]
        close_reason: Option<InputCloseReason>,
        /// The key of the pending input that was closed.
        #[serde(default)]
        episode: Option<String>,
        /// The output label the answer chose explicitly, if it chose one.
        #[serde(default)]
        output_label: Option<String>,
        /// The step's artifacts, when the answer resolved a problem.
        #[serde(default)]
        artifacts: Option<serde_json::Value>,
        /// The step's `variables`, when the answer resolved a problem.
        #[serde(default)]
        variables: Option<serde_json::Value>,
        /// A free-text remark that came with the answer: for an observer's
        /// answer, the reason its script gave (R22).
        #[serde(default)]
        comment: Option<String>,
        /// The observer and its run, when an observer's script answered
        /// (`answered_by: observer`, R15).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observer: Option<crate::controller::TaskProvenance>,
    },
    HumanTransitionSelected {
        from_state: String,
        to_state: String,
    },

    /// A step needs an operator to settle what it ended with (KTD3, KTD4).
    ///
    /// Announces every new problem, so a client learns of one from the
    /// stream: for [`ProblemKind::Output`] the execution is `InputNeeded`
    /// on a pending input whose key is `episode`; for
    /// [`ProblemKind::Failure`] it stays `Failed`.
    ProblemRaised {
        /// The state the problem is in.
        state_id: String,
        /// The last attempt of that state's action.
        action_execution_id: String,
        /// What kind of problem it is.
        kind: ProblemKind,
        /// Why the step could not go on by itself.
        reason: String,
        /// The key of the pending input that asks the operator, if one does.
        #[serde(default)]
        episode: Option<String>,
    },

    // Conductor events (D55)
    /// The conductor began one invocation for this execution (R11).
    ///
    /// Not an action attempt: it opens nothing D23 reconciles, and the
    /// conductor's own marker is what survives a restart (KTD3, KTD11).
    ConductorStarted {
        /// The invocation this event opens; [`EventData::ConductorFinished`]
        /// names the same one.
        invocation_id: String,
        /// What asked for the invocation.
        trigger: ConductorTrigger,
        /// What the conductor is asked to do.
        purpose: ConductorPurpose,
        /// The episode the invocation is about (KTD9), when it is about one.
        #[serde(default)]
        episode: Option<String>,
    },
    /// The conductor's invocation ended, one way or another.
    ConductorFinished {
        /// The invocation that ended.
        invocation_id: String,
        /// How it ended.
        outcome: ConductorOutcome,
        /// Why it failed, when it did.
        #[serde(default)]
        error: Option<String>,
    },
    /// The conductor decided something about the execution (R31): recorded
    /// with its confidence and rationale so it can be read back — and, for
    /// a chosen output, undone (KTD13).
    ConductorDecision {
        /// The decision, as the conductor's store keys it.
        decision_id: String,
        /// What was decided.
        kind: ConductorDecisionKind,
        /// The state the decision is about.
        #[serde(default)]
        state_id: Option<String>,
        /// The output label chosen, for a decision that chooses one.
        #[serde(default)]
        output_label: Option<String>,
        /// The episode the decision belongs to (KTD9).
        #[serde(default)]
        episode: Option<String>,
        /// How sure the conductor was; absent means `low` (KTD6).
        #[serde(default)]
        confidence: Confidence,
        /// Why.
        #[serde(default)]
        rationale: Option<String>,
    },
    /// An operator undid a chosen output (a) of the conductor's (KTD13): the
    /// context from before it is back, and the step it settled is a
    /// problem again at the same state. Its agent step is not run again.
    ConductorDecisionUndone {
        /// The decision undone, as [`EventData::ConductorDecision`] named it.
        decision_id: String,
        /// The state the decision was about, and the problem is raised in.
        state_id: String,
        /// What undoing could not take back: a step after the decision that
        /// had already started, whose side effects stay.
        #[serde(default)]
        warning: Option<String>,
    },

    /// The conductor changed the model or the effort of a step at the
    /// owner's request. The values are the ones the step starts on:
    /// `to_*` is the stored entry after the clamp to the ceiling, `from_*` the
    /// setting before the change. `requested_*` is what was asked for.
    StepProfileChanged {
        step_id: String,
        #[serde(default)]
        from_model: Option<String>,
        #[serde(default)]
        from_effort: Option<String>,
        #[serde(default)]
        to_model: Option<String>,
        #[serde(default)]
        to_effort: Option<String>,
        #[serde(default)]
        requested_model: Option<String>,
        #[serde(default)]
        requested_effort: Option<String>,
        /// Whether a requested value was above the ceiling and was lowered
        /// to it.
        #[serde(default)]
        clamped: bool,
    },
    /// The conductor changed a global variable at the owner's request. The
    /// event is recorded when the value reaches the context: at once, or at
    /// the step boundary when a pass was running.
    VariableChangedByConductor {
        /// The variable, by its declared name.
        variable: String,
        /// The value before, `None` when the context had none.
        #[serde(default)]
        from: Option<serde_json::Value>,
        /// The value written.
        to: serde_json::Value,
    },

    // External events
    ExternalEventReceived {
        event_type: String,
        source: String,
        payload: serde_json::Value,
    },

    // Transition events
    /// The workflow itself set a variable of the step it was leaving, as
    /// the `set` of the label taken (never the step's own result).
    VariableSetByWorkflow {
        /// The variable, by its declared name.
        variable: String,
        /// The value written: a literal or a rendered template.
        value: serde_json::Value,
        state_id: String,
        output_label: String,
        /// Whether the variable is the step's own (`scope: local`) rather
        /// than a shared one.
        #[serde(default)]
        local: bool,
    },
    TransitionTaken {
        from_state: String,
        to_state: String,
        output_label: String,
    },
    EntryLimitReached {
        state_id: String,
        entries: u32,
        max_entries: u32,
    },
    EntryLimitDecision {
        state_id: String,
        decision: String,
    },
    EntryLimitCounterReset {
        state_id: String,
        previous_entries: u32,
    },

    // Artifact events
    ArtifactCreated {
        artifact_id: String,
        artifact_type: String,
        location: String,
    },

    // Error events
    Error {
        message: String,
        context: serde_json::Value,
    },
    /// Event written by a newer server version.
    #[serde(other)]
    Unrecognized,
}

/// Who asked an agent again for its output label (KTD7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepromptedBy {
    /// The engine's one generic reprompt.
    Engine,
    /// The conductor's reprompt with its own wording.
    Conductor,
}

impl RepromptedBy {
    /// The name as the event log spells it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Engine => "engine",
            Self::Conductor => "conductor",
        }
    }
}

/// Who closed a pending input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnsweredBy {
    /// A person, through the API (the TUI or the CLI).
    #[default]
    Operator,
    /// The conductor, acting on its own or on a confirmed proposal.
    Conductor,
    /// An observer's script, through `narsor-cli task decide` (R15); the
    /// event names the observer and its run.
    Observer,
}

/// Who answered an input, as a history line names them: `operator`,
/// `conductor`, or `observer NAME (run RUN)` when an observer's script
/// answered (R15, R22).
pub fn answer_author(
    answered_by: Option<AnsweredBy>,
    observer: Option<&crate::controller::TaskProvenance>,
) -> String {
    match observer {
        Some(observer) => format!(
            "observer {} (run {})",
            observer.observer_name, observer.run_id
        ),
        None => answered_by.unwrap_or_default().name().to_string(),
    }
}

impl AnsweredBy {
    /// The name as the event log spells it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Conductor => "conductor",
            Self::Observer => "observer",
        }
    }
}

/// How a pending input stopped waiting (R5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputCloseReason {
    /// Someone answered it.
    Answered,
    /// A manual or forced transition left the state it was asked in.
    Transition,
    /// An operator recovery started the state's action afresh.
    Recover,
    /// The execution was cancelled.
    Cancel,
    /// An undone decision of the conductor's moved the execution back to
    /// the step it settled (KTD13).
    Undo,
}

impl InputCloseReason {
    /// The name as the event log spells it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Answered => "answered",
            Self::Transition => "transition",
            Self::Recover => "recover",
            Self::Cancel => "cancel",
            Self::Undo => "undo",
        }
    }
}

/// What a [`EventData::ProblemRaised`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemKind {
    /// The step's action finished without a usable output label; the
    /// operator supplies it (`InputNeeded`, `ResolveOutput`).
    Output,
    /// The step's action failed; the execution stays `Failed` (KTD4).
    Failure,
}

impl ProblemKind {
    /// The name as the event log spells it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Output => "output",
            Self::Failure => "failure",
        }
    }
}

/// What asked the conductor for an invocation (KTD11).
///
/// Automatic triggers (F1, F3) are served before anything an operator asked
/// for; see [`ConductorTrigger::is_automatic`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConductorTrigger {
    /// F1: an agent step still has no usable output label after the
    /// engine's reprompt.
    OutputRescue,
    /// F3: a step failed after its `retry_policy` ran out.
    StepFailure,
    /// F4: an operator wrote in the conductor's chat.
    Chat,
    /// R30: a `human` gate was entered and can be summarized.
    Annotation,
    /// The task has no title and the runner asks for one.
    Title,
    /// A `decision` step declared `by: conductor` was entered.
    DecisionStep,
    /// A value this build does not know: written by a newer one, or by an
    /// older one that still had the conductor profile the steps (`profile`).
    #[serde(other)]
    Unrecognized,
}

impl ConductorTrigger {
    /// The name as the event log spells it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::OutputRescue => "output_rescue",
            Self::StepFailure => "step_failure",
            Self::Chat => "chat",
            Self::Annotation => "annotation",
            Self::Title => "title",
            Self::DecisionStep => "decision_step",
            Self::Unrecognized => "unrecognized",
        }
    }

    /// Whether the engine raised this trigger by itself (F1, F3) rather
    /// than an operator — which is what puts it first in the queue and
    /// makes a failed invocation a problem (KTD11, KTD12).
    pub fn is_automatic(&self) -> bool {
        matches!(
            self,
            Self::OutputRescue | Self::StepFailure | Self::DecisionStep
        )
    }

    /// Whether the pass that waits for the answer runs the invocation
    /// inline, under its own claim: the label rescue (F1) and a decision
    /// step of the conductor's.
    pub fn is_inline(&self) -> bool {
        matches!(self, Self::OutputRescue | Self::DecisionStep)
    }

    /// Whether an invocation for this trigger works beside the execution,
    /// without its claim, and is stopped through the registry of advisory
    /// interrupts (KTD10): everything but the inline ones.
    pub fn is_advisory(&self) -> bool {
        !self.is_inline()
    }
}

/// What the conductor is asked to do in one invocation — the "working on
/// what" of R11.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConductorPurpose {
    /// Choose the output of a step whose agent gave none (F1).
    ChooseOutput,
    /// Choose the output after the conductor's own reprompt failed too: a
    /// second reprompt is no longer allowed (R17).
    ChooseOutputAfterReprompt,
    /// Answer, or hand to the operator, a question the agent asked in reply
    /// to a request for its output label.
    AnswerAgentQuestion,
    /// Diagnose a failed step and propose what to do (F3).
    DiagnoseFailure,
    /// Answer the operator's chat message (F4).
    ReplyToChat,
    /// Summarize a `human` gate for the operator (R30).
    SummarizeGate,
    /// Give a task the operator named no title a short one.
    GenerateTitle,
    /// Pick the label of a `decision` step declared `by: conductor`.
    DecideFork,
    /// A value this build does not know: written by a newer one, or by an
    /// older one that still had the conductor profile the steps
    /// (`profile_steps`).
    #[serde(other)]
    Unrecognized,
}

impl ConductorPurpose {
    /// The name as the event log spells it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::ChooseOutput => "choose_output",
            Self::ChooseOutputAfterReprompt => "choose_output_after_reprompt",
            Self::AnswerAgentQuestion => "answer_agent_question",
            Self::DiagnoseFailure => "diagnose_failure",
            Self::ReplyToChat => "reply_to_chat",
            Self::SummarizeGate => "summarize_gate",
            Self::GenerateTitle => "generate_title",
            Self::DecideFork => "decide_fork",
            Self::Unrecognized => "unrecognized",
        }
    }
}

/// How a conductor invocation ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConductorOutcome {
    /// It answered.
    Completed,
    /// It could not answer: a process error, a timeout, an unusable
    /// response (R24).
    Failed,
    /// Someone stopped it before it answered.
    Interrupted,
}

impl ConductorOutcome {
    /// The name as the event log spells it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

/// What a [`EventData::ConductorDecision`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConductorDecisionKind {
    /// (a): the step completes with an output the conductor chose.
    ChooseOutput,
    /// (b): the agent is asked again, in the conductor's own words.
    Reprompt,
    /// (c): the step becomes a problem for the operator.
    Escalate,
    /// The failed step is tried once more (R21).
    Retry,
    /// A proposal the operator confirmed was carried out (R28).
    ExecuteProposal,
    /// The conductor answered a question the agent asked, in the
    /// operator's place (`autopilot`).
    AnswerQuestion,
    /// A value this build does not know, written by a newer one.
    #[serde(other)]
    Unrecognized,
}

impl ConductorDecisionKind {
    /// The name as the event log spells it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::ChooseOutput => "choose_output",
            Self::Reprompt => "reprompt",
            Self::Escalate => "escalate",
            Self::Retry => "retry",
            Self::ExecuteProposal => "execute_proposal",
            Self::AnswerQuestion => "answer_question",
            Self::Unrecognized => "unrecognized",
        }
    }
}

/// How sure the conductor was of a decision (KTD6). Anything it does not
/// declare is `low`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// Sure enough to act without the operator.
    High,
    /// Not sure enough; the default.
    #[default]
    Low,
}

impl Confidence {
    /// The name as the event log spells it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Low => "low",
        }
    }
}

impl EventData {
    /// A [`EventData::HumanInputReceived`] carrying field values and nothing
    /// more — how every answer was recorded before the event said who gave
    /// it and how the input was closed.
    pub fn human_input_received(input: serde_json::Value) -> Self {
        Self::HumanInputReceived {
            input,
            answered_by: None,
            close_reason: None,
            episode: None,
            output_label: None,
            artifacts: None,
            variables: None,
            comment: None,
            observer: None,
        }
    }
}

impl Event {
    /// Creates a new event
    pub fn new(workflow_execution_id: String, data: EventData, sequence: u64) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            workflow_execution_id,
            timestamp: Utc::now(),
            data,
            sequence,
        }
    }

    /// Returns a human-readable description of the event
    /// A one-line description of the event for an operator.
    ///
    /// This is what the CLI's `events` listing and the TUI's event stream
    /// show, so every variant is spelled out and there is deliberately no
    /// catch-all: a new [`EventData`] variant must fail to compile here rather
    /// than quietly leaking a Rust `Debug` dump into the interface.
    pub fn description(&self) -> String {
        match &self.data {
            EventData::WorkflowStarted {
                workflow_id,
                workflow_version,
                ..
            } => {
                format!("Workflow '{workflow_id}' (version {workflow_version}) started")
            }
            EventData::WorkflowPaused { reason } => format!("Workflow paused: {reason}"),
            EventData::WorkflowResumed => "Workflow resumed".to_string(),
            EventData::WorkflowCompleted { .. } => "Workflow completed".to_string(),
            EventData::WorkflowFailed { error } => format!("Workflow failed: {error}"),
            EventData::WorkflowCancelled { reason } => format!("Workflow cancelled: {reason}"),

            EventData::StateEntered { state_id } => format!("Entered state '{state_id}'"),
            EventData::StateExited {
                state_id,
                output_label,
            } => {
                format!("Left state '{state_id}' with '{output_label}'")
            }

            EventData::ActionStarted {
                action_type,
                state_id,
                ..
            } => {
                format!("Action '{action_type}' started in state '{state_id}'")
            }
            EventData::ActionCompleted { output_label, .. } => {
                format!("Action completed with '{output_label}'")
            }
            EventData::ActionFailed { error, .. } => format!("Action failed: {error}"),
            EventData::ActionAttemptFailed {
                error, retry_in_ms, ..
            } => {
                format!("Attempt failed: {error} (retrying in {retry_in_ms}ms)")
            }
            EventData::ActionRetrying { retry_count, .. } => {
                format!("Retrying the action (attempt {})", retry_count + 1)
            }
            EventData::ActionOutputRejected { reason, .. } => {
                format!("Output rejected: {}", first_line(reason))
            }
            EventData::ActionWaitingForUsageLimit {
                harness, resets_at, ..
            } => match resets_at {
                Some(resets_at) => format!(
                    "Waiting for the usage limit of '{harness}' to reset at {}",
                    resets_at.format("%Y-%m-%d %H:%M UTC")
                ),
                None => format!("Waiting for the usage limit of '{harness}' to reset"),
            },
            EventData::ActionResumedAfterUsageLimit { .. } => {
                "The action goes on after the usage limit".to_string()
            }
            EventData::OutputReprompted { by, .. } => {
                format!("Asked the agent again for its output (by {})", by.name())
            }

            EventData::AgentSessionStarted { harness, .. } => {
                format!("Agent session started on '{harness}'")
            }
            EventData::AgentSessionCompleted { .. } => "Agent session completed".to_string(),
            EventData::AgentSessionFailed { error, .. } => {
                format!("Agent session failed: {error}")
            }
            EventData::PermissionDeniedIgnored {
                tool_name, source, ..
            } => match source {
                Some(subagent) => format!(
                    "Permission denial ignored: {tool_name} of subagent '{}'",
                    subagent.name
                ),
                None => format!("Permission denial ignored: {tool_name} of the agent"),
            },
            EventData::AgentMessage { role, content, .. } => {
                format!("Agent message ({role}): {}", first_line(content))
            }

            EventData::DecisionRequested { provider } => {
                format!("Decision requested from '{provider}'")
            }
            EventData::DecisionMade {
                provider,
                output_label,
                ..
            } => {
                format!("Decision '{output_label}' made by '{provider}'")
            }

            EventData::HumanInputRequested { instruction, .. } => {
                format!("Waiting for a human: {}", first_line(instruction))
            }
            EventData::HumanInputReceived {
                input,
                answered_by,
                close_reason,
                output_label,
                observer,
                ..
            } => {
                let by = answer_author(*answered_by, observer.as_ref());
                match close_reason {
                    Some(reason) if *reason != InputCloseReason::Answered => {
                        format!("Human input closed by {} ({by})", reason.name())
                    }
                    _ => match output_label {
                        Some(label) => format!(
                            "Human input received from {by}: '{label}', {}",
                            summarize_input(input)
                        ),
                        None => {
                            format!("Human input received from {by}: {}", summarize_input(input))
                        }
                    },
                }
            }
            EventData::ProblemRaised {
                state_id,
                kind,
                reason,
                ..
            } => {
                format!(
                    "Problem ({}) in state '{state_id}': {}",
                    kind.name(),
                    first_line(reason)
                )
            }
            EventData::HumanTransitionSelected {
                from_state,
                to_state,
            } => {
                format!("Human chose the transition {from_state} -> {to_state}")
            }

            EventData::ConductorStarted { purpose, .. } => {
                format!("Conductor started: {}", purpose.name())
            }
            EventData::ConductorFinished { outcome, error, .. } => match error {
                Some(error) => format!(
                    "Conductor finished ({}): {}",
                    outcome.name(),
                    first_line(error)
                ),
                None => format!("Conductor finished ({})", outcome.name()),
            },
            EventData::ConductorDecision {
                kind,
                output_label,
                confidence,
                ..
            } => match output_label {
                Some(label) => format!(
                    "Conductor decided to {} '{label}' ({} confidence)",
                    kind.name(),
                    confidence.name()
                ),
                None => format!(
                    "Conductor decided to {} ({} confidence)",
                    kind.name(),
                    confidence.name()
                ),
            },

            EventData::ConductorDecisionUndone {
                decision_id,
                state_id,
                ..
            } => format!("Conductor decision {decision_id} undone: back to '{state_id}'"),

            EventData::StepProfileChanged {
                step_id,
                to_model,
                to_effort,
                clamped,
                ..
            } => format!(
                "Conductor set the profile of '{step_id}' to model {} and effort {}{}",
                to_model.as_deref().unwrap_or("default"),
                to_effort.as_deref().unwrap_or("default"),
                if *clamped {
                    " (clamped to the ceiling)"
                } else {
                    ""
                }
            ),
            EventData::VariableChangedByConductor { variable, to, .. } => {
                format!("Conductor set variable '{variable}' to {to}")
            }

            EventData::ExternalEventReceived {
                event_type, source, ..
            } => {
                format!("External event '{event_type}' from '{source}'")
            }

            EventData::VariableSetByWorkflow {
                variable,
                state_id,
                output_label,
                ..
            } => {
                format!("Workflow set '{variable}' leaving '{state_id}' on '{output_label}'")
            }
            EventData::TransitionTaken {
                from_state,
                to_state,
                output_label,
            } => {
                format!("Transition {from_state} -> {to_state} on '{output_label}'")
            }
            EventData::EntryLimitReached {
                state_id,
                entries,
                max_entries,
            } => {
                format!("State '{state_id}' reached its entry limit ({entries}/{max_entries})")
            }
            EventData::EntryLimitDecision { state_id, decision } => {
                format!("Entry limit decision for '{state_id}': {decision}")
            }
            EventData::EntryLimitCounterReset {
                state_id,
                previous_entries,
            } => {
                format!("Entry counter for '{state_id}' reset from {previous_entries}")
            }

            EventData::ArtifactCreated {
                artifact_type,
                location,
                ..
            } => {
                format!("Artifact '{artifact_type}' created at {location}")
            }

            EventData::Error { message, .. } => format!("Error: {message}"),
            EventData::Unrecognized => "Unknown event from a newer version".to_string(),
        }
    }
}

impl From<ProblemKind> for ProblemKindDto {
    fn from(kind: ProblemKind) -> Self {
        match kind {
            ProblemKind::Output => Self::Output,
            ProblemKind::Failure => Self::Failure,
        }
    }
}

impl From<ConductorPurpose> for ConductorPurposeDto {
    fn from(purpose: ConductorPurpose) -> Self {
        match purpose {
            ConductorPurpose::ChooseOutput => Self::ChooseOutput,
            ConductorPurpose::ChooseOutputAfterReprompt => Self::ChooseOutputAfterReprompt,
            ConductorPurpose::AnswerAgentQuestion => Self::AnswerAgentQuestion,
            ConductorPurpose::DiagnoseFailure => Self::DiagnoseFailure,
            ConductorPurpose::ReplyToChat => Self::ReplyToChat,
            ConductorPurpose::SummarizeGate => Self::SummarizeGate,
            ConductorPurpose::GenerateTitle => Self::GenerateTitle,
            ConductorPurpose::DecideFork => Self::DecideFork,
            ConductorPurpose::Unrecognized => Self::Unrecognized,
        }
    }
}

impl From<ConductorTrigger> for ConductorTriggerDto {
    fn from(trigger: ConductorTrigger) -> Self {
        match trigger {
            ConductorTrigger::OutputRescue => Self::OutputRescue,
            ConductorTrigger::StepFailure => Self::StepFailure,
            ConductorTrigger::Chat => Self::Chat,
            ConductorTrigger::Annotation => Self::Annotation,
            ConductorTrigger::Title => Self::Title,
            ConductorTrigger::DecisionStep => Self::DecisionStep,
            ConductorTrigger::Unrecognized => Self::Unrecognized,
        }
    }
}

/// The first line of a multi-line string, trimmed and elided, so a long agent
/// prompt cannot break a one-line-per-event listing.
fn first_line(text: &str) -> String {
    const LIMIT: usize = 80;
    let line = text.lines().next().unwrap_or("").trim();

    if line.chars().count() <= LIMIT {
        return line.to_string();
    }
    let cut: String = line.chars().take(LIMIT).collect();
    format!("{cut}…")
}

/// Names the fields a human filled in, without echoing their values — the
/// values are in the context, and a free-text answer can be arbitrarily long.
fn summarize_input(input: &serde_json::Value) -> String {
    match input.as_object() {
        Some(fields) if !fields.is_empty() => {
            let names: Vec<&str> = fields.keys().map(String::as_str).collect();
            names.join(", ")
        }
        Some(_) => "no fields".to_string(),
        None => first_line(&input.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ConductorDecisionKind, ConductorPurpose, ConductorTrigger, Event, EventData, SubagentRef,
    };
    use crate::api::{ConductorPurposeDto, ConductorTriggerDto};

    fn ignored_denial(source: Option<SubagentRef>) -> EventData {
        EventData::PermissionDeniedIgnored {
            session_id: "session-1".into(),
            action_execution_id: Some("attempt-1".into()),
            tool_name: "Bash".into(),
            tool_use_id: "toolu_9".into(),
            summary: "cargo test".into(),
            reason: Some("Brak zgody".into()),
            source,
        }
    }

    #[test]
    fn ignored_denial_roundtrips_for_main_agent_and_subagent() {
        let subagent = SubagentRef {
            id: "toolu_1".into(),
            name: "Testy".into(),
        };
        for source in [None, Some(subagent)] {
            let event = Event::new("execution-1".into(), ignored_denial(source), 3);

            let json = serde_json::to_string(&event).unwrap();
            let back: Event = serde_json::from_str(&json).unwrap();

            assert_eq!(
                serde_json::to_value(&back).unwrap(),
                serde_json::to_value(&event).unwrap()
            );
        }
    }

    #[test]
    fn ignored_denial_has_its_own_wire_type_and_a_summary_with_the_tool() {
        let event = Event::new("execution-1".into(), ignored_denial(None), 3);

        let value = serde_json::to_value(&event).unwrap();

        assert_eq!(value["data"]["type"], "permission_denied_ignored");
        assert!(event.description().contains("Bash"));
    }

    #[test]
    fn event_keeps_the_existing_persisted_wire_shape() {
        let event = Event::new("execution-1".into(), EventData::WorkflowResumed, 7);
        let value = serde_json::to_value(event).unwrap();

        assert_eq!(value["workflow_execution_id"], "execution-1");
        assert_eq!(value["sequence"], 7);
        assert_eq!(value["data"]["type"], "workflow_resumed");
    }

    #[test]
    fn unknown_event_type_decodes_to_fallback_variant() {
        let data: EventData =
            serde_json::from_value(serde_json::json!({"type":"future_event","value":1})).unwrap();
        assert!(matches!(data, EventData::Unrecognized));
    }

    #[test]
    fn an_unknown_conductor_value_decodes_to_its_fallback_variant() {
        let future = serde_json::json!("future_value");

        assert_eq!(
            serde_json::from_value::<ConductorTrigger>(future.clone()).unwrap(),
            ConductorTrigger::Unrecognized
        );
        assert_eq!(
            serde_json::from_value::<ConductorPurpose>(future.clone()).unwrap(),
            ConductorPurpose::Unrecognized
        );
        assert_eq!(
            serde_json::from_value::<ConductorDecisionKind>(future.clone()).unwrap(),
            ConductorDecisionKind::Unrecognized
        );
        assert_eq!(
            serde_json::from_value::<ConductorTriggerDto>(future.clone()).unwrap(),
            ConductorTriggerDto::Unrecognized
        );
        assert_eq!(
            serde_json::from_value::<ConductorPurposeDto>(future).unwrap(),
            ConductorPurposeDto::Unrecognized
        );
    }

    #[test]
    fn a_conductor_event_of_the_removed_step_profiling_still_decodes() {
        let data: EventData = serde_json::from_value(serde_json::json!({
            "type": "conductor_started",
            "invocation_id": "inv-1",
            "trigger": "profile",
            "purpose": "profile_steps",
        }))
        .unwrap();

        let EventData::ConductorStarted {
            trigger, purpose, ..
        } = data
        else {
            panic!("expected a conductor start, got {data:?}");
        };
        assert_eq!(trigger, ConductorTrigger::Unrecognized);
        assert_eq!(purpose, ConductorPurpose::Unrecognized);
        assert_eq!(
            ConductorTriggerDto::from(trigger),
            ConductorTriggerDto::Unrecognized
        );
        assert_eq!(
            ConductorPurposeDto::from(purpose),
            ConductorPurposeDto::Unrecognized
        );
        assert_eq!(
            serde_json::from_value::<ConductorTriggerDto>(serde_json::json!("profile")).unwrap(),
            ConductorTriggerDto::Unrecognized
        );
        assert_eq!(
            serde_json::from_value::<ConductorPurposeDto>(serde_json::json!("profile_steps"))
                .unwrap(),
            ConductorPurposeDto::Unrecognized
        );
    }

    #[test]
    fn an_unknown_conductor_trigger_is_neither_automatic_nor_inline() {
        assert!(!ConductorTrigger::Unrecognized.is_automatic());
        assert!(!ConductorTrigger::Unrecognized.is_inline());
    }

    #[test]
    fn an_action_event_written_before_reason_and_error_type_still_decodes() {
        let completed: EventData = serde_json::from_value(serde_json::json!({
            "type": "action_completed",
            "action_execution_id": "act-1",
            "output_label": "done",
        }))
        .unwrap();
        let failed: EventData = serde_json::from_value(serde_json::json!({
            "type": "action_failed",
            "action_execution_id": "act-1",
            "error": "boom",
        }))
        .unwrap();

        assert!(matches!(
            completed,
            EventData::ActionCompleted { reason: None, ref additional_data, ref warnings, .. }
                if additional_data.is_empty() && warnings.is_empty()
        ));
        assert!(matches!(
            failed,
            EventData::ActionFailed {
                error_type: None,
                ..
            }
        ));
    }

    #[test]
    fn entry_limit_events_have_stable_wire_names_and_operator_descriptions() {
        let reached = Event::new(
            "execution-1".into(),
            EventData::EntryLimitReached {
                state_id: "review".into(),
                entries: 5,
                max_entries: 5,
            },
            8,
        );
        assert_eq!(
            reached.description(),
            "State 'review' reached its entry limit (5/5)"
        );
        let value = serde_json::to_value(reached).unwrap();
        assert_eq!(value["data"]["type"], "entry_limit_reached");
    }
}
