//! A task whose snapshots the control plane always refuses (they are over
//! the size limit of the snapshot route) never gets a snapshot applied, so
//! the control plane reads nothing of it but its lifecycle. These tests
//! drive what an owner and an operator can do about such a task, with the
//! real service, scheduler and resume policy. The refusal itself (`413`) is
//! tested at the route; here a refused snapshot is a snapshot that is never
//! applied.
//!
//! The workaround the contract document states is: the operator ends the
//! workload of the task by hand, and raises the limit of concurrent tasks
//! by one. The tests find what each step really does.

use std::path::PathBuf;

use chrono::Duration;
use narsor_engine::controller_protocol::error::ProtocolError;
use narsor_engine::controller_protocol::{ProtocolConfig, ProtocolService, LOCAL_OWNER};
use narsor_engine::domain::{
    BackendId, ExecutionStatus, ResolvedEnvironment, ResourceProfile, TaskId, TaskLaunchSpec,
    TaskWorkspace,
};
use narsor_engine::environment::EnvironmentCatalog;
use narsor_engine::orchestration::{
    BackendLease, ControlPlane, ControllerReport, NewTask, Observation, ObservedSummary,
    OwnerCommand, OwnerRef, ResumePolicy, RunnerSnapshot, RunnerState, TaskRecord,
};
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::controller::{
    OperatorCommand, OwnerCommandRequest, SubmitOperatorCommandRequest, TaskState,
};

/// The attempts of the resume policy of these tests: the default's number,
/// without its waits.
const RESUME_ATTEMPTS: usize = 5;

struct Plane {
    root: PathBuf,
    service: ProtocolService,
    lease: BackendLease,
    owner: OwnerRef,
}

impl Drop for Plane {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn backend() -> BackendId {
    BackendId::parse("k8s").unwrap()
}

fn launch_spec() -> TaskLaunchSpec {
    TaskLaunchSpec::new(
        "steps",
        1,
        serde_json::json!({}),
        TaskWorkspace::none(),
        ResolvedEnvironment::harness_only("claude-code"),
        ResourceProfile::new(1000, 2048),
    )
}

impl Plane {
    /// A control plane with one slot, a controller holding the lease of its
    /// backend, and two tasks: `frozen`, which is admitted, and `waiting`,
    /// which is queued behind it.
    fn with_frozen_and_waiting_tasks() -> Self {
        let root = std::env::temp_dir().join(format!("narsor-frozen-{}", uuid::Uuid::new_v4()));
        let state = root.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let resolver = crate::environment_support::seeded_resolver(&state);
        EnvironmentCatalog::new(&state)
            .save_backend(&crate::environment_support::backend("k8s"))
            .unwrap();
        let service = ProtocolService::with_config(
            ControlPlane::new(ServerStatePaths::new(&state)),
            resolver,
            ProtocolConfig {
                resume: ResumePolicy {
                    attempt_delays: vec![Duration::zero(); RESUME_ATTEMPTS],
                    stability_window: Duration::minutes(10),
                },
                slot_release: false,
                ..ProtocolConfig::default()
            },
        )
        .with_max_concurrent_tasks(Some(1));
        let lease = service
            .control_plane()
            .acquire_lease(&backend(), "controller-a", Duration::minutes(5))
            .unwrap();
        let plane = Self {
            root,
            service,
            lease,
            owner: OwnerRef::new(LOCAL_OWNER),
        };
        for id in ["frozen", "waiting"] {
            plane
                .service
                .control_plane()
                .create_task(NewTask::new(
                    TaskId::parse(id).unwrap(),
                    plane.owner.clone(),
                    backend(),
                    launch_spec(),
                ))
                .unwrap();
        }
        plane
    }

    fn record(&self, id: &str) -> TaskRecord {
        self.service
            .control_plane()
            .task(&TaskId::parse(id).unwrap())
            .unwrap()
    }

    /// What the controller reports about the task's workload.
    fn observe(&self, id: &str, observation: Observation) {
        let task = self.record(id);
        self.service
            .control_plane()
            .report(ControllerReport {
                task_id: task.task_id.clone(),
                lease: self.lease.token(),
                desired_generation: task.generation,
                observation,
                resource: None,
                summary: ObservedSummary {
                    workload_present: true,
                    storage_present: true,
                    runner_status: None,
                    detail: None,
                },
                observed_at: chrono::Utc::now(),
            })
            .unwrap_or_else(|error| panic!("{observation:?} of {id}: {error}"));
    }

    /// The controller starts the task's workload and its runner is ready:
    /// the runner then sends snapshots, which the control plane refuses.
    fn launch_runner(&self, id: &str) {
        self.observe(id, Observation::StartAccepted);
        self.observe(id, Observation::RunnerReady);
        assert_eq!(self.record(id).runner_state, RunnerState::Running, "{id}");
    }

    /// The runner of the first launch got one snapshot through before the
    /// task grew past the limit: the control plane keeps it as the last one.
    fn apply_one_good_snapshot(&self, id: &str) {
        self.service
            .control_plane()
            .record_runner_snapshot(
                &TaskId::parse(id).unwrap(),
                "pod-g1",
                1,
                RunnerSnapshot {
                    snapshot_sequence: 1,
                    execution_status: ExecutionStatus::Running,
                    execution_cursor: Default::default(),
                    event_cursor: 1,
                    pending_input: None,
                    gate_watch: None,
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
                    observed_at: chrono::Utc::now(),
                },
            )
            .expect("a snapshot that was taken");
        assert!(self.record(id).runner.is_some());
    }

    /// The operator ends the workload by hand; the controller sees it gone.
    fn end_runner_by_hand(&self, id: &str) {
        self.observe(id, Observation::WorkloadLost { state_known: true });
    }

    fn owner_archives(&self, id: &str) -> Result<(), ProtocolError> {
        self.service
            .command(
                &self.owner,
                id,
                OwnerCommandRequest {
                    command: OwnerCommand::Archive,
                    idempotency_key: format!("archive-{id}-{}", uuid::Uuid::new_v4()),
                    expected_generation: None,
                },
            )
            .map(|_| ())
    }

    fn owner_stops(&self, id: &str) -> Result<(), ProtocolError> {
        self.service
            .submit_operator_command(
                &self.owner,
                id,
                SubmitOperatorCommandRequest {
                    command: OperatorCommand::StopStep,
                    idempotency_key: format!("stop-{id}-{}", uuid::Uuid::new_v4()),
                    expected_generation: None,
                },
            )
            .map(|_| ())
    }

    fn owner_pauses(&self, id: &str) -> Result<(), ProtocolError> {
        self.service
            .command(
                &self.owner,
                id,
                OwnerCommandRequest {
                    command: OwnerCommand::Pause,
                    idempotency_key: format!("pause-{id}-{}", uuid::Uuid::new_v4()),
                    expected_generation: None,
                },
            )
            .map(|_| ())
    }

    /// The waiting task has no slot: the scheduler ran, and it holds none.
    fn assert_waiting_task_has_no_slot(&self, when: &str) {
        self.service.reschedule(&backend());
        let waiting = self.record("waiting");
        assert!(
            waiting.reservation.is_none() && !waiting.holds_capacity(),
            "{when}: the queued task got a slot: {waiting:?}"
        );
    }

    fn assert_archive_refused(&self, id: &str, when: &str) {
        match self.owner_archives(id) {
            Err(ProtocolError::Conflict { code, .. }) => assert_eq!(code, "action_unavailable"),
            other => panic!("{when}: Archive of {id} should be refused: {other:?}"),
        }
    }
}

/// What an owner can do while the task is still running: Archive is refused
/// (the last snapshot, if any, shows no end of the workflow). Stop needs a
/// runner that has reported, so it is refused for a task that never got a
/// snapshot through, and is a pause that never completes for one that got
/// one through before it grew: the runner's safe-point snapshot is refused
/// too. A plain Pause is a pause that never completes either. The slot stays
/// held and the queued task waits. An operator who ends the workload after
/// the pause request gets no automatic resume: the loss counts as lost from
/// a pause request, which nothing resumes by itself.
#[test]
fn archive_stop_and_pause_do_not_free_the_slot_of_a_task_whose_snapshots_are_refused() {
    for earlier_snapshot in [false, true] {
        let plane = Plane::with_frozen_and_waiting_tasks();
        plane.service.reschedule(&backend());
        plane.launch_runner("frozen");
        if earlier_snapshot {
            plane.apply_one_good_snapshot("frozen");
        }
        plane.assert_waiting_task_has_no_slot("task running");
        plane.assert_archive_refused("frozen", "task running");

        let stop = plane.owner_stops("frozen");
        if earlier_snapshot {
            stop.expect("a stop of a task that reported before is accepted");
        } else {
            match stop {
                Err(ProtocolError::Conflict { code, .. }) => {
                    assert_eq!(code, "operator_command_refused");
                    plane.owner_pauses("frozen").expect("a pause is accepted");
                }
                other => panic!("Stop of a task that never reported: {other:?}"),
            }
        }

        let paused = plane.record("frozen");
        assert_eq!(
            paused.runner_state,
            RunnerState::PauseRequested,
            "earlier snapshot: {earlier_snapshot}"
        );
        assert!(paused.holds_capacity());
        plane.assert_waiting_task_has_no_slot("pause requested, no safe point taken");
        plane.assert_archive_refused("frozen", "pause requested");

        plane.end_runner_by_hand("frozen");

        let lost = plane.record("frozen");
        assert_eq!(lost.runner_state, RunnerState::Interrupted);
        assert!(lost.holds_capacity());
        assert!(
            lost.resume.next_attempt_at.is_none() && lost.resume.exhausted.is_none(),
            "no automatic resume is planned: {:?}",
            lost.resume
        );
        assert!(plane.service.auto_resume_pass().resumed.is_empty());
        plane.assert_waiting_task_has_no_slot("interrupted after a pause request");
        plane.assert_archive_refused("frozen", "interrupted after a pause request");
    }
}

/// The workaround: the operator ends the workload by hand each time the
/// control plane resumes it, until the resume limit is used up, and then
/// raises the limit of concurrent tasks by one.
#[test]
fn ending_the_runner_by_hand_never_frees_the_slot_and_only_a_higher_limit_starts_the_queued_task() {
    for earlier_snapshot in [false, true] {
        workaround_of_the_operator(earlier_snapshot);
    }
}

/// The task never got a snapshot through (`earlier_snapshot` false), or got
/// one through before it grew past the limit.
fn workaround_of_the_operator(earlier_snapshot: bool) {
    let plane = Plane::with_frozen_and_waiting_tasks();
    plane.service.reschedule(&backend());
    plane.launch_runner("frozen");
    if earlier_snapshot {
        plane.apply_one_good_snapshot("frozen");
    }

    // The runner is lost, and the policy starts it again: five times. Each
    // new runner sends the same oversized snapshot first, which is refused,
    // so no snapshot is ever applied; the operator ends it by hand again.
    for attempt in 1..=RESUME_ATTEMPTS {
        plane.end_runner_by_hand("frozen");
        let lost = plane.record("frozen");
        assert_eq!(lost.runner_state, RunnerState::Interrupted, "{attempt}");
        assert!(
            lost.holds_capacity(),
            "{attempt}: the lost task holds its slot"
        );
        assert_eq!(
            lost.runner
                .as_ref()
                .map(|runner| runner.snapshot.snapshot_sequence),
            earlier_snapshot.then_some(1),
            "{attempt}: no snapshot of a new launch is applied"
        );
        plane.assert_waiting_task_has_no_slot(&format!("lost, resume {attempt} due"));

        assert_eq!(
            plane.service.auto_resume_pass().resumed.len(),
            1,
            "{attempt}"
        );
        assert_eq!(
            plane.record("frozen").runner_state,
            RunnerState::Provisioning
        );
        plane.launch_runner("frozen");
    }

    // The sixth loss is over the limit: the policy gives up.
    plane.end_runner_by_hand("frozen");
    let given_up = plane.record("frozen");
    assert!(given_up.resume.exhausted.is_some());
    assert!(plane.service.auto_resume_pass().resumed.is_empty());
    let summary = plane.service.task(&plane.owner, "frozen").unwrap();
    assert_eq!(summary.state, TaskState::Error);
    assert!(summary.holds_slot, "an errored task still holds its slot");
    plane.assert_waiting_task_has_no_slot("resume limit used up");
    plane.assert_archive_refused("frozen", "resume limit used up");

    // Only the higher limit gives the queued task room.
    plane.service.change_concurrency_limit(2).unwrap();
    let waiting = plane.record("waiting");
    assert!(waiting.reservation.is_some(), "the queued task is admitted");
    plane.launch_runner("waiting");
    assert!(
        plane.record("frozen").holds_capacity(),
        "the frozen task still holds its slot"
    );
}
