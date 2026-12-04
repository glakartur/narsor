//! Edits the conductor makes for the owner: the model and effort of a step,
//! and global variables. Both are safe while a pass runs.
//!
//! The agent executor of these tests makes the edit from inside the running
//! step, which is exactly the race the edits must survive.

use crate::engine_support;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

use engine_support::{workflow_file, Harness};
use narsor_engine::domain::{
    ActionError, ActionResult, EventData, ExecutionStatus, WorkflowDefinition,
};
use narsor_engine::engine::step_profile::Setting;
use narsor_engine::engine::{
    ActionExecutor, ActionKind, ActionOutcome, ActionRequest, EditOutcome, Engine,
};
use narsor_engine::persistence::ExecutionStore;
use serde_json::{json, Map, Value};

const WORKFLOW: &str = "v2/engine_task_edits.yaml";

/// What one agent attempt saw when it started.
#[derive(Debug, Clone)]
struct Start {
    step: String,
    model: Option<String>,
    prompt: String,
    stored_mode: Value,
}

type Edit = Box<dyn Fn(&Engine, &WorkflowDefinition, &str) + Send + Sync>;

/// An agent that answers `exit` and runs `edit` while the step `edit_during`
/// runs, with the pass holding its claim.
struct EditingAgent {
    engine: OnceLock<Arc<Engine>>,
    definition: WorkflowDefinition,
    edit_during: &'static str,
    edit: Edit,
    store: ExecutionStore,
    starts: Mutex<Vec<Start>>,
}

impl ActionExecutor for EditingAgent {
    fn execute<'a>(
        &'a self,
        request: ActionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ActionOutcome, ActionError>> + Send + 'a>> {
        let engine = self.engine.get().expect("engine is set");
        let id = request.execution_id.expect("execution id").to_string();
        let step = request.workflow.expect("workflow").step_id.to_string();
        let harness_config = match request.action {
            narsor_engine::domain::ActionConfig::Agent(config) => config,
            _ => panic!("agent only"),
        };
        let context: Value = serde_json::from_slice(
            &std::fs::read(self.store.execution_dir(&id).join("context.json"))
                .expect("context.json"),
        )
        .expect("parse context");
        self.starts.lock().unwrap().push(Start {
            step: step.clone(),
            model: harness_config.harness_step.model.clone(),
            prompt: harness_config.prompt.to_string(),
            stored_mode: context["variables"]["mode"].clone(),
        });
        if step == self.edit_during {
            (self.edit)(engine, &self.definition, &id);
        }
        Box::pin(async { Ok(ActionOutcome::Completed(ActionResult::new("exit"))) })
    }
}

fn values(pairs: Value) -> Map<String, Value> {
    pairs.as_object().expect("an object").clone()
}

struct Run {
    harness: Harness,
    agent: Arc<EditingAgent>,
    execution_id: String,
    status: ExecutionStatus,
}

/// Runs the workflow with `inputs`, calling `edit` during `edit_during`.
async fn run_with_edit(edit_during: &'static str, edit: Edit) -> Run {
    let harness = Harness::new();
    let definition = workflow_file(WORKFLOW);
    let agent = Arc::new(EditingAgent {
        engine: OnceLock::new(),
        definition: definition.clone(),
        edit_during,
        edit,
        store: harness.store(),
        starts: Mutex::new(Vec::new()),
    });
    let engine = Arc::new(
        harness
            .engine()
            .with_executor(ActionKind::Agent, agent.clone()),
    );
    agent.engine.set(engine.clone()).ok();
    // `run` holds the claim a real pass holds; `start_and_run` does not.
    let started = engine
        .start(&definition, json!({ "mode": "fast" }), harness.workspace())
        .expect("start");
    let execution = engine
        .run(&definition, &started.id)
        .await
        .expect("run the workflow");
    Run {
        harness,
        agent,
        execution_id: execution.id,
        status: execution.status,
    }
}

impl Run {
    fn start_of(&self, step: &str) -> Start {
        self.agent
            .starts
            .lock()
            .unwrap()
            .iter()
            .find(|start| start.step == step)
            .cloned()
            .unwrap_or_else(|| panic!("{step} ran"))
    }

    fn events(&self) -> Vec<EventData> {
        self.harness
            .events(&self.execution_id)
            .into_iter()
            .map(|event| event.data)
            .collect()
    }
}

/// AE3: the ceiling is `medium`; `review` is set to `large` while `plan`
/// runs. The entry is `medium` with the request kept, `review` starts on it.
#[tokio::test]
async fn a_step_profile_above_the_ceiling_is_clamped_and_used_by_the_next_attempt() {
    let outcome = Arc::new(Mutex::new(None));
    let seen = outcome.clone();
    let run = run_with_edit(
        "plan",
        Box::new(move |engine, definition, id| {
            let requested = Setting::new(Some("large"), None);
            *seen.lock().unwrap() = Some(
                engine
                    .set_step_profile(definition, id, "review", &requested)
                    .expect("edit"),
            );
        }),
    )
    .await;

    assert_eq!(run.status, ExecutionStatus::Completed);
    let Some(EditOutcome::Applied { changes }) = outcome.lock().unwrap().clone() else {
        panic!("the edit was applied");
    };
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].from, Setting::new(Some("small"), Some("low")));
    assert_eq!(changes[0].to, Setting::new(Some("medium"), Some("low")));
    assert_eq!(changes[0].requested.model.as_deref(), Some("large"));
    assert!(changes[0].clamped);

    let stored = run
        .harness
        .store()
        .read_step_profile(&run.execution_id)
        .expect("read")
        .entries;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].model.as_deref(), Some("medium"));
    assert_eq!(stored[0].requested_model.as_deref(), Some("large"));
    assert_eq!(stored[0].profiled_by, "conductor");

    assert_eq!(run.start_of("plan").model.as_deref(), Some("small"));
    assert_eq!(run.start_of("review").model.as_deref(), Some("medium"));
    let event = run
        .events()
        .into_iter()
        .find_map(|data| match data {
            EventData::StepProfileChanged {
                step_id,
                from_model,
                to_model,
                requested_model,
                clamped,
                ..
            } => Some((step_id, from_model, to_model, requested_model, clamped)),
            _ => None,
        })
        .expect("the change is an event");
    assert_eq!(
        event,
        (
            "review".to_string(),
            Some("small".to_string()),
            Some("medium".to_string()),
            Some("large".to_string()),
            true
        )
    );
}

/// A refused step-profile edit writes nothing.
#[tokio::test]
async fn a_refused_step_profile_edit_leaves_the_file_alone() {
    let reasons = Arc::new(Mutex::new(Vec::new()));
    let seen = reasons.clone();
    let run = run_with_edit(
        "plan",
        Box::new(move |engine, definition, id| {
            for (step, model, effort) in [
                ("nowhere", Some("large"), None),
                ("check", Some("medium"), None),
                ("review", Some("huge"), None),
                ("review", None, Some("extreme")),
                ("review", None, None),
            ] {
                let outcome = engine
                    .set_step_profile(definition, id, step, &Setting::new(model, effort))
                    .expect("edit");
                seen.lock().unwrap().push(outcome);
            }
        }),
    )
    .await;

    let outcomes = reasons.lock().unwrap().clone();
    assert_eq!(outcomes.len(), 5);
    for outcome in outcomes {
        assert!(
            matches!(outcome, EditOutcome::Refused { .. }),
            "{outcome:?}"
        );
    }
    assert!(!run
        .harness
        .store()
        .paths()
        .step_profile_file(&run.execution_id)
        .exists());
    assert!(!run
        .events()
        .iter()
        .any(|data| matches!(data, EventData::StepProfileChanged { .. })));
}

/// A variable edit while a pass runs is queued: the running step does not
/// see it, the next state reads it, and the event is recorded at the
/// boundary.
#[tokio::test]
async fn a_variable_edit_during_a_pass_is_queued_until_the_step_boundary() {
    let outcome = Arc::new(Mutex::new(None));
    let seen = outcome.clone();
    let run = run_with_edit(
        "plan",
        Box::new(move |engine, definition, id| {
            *seen.lock().unwrap() = Some(
                engine
                    .set_variables(definition, id, &values(json!({ "mode": "careful" })))
                    .expect("edit"),
            );
        }),
    )
    .await;

    let Some(EditOutcome::Queued { changes }) = outcome.lock().unwrap().clone() else {
        panic!("the edit was queued");
    };
    assert_eq!(changes[0].variable, "mode");
    assert_eq!(changes[0].from, Some(json!("fast")));
    assert_eq!(changes[0].to, json!("careful"));

    assert_eq!(run.status, ExecutionStatus::Completed);
    assert_eq!(run.start_of("plan").stored_mode, json!("fast"));
    assert!(run.start_of("review").prompt.contains("Mode: careful."));
    assert_eq!(
        run.harness.stored_context(&run.execution_id)["variables"]["mode"],
        "careful"
    );
    assert!(
        !run.harness
            .store()
            .paths()
            .pending_edits_file(&run.execution_id)
            .exists(),
        "the file is removed with the merge"
    );
    let types = run.harness.event_types(&run.execution_id);
    let changed = types
        .iter()
        .position(|t| t == "variable_changed_by_conductor")
        .expect("the event is recorded");
    let review_entered = types
        .iter()
        .rposition(|t| t == "state_entered")
        .expect("review was entered");
    assert!(changed < review_entered, "{types:?}");
}

/// With no pass, the edit is applied at once, with one event.
#[tokio::test]
async fn a_variable_edit_without_a_pass_is_applied_at_once() {
    let harness = Harness::new();
    let definition = workflow_file(WORKFLOW);
    let engine = harness.engine();
    let execution = engine
        .start(&definition, json!({ "mode": "fast" }), harness.workspace())
        .expect("start");

    let outcome = engine
        .set_variables(
            &definition,
            &execution.id,
            &values(json!({ "mode": "careful", "count": 3 })),
        )
        .expect("edit");

    let EditOutcome::Applied { changes } = outcome else {
        panic!("applied, got {outcome:?}");
    };
    assert_eq!(changes.len(), 2);
    let context = harness.stored_context(&execution.id);
    assert_eq!(context["variables"]["mode"], "careful");
    assert_eq!(context["variables"]["count"], 3);
    let events: Vec<_> = harness
        .events(&execution.id)
        .into_iter()
        .filter(|event| matches!(event.data, EventData::VariableChangedByConductor { .. }))
        .collect();
    assert_eq!(events.len(), 2);
}

/// One bad value refuses the whole call.
#[tokio::test]
async fn a_variable_call_with_one_bad_value_writes_nothing() {
    let harness = Harness::new();
    let definition = workflow_file(WORKFLOW);
    let engine = harness.engine();
    let execution = engine
        .start(&definition, json!({ "mode": "fast" }), harness.workspace())
        .expect("start");

    for bad in [
        json!({ "mode": "careful", "ghost": 1 }),
        json!({ "mode": "careful", "memo": "x" }),
        json!({ "mode": "careful", "count": "three" }),
        json!({ "mode": "reckless" }),
    ] {
        let outcome = engine
            .set_variables(&definition, &execution.id, &values(bad.clone()))
            .expect("edit");
        assert!(matches!(outcome, EditOutcome::Refused { .. }), "{bad}");
    }

    assert_eq!(
        harness.stored_context(&execution.id)["variables"]["mode"],
        "fast"
    );
    assert!(!harness
        .event_types(&execution.id)
        .iter()
        .any(|t| t == "variable_changed_by_conductor"));
    assert!(!harness
        .store()
        .paths()
        .pending_edits_file(&execution.id)
        .exists());
}

/// A queued edit that a stopped runner left behind is applied before the
/// first pass after the restart.
#[tokio::test]
async fn a_queued_edit_is_applied_before_the_first_pass_after_a_restart() {
    let harness = Harness::new();
    let definition = workflow_file(WORKFLOW);
    let engine = harness.engine();
    let execution = engine
        .start(&definition, json!({ "mode": "fast" }), harness.workspace())
        .expect("start");
    // What an edit made during a pass leaves when the runner stops before the
    // boundary.
    harness
        .store()
        .write_pending_edits(
            &execution.id,
            &narsor_engine::persistence::PendingEdits::new(values(json!({ "mode": "careful" }))),
        )
        .expect("queue");

    let agent = Arc::new(EditingAgent {
        engine: OnceLock::new(),
        definition: definition.clone(),
        edit_during: "none",
        edit: Box::new(|_, _, _| {}),
        store: harness.store(),
        starts: Mutex::new(Vec::new()),
    });
    let engine = Arc::new(
        harness
            .engine()
            .with_executor(ActionKind::Agent, agent.clone()),
    );
    agent.engine.set(engine.clone()).ok();
    let finished = engine.run(&definition, &execution.id).await.expect("run");

    assert_eq!(finished.status, ExecutionStatus::Completed);
    assert_eq!(
        agent.starts.lock().unwrap()[0].stored_mode,
        json!("careful"),
        "the first step already sees the edit"
    );
}

/// A value or a queue that would pass the reader's size limit is refused,
/// and a normal edit after it still works.
#[tokio::test]
async fn an_oversized_variable_edit_is_refused_and_a_later_edit_still_works() {
    let outcomes = Arc::new(Mutex::new(Vec::new()));
    let seen = outcomes.clone();
    let run = run_with_edit(
        "plan",
        Box::new(move |engine, definition, id| {
            let big = "x".repeat(60 * 1024);
            // A queue that is nearly full already.
            let filler: Map<String, Value> =
                (0..4).map(|n| (format!("filler{n}"), json!(big))).collect();
            engine
                .store()
                .write_pending_edits(id, &narsor_engine::persistence::PendingEdits::new(filler))
                .expect("queue");
            let edit = |pairs: Value| {
                seen.lock().unwrap().push(
                    engine
                        .set_variables(definition, id, &values(pairs))
                        .expect("edit"),
                );
            };
            edit(json!({ "summary": "y".repeat(70 * 1024) }));
            edit(json!({ "summary": "y".repeat(30 * 1024) }));
            edit(json!({ "mode": "careful" }));
        }),
    )
    .await;

    let outcomes = outcomes.lock().unwrap();
    assert!(
        matches!(outcomes[0], EditOutcome::Refused { .. }),
        "one value too large"
    );
    assert!(
        matches!(outcomes[1], EditOutcome::Refused { .. }),
        "queue too large"
    );
    assert!(
        matches!(outcomes[2], EditOutcome::Queued { .. }),
        "{:?}",
        outcomes[2]
    );
    assert_eq!(run.status, ExecutionStatus::Completed);
    assert!(run.start_of("review").prompt.contains("Mode: careful."));
}
