//! The automations' schedule on the service, without a daemon: the pass,
//! the claim, the result and the queue views over a catalogue in a
//! temporary directory, driven by a manual clock.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::json;

use super::*;
use crate::automations::HookPhase;
use crate::controller_protocol::credentials::{ControllerIdentity, RunnerIdentity, RunnerRole};
use crate::controller_protocol::error::ProtocolError;
use crate::controller_protocol::service::test_launches::NoLaunches;
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::ObserverDecideRequest;
use crate::controller_protocol::{AutomationWorkerPolicy, SleepVerdict, WorkerPlacement};
use crate::domain::ExecutionStatus;
use crate::domain::{
    GitIdentity, ResolvedEnvironment, ResourceProfile, TaskId, TaskLaunchSpec, TaskRepository,
    TaskRepositorySource, TaskWorkspace,
};
use crate::observers::{
    queue_entry_id, AutomationKey, AutomationRecord, AutomationState, LastRun, ObserverMode,
    QueueEntry, RunFailure, RunId, RunStatus, SCRIPT_CONTRACT_VERSION,
};
use crate::orchestration::{
    Clock, ControlPlane, ExecutionCursor, GateAutomationPhase, NewTask, OwnerRef, PendingInputRef,
    RunnerSnapshot, GATE_HOOK_FREE_WORKER_LOSSES, GATE_HOOK_MAX_ATTEMPTS,
};
use crate::persistence::ServerStatePaths;
use narsor_protocol::controller::{
    AutomationWorkerReport, HeartbeatRequest, ImageCapability, ImageUser, ObserverClaimRequest,
    ObserverWorkerCredentialRequest, ReportedGate, RuntimeKey, RuntimeKind, TaskImageBase,
    TaskImageRecord, TaskImageReference, TASK_IMAGE_RECORD_VERSION,
};

/// A clock the test moves by hand.
#[derive(Debug)]
pub(in crate::controller_protocol::service) struct ManualClock(Mutex<DateTime<Utc>>);

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

const INTERVAL: u64 = 300;

/// A service over a temporary state root, a catalogue next to it and a
/// manual clock.
pub(in crate::controller_protocol::service) struct Fixture {
    pub(in crate::controller_protocol::service) root: PathBuf,
    pub(in crate::controller_protocol::service) clock: Arc<ManualClock>,
    pub(in crate::controller_protocol::service) service: ProtocolService,
    launches: NoLaunches,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    pub(in crate::controller_protocol::service) fn new() -> Self {
        Self::with_config(crate::controller_protocol::ProtocolConfig::default())
    }

    /// A fixture whose service runs with `config`.
    pub(in crate::controller_protocol::service) fn with_config(
        config: crate::controller_protocol::ProtocolConfig,
    ) -> Self {
        let root = std::env::temp_dir().join(format!("narsor-schedule-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let clock = Arc::new(ManualClock(Mutex::new(
            Utc.with_ymd_and_hms(2026, 11, 13, 12, 0, 0).unwrap(),
        )));
        let control =
            ControlPlane::with_clock(ServerStatePaths::new(root.join("state")), clock.clone());
        let launches = NoLaunches::over(root.join("catalog"));
        let service = ProtocolService::with_config(control, Arc::new(launches.clone()), config);
        Self {
            root,
            clock,
            launches,
            service,
        }
    }

    pub(in crate::controller_protocol::service) fn now(&self) -> DateTime<Utc> {
        self.clock.now()
    }

    pub(in crate::controller_protocol::service) fn advance(&self, secs: i64) {
        *self.clock.0.lock().unwrap() += Duration::seconds(secs);
    }

    fn enrolled_controller(&self) -> ControllerIdentity {
        let (_, code) = self
            .service
            .credentials
            .create_enrollment(None, Duration::minutes(10))
            .unwrap();
        let request = crate::auth::pop::signed_enrollment_request(
            code.expose(),
            &crate::auth::pop::ControllerKey::generate(),
        );
        let record = self
            .service
            .credentials
            .redeem_enrollment(
                &request.enrollment_code,
                &request.public_key,
                &request.proof,
            )
            .unwrap()
            .unwrap();
        ControllerIdentity {
            controller_id: record.controller_id,
        }
    }

    /// An enrolled controller that runs the automation worker, with
    /// `runtime-automation` published.
    fn worker_controller(&self) -> ControllerIdentity {
        self.publish_runtime(RuntimeKind::Automation, json!([]));
        let controller = self.enrolled_controller();
        self.service
            .heartbeat(
                &controller,
                reporting(Some(AutomationWorkerReport::default())),
            )
            .unwrap();
        controller
    }

    /// Approves an image of the runtime `key` with `components`; returns
    /// it.
    fn publish_runtime(
        &self,
        key: impl Into<RuntimeKey>,
        components: serde_json::Value,
    ) -> TaskImageReference {
        let digest = format!("sha256:{}", "a".repeat(64));
        let image = TaskImageReference::Registry {
            reference: format!("registry.test/task@{digest}"),
        };
        self.launches.set_image(
            key,
            TaskImageRecord {
                version: TASK_IMAGE_RECORD_VERSION,
                image: image.clone(),
                user: ImageUser {
                    uid: 1000,
                    gid: 1000,
                },
                base: TaskImageBase {
                    reference: "debian:trixie-slim".into(),
                    digest: None,
                },
                tools: Default::default(),
                secrets: Vec::new(),
                components: serde_json::from_value(components).unwrap(),
                definition_hash: "b".repeat(64),
            },
        );
        image
    }

    fn catalog(&self) -> PathBuf {
        self.root.join("catalog")
    }

    pub(in crate::controller_protocol::service) fn write(&self, relative: &str, text: &str) {
        let path = self.catalog().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// The automation `name` with a `check` script and one secret.
    pub(in crate::controller_protocol::service) fn automation(&self, name: &str) {
        self.write(
            &format!("automations/{name}/automation.yaml"),
            "description: test\nsecrets:\n  - {name: jira-token, env: JIRA_TOKEN}\n",
        );
        self.write(
            &format!("automations/{name}/check.sh"),
            "echo '{\"state\": {}}'\n",
        );
    }

    /// Queue `queue` served by `automation`, every 300 s.
    pub(in crate::controller_protocol::service) fn queue(
        &self,
        queue: &str,
        automation: &str,
        mode: ObserverMode,
    ) {
        self.automation(automation);
        self.write(
            &format!("queues/{queue}.yaml"),
            &format!(
                "automations: [{automation}]\nmode: {mode}\nschedule: {{interval_secs: {INTERVAL}}}\n\
                 condition: {{project: ABC}}\n"
            ),
        );
    }

    pub(in crate::controller_protocol::service) fn record(
        &self,
        key: &AutomationKey,
    ) -> AutomationRecord {
        self.service
            .observers()
            .load(key)
            .unwrap()
            .expect("the pair has a record")
    }

    pub(in crate::controller_protocol::service) fn claim(&self) -> Option<ClaimedObserverRun> {
        self.service.claim_observer_run().unwrap()
    }

    pub(in crate::controller_protocol::service) fn finish(
        &self,
        claimed: &ClaimedObserverRun,
        report: RunReport,
    ) -> LastRun {
        self.service
            .finish_observer_run(&claimed.run_id, report)
            .unwrap()
    }

    /// The kept execution errors of a pair, newest first.
    pub(in crate::controller_protocol::service) fn failures(
        &self,
        key: &AutomationKey,
    ) -> Vec<RunFailure> {
        self.service.observers().list_failures(key).unwrap()
    }

    /// A queued task an entry can point at, waiting at the gate
    /// `review_work` on `mr-review` when it waits.
    pub(in crate::controller_protocol::service) fn task(&self, id: &str) -> TaskId {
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
        let definition = crate::workflow::load_from_str(REVIEW_WORKFLOW).unwrap();
        let spec = TaskLaunchSpec::new(
            definition.id.clone(),
            definition.version,
            json!({}),
            workspace,
            ResolvedEnvironment::harness_only("claude-code"),
            ResourceProfile::new(1000, 2048),
        )
        .with_definition(&definition)
        .unwrap();
        let task_id = TaskId::parse(id).unwrap();
        self.service
            .control_plane()
            .create_task(NewTask::new(task_id.clone(), owner(), spec))
            .unwrap();
        task_id
    }

    /// Makes `task_id` wait at the gate `review_work` in episode `episode`:
    /// the runner's snapshot adds the entry on `mr-review`.
    pub(in crate::controller_protocol::service) fn entry(
        &self,
        task_id: &TaskId,
        episode: &str,
    ) -> QueueEntry {
        self.report_gate(task_id, Some((episode, review_gate(task_id))));
        self.service
            .observers()
            .queue_entry(&queue_entry_id(task_id, episode))
            .unwrap()
            .expect("the snapshot added the entry")
    }

    /// The task's runner reports a snapshot through the runner channel:
    /// waiting at `gate` in its episode, or (`None`) past every gate.
    pub(in crate::controller_protocol::service) fn report_gate(
        &self,
        task_id: &TaskId,
        gate: Option<(&str, ReportedGate)>,
    ) {
        let identity = RunnerIdentity {
            role: RunnerRole::Worker,
            task_id: task_id.clone(),
            launch_generation: 1,
            incarnation: "pod-1".into(),
        };
        self.service
            .credentials
            .issue_runner_session(
                RunnerRole::Worker,
                task_id,
                "pod-1",
                1,
                0,
                Duration::hours(1),
            )
            .unwrap();
        let sequence = self
            .service
            .control_plane()
            .task(task_id)
            .unwrap()
            .runner
            .map_or(1, |runner| runner.snapshot.snapshot_sequence + 1);
        let (pending_input, gate_watch) = match gate {
            Some((episode, watch)) => (Some(pending_input(episode)), Some(watch)),
            None => (None, None),
        };
        let snapshot = RunnerSnapshot {
            snapshot_sequence: sequence,
            execution_status: if pending_input.is_some() {
                ExecutionStatus::InputNeeded
            } else {
                ExecutionStatus::Running
            },
            execution_cursor: ExecutionCursor {
                execution_id: Some("exec-1".into()),
                ..Default::default()
            },
            event_cursor: sequence,
            pending_input,
            gate_watch,
            conversation: Default::default(),
            timeline: None,
            safe_point: false,
            problem: None,
            attention: Vec::new(),
            conductor_available: false,
            agent_session_resumable: false,
            conductor_unavailable_reason: None,
            default_harness_unavailable: None,
            workspaces: Vec::new(),
            generated_title: None,
            usage_wait: None,
            observed_at: self.now(),
        };
        let response = self
            .service
            .runner_snapshot(&identity, snapshot.to_request().unwrap())
            .unwrap();
        assert!(response.applied);
    }
}

/// The workflow of [`Fixture::task`]: the gate `review_work` on the queue
/// `mr-review`.
const REVIEW_WORKFLOW: &str = r#"
schema: v2
name: review
version: 1
states:
  review_work:
    action:
      type: decision
      by: human
      message: Review the merge request
      watch:
        queue: mr-review
        params: { mr_url: "https://x" }
    choices:
      check_feedback:
        description: Read the feedback
        next: done
  done:
    description: Finished.
terminal_states:
  done: completed
"#;

/// The gate `review_work` of `task_id`, as its runner reports it.
fn review_gate(task_id: &TaskId) -> ReportedGate {
    ReportedGate {
        step: "review_work".into(),
        params: [("mr_url".to_string(), format!("https://x/{task_id}"))].into(),
    }
}

/// The pending input request of a gate in `episode`.
fn pending_input(episode: &str) -> PendingInputRef {
    let form = serde_json::from_value(json!({
        "execution_id": "exec-1",
        "state_id": "review_work",
        "action_execution_id": "act-1",
        "instruction": "Review the merge request",
        "fields": [],
        "outputs": [],
        "episode": episode,
        "requested_at": "2026-11-17T12:00:00Z",
    }))
    .unwrap();
    PendingInputRef {
        id: episode.to_string(),
        attempt_id: None,
        form,
    }
}

pub(in crate::controller_protocol::service) fn owner() -> OwnerRef {
    OwnerRef::new("owner")
}

fn key(queue: &str, automation: &str) -> AutomationKey {
    AutomationKey::new(queue, automation).unwrap()
}

fn exited(code: i32, stdout: &str) -> RunReport {
    RunReport {
        outcome: RunOutcome::Exited { exit_code: code },
        stdout: stdout.to_string(),
        stderr: String::new(),
    }
}

#[test]
fn the_backoff_doubles_the_interval_up_to_an_hour_and_never_below_it() {
    assert_eq!(retry_delay_secs(300, 0), 300);
    assert_eq!(retry_delay_secs(300, 1), 600);
    assert_eq!(retry_delay_secs(300, 3), 2400);
    assert_eq!(retry_delay_secs(300, 4), 3600);
    assert_eq!(retry_delay_secs(300, 200), 3600);
    assert_eq!(retry_delay_secs(7200, 3), 7200);
}

#[test]
fn the_first_pass_creates_the_pairs_record_and_the_next_reuses_it() {
    // U2: the record is created on first need, keyed by (queue, automation).
    let fx = Fixture::new();
    fx.queue("mr-review", "gitlab-mr-label", ObserverMode::OnEpisodes);
    let pair = key("mr-review", "gitlab-mr-label");

    let first = fx.service.observer_pass();
    assert_eq!(first.created, vec![pair.clone()]);
    assert_eq!(first.skipped, vec![pair.clone()], "no entry, no run (R30)");
    let created = fx.record(&pair);
    assert_eq!(
        created.next_run_at,
        Some(fx.now() + Duration::seconds(INTERVAL as i64))
    );
    assert!(fx
        .service
        .observers()
        .paths()
        .automation_state_file("mr-review", "gitlab-mr-label")
        .is_file());

    fx.advance(INTERVAL as i64);
    let second = fx.service.observer_pass();
    assert!(second.created.is_empty());
    assert_eq!(second.skipped, vec![pair.clone()]);
    let reused = fx.record(&pair);
    assert_eq!(reused.created_at, created.created_at);
    assert!(reused.revision > created.revision);
}

#[test]
fn a_pair_that_left_the_catalogue_loses_its_record_once_no_run_is_active() {
    let fx = Fixture::new();
    fx.queue("jira-intake", "jira-new", ObserverMode::Always);
    let pair = key("jira-intake", "jira-new");
    fx.service.observer_pass();
    let run = fx.claim().expect("a due run");

    std::fs::remove_file(fx.catalog().join("queues/jira-intake.yaml")).unwrap();
    let kept = fx.service.observer_pass();
    assert!(
        kept.removed.is_empty(),
        "a run in progress keeps the record"
    );
    assert!(
        fx.claim().is_none(),
        "no claim for a pair out of the catalogue"
    );
    // Its result still comes.
    fx.finish(&run, exited(0, r#"{"state": {}}"#));

    let removed = fx.service.observer_pass();
    assert_eq!(removed.removed, vec![pair.clone()]);
    assert_eq!(fx.service.observers().load(&pair).unwrap(), None);
    assert!(!fx
        .service
        .observers()
        .paths()
        .automation_state_dir("jira-intake", "jira-new")
        .exists());
}

/// A controller's heartbeat: `worker` is what it says of the automation
/// worker, `None` when it cannot run it.
fn reporting(worker: Option<AutomationWorkerReport>) -> HeartbeatRequest {
    HeartbeatRequest {
        image_capability: Some(ImageCapability::Registry {
            user: ImageUser {
                uid: 1000,
                gid: 1000,
            },
        }),
        automation_worker: worker,
        ..HeartbeatRequest::default()
    }
}

fn worker_policy(placement: Option<WorkerPlacement>) -> AutomationWorkerPolicy {
    AutomationWorkerPolicy {
        placement,
        ..AutomationWorkerPolicy::default()
    }
}

/// Covers AE5 and AE6: the runner's image is neither used for scripts nor
/// does a new one touch their worker.
#[test]
fn scripts_wait_for_their_own_runtime_whatever_is_published_for_the_runner() {
    let fx = Fixture::new();
    fx.queue("jira-intake", "jira-new", ObserverMode::Always);
    let pair = key("jira-intake", "jira-new");
    let controller = fx.enrolled_controller();
    let report = reporting(Some(AutomationWorkerReport::default()));
    fx.publish_runtime(RuntimeKind::Runner, json!([]));
    let answer = fx.service.heartbeat(&controller, report.clone()).unwrap();
    assert_eq!(answer.automation_worker, None, "no image, no worker");

    fx.service.observer_pass();
    assert!(fx.service.observers().load(&pair).unwrap().is_none());
    assert!(fx.claim().is_none());
    let shown = queue_problem(&fx).expect("a reason");
    assert!(
        shown.contains("runtime-automation") && shown.contains("narsor-cli catalog approve"),
        "{shown}"
    );

    let published = fx.publish_runtime(RuntimeKind::Automation, json!([]));
    assert_eq!(fx.service.observer_pass().due, vec![pair]);
    assert!(fx.claim().is_some(), "publishing releases the run");
    let answer = fx.service.heartbeat(&controller, report).unwrap();
    assert_eq!(
        answer.automation_worker.map(|worker| worker.image),
        Some(published)
    );
}

fn queue_problem(fx: &Fixture) -> Option<String> {
    fx.service.observer_queues_of(&owner()).unwrap().queues[0]
        .problem
        .clone()
}

/// `glab` with a secret, as a published component.
fn glab() -> serde_json::Value {
    json!([{
        "name": "glab",
        "script_hash": format!("sha256:{}", "c".repeat(64)),
        "secrets": [{ "name": "gitlab-token", "env": "GITLAB_TOKEN" }],
    }])
}

/// Covers AE4: whatever the worker lacks, the run waits without a failure
/// and starts once the worker has it. The controller is a Kubernetes one.
#[test]
fn a_run_waits_for_what_the_worker_lacks_and_starts_once_it_has_it() {
    let missing = ObserverClaimRequest {
        missing_secrets: vec!["gitlab-token".into()],
        problem: None,
    };
    let broken = ObserverClaimRequest {
        missing_secrets: Vec::new(),
        problem: Some(format!("no \u{1b}[31m~/.config{}", "x".repeat(5000))),
    };
    let many = ObserverClaimRequest {
        missing_secrets: std::iter::once("\u{1b}[31mred".to_string())
            .chain((1..=30).map(|index| format!("secret-{index}")))
            .collect(),
        problem: None,
    };
    let cases = [
        (
            "a missing value",
            Some(missing),
            vec!["narsor-cli secret set gitlab-token --runtime automation"],
            700,
        ),
        ("HOME", Some(broken), vec!["~/.config"], 1700),
        ("an older worker", None, vec!["older"], 700),
        (
            "too many names, one of them unsafe",
            Some(many),
            vec!["(unreadable name)", "11 more secrets have no value"],
            3000,
        ),
    ];
    for (case, lacking, expected, longest) in cases {
        let fx = Fixture::new();
        fx.queue("jira-intake", "jira-new", ObserverMode::Always);
        let pair = key("jira-intake", "jira-new");
        fx.publish_runtime(RuntimeKind::Automation, glab());
        let controller = fx.enrolled_controller();
        let answer = fx
            .service
            .heartbeat(
                &controller,
                reporting(Some(AutomationWorkerReport::default())),
            )
            .unwrap();
        let wanted = answer.automation_worker.expect("a worker");
        assert_eq!(wanted.components[0].secrets[0].name, "gitlab-token");
        let worker = worker_credential(&fx, &controller, "worker-1").unwrap();
        fx.service.observer_pass();

        for _ in 0..7 {
            let claimed = fx.service.claim_observer_run_as(&worker, lacking.as_ref());
            assert!(claimed.unwrap().is_none(), "{case}");
            fx.service.observer_pass();
            fx.advance(INTERVAL as i64);
        }
        let shown = queue_problem(&fx).expect(case);
        for expected in expected {
            assert!(shown.contains(expected), "{case}: {shown}");
        }
        // The controller runs on Kubernetes, and the owner still uses the CLI.
        assert!(
            !shown.contains("narsor-observer-secrets"),
            "{case}: {shown}"
        );
        assert!(
            !shown.contains('\u{1b}') && shown.len() < longest,
            "{case}: {shown}"
        );
        assert_eq!(
            fx.service.sleep_verdict(true),
            SleepVerdict::Idle { until: None },
            "{case}"
        );
        let record = fx.record(&pair);
        assert_eq!(record.consecutive_failures, 0, "{case}");
        assert_eq!(record.state, AutomationState::Active, "{case}");

        let ready = ObserverClaimRequest::default();
        let claim = || {
            fx.service
                .claim_observer_run_as(&worker, Some(&ready))
                .unwrap()
        };
        let first = claim();
        fx.service.observer_pass();
        assert!(first.or_else(claim).is_some(), "{case}: the run starts");
        assert_eq!(queue_problem(&fx), None, "{case}");
    }
}

/// What a worker said ends with it, and a worker older than the claim's
/// body runs scripts that need nothing of the runtime.
#[test]
fn only_the_current_worker_and_what_the_runtime_declares_can_hold_the_scripts() {
    let fx = Fixture::new();
    fx.queue("jira-intake", "jira-new", ObserverMode::Always);
    let controller = fx.worker_controller();
    let first = worker_credential(&fx, &controller, "worker-1").unwrap();
    let lacking = ObserverClaimRequest {
        missing_secrets: vec!["gitlab-token".into()],
        problem: None,
    };
    let held = fx.service.claim_observer_run_as(&first, Some(&lacking));
    assert!(held.unwrap().is_none());
    assert!(queue_problem(&fx).is_some());

    let second = worker_credential(&fx, &controller, "worker-2").unwrap();
    assert_eq!(queue_problem(&fx), None);
    fx.service.observer_pass();
    let claimed = fx.service.claim_observer_run_as(&second, None);
    assert!(claimed.unwrap().is_some());
}

#[test]
fn the_worker_runs_where_the_controller_and_the_setting_put_it() {
    struct Case {
        name: &'static str,
        placement: Option<WorkerPlacement>,
        capable: bool,
        server_child: bool,
        controller_worker: bool,
        problem: Option<&'static str>,
    }
    let cases = [
        Case {
            name: "a controller that cannot run it (an older one too)",
            placement: None,
            capable: false,
            server_child: true,
            controller_worker: false,
            problem: None,
        },
        Case {
            name: "a controller that can",
            placement: None,
            capable: true,
            server_child: false,
            controller_worker: true,
            problem: None,
        },
        Case {
            name: "the server by the setting",
            placement: Some(WorkerPlacement::Server),
            capable: true,
            server_child: true,
            controller_worker: false,
            problem: None,
        },
        Case {
            name: "the task image by the setting, without a controller for it",
            placement: Some(WorkerPlacement::TaskImage),
            capable: false,
            server_child: false,
            controller_worker: false,
            problem: Some("server.observer.placement"),
        },
    ];
    for case in cases {
        let mut fx = Fixture::new();
        fx.service.automation_worker = worker_policy(case.placement);
        fx.queue("jira-intake", "jira-new", ObserverMode::Always);
        fx.publish_runtime(RuntimeKind::Automation, json!([]));
        let controller = fx.enrolled_controller();
        let report = reporting(case.capable.then(AutomationWorkerReport::default));

        let answer = fx.service.heartbeat(&controller, report).unwrap();
        fx.service.observer_pass();

        let name = case.name;
        assert_eq!(
            fx.service.server_runs_automation_worker().unwrap(),
            case.server_child,
            "{name}"
        );
        assert_eq!(
            answer.automation_worker.is_some(),
            case.controller_worker,
            "{name}"
        );
        let credential = worker_credential(&fx, &controller, "worker-1");
        assert_eq!(credential.is_ok(), case.controller_worker, "{name}");
        let shown = fx.service.observer_queues_of(&owner()).unwrap().queues[0]
            .problem
            .clone();
        assert_eq!(shown.is_some(), case.problem.is_some(), "{name}: {shown:?}");
        if let (Some(shown), Some(expected)) = (&shown, case.problem) {
            assert!(shown.contains(expected), "{name}: {shown}");
        }
        assert_eq!(fx.claim().is_none(), case.problem.is_some(), "{name}");
    }
}

#[test]
fn the_reason_a_controllers_worker_does_not_run_is_shown_on_its_queues() {
    let fx = Fixture::new();
    fx.queue("jira-intake", "jira-new", ObserverMode::Always);
    fx.publish_runtime(RuntimeKind::Automation, json!([]));
    let controller = fx.enrolled_controller();

    fx.service
        .heartbeat(
            &controller,
            reporting(Some(AutomationWorkerReport {
                problem: Some(format!("needs\u{1b}[31m glibc{}", "x".repeat(2000))),
            })),
        )
        .unwrap();

    let shown = fx.service.observer_queues_of(&owner()).unwrap().queues[0]
        .problem
        .clone()
        .expect("a problem");
    assert!(shown.contains("glibc"), "{shown}");
    assert!(!shown.contains('\u{1b}') && shown.len() < 1700, "{shown}");
    assert_eq!(fx.service.observer_pass().due.len(), 1, "runs still wait");
}

/// What a controller says its worker was created from when it follows the
/// active version.
fn active_definition(fx: &Fixture) -> Option<String> {
    let catalogue = fx.service.catalogue();
    let definition = catalogue
        .automation_worker_definition(&RuntimeKind::Automation.into())
        .unwrap();
    definition.map(str::to_string)
}

fn worker_credential(
    fx: &Fixture,
    controller: &ControllerIdentity,
    incarnation: &str,
) -> Result<String, ProtocolError> {
    fx.service
        .issue_controller_observer_worker_credential(
            controller,
            ObserverWorkerCredentialRequest {
                incarnation: incarnation.into(),
                definition: active_definition(fx),
                set: None,
            },
        )
        .map(|issued| issued.credential)
}

#[test]
fn a_replaced_worker_never_gets_the_run_its_successor_waits_for() {
    let fx = Fixture::new();
    fx.queue("jira-intake", "jira-new", ObserverMode::Always);
    let controller = fx.worker_controller();
    let old = worker_credential(&fx, &controller, "worker-1").unwrap();
    let new = worker_credential(&fx, &controller, "worker-2").unwrap();
    fx.service.observer_pass();

    // A claim the old worker still holds open looks again at every wake.
    assert!(matches!(
        fx.service.claim_observer_run_as(&old, None),
        Err(ProtocolError::Unauthorized)
    ));
    assert!(fx
        .service
        .claim_observer_run_as(&new, None)
        .unwrap()
        .is_some());
}

#[test]
fn a_revoked_controller_loses_its_identity_and_worker_whatever_the_workers_state() {
    let fx = Fixture::new();
    let controller = fx.worker_controller();
    let credential = worker_credential(&fx, &controller, "worker-1").unwrap();
    let session = fx
        .service
        .control
        .store()
        .paths()
        .observer_worker_session_file();
    std::fs::write(&session, "not json").unwrap();

    let revoked = fx
        .service
        .revoke_controller(&controller.controller_id)
        .unwrap();

    assert!(revoked.revoked_at.is_some());
    assert!(!session.exists());
    assert!(fx
        .service
        .authenticate_observer_worker(&credential)
        .is_none());
    assert!(worker_credential(&fx, &controller, "worker-2").is_err());
}

#[test]
fn the_server_and_a_controller_never_run_a_worker_at_the_same_time() {
    let fx = Fixture::new();
    let controller = fx.enrolled_controller();
    fx.queue("mr-review", "gitlab-mr-label", ObserverMode::OnEpisodes);
    fx.publish_runtime(RuntimeKind::Automation, json!([]));
    let capable = reporting(Some(AutomationWorkerReport::default()));
    assert!(fx.service.issue_observer_worker_key().is_some());

    // The controller takes over: only once the server's process is gone.
    let answer = fx.service.heartbeat(&controller, capable.clone()).unwrap();
    assert!(!fx.service.server_runs_automation_worker().unwrap());
    assert_eq!(answer.automation_worker, None);
    assert!(worker_credential(&fx, &controller, "worker-1").is_err());
    fx.service.retire_observer_worker_key();
    let answer = fx.service.heartbeat(&controller, capable).unwrap();
    assert!(answer.automation_worker.is_some());
    worker_credential(&fx, &controller, "worker-1").unwrap();

    // The server takes over: once the controller gave the credential back...
    fx.service.heartbeat(&controller, reporting(None)).unwrap();
    assert!(fx.service.issue_observer_worker_key().is_none());
    fx.service
        .revoke_controller_observer_worker_credential(
            &controller,
            ObserverWorkerCredentialRequest {
                incarnation: "worker-1".into(),
                definition: None,
                set: None,
            },
        )
        .unwrap();
    assert!(fx.service.issue_observer_worker_key().is_some());
}

#[test]
fn a_worker_nobody_confirms_gone_delays_the_servers_own_only_for_a_scripts_time() {
    let fx = Fixture::new();
    let controller = fx.worker_controller();
    worker_credential(&fx, &controller, "worker-1").unwrap();
    fx.service.heartbeat(&controller, reporting(None)).unwrap();

    assert!(!fx.service.server_runs_automation_worker().unwrap());
    fx.advance(5 * 60);
    assert!(!fx.service.server_runs_automation_worker().unwrap());
    fx.advance(60);

    assert!(fx.service.issue_observer_worker_key().is_some());
    assert!(fx.service.server_runs_automation_worker().unwrap());
}

#[test]
fn an_instance_whose_scripts_wait_for_an_image_may_sleep() {
    let fx = Fixture::new();
    fx.queue("jira-intake", "jira-new", ObserverMode::Always);
    let controller = fx.enrolled_controller();
    fx.service
        .heartbeat(
            &controller,
            reporting(Some(AutomationWorkerReport::default())),
        )
        .unwrap();
    fx.service.observer_pass();
    assert_eq!(
        fx.service.sleep_verdict(true),
        SleepVerdict::Idle { until: None }
    );

    fx.publish_runtime(RuntimeKind::Automation, json!([]));
    assert_ne!(
        fx.service.sleep_verdict(true),
        SleepVerdict::Idle { until: None }
    );
}

#[test]
fn an_always_run_is_claimed_once_with_contract_three_and_the_declared_secrets() {
    let fx = Fixture::new();
    fx.queue("jira-intake", "jira-new", ObserverMode::Always);
    let pair = key("jira-intake", "jira-new");

    assert_eq!(fx.service.observer_pass().due, vec![pair.clone()]);
    let first = fx.claim().expect("a due run");
    assert_eq!(first.run_id, RunId::new(pair.clone(), 1));
    assert_eq!(first.phase, HookPhase::Check);
    assert_eq!(first.input.contract_version, SCRIPT_CONTRACT_VERSION);
    assert_eq!(SCRIPT_CONTRACT_VERSION, 3);
    assert_eq!(first.input.phase, HookPhase::Check);
    assert_eq!(first.input.queue, "jira-intake");
    assert_eq!(first.input.automation, "jira-new");
    assert!(first.input.first_run);
    assert_eq!(first.input.condition, json!({"project": "ABC"}));
    assert_eq!(first.script, "echo '{\"state\": {}}'\n");
    assert_eq!(first.secrets.len(), 1);
    assert_eq!(first.secrets[0].name, "jira-token");
    assert!(first.token.expose().starts_with("nso."));
    // One run at a time per pair.
    assert!(fx.claim().is_none());
    let active = fx.record(&pair).active_run.expect("the run in progress");
    assert_eq!(active.script_digest, first.script_digest);
    assert_eq!(active.token_digest, first.token.digest());
    let stored = std::fs::read_to_string(
        fx.service
            .observers()
            .paths()
            .automation_state_file("jira-intake", "jira-new"),
    )
    .unwrap();
    assert!(!stored.contains(first.token.expose()));

    fx.finish(&first, exited(0, r#"{"state": {"cursor": 5}}"#));
    let record = fx.record(&pair);
    assert_eq!(record.script_state, Some(json!({"cursor": 5})));
    assert!(record.first_run_done);
}

#[test]
fn replacing_a_worker_loses_check_without_counting_a_failure_and_retries_at_the_next_tick() {
    let fx = Fixture::new();
    fx.queue("jira-intake", "jira-new", ObserverMode::Always);
    let pair = key("jira-intake", "jira-new");
    let controller = fx.worker_controller();
    let first = fx
        .service
        .issue_controller_observer_worker_credential(
            &controller,
            ObserverWorkerCredentialRequest {
                incarnation: "worker-1".into(),
                definition: None,
                set: None,
            },
        )
        .unwrap();
    fx.service.observer_pass();
    let run = fx.claim().expect("the worker claimed a due check");

    let second = fx
        .service
        .issue_controller_observer_worker_credential(
            &controller,
            ObserverWorkerCredentialRequest {
                incarnation: "worker-2".into(),
                definition: None,
                set: None,
            },
        )
        .unwrap();

    let record = fx.record(&pair);
    assert_eq!(record.consecutive_failures, 0);
    assert!(record.active_run.is_none());
    assert_eq!(record.last_run.unwrap().status, RunStatus::Lost);
    assert_eq!(
        fx.failures(&pair)[0].error,
        "lost by the worker: its incarnation was replaced"
    );
    assert!(fx
        .service
        .authenticate_observer_worker(&first.credential)
        .is_none());
    assert!(fx
        .service
        .authenticate_observer_worker(&second.credential)
        .is_some());
    fx.service
        .revoke_controller_observer_worker_credential(
            &controller,
            ObserverWorkerCredentialRequest {
                incarnation: "worker-1".into(),
                definition: None,
                set: None,
            },
        )
        .unwrap();
    assert!(fx
        .service
        .authenticate_observer_worker(&second.credential)
        .is_some());
    assert!(fx
        .service
        .finish_observer_run(&run.run_id, exited(0, r#"{"state": {}}"#))
        .is_err());

    fx.advance(INTERVAL as i64);
    fx.service.observer_pass();
    assert!(fx.claim().is_some(), "the lost check is eligible next tick");
    fx.service
        .revoke_controller(&controller.controller_id)
        .unwrap();
    assert!(fx
        .service
        .authenticate_observer_worker(&second.credential)
        .is_none());
}

#[test]
fn a_replaced_worker_hook_retries_without_consuming_an_attempt() {
    let fx = Fixture::new();
    fx.queue("mr-review", "gitlab-mr-label", ObserverMode::OnEpisodes);
    fx.write("automations/gitlab-mr-label/in.sh", "true\n");
    let task = fx.task("task-worker-replaced-hook");
    fx.entry(&task, "input-1");
    fx.service.observer_pass();
    let first = fx.claim().expect("the entry hook is due");
    assert_eq!(first.phase, HookPhase::In);

    let controller = fx.worker_controller();
    let credential = fx
        .service
        .issue_controller_observer_worker_credential(
            &controller,
            ObserverWorkerCredentialRequest {
                incarnation: "worker-hook-replacement".into(),
                definition: None,
                set: None,
            },
        )
        .unwrap();

    assert!(fx.claim().is_some_and(|retry| retry.phase == HookPhase::In));
    assert!(fx
        .service
        .authenticate_observer_worker(&credential.credential)
        .is_some());
}

#[test]
fn a_hook_that_keeps_losing_its_worker_fails_after_its_free_losses_and_attempts() {
    let fx = Fixture::new();
    fx.queue("mr-review", "gitlab-mr-label", ObserverMode::OnEpisodes);
    fx.write("automations/gitlab-mr-label/in.sh", "true\n");
    let task = fx.task("task-hook-ends-its-worker");
    fx.entry(&task, "input-1");
    fx.service.observer_pass();
    let controller = fx.worker_controller();
    let limit = GATE_HOOK_FREE_WORKER_LOSSES + GATE_HOOK_MAX_ATTEMPTS;

    let mut runs = 0;
    while runs <= limit && fx.claim().is_some_and(|run| run.phase == HookPhase::In) {
        runs += 1;
        worker_credential(&fx, &controller, &format!("worker-{runs}")).unwrap();
        fx.advance(60);
    }

    assert_eq!(runs, limit);
    let record = fx.service.control.task(&task).unwrap();
    let gate = record.watched_gate.unwrap().automation.unwrap();
    assert_eq!(gate.phase, GateAutomationPhase::EntryFailed);
}

#[test]
fn a_changed_script_runs_at_the_next_tick_with_its_new_digest() {
    // R2: no cache; the run records the digest of the text it got.
    let fx = Fixture::new();
    fx.queue("jira-intake", "jira-new", ObserverMode::Always);
    fx.service.observer_pass();
    let first = fx.claim().unwrap();
    fx.finish(&first, exited(0, r#"{"state": {}}"#));

    fx.write(
        "automations/jira-new/check.sh",
        "echo '{\"state\": {\"v\": 2}}'\n",
    );
    fx.advance(INTERVAL as i64);
    fx.service.observer_pass();
    let second = fx.claim().unwrap();

    assert_eq!(second.script, "echo '{\"state\": {\"v\": 2}}'\n");
    assert_ne!(second.script_digest, first.script_digest);
    assert!(second.script_digest.starts_with("sha256:"));
}

#[test]
fn a_script_unreadable_at_the_claim_is_a_failed_run_with_a_clear_error() {
    let fx = Fixture::new();
    fx.queue("jira-intake", "jira-new", ObserverMode::Always);
    let pair = key("jira-intake", "jira-new");
    fx.service.observer_pass();
    // The loader saw the file; the text read at the claim cannot be used
    // (a file that is gone by then makes the queue inactive instead).
    std::fs::write(
        fx.catalog().join("automations/jira-new/check.sh"),
        b"\xff\xfe",
    )
    .unwrap();

    assert!(fx.claim().is_none());

    let errors = fx.failures(&pair);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].status, RunStatus::Failed);
    assert!(
        errors[0].error.contains("check script could not be read"),
        "{}",
        errors[0].error
    );
    let record = fx.record(&pair);
    assert_eq!(record.consecutive_failures, 1);
    assert_eq!(record.active_run, None);
    assert_eq!(record.last_run.unwrap().status, RunStatus::Failed);
}

#[test]
fn five_failures_stop_the_pair_until_its_catalogue_definition_changes() {
    // R16: no resume route; a change of the queue file, `automation.yaml`
    // or `check.sh` puts the pair back.
    let changes: [(&str, &str); 3] = [
        (
            "queues/jira-intake.yaml",
            "automations: [jira-new]\nmode: always\nschedule: {interval_secs: 600}\n",
        ),
        (
            "automations/jira-new/automation.yaml",
            "description: fixed\nsecrets:\n  - {name: jira-token, env: JIRA_TOKEN}\n",
        ),
        (
            "automations/jira-new/check.sh",
            "echo '{\"state\": {}}' # fixed\n",
        ),
    ];
    for (file, text) in changes {
        let fx = Fixture::new();
        fx.queue("jira-intake", "jira-new", ObserverMode::Always);
        let pair = key("jira-intake", "jira-new");
        for _ in 0..MAX_CONSECUTIVE_FAILURES {
            fx.service.observer_pass();
            let run = fx.claim().expect("a due run");
            fx.finish(&run, exited(1, ""));
            fx.advance(MAX_RETRY_DELAY_SECS as i64);
        }
        assert_eq!(fx.record(&pair).state, AutomationState::Error, "{file}");
        assert!(fx.service.observer_pass().restarted.is_empty(), "{file}");
        assert!(fx.claim().is_none(), "{file}");

        fx.write(file, text);
        let pass = fx.service.observer_pass();

        assert_eq!(pass.restarted, vec![pair.clone()], "{file}");
        let record = fx.record(&pair);
        assert_eq!(record.state, AutomationState::Active, "{file}");
        assert_eq!(record.consecutive_failures, 0, "{file}");
        fx.service.observer_pass();
        assert!(fx.claim().is_some(), "{file}");
    }
}

#[test]
fn a_run_without_a_result_by_its_deadline_is_lost_without_counting_a_failure() {
    let fx = Fixture::new();
    fx.queue("jira-intake", "jira-new", ObserverMode::Always);
    let pair = key("jira-intake", "jira-new");
    fx.service.observer_pass();
    let run = fx.claim().unwrap();

    fx.advance((SCRIPT_TIMEOUT_SECS + RUN_DEADLINE_MARGIN_SECS) as i64);
    let pass = fx.service.observer_pass();

    assert_eq!(pass.lost, vec![run.run_id.clone()]);
    let record = fx.record(&pair);
    assert_eq!(record.active_run, None);
    assert_eq!(record.consecutive_failures, 0);
    assert_eq!(fx.failures(&pair)[0].status, RunStatus::Lost);
    assert!(fx
        .service
        .authenticate_observer_run(run.token.expose())
        .is_none());
}

#[test]
fn each_run_checks_one_entry_of_the_queue_with_its_episode() {
    // R30: one entry per run; the round takes the entries in order.
    let fx = Fixture::new();
    fx.queue("mr-review", "gitlab-mr-label", ObserverMode::OnEpisodes);
    let first_task = fx.task("task-first");
    let second_task = fx.task("task-second");
    fx.entry(&first_task, "input-3");
    fx.advance(1);
    fx.entry(&second_task, "input-1");

    fx.service.observer_pass();
    let first = fx.claim().unwrap();
    assert!(fx.claim().is_none(), "one run at a time");
    fx.finish(&first, exited(0, ""));
    let second = fx.claim().unwrap();
    fx.finish(&second, exited(3, ""));

    let entries: Vec<_> = [&first, &second]
        .iter()
        .map(|claimed| {
            let entry = claimed.input.entry.as_ref().unwrap();
            (entry.task_id.as_str(), entry.episode.as_str())
        })
        .collect();
    assert_eq!(
        entries,
        vec![("task-first", "input-3"), ("task-second", "input-1")]
    );
    assert_eq!(first.input.phase, HookPhase::Check);
    assert!(fx.claim().is_none(), "the round is over");
    // A failed entry run: an error for its entry, no backoff (R14, R23).
    let pair = key("mr-review", "gitlab-mr-label");
    assert_eq!(fx.record(&pair).consecutive_failures, 0);
    let errors = fx.failures(&pair);
    assert_eq!(errors.len(), 1);
    assert_eq!(
        errors[0].entry_id.as_deref(),
        Some(queue_entry_id(&second_task, "input-1").as_str())
    );
}

#[test]
fn a_run_whose_phase_is_not_check_has_no_effect() {
    // Only `check` answers a gate or creates a task; the phase of the run in
    // progress is set by hand here.
    let fx = Fixture::new();
    fx.queue("mr-review", "gitlab-mr-label", ObserverMode::OnEpisodes);
    let task = fx.task("task-1");
    fx.entry(&task, "input-1");
    fx.service.observer_pass();
    let run = fx.claim().unwrap();
    let pair = key("mr-review", "gitlab-mr-label");
    {
        let lock = fx.service.observers().lock(&pair).unwrap();
        let mut record = fx.record(&pair);
        record.active_run.as_mut().unwrap().phase = HookPhase::In;
        fx.service
            .observers()
            .save(&lock, &mut record, fx.now())
            .unwrap();
    }

    let decided = fx.service.observer_decide(
        &run.run_id,
        ObserverDecideRequest {
            task_id: "task-1".into(),
            episode: "input-1".into(),
            choice: "check_feedback".into(),
            reason: None,
            variables: Default::default(),
        },
    );
    let created = fx.service.observer_create_task(
        &run.run_id,
        serde_json::from_value(json!({"launch": {"workflow_id": "triage", "workflow_version": 1}}))
            .unwrap(),
    );

    for (effect, refused) in [("decide", decided), ("create task", created)] {
        match refused.unwrap_err() {
            ProtocolError::BadRequest { code, .. } => {
                assert_eq!(code, "not_a_check_run", "{effect}")
            }
            other => panic!("{effect}: {other:?}"),
        }
    }
}

#[test]
fn a_set_queue_runs_under_qualified_names_and_a_broken_one_shows_its_problem() {
    let fx = Fixture::new();
    fx.queue("mr-review", "gitlab-mr-label", ObserverMode::OnEpisodes);
    fx.write(
        "sets/team/automations/ci-green/automation.yaml",
        "description: set automation\n",
    );
    fx.write(
        "sets/team/automations/ci-green/check.sh",
        "echo '{\"state\": {}}'\n",
    );
    fx.write(
        "sets/team/queues/intake.yaml",
        "automations: [ci-green]\nmode: always\nschedule: {interval_secs: 300}\n",
    );
    fx.write("sets/team/queues/review.yaml", "automations: [ci-green\n");
    let pair = key("team/intake", "team/ci-green");

    assert_eq!(fx.service.observer_pass().due, vec![pair.clone()]);
    let run = fx.claim().expect("a due run");
    assert_eq!(run.run_id, RunId::new(pair.clone(), 1));
    assert_eq!(run.input.automation, "team/ci-green");
    fx.finish(&run, exited(0, r#"{"state": {"seen": 1}}"#));
    assert_eq!(fx.record(&pair).script_state, Some(json!({"seen": 1})));

    let list = fx.service.observer_queues_of(&owner()).unwrap();
    let names: Vec<_> = list.queues.iter().map(|q| q.queue.as_str()).collect();
    assert_eq!(names, ["mr-review", "team/intake", "team/review"]);
    assert!(list.queues[2].problem.is_some());
    let broken = fx.service.observer_queue(&owner(), "team/review").unwrap();
    assert_eq!(broken.problems.len(), 1);
    assert_eq!(broken.problems[0].file, "sets/team/queues/review.yaml");
}

#[test]
fn the_queue_views_list_catalogue_queues_bad_files_and_pair_state() {
    // R21, AE8: read only; a bad queue file is listed with its problem, the
    // others normally.
    let fx = Fixture::new();
    fx.queue("mr-review", "gitlab-mr-label", ObserverMode::OnEpisodes);
    fx.write(
        "queues/broken.yaml",
        "automations: [missing]\nmode: on_episodes\nschedule: {interval_secs: 300}\n",
    );
    let task = fx.task("task-1");
    fx.entry(&task, "input-1");
    fx.service.observer_pass();
    let run = fx.claim().unwrap();
    fx.finish(&run, exited(2, ""));

    let list = fx.service.observer_queues_of(&owner()).unwrap();
    let names: Vec<_> = list
        .queues
        .iter()
        .map(|queue| queue.queue.as_str())
        .collect();
    assert_eq!(names, vec!["broken", "mr-review"]);
    assert!(list.queues[0]
        .problem
        .as_deref()
        .unwrap()
        .contains("missing"));
    assert_eq!(list.queues[1].problem, None);
    assert_eq!(list.queues[1].automations, vec!["gitlab-mr-label"]);
    assert_eq!(list.queues[1].entries, 1);
    assert_eq!(list.problems.len(), 1);
    assert_eq!(list.problems[0].file, "queues/broken.yaml");

    let view = fx.service.observer_queue(&owner(), "mr-review").unwrap();
    let automation = &view.automations[0];
    assert_eq!(automation.scripts, vec!["check"]);
    assert_eq!(automation.state, "active");
    assert_eq!(automation.errors.len(), 1);
    assert_eq!(automation.errors[0].phase, "check");
    let processed = &view.entries[0].automations[0];
    assert_eq!(processed.automation, "gitlab-mr-label");
    assert_eq!(processed.last_error.as_ref().unwrap().exit_code, Some(2));

    let broken = fx.service.observer_queue(&owner(), "broken").unwrap();
    assert_eq!(broken.mode, None);
    assert_eq!(broken.problems.len(), 1);
    // Another owner sees the queue, but not this owner's entries.
    let stranger = fx
        .service
        .observer_queue(&OwnerRef::new("someone-else"), "mr-review")
        .unwrap();
    assert!(stranger.entries.is_empty());
    assert!(matches!(
        fx.service.observer_queue(&owner(), "nothing"),
        Err(ProtocolError::NotFound)
    ));
}

/// The automation `name` of the set `prefix`, with a `check` and an `in`
/// script and the secret `secret`.
fn set_automation(fx: &Fixture, prefix: &str, name: &str, secret: &str) {
    let dir = format!("sets/{prefix}/automations/{name}");
    fx.write(
        &format!("{dir}/automation.yaml"),
        &format!("description: set automation\nsecrets:\n  - {{name: {secret}, env: SET_TOKEN}}\n"),
    );
    fx.write(&format!("{dir}/check.sh"), "echo '{\"state\": {}}'\n");
    fx.write(&format!("{dir}/in.sh"), "true\n");
}

/// The `always` queue `queue` of the set `prefix`, served by `automation`.
fn set_queue(fx: &Fixture, prefix: &str, queue: &str, automation: &str) {
    fx.write(
        &format!("sets/{prefix}/queues/{queue}.yaml"),
        &format!(
            "automations: [{automation}]\nmode: always\nschedule: {{interval_secs: {INTERVAL}}}\n"
        ),
    );
}

/// The automation runtime of the set `prefix`.
fn set_runtime(prefix: &str) -> RuntimeKey {
    RuntimeKey::of_set(prefix, RuntimeKind::Automation)
}

/// A credential of the worker of the set `prefix`'s automation runtime for
/// `controller`, created from the active definition.
fn set_worker_credential(fx: &Fixture, controller: &ControllerIdentity, prefix: &str) -> String {
    let definition = fx
        .service
        .catalogue()
        .automation_worker_definition(&set_runtime(prefix))
        .unwrap()
        .map(str::to_string);
    fx.service
        .issue_controller_observer_worker_credential(
            controller,
            ObserverWorkerCredentialRequest {
                incarnation: format!("worker-{prefix}"),
                definition,
                set: Some(prefix.to_string()),
            },
        )
        .unwrap()
        .credential
}

/// Every run `worker` claims until none is left, as `queue automation
/// phase`, sorted; each one succeeds.
fn claims_of(fx: &Fixture, worker: &str) -> Vec<String> {
    let ready = ObserverClaimRequest::default();
    let mut claimed = Vec::new();
    while let Some(run) = fx
        .service
        .claim_observer_run_as(worker, Some(&ready))
        .unwrap()
    {
        let key = &run.run_id.key;
        claimed.push(format!("{} {} {}", key.queue, key.automation, run.phase));
        fx.finish(&run, exited(0, r#"{"state": {}}"#));
    }
    claimed.sort();
    claimed
}

/// The local queue `jira-intake`, the set `team` with an automation image,
/// its queue `inbox` and its automation `triage`, which also serves the
/// local queue `mr-review` where a task waits: a controller that runs the
/// workers, and the credential of the owner's worker and of `team`'s.
fn owner_and_team_workers(fx: &Fixture) -> (String, String) {
    fx.queue("jira-intake", "jira-new", ObserverMode::Always);
    set_automation(fx, "team", "triage", "team-token");
    set_queue(fx, "team", "inbox", "triage");
    fx.write(
        "queues/mr-review.yaml",
        &format!("automations: [team/triage]\nmode: on_episodes\nschedule: {{interval_secs: {INTERVAL}}}\n"),
    );
    fx.publish_runtime(set_runtime("team"), json!([]));
    let controller = fx.worker_controller();
    let owner_worker = worker_credential(fx, &controller, "worker-owner").unwrap();
    let team_worker = set_worker_credential(fx, &controller, "team");
    let task = fx.task("task-1");
    fx.entry(&task, "input-1");
    fx.service.observer_pass();
    (owner_worker, team_worker)
}

#[test]
fn a_worker_claims_only_the_runs_of_its_own_runtime() {
    let fx = Fixture::new();
    let (owner_worker, team_worker) = owner_and_team_workers(&fx);
    let cases = [
        (
            "the owner's worker",
            &owner_worker,
            vec!["jira-intake jira-new check"],
        ),
        (
            "the worker of team",
            &team_worker,
            vec![
                "mr-review team/triage check",
                "mr-review team/triage in",
                "team/inbox team/triage check",
            ],
        ),
    ];
    for (case, worker, expected) in cases {
        assert_eq!(claims_of(&fx, worker), expected, "{case}");
    }
}

#[test]
fn a_hold_of_one_worker_does_not_hold_the_scripts_of_another() {
    let fx = Fixture::new();
    fx.publish_runtime(set_runtime("team"), glab());
    let (owner_worker, team_worker) = owner_and_team_workers(&fx);
    let lacking = ObserverClaimRequest {
        missing_secrets: vec!["gitlab-token".into()],
        problem: None,
    };

    let held = fx
        .service
        .claim_observer_run_as(&team_worker, Some(&lacking))
        .unwrap();
    fx.service.observer_pass();

    assert!(held.is_none());
    assert_eq!(
        claims_of(&fx, &owner_worker),
        ["jira-intake jira-new check"]
    );
    let queues = fx.service.observer_queues_of(&owner()).unwrap().queues;
    let problem = |queue: &str| {
        let found = queues
            .iter()
            .find(|summary| summary.queue == queue)
            .unwrap();
        found.problem.clone()
    };
    assert_eq!(problem("jira-intake"), None);
    let shown = problem("team/inbox").expect("team's scripts wait");
    assert!(
        shown.contains("'gitlab-token' of team/runtime-automation"),
        "{shown}"
    );
}

#[test]
fn a_set_without_an_automation_runtime_runs_its_scripts_in_the_owners_worker() {
    let fx = Fixture::new();
    set_automation(&fx, "plain", "sweep", "plain-token");
    set_queue(&fx, "plain", "nightly", "sweep");
    fx.publish_runtime(RuntimeKey::of_set("plain", RuntimeKind::Runner), json!([]));
    let controller = fx.worker_controller();

    let answer = fx
        .service
        .heartbeat(
            &controller,
            reporting(Some(AutomationWorkerReport::default())),
        )
        .unwrap();
    let owner_worker = worker_credential(&fx, &controller, "worker-owner").unwrap();
    fx.service.observer_pass();

    assert!(
        answer.set_automation_workers.is_empty(),
        "no worker of its own"
    );
    let wanted = answer.automation_worker.expect("the owner's worker");
    assert_eq!(wanted.script_secrets, Some(vec!["plain-token".to_string()]));
    assert_eq!(
        claims_of(&fx, &owner_worker),
        ["plain/nightly plain/sweep check"]
    );
}

/// An activation gives a set its own automation runtime while the owner's
/// worker runs a script of that set: the run stays the owner worker's to
/// report, and the set's new worker neither loses it nor reports it.
#[test]
fn a_run_stays_with_its_worker_when_an_activation_moves_its_automation() {
    use crate::controller_protocol::service::automation_worker::WorkerScope;
    let fx = Fixture::new();
    set_automation(&fx, "team", "triage", "team-token");
    set_queue(&fx, "team", "inbox", "triage");
    let controller = fx.worker_controller();
    let owner_worker = worker_credential(&fx, &controller, "worker-owner").unwrap();
    fx.service.observer_pass();
    let ready = ObserverClaimRequest::default();
    let run = fx
        .service
        .claim_observer_run_as(&owner_worker, Some(&ready))
        .unwrap()
        .expect("the owner's worker runs the set's script");

    fx.publish_runtime(set_runtime("team"), json!([]));
    set_worker_credential(&fx, &controller, "team");
    let report = || exited(0, r#"{"state": {}}"#);
    let by_team = fx.service.finish_observer_run_as(
        &WorkerScope::Runtime(set_runtime("team")),
        &run.run_id,
        report(),
    );
    let by_owner = fx.service.finish_observer_run_as(
        &WorkerScope::Runtime(RuntimeKey::owner(RuntimeKind::Automation)),
        &run.run_id,
        report(),
    );

    assert!(
        matches!(by_team, Err(ProtocolError::NotFound)),
        "{by_team:?}"
    );
    assert_eq!(by_owner.unwrap().status, RunStatus::Succeeded);
}

/// Issue #306: a worker is wanted only for a runtime that runs at least one
/// automation of the active version.
#[test]
fn a_worker_is_wanted_only_for_a_runtime_that_runs_automations() {
    struct Case {
        name: &'static str,
        set_automation: bool,
        set_image: bool,
        owner: bool,
        sets: &'static [&'static str],
    }
    let cases = [
        Case {
            name: "automations only in a set with an image",
            set_automation: true,
            set_image: true,
            owner: false,
            sets: &["wruw"],
        },
        Case {
            name: "no automations",
            set_automation: false,
            set_image: true,
            owner: false,
            sets: &[],
        },
        Case {
            name: "automations of a set without an image",
            set_automation: true,
            set_image: false,
            owner: true,
            sets: &[],
        },
    ];
    for case in cases {
        let fx = Fixture::new();
        if case.set_automation {
            set_automation(&fx, "wruw", "triage", "wruw-token");
            set_queue(&fx, "wruw", "inbox", "triage");
        }
        fx.publish_runtime(RuntimeKind::Automation, json!([]));
        if case.set_image {
            fx.publish_runtime(set_runtime("wruw"), json!([]));
        }
        let controller = fx.worker_controller();

        let answer = fx
            .service
            .heartbeat(
                &controller,
                reporting(Some(AutomationWorkerReport::default())),
            )
            .unwrap();

        assert_eq!(
            answer.automation_worker.is_some(),
            case.owner,
            "{}: owner",
            case.name
        );
        let sets: Vec<&str> = answer
            .set_automation_workers
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(sets, case.sets, "{}: sets", case.name);
    }
}
