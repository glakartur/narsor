use super::operator::{check_conductor_command, check_override_state, check_step_choice};
use super::tasks::{manual_transitions, transition_offer, workflow_steps};
use super::*;
use crate::engine::{manual_override_allowed, plan_operator_transition};
use crate::orchestration::{RunnerState, TaskRecord};
use crate::workflow::load_from_str;

const UNIFIED: &str = r#"
schema: v2
name: unified
version: 1
states:
  work:
    action:
      type: script
      command: "true"
    exit: { next: completed }
  completed: {}
terminal_states: { completed: completed }
"#;

/// The offer of a control plane and the verdict of the runner agree: a
/// forced jump leaves every state that is not terminal, and no terminal one.
#[test]
fn a_forced_jump_is_offered_and_allowed_only_from_a_state_that_is_not_terminal() {
    let definition = load_from_str(UNIFIED).unwrap();
    for (from, to, allowed) in [("work", "completed", true), ("completed", "work", false)] {
        let state = &definition.states[from];

        let offer = transition_offer(&definition, from).expect(from);
        let verdict = plan_operator_transition(&definition, state, to, true);

        assert_eq!(offer.override_allowed, allowed, "{from}");
        assert_eq!(manual_override_allowed(state), allowed, "{from}");
        assert_eq!(verdict.is_ok(), allowed, "{from}");
        assert_eq!(!offer.override_targets.is_empty(), allowed, "{from}");
    }
}

const STEPS: &str = r#"
schema: v2
name: steps
version: 1
states:
  work:
    action:
      type: script
      command: "true"
    exit: { next: check }
  check:
    action:
      type: script
      command: "true"
    exit: { next: completed }
  completed: {}
terminal_states: { completed: completed }
"#;

/// A record of a task whose launch spec carries `yaml` as its workflow,
/// stored by a real control plane, in `runner_state`.
pub(in crate::controller_protocol::service) fn record_of(
    yaml: Option<&str>,
    runner_state: RunnerState,
) -> TaskRecord {
    use crate::domain::{
        GitIdentity, ResolvedEnvironment, ResourceProfile, TaskId, TaskLaunchSpec, TaskRepository,
        TaskRepositorySource, TaskWorkspace,
    };
    use crate::orchestration::{ControlPlane, NewTask, OwnerRef};
    let root = std::env::temp_dir().join(format!("narsor-service-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let workspace = TaskWorkspace::single(TaskRepository::new(
        "narsor",
        TaskRepositorySource::Git(Box::new(GitIdentity {
            repository: Some("narsor".to_string()),
            remote_url: "https://example.com/narsor.git".to_string(),
            commit: "614c3a8".repeat(5) + "abcde",
            git_ref: None,
            ref_origin: None,
            credential: None,
        })),
    ));
    let mut spec = TaskLaunchSpec::new(
        "steps",
        1,
        serde_json::json!({}),
        workspace,
        ResolvedEnvironment::harness_only("claude-code"),
        ResourceProfile::new(1000, 2048),
    );
    if let Some(yaml) = yaml {
        spec = spec.with_definition(&load_from_str(yaml).unwrap()).unwrap();
    }
    let control = ControlPlane::new(crate::persistence::ServerStatePaths::new(&root));
    let mut record = control
        .create_task(NewTask::new(
            TaskId::parse("task-1").unwrap(),
            OwnerRef::new("oidc:https://issuer|artur"),
            spec,
        ))
        .unwrap();
    let _ = std::fs::remove_dir_all(&root);
    record.runner_state = runner_state;
    record
}

/// `record` with a runner that last reported the execution in `state`.
fn with_reported_state(mut record: TaskRecord, state: &str) -> TaskRecord {
    record.runner = Some(crate::orchestration::RunnerObservation {
        incarnation: "pod-1".to_string(),
        launch_generation: 1,
        snapshot: serde_json::from_value(serde_json::json!({
            "snapshot_sequence": 1,
            "execution_status": "running",
            "execution_cursor": {
                "execution_id": "e",
                "current_state": state,
                "action_execution_id": null,
                "current_action_type": "script"
            },
            "event_cursor": 0,
            "observed_at": "2026-11-20T10:00:00Z"
        }))
        .unwrap(),
        received_at: chrono::Utc::now(),
        safe_point_generation: None,
        timeline_digest: None,
    });
    record
}

/// A stopped task carries a declared exit out at its next start; the
/// override is a running task's only — a stopped one changes its step.
#[test]
fn a_stopped_task_offers_its_declared_exits_without_the_override() {
    let at_work = |state| with_reported_state(record_of(Some(STEPS), state), "work");

    let live = manual_transitions(&at_work(RunnerState::Running)).unwrap();
    let paused = manual_transitions(&at_work(RunnerState::Stopped)).unwrap();

    assert!(live.has_override());
    assert_eq!(paused.exits, live.exits);
    assert!(!paused.exits.is_empty());
    assert!(!paused.override_allowed);
    assert!(paused.override_targets.is_empty());
    for state in [
        RunnerState::PauseRequested,
        RunnerState::Interrupted,
        RunnerState::Unknown,
        RunnerState::Queued,
    ] {
        assert!(manual_transitions(&at_work(state)).is_none(), "{state:?}");
    }
}

#[test]
fn an_override_is_refused_for_a_stopped_task() {
    let stopped = record_of(Some(STEPS), RunnerState::Stopped);
    let running = record_of(Some(STEPS), RunnerState::Running);

    match check_override_state(&stopped, true) {
        Err(ProtocolError::BadRequest { code, .. }) => assert_eq!(code, "override_not_allowed"),
        other => panic!("an override of a stopped task: {other:?}"),
    }
    assert!(check_override_state(&stopped, false).is_ok());
    assert!(check_override_state(&running, true).is_ok());
}

#[test]
fn a_step_choice_names_a_step_of_the_workflow() {
    let record = record_of(Some(STEPS), RunnerState::Stopped);

    assert!(check_step_choice(&record, "check", None).is_ok());
    match check_step_choice(&record, "nowhere", None) {
        Err(ProtocolError::BadRequest { code, .. }) => assert_eq!(code, "unknown_step"),
        other => panic!("an unknown step: {other:?}"),
    }
    match check_step_choice(&record, "  ", None) {
        Err(ProtocolError::BadRequest { code, .. }) => assert_eq!(code, "missing_target"),
        other => panic!("an empty target: {other:?}"),
    }
}

#[test]
fn a_step_choice_is_not_checked_without_a_workflow_snapshot() {
    let record = record_of(None, RunnerState::Stopped);

    assert!(check_step_choice(&record, "anything", Some("x")).is_ok());
}

/// A comment for the agent is refused for a step that runs none: no
/// attempt of it could take the comment, and it must not reach a later
/// step. A blank comment is no comment.
#[test]
fn a_comment_is_refused_for_a_step_that_runs_no_agent() {
    let scripts = record_of(Some(STEPS), RunnerState::Stopped);
    let agents = record_of(Some(PROFILE_THEN_AGENT), RunnerState::Stopped);

    match check_step_choice(&scripts, "check", Some("x")) {
        Err(ProtocolError::BadRequest { code, .. }) => assert_eq!(code, "note_not_allowed"),
        other => panic!("a comment for a script: {other:?}"),
    }
    for (record, step, note) in [
        (&scripts, "check", Some("  ")),
        (&agents, "profile", Some("x")),
        (&agents, "work", Some("x")),
    ] {
        assert!(
            check_step_choice(record, step, note).is_ok(),
            "{step}: {note:?}"
        );
    }
}

#[test]
fn the_steps_of_a_stopped_task_start_at_the_initial_state_and_name_their_kind() {
    let record = record_of(Some(STEPS), RunnerState::Stopped);
    let initial = record
        .launch_spec
        .definition()
        .unwrap()
        .initial_state
        .to_string();

    let steps = workflow_steps(&record).expect("a stopped task lists its steps");

    assert_eq!(
        steps.first().map(|step| step.id.as_str()),
        Some(initial.as_str())
    );
    let mut rest: Vec<&str> = steps.iter().skip(1).map(|step| step.id.as_str()).collect();
    let sorted = {
        let mut copy = rest.clone();
        copy.sort_unstable();
        copy
    };
    assert_eq!(rest.len(), 2);
    assert_eq!(rest.as_mut_slice(), sorted.as_slice());
    let kind_of = |id: &str| steps.iter().find(|step| step.id == id).unwrap().kind;
    assert_eq!(kind_of("work"), StepKind::Script);
    assert_eq!(kind_of("check"), StepKind::Script);
    assert_eq!(kind_of("completed"), StepKind::Terminal);
}

#[test]
fn a_profile_step_is_listed_with_its_own_kind() {
    let record = record_of(Some(PROFILE_THEN_AGENT), RunnerState::Stopped);

    let steps = workflow_steps(&record).expect("a stopped task lists its steps");

    let kind_of = |id: &str| steps.iter().find(|step| step.id == id).unwrap().kind;
    assert_eq!(kind_of("profile"), StepKind::Profile);
    assert_eq!(kind_of("work"), StepKind::Agent);
}

const PROFILE_THEN_AGENT: &str = r#"
schema: v2
name: steps
version: 1
states:
  profile:
    action:
      type: profile
      harness: claude-code
      message: Decide the models of the later steps.
    exit: { next: work }
  work:
    action:
      type: agent
      harness: claude-code
      message: Do the work.
    exit: { next: completed }
  completed: {}
terminal_states: { completed: completed }
"#;

#[test]
fn a_task_that_is_not_stopped_lists_no_steps() {
    for state in [RunnerState::Running, RunnerState::PauseRequested] {
        assert!(workflow_steps(&record_of(Some(STEPS), state)).is_none());
    }
}

#[test]
fn a_stopped_task_without_a_workflow_snapshot_lists_no_steps() {
    assert!(workflow_steps(&record_of(None, RunnerState::Stopped)).is_none());
}

/// A timeline whose one step `state` points into task storage.
fn timeline_of(state: &str) -> crate::engine::Timeline {
    serde_json::from_value(serde_json::json!({
        "positions": [{
            "label": format!("{state} #1"),
            "state_id": state,
            "visit": 1,
            "action_execution_id": "act-2",
            "action_type": "agent",
            "status": "succeeded",
            "started_at": null,
            "ended_at": null,
            "error": null,
            "resumed_harness_session": null,
            "harness_session_interrupted": false,
            "retry_pending": false,
            "conversation": { "state": "recorded" },
            "attempts": ["act-1", "act-2"],
            "usage": { "cost_usd": 0.5 }
        }],
        "links": { "3": { "link": "position", "value": format!("{state} #1") } },
        "default_position": null
    }))
    .unwrap()
}

/// An archived task whose runner last reported `reported`, with `frozen`
/// as the run kept at archive.
fn archived_with(
    reported: Option<crate::engine::Timeline>,
    frozen: Option<crate::orchestration::ArchivedRun>,
) -> TaskRecord {
    let mut record = record_of(None, RunnerState::Archived);
    record.runner = Some(crate::orchestration::RunnerObservation {
        incarnation: "pod-1".to_string(),
        launch_generation: 1,
        snapshot: serde_json::from_value(serde_json::json!({
            "snapshot_sequence": 1,
            "execution_status": "completed",
            "event_cursor": 0,
            "timeline": reported,
            "observed_at": "2026-11-20T10:00:00Z"
        }))
        .unwrap(),
        received_at: chrono::Utc::now(),
        safe_point_generation: None,
        timeline_digest: None,
    });
    record.archived_run = frozen;
    record
}

#[test]
fn an_archived_task_serves_its_frozen_run_else_its_last_report_trimmed() {
    use super::tasks::served_timeline;
    let store = crate::orchestration::OrchestrationStore::new(
        crate::persistence::ServerStatePaths::new(std::env::temp_dir().join("narsor-unused")),
    );
    let served_timeline = |record: &TaskRecord| served_timeline(record, &store).unwrap();
    let frozen = crate::orchestration::ArchivedRun {
        timeline: Some(crate::orchestration::archived_timeline(&timeline_of(
            "plan",
        ))),
        workspaces: Vec::new(),
    };

    let served = served_timeline(&archived_with(
        Some(timeline_of("later")),
        Some(frozen.clone()),
    ));
    assert_eq!(
        served, frozen.timeline,
        "the frozen copy, not a newer report"
    );

    let served = served_timeline(&archived_with(Some(timeline_of("plan")), None))
        .expect("the last reported timeline");
    let step = &served.positions[0];
    assert_eq!(step.label, "plan #1");
    assert_eq!(step.usage.and_then(|usage| usage.cost_usd), Some(0.5));
    assert!(step.attempt_ids().is_empty(), "{step:?}");
    assert!(served.links.is_empty());

    assert_eq!(served_timeline(&archived_with(None, None)), None);
}

/// The list shows an archived task's cost and end from the timeline its
/// header shows, without reading a file; the archive time is not the end.
#[test]
fn an_archived_task_lists_the_usage_and_the_last_end_of_the_run_it_shows() {
    use super::tasks::archived_run_totals;
    let step = |label: &str, ended_at: &str, cost: f64| {
        serde_json::json!({
            "label": label, "state_id": label, "visit": 1,
            "action_execution_id": null, "action_type": "agent",
            "status": "succeeded", "started_at": null, "ended_at": ended_at,
            "error": null, "resumed_harness_session": null,
            "harness_session_interrupted": false, "retry_pending": false,
            "conversation": { "state": "recorded" }, "attempts": [],
            "usage": { "cost_usd": cost }
        })
    };
    let timeline: crate::engine::Timeline = serde_json::from_value(serde_json::json!({
        "positions": [
            step("late", "2026-11-12T12:00:00Z", 0.25),
            step("early", "2026-11-10T09:00:00Z", 0.5),
        ],
        "links": {},
        "default_position": null
    }))
    .unwrap();
    let frozen = crate::orchestration::ArchivedRun {
        timeline: Some(timeline.clone()),
        workspaces: Vec::new(),
    };

    let totals = archived_run_totals(&archived_with(None, Some(frozen))).expect("archived");

    assert_eq!(totals.usage, narsor_protocol::api::sum(&timeline));
    assert_eq!(totals.usage.and_then(|usage| usage.cost_usd), Some(0.75));
    assert_eq!(
        totals.ended_at.map(|at| at.to_rfc3339()),
        Some("2026-11-12T12:00:00+00:00".to_string())
    );
}

/// The list carries the outcome the record keeps, with its kind, state and
/// status.
#[test]
fn an_archived_task_lists_the_outcome_its_record_keeps() {
    use super::tasks::archived_run_totals;
    use crate::domain::TerminalStatus;
    use narsor_protocol::controller::{TaskOutcomeKind, TaskOutcomeView, TerminalStatusView};
    let mut record = archived_with(None, None);
    record.outcome = Some(crate::orchestration::TaskOutcome::Terminal {
        state: "rejected".into(),
        status: TerminalStatus::Failed,
    });

    let totals = archived_run_totals(&record).expect("archived");

    assert_eq!(
        totals.outcome,
        Some(TaskOutcomeView {
            kind: TaskOutcomeKind::Terminal,
            state: Some("rejected".into()),
            status: Some(TerminalStatusView::Failed),
            forced: false,
        })
    );
}

/// A task with no timeline at all has the field, empty; one that is not
/// archived has none.
#[test]
fn an_archived_task_without_a_timeline_lists_no_totals_and_an_active_one_no_field() {
    use super::tasks::archived_run_totals;

    let empty = archived_run_totals(&archived_with(None, None)).expect("archived");
    assert_eq!(
        (empty.usage, empty.ended_at, empty.outcome),
        (None, None, None)
    );
    assert_eq!(
        archived_run_totals(&record_of(None, RunnerState::Running)),
        None
    );
}

/// A chat command is refused before it reaches the runner when its text is
/// empty or too long, when it names a thread by an id the runner would not
/// take (blank, longer than 64 characters, or of anything but ASCII
/// letters, digits, `-` and `_`), or when it starts a new thread called
/// `main`. The runner's own ids (`main`, a UUID) and a client's simple ones
/// pass.
#[test]
fn a_chat_command_needs_a_message_and_a_safe_thread_id() {
    let chat = |text: &str, thread_id: Option<&str>, new_thread: bool| {
        crate::orchestration::OperatorCommand::ConductorChat {
            text: text.to_string(),
            thread_id: thread_id.map(str::to_string),
            new_thread,
        }
    };
    let longest_id = "a".repeat(64);
    let too_long_id = "a".repeat(65);
    let too_long_text = "a".repeat(4_001);
    let cases: [(&str, Option<&str>, bool, Option<&str>); 15] = [
        ("hello", None, false, None),
        ("hello", Some("main"), false, None),
        (
            "hello",
            Some("6f1c2a9e-3b4d-4e5f-8a7b-0c1d2e3f4a5b"),
            false,
            None,
        ),
        ("hello", Some("side_thread-2"), true, None),
        ("hello", Some(longest_id.as_str()), false, None),
        ("  ", None, false, Some("empty_message")),
        (
            too_long_text.as_str(),
            None,
            false,
            Some("message_too_long"),
        ),
        ("hello", Some(""), true, Some("invalid_thread_id")),
        ("hello", Some("   "), false, Some("invalid_thread_id")),
        (
            "hello",
            Some(too_long_id.as_str()),
            false,
            Some("invalid_thread_id"),
        ),
        ("hello", Some("../main"), false, Some("invalid_thread_id")),
        (
            "hello",
            Some("side thread"),
            false,
            Some("invalid_thread_id"),
        ),
        ("hello", Some("wątek"), false, Some("invalid_thread_id")),
        ("hello", Some("main"), true, Some("invalid_thread_id")),
        ("hello", None, true, None),
    ];
    for (text, thread_id, new_thread, refused_with) in cases {
        let code = match check_conductor_command(&chat(text, thread_id, new_thread)) {
            Ok(()) => None,
            Err(ProtocolError::BadRequest { code, .. }) => Some(code),
            Err(other) => panic!("{thread_id:?}: {other:?}"),
        };
        assert_eq!(
            code.as_deref(),
            refused_with,
            "{text:.10} {thread_id:?} new: {new_thread}"
        );
    }
}

/// A launch resolver whose next catalogue read runs `race` first: the
/// scheduling policy reads the catalogue inside a resume, after the
/// service read the task and before the control plane checks the
/// generation it presents.
struct RacingCatalogue {
    inner: super::test_launches::NoLaunches,
    race: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl crate::environment::LaunchResolver for RacingCatalogue {
    fn catalogue(&self) -> std::sync::Arc<crate::catalogue::CatalogueSnapshot> {
        let race = self.race.lock().unwrap().take();
        if let Some(race) = race {
            race();
        }
        self.inner.catalogue()
    }

    fn resolve(
        &self,
        catalogue: &crate::catalogue::CatalogueSnapshot,
        intent: &crate::environment::LaunchIntent,
    ) -> Result<crate::domain::TaskLaunchSpec, crate::environment::LaunchError> {
        self.inner.resolve(catalogue, intent)
    }
}

/// Issue #279: an environment refresh that lands between the read of a
/// stopped task and the resume its stored answer orders raises the
/// generation without starting the task. The answer must still resume it.
#[test]
fn stored_work_resumes_a_stopped_task_after_a_concurrent_environment_refresh() {
    use crate::orchestration::store::TimelineWrite;
    use crate::orchestration::{ControlPlane, OwnerRef};
    let root = std::env::temp_dir().join(format!("narsor-race-{}", uuid::Uuid::new_v4()));
    let control = ControlPlane::new(crate::persistence::ServerStatePaths::new(&root));
    let template = record_of(Some(STEPS), RunnerState::Stopped);
    let mut stopped = control
        .create_task(crate::orchestration::NewTask::new(
            template.task_id.clone(),
            template.owner.clone(),
            template.launch_spec.clone(),
        ))
        .unwrap();
    stopped.runner_state = RunnerState::Stopped;
    control
        .store()
        .save_task(&mut stopped, TimelineWrite::Keep)
        .unwrap();
    let catalogue = std::sync::Arc::new(RacingCatalogue {
        inner: super::test_launches::NoLaunches::empty(),
        race: std::sync::Mutex::new(None),
    });
    let service = ProtocolService::new(control.clone(), catalogue.clone());
    let task_id = stopped.task_id.clone();
    let other = control.clone();
    *catalogue.race.lock().unwrap() = Some(Box::new(move || {
        other
            .request_environment_refresh(&task_id, OwnerRef::new("oidc:https://issuer|artur"), None)
            .expect("the refresh lands in the window");
    }));

    service.resume_for_work(&stopped, "answer-1").unwrap();

    let after = control.task(&stopped.task_id).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        matches!(
            after.runner_state,
            RunnerState::Provisioning | RunnerState::Queued
        ),
        "the task stayed {:?}",
        after.runner_state
    );
    let resume_key = crate::orchestration::work_resume_key("answer-1");
    assert_eq!(
        after
            .commands
            .iter()
            .filter(|receipt| receipt.idempotency_key == resume_key)
            .count(),
        1
    );
}
