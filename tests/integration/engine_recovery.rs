//! Integration tests for reconciliation after a crash (U7, D23).
//!
//! A crash is simulated by writing exactly what a crashed process would have
//! left behind — a `state.json` that still says `Running` and an event log that
//! stops in the middle of a step — rather than by killing a child process,
//! because the interesting variable is *where* the log stops, and that is
//! easier to place precisely than a signal.

use crate::engine_support;

use std::sync::Arc;

use engine_support::{workflow, AgentTurn, Harness, ScriptedAgentExecutor};
use narsor_engine::conductor::assembly::assemble;
use narsor_engine::conductor::{
    ConductorInvoker, ConductorRegistry, ConductorState, ConductorStore, Invocation,
    InvocationOutcome, PendingInvocation, QueuedRequest, SavedDecision,
};
use narsor_engine::domain::{
    ConductorDecisionKind, ConductorPurpose, ConductorTrigger, Confidence, EventData,
    ExecutionStatus, RepositoryDefinition, RepositorySource, RepromptedBy, WorkflowExecution,
};
use narsor_engine::engine::{
    owed_output_rescue, resumable_agent_session, step_failure, usage_wait, ActionKind, Engine,
    EngineError, OwnerMessage, PendingHumanInput, PendingStep, Recovery, StepFailure,
    StepSelection, UsageWait, USAGE_LIMIT_CONTINUATION_PROMPT,
};
use narsor_engine::engine::{reconcile, ReconciliationOutcome};
use serde_json::json;

/// Writes the log of an execution that died while its first action ran.
fn interrupt_during_action(harness: &Harness, execution: &WorkflowExecution) -> String {
    let log = harness.store().event_log(&execution.id);
    log.append_next(
        &execution.id,
        EventData::StateEntered {
            state_id: "first".to_string(),
        },
    )
    .expect("append StateEntered");

    let action_execution_id = "action-under-way".to_string();
    log.append_next(
        &execution.id,
        EventData::ActionStarted {
            action_execution_id: action_execution_id.clone(),
            state_id: "first".to_string(),
            action_type: "script".to_string(),
            decision_by: None,
        },
    )
    .expect("append ActionStarted");

    action_execution_id
}

#[tokio::test]
async fn an_action_that_never_finished_leaves_the_execution_unknown() {
    let harness = Harness::new();
    let engine = harness.engine();
    let definition = workflow("two_steps");

    let execution = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    let action_execution_id = interrupt_during_action(&harness, &execution);

    let reconciliation = reconcile(&harness.store(), &execution.id).expect("reconcile");

    assert_eq!(reconciliation.status, ExecutionStatus::Unknown);
    assert_eq!(
        reconciliation.outcome,
        ReconciliationOutcome::InterruptedAction {
            state_id: "first".to_string(),
            action_execution_id: action_execution_id.clone(),
        }
    );
    assert!(reconciliation.outcome.needs_attention());

    // The reason is in the history, naming the attempt that was in flight.
    let message = harness
        .events(&execution.id)
        .into_iter()
        .find_map(|event| match event.data {
            EventData::Error { message, .. } => Some(message),
            _ => None,
        })
        .expect("an Error event");
    assert!(message.contains(&action_execution_id), "{message}");
    assert!(message.contains("will not be replayed"), "{message}");

    // And the status on disk is Unknown.
    let stored = harness
        .store()
        .load_execution(&execution.id)
        .expect("load the execution");
    assert_eq!(stored.status, ExecutionStatus::Unknown);
}

/// Writes the log of an execution that died during the backoff sleep between
/// two attempts: the failed attempt got its `ActionAttemptFailed`, but the
/// process died before `ActionRetrying` was appended.
fn interrupt_during_backoff(harness: &Harness, execution: &WorkflowExecution) -> String {
    let log = harness.store().event_log(&execution.id);
    log.append_next(
        &execution.id,
        EventData::StateEntered {
            state_id: "first".to_string(),
        },
    )
    .expect("append StateEntered");

    let action_execution_id = "action-under-way".to_string();
    log.append_next(
        &execution.id,
        EventData::ActionStarted {
            action_execution_id: action_execution_id.clone(),
            state_id: "first".to_string(),
            action_type: "script".to_string(),
            decision_by: None,
        },
    )
    .expect("append ActionStarted");

    log.append_next(
        &execution.id,
        EventData::ActionAttemptFailed {
            action_execution_id: action_execution_id.clone(),
            state_id: "first".to_string(),
            error: "the script exited nonzero".to_string(),
            retry_in_ms: 1000,
        },
    )
    .expect("append ActionAttemptFailed");

    action_execution_id
}

#[tokio::test]
async fn a_crash_during_backoff_still_leaves_the_execution_unknown() {
    let harness = Harness::new();
    let engine = harness.engine();
    let definition = workflow("two_steps");

    let execution = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    let action_execution_id = interrupt_during_backoff(&harness, &execution);

    let reconciliation = reconcile(&harness.store(), &execution.id).expect("reconcile");

    // `ActionAttemptFailed` is not a closure: the attempt it names is still
    // open, exactly as if it had only just started, so the outcome is
    // identical to a crash right after `ActionStarted` (D23).
    assert_eq!(reconciliation.status, ExecutionStatus::Unknown);
    assert_eq!(
        reconciliation.outcome,
        ReconciliationOutcome::InterruptedAction {
            state_id: "first".to_string(),
            action_execution_id: action_execution_id.clone(),
        }
    );
    assert!(reconciliation.outcome.needs_attention());

    let message = harness
        .events(&execution.id)
        .into_iter()
        .find_map(|event| match event.data {
            EventData::Error { message, .. } => Some(message),
            _ => None,
        })
        .expect("an Error event");
    assert!(message.contains(&action_execution_id), "{message}");
    assert!(message.contains("will not be replayed"), "{message}");

    let stored = harness
        .store()
        .load_execution(&execution.id)
        .expect("load the execution");
    assert_eq!(stored.status, ExecutionStatus::Unknown);
}

#[tokio::test]
async fn the_engine_does_not_replay_an_interrupted_action_by_itself() {
    let harness = Harness::new();
    let engine = harness.engine();
    let definition = workflow("two_steps");

    let execution = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    interrupt_during_action(&harness, &execution);
    reconcile(&harness.store(), &execution.id).expect("reconcile");

    let error = engine
        .run(&definition, &execution.id)
        .await
        .expect_err("an unknown execution is not runnable");
    let message = error.to_string();
    assert!(message.contains("unknown"), "{message}");
    assert!(
        matches!(error, EngineError::NotRunnable { .. }),
        "{error:?}"
    );

    // Nothing was started a second time.
    let starts = harness
        .event_types(&execution.id)
        .iter()
        .filter(|kind| kind.as_str() == "action_started")
        .count();
    assert_eq!(starts, 1);
}

#[tokio::test]
async fn a_crash_after_the_action_resumes_at_the_decision() {
    let harness = Harness::new();
    let engine = harness.engine();
    let definition = workflow("two_steps");

    let mut execution = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");

    // Exactly what the engine would have written before dying between
    // `ActionCompleted` and `TransitionTaken`.
    let log = harness.store().event_log(&execution.id);
    log.append_next(
        &execution.id,
        EventData::StateEntered {
            state_id: "first".to_string(),
        },
    )
    .expect("append");
    log.append_next(
        &execution.id,
        EventData::ActionStarted {
            action_execution_id: "action-1".to_string(),
            state_id: "first".to_string(),
            action_type: "script".to_string(),
            decision_by: None,
        },
    )
    .expect("append");
    log.append_next(
        &execution.id,
        EventData::ActionCompleted {
            action_execution_id: "action-1".to_string(),
            output_label: "done".to_string(),
            reason: None,
            additional_data: Default::default(),
            warnings: Vec::new(),
        },
    )
    .expect("append");

    let pending = PendingStep {
        state_id: "first".to_string(),
        action_execution_id: "action-1".to_string(),
        result: serde_json::from_value(json!({
            "output_label": "done",
            "variables": { "first": "from the crashed step" },
        }))
        .expect("an action result"),
        artifacts: Vec::new(),
    };
    execution.metadata = json!({ "engine": { "pending_step": pending } });
    harness
        .store()
        .save_execution(&execution)
        .expect("save the mid-step state");

    // Reconciliation sees a finished action and leaves the execution runnable.
    let reconciliation = reconcile(&harness.store(), &execution.id).expect("reconcile");
    assert_eq!(reconciliation.outcome, ReconciliationOutcome::Consistent);

    let execution = engine
        .run(&definition, &execution.id)
        .await
        .expect("run on from the decision");

    assert_eq!(execution.status, ExecutionStatus::Completed);
    assert_eq!(
        execution.context.variables.get("first"),
        Some(&json!("from the crashed step")),
        "the variables of the finished action were applied, not recomputed"
    );

    let types = harness.event_types(&execution.id);
    assert_eq!(
        types
            .iter()
            .filter(|kind| kind.as_str() == "action_started")
            .count(),
        2,
        "the first state's action was not run again; only the second state's was"
    );
    assert_eq!(
        types[4..8].to_vec(),
        vec![
            "decision_made",
            "transition_taken",
            "state_entered",
            "action_started"
        ],
        "the interrupted step carried on at its decision"
    );
}

#[tokio::test]
async fn an_execution_needing_input_is_left_alone() {
    let harness = Harness::new();
    let engine = harness.engine();
    let definition = workflow("human_decision");

    let execution = engine
        .start_and_run(&definition, json!({}), harness.workspace())
        .await
        .expect("run up to the question");
    assert_eq!(execution.status, ExecutionStatus::InputNeeded);

    let reconciliation = reconcile(&harness.store(), &execution.id).expect("reconcile");
    assert_eq!(
        reconciliation.outcome,
        ReconciliationOutcome::NotApplicable {
            status: ExecutionStatus::InputNeeded
        }
    );

    // Still answerable afterwards.
    let stored = harness.store().load_execution(&execution.id).expect("load");
    assert_eq!(stored.status, ExecutionStatus::InputNeeded);
    assert!(engine
        .pending_input(&execution.id)
        .expect("pending input")
        .is_some());
}

/// Writes the log of an agent attempt whose output was rejected (KTD7), and
/// returns the rejected attempt's id.
fn reject_output(harness: &Harness, execution: &WorkflowExecution) -> String {
    let log = harness.store().event_log(&execution.id);
    let rejected = "attempt-rejected".to_string();
    for data in [
        EventData::StateEntered {
            state_id: "first".to_string(),
        },
        EventData::ActionStarted {
            action_execution_id: rejected.clone(),
            state_id: "first".to_string(),
            action_type: "agent".to_string(),
            decision_by: None,
        },
        EventData::ActionOutputRejected {
            action_execution_id: rejected.clone(),
            state_id: "first".to_string(),
            reason: "no output label".to_string(),
            answer_tail: Some("Done.".to_string()),
        },
    ] {
        log.append_next(&execution.id, data).expect("append");
    }
    rejected
}

/// Restart matrix: a rejected output closes its attempt, so a daemon that
/// stopped before the reprompt started finds nothing in flight.
#[tokio::test]
async fn a_restart_after_a_rejected_output_is_not_an_interrupted_action() {
    let harness = Harness::new();
    let engine = harness.engine();
    let definition = workflow("two_steps");
    let execution = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    reject_output(&harness, &execution);

    let verdict = reconcile(&harness.store(), &execution.id).expect("reconcile");
    assert_eq!(verdict.outcome, ReconciliationOutcome::Consistent);
    assert_eq!(verdict.status, ExecutionStatus::Running);
    let stored = harness
        .store()
        .load_execution(&execution.id)
        .expect("load the execution");
    assert_eq!(stored.status, ExecutionStatus::Running);
}

/// Restart matrix: a daemon that stopped while the reprompt ran leaves an
/// interrupted action — the resumed session may have done anything.
#[tokio::test]
async fn a_restart_during_a_reprompt_leaves_the_execution_unknown() {
    let harness = Harness::new();
    let engine = harness.engine();
    let definition = workflow("two_steps");
    let execution = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    let rejected = reject_output(&harness, &execution);
    harness
        .store()
        .event_log(&execution.id)
        .append_next(
            &execution.id,
            EventData::OutputReprompted {
                action_execution_id: "attempt-reprompt".to_string(),
                previous_attempt: rejected,
                state_id: "first".to_string(),
                by: RepromptedBy::Engine,
            },
        )
        .expect("append OutputReprompted");

    let verdict = reconcile(&harness.store(), &execution.id).expect("reconcile");
    assert_eq!(verdict.status, ExecutionStatus::Unknown);
    assert_eq!(
        verdict.outcome,
        ReconciliationOutcome::InterruptedAction {
            state_id: "first".to_string(),
            action_execution_id: "attempt-reprompt".to_string(),
        }
    );
}

/// Writes the marker of a conductor invocation that was under way for
/// `trigger` when the daemon stopped.
fn leave_conductor_marker(
    harness: &Harness,
    execution: &WorkflowExecution,
    trigger: ConductorTrigger,
) -> ConductorStore {
    let store = ConductorStore::new(harness.store().paths(), &execution.id);
    let request = QueuedRequest::new(trigger, ConductorPurpose::ChooseOutput)
        .with_episode("attempt-rejected");
    let mut state = ConductorState {
        pending: Some(PendingInvocation {
            invocation_id: "invocation-cut-short".to_string(),
            request: request.clone(),
            started_at: chrono::Utc::now(),
        }),
        ..ConductorState::default()
    };
    state.queue.push(request);
    store.save_state(&state).expect("save the conductor state");
    store
}

/// Restart matrix: a daemon that stopped while the conductor chose an
/// output (F1) left no attempt open — the execution stays `Running`, not
/// `Unknown`, and the marker stays for the conductor to carry on.
#[tokio::test]
async fn a_restart_during_the_conductors_rescue_is_not_an_interrupted_action() {
    let harness = Harness::new();
    let engine = harness.engine();
    let definition = workflow("two_steps");
    let execution = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    reject_output(&harness, &execution);
    let conductor = leave_conductor_marker(&harness, &execution, ConductorTrigger::OutputRescue);

    let verdict = reconcile(&harness.store(), &execution.id).expect("reconcile");
    assert_eq!(verdict.status, ExecutionStatus::Running);
    assert_eq!(
        verdict.outcome,
        ReconciliationOutcome::ConductorInterrupted {
            trigger: ConductorTrigger::OutputRescue,
            invocation_id: "invocation-cut-short".to_string(),
        }
    );
    assert!(!verdict.outcome.needs_attention());
    let stored = harness
        .store()
        .load_execution(&execution.id)
        .expect("load the execution");
    assert_eq!(stored.status, ExecutionStatus::Running);
    assert!(conductor.load_state().expect("load").pending.is_some());
}

/// Restart matrix: the conductor's own reprompt was running — that is an
/// attempt, so the execution is `Unknown`, and the marker goes with it.
#[tokio::test]
async fn a_restart_during_the_conductors_reprompt_leaves_the_execution_unknown() {
    let harness = Harness::new();
    let engine = harness.engine();
    let definition = workflow("two_steps");
    let execution = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    let rejected = reject_output(&harness, &execution);
    harness
        .store()
        .event_log(&execution.id)
        .append_next(
            &execution.id,
            EventData::OutputReprompted {
                action_execution_id: "attempt-conductor-reprompt".to_string(),
                previous_attempt: rejected,
                state_id: "first".to_string(),
                by: RepromptedBy::Conductor,
            },
        )
        .expect("append OutputReprompted");
    let conductor = leave_conductor_marker(&harness, &execution, ConductorTrigger::OutputRescue);

    let verdict = reconcile(&harness.store(), &execution.id).expect("reconcile");
    assert_eq!(verdict.status, ExecutionStatus::Unknown);
    assert!(verdict.outcome.needs_attention());
    let state = conductor.load_state().expect("load");
    assert_eq!(state.pending, None, "the marker is cleared");
}

/// A chat invocation cut short is no reason to treat the execution
/// differently: without an open attempt it is simply consistent.
#[tokio::test]
async fn a_restart_during_a_chat_answer_leaves_the_execution_consistent() {
    let harness = Harness::new();
    let engine = harness.engine();
    let definition = workflow("two_steps");
    let execution = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    leave_conductor_marker(&harness, &execution, ConductorTrigger::Chat);

    let verdict = reconcile(&harness.store(), &execution.id).expect("reconcile");

    assert_eq!(verdict.outcome, ReconciliationOutcome::Consistent);
    assert_eq!(verdict.status, ExecutionStatus::Running);
}

// ---------------------------------------------------------------------------
// The conductor's label rescue (F1, U10) across a restart
// ---------------------------------------------------------------------------

/// A conductor that must not be needed: it fails every invocation and
/// counts them, with the attempt each one was.
#[derive(Default)]
struct CountingConductor {
    attempts: std::sync::Mutex<Vec<u32>>,
}

impl ConductorInvoker for CountingConductor {
    fn invoke<'a>(
        &'a self,
        invocation: &'a Invocation,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = InvocationOutcome> + Send + 'a>> {
        self.attempts.lock().unwrap().push(invocation.attempt);
        Box::pin(async {
            InvocationOutcome::Failed {
                resume_failed: false,
                error: "the counting conductor fails".to_string(),
            }
        })
    }
}

/// An engine over `harness` whose agent must not run again, with a
/// conductor attached.
fn rescuing_engine(
    harness: &Harness,
    conductor: Arc<CountingConductor>,
) -> (
    Arc<Engine>,
    Arc<ConductorRegistry>,
    Arc<engine_support::StubAgentExecutor>,
) {
    let agent = Arc::new(engine_support::StubAgentExecutor::new(&[]));
    let engine = Arc::new(
        harness
            .engine()
            .with_executor(ActionKind::Agent, agent.clone()),
    );
    let registry = assemble(&engine, conductor, None);
    (engine, registry, agent)
}

/// Writes what a daemon that stopped during the rescue of `agent_problem`'s
/// `work` state left behind: the rejected attempt closed in the log, the
/// rescue recorded in the execution, still `Running`.
fn leave_rescue(harness: &Harness, engine: &Engine) -> WorkflowExecution {
    let mut execution = engine
        .start(&workflow("agent_problem"), json!({}), harness.workspace())
        .expect("start");
    let log = harness.store().event_log(&execution.id);
    for data in [
        EventData::StateEntered {
            state_id: "work".to_string(),
        },
        EventData::ActionStarted {
            action_execution_id: "attempt-rejected".to_string(),
            state_id: "work".to_string(),
            action_type: "agent".to_string(),
            decision_by: None,
        },
        EventData::ActionOutputRejected {
            action_execution_id: "attempt-rejected".to_string(),
            state_id: "work".to_string(),
            reason: "no output label".to_string(),
            answer_tail: Some("Done, all green.".to_string()),
        },
    ] {
        log.append_next(&execution.id, data).expect("append");
    }
    execution.current_state = Some("work".to_string());
    execution.current_action_execution = Some("attempt-rejected".to_string());
    execution.metadata = json!({
        "engine": {
            "output_rescue": {
                "state_id": "work",
                "answers": [{
                    "action_execution_id": "attempt-rejected",
                    "reason": "no output label",
                    "answer_tail": "Done, all green.",
                }],
                "reason": "no output label",
            }
        }
    });
    harness
        .store()
        .save_execution(&execution)
        .expect("save the execution");
    execution
}

/// The choice (a) the conductor saved before the restart.
fn saved_choice() -> SavedDecision {
    SavedDecision {
        decision_id: "decision-saved".to_string(),
        kind: ConductorDecisionKind::ChooseOutput,
        episode: Some("attempt-rejected".to_string()),
        state_id: Some("work".to_string()),
        output_label: Some("implemented".to_string()),
        artifacts: [("report".to_string(), "docs/report.md".to_string())].into(),
        variables: json!({ "summary": "three units" }),
        confidence: Confidence::High,
        rationale: Some("the agent said it was done".to_string()),
        context_before: json!({}),
        answers: Vec::new(),
        reason: None,
        reply: None,
        state_entries_before: serde_json::Value::Null,
        step_memory_before: serde_json::Value::Null,
        saved_at: chrono::Utc::now(),
    }
}

fn count_events(harness: &Harness, execution_id: &str, kind: &str) -> usize {
    harness
        .event_types(execution_id)
        .iter()
        .filter(|event| event.as_str() == kind)
        .count()
}

/// The window U5 left open — the reprompt's rejection recorded, the problem
/// not yet raised — is closed by the rescue's record: a restart there finds
/// the execution consistent and still owing the rescue.
#[tokio::test]
async fn a_restart_before_the_rescue_began_owes_the_rescue() {
    let harness = Harness::new();
    let engine = harness.engine();
    let execution = leave_rescue(&harness, &engine);

    let verdict = reconcile(&harness.store(), &execution.id).expect("reconcile");

    assert_eq!(verdict.outcome, ReconciliationOutcome::Consistent);
    let stored = harness.store().load_execution(&execution.id).expect("load");
    assert!(owed_output_rescue(&stored).expect("read").is_some());
}

/// Restart matrix: a choice saved before the restart, before its result was
/// recorded, is applied by the next pass without invoking the conductor.
#[tokio::test]
async fn a_restart_after_a_saved_choice_applies_it_without_asking_again() {
    let harness = Harness::new();
    let conductor = Arc::new(CountingConductor::default());
    let (engine, registry, agent) = rescuing_engine(&harness, conductor.clone());
    let execution = leave_rescue(&harness, &engine);
    let store = ConductorStore::new(harness.store().paths(), &execution.id);
    store
        .save_state(&ConductorState {
            unapplied_decisions: vec![saved_choice()],
            ..ConductorState::default()
        })
        .expect("save the decision");

    let verdict = reconcile(&harness.store(), &execution.id).expect("reconcile");
    assert_eq!(verdict.outcome, ReconciliationOutcome::Consistent);

    let finished = engine
        .run(&workflow("agent_problem"), &execution.id)
        .await
        .expect("carry the rescue on");

    assert_eq!(finished.status, ExecutionStatus::Completed);
    assert!(conductor.attempts.lock().unwrap().is_empty(), "not invoked");
    assert!(agent.prompts().is_empty(), "the agent did not run again");
    assert_eq!(
        count_events(&harness, &execution.id, "conductor_decision"),
        1
    );
    assert_eq!(count_events(&harness, &execution.id, "action_completed"), 2);
    let provider = harness
        .events(&execution.id)
        .into_iter()
        .find_map(|event| match event.data {
            EventData::DecisionMade { provider, .. } => Some(provider),
            _ => None,
        });
    assert_eq!(provider.as_deref(), Some("conductor"));
    assert_eq!(
        finished.context.variables.get("summary"),
        Some(&json!("three units"))
    );
    assert!(store
        .load_state()
        .expect("load")
        .unapplied_decisions
        .is_empty());
    drop(registry);
}

/// The same after the result was recorded (`ActionCompleted` and the
/// mid-step state): only the decision is left, still the conductor's.
#[tokio::test]
async fn a_restart_after_the_choices_result_takes_only_the_decision() {
    let harness = Harness::new();
    let conductor = Arc::new(CountingConductor::default());
    let (engine, _registry, _agent) = rescuing_engine(&harness, conductor.clone());
    let mut execution = leave_rescue(&harness, &engine);
    let decision = saved_choice();
    harness
        .store()
        .event_log(&execution.id)
        .append_next(
            &execution.id,
            EventData::ActionCompleted {
                action_execution_id: "attempt-rejected".to_string(),
                output_label: "implemented".to_string(),
                reason: None,
                additional_data: Default::default(),
                warnings: Vec::new(),
            },
        )
        .expect("append");
    let pending = PendingStep {
        state_id: "work".to_string(),
        action_execution_id: "attempt-rejected".to_string(),
        result: narsor_engine::domain::ActionResult {
            output_label: "implemented".to_string(),
            artifacts: decision.artifacts.clone(),
            variables: decision.variables.as_object().cloned().unwrap_or_default(),
            ..Default::default()
        },
        artifacts: Vec::new(),
    };
    execution.metadata["engine"]["pending_step"] =
        serde_json::to_value(&pending).expect("serialize");
    harness.store().save_execution(&execution).expect("save");
    ConductorStore::new(harness.store().paths(), &execution.id)
        .save_state(&ConductorState {
            unapplied_decisions: vec![decision],
            ..ConductorState::default()
        })
        .expect("save the decision");

    let finished = engine
        .run(&workflow("agent_problem"), &execution.id)
        .await
        .expect("carry the rescue on");

    assert_eq!(finished.status, ExecutionStatus::Completed);
    assert!(conductor.attempts.lock().unwrap().is_empty());
    let completed: Vec<String> = harness
        .events(&execution.id)
        .into_iter()
        .filter_map(|event| match event.data {
            EventData::ActionCompleted {
                action_execution_id,
                ..
            } => Some(action_execution_id),
            _ => None,
        })
        .collect();
    assert_eq!(
        completed
            .iter()
            .filter(|id| *id == "attempt-rejected")
            .count(),
        1,
        "the result is not recorded twice: {completed:?}"
    );
    let provider = harness
        .events(&execution.id)
        .into_iter()
        .find_map(|event| match event.data {
            EventData::DecisionMade { provider, .. } => Some(provider),
            _ => None,
        });
    assert_eq!(provider.as_deref(), Some("conductor"));
}

/// Restart matrix: a restart during the conductor's invocation — counted
/// before it ran — is followed by one more invocation, R24's repeat; when
/// that one fails too, the step is a problem, and nothing more is invoked.
#[tokio::test]
async fn a_restart_during_the_invocation_invokes_the_conductor_once_more() {
    let harness = Harness::new();
    let conductor = Arc::new(CountingConductor::default());
    let (engine, _registry, agent) = rescuing_engine(&harness, conductor.clone());
    let execution = leave_rescue(&harness, &engine);
    let store = leave_conductor_marker(&harness, &execution, ConductorTrigger::OutputRescue);
    let mut state = store.load_state().expect("load");
    state
        .invocation_attempts
        .insert("attempt-rejected".to_string(), 1);
    store
        .save_state(&state)
        .expect("count the cut-short attempt");

    let verdict = reconcile(&harness.store(), &execution.id).expect("reconcile");
    assert!(matches!(
        verdict.outcome,
        ReconciliationOutcome::ConductorInterrupted { .. }
    ));

    let stopped = engine
        .run(&workflow("agent_problem"), &execution.id)
        .await
        .expect("carry the rescue on");

    assert_eq!(*conductor.attempts.lock().unwrap(), vec![2]);
    assert!(agent.prompts().is_empty());
    assert_eq!(stopped.status, ExecutionStatus::InputNeeded);
    let pending = harness
        .store()
        .load_pending_input::<PendingHumanInput>(&execution.id)
        .expect("read")
        .expect("a problem");
    let problem = pending.problem.expect("a problem");
    assert_eq!(problem.analysis, None);
    assert!(problem.reason.contains("the counting conductor fails"));
    let left = store.load_state().expect("load");
    assert_eq!(left.pending, None, "{left:?}");
    assert!(left.queue.is_empty(), "the stale request is gone: {left:?}");
}

/// A rescue whose invocations were all spent before the restart is not
/// invoked again: it is a problem straight away.
#[tokio::test]
async fn a_rescue_whose_invocations_are_spent_is_a_problem() {
    let harness = Harness::new();
    let conductor = Arc::new(CountingConductor::default());
    let (engine, _registry, _agent) = rescuing_engine(&harness, conductor.clone());
    let execution = leave_rescue(&harness, &engine);
    let store = leave_conductor_marker(&harness, &execution, ConductorTrigger::OutputRescue);
    let mut state = store.load_state().expect("load");
    state
        .invocation_attempts
        .insert("attempt-rejected".to_string(), 2);
    store.save_state(&state).expect("count both attempts");

    let stopped = engine
        .run(&workflow("agent_problem"), &execution.id)
        .await
        .expect("carry the rescue on");

    assert!(conductor.attempts.lock().unwrap().is_empty());
    assert_eq!(stopped.status, ExecutionStatus::InputNeeded);
    assert_eq!(count_events(&harness, &execution.id, "problem_raised"), 1);
}

/// A recovery after the conductor's reprompt was cut short drops the rescue:
/// the state's action starts afresh.
#[tokio::test]
async fn a_recovery_drops_the_rescue() {
    let harness = Harness::new();
    let engine = Arc::new(harness.engine());
    let execution = leave_rescue(&harness, &engine);
    harness
        .store()
        .event_log(&execution.id)
        .append_next(
            &execution.id,
            EventData::OutputReprompted {
                action_execution_id: "attempt-conductor-reprompt".to_string(),
                previous_attempt: "attempt-rejected".to_string(),
                state_id: "work".to_string(),
                by: RepromptedBy::Conductor,
            },
        )
        .expect("append");
    let verdict = reconcile(&harness.store(), &execution.id).expect("reconcile");
    assert_eq!(verdict.status, ExecutionStatus::Unknown);

    let handle = engine
        .try_begin_recover(&execution.id, None)
        .expect("begin the recovery");
    drop(handle);
    let stored = harness.store().load_execution(&execution.id).expect("load");
    assert!(owed_output_rescue(&stored).expect("read").is_none());
}

// ---------------------------------------------------------------------------
// A failed step the conductor took up (F3, U11)
// ---------------------------------------------------------------------------

/// Leaves `execution` failed on a step failure the conductor took up, as
/// the pass that failed saves it: the status and the record in one save.
fn fail_for_the_conductor(harness: &Harness, execution: &mut WorkflowExecution, key: &str) {
    let failure = StepFailure {
        state_id: "first".to_string(),
        action_execution_id: key.to_string(),
        episode: key.to_string(),
        error: "the build broke".to_string(),
        side_effect_free: true,
        conductor_retry: false,
        harness: None,
        harness_session_id: None,
    };
    execution.status = ExecutionStatus::Failed;
    execution.current_state = Some("first".to_string());
    execution.metadata = json!({ "engine": { "step_failure": failure } });
    harness
        .store()
        .save_execution(execution)
        .expect("save the execution");
}

/// KTD9: a recovery naming a failure the execution is no longer failed on
/// is refused and changes nothing; one naming the current failure clears
/// the record in the same save as the status change.
#[tokio::test]
async fn a_recovery_names_the_failure_it_answers() {
    let harness = Harness::new();
    let engine = Arc::new(harness.engine());
    let mut execution = engine
        .start(&workflow("two_steps"), json!({}), harness.workspace())
        .expect("start");
    fail_for_the_conductor(&harness, &mut execution, "attempt-2");
    let events_before = harness.events(&execution.id).len();

    let stale = engine.try_begin_recover_with(
        &execution.id,
        Recovery {
            comment: None,
            episode: Some("attempt-1".to_string()),
            conductor_retry: false,
            owner_message: None,
        },
    );
    assert!(
        matches!(
            stale,
            Err(EngineError::StaleEpisode { ref expected, ref current, .. })
                if expected == "attempt-1" && current.as_deref() == Some("attempt-2")
        ),
        "{:?}",
        stale.err()
    );
    let stored = harness.store().load_execution(&execution.id).expect("load");
    assert_eq!(stored.status, ExecutionStatus::Failed);
    assert!(step_failure(&stored).expect("read").is_some());
    assert_eq!(
        harness.events(&execution.id).len(),
        events_before,
        "a stale recovery records nothing"
    );

    let handle = engine
        .try_begin_recover_with(
            &execution.id,
            Recovery {
                comment: Some("once more".to_string()),
                episode: Some("attempt-2".to_string()),
                conductor_retry: true,
                owner_message: None,
            },
        )
        .expect("the current failure is recovered");
    drop(handle);
    let stored = harness.store().load_execution(&execution.id).expect("load");
    assert_eq!(stored.status, ExecutionStatus::Running);
    assert!(stored.metadata["engine"].get("step_failure").is_none());
    assert_eq!(
        stored.metadata["engine"]["conductor_retry"],
        json!({ "state_id": "first", "episode": "attempt-2" }),
        "the conductor's retry keeps the failure's episode"
    );

    // Once recovered, the same key is stale.
    let again = engine.try_begin_recover_with(
        &execution.id,
        Recovery {
            comment: None,
            episode: Some("attempt-2".to_string()),
            conductor_retry: false,
            owner_message: None,
        },
    );
    assert!(matches!(again, Err(EngineError::StaleEpisode { .. })));
}

// ---------------------------------------------------------------------------
// Characterization for the portable runner (U3)
//
// The remote runner reuses exactly these rules after an unexpected loss of
// its workload, and only once the owner decided: nothing reconciles by
// itself, reconciliation alone never re-runs anything, and an explicit
// recovery starts the interrupted action as a new attempt while the event
// log simply continues.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn loading_a_crashed_execution_does_not_reconcile_it() {
    let harness = Harness::new();
    let engine = harness.engine();
    let definition = workflow("two_steps");
    let execution = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    interrupt_during_action(&harness, &execution);

    // A fresh engine over the same store — what a new process sees.
    let reopened = Engine::new(harness.store());
    let loaded = reopened
        .store()
        .load_execution(&execution.id)
        .expect("load");
    assert_eq!(loaded.status, ExecutionStatus::Running);
    assert!(
        !harness
            .event_types(&execution.id)
            .iter()
            .any(|kind| kind == "error"),
        "opening the store wrote nothing"
    );
}

#[tokio::test]
async fn an_explicit_recovery_runs_the_interrupted_action_again_as_a_new_attempt() {
    let harness = Harness::new();
    let engine = Arc::new(harness.engine());
    let definition = workflow("two_steps");
    let execution = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    let interrupted = interrupt_during_action(&harness, &execution);
    let before = harness.events(&execution.id).len() as u64;

    let reconciliation = reconcile(&harness.store(), &execution.id).expect("reconcile");
    assert_eq!(reconciliation.status, ExecutionStatus::Unknown);

    let finished = engine
        .try_begin_recover_with(
            &execution.id,
            Recovery::with_comment(Some("owner resumed".to_string())),
        )
        .expect("an unknown execution can be recovered explicitly")
        .run_to_completion(&definition)
        .await
        .expect("the recovered execution runs on");
    assert_eq!(finished.status, ExecutionStatus::Completed);

    let events = harness.events(&execution.id);
    let first_attempts: Vec<String> = events
        .iter()
        .filter_map(|event| match &event.data {
            EventData::ActionStarted {
                action_execution_id,
                state_id,
                ..
            } if state_id == "first" => Some(action_execution_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(first_attempts.len(), 2, "exactly one more attempt");
    assert_eq!(first_attempts[0], interrupted);
    assert_ne!(first_attempts[1], interrupted, "a new idempotency key");

    // The log only grew, without gaps: a cursor taken before the loss is
    // still a valid position after it.
    let sequences: Vec<u64> = events.iter().map(|event| event.sequence).collect();
    assert!(sequences.windows(2).all(|pair| pair[1] == pair[0] + 1));
    assert!(*sequences.last().unwrap() > before);
}

// ---------------------------------------------------------------------------
// U5: a step's history and notes survive a restart
// ---------------------------------------------------------------------------

/// A restart while `plan` runs its second entry: the recovered attempt
/// sees the same note and the same history, and is not a new entry.
#[tokio::test]
async fn a_recovered_step_keeps_its_history_and_notes() {
    let harness = Harness::new();
    let definition = workflow("step_history");
    let before_the_crash = Arc::new(ScriptedAgentExecutor::new(vec![
        AgentTurn::Label {
            label: "needs_requirements_revision",
            reason: "no API named",
            variables: json!({ "local.memory": "A" }),
            artifacts: json!({}),
            reply: None,
            session: true,
        },
        AgentTurn::label("drafted", "drafted"),
    ]));
    let engine = harness
        .engine()
        .with_executor(ActionKind::Agent, before_the_crash);
    let started = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    let execution = engine
        .run_steps(&definition, &started.id, 2)
        .await
        .expect("run up to the second entry into plan");
    assert_eq!(execution.current_state.as_deref(), Some("plan"));

    let log = harness.store().event_log(&execution.id);
    for data in [
        EventData::StateEntered {
            state_id: "plan".to_string(),
        },
        EventData::ActionStarted {
            action_execution_id: "plan-under-way".to_string(),
            state_id: "plan".to_string(),
            action_type: "agent".to_string(),
            decision_by: None,
        },
    ] {
        log.append_next(&execution.id, data).expect("append");
    }
    let reconciliation = reconcile(&harness.store(), &execution.id).expect("reconcile");
    assert_eq!(reconciliation.status, ExecutionStatus::Unknown);

    let after_the_restart = Arc::new(ScriptedAgentExecutor::new(vec![AgentTurn::label(
        "plan_ready",
        "planned",
    )]));
    let reopened = Arc::new(
        harness
            .engine()
            .with_executor(ActionKind::Agent, after_the_restart.clone()),
    );
    let finished = reopened
        .try_begin_recover(&execution.id, None)
        .expect("recover")
        .run_to_completion(&definition)
        .await
        .expect("run after the recovery");

    assert_eq!(finished.status, ExecutionStatus::Completed);
    let prompt = &after_the_restart.prompts()[0];
    assert!(prompt.starts_with("Plan. Memory: [A]."), "{prompt}");
    assert!(
        prompt.contains("This is entry 2 into this step."),
        "{prompt}"
    );
    assert!(
        prompt.contains("- needs_requirements_revision — no API named"),
        "{prompt}"
    );
}

// ---------------------------------------------------------------------------
// A comment left on a pause
// ---------------------------------------------------------------------------

/// What the owner said while the task was paused reaches the agent of the
/// state the work goes on in, once: no session to answer in, so as the
/// operator's note of its next attempt.
#[tokio::test]
async fn a_comment_left_on_a_pause_reaches_the_next_attempt_once() {
    let harness = Harness::new();
    let definition = workflow("step_history");
    let before = Arc::new(ScriptedAgentExecutor::new(vec![
        AgentTurn::label("needs_requirements_revision", "no API named"),
        AgentTurn::label("drafted", "drafted"),
    ]));
    let engine = harness.engine().with_executor(ActionKind::Agent, before);
    let started = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    let paused = engine
        .run_steps(&definition, &started.id, 2)
        .await
        .expect("run up to plan");
    assert_eq!(paused.current_state.as_deref(), Some("plan"));

    engine
        .leave_resume_message(&paused.id, "c-1", "name the API first")
        .expect("leave the comment");
    // The same key again, as after a crash between the comment and its mark,
    // leaves it once.
    let again = engine
        .leave_resume_message(&paused.id, "c-1", "name the API first")
        .expect("the same key again");
    let stored = engine.store().load_execution(&paused.id).unwrap();
    assert_eq!(again.metadata, stored.metadata);

    let after = Arc::new(ScriptedAgentExecutor::new(vec![AgentTurn::label(
        "plan_ready",
        "planned",
    )]));
    let reopened = Arc::new(
        harness
            .engine()
            .with_executor(ActionKind::Agent, after.clone()),
    );
    let finished = reopened
        .try_begin_resume(&paused.id)
        .expect("resume")
        .run_to_completion(&definition)
        .await
        .expect("run on");
    assert_eq!(finished.status, ExecutionStatus::Completed);
    let prompts = after.prompts();
    assert!(
        prompts[0].contains("name the API first"),
        "the first attempt carries the comment: {}",
        prompts[0]
    );
    assert_eq!(prompts.len(), 1);
    let left = harness.store().load_execution(&paused.id).expect("load");
    assert!(
        !left.metadata.to_string().contains("name the API first"),
        "the attempt took the note off the execution"
    );
}

/// With a session to answer in, the comment goes to that session as the
/// answer the agent gets before the work goes on, and only once.
#[tokio::test]
async fn a_comment_left_on_a_pause_goes_to_the_session_of_the_state() {
    let harness = Harness::new();
    let definition = workflow("step_history");
    let before = Arc::new(ScriptedAgentExecutor::new(vec![
        AgentTurn::Label {
            label: "needs_requirements_revision",
            reason: "no API named",
            variables: json!({}),
            artifacts: json!({}),
            reply: None,
            session: true,
        },
        AgentTurn::label("drafted", "drafted"),
    ]));
    let engine = harness.engine().with_executor(ActionKind::Agent, before);
    let started = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    let paused = engine
        .run_steps(&definition, &started.id, 2)
        .await
        .expect("run up to plan");

    let left = engine
        .leave_resume_message(&paused.id, "c-1", "name the API first")
        .expect("leave the comment");
    assert!(
        left.metadata.to_string().contains("name the API first"),
        "stored for the agent of the state"
    );
    assert!(
        left.metadata["engine"]["agent_input"]["session"].is_string(),
        "addressed to the session the state completed: {}",
        left.metadata
    );

    let after = Arc::new(ScriptedAgentExecutor::new(vec![AgentTurn::label(
        "plan_ready",
        "planned",
    )]));
    let reopened = Arc::new(
        harness
            .engine()
            .with_executor(ActionKind::Agent, after.clone()),
    );
    let finished = reopened
        .try_begin_resume(&paused.id)
        .expect("resume")
        .run_to_completion(&definition)
        .await
        .expect("run on");
    assert_eq!(finished.status, ExecutionStatus::Completed);
    let calls = after.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].resume_session.is_some(), "{:?}", calls[0]);
    assert!(calls[0].prompt.contains("name the API first"));
    let stored = harness.store().load_execution(&paused.id).expect("load");
    assert!(
        !stored.metadata.to_string().contains("name the API first"),
        "the attempt took the comment off the execution"
    );
}

/// An execution that ended takes no comment: nothing goes on to receive it.
#[tokio::test]
async fn a_comment_is_refused_by_an_execution_that_is_not_to_run_on() {
    let harness = Harness::new();
    let definition = workflow("step_history");
    let engine = harness.engine().with_executor(
        ActionKind::Agent,
        Arc::new(ScriptedAgentExecutor::new(vec![
            AgentTurn::label("needs_requirements_revision", "no API named"),
            AgentTurn::label("drafted", "drafted"),
            AgentTurn::label("plan_ready", "planned"),
        ])),
    );
    let started = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    let finished = Arc::new(engine)
        .try_begin_resume(&started.id)
        .expect("resume")
        .run_to_completion(&definition)
        .await
        .expect("run to the end");
    assert_eq!(finished.status, ExecutionStatus::Completed);

    let error = harness
        .engine()
        .leave_resume_message(&finished.id, "c-1", "too late")
        .expect_err("a finished execution takes no comment");
    assert!(
        matches!(error, EngineError::NotRunnable { .. }),
        "{error:?}"
    );
}

// ---------------------------------------------------------------------------
// A step the owner chose, with a comment
// ---------------------------------------------------------------------------

fn chosen(target: &str, note: Option<&str>, message: Option<&str>) -> StepSelection {
    StepSelection {
        target: target.to_string(),
        requested_by: "owner".to_string(),
        note: note.map(str::to_string),
        owner_message: message.map(|text| OwnerMessage {
            key: "c-1".to_string(),
            text: text.to_string(),
        }),
    }
}

/// `step_history` run up to its second entry into `plan`, whose first
/// attempt reported a session; the engine and the paused execution.
async fn back_at_plan(harness: &Harness) -> (Engine, WorkflowExecution) {
    let before = Arc::new(ScriptedAgentExecutor::new(vec![
        AgentTurn::Label {
            label: "needs_requirements_revision",
            reason: "no API named",
            variables: json!({}),
            artifacts: json!({}),
            reply: None,
            session: true,
        },
        AgentTurn::label("drafted", "drafted"),
    ]));
    let engine = harness.engine().with_executor(ActionKind::Agent, before);
    let started = engine
        .start(&workflow("step_history"), json!({}), harness.workspace())
        .expect("start");
    let paused = engine
        .run_steps(&workflow("step_history"), &started.id, 2)
        .await
        .expect("run up to plan");
    assert_eq!(paused.current_state.as_deref(), Some("plan"));
    (engine, paused)
}

/// Resumes `execution_id` with an agent answering `turns`; its prompts.
async fn resumed_with(
    harness: &Harness,
    execution_id: &str,
    turns: Vec<AgentTurn>,
) -> Vec<engine_support::AgentCall> {
    let agent = Arc::new(ScriptedAgentExecutor::new(turns));
    let finished = Arc::new(
        harness
            .engine()
            .with_executor(ActionKind::Agent, agent.clone()),
    )
    .try_begin_resume(execution_id)
    .expect("resume")
    .run_to_completion(&workflow("step_history"))
    .await
    .expect("run on");
    assert_eq!(finished.status, ExecutionStatus::Completed);
    agent.calls()
}

/// The comment for the chosen step, and the comment left on the pause after
/// it, reach the first attempt of that step only, in a prompt of its own
/// rather than the session the step reported before; a later entry into the
/// same step gets neither. The comment on the pause is given once.
#[tokio::test]
async fn a_chosen_steps_comment_reaches_its_first_attempt_only() {
    let harness = Harness::new();
    let (engine, paused) = back_at_plan(&harness).await;

    engine
        .select_step(
            &workflow("step_history"),
            &paused.id,
            &chosen("plan", Some("use the new API"), Some("mind the flaky test")),
        )
        .expect("choose the step");
    let selected = engine.store().load_execution(&paused.id).unwrap();
    let again = engine
        .leave_resume_message(&paused.id, "c-1", "mind the flaky test")
        .expect("the same comment again");
    assert_eq!(again.metadata, selected.metadata, "given once");

    let calls = resumed_with(
        &harness,
        &paused.id,
        vec![
            AgentTurn::label("needs_requirements_revision", "again"),
            AgentTurn::label("drafted", "drafted"),
            AgentTurn::label("plan_ready", "planned"),
        ],
    )
    .await;

    assert_eq!(calls.len(), 3);
    let first = &calls[0].prompt;
    let note = first.find("use the new API").expect("the note");
    let comment = first.find("mind the flaky test").expect("the comment");
    assert!(note < comment, "{first}");
    assert!(calls[0].resume_session.is_none(), "{:?}", calls[0]);
    for later in &calls[1..] {
        assert!(
            !later.prompt.contains("use the new API")
                && !later.prompt.contains("mind the flaky test"),
            "{}",
            later.prompt
        );
    }
}

/// A comment kept for the chosen step is dropped when the owner moves the
/// execution to another step before any attempt: no step gets it.
#[tokio::test]
async fn a_chosen_steps_comment_does_not_follow_the_execution_elsewhere() {
    let harness = Harness::new();
    let (engine, paused) = back_at_plan(&harness).await;
    let definition = workflow("step_history");
    engine
        .select_step(
            &definition,
            &paused.id,
            &chosen("plan", Some("use the new API"), None),
        )
        .expect("choose plan");
    engine
        .select_step(&definition, &paused.id, &chosen("brainstorm", None, None))
        .expect("choose brainstorm");

    let calls = resumed_with(
        &harness,
        &paused.id,
        vec![
            AgentTurn::label("drafted", "drafted"),
            AgentTurn::label("plan_ready", "planned"),
        ],
    )
    .await;

    assert_eq!(calls.len(), 2);
    assert!(calls
        .iter()
        .all(|call| !call.prompt.contains("use the new API")));
}

/// A comment for a step that runs no agent is refused before anything is
/// written; the same step without a comment can be chosen.
#[tokio::test]
async fn a_comment_for_a_step_that_runs_no_agent_is_refused() {
    let harness = Harness::new();
    let definition = workflow("script_gate");
    let started = harness
        .engine()
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    let engine = harness.engine();
    let events_before = harness.events(&started.id).len();

    let error = engine
        .select_step(
            &definition,
            &started.id,
            &chosen("finalize", Some("x"), None),
        )
        .expect_err("no agent takes the comment");

    assert!(
        matches!(error, EngineError::InvalidTransition { .. }),
        "{error:?}"
    );
    let stored = harness.store().load_execution(&started.id).unwrap();
    assert_eq!(stored.current_state, started.current_state);
    assert_eq!(stored.status, started.status);
    assert_eq!(stored.metadata, started.metadata);
    assert_eq!(harness.events(&started.id).len(), events_before);
    engine
        .select_step(
            &definition,
            &started.id,
            &chosen("finalize", Some("  "), None),
        )
        .expect("a blank comment is no comment");
}

/// A save that fails leaves the execution as it was: the move, the note and
/// the key of the comment on the pause are stored together or not at all.
#[tokio::test]
async fn a_failed_save_leaves_the_chosen_step_and_its_comment_unstored() {
    let harness = Harness::new();
    let (engine, paused) = back_at_plan(&harness).await;
    let before = harness.store().load_execution(&paused.id).unwrap();
    // The save writes `context.json` first: a folder in its place makes it fail.
    let context = harness.store().paths().context_file(&paused.id);
    std::fs::remove_file(&context).expect("remove the context");
    std::fs::create_dir(&context).expect("block the context");

    let error = engine
        .select_step(
            &workflow("step_history"),
            &paused.id,
            &chosen(
                "brainstorm",
                Some("use the new API"),
                Some("mind the flaky test"),
            ),
        )
        .expect_err("the save fails");

    assert!(matches!(error, EngineError::Persistence(_)), "{error:?}");
    let stored = harness.store().load_execution(&paused.id).unwrap();
    assert_eq!(stored.current_state, before.current_state);
    assert_eq!(stored.status, before.status);
    assert_eq!(stored.metadata, before.metadata);
}

fn git_in(dir: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A repository with one commit holding `tracked.txt`.
fn committed_repository(dir: &std::path::Path) -> String {
    std::fs::create_dir_all(dir).expect("create repository");
    git_in(dir, &["init", "-q"]);
    std::fs::write(dir.join("tracked.txt"), "base\n").expect("write");
    git_in(dir, &["add", "tracked.txt"]);
    git_in(dir, &["commit", "-q", "-m", "base"]);
    git_in(dir, &["rev-parse", "HEAD"])
}

/// Each repository of a task is checkpointed on its own, with its own base
/// and its own `preserve_paths`, and an uncommitted change of one survives
/// materialising into a fresh checkout (AE5).
#[tokio::test]
async fn every_repository_of_a_task_is_checkpointed_and_materialised_on_its_own() {
    use narsor_engine::domain::{RepositoryInfo, WorkspaceRepository};
    use narsor_engine::workspace::{materialise, Base, MaterialiseRequest};

    let harness = Harness::new();
    // `code` is the workspace the scripts run in; `docs` sits beside it.
    let code = harness.workspace_dir();
    let docs = harness.root().join("docs");
    let code_base = committed_repository(&code);
    let docs_base = committed_repository(&docs);
    std::fs::write(code.join("uncommitted.txt"), "wip\n").unwrap();
    std::fs::write(docs.join("tracked.txt"), "edited\n").unwrap();
    std::fs::write(docs.join(".gitignore"), "ignored.log\n").unwrap();
    std::fs::write(docs.join("ignored.log"), "kept anyway\n").unwrap();

    let mut definition = workflow("two_steps");
    definition.repositories = vec![
        RepositoryDefinition {
            name: "code".to_string(),
            primary: true,
            base_branch: None,
            description: None,
            source: RepositorySource::Git {
                repository: "code".to_string(),
            },
            preserve_paths: Vec::new(),
        },
        RepositoryDefinition {
            name: "docs".to_string(),
            primary: false,
            base_branch: None,
            description: None,
            source: RepositorySource::Git {
                repository: "docs".to_string(),
            },
            preserve_paths: vec!["ignored.log".to_string()],
        },
    ];
    let entry =
        |name: &str, path: &std::path::Path, primary: bool, base: &str| WorkspaceRepository {
            name: name.to_string(),
            path: path.display().to_string(),
            primary,
            branch: None,
            repository: Some(RepositoryInfo {
                id: name.to_string(),
                name: name.to_string(),
                provider: "git".to_string(),
                remote: path.display().to_string(),
            }),
            base_commit: Some(base.to_string()),
        };
    let mut workspace = harness.workspace();
    workspace.root = Some(harness.root().display().to_string());
    workspace.repositories = vec![
        entry("code", &code, true, &code_base),
        entry("docs", &docs, false, &docs_base),
    ];

    let engine = harness.engine().with_checkpoints();
    let execution = engine
        .start(&definition, json!({}), workspace)
        .expect("start");
    engine
        .run_steps(&definition, &execution.id, 1)
        .await
        .expect("one step");

    let paths = harness.store().paths().clone();
    let scratch = harness.root().join("scratch");
    for (name, base, bundle, expected, preserved) in [
        (
            "code",
            &code_base,
            paths.checkpoint_file(&execution.id, "code"),
            ("uncommitted.txt", "wip\n"),
            None,
        ),
        (
            "docs",
            &docs_base,
            paths.checkpoint_file(&execution.id, "docs"),
            ("tracked.txt", "edited\n"),
            Some(("ignored.log", "kept anyway\n")),
        ),
    ] {
        assert!(bundle.is_file(), "{name} has its own bundle");
        let fresh = harness.root().join(format!("fresh-{name}"));
        let source = if name == "code" { &code } else { &docs };
        git_in(
            harness.root(),
            &[
                "clone",
                "-q",
                &source.display().to_string(),
                &fresh.display().to_string(),
            ],
        );
        git_in(&fresh, &["checkout", "-q", "--detach", base]);
        materialise(MaterialiseRequest {
            work_tree: &fresh,
            base: Base::Commit(base.clone()),
            scratch: &scratch.join(name),
            bundle: &bundle,
        })
        .expect("materialise");
        assert_eq!(
            std::fs::read_to_string(fresh.join(expected.0)).unwrap(),
            expected.1,
            "{name}"
        );
        if let Some((file, content)) = preserved {
            assert_eq!(std::fs::read_to_string(fresh.join(file)).unwrap(), content);
        }
    }
}

// ---------------------------------------------------------------------------
// The session the current step can be continued in
// ---------------------------------------------------------------------------

/// An engine whose agent runs on the fake harness, with the log and the
/// timeline file written as a runner writes them.
fn engine_on_the_fake_harness(harness: &Harness) -> (engine_support::FakeHarness, Arc<Engine>) {
    use narsor_engine::engine::{
        AgentExecutor, ClaudeCodeAdapter, FileReadingSink, HarnessRegistry, LoggingEventSink,
    };
    let fake = engine_support::FakeHarness::install(harness.root().join("bin"));
    let store = harness.store();
    let agent = AgentExecutor::with_harnesses(
        HarnessRegistry::defaults()
            .with_adapter(Arc::new(ClaudeCodeAdapter::with_program(fake.program()))),
    )
    .with_event_sink(Arc::new(LoggingEventSink::new(store.clone(), None)))
    .with_reading_sink(Arc::new(FileReadingSink::new(store.clone(), None)));
    let engine = Engine::new(store)
        .with_agent_timeout(Some(1))
        .with_executor(ActionKind::Agent, Arc::new(agent));
    (fake, Arc::new(engine))
}

/// The `system` line a claude harness opens its stream with.
fn session_line(session: &str) -> String {
    format!(
        "{}\n",
        json!({ "type": "system", "subtype": "init", "session_id": session })
    )
}

/// Records that the state `state` completed a session `session` on an
/// earlier entry.
fn completed_earlier(execution: &mut WorkflowExecution, state: &str, session: &str) {
    execution.metadata["engine"]["completed_agent_sessions"] = json!({
        state: { "action_execution_id": "earlier", "harness": "claude-code", "session_id": session }
    });
}

/// Runs the `agent_failure` workflow to its failure, after the state's
/// earlier entry completed session `s-1`.
async fn fail_after_an_earlier_session(
    harness: &Harness,
    engine: &Arc<Engine>,
) -> WorkflowExecution {
    let definition = workflow("agent_failure");
    let mut execution = engine
        .start(&definition, json!({}), harness.workspace())
        .expect("start");
    completed_earlier(&mut execution, "work", "s-1");
    harness.store().save_execution(&execution).expect("save");
    let failed = engine
        .try_begin_resume(&execution.id)
        .expect("resume")
        .run_to_completion(&definition)
        .await
        .expect("run to the failure");
    assert_eq!(failed.status, ExecutionStatus::Failed);
    failed
}

/// The step failed in the session its harness reported, whether the
/// harness ended with an error or ran out of time: the failure records that
/// session, and the step is continued in it, not in the session an earlier
/// entry of the state completed.
#[tokio::test]
async fn a_failed_step_is_continued_in_the_session_it_failed_in() {
    for (case, session) in [("harness error", "s-2"), ("timeout", "s-3")] {
        let harness = Harness::new();
        let (fake, engine) = engine_on_the_fake_harness(&harness);
        fake.answers(&session_line(session));
        if case == "timeout" {
            fake.sleeps(5);
        } else {
            fake.fails(1, "the harness broke");
        }

        let failed = fail_after_an_earlier_session(&harness, &engine).await;

        let failure = step_failure(&failed)
            .expect("read the record")
            .expect("the failure is recorded");
        assert_eq!(failure.harness.as_deref(), Some("claude-code"), "{case}");
        assert_eq!(
            failure.harness_session_id.as_deref(),
            Some(session),
            "{case}"
        );
        let events = harness.events(&failed.id);
        let resumable = resumable_agent_session(&harness.store(), &failed, &events)
            .unwrap_or_else(|| panic!("{case}: a session to continue"));
        assert_eq!(resumable.harness_session_id, session, "{case}");

        // The timeline file is lost: the failure record still names the
        // session, and the earlier one of the state stays out of it.
        let timeline = harness
            .store()
            .execution_dir(&failed.id)
            .join("timeline.json");
        std::fs::remove_file(timeline).expect("drop the timeline file");
        let resumable = resumable_agent_session(&harness.store(), &failed, &events)
            .unwrap_or_else(|| panic!("{case}: the failure's session without the file"));
        assert_eq!(resumable.harness_session_id, session, "{case}");
    }
}

/// What the log and the timeline file say about the current step decides
/// the session, in order: an attempt cut mid-step is continued in the
/// session it reported; one whose session ended well gives way to the
/// session the state completed; a step that never had a session has none.
#[tokio::test]
async fn the_session_to_continue_follows_the_steps_latest_attempt() {
    use narsor_engine::engine::timeline_file::{record_session, ReportedSession};

    struct Case {
        name: &'static str,
        reported: Option<&'static str>,
        completed: bool,
        earlier: Option<&'static str>,
        expected: Option<&'static str>,
    }
    let cases = [
        Case {
            name: "cut after its session was reported",
            reported: Some("s-cut"),
            completed: false,
            earlier: Some("s-old"),
            expected: Some("s-cut"),
        },
        Case {
            name: "its session ended well",
            reported: Some("s-done"),
            completed: true,
            earlier: Some("s-state"),
            expected: Some("s-state"),
        },
        Case {
            name: "cut before any session",
            reported: None,
            completed: false,
            earlier: None,
            expected: None,
        },
    ];
    for case in cases {
        let harness = Harness::new();
        let engine = harness.engine();
        let definition = workflow("agent_failure");
        let mut execution = engine
            .start(&definition, json!({}), harness.workspace())
            .expect("start");
        if let Some(earlier) = case.earlier {
            completed_earlier(&mut execution, "work", earlier);
        }
        execution.current_state = Some("work".to_string());
        harness.store().save_execution(&execution).expect("save");
        let log = harness.store().event_log(&execution.id);
        let attempt = "work-under-way";
        log.append_next(
            &execution.id,
            EventData::ActionStarted {
                action_execution_id: attempt.to_string(),
                state_id: "work".to_string(),
                action_type: "agent".to_string(),
                decision_by: None,
            },
        )
        .expect("append");
        log.append_next(
            &execution.id,
            EventData::AgentSessionStarted {
                session_id: "narsor-session".to_string(),
                harness: "claude-code".to_string(),
                action_execution_id: Some(attempt.to_string()),
                resumed_session: None,
                model: None,
                effort: None,
            },
        )
        .expect("append");
        if let Some(reported) = case.reported {
            record_session(
                &harness.store(),
                &execution.id,
                attempt,
                ReportedSession {
                    harness: "claude-code".to_string(),
                    harness_session_id: reported.to_string(),
                },
            )
            .expect("record the session");
        }
        if case.completed {
            log.append_next(
                &execution.id,
                EventData::AgentSessionCompleted {
                    session_id: "narsor-session".to_string(),
                    action_execution_id: Some(attempt.to_string()),
                    harness_session_id: case.reported.map(str::to_string),
                },
            )
            .expect("append");
        } else {
            let reconciliation = reconcile(&harness.store(), &execution.id).expect("reconcile");
            assert_eq!(
                reconciliation.status,
                ExecutionStatus::Unknown,
                "{}",
                case.name
            );
        }

        let execution = harness.store().load_execution(&execution.id).expect("load");
        let events = harness.events(&execution.id);
        let found = resumable_agent_session(&harness.store(), &execution, &events);
        assert_eq!(
            found.map(|session| session.harness_session_id).as_deref(),
            case.expected,
            "{}",
            case.name
        );
    }
}

/// A failure recorded before the session was kept with it reads as one
/// without a session.
#[test]
fn a_step_failure_recorded_without_its_session_still_reads() {
    let failure: StepFailure = serde_json::from_value(json!({
        "state_id": "work",
        "action_execution_id": "a-1",
        "episode": "a-1",
        "error": "the build broke",
        "side_effect_free": false,
    }))
    .expect("an old record reads");
    assert_eq!((failure.harness, failure.harness_session_id), (None, None));
}

// ---------------------------------------------------------------------------
// A recovery that carries the owner's message
// ---------------------------------------------------------------------------

const DECISION: &str = "owner resume after the task's workload stopped unexpectedly";

/// A recovery with the owner's `text` under `key`, and the runner's note.
fn with_message(key: &str, text: &str) -> Recovery {
    Recovery {
        comment: Some(DECISION.to_string()),
        owner_message: Some(OwnerMessage {
            key: key.to_string(),
            text: text.to_string(),
        }),
        ..Recovery::default()
    }
}

/// An `agent_failure` execution whose step `work` was cut mid-attempt, its
/// harness having reported `session` first when there is one: `Unknown`
/// after reconciliation.
fn cut_mid_step(harness: &Harness, session: Option<&str>) -> WorkflowExecution {
    use narsor_engine::engine::timeline_file::{record_session, ReportedSession};

    let engine = harness.engine();
    let mut execution = engine
        .start(&workflow("agent_failure"), json!({}), harness.workspace())
        .expect("start");
    execution.current_state = Some("work".to_string());
    harness.store().save_execution(&execution).expect("save");
    let log = harness.store().event_log(&execution.id);
    for data in [
        EventData::StateEntered {
            state_id: "work".to_string(),
        },
        EventData::ActionStarted {
            action_execution_id: "work-under-way".to_string(),
            state_id: "work".to_string(),
            action_type: "agent".to_string(),
            decision_by: None,
        },
    ] {
        log.append_next(&execution.id, data).expect("append");
    }
    if let Some(session) = session {
        record_session(
            &harness.store(),
            &execution.id,
            "work-under-way",
            ReportedSession {
                harness: "claude-code".to_string(),
                harness_session_id: session.to_string(),
            },
        )
        .expect("record the session");
    }
    let reconciliation = reconcile(&harness.store(), &execution.id).expect("reconcile");
    assert_eq!(reconciliation.status, ExecutionStatus::Unknown);
    harness.store().load_execution(&execution.id).expect("load")
}

/// Recovers `execution` with `recovery` on an agent that plays `turns`,
/// and runs it to its end.
async fn recover_with(
    harness: &Harness,
    execution: &WorkflowExecution,
    recovery: Recovery,
    turns: Vec<AgentTurn>,
) -> (Arc<ScriptedAgentExecutor>, WorkflowExecution) {
    let agent = Arc::new(ScriptedAgentExecutor::new(turns));
    let engine = Arc::new(
        harness
            .engine()
            .with_executor(ActionKind::Agent, agent.clone()),
    );
    let finished = engine
        .try_begin_recover_with(&execution.id, recovery)
        .expect("recover")
        .run_to_completion(&workflow("agent_failure"))
        .await
        .expect("run after the recovery");
    (agent, finished)
}

/// AE1: the step cut by the lost workload goes on in its own session, with
/// the owner's words as the prompt, the runner's note after them, and no
/// output contract — the session has it already.
#[tokio::test]
async fn covers_ae1_a_message_continues_the_session_of_the_cut_step() {
    let harness = Harness::new();
    let execution = cut_mid_step(&harness, Some("s-1"));

    let (agent, finished) = recover_with(
        &harness,
        &execution,
        with_message("c-1", "Dokończ testy"),
        vec![AgentTurn::label("implemented", "done")],
    )
    .await;

    assert_eq!(finished.status, ExecutionStatus::Completed);
    let calls = agent.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].resume_session.as_deref(), Some("s-1"));
    assert!(calls[0].skips_contract);
    assert!(
        calls[0].prompt.starts_with("Dokończ testy"),
        "{}",
        calls[0].prompt
    );
    assert!(
        calls[0]
            .prompt
            .ends_with(&format!("Operator recovery note:\n{DECISION}")),
        "{}",
        calls[0].prompt
    );
}

/// AE2: a failed step goes on in the session it failed in, and its new
/// answer is still checked against the output contract: one without a
/// label is rejected and asked again.
#[tokio::test]
async fn covers_ae2_a_message_continues_the_session_of_the_failed_step() {
    let harness = Harness::new();
    let mut execution = harness
        .engine()
        .start(&workflow("agent_failure"), json!({}), harness.workspace())
        .expect("start");
    let failure = StepFailure {
        state_id: "work".to_string(),
        action_execution_id: "failed-attempt".to_string(),
        episode: "failed-attempt".to_string(),
        error: "the answer had no choice".to_string(),
        side_effect_free: false,
        conductor_retry: false,
        harness: Some("claude-code".to_string()),
        harness_session_id: Some("s-failed".to_string()),
    };
    execution.status = ExecutionStatus::Failed;
    execution.current_state = Some("work".to_string());
    execution.metadata = json!({ "engine": { "step_failure": failure } });
    harness.store().save_execution(&execution).expect("save");

    let (agent, finished) = recover_with(
        &harness,
        &execution,
        Recovery {
            owner_message: Some(OwnerMessage {
                key: "c-2".to_string(),
                text: "Popraw wynik".to_string(),
            }),
            ..Recovery::default()
        },
        vec![
            AgentTurn::NoLabel {
                reply: Some("still thinking"),
                session: true,
            },
            AgentTurn::label("implemented", "done"),
        ],
    )
    .await;

    assert_eq!(finished.status, ExecutionStatus::Completed);
    let calls = agent.calls();
    assert_eq!(calls[0].resume_session.as_deref(), Some("s-failed"));
    assert_eq!(calls[0].prompt, "Popraw wynik");
    assert!(
        harness
            .event_types(&execution.id)
            .contains(&"action_output_rejected".to_string()),
        "the answer without a label was rejected"
    );
}

/// AE3: with no session to continue, the step starts afresh and the
/// owner's words follow the runner's note in the operator recovery note.
#[tokio::test]
async fn covers_ae3_without_a_session_the_message_is_the_recovery_note() {
    let harness = Harness::new();
    let execution = cut_mid_step(&harness, None);

    let (agent, finished) = recover_with(
        &harness,
        &execution,
        with_message("c-3", "Dokończ testy"),
        vec![AgentTurn::label("implemented", "done")],
    )
    .await;

    assert_eq!(finished.status, ExecutionStatus::Completed);
    let calls = agent.calls();
    assert_eq!(calls[0].resume_session, None);
    assert!(!calls[0].skips_contract);
    assert!(
        calls[0].prompt.ends_with(&format!(
            "Operator recovery note:\n{DECISION}\n\nDokończ testy"
        )),
        "{}",
        calls[0].prompt
    );
}

/// AE4: a message is given once, also when a later recovery of a new
/// failure carries its key again.
#[tokio::test]
async fn covers_ae4_a_message_is_given_once_across_recoveries() {
    let harness = Harness::new();
    let execution = cut_mid_step(&harness, Some("s-1"));

    let (first, failed) = recover_with(
        &harness,
        &execution,
        with_message("c-4", "Dokończ testy"),
        vec![AgentTurn::Fail, AgentTurn::Fail],
    )
    .await;
    assert_eq!(failed.status, ExecutionStatus::Failed);
    assert!(first.calls()[0].prompt.contains("Dokończ testy"));

    let (second, finished) = recover_with(
        &harness,
        &failed,
        with_message("c-4", "Dokończ testy"),
        vec![AgentTurn::label("implemented", "done")],
    )
    .await;

    assert_eq!(finished.status, ExecutionStatus::Completed);
    let prompt = &second.calls()[0].prompt;
    assert!(!prompt.contains("Dokończ testy"), "{prompt}");
}

/// The harness refuses the session the message was meant for: the step
/// starts again at once in a new session, with the message in the note,
/// and does not wait for the owner.
#[tokio::test]
async fn a_refused_session_restarts_the_step_with_the_message_as_its_note() {
    let harness = Harness::new();
    let execution = cut_mid_step(&harness, Some("s-gone"));

    let (agent, finished) = recover_with(
        &harness,
        &execution,
        with_message("c-5", "Dokończ testy"),
        vec![
            AgentTurn::FailOfType("resume_session_rejected"),
            AgentTurn::label("implemented", "done"),
        ],
    )
    .await;

    assert_eq!(finished.status, ExecutionStatus::Completed);
    let calls = agent.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].resume_session.as_deref(), Some("s-gone"));
    assert_eq!(calls[1].resume_session, None);
    assert!(
        calls[1].prompt.ends_with(&format!(
            "Operator recovery note:\n{DECISION}\n\nDokończ testy"
        )),
        "{}",
        calls[1].prompt
    );
}

async fn parked_on_the_usage_limit(harness: &Harness) -> (WorkflowExecution, UsageWait) {
    let agent = Arc::new(ScriptedAgentExecutor::new(vec![AgentTurn::UsageLimit]));
    let parked = harness
        .engine()
        .with_executor(ActionKind::Agent, agent)
        .start_and_run(&workflow("agent_failure"), json!({}), harness.workspace())
        .await
        .expect("run up to the usage limit");
    assert_eq!(parked.status, ExecutionStatus::Paused);
    let wait = usage_wait(&parked)
        .expect("a readable record")
        .expect("the attempt waits for the usage limit");
    (parked, wait)
}

async fn resumed_after_the_wait(
    harness: &Harness,
    execution_id: &str,
    turns: Vec<AgentTurn>,
) -> (Arc<ScriptedAgentExecutor>, WorkflowExecution) {
    let agent = Arc::new(ScriptedAgentExecutor::new(turns));
    let finished = harness
        .engine()
        .with_executor(ActionKind::Agent, agent.clone())
        .resume(&workflow("agent_failure"), execution_id)
        .await
        .expect("resume after the wait");
    (agent, finished)
}

fn count(types: &[String], wanted: &str) -> usize {
    types.iter().filter(|kind| kind.as_str() == wanted).count()
}

#[tokio::test]
async fn reconciliation_leaves_an_execution_parked_on_the_usage_limit_paused() {
    let harness = Harness::new();
    let (parked, wait) = parked_on_the_usage_limit(&harness).await;

    let reconciliation = reconcile(&harness.store(), &parked.id).expect("reconcile");

    assert_eq!(reconciliation.status, ExecutionStatus::Paused);
    let stored = harness.store().load_execution(&parked.id).expect("load");
    assert_eq!(stored.status, ExecutionStatus::Paused);
    assert_eq!(usage_wait(&stored).expect("readable"), Some(wait));
}

#[tokio::test]
async fn after_the_wait_the_same_attempt_continues_its_session() {
    let harness = Harness::new();
    let (parked, wait) = parked_on_the_usage_limit(&harness).await;

    let (agent, finished) = resumed_after_the_wait(
        &harness,
        &parked.id,
        vec![AgentTurn::label("implemented", "done")],
    )
    .await;

    assert_eq!(finished.status, ExecutionStatus::Completed);
    let calls = agent.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].resume_session.as_deref(), Some("agent-session"));
    assert_eq!(calls[0].prompt, USAGE_LIMIT_CONTINUATION_PROMPT);
    assert_eq!(calls[0].action_execution_id, wait.action_execution_id);
    let types = harness.event_types(&parked.id);
    assert_eq!(count(&types, "action_started"), 1, "{types:?}");
    assert_eq!(count(&types, "action_resumed_after_usage_limit"), 1);
    for absent in ["action_retrying", "action_attempt_failed", "action_failed"] {
        assert_eq!(count(&types, absent), 0, "{absent} in {types:?}");
    }
    assert_eq!(usage_wait(&finished).expect("readable"), None);
}

#[tokio::test]
async fn a_continuation_that_stops_on_the_limit_again_waits_again_as_the_same_attempt() {
    let harness = Harness::new();
    let (parked, wait) = parked_on_the_usage_limit(&harness).await;

    let (_, again) =
        resumed_after_the_wait(&harness, &parked.id, vec![AgentTurn::UsageLimit]).await;

    assert_eq!(again.status, ExecutionStatus::Paused);
    assert_eq!(usage_wait(&again).expect("readable"), Some(wait));
    let types = harness.event_types(&parked.id);
    assert_eq!(count(&types, "action_waiting_for_usage_limit"), 2);
    for absent in ["action_retrying", "action_attempt_failed", "action_failed"] {
        assert_eq!(count(&types, absent), 0, "{absent} in {types:?}");
    }
}

#[tokio::test]
async fn a_continuation_that_fails_otherwise_goes_through_the_retry_policy() {
    for (case, first) in [
        ("another error", AgentTurn::Fail),
        (
            "a refused session",
            AgentTurn::FailOfType("resume_session_rejected"),
        ),
    ] {
        let harness = Harness::new();
        let (parked, wait) = parked_on_the_usage_limit(&harness).await;

        let (agent, finished) =
            resumed_after_the_wait(&harness, &parked.id, vec![first, AgentTurn::Fail]).await;

        assert_eq!(finished.status, ExecutionStatus::Failed, "{case}");
        let calls = agent.calls();
        assert_eq!(calls.len(), 2, "{case}");
        assert_eq!(
            calls[0].resume_session.as_deref(),
            Some("agent-session"),
            "{case}"
        );
        assert_eq!(calls[1].resume_session, None, "{case}: a new session");
        assert_ne!(
            calls[1].action_execution_id, wait.action_execution_id,
            "{case}"
        );
        let types = harness.event_types(&parked.id);
        assert_eq!(
            count(&types, "human_input_requested"),
            0,
            "{case}: {types:?}"
        );
        assert_eq!(
            count(&types, "action_attempt_failed"),
            1,
            "{case}: {types:?}"
        );
        assert_eq!(count(&types, "action_failed"), 1, "{case}: {types:?}");
    }
}

#[tokio::test]
async fn an_owner_comment_left_during_the_usage_wait_reaches_the_continued_session() {
    let harness = Harness::new();
    let (parked, _wait) = parked_on_the_usage_limit(&harness).await;
    harness
        .engine()
        .leave_resume_message(&parked.id, "c-usage", "use the v2 API")
        .expect("leave the comment");

    let (agent, finished) = resumed_after_the_wait(
        &harness,
        &parked.id,
        vec![AgentTurn::label("implemented", "done")],
    )
    .await;

    assert_eq!(finished.status, ExecutionStatus::Completed);
    let calls = agent.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].resume_session.as_deref(), Some("agent-session"));
    assert!(calls[0].prompt.contains(USAGE_LIMIT_CONTINUATION_PROMPT));
    assert!(
        calls[0].prompt.contains("use the v2 API"),
        "{}",
        calls[0].prompt
    );
}

#[tokio::test]
async fn a_usage_limit_stop_while_asking_for_the_label_waits_and_asks_again() {
    let harness = Harness::new();
    let agent = Arc::new(ScriptedAgentExecutor::new(vec![
        AgentTurn::NoLabel {
            reply: Some("work done"),
            session: true,
        },
        AgentTurn::UsageLimit,
    ]));
    let parked = harness
        .engine()
        .with_executor(ActionKind::Agent, agent.clone())
        .start_and_run(&workflow("agent_failure"), json!({}), harness.workspace())
        .await
        .expect("run up to the usage limit");

    assert_eq!(parked.status, ExecutionStatus::Paused);
    let wait = usage_wait(&parked)
        .expect("a readable record")
        .expect("the reprompt attempt waits for the usage limit");
    assert_eq!(
        wait.action_execution_id,
        agent.calls()[1].action_execution_id
    );
    let types = harness.event_types(&parked.id);
    for absent in ["action_attempt_failed", "action_failed"] {
        assert_eq!(count(&types, absent), 0, "{absent} in {types:?}");
    }

    let (agent, finished) = resumed_after_the_wait(
        &harness,
        &parked.id,
        vec![
            AgentTurn::NoLabel {
                reply: None,
                session: true,
            },
            AgentTurn::label("implemented", "done"),
        ],
    )
    .await;

    assert_eq!(finished.status, ExecutionStatus::Completed);
    let calls = agent.calls();
    assert_eq!(calls[0].prompt, USAGE_LIMIT_CONTINUATION_PROMPT);
    assert_eq!(calls[0].resume_session.as_deref(), Some("agent-session"));
    assert_eq!(calls.len(), 2, "the label is asked for again");
}
