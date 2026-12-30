//! Integration tests of the effect routes of an automation's run (U3) on
//! the service: "create a task" (the owner's request, no deduplication on
//! the server) and the provenance of what a script creates. A real
//! `ProtocolService` over a seeded catalogue (the `always` queue
//! `jira-intake` served by `jira-new`, and a `triage` workflow) and a
//! manual clock; no daemon, no network.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, TimeZone, Utc};
use narsor_engine::controller_protocol::{
    ClaimedObserverRun, ProtocolError, ProtocolService, RunOutcome, RunReport,
};
use narsor_engine::domain::TaskId;
use narsor_engine::observers::{AutomationKey, AutomationRecord, RunStatus};
use narsor_engine::orchestration::{Clock, ControlPlane, OwnerRef, TaskEventKind};
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::controller::{
    CreateTaskRequest, ObserverEffectOutcome, ObserverEffectResponse, OwnerCommand,
    OwnerCommandRequest, RuntimeKey, RuntimeKind,
};
use serde_json::{json, Value};

use crate::automation_support::{always_queue, automation, write, CHECK_SCRIPT};
use crate::environment_support::{
    approve, publish_for, publish_runtime, published_record, register_set,
};

const QUEUE: &str = "jira-intake";
const AUTOMATION: &str = "jira-new";

/// A clock the test moves by hand.
#[derive(Debug)]
struct ManualClock(Mutex<DateTime<Utc>>);

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

/// A seeded catalogue with a `triage` workflow and the queue
/// [`QUEUE`], a manual clock, and a service.
struct Fixture {
    root: PathBuf,
    service: ProtocolService,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The owner of the installation the tests' service names.
fn installation_owner() -> OwnerRef {
    OwnerRef::new("installation-owner")
}

/// The `triage` workflow as the catalogue serves it.
fn triage_yaml() -> String {
    format!(
        "schema: v2\nname: triage\nversion: 1\ninputs:\n  - name: ticket\n    type: string\n    \
         required: true\n  - name: summary\n    type: string\n    required: false\n\
         states:\n  work:\n    action:\n      type: script\n      \
         command: \"true\"\n    choices:\n      success: {{ next: done }}\n  \
         done:\n    description: finished\nterminal_states:\n  done: completed\n"
    )
}

impl Fixture {
    /// [`QUEUE`] in an installation owned by [`installation_owner`].
    fn new() -> Self {
        Self::owned_by(Some(installation_owner()))
    }

    fn owned_by(owner: Option<OwnerRef>) -> Self {
        Self::seeded(owner, |root| {
            automation(root, AUTOMATION, CHECK_SCRIPT, &[]);
            always_queue(root, QUEUE, AUTOMATION, "{interval_secs: 300}");
        })
    }

    /// The `always` queue `team/intake` of the set `team`, served by the
    /// set's `ci-green`, with a `review` workflow in the set and locally.
    fn of_a_set() -> Self {
        Self::seeded(Some(installation_owner()), |root| {
            let review = crate::environment_support::workflow_yaml("review");
            write(root, "workflows/review.yaml", &review);
            // The set's copy is version 2, so a task shows which one it runs.
            write(
                root,
                "sets/team/workflows/review.yaml",
                &review.replace("version: 1", "version: 2"),
            );
            write(
                root,
                "sets/team/automations/ci-green/automation.yaml",
                "description: set automation\n",
            );
            write(
                root,
                "sets/team/automations/ci-green/check.sh",
                CHECK_SCRIPT,
            );
            write(
                root,
                "sets/team/queues/intake.yaml",
                "automations: [ci-green]\nmode: always\nschedule: {interval_secs: 300}\n",
            );
            register_set(root, "team");
        })
    }

    fn seeded(owner: Option<OwnerRef>, seed: impl FnOnce(&std::path::Path)) -> Self {
        let root =
            std::env::temp_dir().join(format!("narsor-obs-effects-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        write(&root, "workflows/triage.yaml", &triage_yaml());
        seed(&root);
        let resolver = crate::environment_support::seeded_resolver(&root);
        let clock = Arc::new(ManualClock(Mutex::new(
            Utc.with_ymd_and_hms(2026, 11, 13, 12, 0, 0).unwrap(),
        )));
        let service = ProtocolService::new(
            ControlPlane::with_clock(ServerStatePaths::new(&root), clock),
            resolver,
        )
        .with_installation_owner(Arc::new(move || owner.clone()));
        Self { root, service }
    }

    fn key() -> AutomationKey {
        AutomationKey::new(QUEUE, AUTOMATION).unwrap()
    }

    /// Flags the due runs and claims one.
    fn claim(&self) -> ClaimedObserverRun {
        self.service.observer_pass();
        self.service
            .claim_observer_run()
            .unwrap()
            .expect("a run is due")
    }

    fn create(
        &self,
        run: &ClaimedObserverRun,
        request: Value,
    ) -> Result<ObserverEffectResponse, ProtocolError> {
        let request: CreateTaskRequest = serde_json::from_value(request).unwrap();
        self.service.observer_create_task(&run.run_id, request)
    }

    fn finish(&self, run: &ClaimedObserverRun) {
        self.service
            .finish_observer_run(
                &run.run_id,
                RunReport {
                    outcome: RunOutcome::Exited { exit_code: 0 },
                    stdout: r#"{"state": {}}"#.into(),
                    stderr: String::new(),
                },
            )
            .unwrap();
    }

    fn record(&self) -> AutomationRecord {
        self.service
            .observers()
            .load(&Self::key())
            .unwrap()
            .expect("the pair's record")
    }

    fn tasks(&self) -> usize {
        self.service.control_plane().list_tasks().unwrap().len()
    }
}

/// The request `narsor-cli task create triage --ticket KEY --input …`
/// sends: no version, so the catalogue's.
fn issue(key: &str) -> Value {
    json!({"launch": {
        "workflow_id": "triage",
        "workflow_version": 0,
        "inputs": {"ticket": key, "summary": format!("summary of {key}")},
        "ticket": key,
    }})
}

fn conflict_code(error: &ProtocolError) -> &str {
    match error {
        ProtocolError::Conflict { code, .. } | ProtocolError::BadRequest { code, .. } => code,
        other => panic!("expected a coded refusal, got {other:?}"),
    }
}

#[test]
fn every_call_creates_a_new_task_with_a_random_id() {
    // D17: the server does not deduplicate; the script keeps track in its
    // state of what it already reported.
    let fx = Fixture::new();
    let run = fx.claim();

    let first = fx.create(&run, issue("ABC-123")).unwrap();
    let again = fx.create(&run, issue("ABC-123")).unwrap();

    assert_eq!(first.outcome, ObserverEffectOutcome::Created);
    assert_eq!(again.outcome, ObserverEffectOutcome::Created);
    let first_id = first.task_id.expect("a task id");
    let again_id = again.task_id.expect("a task id");
    assert_ne!(first_id, again_id);
    assert!(!first_id.starts_with(QUEUE), "{first_id}");
    assert!(first.message.contains(&first_id), "{}", first.message);
    assert_eq!(fx.tasks(), 2);
}

#[test]
fn a_queue_task_carries_its_provenance_and_belongs_to_the_installation_owner() {
    // R19, A4: the owner sees it in the task list.
    let fx = Fixture::new();
    let run = fx.claim();
    let response = fx.create(&run, issue("ABC-7")).unwrap();
    let task_id = TaskId::parse(response.task_id.unwrap()).unwrap();

    let record = fx.service.control_plane().task(&task_id).unwrap();
    assert_eq!(record.owner, installation_owner());
    let provenance = record.provenance.clone().expect("provenance");
    assert_eq!(provenance.observer_id, QUEUE);
    assert_eq!(provenance.observer_name, AUTOMATION);
    assert_eq!(provenance.run_id, run.run_id.to_string());
    assert_eq!(
        record.launch_spec.inputs,
        json!({"ticket": "ABC-7", "summary": "summary of ABC-7"})
    );
    assert_eq!(record.launch_spec.ticket.as_deref(), Some("ABC-7"));
    assert_eq!(
        record.launch_spec.workflow_version, 1,
        "the catalogue's version"
    );
    let events = fx
        .service
        .control_plane()
        .events_since(&task_id, 0)
        .unwrap();
    assert_eq!(
        events[0].kind,
        TaskEventKind::CreatedByObserver { provenance }
    );

    let listed = fx
        .service
        .list_tasks_where(&installation_owner(), None)
        .unwrap();
    assert!(listed
        .tasks
        .iter()
        .any(|task| task.task_id.to_string() == task_id.to_string()));
}

#[test]
fn an_installation_with_no_owner_yet_creates_no_task() {
    let fx = Fixture::owned_by(None);
    let run = fx.claim();

    let refused = fx.create(&run, issue("ABC-1")).unwrap_err();

    assert_eq!(conflict_code(&refused), "no_installation_owner");
    assert_eq!(fx.tasks(), 0);
}

#[test]
fn a_refused_request_creates_nothing_and_a_later_call_tries_again() {
    // The request names a workflow the catalogue does not have (yet).
    let fx = Fixture::new();
    let run = fx.claim();
    let mut unknown_workflow = issue("ABC-1");
    unknown_workflow["launch"]["workflow_id"] = json!("later");

    let unknown = fx.create(&run, unknown_workflow.clone()).unwrap_err();

    assert!(
        matches!(unknown, ProtocolError::BadRequest { .. }),
        "{unknown:?}"
    );
    assert_eq!(fx.tasks(), 0);
    std::fs::write(
        fx.root.join("workflows/later.yaml"),
        crate::environment_support::workflow_yaml("later"),
    )
    .unwrap();
    approve(&fx.root);
    let created = fx.create(&run, unknown_workflow).unwrap();
    assert_eq!(created.outcome, ObserverEffectOutcome::Created);
    assert_eq!(fx.tasks(), 1);
}

#[test]
fn a_run_that_ended_can_have_no_more_effects() {
    let fx = Fixture::new();
    let run = fx.claim();
    fx.finish(&run);

    let refused = fx.create(&run, issue("ABC-1")).unwrap_err();
    assert!(
        matches!(refused, ProtocolError::Unauthorized),
        "{refused:?}"
    );
    assert!(fx
        .service
        .authenticate_observer_run(run.token.expose())
        .is_none());
    assert_eq!(fx.tasks(), 0);
    let record = fx.record();
    assert_eq!(record.active_run, None);
    assert_eq!(record.last_run.unwrap().status, RunStatus::Succeeded);
}

#[test]
fn an_owner_key_with_the_observer_prefix_is_refused() {
    let fx = Fixture::new();
    let run = fx.claim();
    let task_id = fx.create(&run, issue("ABC-1")).unwrap().task_id.unwrap();

    let refused = fx
        .service
        .command(
            &installation_owner(),
            &task_id,
            OwnerCommandRequest {
                command: OwnerCommand::Pause,
                idempotency_key: "observer:jira-intake~jira-new~1:ABC-1".into(),
                expected_generation: None,
                force: false,
            },
        )
        .unwrap_err();
    match refused {
        ProtocolError::BadRequest { code, message } => {
            assert_eq!(code, "reserved_idempotency_key");
            assert!(message.contains("observer:"), "{message}");
        }
        other => panic!("expected a 400, got {other:?}"),
    }
}

#[test]
fn a_set_run_creates_its_task_from_the_sets_workflow_first_then_the_local_one() {
    // KTD12: a plain workflow name of a set automation's task resolves in
    // the run's set first.
    let fx = Fixture::of_a_set();
    let run = fx.claim();
    assert_eq!(run.run_id.to_string(), "team/intake~team/ci-green~1");
    let review = json!({"launch": {"workflow_id": "review", "workflow_version": 0}});
    let version_of = |response: ObserverEffectResponse| {
        let task_id = TaskId::parse(response.task_id.unwrap()).unwrap();
        let record = fx.service.control_plane().task(&task_id).unwrap();
        record.launch_spec.workflow_version
    };

    let from_set = fx.create(&run, review.clone()).unwrap();
    fs::remove_file(fx.root.join("sets/team/workflows/review.yaml")).unwrap();
    approve(&fx.root);
    let local = fx.create(&run, review).unwrap();
    fx.finish(&run);

    assert_eq!(version_of(from_set), 2, "the set's review");
    assert_eq!(version_of(local), 1, "the local review");
    let record = fx
        .service
        .observers()
        .load(&run.run_id.key)
        .unwrap()
        .unwrap();
    assert_eq!(record.last_run.unwrap().status, RunStatus::Succeeded);
}

#[test]
fn a_plain_name_finds_the_one_set_for_the_owner_but_never_another_set_for_a_set_run() {
    // KTD12: in the owner's request, a plain name that is not local is the
    // item of the one set that has it; in a set, no qualified name is
    // used and another set is never reached.
    let fx = Fixture::of_a_set();
    let yaml = crate::environment_support::workflow_yaml;
    write(&fx.root, "sets/ops/workflows/deploy.yaml", &yaml("deploy"));
    write(&fx.root, "sets/ops/workflows/lint.yaml", &yaml("lint"));
    write(&fx.root, "sets/team/workflows/lint.yaml", &yaml("lint"));
    register_set(&fx.root, "ops");
    approve(&fx.root);
    let request = |workflow: &str| -> CreateTaskRequest {
        serde_json::from_value(json!({"launch": {"workflow_id": workflow, "workflow_version": 1}}))
            .unwrap()
    };
    let refusal = |error: ProtocolError| match error {
        ProtocolError::BadRequest { message, .. } => message,
        other => panic!("expected a 400, got {other:?}"),
    };

    let owners = fx
        .service
        .create_task(&installation_owner(), request("deploy"))
        .unwrap();
    let ambiguous = fx
        .service
        .create_task(&installation_owner(), request("lint"))
        .unwrap_err();
    let run = fx.claim();
    let foreign = fx.create(
        &run,
        json!({"launch": {"workflow_id": "ops/deploy", "workflow_version": 0}}),
    );
    let not_in_set = fx.create(
        &run,
        json!({"launch": {"workflow_id": "deploy", "workflow_version": 0}}),
    );
    fx.finish(&run);

    assert_eq!(owners.workflow_id, "ops/deploy");
    assert_eq!(
        refusal(ambiguous),
        "workflow 'lint' is in more than one catalog set: ops/lint, team/lint; \
         use the qualified name"
    );
    let foreign = refusal(foreign.unwrap_err());
    assert!(foreign.contains("chosen by the instance"), "{foreign}");
    let not_in_set = refusal(not_in_set.unwrap_err());
    assert!(not_in_set.contains("'deploy'"), "{not_in_set}");
}

#[test]
fn a_local_automation_run_names_a_set_workflow_by_its_qualified_name() {
    // KTD12: the script of a local automation is local catalogue content.
    let fx = Fixture::seeded(Some(installation_owner()), |root| {
        automation(root, AUTOMATION, CHECK_SCRIPT, &[]);
        always_queue(root, QUEUE, AUTOMATION, "{interval_secs: 300}");
        write(
            root,
            "sets/ops/workflows/deploy.yaml",
            &crate::environment_support::workflow_yaml("deploy"),
        );
        register_set(root, "ops");
    });
    let run = fx.claim();
    let launch =
        |workflow: &str| json!({"launch": {"workflow_id": workflow, "workflow_version": 0}});

    let plain = fx.create(&run, launch("deploy")).unwrap_err();
    let qualified = fx.create(&run, launch("ops/deploy")).unwrap();
    fx.finish(&run);

    match plain {
        ProtocolError::BadRequest { message, .. } => {
            assert!(message.ends_with("qualified name: ops/deploy"), "{message}")
        }
        other => panic!("expected a 400, got {other:?}"),
    }
    assert_eq!(qualified.outcome, ObserverEffectOutcome::Created);
}

/// A run takes the runtime of its automation's set, a person the runtime of the workflow's set, and a set without a
/// runtime of its own, like the local catalogue, the owner's.
#[test]
fn a_task_records_the_runtime_of_the_set_its_creator_chose() {
    let fx = Fixture::of_a_set();
    automation(&fx.root, AUTOMATION, CHECK_SCRIPT, &[]);
    always_queue(&fx.root, QUEUE, AUTOMATION, "{interval_secs: 300}");
    let notes = crate::environment_support::workflow_yaml("notes");
    write(&fx.root, "sets/plain/workflows/notes.yaml", &notes);
    register_set(&fx.root, "plain");
    publish_for(&fx.root, RuntimeKind::Runner, &published_record());
    let team = RuntimeKey::of_set("team", RuntimeKind::Runner);
    publish_runtime(&fx.root, &team, &published_record());
    approve(&fx.root);
    let runs = [fx.claim(), fx.claim()];
    let run_of = |automation: &str| {
        let run = runs
            .iter()
            .find(|run| run.run_id.key.automation == automation);
        run.expect("a run of the automation")
    };
    let launch = |workflow: &str| {
        let version = if workflow == "team/review" { 2 } else { 1 };
        let inputs = json!({"ticket": "T-1"});
        json!({"launch": {"workflow_id": workflow, "workflow_version": version, "inputs": inputs}})
    };
    let runtime_of = |response: ObserverEffectResponse| {
        let task_id = TaskId::parse(response.task_id.unwrap()).unwrap();
        fx.service.control_plane().task(&task_id).unwrap().runtime
    };
    let by_person = |workflow: &str| {
        let request = serde_json::from_value(launch(workflow)).unwrap();
        let summary = fx
            .service
            .create_task(&installation_owner(), request)
            .unwrap();
        let task_id = TaskId::parse(summary.task_id).unwrap();
        fx.service.control_plane().task(&task_id).unwrap().runtime
    };

    let cases = [
        (
            "set run, local workflow",
            runtime_of(
                fx.create(run_of("team/ci-green"), launch("triage"))
                    .unwrap(),
            ),
        ),
        (
            "local run, set workflow",
            runtime_of(
                fx.create(run_of(AUTOMATION), launch("team/review"))
                    .unwrap(),
            ),
        ),
        ("person, set workflow", by_person("team/review")),
        ("person, local workflow", by_person("triage")),
        ("person, set without a runtime", by_person("plain/notes")),
    ];

    let team = Some("team".to_string());
    let expected = [team.clone(), None, team, None, None];
    for ((case, runtime), expected) in cases.into_iter().zip(expected) {
        assert_eq!(runtime, expected, "{case}");
    }
}
