//! Action executors.
//!
//! Every action type of `docs/dev/workflow-schema.md` §3.3 — `script`, `agent`, `human`
//! and `wait` — is executed through the single [`ActionExecutor`] trait, so the
//! engine loop stays the same no matter what the state actually does.
//!
//! # Contract
//!
//! An executor receives an [`ActionRequest`]: the action configuration **with
//! templates already expanded** by [`crate::workflow::TemplateScope::render_action`],
//! the workspace the action runs in, the time limit, and the id of the
//! [`crate::domain::ActionExecution`] that owns the attempt. It returns either
//! an [`ActionOutcome`] or an [`ActionError`].
//!
//! Two rules hold for every implementation:
//!
//! * **No rendering.** The configuration arrives expanded; an executor that
//!   rendered again would expand a `{{ ... }}` that a variable's *value*
//!   happened to contain, which §3.3 forbids (substitution is single-pass).
//! * **No label validation.** An executor reports the raw output label it
//!   observed, even one the state does not declare in its `choices`. The
//!   engine (U7) compares it against the state and produces the error message,
//!   because only the engine knows the state.
//!
//! # Async without `async-trait`
//!
//! `async fn` in traits is not usable for `dyn` dispatch in this edition, and
//! the engine needs `Box<dyn ActionExecutor>` to pick an executor at runtime.
//! So the async is hand-rolled the way `#[async_trait]` would desugar it: the
//! method returns a boxed, pinned, `Send` future borrowing `self` and the
//! request. Implementors write an `async move` block and box it; see
//! [`ScriptExecutor::execute`] for the shape to copy.

pub mod agent;
pub mod answer;
pub mod harness;
pub mod human;
pub(crate) mod process_group;
pub mod profile;
pub mod scope;
pub mod script;
pub(crate) mod session;

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use narsor_protocol::chat::{PromptAuthor, PromptPurpose};

use crate::domain::{
    ActionConfig, ActionError, ActionResult, ArtifactDefinition, ChoiceDefinition, OutputLabel,
    State, VariableDefinition, WorkflowDefinition, Workspace,
};
use crate::persistence::ConversationStore;

pub use agent::{AgentExecutor, DefaultHarnessSource};
pub use answer::ChoiceAnswer;
pub use harness::{
    AgentRequest, AgentRunEnding, ClaudeCodeAdapter, CodexAdapter, ContextContent, ContextFile,
    ContextFiles, ContextSource, FinishedRun, HarnessAdapter, HarnessRegistry, HarnessRun,
    OpenCodeAdapter, RunObservers, RunStarted,
};
pub use human::{
    check_gate_answer, ConductorAnalysis, HumanActionError, HumanExecutor, HumanInputDelivery,
    HumanInputRequest, InputContinuation, OutputProblem, OutputRequirement, PendingHumanInput,
    PermissionDecision, PermissionDecisionKind, PermissionDenialDetails, PermissionGrantScope,
    PermissionRequestDetails, RejectedAnswer, ResumedHumanAction,
};
pub use profile::ProfileExecutor;
pub use scope::{ScopedRepository, StepScope};
pub use script::ScriptExecutor;
pub use session::{AgentEventSink, LoggingEventSink, UsageReporter};

/// Environment variable carrying the [`crate::domain::ActionExecution`] id into
/// the child process.
///
/// Per D24 the id is an idempotency key: a script (or agent) that is retried
/// after a crash sees the same value for the same attempt and can recognise
/// work it has already done.
pub const ACTION_ID_ENV_VAR: &str = "ORCHESTRATOR_ACTION_ID";

pub use crate::domain::TIMEOUT_LABEL;

/// Everything an executor needs for one attempt at one action.
#[derive(Debug, Clone, Copy)]
pub struct ActionRequest<'a> {
    /// The action configuration, templates already expanded (U4).
    pub action: &'a ActionConfig,

    /// The workspace of the execution. `workspace.path` is the primary
    /// repository directory and the default working directory of the action.
    pub workspace: &'a Workspace,

    /// Time limit for the whole attempt. `None` means no limit.
    pub timeout: Option<Duration>,

    /// Id of the owning [`crate::domain::ActionExecution`], passed to child
    /// processes as [`ACTION_ID_ENV_VAR`].
    pub action_execution_id: &'a str,

    /// Id of the execution this attempt belongs to, where the caller knows it.
    ///
    /// Only an executor that records something *of its own* in the execution's
    /// event log needs it — [`AgentExecutor`], whose harness session starts
    /// before there is a result and can fail without one. Every other executor
    /// says everything it has to say through its return value, and the engine
    /// writes the log. `None` means "nobody is listening": the run is
    /// unaffected and the events go nowhere.
    pub execution_id: Option<&'a str>,

    /// Where this attempt's conversation is recorded (U3), when there is one
    /// to write to.
    ///
    /// Only [`AgentExecutor`] writes to it; every other executor ignores it.
    /// `None` means the same as it does for `execution_id`: a direct unit
    /// test with nothing wired up, where writing a conversation would have
    /// nowhere meaningful to land.
    pub conversation_store: Option<&'a ConversationStore>,

    /// What the state lets its action answer with (KTD1).
    ///
    /// Informational only — the "no label validation" rule above still
    /// holds. [`AgentExecutor`] describes it in the output contract it
    /// appends to the prompt, so the agent is told the permitted choices,
    /// the step's variables and artifacts (and what each one means) by the
    /// engine rather than by the prompt's author. Empty means the caller
    /// supplied none, and the contract then asks for whatever label the task
    /// names.
    pub contract: StepContract<'a>,

    /// Why this attempt's prompt is sent: the step's own prompt
    /// ([`PromptPurpose::Step`], the default) or a reprompt asking the agent
    /// again for its output label. Only [`AgentExecutor`] reads it, to record
    /// the prompt in the conversation.
    pub purpose: PromptPurpose,

    /// Who wrote the prompt, for the conversation. `None` lets
    /// [`AgentExecutor`] decide from `purpose`.
    pub author: Option<PromptAuthor>,

    /// What the step may touch (KTD5). `None` means a step without a
    /// `workspace` section: every repository, starting in the primary one.
    pub scope: Option<&'a StepScope>,

    /// The workflow the step belongs to and the step's id, where the caller
    /// knows them. Only [`ProfileExecutor`] reads it: it lists the other
    /// steps of the workflow for its agent. `None` in a direct call with
    /// nothing wired up.
    pub workflow: Option<StepInWorkflow<'a>>,
}

/// A step and the workflow it belongs to.
#[derive(Debug, Clone, Copy)]
pub struct StepInWorkflow<'a> {
    /// The workflow, as the execution runs it.
    pub definition: &'a WorkflowDefinition,
    /// The step the action runs in.
    pub step_id: &'a str,
}

impl<'a> ActionRequest<'a> {
    /// Builds a request without a time limit.
    pub fn new(
        action: &'a ActionConfig,
        workspace: &'a Workspace,
        action_execution_id: &'a str,
    ) -> Self {
        Self {
            action,
            workspace,
            timeout: None,
            action_execution_id,
            execution_id: None,
            conversation_store: None,
            contract: StepContract::default(),
            purpose: PromptPurpose::Step,
            author: None,
            scope: None,
            workflow: None,
        }
    }

    /// Returns the same request naming the step `step_id` of `definition`
    /// it runs in.
    pub fn with_workflow(mut self, definition: &'a WorkflowDefinition, step_id: &'a str) -> Self {
        self.workflow = Some(StepInWorkflow {
            definition,
            step_id,
        });
        self
    }

    /// Returns the same request restricted to `scope`.
    pub fn with_scope(mut self, scope: &'a StepScope) -> Self {
        self.scope = Some(scope);
        self
    }

    /// The step's scope: the one given, else the default for the workspace.
    pub fn step_scope(&self) -> StepScope {
        self.scope
            .cloned()
            .unwrap_or_else(|| StepScope::resolve(None, self.workspace))
    }

    /// Returns the same request with a time limit applied.
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Returns the same request naming the execution it belongs to.
    pub fn with_execution_id(mut self, execution_id: &'a str) -> Self {
        self.execution_id = Some(execution_id);
        self
    }

    /// Returns the same request naming where its conversation is recorded.
    pub fn with_conversation_store(mut self, store: &'a ConversationStore) -> Self {
        self.conversation_store = Some(store);
        self
    }

    /// Returns the same request carrying the state's contract.
    pub fn with_contract(mut self, contract: StepContract<'a>) -> Self {
        self.contract = contract;
        self
    }

    /// Returns the same request whose prompt `author` wrote.
    pub fn with_author(mut self, author: PromptAuthor) -> Self {
        self.author = Some(author);
        self
    }

    /// Returns the same request sent for `purpose`.
    pub fn with_purpose(mut self, purpose: PromptPurpose) -> Self {
        self.purpose = purpose;
        self
    }
}

/// The answer a step accepts: its variables and artifacts, each with what it
/// is, and its choices, each with what it requires (KTD1).
#[derive(Debug, Clone, Copy, Default)]
pub struct StepContract<'a> {
    /// The variables the step defines, in declaration order.
    pub variables: &'a [VariableDefinition],
    /// The artifacts the step defines, in declaration order.
    pub artifacts: &'a [ArtifactDefinition],
    /// The choices that end the step, in declaration order.
    pub choices: &'a [ChoiceDefinition],
}

impl<'a> StepContract<'a> {
    /// The contract `state` declares.
    pub fn of(state: &'a State) -> Self {
        Self {
            variables: &state.variables,
            artifacts: &state.artifacts,
            choices: &state.choices,
        }
    }

    /// Whether the step has one `exit` and no label for the action to
    /// choose.
    pub fn has_exit(&self) -> bool {
        self.choices.iter().any(ChoiceDefinition::is_exit)
    }
}

/// How an attempt ended, short of failing outright.
#[derive(Debug, Clone)]
pub enum ActionOutcome {
    /// The action ran to completion and produced a label.
    Completed(ActionResult),

    /// The time limit ran out and the action was stopped.
    ///
    /// This is deliberately *not* resolved to a label inside the executor: an
    /// executor does not know the state's `choices`, and §3.3.B makes the
    /// `timeout` label conditional on the state declaring it. The engine calls
    /// [`TimedOutAction::resolve`] with the declared labels in hand, which
    /// keeps all `choices` knowledge in one place (U7).
    TimedOut(TimedOutAction),

    /// The action neither finished nor ran out of time: it is waiting for
    /// something outside this process, and the current pass ends here.
    ///
    /// Added in U6 for `HumanAction`, which suspends the moment its state is
    /// entered (§3.3.C). It is a third outcome rather than a separate code path
    /// beside the trait so that U7 handles every way an attempt can end in one
    /// place, and so that another thing to wait for plugs in as another
    /// [`SuspendedAction`] variant without touching the loop again.
    ///
    /// Suspending is deliberately inert on its own: an executor reports it and
    /// does nothing else. Pausing the execution and recording the request
    /// durably belongs to the engine — see [`human::suspend`].
    Suspended(SuspendedAction),
}

impl ActionOutcome {
    /// The result, if the action completed.
    pub fn result(&self) -> Option<&ActionResult> {
        match self {
            Self::Completed(result) => Some(result),
            Self::TimedOut(_) | Self::Suspended(_) => None,
        }
    }

    /// What the action is waiting for, if it suspended.
    pub fn suspended(&self) -> Option<&SuspendedAction> {
        match self {
            Self::Suspended(suspended) => Some(suspended),
            Self::Completed(_) | Self::TimedOut(_) => None,
        }
    }
}

/// What an attempt suspended on.
///
/// One variant per thing narsor can wait for.
#[derive(Debug, Clone)]
pub enum SuspendedAction {
    /// A person has to fill in the form described by the request (§3.3.C).
    AwaitingHumanInput(HumanInputRequest),
    /// An agent has completed its current turn but needs an answer before the
    /// same workflow state can continue. This is not a workflow output and
    /// must therefore never select a transition.
    AwaitingAgentInput(HumanInputRequest),
    /// The harness stopped because its subscription usage limit is
    /// exhausted. The session is not over: it goes on once the limit
    /// resets. Not a failure of the attempt.
    AwaitingUsageLimit(UsageLimitStopped),
}

/// A harness session that stopped on an exhausted subscription usage limit.
#[derive(Debug, Clone)]
pub struct UsageLimitStopped {
    /// The harness that stopped.
    pub harness: String,
    /// The harness's own session id, which the attempt continues.
    pub harness_session_id: String,
    /// When the exhausted window resets, when the harness said.
    pub resets_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The error the run is when nothing waits for the limit: a caller
    /// other than a workflow step returns it, as for any failed run.
    pub error: ActionError,
}

/// An attempt that was stopped because it ran out of time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedOutAction {
    /// The limit that was exceeded.
    pub timeout: Duration,

    /// What was stopped, for the error message (e.g. `script './build.sh'`).
    pub subject: String,
}

impl TimedOutAction {
    /// Turns the timeout into a `timeout` result when the state declares that
    /// label — with a reason naming the limit, for the gate it may lead to
    /// (KTD11) — and into an action error when it does not.
    ///
    /// A state that maps exit code 124 to some label is unaffected: that is an
    /// ordinary exit-code mapping of a process that finished on its own, and
    /// never reaches here.
    pub fn resolve(self, declared_outputs: &[OutputLabel]) -> Result<ActionResult, ActionError> {
        let seconds = self.timeout.as_secs_f64();

        if declared_outputs.iter().any(|label| label == TIMEOUT_LABEL) {
            return Ok(ActionResult {
                reason: format!("step exceeded the time limit of {seconds}s"),
                data: serde_json::json!({ "timeout_secs": seconds }),
                ..ActionResult::new(TIMEOUT_LABEL)
            });
        }

        Err(ActionError {
            message: format!(
                "{} exceeded its time limit of {seconds}s and was killed, \
                 but the state does not declare a '{TIMEOUT_LABEL}' output",
                self.subject
            ),
            error_type: Some("timeout".to_string()),
            details: Some(serde_json::json!({
                "timeout_secs": seconds,
                "declared_outputs": declared_outputs,
            })),
        })
    }
}

/// Runs one action of one state.
///
/// Implemented by [`ScriptExecutor`] (U5) and, next, by the human, agent and
/// wait executors. See the module documentation for the contract and for the
/// hand-rolled async shape every implementation follows.
pub trait ActionExecutor: Send + Sync {
    /// Executes the action described by `request`.
    ///
    /// `Err` means the action could not produce a label at all (the command did
    /// not start, the process died from a signal, the configuration was of the
    /// wrong type). A label the state does not declare is *not* an error here —
    /// it is returned as-is and judged by the engine.
    fn execute<'a>(
        &'a self,
        request: ActionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ActionOutcome, ActionError>> + Send + 'a>>;
}
