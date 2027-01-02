//! Integration tests for remote task orchestration (U1).
//!
//! Like the persistence tests, everything runs against a real temporary
//! state root: the guarantees under test — atomic commits, per-task
//! serialization, recovery after partial writes — live in file operations.

use chrono::{DateTime, Duration, TimeZone, Utc};
use narsor_engine::domain::{ExecutionStatus, TaskId, TaskLaunchSpec, TerminalStatus};
use narsor_engine::orchestration::scheduler::{LimitStopDecision, TaskLoad};
use narsor_engine::orchestration::{
    exhaustion_loss, loss_state, work_resume_key, BackendLease, Clock, CommandActor,
    CommandRequest, ControlPlane, ControllerReport, LossState, MoveTarget, NewTask, Observation,
    ObservedSummary, OrchestrationError, OwnerCommand, OwnerRef, ProvisioningFailureCause,
    QueueReason, ResourceIdentity, ResumeExhaustion, ResumePolicy, ResumeState, RunnerSnapshot,
    RunnerState, SchedulingPolicy, TaskEventKind, TaskOutcome, TaskRecord, WorkloadLoss,
    TASK_RECORD_VERSION,
};
use narsor_engine::persistence::paths::{temp_path_for, ServerStatePaths};
use narsor_engine::persistence::ExecutionStore;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A temporary directory that deletes itself when it goes out of scope.
struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("narsor-orchestration-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp root");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn paths(&self) -> ServerStatePaths {
        ServerStatePaths::new(&self.path)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// A clock the test moves by hand, so lease expiry is deterministic.
#[derive(Debug)]
struct ManualClock(Mutex<DateTime<Utc>>);

impl ManualClock {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(
            Utc.with_ymd_and_hms(2026, 10, 3, 12, 0, 0).unwrap(),
        )))
    }

    fn advance(&self, by: Duration) {
        *self.0.lock().unwrap() += by;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

/// A control plane plus the clock driving it.
struct Fixture {
    root: TempRoot,
    clock: Arc<ManualClock>,
    control: ControlPlane,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new();
        let clock = ManualClock::new();
        let control = ControlPlane::with_clock(root.paths(), clock.clone());
        Self {
            root,
            clock,
            control,
        }
    }

    /// A second, independent handle on the same state root.
    fn reopen(&self) -> ControlPlane {
        ControlPlane::with_clock(self.root.paths(), self.clock.clone())
    }

    fn create(&self, id: &str) -> TaskRecord {
        self.control.create_task(new_task(id)).expect("create task")
    }

    fn command(&self, id: &str, command: OwnerCommand, key: &str) -> TaskRecord {
        self.control
            .command(&task(id), CommandRequest::new(command, key))
            .expect("owner command")
            .task
    }

    fn lease(&self, controller: &str) -> BackendLease {
        self.control
            .acquire_lease(controller, Duration::minutes(5))
            .expect("acquire lease")
    }

    /// Reports `observation` at the task's current generation.
    fn observe(
        &self,
        id: &str,
        lease: &BackendLease,
        observation: Observation,
    ) -> Result<TaskRecord, OrchestrationError> {
        if observation == Observation::PausedAtSafePoint {
            self.acknowledge_safe_point(id);
        }
        if observation == Observation::StartAccepted {
            self.admit(id);
        }
        let generation = self.control.task(&task(id)).unwrap().generation;
        self.control
            .report(report(id, lease, generation, observation, None))
            .map(|outcome| outcome.task)
    }

    /// Lets the scheduler admit the queue, as the control plane does before
    /// offering a start (U10). A no-op for a task that is not queued, or
    /// while no controller is live.
    fn admit(&self, _id: &str) {
        self.control.schedule(&limit(16)).expect("admission pass");
    }

    /// Lets the task's runner acknowledge a safe point, when a pause waits
    /// for one: the control plane completes a pause only after that (KTD2).
    fn acknowledge_safe_point(&self, id: &str) {
        let record = self.control.task(&task(id)).unwrap();
        if record.runner_state != RunnerState::PauseRequested {
            return;
        }
        let launch_generation = record
            .commands
            .iter()
            .filter(|receipt| matches!(receipt.command, OwnerCommand::Start | OwnerCommand::Resume))
            .map(|receipt| receipt.generation_after)
            .max()
            .unwrap_or(1);
        let sequence = record
            .runner
            .as_ref()
            .map_or(1, |runner| runner.snapshot.snapshot_sequence + 1);
        self.control
            .record_runner_snapshot(
                &task(id),
                &format!("pod-g{launch_generation}"),
                launch_generation,
                safe_point_snapshot(sequence),
            )
            .expect("safe-point snapshot");
    }

    /// Drives a fresh task to `Running` through its controller.
    fn running(&self, id: &str, lease: &BackendLease) -> TaskRecord {
        self.create(id);
        self.observe(id, lease, Observation::StartAccepted)
            .expect("start accepted");
        self.observe(id, lease, Observation::RunnerReady)
            .expect("runner ready")
    }
}

fn task(id: &str) -> TaskId {
    TaskId::parse(id).expect("valid task id")
}

fn git_workspace() -> narsor_engine::domain::TaskWorkspace {
    use narsor_engine::domain::{GitIdentity, TaskRepository, TaskRepositorySource, TaskWorkspace};
    TaskWorkspace::single(TaskRepository::new(
        "narsor",
        TaskRepositorySource::Git(Box::new(GitIdentity {
            repository: Some("narsor".to_string()),
            remote_url: "https://example.com/narsor.git".to_string(),
            commit: "614c3a8".repeat(5) + "abcde",
            git_ref: None,
            ref_origin: None,
            credential: None,
        })),
    ))
}

fn launch_spec() -> TaskLaunchSpec {
    TaskLaunchSpec::new(
        "implement-feature",
        3,
        serde_json::json!({ "feature": "remote backends" }),
        git_workspace(),
        narsor_engine::domain::ResolvedEnvironment::harness_only("claude-code"),
        narsor_engine::domain::ResourceProfile::new(1000, 2048),
    )
}

fn new_task(id: &str) -> NewTask {
    NewTask::new(
        task(id),
        OwnerRef::new("oidc:https://issuer|artur"),
        launch_spec(),
    )
}

fn report(
    id: &str,
    lease: &BackendLease,
    generation: u64,
    observation: Observation,
    resource: Option<ResourceIdentity>,
) -> ControllerReport {
    ControllerReport {
        task_id: task(id),
        lease: lease.token(),
        desired_generation: generation,
        observation,
        resource,
        summary: ObservedSummary {
            termination: None,
            workload_present: true,
            storage_present: true,
            runner_status: None,
            detail: None,
            cause: None,
            remaining: Vec::new(),
        },
        observed_at: Utc.with_ymd_and_hms(2026, 10, 3, 12, 0, 0).unwrap(),
    }
}

fn safe_point_snapshot(sequence: u64) -> RunnerSnapshot {
    RunnerSnapshot {
        snapshot_sequence: sequence,
        execution_status: ExecutionStatus::Running,
        execution_cursor: Default::default(),
        event_cursor: 0,
        pending_input: None,
        gate_watch: None,
        conversation: Default::default(),
        timeline: None,
        safe_point: true,
        problem: None,
        attention: Vec::new(),
        conductor_available: false,
        agent_session_resumable: false,
        conductor_unavailable_reason: None,
        default_harness_unavailable: None,
        workspaces: Vec::new(),
        generated_title: None,
        usage_wait: None,
        observed_at: Utc.with_ymd_and_hms(2026, 10, 3, 12, 0, 0).unwrap(),
    }
}

fn resource(uid: &str, generation: u64) -> Option<ResourceIdentity> {
    Some(ResourceIdentity {
        uid: uid.to_string(),
        resource_generation: generation,
    })
}

#[test]
fn creating_a_task_records_a_queued_assignment_with_generation_and_queue_order() {
    let fx = Fixture::new();
    let first = fx.create("task-a");
    let second = fx.control.create_task(new_task("task-b")).unwrap();

    assert_eq!(first.runner_state, RunnerState::Queued);
    assert_eq!(first.generation, 1);
    assert_eq!(first.revision, 1);
    let created = u64::try_from(fx.clock.now().timestamp_micros()).unwrap();
    assert_eq!(first.position_key, created, "the key is the creation time");
    assert_eq!(first.assignment.resource_key, "task-a");
    assert_eq!(first.owner, OwnerRef::new("oidc:https://issuer|artur"));
    assert!(first.observed.is_none());
    assert_eq!(
        second.position_key,
        created + 1,
        "a task created in the same microsecond still joins the end of the queue"
    );
    assert!(second.queue_sequence > first.queue_sequence);

    let events = fx.control.events_since(&task("task-a"), 0).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, TaskEventKind::Created);
}

#[test]
fn owner_state_since_is_stable_until_the_visible_state_changes() {
    let fx = Fixture::new();
    let created = fx.create("task-a");
    let created_since = created.state_since.unwrap();
    let lease = fx.lease("controller-a");

    fx.clock.advance(Duration::seconds(30));
    fx.control.schedule(&limit(1)).unwrap();
    let admitted = fx.control.task(&task("task-a")).unwrap();
    assert_eq!(admitted.state_since, Some(created_since));

    fx.clock.advance(Duration::seconds(30));
    let provisioning = fx
        .observe("task-a", &lease, Observation::StartAccepted)
        .unwrap();
    assert_eq!(provisioning.runner_state, RunnerState::Provisioning);
    let persisted_provisioning = fx.control.task(&task("task-a")).unwrap();
    assert_eq!(
        persisted_provisioning.state_since,
        Some(provisioning.last_event.at)
    );

    fx.clock.advance(Duration::minutes(2));
    let reread = fx.reopen().task(&task("task-a")).unwrap();
    assert_eq!(reread.state_since, persisted_provisioning.state_since);

    fx.clock.advance(Duration::seconds(30));
    let running = fx
        .observe("task-a", &lease, Observation::RunnerReady)
        .unwrap();
    let persisted_running = fx.control.task(&task("task-a")).unwrap();
    assert_eq!(persisted_running.state_since, Some(running.last_event.at));
}

#[test]
fn desired_generation_grows_monotonically_through_the_whole_lifecycle() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    let running = fx.running("task-1", &lease);
    assert_eq!(running.runner_state, RunnerState::Running);
    assert_eq!(running.generation, 1, "observations never bump generation");

    let pausing = fx.command("task-1", OwnerCommand::Pause, "pause-1");
    assert_eq!(pausing.runner_state, RunnerState::PauseRequested);
    assert_eq!(pausing.generation, 2);

    let paused = fx
        .observe("task-1", &lease, Observation::PausedAtSafePoint)
        .unwrap();
    assert_eq!(paused.runner_state, RunnerState::Stopped);

    let resumed = fx.command("task-1", OwnerCommand::Resume, "resume-1");
    assert_eq!(resumed.runner_state, RunnerState::Provisioning);
    assert_eq!(resumed.generation, 3);
    let running = fx
        .observe("task-1", &lease, Observation::RunnerReady)
        .unwrap();
    assert_eq!(running.runner_state, RunnerState::Running);

    let archiving = fx.command("task-1", OwnerCommand::Archive, "archive-1");
    assert_eq!(archiving.runner_state, RunnerState::Archiving);
    assert_eq!(archiving.generation, 4);
    let archived = fx
        .observe("task-1", &lease, Observation::ResourcesDeleted)
        .unwrap();
    assert_eq!(archived.runner_state, RunnerState::Archived);
    let tombstone = archived.archive.expect("tombstone");
    assert!(tombstone.completed_at.is_some());
    assert!(!tombstone.resources_never_created);
}

#[test]
fn owner_commands_need_no_controller_lease() {
    let fx = Fixture::new();
    fx.create("task-1");
    assert!(fx.control.lease().unwrap().is_none());

    let archived = fx.command("task-1", OwnerCommand::Archive, "archive-1");
    assert_eq!(archived.runner_state, RunnerState::Archived);
    assert!(
        fx.control.lease().unwrap().is_none(),
        "an owner command neither needs nor creates a lease"
    );
}

#[test]
fn repeating_a_command_with_its_idempotency_key_leaves_one_receipt_and_one_state() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);

    let request = CommandRequest::new(OwnerCommand::Pause, "pause-1");
    let first = fx
        .control
        .command(&task("task-1"), request.clone())
        .unwrap();
    let again = fx.control.command(&task("task-1"), request).unwrap();
    assert!(!first.replayed);
    assert!(again.replayed);
    assert_eq!(again.receipt, first.receipt);
    assert_eq!(again.task, first.task, "a replay writes nothing");

    fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
        .unwrap();
    let resume = CommandRequest::new(OwnerCommand::Resume, "resume-1");
    let resumed = fx.control.command(&task("task-1"), resume.clone()).unwrap();
    // A redelivered resume after the runner is back up must not resume twice.
    fx.observe("task-1", &lease, Observation::RunnerReady)
        .unwrap();
    let replay = fx.control.command(&task("task-1"), resume).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.receipt, resumed.receipt);
    assert_eq!(replay.task.runner_state, RunnerState::Running);

    let archive = CommandRequest::new(OwnerCommand::Archive, "archive-1");
    fx.control
        .command(&task("task-1"), archive.clone())
        .unwrap();
    fx.control.command(&task("task-1"), archive).unwrap();

    let record = fx.control.task(&task("task-1")).unwrap();
    let keys: Vec<_> = record
        .commands
        .iter()
        .map(|receipt| receipt.idempotency_key.as_str())
        .collect();
    assert_eq!(keys, ["pause-1", "resume-1", "archive-1"]);
    assert_eq!(record.generation, 4);
}

#[test]
fn reusing_an_idempotency_key_for_a_different_command_is_refused() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    fx.command("task-1", OwnerCommand::Pause, "key-1");

    let error = fx
        .control
        .command(
            &task("task-1"),
            CommandRequest::new(OwnerCommand::Archive, "key-1"),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        OrchestrationError::IdempotencyKeyReused {
            original: OwnerCommand::Pause,
            requested: OwnerCommand::Archive,
            ..
        }
    ));
    assert_eq!(
        fx.control.task(&task("task-1")).unwrap().runner_state,
        RunnerState::PauseRequested
    );
}

#[test]
fn a_command_expecting_an_older_generation_cannot_overwrite_newer_intent() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    let archived = fx.command("task-1", OwnerCommand::Archive, "archive-1");

    let error = fx
        .control
        .command(
            &task("task-1"),
            CommandRequest::new(OwnerCommand::Pause, "pause-old").expecting_generation(1),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        OrchestrationError::StaleGeneration {
            current: 2,
            presented: 1,
            ..
        }
    ));
    assert_eq!(fx.control.task(&task("task-1")).unwrap(), archived);
}

#[test]
fn illegal_transitions_are_rejected_with_a_typed_error_and_change_nothing() {
    let fx = Fixture::new();
    let queued = fx.create("task-1");
    let lease = fx.lease("controller-a");

    for command in [
        OwnerCommand::Pause,
        OwnerCommand::Resume,
        OwnerCommand::Start,
    ] {
        let error = fx
            .control
            .command(&task("task-1"), CommandRequest::new(command, "illegal"))
            .unwrap_err();
        assert!(matches!(
            error,
            OrchestrationError::IllegalCommand {
                runner_state: RunnerState::Queued,
                ..
            }
        ));
    }
    let error = fx
        .observe("task-1", &lease, Observation::RunnerReady)
        .unwrap_err();
    assert!(matches!(
        error,
        OrchestrationError::IllegalObservation {
            observation: Observation::RunnerReady,
            runner_state: RunnerState::Queued,
            ..
        }
    ));
    assert_eq!(fx.control.task(&task("task-1")).unwrap(), queued);
}

#[test]
fn a_stale_backend_lease_epoch_cannot_report() {
    let fx = Fixture::new();
    let old = fx.lease("controller-a");
    fx.create("task-1");

    let held = fx
        .control
        .acquire_lease("controller-b", Duration::minutes(5))
        .unwrap_err();
    assert!(matches!(held, OrchestrationError::LeaseHeld { .. }));

    fx.clock.advance(Duration::minutes(6));
    let expired = fx
        .observe("task-1", &old, Observation::StartAccepted)
        .unwrap_err();
    assert!(matches!(expired, OrchestrationError::LeaseExpired { .. }));

    let new = fx.lease("controller-b");
    assert_eq!(new.epoch, old.epoch + 1);
    fx.observe("task-1", &new, Observation::StartAccepted)
        .unwrap();

    let fenced = fx
        .observe("task-1", &old, Observation::RunnerReady)
        .unwrap_err();
    assert!(matches!(
        fenced,
        OrchestrationError::StaleLease {
            presented: 1,
            current: Some(2),
            ..
        }
    ));
    let renew = fx
        .control
        .renew_lease(&old.token(), Duration::minutes(5))
        .unwrap_err();
    assert!(matches!(renew, OrchestrationError::StaleLease { .. }));
    assert_eq!(
        fx.control.task(&task("task-1")).unwrap().runner_state,
        RunnerState::Provisioning
    );
}

#[test]
fn an_expired_lease_nobody_took_over_can_be_renewed_with_the_same_epoch() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.clock.advance(Duration::minutes(10));
    let renewed = fx
        .control
        .renew_lease(&lease.token(), Duration::minutes(5))
        .unwrap();
    assert_eq!(renewed.epoch, lease.epoch);
    fx.create("task-1");
    fx.observe("task-1", &renewed, Observation::StartAccepted)
        .unwrap();
}

#[test]
fn a_second_controller_is_fenced_by_the_one_lease_of_the_server() {
    let fx = Fixture::new();
    fx.create("task-1");
    let holder = fx.lease("controller-a");

    let taken = fx
        .control
        .acquire_lease("controller-x", Duration::minutes(5))
        .unwrap_err();
    assert!(
        matches!(&taken, OrchestrationError::LeaseHeld { holder, .. } if holder == "controller-a"),
        "{taken}"
    );
    let mut forged = holder.clone();
    forged.controller_id = "controller-x".to_string();
    let error = fx
        .observe("task-1", &forged, Observation::StartAccepted)
        .unwrap_err();
    assert!(
        matches!(error, OrchestrationError::StaleLease { .. }),
        "{error}"
    );
    fx.observe("task-1", &holder, Observation::StartAccepted)
        .expect("the holder reports");
}

#[test]
fn an_older_generation_report_cannot_overwrite_an_archival_intent() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.create("task-1");
    // The controller fetched the start at generation 1, the owner archives
    // before it claims it: the late claim is fenced.
    let archived = fx.command("task-1", OwnerCommand::Archive, "archive-1");
    assert_eq!(archived.runner_state, RunnerState::Archived);

    let error = fx
        .control
        .report(report(
            "task-1",
            &lease,
            1,
            Observation::StartAccepted,
            None,
        ))
        .unwrap_err();
    assert!(matches!(
        error,
        OrchestrationError::StaleGeneration {
            current: 2,
            presented: 1,
            ..
        }
    ));
    assert_eq!(fx.control.task(&task("task-1")).unwrap(), archived);
}

#[test]
fn an_out_of_order_report_for_an_older_resource_generation_is_ignored() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);

    let newer = report(
        "task-1",
        &lease,
        1,
        Observation::Status,
        resource("pod-1", 7),
    );
    let applied = fx.control.report(newer.clone()).unwrap();
    assert!(applied.applied);

    let older = report(
        "task-1",
        &lease,
        1,
        Observation::Status,
        resource("pod-1", 3),
    );
    let error = fx.control.report(older).unwrap_err();
    assert!(matches!(
        error,
        OrchestrationError::StaleObservation {
            accepted: 7,
            presented: 3,
            ..
        }
    ));

    let duplicate = fx.control.report(newer).unwrap();
    assert!(!duplicate.applied, "a redelivery is absorbed");
    assert_eq!(duplicate.task, applied.task);
    let observed = duplicate.task.observed.expect("observation");
    assert_eq!(observed.resource, resource("pod-1", 7));
    assert_eq!(observed.lease_epoch, lease.epoch);
    assert_eq!(observed.received_at, fx.clock.now());
}

#[test]
fn an_unexpected_workload_loss_interrupts_without_creating_a_replacement() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    let running = fx.running("task-1", &lease);

    let lost = fx
        .observe(
            "task-1",
            &lease,
            Observation::WorkloadLost { state_known: true },
        )
        .unwrap();
    assert_eq!(lost.runner_state, RunnerState::Interrupted);
    assert_eq!(lost.generation, running.generation, "no new desired work");

    // Nothing but the owner leads out of Interrupted.
    for observation in [Observation::StartAccepted, Observation::RunnerReady] {
        let error = fx.observe("task-1", &lease, observation).unwrap_err();
        assert!(matches!(
            error,
            OrchestrationError::IllegalObservation {
                runner_state: RunnerState::Interrupted,
                ..
            }
        ));
    }

    let retried = fx.command("task-1", OwnerCommand::Start, "retry-1");
    assert_eq!(retried.runner_state, RunnerState::Provisioning);
    assert_eq!(retried.generation, running.generation + 1);
}

#[test]
fn an_uncertain_workload_loss_becomes_unknown_and_waits_for_resume() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    let unknown = fx
        .observe(
            "task-1",
            &lease,
            Observation::WorkloadLost { state_known: false },
        )
        .unwrap();
    assert_eq!(unknown.runner_state, RunnerState::Unknown);
    let resumed = fx.command("task-1", OwnerCommand::Resume, "resume-1");
    assert_eq!(resumed.runner_state, RunnerState::Provisioning);
}

#[test]
fn archiving_queued_provisioning_or_pause_requested_work_fences_it() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");

    // Queued: nothing was ever created, so it is clean at once.
    fx.create("queued");
    let queued = fx.command("queued", OwnerCommand::Archive, "archive");
    assert_eq!(queued.runner_state, RunnerState::Archived);
    assert!(queued.archive.as_ref().unwrap().resources_never_created);

    // Provisioning: resources may exist, so archive waits for deletion and
    // the pending readiness of the old generation is fenced.
    fx.create("provisioning");
    fx.observe("provisioning", &lease, Observation::StartAccepted)
        .unwrap();
    let archiving = fx.command("provisioning", OwnerCommand::Archive, "archive");
    assert_eq!(archiving.runner_state, RunnerState::Archiving);
    let late = fx
        .control
        .report(report(
            "provisioning",
            &lease,
            1,
            Observation::RunnerReady,
            None,
        ))
        .unwrap_err();
    assert!(matches!(late, OrchestrationError::StaleGeneration { .. }));
    let illegal = fx
        .observe("provisioning", &lease, Observation::RunnerReady)
        .unwrap_err();
    assert!(matches!(
        illegal,
        OrchestrationError::IllegalObservation { .. }
    ));
    // Absent resources acknowledged as deleted count as clean.
    let clean = fx
        .observe("provisioning", &lease, Observation::ResourcesDeleted)
        .unwrap();
    assert_eq!(clean.runner_state, RunnerState::Archived);

    // PauseRequested: the pending safe point of the pause is fenced.
    fx.running("pausing", &lease);
    let pausing = fx.command("pausing", OwnerCommand::Pause, "pause");
    fx.command("pausing", OwnerCommand::Archive, "archive");
    let late = fx
        .control
        .report(report(
            "pausing",
            &lease,
            pausing.generation,
            Observation::PausedAtSafePoint,
            None,
        ))
        .unwrap_err();
    assert!(matches!(late, OrchestrationError::StaleGeneration { .. }));
    assert_eq!(
        fx.control.task(&task("pausing")).unwrap().runner_state,
        RunnerState::Archiving
    );
}

#[test]
fn repeating_archive_converges_on_the_tombstone_and_keeps_the_audit_trail() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    let first = fx.command("task-1", OwnerCommand::Archive, "archive-1");
    let tombstone = first.archive.clone().expect("tombstone");

    let second = fx.command("task-1", OwnerCommand::Archive, "archive-2");
    assert_eq!(second.runner_state, RunnerState::Archiving);
    assert_eq!(second.generation, first.generation);
    assert_eq!(second.archive, Some(tombstone.clone()));

    fx.observe("task-1", &lease, Observation::ResourcesDeleted)
        .unwrap();
    let third = fx.command("task-1", OwnerCommand::Archive, "archive-3");
    assert_eq!(third.runner_state, RunnerState::Archived);
    assert_eq!(third.archive.unwrap().idempotency_key, "archive-1");
    let redelivered = fx
        .observe("task-1", &lease, Observation::ResourcesDeleted)
        .unwrap();
    assert_eq!(redelivered.runner_state, RunnerState::Archived);

    let resume = fx
        .control
        .command(
            &task("task-1"),
            CommandRequest::new(OwnerCommand::Resume, "resume-after-archive"),
        )
        .unwrap_err();
    assert!(matches!(
        resume,
        OrchestrationError::IllegalCommand {
            runner_state: RunnerState::Archived,
            ..
        }
    ));

    let record = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(record.commands.len(), 3, "every archive stays on record");
    // Once archived, the log keeps only the last event.
    let events = fx.control.events_since(&task("task-1"), 0).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].sequence, record.revision);
}

/// A timeline of `steps` finished steps, each with the attempt, session and
/// event-link data that points into task storage, and the usage and cost
/// that outlive it.
fn reported_timeline(steps: &[(&str, f64)]) -> narsor_protocol::api::Timeline {
    let positions: Vec<_> = steps
        .iter()
        .enumerate()
        .map(|(index, (state, cost))| {
            serde_json::json!({
                "label": format!("{state} #1"),
                "state_id": state,
                "visit": 1,
                "action_execution_id": format!("act-{index}"),
                "action_type": "agent",
                "status": "succeeded",
                "started_at": "2026-10-03T12:00:00Z",
                "ended_at": "2026-10-03T12:05:00Z",
                "error": null,
                "resumed_harness_session": "session-0",
                "harness_session_interrupted": false,
                "retry_pending": false,
                "conversation": { "state": "recorded" },
                "session_number": 1,
                "attempts": [format!("act-{index}")],
                "harness": "claude-code",
                "model": "claude-opus",
                "effort": "high",
                "harness_session_id": format!("session-{index}"),
                "usage": {
                    "total": { "input": 1000, "output": 200 },
                    "cost_usd": cost,
                    "conductor_cost_usd": 0.01
                }
            })
        })
        .collect();
    serde_json::from_value(serde_json::json!({
        "positions": positions,
        "links": { "7": { "link": "position", "value": "plan #1" } },
        "default_position": "plan #1"
    }))
    .expect("a timeline")
}

fn workspace_header(branch: &str) -> narsor_engine::domain::WorkspaceHeader {
    narsor_engine::domain::WorkspaceHeader {
        name: "code".into(),
        repo: "narsor".into(),
        branch: Some(branch.into()),
        pr: Some("42".into()),
        ..Default::default()
    }
}

/// The task's runner reports a finished run with `timeline` and `branch`.
fn report_finished_run(
    fx: &Fixture,
    id: &str,
    timeline: narsor_protocol::api::Timeline,
    branch: &str,
) {
    let record = fx.control.task(&task(id)).unwrap();
    let launch_generation = launch_generation_of(&record);
    let mut snapshot = safe_point_snapshot(
        record
            .runner
            .as_ref()
            .map_or(1, |runner| runner.snapshot.snapshot_sequence + 1),
    );
    snapshot.execution_status = ExecutionStatus::Completed;
    snapshot.execution_cursor.execution_id = Some("exec-1".into());
    snapshot.execution_cursor.current_state = Some("completed".into());
    snapshot.timeline = Some(timeline);
    snapshot.workspaces = vec![workspace_header(branch)];
    fx.control
        .record_runner_snapshot(
            &task(id),
            &format!("pod-g{launch_generation}"),
            launch_generation,
            snapshot,
        )
        .expect("runner snapshot");
}

/// A workflow that ends in `completed` or, by choice, in `cancelled`.
const TWO_ENDS: &str = r#"
schema: v2
name: two-ends
version: 1
states:
  work:
    action: { type: script, command: "true" }
    exit: { next: check }
  check:
    action: { type: script, command: "true" }
    choices:
      passed: { next: completed }
      dropped: { next: cancelled }
  completed: {}
  cancelled: {}
terminal_states: { completed: completed, cancelled: cancelled }
"#;

/// A workflow whose terminal state is given in the list form: no status.
const LIST_END: &str = r#"
schema: v2
name: list-end
version: 1
states:
  work:
    action:
      type: script
      command: "true"
    choices:
      success: { next: done }
  done:
    description: finished
terminal_states: { done: completed }
"#;

/// Creates task `id` sealed with the workflow `yaml` and drives it to
/// `Running` through the controller holding `lease`.
fn running_with_workflow(fx: &Fixture, id: &str, yaml: &str, lease: &BackendLease) {
    create_with_workflow(fx, id, yaml);
    fx.observe(id, lease, Observation::StartAccepted).unwrap();
    fx.observe(id, lease, Observation::RunnerReady).unwrap();
}

/// The task's runner reports `status` in the workflow state `state`.
fn report_at(fx: &Fixture, id: &str, status: ExecutionStatus, state: &str) {
    let record = fx.control.task(&task(id)).unwrap();
    let launch_generation = launch_generation_of(&record);
    let mut snapshot = safe_point_snapshot(
        record
            .runner
            .as_ref()
            .map_or(1, |runner| runner.snapshot.snapshot_sequence + 1),
    );
    snapshot.execution_status = status;
    snapshot.execution_cursor.execution_id = Some("exec-1".into());
    snapshot.execution_cursor.current_state = Some(state.into());
    fx.control
        .record_runner_snapshot(
            &task(id),
            &format!("pod-g{launch_generation}"),
            launch_generation,
            snapshot,
        )
        .expect("runner snapshot");
}

fn outcome_of(fx: &Fixture, id: &str) -> Option<TaskOutcome> {
    fx.control.task(&task(id)).unwrap().outcome
}

fn terminal(state: &str, status: TerminalStatus) -> Option<TaskOutcome> {
    Some(TaskOutcome::Terminal {
        state: state.into(),
        status,
    })
}

#[test]
fn the_outcome_follows_the_latest_end_and_the_archive_freezes_it() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    running_with_workflow(&fx, "task-1", TWO_ENDS, &lease);

    report_at(&fx, "task-1", ExecutionStatus::Running, "work");
    assert_eq!(outcome_of(&fx, "task-1"), None, "no end yet");
    report_at(&fx, "task-1", ExecutionStatus::Cancelled, "cancelled");
    assert_eq!(
        outcome_of(&fx, "task-1"),
        terminal("cancelled", TerminalStatus::Cancelled)
    );

    // Sent back to a step, the task ends again: the latest end wins.
    report_at(&fx, "task-1", ExecutionStatus::Running, "check");
    report_at(&fx, "task-1", ExecutionStatus::Completed, "completed");
    fx.command("task-1", OwnerCommand::Archive, "archive-1");
    // A report accepted while the task is archiving changes nothing.
    report_at(&fx, "task-1", ExecutionStatus::Cancelled, "cancelled");

    assert_eq!(
        outcome_of(&fx, "task-1"),
        terminal("completed", TerminalStatus::Completed)
    );
}

#[test]
fn a_task_archived_without_an_outcome_gets_one_from_where_its_run_stood() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    // Ended before the outcome was kept: its record has none.
    running_with_workflow(&fx, "ended", LIST_END, &lease);
    report_at(&fx, "ended", ExecutionStatus::Completed, "done");
    rewrite_stored(&fx, "ended", |record| {
        record.remove("outcome");
    });
    // Paused by its owner short of the end.
    running_with_workflow(&fx, "paused", LIST_END, &lease);
    report_at(&fx, "paused", ExecutionStatus::Running, "work");
    fx.command("paused", OwnerCommand::Pause, "pause-1");
    report_at(&fx, "paused", ExecutionStatus::Running, "work");
    let generation = fx.control.task(&task("paused")).unwrap().generation;
    fx.control
        .report(report(
            "paused",
            &lease,
            generation,
            Observation::PausedAtSafePoint,
            None,
        ))
        .unwrap();
    assert_eq!(outcome_of(&fx, "ended"), None);
    assert_eq!(
        fx.control.task(&task("paused")).unwrap().runner_state,
        RunnerState::Stopped
    );

    fx.command("ended", OwnerCommand::Archive, "archive-1");
    fx.command("paused", OwnerCommand::Archive, "archive-1");

    assert_eq!(
        outcome_of(&fx, "ended"),
        terminal("done", TerminalStatus::Completed),
        "the terminal state first, with `completed` for the list form"
    );
    assert_eq!(
        outcome_of(&fx, "paused"),
        Some(TaskOutcome::Stopped {
            state: Some("work".into())
        })
    );
}

/// The workflow of [`archive_freezes_the_step_headers_and_no_later_report_changes_them`]:
/// three agent steps that end in the terminal state `completed`.
const THREE_STEPS: &str = r#"
schema: v2
name: three-steps
version: 1
states:
  plan:
    action: { type: script, command: "true" }
    exit: { next: implement }
  implement:
    action: { type: script, command: "true" }
    exit: { next: review }
  review:
    action: { type: script, command: "true" }
    exit: { next: completed }
  completed: {}
terminal_states: { completed: completed }
"#;

#[test]
fn archive_freezes_the_step_headers_and_no_later_report_changes_them() {
    // The whole flow (D80): the run completes in a terminal state, the owner
    // archives it through the offer, a later runner report arrives, and the
    // timeline read still returns the frozen step rows with their cost.
    let fx = Fixture::new();
    let definition = narsor_engine::workflow::load_from_str(THREE_STEPS).unwrap();
    let spec = TaskLaunchSpec::new(
        definition.id.clone(),
        definition.version,
        serde_json::json!({}),
        git_workspace(),
        narsor_engine::domain::ResolvedEnvironment::harness_only("claude-code"),
        narsor_engine::domain::ResourceProfile::new(1000, 2048),
    )
    .with_definition(&definition)
    .unwrap();
    let owner = OwnerRef::new("oidc:https://issuer|artur");
    fx.control
        .create_task(NewTask::new(task("task-1"), owner.clone(), spec))
        .unwrap();
    let lease = fx.lease("controller-a");
    fx.observe("task-1", &lease, Observation::StartAccepted)
        .unwrap();
    fx.observe("task-1", &lease, Observation::RunnerReady)
        .unwrap();
    let service = narsor_engine::controller_protocol::ProtocolService::new(
        fx.reopen(),
        crate::environment_support::seeded_resolver(fx.root.path()),
    );
    let archive = |key: &str| {
        service
            .command(
                &owner,
                "task-1",
                narsor_engine::controller_protocol::OwnerCommandRequest {
                    command: OwnerCommand::Archive,
                    idempotency_key: key.into(),
                    expected_generation: None,
                    force: false,
                },
            )
            .expect("the owner's archive")
    };
    let steps = [("plan", 0.25), ("implement", 1.5), ("review", 0.75)];
    report_finished_run(&fx, "task-1", reported_timeline(&steps), "feat/x");

    archive("archive-1");
    // A report still accepted while the task is archiving, and a repeated
    // archive, leave the frozen copy as it was.
    report_finished_run(
        &fx,
        "task-1",
        reported_timeline(&[("other", 9.0)]),
        "feat/y",
    );
    archive("archive-2");

    let record = fx.control.task(&task("task-1")).unwrap();
    assert!(record.runner_state.is_archival());
    let last_reported = &record.runner.as_ref().unwrap().snapshot;
    assert_eq!(last_reported.workspaces, vec![workspace_header("feat/y")]);
    let frozen = record.archived_run.as_ref().expect("a frozen run");
    assert_eq!(frozen.workspaces, vec![workspace_header("feat/x")]);
    assert_eq!(
        narsor_engine::controller_protocol::service::task_workspaces(&record)[0]
            .branch
            .as_deref(),
        Some("feat/x")
    );
    let served = service
        .timeline(&owner, "task-1")
        .expect("the timeline read");
    let timeline = served.timeline.as_ref().expect("the frozen timeline");
    assert_eq!(Some(timeline), frozen.timeline.as_ref());
    let reported = reported_timeline(&steps);
    assert_eq!(timeline.positions.len(), 3);
    assert!(timeline.links.is_empty());
    for (frozen, reported) in timeline.positions.iter().zip(&reported.positions) {
        assert_eq!(frozen.label, reported.label);
        assert_eq!(frozen.status, reported.status);
        assert_eq!(
            (frozen.started_at, frozen.ended_at),
            (reported.started_at, reported.ended_at)
        );
        assert_eq!(
            (&frozen.harness, &frozen.model, &frozen.effort),
            (&reported.harness, &reported.model, &reported.effort)
        );
        assert_eq!(frozen.usage, reported.usage);
        assert!(frozen.attempt_ids().is_empty(), "{frozen:?}");
        assert_eq!(frozen.resumed_harness_session, None);
        assert_eq!(frozen.harness_session_id, None);
        assert!(matches!(
            frozen.conversation,
            narsor_protocol::api::ConversationState::NotCreated { .. }
        ));
    }
}

#[test]
fn archiving_a_task_whose_runner_never_reported_freezes_nothing() {
    let fx = Fixture::new();
    fx.create("task-1");

    let record = fx.command("task-1", OwnerCommand::Archive, "archive-1");

    assert_eq!(record.runner_state, RunnerState::Archived);
    assert_eq!(record.archived_run, None);
}

#[test]
fn creating_a_task_is_idempotent_but_a_different_request_conflicts() {
    let fx = Fixture::new();
    let created = fx.create("task-1");
    assert_eq!(fx.create("task-1"), created);

    let different_spec = NewTask {
        launch_spec: TaskLaunchSpec::new(
            "implement-feature",
            3,
            serde_json::json!({ "feature": "something else" }),
            git_workspace(),
            narsor_engine::domain::ResolvedEnvironment::harness_only("claude-code"),
            narsor_engine::domain::ResourceProfile::new(1000, 2048),
        ),
        ..new_task("task-1")
    };
    let conflicting = [
        different_spec,
        NewTask {
            owner: OwnerRef::new("someone-else"),
            ..new_task("task-1")
        },
    ];
    for request in conflicting {
        let error = fx.control.create_task(request).unwrap_err();
        assert!(matches!(error, OrchestrationError::TaskConflict(_)));
    }

    let mut tampered = new_task("task-2");
    tampered.launch_spec.inputs = serde_json::json!({ "feature": "tampered" });
    let error = fx.control.create_task(tampered).unwrap_err();
    assert!(matches!(error, OrchestrationError::InvalidLaunchSpec(_)));
    assert_eq!(fx.control.list_tasks().unwrap(), vec![created]);
}

#[test]
fn unsafe_identifiers_are_refused_before_any_path_is_built() {
    for bad in ["", "..", ".hidden", "a/b", "a b", &"x".repeat(129)] {
        assert!(TaskId::parse(bad).is_err(), "{bad:?} must be refused");
    }
    let parsed: Result<TaskId, _> = serde_json::from_str("\"../escape\"");
    assert!(parsed.is_err(), "deserialization validates too");
}

#[test]
fn a_reconnect_cannot_bootstrap_a_second_runner_on_initialized_task_storage() {
    let fx = Fixture::new();
    fx.create("task-1");
    let storage_root = TempRoot::new();
    let task_storage = ExecutionStore::new(storage_root.path());

    assert!(fx
        .control
        .bootstrap_task_storage(&task("task-1"), &task_storage)
        .unwrap());
    assert!(
        !fx.control
            .bootstrap_task_storage(&task("task-1"), &task_storage)
            .unwrap(),
        "the identical spec is already there: reconcile, do not bootstrap"
    );
    assert_eq!(
        task_storage.load_task_launch_spec(&task("task-1")).unwrap(),
        Some(launch_spec())
    );

    fx.command("task-1", OwnerCommand::Archive, "archive");
    let error = fx
        .control
        .bootstrap_task_storage(&task("task-1"), &task_storage)
        .unwrap_err();
    assert!(matches!(error, OrchestrationError::IllegalCommand { .. }));
}

#[test]
fn concurrent_mutations_from_threads_serialize_without_lost_updates() {
    let fx = Fixture::new();
    // Archiving, not archived: an archived task's log is cut.
    let lease = fx.lease("controller-a");
    let running = fx.running("task-1", &lease);
    fx.command("task-1", OwnerCommand::Archive, "archive-0");

    const THREADS: usize = 8;
    const PER_THREAD: usize = 10;
    std::thread::scope(|scope| {
        for thread in 0..THREADS {
            // Each thread its own handle, as separate requests would have.
            let control = fx.reopen();
            scope.spawn(move || {
                for index in 0..PER_THREAD {
                    control
                        .command(
                            &task("task-1"),
                            CommandRequest::new(
                                OwnerCommand::Archive,
                                format!("archive-{thread}-{index}"),
                            ),
                        )
                        .expect("concurrent archive");
                }
            });
        }
    });

    let record = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(record.commands.len(), 1 + THREADS * PER_THREAD);
    assert_eq!(
        record.revision,
        running.revision + 1 + (THREADS * PER_THREAD) as u64
    );
    let events = fx.control.events_since(&task("task-1"), 0).unwrap();
    let sequences: Vec<u64> = events.iter().map(|event| event.sequence).collect();
    assert_eq!(sequences, (1..=record.revision).collect::<Vec<_>>());
}

#[test]
fn concurrent_creations_get_distinct_queue_sequences() {
    let fx = Fixture::new();
    std::thread::scope(|scope| {
        for index in 0..8 {
            let control = fx.reopen();
            scope.spawn(move || {
                control
                    .create_task(new_task(&format!("task-{index}")))
                    .expect("create");
            });
        }
    });
    let sequences: Vec<u64> = fx
        .control
        .list_tasks()
        .unwrap()
        .iter()
        .map(|task| task.queue_sequence)
        .collect();
    assert_eq!(sequences, (1..=8).collect::<Vec<_>>());
}

#[test]
fn listing_returns_the_active_tasks_in_creation_order_and_the_archive_the_archived_ones() {
    let fx = Fixture::new();
    for id in ["zeta", "alpha", "mid"] {
        fx.create(id);
    }
    fx.command("alpha", OwnerCommand::Archive, "archive");
    // A directory without a record is debris, not a task.
    fs::create_dir_all(fx.root.paths().orchestration_task_dir("debris")).unwrap();

    let listed: Vec<(String, RunnerState)> = fx
        .control
        .list_tasks()
        .unwrap()
        .into_iter()
        .map(|task| (task.task_id.to_string(), task.runner_state))
        .collect();
    let archived: Vec<String> = fx
        .control
        .store()
        .archived_records()
        .unwrap()
        .into_iter()
        .map(|record| record.task_id.to_string())
        .collect();
    assert_eq!(
        listed,
        [
            ("zeta".to_string(), RunnerState::Queued),
            ("mid".to_string(), RunnerState::Queued),
        ]
    );
    assert_eq!(archived, ["alpha"]);
    assert_eq!(
        fx.control.task(&task("alpha")).unwrap().runner_state,
        RunnerState::Archived
    );
}

#[test]
fn the_event_log_is_monotonic_and_survives_reopening() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    fx.command("task-1", OwnerCommand::Pause, "pause-1");

    let reopened = fx.reopen();
    let all = reopened.events_since(&task("task-1"), 0).unwrap();
    let sequences: Vec<u64> = all.iter().map(|event| event.sequence).collect();
    // Created, admitted (U10), start accepted, runner ready, pause.
    assert_eq!(sequences, [1, 2, 3, 4, 5]);
    assert_eq!(
        all.last().unwrap().kind,
        TaskEventKind::OwnerCommandAccepted {
            command: OwnerCommand::Pause,
            idempotency_key: "pause-1".to_string(),
        }
    );

    let tail = reopened.events_since(&task("task-1"), 2).unwrap();
    assert_eq!(tail, all[2..]);
    assert!(reopened
        .events_since(&task("task-1"), 5)
        .unwrap()
        .is_empty());

    fx.acknowledge_safe_point("task-1");
    let generation = reopened.task(&task("task-1")).unwrap().generation;
    reopened
        .report(report(
            "task-1",
            &lease,
            generation,
            Observation::PausedAtSafePoint,
            None,
        ))
        .expect("a reopened handle keeps appending");
    // The runner's safe point is sequence 6, the pause completing 7.
    let next = fx.control.events_since(&task("task-1"), 5).unwrap();
    let sequences: Vec<u64> = next.iter().map(|event| event.sequence).collect();
    assert_eq!(sequences, [6, 7]);
}

#[test]
fn a_pause_completes_only_after_the_runner_acknowledged_a_safe_point() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    let pausing = fx.command("task-1", OwnerCommand::Pause, "pause-1");

    // Straight to the control plane, without the protocol service in front:
    // an in-process adapter is held to the same rule (KTD2).
    let refused = fx
        .control
        .report(report(
            "task-1",
            &lease,
            pausing.generation,
            Observation::PausedAtSafePoint,
            None,
        ))
        .unwrap_err();
    assert!(
        matches!(refused, OrchestrationError::SafePointNotAcknowledged { generation, .. } if generation == pausing.generation),
        "{refused:?}"
    );
    assert_eq!(
        fx.control.task(&task("task-1")).unwrap().runner_state,
        RunnerState::PauseRequested
    );

    fx.acknowledge_safe_point("task-1");
    let paused = fx
        .control
        .report(report(
            "task-1",
            &lease,
            pausing.generation,
            Observation::PausedAtSafePoint,
            None,
        ))
        .expect("acknowledged pause");
    assert_eq!(paused.task.runner_state, RunnerState::Stopped);
}

#[test]
fn recovery_repairs_an_unpublished_event_and_removes_orphaned_temp_files() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    let paths = fx.root.paths();

    // Crash after the record committed revision 3 but before its event was
    // appended: the log is one behind.
    let record = fx.control.task(&task("task-1")).unwrap();
    fs::remove_file(paths.orchestration_task_event_file("task-1", record.revision)).unwrap();
    let replayed = fx.control.events_since(&task("task-1"), 0).unwrap();
    assert_eq!(
        replayed.len() as u64,
        record.revision,
        "readers never skip it"
    );

    // Crash mid-write: torn temporary files next to every kind of record.
    let torn = [
        temp_path_for(&paths.orchestration_task_file("task-1")),
        temp_path_for(&paths.orchestration_task_event_file("task-1", 9)),
        temp_path_for(&paths.controller_lease_file()),
    ];
    for path in &torn {
        fs::write(path, b"{\"half\":").unwrap();
    }
    assert_eq!(fx.control.task(&task("task-1")).unwrap(), record);

    let recovery = fx.reopen().recover().unwrap();
    assert_eq!(recovery.removed_temp_files.len(), torn.len());
    assert_eq!(
        recovery.republished_events,
        vec![(task("task-1"), record.revision)]
    );
    for path in &torn {
        assert!(!path.exists());
    }
    assert!(paths
        .orchestration_task_event_file("task-1", record.revision)
        .exists());
    // The task was created before Phase B: the server assembled it.
    assert_eq!(recovery.server_assembled_tasks, 1);
    assert_eq!(
        fx.control.recover().unwrap(),
        narsor_engine::orchestration::OrchestrationRecovery {
            server_assembled_tasks: 1,
            ..Default::default()
        }
    );
}

/// The sequences of the event files of `id`, ascending.
fn logged_sequences(fx: &Fixture, id: &str) -> Vec<u64> {
    let mut sequences: Vec<u64> =
        fs::read_dir(fx.control.store().task_dir(&task(id)).join("events"))
            .unwrap()
            .filter_map(|entry| {
                let name = entry.unwrap().file_name();
                narsor_engine::persistence::paths::parse_event_file_name(name.to_str()?)
            })
            .collect();
    sequences.sort_unstable();
    sequences
}

#[test]
fn archiving_a_task_deletes_its_old_events_and_keeps_the_log_readable() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    fx.command("task-1", OwnerCommand::Archive, "archive-1");
    assert!(
        logged_sequences(&fx, "task-1").len() > 1,
        "an archiving task still has its history"
    );

    let archived = fx
        .observe("task-1", &lease, Observation::ResourcesDeleted)
        .unwrap();

    assert_eq!(archived.runner_state, RunnerState::Archived);
    assert_eq!(logged_sequences(&fx, "task-1"), vec![archived.revision]);
    let events = fx.reopen().events_since(&task("task-1"), 0).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].sequence, archived.revision);
    assert!(fx
        .control
        .events_since(&task("task-1"), archived.revision)
        .unwrap()
        .is_empty());
}

#[test]
fn startup_deletes_the_old_events_of_a_task_archived_before_the_log_was_cut() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    let dir = fx.root.paths().orchestration_task_events_dir("task-1");
    let before: Vec<(PathBuf, Vec<u8>)> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    fx.command("task-1", OwnerCommand::Archive, "archive-1");
    let archived = fx
        .observe("task-1", &lease, Observation::ResourcesDeleted)
        .unwrap();
    // The task and its log as an earlier build left them: in the folder of
    // active tasks, every event still there.
    archived_by_an_earlier_build(&fx, "task-1");
    for (path, bytes) in &before {
        fs::write(path, bytes).unwrap();
    }
    assert!(logged_sequences(&fx, "task-1").len() > 1);

    let recovery = fx.reopen().recover().unwrap();

    assert_eq!(recovery.pruned_event_logs.len(), 1);
    assert_eq!(recovery.pruned_event_logs[0].0, task("task-1"));
    assert_eq!(logged_sequences(&fx, "task-1"), vec![archived.revision]);
    assert!(fx.reopen().recover().unwrap().pruned_event_logs.is_empty());
}

#[test]
fn a_live_task_with_a_hole_at_the_head_of_its_log_is_still_refused() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    fs::remove_file(fx.root.paths().orchestration_task_event_file("task-1", 1)).unwrap();

    assert!(fx.control.events_since(&task("task-1"), 0).is_err());
}

#[test]
fn a_mutation_after_an_interrupted_publish_keeps_the_log_gapless() {
    let fx = Fixture::new();
    fx.create("task-1");
    let lease = fx.lease("controller-a");
    fx.observe("task-1", &lease, Observation::StartAccepted)
        .unwrap();
    // Created (1), admitted (2), start accepted (3): lose the last publish.
    fs::remove_file(fx.root.paths().orchestration_task_event_file("task-1", 3)).unwrap();

    fx.observe("task-1", &lease, Observation::RunnerReady)
        .unwrap();
    let sequences: Vec<u64> = fx
        .control
        .events_since(&task("task-1"), 0)
        .unwrap()
        .iter()
        .map(|event| event.sequence)
        .collect();
    assert_eq!(sequences, [1, 2, 3, 4]);
}

#[test]
fn an_unknown_task_is_reported_as_not_found_without_creating_debris() {
    let fx = Fixture::new();
    let error = fx
        .control
        .command(
            &task("missing"),
            CommandRequest::new(OwnerCommand::Archive, "archive"),
        )
        .unwrap_err();
    assert!(matches!(error, OrchestrationError::TaskNotFound(_)));
    assert!(!fx.root.paths().orchestration_task_dir("missing").exists());
    let error = fx.control.events_since(&task("missing"), 0).unwrap_err();
    assert!(matches!(error, OrchestrationError::TaskNotFound(_)));
}

#[test]
fn reading_the_event_log_while_a_writer_appends_never_sees_a_gap() {
    let fx = Fixture::new();
    // Archiving, not archived: an archived task's log is cut.
    let lease = fx.lease("controller-a");
    let running = fx.running("task-1", &lease);
    let last = running.revision + 1 + 50;
    fx.command("task-1", OwnerCommand::Archive, "archive-0");

    std::thread::scope(|scope| {
        let writer = fx.reopen();
        scope.spawn(move || {
            for index in 0..50 {
                writer
                    .command(
                        &task("task-1"),
                        CommandRequest::new(OwnerCommand::Archive, format!("concurrent-{index}")),
                    )
                    .expect("archive");
            }
        });
        let reader = fx.reopen();
        scope.spawn(move || {
            let mut cursor = 0;
            while cursor < last {
                for event in reader.events_since(&task("task-1"), cursor).expect("read") {
                    assert_eq!(event.sequence, cursor + 1, "cursor replay is gapless");
                    cursor = event.sequence;
                }
            }
        });
    });
}

#[test]
fn reading_the_event_log_while_the_task_is_archived_never_fails() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    fx.command("task-1", OwnerCommand::Archive, "archive-0");
    let done = std::sync::atomic::AtomicBool::new(false);

    /// Sets the flag when the writer ends, also by a panic, so the reader
    /// stops and the scope shows the panic instead of hanging.
    struct StopReader<'a>(&'a std::sync::atomic::AtomicBool);
    impl Drop for StopReader<'_> {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    std::thread::scope(|scope| {
        let reader = fx.reopen();
        let done = &done;
        let reading = scope.spawn(move || {
            // At least one read after the writer finished, so the archived
            // state is read too, not only the states before it.
            let mut after_done = false;
            while !after_done {
                after_done = done.load(std::sync::atomic::Ordering::SeqCst);
                reader
                    .events_since(&task("task-1"), 0)
                    .expect("a read during the archive never fails");
            }
        });
        let writer = fx.reopen();
        let lease = &lease;
        scope.spawn(move || {
            let _stop_reader = StopReader(done);
            let record = writer.task(&task("task-1")).unwrap();
            writer
                .report(report(
                    "task-1",
                    lease,
                    record.generation,
                    Observation::ResourcesDeleted,
                    None,
                ))
                .expect("archive");
            for index in 0..50 {
                writer
                    .command(
                        &task("task-1"),
                        CommandRequest::new(OwnerCommand::Archive, format!("repeat-{index}")),
                    )
                    .expect("repeat archive");
            }
        });
        reading.join().unwrap();
    });

    let archived = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(archived.runner_state, RunnerState::Archived);
    let events = fx.control.events_since(&task("task-1"), 0).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].sequence, archived.revision);
}

// ---------------------------------------------------------------------------
// Admission by backend capacity (U10)
// ---------------------------------------------------------------------------

fn limit(slots: u32) -> SchedulingPolicy {
    SchedulingPolicy {
        max_concurrent_tasks: Some(slots),
        ..SchedulingPolicy::default()
    }
}

fn reason(fx: &Fixture, id: &str) -> Option<QueueReason> {
    fx.control
        .task(&task(id))
        .unwrap()
        .queue
        .map(|queue| queue.reason)
}

/// The ids of the tasks in queue order, as the control plane lists them.
fn queue_order(fx: &Fixture) -> Vec<String> {
    fx.control
        .list_tasks()
        .unwrap()
        .into_iter()
        .map(|task| task.task_id.to_string())
        .collect()
}

fn move_to(
    fx: &Fixture,
    id: &str,
    target: MoveTarget,
) -> Result<(TaskRecord, bool), OrchestrationError> {
    fx.control.move_task(&task(id), &target, None)
}

fn before(id: &str) -> MoveTarget {
    MoveTarget::Before(task(id))
}

fn after(id: &str) -> MoveTarget {
    MoveTarget::After(task(id))
}

/// Rewrites a task's record on disk the way a version 1 build stored it: a
/// `priority`, no position key.
fn downgrade_to_v1(fx: &Fixture, id: &str, priority: i32) {
    rewrite_stored(fx, id, |record| {
        record.insert("record_version".into(), 1.into());
        record.remove("position_key");
        record.insert("priority".into(), priority.into());
    });
}

/// Puts the archived task `id` back where a build before the archive folder
/// kept it: in the folder of active tasks, with no header.
fn archived_by_an_earlier_build(fx: &Fixture, id: &str) {
    let paths = fx.root.paths();
    fs::rename(
        paths.orchestration_archived_task_dir(id),
        paths.orchestration_task_dir(id),
    )
    .unwrap();
    fs::remove_dir_all(paths.orchestration_archive_headers_dir()).unwrap();
}

/// Rewrites a task's record on disk the way a version 2 build stored it: a
/// dense `rank`, no position key.
fn downgrade_to_v2(fx: &Fixture, id: &str, rank: u32) {
    rewrite_stored(fx, id, |record| {
        record.insert("record_version".into(), 2.into());
        record.remove("position_key");
        record.insert("rank".into(), rank.into());
    });
}

fn rewrite_stored(
    fx: &Fixture,
    id: &str,
    change: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) {
    let path = fx.root.paths().orchestration_task_file(id);
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    change(value.as_object_mut().unwrap());
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
}

/// The stored JSON of a task's record.
fn stored_json(fx: &Fixture, id: &str) -> serde_json::Value {
    let path = fx.root.paths().orchestration_task_file(id);
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// The tasks that are not archived, in queue order.
fn live_order(fx: &Fixture) -> Vec<String> {
    fx.control
        .list_tasks()
        .unwrap()
        .into_iter()
        .filter(|task| task.runner_state != RunnerState::Archived)
        .map(|task| task.task_id.to_string())
        .collect()
}

/// Creates the tasks `ids` one second apart, so their keys have room
/// between them.
fn create_spaced(fx: &Fixture, ids: &[&str]) {
    for id in ids {
        fx.create(id);
        fx.clock.advance(Duration::seconds(1));
    }
}

/// Reports straight to the control plane, without the fixture's admission.
fn report_now(
    fx: &Fixture,
    id: &str,
    lease: &BackendLease,
    observation: Observation,
) -> Result<TaskRecord, OrchestrationError> {
    let generation = fx.control.task(&task(id)).unwrap().generation;
    fx.control
        .report(report(id, lease, generation, observation, None))
        .map(|outcome| outcome.task)
}

#[test]
fn a_controller_cannot_start_a_task_the_scheduler_did_not_admit() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.create("task-1");

    let refused = report_now(&fx, "task-1", &lease, Observation::StartAccepted).unwrap_err();
    assert!(matches!(refused, OrchestrationError::NotAdmitted(_)));
    assert_eq!(fx.control.task(&task("task-1")).unwrap().revision, 1);

    assert_eq!(fx.control.schedule(&limit(1)).unwrap(), [task("task-1")]);
    assert_eq!(reason(&fx, "task-1"), Some(QueueReason::Admitted));
    let started = report_now(&fx, "task-1", &lease, Observation::StartAccepted).unwrap();
    assert_eq!(started.runner_state, RunnerState::Provisioning);
    // Leaving the queue drops the reservation: the runner_state holds the slot.
    assert_eq!(started.reservation, None);
    assert_eq!(started.queue, None);
    assert_eq!(fx.control.total_capacity_in_use().unwrap(), 1);
}

#[test]
fn the_tasks_of_every_owner_share_one_queue_and_one_slot_budget() {
    let fx = Fixture::new();
    fx.lease("controller-a");
    fx.create("task-a");
    fx.clock.advance(Duration::seconds(1));
    fx.control
        .create_task(NewTask::new(
            task("task-b"),
            OwnerRef::new("oidc:https://issuer|someone-else"),
            launch_spec(),
        ))
        .unwrap();

    fx.control.schedule(&limit(1)).unwrap();

    assert_eq!(reason(&fx, "task-a"), Some(QueueReason::Admitted));
    let waiting = QueueReason::WaitingForCapacity {
        position: 1,
        running: 1,
        limit: 1,
    };
    assert_eq!(reason(&fx, "task-b"), Some(waiting));
    assert_eq!(fx.control.total_capacity_in_use().unwrap(), 1);

    // A move reorders the one queue; the admitted task keeps its slot.
    move_to(&fx, "task-b", MoveTarget::Top).unwrap();
    fx.control.schedule(&limit(1)).unwrap();
    assert_eq!(queue_order(&fx), ["task-b", "task-a"]);
    assert_eq!(reason(&fx, "task-a"), Some(QueueReason::Admitted));
    assert_eq!(fx.control.total_capacity_in_use().unwrap(), 1);
}

#[test]
fn at_capacity_rank_orders_the_waiting_and_a_move_reorders_them_without_preemption() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.create("running");
    fx.control.schedule(&limit(1)).unwrap();
    report_now(&fx, "running", &lease, Observation::StartAccepted).unwrap();
    report_now(&fx, "running", &lease, Observation::RunnerReady).unwrap();

    fx.create("first");
    fx.create("second");
    fx.create("third");
    fx.control.schedule(&limit(1)).unwrap();

    let waiting = |position| QueueReason::WaitingForCapacity {
        position,
        running: 1,
        limit: 1,
    };
    assert_eq!(reason(&fx, "first"), Some(waiting(1)));
    assert_eq!(reason(&fx, "second"), Some(waiting(2)));
    assert_eq!(reason(&fx, "third"), Some(waiting(3)));
    // A full backend never stops what runs (R11).
    let running = fx.control.task(&task("running")).unwrap();
    assert_eq!(running.runner_state, RunnerState::Running);
    assert_eq!(running.generation, 1);

    // A repeated pass over an unchanged backend writes nothing.
    assert!(fx.control.schedule(&limit(1)).unwrap().is_empty());

    // Moving the last task to the top puts it at the front of the waiting.
    let (_, changed) = move_to(&fx, "third", MoveTarget::Top).expect("move");
    assert!(changed);
    fx.control.schedule(&limit(1)).unwrap();
    assert_eq!(reason(&fx, "third"), Some(waiting(1)));
    assert_eq!(reason(&fx, "first"), Some(waiting(2)));
    assert_eq!(reason(&fx, "second"), Some(waiting(3)));

    // One more slot: exactly the first in line is admitted.
    let admitted = fx.control.schedule(&limit(2)).unwrap();
    assert!(admitted.contains(&task("third")));
    assert_eq!(reason(&fx, "third"), Some(QueueReason::Admitted));
    assert_eq!(
        reason(&fx, "first"),
        Some(QueueReason::WaitingForCapacity {
            position: 1,
            running: 2,
            limit: 2,
        })
    );

    // Lowering the limit again takes the reservation back: nothing started
    // on it, and the task keeps its place in the queue.
    fx.control.schedule(&limit(1)).unwrap();
    assert_eq!(
        reason(&fx, "third"),
        Some(QueueReason::WaitingForCapacity {
            position: 1,
            running: 1,
            limit: 1,
        })
    );
    assert!(fx
        .control
        .task(&task("third"))
        .unwrap()
        .reservation
        .is_none());
    assert_eq!(fx.control.total_capacity_in_use().unwrap(), 1);
    assert!(matches!(
        report_now(&fx, "first", &lease, Observation::StartAccepted),
        Err(OrchestrationError::NotAdmitted(_))
    ));
}

#[test]
fn an_offline_controller_withholds_capacity_but_keeps_granted_reservations() {
    let fx = Fixture::new();
    fx.create("task-1");
    fx.control.schedule(&limit(2)).unwrap();
    assert_eq!(reason(&fx, "task-1"), Some(QueueReason::ControllerOffline));

    let lease = fx.lease("controller-a");
    fx.control.schedule(&limit(2)).unwrap();
    assert_eq!(reason(&fx, "task-1"), Some(QueueReason::Admitted));

    // Revoking the controller expires its lease: the backend is offline.
    fx.control
        .revoke_lease("controller-a")
        .unwrap()
        .expect("held lease");
    fx.create("task-2");
    fx.control.schedule(&limit(2)).unwrap();
    assert_eq!(reason(&fx, "task-2"), Some(QueueReason::ControllerOffline));
    assert_eq!(reason(&fx, "task-1"), Some(QueueReason::Admitted));
    assert!(report_now(&fx, "task-1", &lease, Observation::StartAccepted).is_err());

    // A lease that merely ran out withholds capacity the same way.
    fx.lease("controller-b");
    fx.clock.advance(Duration::minutes(10));
    fx.control.schedule(&limit(2)).unwrap();
    assert_eq!(reason(&fx, "task-2"), Some(QueueReason::ControllerOffline));

    let lease = fx.lease("controller-b");
    fx.control.schedule(&limit(2)).unwrap();
    assert_eq!(reason(&fx, "task-2"), Some(QueueReason::Admitted));
    report_now(&fx, "task-1", &lease, Observation::StartAccepted).expect("first in line starts");
}

#[test]
fn which_lifecycles_hold_capacity() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    let in_use = || fx.control.total_capacity_in_use().unwrap();

    fx.create("task-1");
    assert_eq!(in_use(), 0, "an unadmitted task holds nothing");
    fx.running("task-1", &lease);
    assert_eq!(in_use(), 1);

    fx.command("task-1", OwnerCommand::Pause, "pause-1");
    assert_eq!(in_use(), 1, "pause requested: compute still exists");
    fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
        .unwrap();
    assert_eq!(in_use(), 0, "paused: compute removed at the safe point");

    fx.command("task-1", OwnerCommand::Resume, "resume-1");
    fx.observe(
        "task-1",
        &lease,
        Observation::WorkloadLost { state_known: true },
    )
    .unwrap();
    assert_eq!(in_use(), 1, "interrupted: a workload may still exist");
    fx.command("task-1", OwnerCommand::Archive, "archive-1");
    assert_eq!(in_use(), 1, "archiving: deletion not confirmed yet");
    fx.observe("task-1", &lease, Observation::ResourcesDeleted)
        .unwrap();
    assert_eq!(in_use(), 0, "archived");
}

#[test]
fn archive_releases_an_admitted_or_provisioning_task_deterministically() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    for id in ["admitted", "provisioning", "waiting"] {
        fx.create(id);
    }
    fx.control.schedule(&limit(2)).unwrap();
    report_now(&fx, "provisioning", &lease, Observation::StartAccepted).unwrap();
    assert_eq!(
        reason(&fx, "waiting"),
        Some(QueueReason::WaitingForCapacity {
            position: 1,
            running: 2,
            limit: 2,
        })
    );

    // An admitted task never accepted by a controller: archived at once,
    // its slot free for the next pass.
    let archived = fx.command("admitted", OwnerCommand::Archive, "archive-a");
    assert_eq!(archived.runner_state, RunnerState::Archived);
    assert_eq!(archived.reservation, None);
    fx.control.schedule(&limit(2)).unwrap();
    assert_eq!(reason(&fx, "waiting"), Some(QueueReason::Admitted));

    // Cancelled provisioning holds its slot until deletion is confirmed.
    fx.command("provisioning", OwnerCommand::Archive, "archive-p");
    fx.create("next");
    fx.control.schedule(&limit(2)).unwrap();
    assert!(matches!(
        reason(&fx, "next"),
        Some(QueueReason::WaitingForCapacity { running: 2, .. })
    ));
    fx.observe("provisioning", &lease, Observation::ResourcesDeleted)
        .unwrap();
    fx.control.schedule(&limit(2)).unwrap();
    assert_eq!(reason(&fx, "next"), Some(QueueReason::Admitted));
}

#[test]
fn concurrent_creation_and_admission_never_exceed_the_limit() {
    let fx = Fixture::new();
    fx.lease("controller-a");
    std::thread::scope(|scope| {
        for index in 0..12 {
            let control = fx.reopen();
            scope.spawn(move || {
                control
                    .create_task(new_task(&format!("task-{index}")))
                    .expect("create");
                control.schedule(&limit(3)).expect("schedule");
            });
        }
    });
    let tasks = fx.control.list_tasks().unwrap();
    let admitted: Vec<u64> = tasks
        .iter()
        .filter(|task| task.reservation.is_some())
        .map(|task| task.queue_sequence)
        .collect();
    assert_eq!(admitted.len(), 3, "{admitted:?}");
    assert_eq!(fx.control.total_capacity_in_use().unwrap(), 3);
}

#[test]
fn a_schedule_racing_a_lowered_limit_leaves_the_slots_within_the_new_limit() {
    use std::sync::atomic::{AtomicU32, Ordering};

    let fx = Fixture::new();
    fx.lease("controller-a");
    for index in 0..10 {
        fx.create(&format!("task-{index}"));
    }
    let current = AtomicU32::new(5);
    std::thread::scope(|scope| {
        for _ in 0..6 {
            let control = fx.reopen();
            let current = &current;
            scope.spawn(move || {
                control
                    .schedule_with(|| limit(current.load(Ordering::SeqCst)))
                    .expect("schedule");
            });
        }
        let control = fx.reopen();
        let current = &current;
        scope.spawn(move || {
            current.store(2, Ordering::SeqCst);
            control
                .schedule_with(|| limit(current.load(Ordering::SeqCst)))
                .expect("schedule");
        });
    });
    assert_eq!(
        fx.control.total_capacity_in_use().unwrap(),
        2,
        "no task is admitted above the lowered limit"
    );
}

#[test]
fn a_move_places_a_queued_task_before_after_at_the_top_or_at_the_bottom() {
    let fx = Fixture::new();
    for id in ["a", "b", "c"] {
        fx.create(id);
    }
    assert_eq!(queue_order(&fx), ["a", "b", "c"]);

    let (record, changed) = move_to(&fx, "c", MoveTarget::Top).unwrap();
    assert!(changed);
    assert_eq!(record.generation, 1);
    assert_eq!(queue_order(&fx), ["c", "a", "b"]);
    assert_eq!(
        record.last_event.kind,
        TaskEventKind::Moved {
            rank: 1,
            order: vec![task("c"), task("a"), task("b")],
        },
        "the event carries the whole new order"
    );

    move_to(&fx, "a", after("b")).unwrap();
    assert_eq!(queue_order(&fx), ["c", "b", "a"]);
    move_to(&fx, "a", before("b")).unwrap();
    assert_eq!(queue_order(&fx), ["c", "a", "b"]);
    move_to(&fx, "c", MoveTarget::Bottom).unwrap();
    assert_eq!(queue_order(&fx), ["a", "b", "c"]);
}

#[test]
fn a_move_that_changes_nothing_writes_and_announces_nothing() {
    let fx = Fixture::new();
    fx.create("a");
    fx.create("b");
    let revision = fx.control.task(&task("b")).unwrap().revision;

    for target in [MoveTarget::Bottom, after("a")] {
        let (record, changed) = move_to(&fx, "b", target).unwrap();
        assert!(!changed);
        assert_eq!(record.revision, revision);
    }
    let (_, changed) = move_to(&fx, "a", MoveTarget::Top).unwrap();
    assert!(!changed);
    assert_eq!(fx.control.events_since(&task("b"), 0).unwrap().len(), 1);
}

#[test]
fn tasks_that_hold_a_slot_or_finished_keep_their_place_when_a_queued_one_passes_them() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("running", &lease);
    fx.create("queued");
    fx.create("late");
    fx.command("running", OwnerCommand::Archive, "archive-1");
    fx.observe("running", &lease, Observation::ResourcesDeleted)
        .unwrap();
    // The archived task left the listing of the queue for the archive.
    assert_eq!(queue_order(&fx), ["queued", "late"]);
    let archived = fx.control.task(&task("running")).unwrap();

    move_to(&fx, "late", MoveTarget::Top).unwrap();
    assert_eq!(queue_order(&fx), ["late", "queued"]);
    move_to(&fx, "late", MoveTarget::Bottom).unwrap();
    assert_eq!(queue_order(&fx), ["queued", "late"]);
    let finished = fx.control.task(&task("running")).unwrap();
    assert_eq!(finished.runner_state, RunnerState::Archived);
    assert_eq!(
        finished.revision, archived.revision,
        "a task that was passed gets no event"
    );
}

#[test]
fn the_waiting_position_counts_only_queued_tasks() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("running", &lease);
    fx.create("queued");
    fx.control.schedule(&limit(1)).unwrap();
    assert_eq!(
        reason(&fx, "queued"),
        Some(QueueReason::WaitingForCapacity {
            position: 1,
            running: 1,
            limit: 1
        }),
        "the running task ranks first but is not in line"
    );
}

#[test]
fn a_move_is_generation_checked_and_only_for_the_queued() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.create("queued");
    fx.create("other");

    let stale = fx
        .control
        .move_task(&task("queued"), &MoveTarget::Bottom, Some(7))
        .unwrap_err();
    assert!(matches!(stale, OrchestrationError::StaleGeneration { .. }));
    assert_eq!(queue_order(&fx), ["queued", "other"]);

    let (record, changed) = fx
        .control
        .move_task(&task("queued"), &MoveTarget::Bottom, Some(1))
        .unwrap();
    assert!(changed);
    assert_eq!(record.generation, 1, "the desired generation does not move");

    // AE3: a running task is never reordered, let alone stopped.
    let running = fx.running("running", &lease);
    let refused = move_to(&fx, "running", MoveTarget::Top).unwrap_err();
    assert!(matches!(
        refused,
        OrchestrationError::TaskNotQueued {
            runner_state: RunnerState::Running,
            ..
        }
    ));
    assert_eq!(fx.control.task(&task("running")).unwrap(), running);
    assert_eq!(queue_order(&fx), ["other", "queued", "running"]);
}

#[test]
fn a_move_refuses_an_anchor_that_is_missing_foreign_or_the_task_itself() {
    let fx = Fixture::new();
    fx.create("a");
    fx.create("b");

    for anchor in ["missing", "a"] {
        let error = move_to(&fx, "a", before(anchor)).unwrap_err();
        assert!(
            matches!(error, OrchestrationError::InvalidMoveAnchor { .. }),
            "{anchor}: {error:?}"
        );
    }
    let error = move_to(&fx, "missing", MoveTarget::Top).unwrap_err();
    assert!(matches!(error, OrchestrationError::TaskNotFound(_)));
    assert_eq!(queue_order(&fx), ["a", "b"]);
    assert_eq!(fx.control.task(&task("a")).unwrap().revision, 1);
}

#[test]
fn concurrent_moves_are_serialized_and_leave_one_consistent_order() {
    let fx = Fixture::new();
    for id in ["a", "b", "c", "d"] {
        fx.create(id);
    }
    let handles: Vec<_> = [("d", MoveTarget::Top), ("a", MoveTarget::Bottom)]
        .into_iter()
        .map(|(id, target)| {
            let control = fx.reopen();
            std::thread::spawn(move || control.move_task(&task(id), &target, None).unwrap())
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }

    let order = queue_order(&fx);
    assert_eq!(order, ["d", "b", "c", "a"]);
    let keys: Vec<u64> = fx
        .control
        .list_tasks()
        .unwrap()
        .iter()
        .map(|t| t.position_key)
        .collect();
    assert!(
        keys.windows(2).all(|pair| pair[0] < pair[1]),
        "the keys stay strictly ordered: {keys:?}"
    );
    // Each move announced the order it produced; the later one is final.
    let events: Vec<_> = ["d", "a"]
        .iter()
        .map(|id| fx.control.task(&task(id)).unwrap().last_event.kind)
        .collect();
    let finals = events.iter().filter(|kind| {
        matches!(kind, TaskEventKind::Moved { order, .. } if order.iter().map(ToString::to_string).collect::<Vec<_>>() == ["d", "b", "c", "a"])
    });
    assert_eq!(finals.count(), 1, "{events:?}");
}

/// Makes writing `id`'s record fail: its lock file is a directory.
fn break_task_lock(fx: &Fixture, id: &str) {
    let lock = fx.root.paths().orchestration_task_lock_file(id);
    let _ = fs::remove_file(&lock);
    fs::create_dir(&lock).unwrap();
}

fn key_of(fx: &Fixture, id: &str) -> u64 {
    fx.control.task(&task(id)).unwrap().position_key
}

#[test]
fn a_move_into_a_gap_with_room_writes_only_the_moved_task() {
    let fx = Fixture::new();
    create_spaced(&fx, &["p", "n", "x"]);
    let neighbours = ["p", "n"].map(|id| stored_json(&fx, id));

    let (record, changed) = move_to(&fx, "x", after("p")).unwrap();

    assert!(changed);
    let (p, n) = (key_of(&fx, "p"), key_of(&fx, "n"));
    assert_eq!(record.position_key, p + (n - p) / 2);
    assert_eq!(queue_order(&fx), ["p", "x", "n"]);
    assert_eq!(
        ["p", "n"].map(|id| stored_json(&fx, id)),
        neighbours,
        "no other record is written"
    );
}

#[test]
fn a_move_refused_at_its_commit_keeps_the_order_and_the_room_it_made() {
    let fx = Fixture::new();
    // Created in the same microsecond: consecutive keys, no room anywhere
    // between them, so the move first gives `a` a lower key.
    for id in ["a", "b", "c"] {
        fx.create(id);
    }
    let a_before = key_of(&fx, "a");
    break_task_lock(&fx, "c");

    move_to(&fx, "c", before("b")).unwrap_err();

    assert_eq!(queue_order(&fx), ["a", "b", "c"]);
    assert!(
        key_of(&fx, "a") < a_before,
        "the neighbour keeps the room it made"
    );
    assert_eq!(
        fx.control.events_since(&task("c"), 0).unwrap().len(),
        1,
        "nothing was announced"
    );

    // The same move goes through once the fault is gone.
    fs::remove_dir(fx.root.paths().orchestration_task_lock_file("c")).unwrap();
    move_to(&fx, "c", before("b")).unwrap();
    assert_eq!(queue_order(&fx), ["a", "c", "b"]);
}

#[test]
fn an_archived_task_has_no_place_in_the_queue_and_cannot_anchor_a_move() {
    let fx = Fixture::new();
    create_spaced(&fx, &["p", "z", "n", "x"]);
    let archived = fx.command("z", OwnerCommand::Archive, "archive-z");
    assert_eq!(archived.runner_state, RunnerState::Archived);

    let (record, _) = move_to(&fx, "x", after("p")).unwrap();

    assert_eq!(live_order(&fx), ["p", "x", "n"]);
    assert_eq!(
        record.last_event.kind,
        TaskEventKind::Moved {
            rank: 2,
            order: vec![task("p"), task("x"), task("n")],
        }
    );
    let refused = move_to(&fx, "x", before("z")).unwrap_err();
    assert!(
        matches!(refused, OrchestrationError::InvalidMoveAnchor { reason, .. } if reason == "the anchor is not a task in the queue"),
        "{refused:?}"
    );
}

#[test]
fn a_move_event_names_only_the_movers_tasks_but_ranks_the_whole_queue() {
    let fx = Fixture::new();
    fx.create("mine-1");
    fx.control
        .create_task(NewTask {
            owner: OwnerRef::new("someone-else"),
            ..new_task("theirs")
        })
        .unwrap();
    fx.create("mine-2");

    let (record, _) = move_to(&fx, "mine-2", MoveTarget::Top).unwrap();
    assert_eq!(
        record.last_event.kind,
        TaskEventKind::Moved {
            rank: 1,
            order: vec![task("mine-2"), task("mine-1")],
        }
    );
    assert_eq!(queue_order(&fx), ["mine-2", "mine-1", "theirs"]);
    let (record, _) = move_to(&fx, "mine-1", MoveTarget::Top).unwrap();
    assert!(matches!(
        record.last_event.kind,
        TaskEventKind::Moved { rank: 1, .. }
    ));
    let (record, _) = move_to(&fx, "mine-2", after("theirs")).unwrap();
    assert!(matches!(
        record.last_event.kind,
        TaskEventKind::Moved { rank: 3, .. }
    ));
}

#[test]
fn a_record_from_before_the_wait_step_was_removed_still_reads() {
    // D77: the record of a task that waited at a `wait` step kept the
    // event it waited for and the events queued for it. A build without
    // the step reads the record and ignores both.
    let fx = Fixture::new();
    fx.create("old");
    let path = fx.root.paths().orchestration_task_file("old");
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let record = value.as_object_mut().unwrap();
    record.insert(
        "event_wait".into(),
        serde_json::json!({
            "episode_id": "wait-1",
            "event_type": "review.approved",
            "filter": {"mr": "17"},
            "since": "2026-11-01T12:00:00Z",
        }),
    );
    record.insert(
        "event_inputs".into(),
        serde_json::json!([{
            "input_id": "event-1",
            "idempotency_key": "observer:obs-1.4:abc",
            "episode_id": "wait-1",
            "event_type": "review.approved",
            "source": "gitlab",
            "data": {"mr": 17},
            "provenance": {"observer_id": "obs-1", "observer_name": "gitlab", "run_id": "obs-1.4"},
            "status": "queued",
            "submitted_at": "2026-11-01T12:00:00Z",
            "updated_at": "2026-11-01T12:00:00Z",
        }]),
    );
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();

    let record = fx.reopen().task(&task("old")).unwrap();

    assert_eq!(record.task_id, task("old"));
    assert!(
        !record.owner_work_pending(),
        "an old queued event is no work"
    );
}

/// Every task's id and key, in the order the control plane lists them.
fn listed_keys(control: &ControlPlane) -> Vec<(String, u64)> {
    control
        .list_tasks()
        .unwrap()
        .iter()
        .map(|task| (task.task_id.to_string(), task.position_key))
        .collect()
}

/// The key of a time `seconds` after the fixture clock's start.
fn key_after(fx_start: u64, seconds: u64) -> u64 {
    fx_start + seconds * 1_000_000
}

#[test]
fn version_one_records_get_keys_once_by_priority_then_arrival() {
    let fx = Fixture::new();
    let start = u64::try_from(fx.clock.now().timestamp_micros()).unwrap();
    create_spaced(&fx, &["first", "second", "third"]);
    // Priorities 0, 0, 5 become: the high one leads, the rest keep FIFO.
    downgrade_to_v1(&fx, "first", 0);
    downgrade_to_v1(&fx, "second", 0);
    downgrade_to_v1(&fx, "third", 5);

    let reopened = fx.reopen();
    let third = key_after(start, 2);
    assert_eq!(
        listed_keys(&reopened),
        [
            ("third".into(), third),
            ("first".into(), third + 1),
            ("second".into(), third + 2)
        ]
    );
    assert_eq!(
        reopened.task(&task("third")).unwrap().record_version,
        TASK_RECORD_VERSION
    );

    // A second read changes nothing, on disk or in memory.
    let path = fx.root.paths().orchestration_task_file("third");
    let stored = fs::read(&path).unwrap();
    assert_eq!(fx.reopen().list_tasks().unwrap().len(), 3);
    assert_eq!(fs::read(&path).unwrap(), stored);
    let json: serde_json::Value = serde_json::from_slice(&stored).unwrap();
    assert!(
        json.get("priority").is_none(),
        "priority is never written back"
    );

    // The migrated queue admits by the new key, and takes new tasks last.
    let _lease = reopened
        .acquire_lease("controller-a", Duration::minutes(5))
        .unwrap();
    reopened.schedule(&limit(1)).unwrap();
    assert_eq!(
        reopened.task(&task("third")).unwrap().queue.unwrap().reason,
        QueueReason::Admitted
    );
    let fourth = reopened.create_task(new_task("fourth")).unwrap();
    assert!(fourth.position_key > third + 2);
}

#[test]
fn a_reordered_version_two_queue_keeps_its_order_and_an_archived_task_keeps_a_key() {
    let fx = Fixture::new();
    let start = u64::try_from(fx.clock.now().timestamp_micros()).unwrap();
    create_spaced(&fx, &["a", "b", "c", "z"]);
    fx.command("z", OwnerCommand::Archive, "archive-z");
    archived_by_an_earlier_build(&fx, "z");
    // The owner had moved `c` before `b`; `z` stood second when archived.
    for (id, rank) in [("a", 1), ("z", 2), ("c", 3), ("b", 4)] {
        downgrade_to_v2(&fx, id, rank);
    }

    let reopened = fx.reopen();

    // `a` and `z` keep their creation time, `c` and `b` were created
    // before the task in front of them and follow it by one.
    let z = key_after(start, 3);
    assert_eq!(
        listed_keys(&reopened),
        [
            ("a".into(), start),
            ("z".into(), z),
            ("c".into(), z + 1),
            ("b".into(), z + 2)
        ]
    );
    let positions =
        narsor_engine::orchestration::scheduler::queue_positions(&reopened.list_tasks().unwrap());
    let position = |id: &str| positions.get(&task(id)).copied();
    assert_eq!(
        ["a", "c", "b", "z"].map(position),
        [Some(1), Some(2), Some(3), None],
        "the archived task takes no place"
    );
    let stored = stored_json(&fx, "c");
    assert_eq!(stored["record_version"], TASK_RECORD_VERSION);
    assert_eq!(stored["position_key"], z + 1);
    assert!(
        stored.get("rank").is_none(),
        "the rank is never written back"
    );
}

#[test]
fn resuming_an_interrupted_migration_keeps_the_migrated_tasks_in_front() {
    let fx = Fixture::new();
    let start = u64::try_from(fx.clock.now().timestamp_micros()).unwrap();
    create_spaced(&fx, &["first", "second", "third"]);
    // The migration gave `third`, first in the old order, its key and
    // died: the other two are still version 2.
    downgrade_to_v2(&fx, "first", 2);
    downgrade_to_v2(&fx, "second", 3);

    let reopened = fx.reopen();
    let third = key_after(start, 2);
    assert_eq!(
        listed_keys(&reopened),
        [
            ("third".into(), third),
            ("first".into(), third + 1),
            ("second".into(), third + 2)
        ]
    );

    // A second run writes nothing.
    let stored = ["first", "second", "third"].map(|id| stored_json(&fx, id));
    assert_eq!(fx.reopen().list_tasks().unwrap().len(), 3);
    assert_eq!(
        ["first", "second", "third"].map(|id| stored_json(&fx, id)),
        stored
    );
}

#[test]
fn a_version_one_record_that_appears_after_the_queue_was_remembered_does_not_deadlock() {
    let fx = Fixture::new();
    fx.create("a");
    fx.create("b");
    let control = fx.reopen();
    // Remembers the queue as migrated.
    control.schedule(&limit(1)).unwrap();
    downgrade_to_v1(&fx, "b", 0);

    let (sender, receiver) = std::sync::mpsc::channel();
    let worker = control.clone();
    std::thread::spawn(move || {
        let first = worker.schedule(&limit(1)).map(|_| ());
        let second = worker.schedule(&limit(1)).map(|_| ());
        let _ = sender.send((first, second));
    });
    let (first, second) = receiver
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the pass must not wait on a lock it holds");
    assert!(
        matches!(first, Err(OrchestrationError::LegacyRecordAppeared { .. })),
        "{first:?}"
    );
    second.expect("the retry migrates the queue first");
    assert_eq!(
        control.task(&task("b")).unwrap().record_version,
        TASK_RECORD_VERSION
    );
}

#[test]
fn a_task_started_under_version_one_is_migrated_before_it_is_mutated() {
    let fx = Fixture::new();
    fx.create("old");
    downgrade_to_v1(&fx, "old", 3);

    let reopened = fx.reopen();
    let record = reopened
        .command(
            &task("old"),
            CommandRequest::new(OwnerCommand::Archive, "archive-1"),
        )
        .unwrap()
        .task;
    assert_eq!(record.record_version, TASK_RECORD_VERSION);
    assert!(record.position_key > 0, "the record has a key");
}

#[test]
fn a_priority_changed_event_from_an_old_log_still_reads() {
    let fx = Fixture::new();
    fx.create("old");
    let kind: TaskEventKind =
        serde_json::from_value(serde_json::json!({ "type": "priority_changed", "priority": 3 }))
            .expect("an old event deserializes");
    assert_eq!(kind, TaskEventKind::PriorityChanged { priority: 3 });

    // The same event inside a stored log does not break reading it.
    for path in [
        fx.root.paths().orchestration_task_file("old"),
        fx.root.paths().orchestration_task_event_file("old", 1),
    ] {
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let event = if path.ends_with("task.json") {
            &mut value["last_event"]
        } else {
            &mut value
        };
        event["kind"] = serde_json::json!({ "type": "priority_changed", "priority": 3 });
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    }
    let events = fx.reopen().events_since(&task("old"), 0).unwrap();
    assert_eq!(
        events[0].kind,
        TaskEventKind::PriorityChanged { priority: 3 }
    );
}

/// Drives `id` to `Running` under a limit of one slot, as the control
/// plane admits it.
fn run_in_single_slot(fx: &Fixture, id: &str, lease: &BackendLease) {
    fx.create(id);
    fx.control.schedule(&limit(1)).unwrap();
    report_now(fx, id, lease, Observation::StartAccepted).unwrap();
    report_now(fx, id, lease, Observation::RunnerReady).unwrap();
}

/// A task that ran and was paused (`Stopped`), then another one that holds
/// the only slot.
fn stopped_beside_a_running_task(fx: &Fixture, lease: &BackendLease) {
    run_in_single_slot(fx, "paused", lease);
    fx.command("paused", OwnerCommand::Pause, "pause-1");
    fx.observe("paused", lease, Observation::PausedAtSafePoint)
        .unwrap();
    run_in_single_slot(fx, "other", lease);
}

#[test]
fn resuming_a_paused_task_with_a_free_slot_provisions_it() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    stopped_beside_a_running_task(&fx, &lease);

    let resume = CommandRequest::new(OwnerCommand::Resume, "resume-1");
    let resumed = fx
        .control
        .command_with_capacity(&task("paused"), resume.clone(), &limit(2))
        .expect("a free slot");
    assert_eq!(resumed.task.runner_state, RunnerState::Provisioning);
    // A retry is answered from its receipt, whatever the capacity now.
    let retried = fx
        .control
        .command_with_capacity(&task("paused"), resume, &limit(1))
        .expect("retry");
    assert!(retried.replayed);
    assert_eq!(
        retried.receipt.runner_state_after,
        RunnerState::Provisioning
    );

    // Retrying an interrupted task keeps the slot it holds: no check.
    fx.observe(
        "other",
        &lease,
        Observation::WorkloadLost { state_known: true },
    )
    .unwrap();
    fx.control
        .command_with_capacity(
            &task("other"),
            CommandRequest::new(OwnerCommand::Start, "start-1"),
            &limit(2),
        )
        .expect("an interrupted task already holds its slot");
}

#[test]
fn resuming_on_a_full_backend_queues_the_task_at_its_own_place() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    stopped_beside_a_running_task(&fx, &lease);
    fx.create("older");
    fx.create("newer");
    fx.control.schedule(&limit(1)).unwrap();
    let generation_before = fx.control.task(&task("paused")).unwrap().generation;

    let outcome = fx
        .control
        .command_with_capacity(
            &task("paused"),
            CommandRequest::new(OwnerCommand::Resume, "resume-1"),
            &limit(1),
        )
        .expect("a full backend queues the resume instead of refusing it");
    assert_eq!(outcome.task.runner_state, RunnerState::Queued);
    assert_eq!(outcome.receipt.runner_state_after, RunnerState::Queued);
    assert_eq!(outcome.task.generation, generation_before + 1);
    assert!(outcome.task.reservation.is_none(), "no slot is held yet");
    assert!(!outcome.task.holds_capacity());
    assert_eq!(fx.control.total_capacity_in_use().unwrap(), 1);
    assert_eq!(queue_order(&fx), ["paused", "other", "older", "newer"]);
    // The running task is untouched (R11).
    let other = fx.control.task(&task("other")).unwrap();
    assert_eq!(other.runner_state, RunnerState::Running);

    // A retry replays the receipt and changes nothing.
    let retried = fx
        .control
        .command_with_capacity(
            &task("paused"),
            CommandRequest::new(OwnerCommand::Resume, "resume-1"),
            &limit(1),
        )
        .expect("retry");
    assert!(retried.replayed);
    assert_eq!(retried.task.generation, generation_before + 1);

    // The first slot released goes to the resumed task: it was created
    // before the waiting ones, and the resume kept its place.
    fx.control.schedule(&limit(1)).unwrap();
    assert_eq!(
        reason(&fx, "paused"),
        Some(QueueReason::WaitingForCapacity {
            position: 1,
            running: 1,
            limit: 1
        })
    );
    fx.command("other", OwnerCommand::Pause, "pause-other");
    fx.observe("other", &lease, Observation::PausedAtSafePoint)
        .unwrap();
    fx.control.schedule(&limit(1)).unwrap();
    assert_eq!(reason(&fx, "paused"), Some(QueueReason::Admitted));
    assert_eq!(
        reason(&fx, "older"),
        Some(QueueReason::WaitingForCapacity {
            position: 1,
            running: 1,
            limit: 1
        })
    );
    assert!(fx
        .control
        .task(&task("paused"))
        .unwrap()
        .reservation
        .is_some());
}

#[test]
fn a_resume_through_the_queue_keeps_its_launch_authorization() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    stopped_beside_a_running_task(&fx, &lease);
    fx.control
        .command_with_capacity(
            &task("paused"),
            CommandRequest::new(OwnerCommand::Resume, "resume-1"),
            &limit(1),
        )
        .unwrap();
    fx.command("other", OwnerCommand::Pause, "pause-other");
    fx.observe("other", &lease, Observation::PausedAtSafePoint)
        .unwrap();
    fx.control.schedule(&limit(1)).unwrap();

    let queued = fx.control.task(&task("paused")).unwrap();
    let accepted = report_now(&fx, "paused", &lease, Observation::StartAccepted).unwrap();
    assert_eq!(accepted.runner_state, RunnerState::Provisioning);
    // Admission does not move the desired generation, so the launch the
    // controller orders (`backend.resume`, storage exists) is still the one
    // the owner's resume authorized.
    assert_eq!(accepted.generation, queued.generation);
    let receipt = accepted
        .launch_receipt(accepted.generation)
        .expect("the launch finds the resume that authorized it");
    assert_eq!(receipt.command, OwnerCommand::Resume);
    assert_eq!(receipt.generation_after, accepted.generation);
    assert_eq!(receipt.actor, CommandActor::Owner);
}

/// Under a limit of one slot: `t1` runs, `t2` ran after it and was paused
/// (its slot is free again), and `t3` and `t4` wait behind them.
fn paused_behind_a_running_task(fx: &Fixture, lease: &BackendLease) {
    fx.create("t1");
    fx.create("t2");
    fx.control.schedule(&limit(2)).unwrap();
    for id in ["t1", "t2"] {
        report_now(fx, id, lease, Observation::StartAccepted).unwrap();
        report_now(fx, id, lease, Observation::RunnerReady).unwrap();
    }
    fx.command("t2", OwnerCommand::Pause, "pause-t2");
    fx.observe("t2", lease, Observation::PausedAtSafePoint)
        .unwrap();
    fx.create("t3");
    fx.create("t4");
    fx.control.schedule(&limit(1)).unwrap();
}

/// The owner answers `id` while the backend is full: the answer resumes
/// the task through the queue, as the protocol service does.
fn answer_on_a_full_backend(fx: &Fixture, id: &str) {
    let outcome = fx
        .control
        .command_with_capacity(
            &task(id),
            CommandRequest::new(OwnerCommand::Resume, work_resume_key("answer-1")),
            &limit(1),
        )
        .unwrap();
    assert_eq!(outcome.task.runner_state, RunnerState::Queued);
}

/// `t1` releases the only slot and the scheduler hands it on.
fn release_the_slot_of_t1(fx: &Fixture, lease: &BackendLease) {
    fx.command("t1", OwnerCommand::Pause, "pause-t1");
    fx.observe("t1", lease, Observation::PausedAtSafePoint)
        .unwrap();
    fx.control.schedule(&limit(1)).unwrap();
}

#[test]
fn an_answered_task_waits_at_its_own_place_and_starts_on_its_turn() {
    // free slot, sends it back to the queue without moving it.
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    paused_behind_a_running_task(&fx, &lease);

    answer_on_a_full_backend(&fx, "t2");

    assert_eq!(queue_order(&fx), ["t1", "t2", "t3", "t4"]);
    release_the_slot_of_t1(&fx, &lease);
    assert_eq!(reason(&fx, "t2"), Some(QueueReason::Admitted));
    assert!(matches!(
        reason(&fx, "t3"),
        Some(QueueReason::WaitingForCapacity { position: 1, .. })
    ));
}

#[test]
fn an_answered_task_stays_behind_the_tasks_the_owner_moved_in_front_of_it() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    paused_behind_a_running_task(&fx, &lease);
    move_to(&fx, "t3", before("t2")).unwrap();
    move_to(&fx, "t4", after("t3")).unwrap();

    answer_on_a_full_backend(&fx, "t2");

    assert_eq!(queue_order(&fx), ["t1", "t3", "t4", "t2"]);
    release_the_slot_of_t1(&fx, &lease);
    assert_eq!(reason(&fx, "t3"), Some(QueueReason::Admitted));
    assert!(matches!(
        reason(&fx, "t2"),
        Some(QueueReason::WaitingForCapacity { position: 2, .. })
    ));
}

#[test]
fn resuming_a_task_in_the_wrong_state_still_fails_on_a_full_backend() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    run_in_single_slot(&fx, "running", &lease);
    let archived = fx.command("running", OwnerCommand::Archive, "archive-1");
    assert_eq!(archived.runner_state, RunnerState::Archiving);
    fx.observe("running", &lease, Observation::ResourcesDeleted)
        .unwrap();
    run_in_single_slot(&fx, "other", &lease);

    for id in ["running", "other"] {
        let error = fx
            .control
            .command_with_capacity(
                &task(id),
                CommandRequest::new(OwnerCommand::Resume, "resume-1"),
                &limit(1),
            )
            .unwrap_err();
        assert!(matches!(error, OrchestrationError::IllegalCommand { .. }));
    }
}

#[test]
fn an_identical_create_request_returns_the_task_by_its_digest() {
    let fx = Fixture::new();
    let created = fx
        .control
        .create_task(new_task("task-1").with_request_digest("sha256:request"))
        .unwrap();
    // The configuration changed: the same request now resolves to another
    // launch spec.
    let resolved_anew = || NewTask {
        launch_spec: TaskLaunchSpec::new(
            "implement-feature",
            3,
            serde_json::json!({ "feature": "resolved anew" }),
            git_workspace(),
            narsor_engine::domain::ResolvedEnvironment::harness_only("claude-code"),
            narsor_engine::domain::ResourceProfile::new(1000, 2048),
        ),
        ..new_task("task-1")
    };
    let retried = fx
        .control
        .create_task(resolved_anew().with_request_digest("sha256:request"))
        .unwrap();
    assert_eq!(retried, created);
    let conflict = fx
        .control
        .create_task(resolved_anew().with_request_digest("sha256:other"))
        .unwrap_err();
    assert!(matches!(conflict, OrchestrationError::TaskConflict(_)));
}

// ---------------------------------------------------------------------------
// Operator commands (U3)
// ---------------------------------------------------------------------------

fn operator_request(
    command: narsor_engine::orchestration::OperatorCommand,
    key: &str,
) -> narsor_engine::orchestration::OperatorCommandRequest {
    narsor_engine::orchestration::OperatorCommandRequest {
        command,
        idempotency_key: key.to_string(),
        expected_generation: None,
        requested_by: OwnerRef::new("oidc:https://issuer|artur"),
    }
}

/// A running task whose runner `pod-1` of launch generation 1 has reported.
fn running_with_runner(fx: &Fixture, id: &str, lease: &BackendLease) {
    fx.running(id, lease);
    fx.control
        .record_runner_snapshot(&task(id), "pod-1", 1, safe_point_snapshot(1))
        .expect("the runner's first snapshot");
}

#[test]
fn an_operator_command_is_bound_to_the_launch_it_was_queued_for() {
    use narsor_engine::orchestration::{OperatorCommand, OperatorCommandStatus};
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    running_with_runner(&fx, "task-1", &lease);

    let queued = fx
        .control
        .queue_operator_command(
            &task("task-1"),
            operator_request(OperatorCommand::Interrupt, "i-1"),
        )
        .expect("queued");
    assert_eq!(queued.command.launch_generation, 1);

    // The runner is paused away and a new launch takes over before anyone
    // delivered the command.
    fx.command("task-1", OwnerCommand::Pause, "pause-1");
    fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
        .unwrap();
    fx.command("task-1", OwnerCommand::Resume, "resume-1");
    fx.observe("task-1", &lease, Observation::RunnerReady)
        .unwrap();
    let generation = fx.control.task(&task("task-1")).unwrap().generation;
    assert!(generation > 1);

    let (delivered, changed) = fx
        .control
        .deliver_operator_commands(&task("task-1"), "pod-2", generation)
        .expect("poll of the new launch");

    assert!(delivered.is_empty(), "a command never crosses launches");
    assert!(changed);
    let record = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(
        record.operator_commands[0].status,
        OperatorCommandStatus::Rejected
    );
}

#[test]
fn a_stop_is_taken_and_delivered_while_the_task_pauses_and_ends_stopped() {
    use narsor_engine::orchestration::{OperatorCommand, RunnerState};
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    running_with_runner(&fx, "task-1", &lease);
    fx.command("task-1", OwnerCommand::Pause, "pause-1");
    let pausing = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(pausing.runner_state, RunnerState::PauseRequested);
    assert!(pausing.holds_capacity(), "the slot is held while pausing");

    // Only a stop is taken while the task pauses.
    for refused in [
        OperatorCommand::Interrupt,
        OperatorCommand::ConductorChat {
            text: "hi".into(),
            thread_id: None,
            new_thread: false,
        },
    ] {
        let error = fx
            .control
            .queue_operator_command(&task("task-1"), operator_request(refused, "x-1"))
            .expect_err("refused while pausing");
        assert!(error.to_string().contains("pausing"), "{error}");
    }
    fx.control
        .queue_operator_command(
            &task("task-1"),
            operator_request(OperatorCommand::StopStep, "stop-1"),
        )
        .expect("a stop is taken while the task pauses");

    let generation = fx.control.task(&task("task-1")).unwrap().generation;
    let (delivered, _) = fx
        .control
        .deliver_operator_commands(&task("task-1"), "pod-1", 1)
        .expect("the runner polls while pausing");
    assert_eq!(delivered.len(), 1, "the stop reaches the pausing runner");
    assert!(generation >= 1);

    fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
        .unwrap();
    let stopped = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(stopped.runner_state, RunnerState::Stopped);
    assert!(!stopped.holds_capacity(), "a stopped task holds no slot");
    assert_eq!(
        stopped.task_state(),
        narsor_engine::orchestration::TaskState::Paused
    );
}

#[test]
fn a_stop_is_refused_once_the_task_is_stopped() {
    use narsor_engine::orchestration::OperatorCommand;
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    running_with_runner(&fx, "task-1", &lease);
    fx.command("task-1", OwnerCommand::Pause, "pause-1");
    fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
        .unwrap();
    assert_eq!(
        fx.control.task(&task("task-1")).unwrap().runner_state,
        RunnerState::Stopped
    );

    let error = fx
        .control
        .queue_operator_command(
            &task("task-1"),
            operator_request(OperatorCommand::StopStep, "stop-late"),
        )
        .expect_err("the safe point came before the cut");

    assert!(error.to_string().contains("no running runner"), "{error}");
    assert!(fx
        .control
        .task(&task("task-1"))
        .unwrap()
        .operator_commands
        .is_empty());
}

#[test]
fn a_stop_is_refused_for_a_task_whose_runner_is_gone() {
    use narsor_engine::orchestration::OperatorCommand;
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    running_with_runner(&fx, "task-1", &lease);
    fx.observe(
        "task-1",
        &lease,
        Observation::WorkloadLost { state_known: true },
    )
    .expect("the workload is gone");
    let record = fx.control.task(&task("task-1")).unwrap();
    assert!(matches!(
        record.runner_state,
        RunnerState::Interrupted | RunnerState::Unknown
    ));

    let error = fx
        .control
        .queue_operator_command(
            &task("task-1"),
            operator_request(OperatorCommand::StopStep, "stop-gone"),
        )
        .expect_err("nothing to cut");

    assert!(error.to_string().contains("runner is gone"), "{error}");
}

#[test]
fn a_stop_that_waits_is_settled_as_applied_when_the_task_reaches_its_safe_point() {
    use narsor_engine::orchestration::OperatorCommand;
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    running_with_runner(&fx, "task-1", &lease);
    fx.command("task-1", OwnerCommand::Pause, "pause-1");
    let queued = fx
        .control
        .queue_operator_command(
            &task("task-1"),
            operator_request(OperatorCommand::StopStep, "stop-1"),
        )
        .expect("a stop is taken while the task pauses");
    fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
        .unwrap();

    let (delivered, changed) = fx
        .control
        .deliver_operator_commands(&task("task-1"), "pod-1", 1)
        .expect("the runner polls");

    assert!(delivered.is_empty());
    assert!(!changed, "nothing is left to settle");
    let record = fx.control.task(&task("task-1")).unwrap();
    let command = record.operator_command(&queued.command.command_id).unwrap();
    assert_eq!(
        command.status,
        narsor_engine::orchestration::OperatorCommandStatus::Applied
    );
    assert!(command
        .detail
        .as_deref()
        .is_some_and(|d| d.contains("before the cut")));
}

#[test]
fn a_superseded_runner_can_neither_poll_nor_settle_operator_commands() {
    use narsor_engine::orchestration::OperatorCommand;
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    running_with_runner(&fx, "task-1", &lease);
    let queued = fx
        .control
        .queue_operator_command(
            &task("task-1"),
            operator_request(OperatorCommand::Interrupt, "i-1"),
        )
        .expect("queued");
    fx.command("task-1", OwnerCommand::Pause, "pause-1");
    fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
        .unwrap();
    fx.command("task-1", OwnerCommand::Resume, "resume-1");

    let poll = fx
        .control
        .deliver_operator_commands(&task("task-1"), "pod-1", 1);
    let settle = fx.control.settle_operator_command(
        &task("task-1"),
        "pod-1",
        1,
        &queued.command.command_id,
        true,
        None,
    );

    assert!(matches!(
        poll,
        Err(OrchestrationError::RunnerSuperseded { .. })
    ));
    assert!(matches!(
        settle,
        Err(OrchestrationError::RunnerSuperseded { .. })
    ));
}

#[test]
fn a_task_record_written_before_operator_commands_still_reads() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    let path = fx.root.paths().orchestration_task_file("task-1");
    let mut value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .remove("operator_commands")
        .expect("the field is written");
    fs::write(&path, serde_json::to_string(&value).unwrap()).unwrap();

    let record = fx
        .control
        .task(&task("task-1"))
        .expect("an older record reads");

    assert!(record.operator_commands.is_empty());
}

#[test]
fn a_runner_detail_is_cleaned_and_bounded_when_a_command_is_settled() {
    use narsor_engine::orchestration::OperatorCommand;
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    running_with_runner(&fx, "task-1", &lease);
    let queued = fx
        .control
        .queue_operator_command(
            &task("task-1"),
            operator_request(OperatorCommand::Interrupt, "i-1"),
        )
        .expect("queued");
    fx.control
        .deliver_operator_commands(&task("task-1"), "pod-1", 1)
        .expect("delivered");
    let hostile = format!("bad\u{1b}[31m\u{202e}news{}", "é".repeat(5_000));

    let (settled, _) = fx
        .control
        .settle_operator_command(
            &task("task-1"),
            "pod-1",
            1,
            &queued.command.command_id,
            false,
            Some(hostile),
        )
        .expect("settled");

    let detail = settled.detail.expect("the detail is kept");
    assert!(detail.starts_with("bad[31mnews"), "{detail}");
    assert!(!detail.contains('\u{1b}') && !detail.contains('\u{202e}'));
    assert_eq!(detail.chars().count(), 2_000);
}

/// A running task whose runner holds the commands of launch generation 1.
fn running_task_for_commands() -> Fixture {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    running_with_runner(&fx, "task-1", &lease);
    fx
}

fn queue_chat(fx: &Fixture, key: &str, text: &str) -> Result<String, OrchestrationError> {
    use narsor_engine::orchestration::OperatorCommand;
    fx.control
        .queue_operator_command(
            &task("task-1"),
            operator_request(
                OperatorCommand::ConductorChat {
                    text: text.to_string(),
                    thread_id: None,
                    new_thread: false,
                },
                key,
            ),
        )
        .map(|outcome| outcome.command.command_id)
}

fn settle(fx: &Fixture, command_id: &str) {
    fx.control
        .settle_operator_command(&task("task-1"), "pod-1", 1, command_id, true, None)
        .expect("settled");
}

#[test]
fn settled_commands_are_pruned_ids_stay_unique_and_chat_text_is_dropped() {
    let fx = running_task_for_commands();
    let mut ids = Vec::new();
    for number in 1..=30 {
        let id = queue_chat(&fx, &format!("chat-{number}"), "a long message").unwrap();
        settle(&fx, &id);
        ids.push(id);
    }
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), 30, "an id is never given twice: {ids:?}");
    assert_eq!(ids[29], "command-30");

    let record = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(
        record.operator_commands.len(),
        20,
        "the last 20 settled ones"
    );
    assert_eq!(record.operator_commands[0].command_id, "command-11");
    assert!(record.operator_commands.iter().all(|command| matches!(
        &command.command,
        narsor_engine::orchestration::OperatorCommand::ConductorChat { text, .. } if text.is_empty()
    )));

    // A command still open is never forgotten, and the next id goes on.
    let open = queue_chat(&fx, "chat-31", "still waiting").unwrap();
    assert_eq!(open, "command-31");
    for number in 32..=60 {
        let id = queue_chat(&fx, &format!("chat-{number}"), "x").unwrap();
        settle(&fx, &id);
    }
    let record = fx.control.task(&task("task-1")).unwrap();
    assert!(record.operator_command("command-31").is_some());
    assert_eq!(
        record.operator_command("command-31").unwrap().command_id,
        open
    );
}

#[test]
fn retrying_a_command_key_is_safe_whether_the_command_was_kept_or_forgotten() {
    let fx = running_task_for_commands();
    for number in 1..=25 {
        let id = queue_chat(&fx, &format!("chat-{number}"), "hello").unwrap();
        settle(&fx, &id);
    }
    // Kept (settled, its text dropped): the retry gets the original back.
    let again = fx
        .control
        .queue_operator_command(
            &task("task-1"),
            operator_request(
                narsor_engine::orchestration::OperatorCommand::ConductorChat {
                    text: "hello".into(),
                    thread_id: None,
                    new_thread: false,
                },
                "chat-25",
            ),
        )
        .unwrap();
    assert!(again.replayed);
    assert_eq!(again.command.command_id, "command-25");
    // Kept, but the key now names another thread: not the same request.
    let elsewhere = fx
        .control
        .queue_operator_command(
            &task("task-1"),
            operator_request(
                narsor_engine::orchestration::OperatorCommand::ConductorChat {
                    text: "hello".into(),
                    thread_id: Some("t-b".into()),
                    new_thread: true,
                },
                "chat-25",
            ),
        )
        .unwrap_err();
    assert!(
        matches!(
            elsewhere,
            OrchestrationError::OperatorCommandKeyReused { .. }
        ),
        "{elsewhere:?}"
    );
    // Forgotten: refused, not carried out a second time.
    let error = queue_chat(&fx, "chat-1", "hello").unwrap_err();
    assert!(
        matches!(error, OrchestrationError::OperatorCommandKeyReused { .. }),
        "{error:?}"
    );
    assert_eq!(
        fx.control
            .task(&task("task-1"))
            .unwrap()
            .operator_commands
            .len(),
        20
    );
}

#[test]
fn too_many_unsettled_commands_refuse_a_new_one() {
    let fx = running_task_for_commands();
    for number in 1..=20 {
        queue_chat(&fx, &format!("chat-{number}"), "hello").unwrap();
    }
    let error = queue_chat(&fx, "chat-21", "hello").unwrap_err();
    assert!(
        matches!(error, OrchestrationError::OperatorCommandRefused { .. }),
        "{error:?}"
    );
    // A retry of one that is queued still gets its answer.
    assert!(queue_chat(&fx, "chat-3", "hello").is_ok());
}

#[test]
fn command_ids_of_a_record_without_a_counter_continue_above_its_highest() {
    let fx = running_task_for_commands();
    for number in 1..=3 {
        let id = queue_chat(&fx, &format!("chat-{number}"), "hi").unwrap();
        settle(&fx, &id);
    }
    // A record written before the counter existed.
    let path = fx.root.paths().orchestration_task_file("task-1");
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let object = value.as_object_mut().unwrap();
    object.remove("operator_command_counter");
    object.remove("retired_command_keys");
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();

    assert_eq!(queue_chat(&fx, "chat-4", "hi").unwrap(), "command-4");
}

#[test]
fn a_runner_poll_with_nothing_to_reject_reads_and_never_writes() {
    let fx = running_task_for_commands();
    let id = queue_chat(&fx, "chat-1", "hello").unwrap();
    // A write would need the task's lock, which is made unobtainable: the
    // wake of a runner by someone else's change must not reach for it.
    break_task_lock(&fx, "task-1");
    let revision = fx.control.task(&task("task-1")).unwrap().revision;

    for _ in 0..3 {
        let (commands, changed) = fx
            .control
            .deliver_operator_commands(&task("task-1"), "pod-1", 1)
            .expect("a read-only poll");
        assert!(!changed);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command_id, id);
    }
    assert_eq!(fx.control.task(&task("task-1")).unwrap().revision, revision);
}

/// The per-task conductor harness is retired, but an event log written while
/// it existed still reads.
#[test]
fn an_old_event_log_with_a_conductor_harness_command_still_decodes() {
    let line = r#"{
        "sequence": 7,
        "task_id": "task-1",
        "at": "2026-10-01T12:00:00Z",
        "lifecycle": "running",
        "generation": 3,
        "kind": {
            "type": "operator_command_queued",
            "command_id": "command-1",
            "command": { "kind": "set_conductor_harness", "harness": "codex" },
            "requested_by": "local"
        }
    }"#;
    let event: narsor_engine::orchestration::TaskEvent =
        serde_json::from_str(line).expect("an old event decodes");
    assert_eq!(
        event.kind,
        TaskEventKind::OperatorCommandQueued {
            command_id: "command-1".to_string(),
            command: narsor_engine::orchestration::OperatorCommand::SetConductorHarness {
                harness: "codex".to_string(),
            },
            requested_by: OwnerRef::new("local"),
        }
    );
}

// ---------------------------------------------------------------------------
// Automatic resume: model and runner_state
// ---------------------------------------------------------------------------

/// Drives a running task to `Unknown`: its controller lost track of the
/// workload.
fn unknown(fx: &Fixture, id: &str, lease: &BackendLease) -> TaskRecord {
    fx.running(id, lease);
    fx.observe(id, lease, Observation::WorkloadLost { state_known: false })
        .expect("uncertain loss")
}

#[test]
fn a_confirmed_loss_moves_an_unknown_task_to_interrupted() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    let before = unknown(&fx, "task-1", &lease);
    assert_eq!(before.runner_state, RunnerState::Unknown);

    let confirmed = fx
        .observe("task-1", &lease, Observation::LossConfirmed)
        .expect("a confirmation on Unknown is legal");

    assert_eq!(confirmed.runner_state, RunnerState::Interrupted);
    assert_eq!(
        confirmed.generation, before.generation,
        "no new desired work"
    );
    assert!(
        confirmed.commands.is_empty(),
        "nothing resumes by itself yet"
    );
    assert_eq!(
        confirmed.last_event.kind,
        TaskEventKind::ControllerReported {
            observation: Observation::LossConfirmed,
            lease_epoch: lease.epoch,
        }
    );
    assert_eq!(
        confirmed
            .observed
            .as_ref()
            .map(|observed| observed.observation),
        Some(Observation::LossConfirmed)
    );
}

#[test]
fn a_confirmed_loss_changes_no_other_lifecycle() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");

    fx.running("running", &lease);

    fx.running("paused", &lease);
    fx.command("paused", OwnerCommand::Pause, "pause-1");
    fx.observe("paused", &lease, Observation::PausedAtSafePoint)
        .expect("paused");

    fx.running("interrupted", &lease);
    fx.observe(
        "interrupted",
        &lease,
        Observation::WorkloadLost { state_known: true },
    )
    .expect("interrupted");

    fx.running("archiving", &lease);
    fx.command("archiving", OwnerCommand::Archive, "archive-1");

    for (id, runner_state) in [
        ("running", RunnerState::Running),
        ("paused", RunnerState::Stopped),
        ("interrupted", RunnerState::Interrupted),
        ("archiving", RunnerState::Archiving),
    ] {
        let before = fx.control.task(&task(id)).unwrap();
        assert_eq!(before.runner_state, runner_state, "{id} set up");
        let after = fx
            .observe(id, &lease, Observation::LossConfirmed)
            .unwrap_or_else(|error| panic!("{id}: a late confirmation is not an error: {error}"));
        assert_eq!(after.runner_state, runner_state, "{id} stays where it was");
        assert_eq!(after.generation, before.generation, "{id} gets no new work");
        assert_eq!(after.commands, before.commands, "{id} is not resumed");
    }
}

#[test]
fn a_repeated_loss_confirmation_is_absorbed_as_a_redelivery() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    unknown(&fx, "task-1", &lease);
    let first = fx
        .observe("task-1", &lease, Observation::LossConfirmed)
        .unwrap();

    let generation = first.generation;
    let outcome = fx
        .control
        .report(report(
            "task-1",
            &lease,
            generation,
            Observation::LossConfirmed,
            None,
        ))
        .expect("a redelivery is accepted");

    assert!(!outcome.applied);
    assert_eq!(outcome.task.revision, first.revision);
    assert_eq!(outcome.task.runner_state, RunnerState::Interrupted);
}

#[test]
fn an_observation_this_version_does_not_know_is_refused_in_a_report() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    let before = unknown(&fx, "task-1", &lease);

    let error = fx
        .observe("task-1", &lease, Observation::Unrecognized)
        .unwrap_err();

    assert!(matches!(
        error,
        OrchestrationError::IllegalObservation {
            observation: Observation::Unrecognized,
            runner_state: RunnerState::Unknown,
            ..
        }
    ));
    let after = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(after.revision, before.revision, "nothing was written");
}

#[test]
fn a_new_task_has_an_empty_resume_state_and_owner_receipts() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    let running = fx.running("task-1", &lease);
    assert!(running.resume.is_empty());
    assert_eq!(running.resume, ResumeState::default());
    assert_eq!(
        running.running_since,
        Some(fx.clock.now()),
        "set when the runner reported ready"
    );

    let paused = fx.command("task-1", OwnerCommand::Pause, "pause-1");
    assert_eq!(paused.commands[0].actor, CommandActor::Owner);
}

#[test]
fn a_receipt_records_the_actor_that_issued_the_command() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    fx.observe(
        "task-1",
        &lease,
        Observation::WorkloadLost { state_known: true },
    )
    .unwrap();

    let outcome = fx
        .control
        .command(
            &task("task-1"),
            CommandRequest::new(OwnerCommand::Resume, "auto-resume:1")
                .expecting_generation(1)
                .issued_by(CommandActor::Policy),
        )
        .expect("a policy resume");

    assert_eq!(outcome.receipt.actor, CommandActor::Policy);
    let stored = fx.reopen().task(&task("task-1")).unwrap();
    assert_eq!(
        stored.receipt("auto-resume:1").unwrap().actor,
        CommandActor::Policy
    );
}

#[test]
fn the_policy_resumes_only_a_task_whose_attempt_is_due() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    let refused = fx.control.auto_resume(&task("task-1"), 1);
    assert!(
        matches!(refused, Err(OrchestrationError::IllegalCommand { .. })),
        "a running task: {refused:?}"
    );

    lose(&fx, "task-1", &lease, true, "gone");
    policy_resume(&fx, "task-1");
    lose(&fx, "task-1", &lease, true, "gone again");
    let record = fx.control.task(&task("task-1")).unwrap();
    assert!(record.resume.next_attempt_at.unwrap() > fx.control.now());
    let early = fx.control.auto_resume(&task("task-1"), record.generation);
    assert!(
        matches!(early, Err(OrchestrationError::IllegalCommand { .. })),
        "before its delay: {early:?}"
    );
    // The owner is never held back by the policy's schedule.
    fx.control
        .command(
            &task("task-1"),
            CommandRequest::new(OwnerCommand::Resume, "resume-1"),
        )
        .expect("an owner resume");
}

#[test]
fn a_task_record_written_before_automatic_resume_still_reads() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    fx.observe(
        "task-1",
        &lease,
        Observation::WorkloadLost { state_known: true },
    )
    .unwrap();
    fx.command("task-1", OwnerCommand::Start, "retry-1");
    let path = fx.root.paths().orchestration_task_file("task-1");
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let object = value.as_object_mut().unwrap();
    object.remove("resume").expect("the field is written");
    object
        .remove("running_since")
        .expect("the field is written");
    for receipt in object["commands"].as_array_mut().unwrap() {
        receipt
            .as_object_mut()
            .unwrap()
            .remove("actor")
            .expect("the field is written");
    }
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();

    let record = fx
        .reopen()
        .task(&task("task-1"))
        .expect("an older record reads");

    assert_eq!(record.resume, ResumeState::default());
    assert_eq!(record.running_since, None);
    assert_eq!(record.commands.len(), 1);
    assert_eq!(record.commands[0].actor, CommandActor::Owner);
}

#[test]
fn a_partial_resume_state_fills_the_rest_with_defaults() {
    let state: ResumeState = serde_json::from_value(serde_json::json!({
        "consecutive_losses": 2,
        "last_loss": {
            "from": "running",
            "at": "2026-10-10T12:00:00Z",
            "lease_epoch": 4
        }
    }))
    .expect("a partial resume state reads");

    assert_eq!(state.consecutive_losses, 2);
    assert_eq!(state.next_attempt_at, None);
    assert_eq!(state.exhausted, None);
    assert_eq!(state.uncounted_losses, 0);
    assert!(!state.last_loss_uncounted);
    let loss = state.last_loss.expect("the loss");
    assert_eq!(loss.from, RunnerState::Running);
    assert_eq!(loss.lease_epoch, 4);
    assert_eq!(loss.reason, None);
}

#[test]
fn a_full_resume_state_round_trips() {
    let at = Utc.with_ymd_and_hms(2026, 10, 10, 12, 0, 0).unwrap();
    let state = ResumeState {
        consecutive_losses: 6,
        next_attempt_at: Some(at + Duration::minutes(2)),
        last_loss: Some(WorkloadLoss {
            termination: None,
            runner_problem: None,
            from: RunnerState::PauseRequested,
            at,
            lease_epoch: 3,
            reason: Some("pod deleted".to_string()),
            cause: None,
        }),
        exhausted: Some(ResumeExhaustion {
            reason: "could not resume automatically: pod deleted".to_string(),
            at,
            announced: true,
        }),
        uncounted_losses: 2,
        last_loss_uncounted: true,
    };
    assert!(!state.is_empty());

    let json = serde_json::to_value(&state).unwrap();
    assert_eq!(json["last_loss"]["from"], "pause_requested");
    assert_eq!(json["exhausted"]["announced"], true);
    assert_eq!(json["uncounted_losses"], 2);
    assert_eq!(json["last_loss_uncounted"], true);
    let back: ResumeState = serde_json::from_value(json).unwrap();
    assert_eq!(back, state);
}

#[test]
fn the_automatic_resume_events_round_trip() {
    for kind in [
        TaskEventKind::AutoResumed {
            attempt: 2,
            limit: 5,
            loss_reason: Some("runner process exited".to_string()),
        },
        TaskEventKind::AutoResumed {
            attempt: 1,
            limit: 5,
            loss_reason: None,
        },
        TaskEventKind::AutoResumeExhausted {
            attempts: 5,
            reason: "could not resume automatically: runner process exited".to_string(),
        },
        TaskEventKind::ControllerReported {
            observation: Observation::LossConfirmed,
            lease_epoch: 7,
        },
    ] {
        let json = serde_json::to_value(&kind).unwrap();
        let back: TaskEventKind = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(back, kind, "{json}");
    }

    let json = serde_json::to_value(TaskEventKind::AutoResumed {
        attempt: 3,
        limit: 5,
        loss_reason: None,
    })
    .unwrap();
    assert_eq!(json["type"], "auto_resumed");
    let exhausted = serde_json::to_value(TaskEventKind::AutoResumeExhausted {
        attempts: 5,
        reason: "x".to_string(),
    })
    .unwrap();
    assert_eq!(exhausted["type"], "auto_resume_exhausted");
    let confirmed = serde_json::to_value(Observation::LossConfirmed).unwrap();
    assert_eq!(confirmed, serde_json::json!({ "kind": "loss_confirmed" }));

    // Written without its optional reason, the event still reads.
    let bare: TaskEventKind = serde_json::from_value(serde_json::json!({
        "type": "auto_resumed", "attempt": 1, "limit": 5
    }))
    .unwrap();
    assert_eq!(
        bare,
        TaskEventKind::AutoResumed {
            attempt: 1,
            limit: 5,
            loss_reason: None
        }
    );
}

#[test]
fn a_malformed_automatic_resume_event_is_an_error_not_a_guess() {
    // A known type with missing fields is corrupt, not newer: it must not
    // be swallowed as an unrecognized event.
    let result = serde_json::from_value::<TaskEventKind>(serde_json::json!({
        "type": "auto_resume_exhausted", "attempts": 5
    }));
    assert!(result.is_err());
}

/// A stream frame as a newer server would send it, with `kind` spliced in.
fn newer_frame(kind: serde_json::Value) -> String {
    serde_json::json!({
        "cursor": "task-1:9",
        "event": {
            "sequence": 9,
            "task_id": "task-1",
            "at": "2026-10-10T12:00:00Z",
            "runner_state": "interrupted",
            "generation": 2,
            "kind": kind
        }
    })
    .to_string()
}

#[test]
fn a_client_keeps_a_stream_frame_whose_event_or_observation_it_does_not_know() {
    use narsor_engine::controller_protocol::ControlEventEnvelope;

    // An event type from a newer version.
    let frame = newer_frame(serde_json::json!({ "type": "resumed_by_magic", "extra": [1, 2] }));
    let envelope: ControlEventEnvelope =
        serde_json::from_str(&frame).expect("a newer event type still decodes");
    assert_eq!(envelope.event.kind, TaskEventKind::Unrecognized);
    assert_eq!(envelope.cursor, "task-1:9", "the cursor still advances");
    assert_eq!(envelope.event.runner_state, RunnerState::Interrupted);

    // A controller report of an observation from a newer version.
    let frame = newer_frame(serde_json::json!({
        "type": "controller_reported",
        "observation": { "kind": "workload_teleported" },
        "lease_epoch": 3
    }));
    let envelope: ControlEventEnvelope =
        serde_json::from_str(&frame).expect("a newer observation still decodes");
    assert_eq!(
        envelope.event.kind,
        TaskEventKind::ControllerReported {
            observation: Observation::Unrecognized,
            lease_epoch: 3,
        }
    );

    // The confirmation this version introduces decodes as itself.
    let frame = newer_frame(serde_json::json!({
        "type": "controller_reported",
        "observation": { "kind": "loss_confirmed" },
        "lease_epoch": 3
    }));
    let envelope: ControlEventEnvelope = serde_json::from_str(&frame).unwrap();
    assert_eq!(
        envelope.event.kind,
        TaskEventKind::ControllerReported {
            observation: Observation::LossConfirmed,
            lease_epoch: 3,
        }
    );
}

// ---------------------------------------------------------------------------
// Automatic resume: counting losses and the owner's reset (U2)
// ---------------------------------------------------------------------------

/// A lease that outlives every clock advance of these tests.
fn long_lease(fx: &Fixture, controller: &str) -> BackendLease {
    fx.control
        .acquire_lease(controller, Duration::days(1))
        .expect("acquire lease")
}

/// Reports a loss of the task's workload, with the controller's reason.
fn lose(
    fx: &Fixture,
    id: &str,
    lease: &BackendLease,
    state_known: bool,
    detail: &str,
) -> TaskRecord {
    let generation = fx.control.task(&task(id)).unwrap().generation;
    let mut loss = report(
        id,
        lease,
        generation,
        Observation::WorkloadLost { state_known },
        None,
    );
    loss.summary.detail = Some(detail.to_string());
    fx.control.report(loss).expect("loss report").task
}

/// Resumes the task the way the resume policy does, once its attempt is
/// due: the clock moves on to it first.
fn policy_resume(fx: &Fixture, id: &str) -> TaskRecord {
    let record = fx.control.task(&task(id)).unwrap();
    if let Some(due) = record.resume.next_attempt_at {
        let wait = due - fx.control.now();
        if wait > Duration::zero() {
            fx.clock.advance(wait);
        }
    }
    fx.control
        .auto_resume(&task(id), record.generation)
        .expect("policy resume")
        .task
}

/// Resumes the task by the policy and loses the new workload before its
/// runner was ready: one more consecutive loss.
fn lose_again_while_provisioning(
    fx: &Fixture,
    id: &str,
    lease: &BackendLease,
    detail: &str,
) -> TaskRecord {
    policy_resume(fx, id);
    lose(fx, id, lease, true, detail)
}

#[test]
fn a_loss_after_a_stable_run_starts_the_count_anew_and_is_due_now() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    lose(&fx, "task-1", &lease, true, "first");
    lose_again_while_provisioning(&fx, "task-1", &lease, "second");
    policy_resume(&fx, "task-1");
    fx.observe("task-1", &lease, Observation::RunnerReady)
        .expect("runner ready");
    fx.clock.advance(Duration::minutes(11));

    let lost = lose(&fx, "task-1", &lease, true, "the runner's workload exited");

    assert_eq!(lost.runner_state, RunnerState::Interrupted);
    assert_eq!(lost.resume.consecutive_losses, 1);
    assert_eq!(lost.resume.next_attempt_at, Some(fx.clock.now()));
    assert_eq!(lost.resume.exhausted, None);
    let loss = lost.resume.last_loss.expect("the loss is remembered");
    assert_eq!(loss.from, RunnerState::Running);
    assert_eq!(loss.at, fx.clock.now());
    assert_eq!(loss.lease_epoch, lease.epoch);
    assert_eq!(loss.reason.as_deref(), Some("the runner's workload exited"));
}

#[test]
fn a_loss_soon_after_the_runner_was_ready_counts_as_consecutive() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    let running = fx.running("task-1", &lease);
    assert_eq!(running.running_since, Some(fx.clock.now()));
    fx.clock.advance(Duration::minutes(9));

    let lost = lose(&fx, "task-1", &lease, true, "exited");

    assert_eq!(lost.resume.consecutive_losses, 1);
    assert_eq!(lost.resume.next_attempt_at, Some(fx.clock.now()));

    // The resumed runner is ready again, and lost again within the window.
    policy_resume(&fx, "task-1");
    let ready = fx
        .observe("task-1", &lease, Observation::RunnerReady)
        .unwrap();
    assert_eq!(ready.running_since, Some(fx.clock.now()));
    fx.clock.advance(Duration::minutes(9));
    let lost = lose(&fx, "task-1", &lease, true, "exited");
    assert_eq!(lost.resume.consecutive_losses, 2);
    assert_eq!(
        lost.resume.next_attempt_at,
        Some(fx.clock.now() + Duration::seconds(30))
    );
}

#[test]
fn a_loss_while_provisioning_counts_and_follows_the_delay_table() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.create("task-1");
    fx.observe("task-1", &lease, Observation::StartAccepted)
        .unwrap();

    let first = lose(
        &fx,
        "task-1",
        &lease,
        true,
        "the backend refused the workload",
    );
    assert_eq!(first.resume.consecutive_losses, 1);
    assert_eq!(first.resume.next_attempt_at, Some(fx.clock.now()));
    assert_eq!(
        first.resume.last_loss.as_ref().unwrap().from,
        RunnerState::Provisioning
    );

    let expected = [
        (2, Duration::seconds(30)),
        (3, Duration::minutes(2)),
        (4, Duration::minutes(10)),
        (5, Duration::minutes(30)),
    ];
    for (count, delay) in expected {
        fx.clock.advance(Duration::seconds(1));
        let lost = lose_again_while_provisioning(&fx, "task-1", &lease, "refused");
        assert_eq!(lost.resume.consecutive_losses, count);
        assert_eq!(lost.resume.next_attempt_at, Some(fx.clock.now() + delay));
        assert_eq!(lost.resume.exhausted, None, "attempt {count} is planned");
    }
}

/// [`lose`] with the provisioning failure `cause` the backend named.
fn lose_with_cause(
    fx: &Fixture,
    id: &str,
    lease: &BackendLease,
    cause: ProvisioningFailureCause,
    detail: &str,
) -> TaskRecord {
    let generation = fx.control.task(&task(id)).unwrap().generation;
    let mut loss = report(
        id,
        lease,
        generation,
        Observation::WorkloadLost { state_known: true },
        None,
    );
    loss.summary.detail = Some(detail.to_string());
    loss.summary.cause = Some(cause);
    fx.control.report(loss).expect("loss report").task
}

#[test]
fn a_runner_that_cannot_get_a_declared_secret_is_not_resumed_automatically() {
    // #325: the runner reports `secret_unavailable` and exits 3; another
    // attempt finds the same missing key until the owner sets it.
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    let mut broken = safe_point_snapshot(1);
    broken.problem = Some(narsor_engine::controller_protocol::RunnerProblem {
        code: "secret_unavailable".into(),
        message: "secret 'github-token' cannot be delivered: \
                  '/run/narsor/secrets/github-token' is not mounted"
            .into(),
    });
    fx.control
        .record_runner_snapshot(&task("task-1"), "pod-1", 1, broken)
        .expect("the runner reports its problem");
    let generation = fx.control.task(&task("task-1")).unwrap().generation;
    let mut loss = report(
        "task-1",
        &lease,
        generation,
        Observation::WorkloadLost { state_known: true },
        None,
    );
    loss.summary.detail = Some("the runner's workload exited with code 3".into());
    let ended = narsor_protocol::controller::WorkloadTermination::new(
        Some(3),
        Some("Error".into()),
        Some("secret 'github-token' cannot be delivered".into()),
    );
    loss.summary.termination = Some(ended.clone());

    let lost = fx.control.report(loss).expect("loss report").task;

    // How the runner ended stays in the task record after its Pod is gone.
    let kept = lost.resume.last_loss.clone().expect("the loss");
    assert_eq!(kept.termination, Some(ended));
    assert_eq!(
        kept.runner_problem.map(|problem| problem.code),
        Some("secret_unavailable".into())
    );

    assert_eq!(lost.runner_state, RunnerState::Interrupted);
    assert!(
        !lost.auto_resume_due(fx.clock.now()),
        "a missing secret is permanent: no automatic resume"
    );
    assert_eq!(lost.resume.next_attempt_at, None);
    let reason = lost.resume.exhausted.expect("the owner decides").reason;
    for part in ["github-token", "narsor-task-secrets", "resume"] {
        assert!(reason.contains(part), "{part} missing from: {reason}");
    }
}

#[test]
fn a_loss_confirmed_after_unknown_keeps_how_the_workload_ended() {
    // #325: the loss remembered at `Unknown` saw no workload; the
    // confirmation carries its end and the runner's missing secret before
    // the controller removes the dead Pod.
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    let before = unknown(&fx, "task-1", &lease);
    assert_eq!(before.resume.last_loss.unwrap().termination, None);
    let mut broken = safe_point_snapshot(1);
    broken.problem = Some(narsor_engine::controller_protocol::RunnerProblem {
        code: "secret_unavailable".into(),
        message: "secret 'github-token' cannot be delivered".into(),
    });
    fx.control
        .record_runner_snapshot(&task("task-1"), "pod-1", 1, broken)
        .expect("the runner reports its problem");
    let mut confirmation = report(
        "task-1",
        &lease,
        before.generation,
        Observation::LossConfirmed,
        None,
    );
    let ended =
        narsor_protocol::controller::WorkloadTermination::new(Some(3), Some("Error".into()), None);
    confirmation.summary.termination = Some(ended.clone());

    let confirmed = fx.control.report(confirmation).expect("confirmation").task;

    assert_eq!(confirmed.runner_state, RunnerState::Interrupted);
    let kept = confirmed.resume.last_loss.expect("the loss");
    assert_eq!(kept.termination, Some(ended));
    assert_eq!(
        kept.runner_problem.map(|problem| problem.code),
        Some("secret_unavailable".into())
    );
    assert!(
        confirmed.resume.exhausted.is_some(),
        "a missing secret stops automatic resume at once"
    );
}

#[test]
fn a_permanent_provisioning_failure_is_not_retried_and_a_passing_one_is() {
    // #308: another attempt fails the same way until somebody acts.
    let cases = [
        (ProvisioningFailureCause::QuotaExceeded, false),
        (ProvisioningFailureCause::ImageUnavailable, false),
        (ProvisioningFailureCause::Refused, false),
        (ProvisioningFailureCause::Unschedulable, true),
        (ProvisioningFailureCause::Unknown, true),
    ];
    for (cause, retried) in cases {
        let fx = Fixture::new();
        let lease = long_lease(&fx, "controller-a");
        fx.create("task-1");
        fx.observe("task-1", &lease, Observation::StartAccepted)
            .unwrap();

        let lost = lose_with_cause(&fx, "task-1", &lease, cause, "pods is forbidden");

        assert_eq!(lost.runner_state, RunnerState::Interrupted, "{cause:?}");
        assert_eq!(
            lost.resume.last_loss.as_ref().unwrap().cause,
            Some(cause),
            "{cause:?}"
        );
        assert_eq!(lost.auto_resume_due(fx.clock.now()), retried, "{cause:?}");
        if retried {
            assert_eq!(
                lost.resume.next_attempt_at,
                Some(fx.clock.now()),
                "{cause:?}"
            );
            assert_eq!(lost.resume.exhausted, None, "{cause:?}");
        } else {
            assert_eq!(lost.resume.next_attempt_at, None, "{cause:?}");
            let exhausted = lost.resume.exhausted.expect("the owner decides");
            assert_eq!(
                exhausted.reason, "could not resume automatically: pods is forbidden",
                "{cause:?}"
            );
        }
    }
}

#[test]
fn a_quota_refusal_after_the_owners_start_shows_the_quota_again_and_is_not_retried() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.create("task-1");
    fx.observe("task-1", &lease, Observation::StartAccepted)
        .unwrap();
    let quota = ProvisioningFailureCause::QuotaExceeded;
    lose_with_cause(&fx, "task-1", &lease, quota, "exceeded quota: first");

    fx.command("task-1", OwnerCommand::Start, "owner-start");
    fx.observe("task-1", &lease, Observation::StartAccepted)
        .unwrap();
    let second = lose_with_cause(&fx, "task-1", &lease, quota, "exceeded quota: second");

    assert_eq!(second.runner_state, RunnerState::Interrupted);
    assert_eq!(second.observed.unwrap().summary.cause, Some(quota));
    assert_eq!(second.resume.last_loss.unwrap().cause, Some(quota));
    assert_eq!(
        second.resume.exhausted.unwrap().reason,
        "could not resume automatically: exceeded quota: second"
    );
    assert!(!fx
        .control
        .task(&task("task-1"))
        .unwrap()
        .auto_resume_due(fx.clock.now()));
    let resumed_by_policy = fx
        .control
        .events_since(&task("task-1"), 0)
        .unwrap()
        .into_iter()
        .any(|event| matches!(event.kind, TaskEventKind::AutoResumed { .. }));
    assert!(!resumed_by_policy, "the policy never retried the quota");
}

#[test]
fn the_sixth_consecutive_loss_exhausts_the_policy_with_the_last_reason() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    lose(&fx, "task-1", &lease, true, "exited");
    for _ in 2..=5 {
        lose_again_while_provisioning(&fx, "task-1", &lease, "exited");
    }
    let fifth = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(fifth.resume.consecutive_losses, 5);
    assert_eq!(
        fifth.resume.next_attempt_at,
        Some(fx.clock.now() + Duration::minutes(30))
    );

    fx.clock.advance(Duration::minutes(30));
    let sixth = lose_again_while_provisioning(
        &fx,
        "task-1",
        &lease,
        "the runner's workload failed before it was ready",
    );

    assert_eq!(sixth.runner_state, RunnerState::Interrupted);
    assert_eq!(sixth.resume.consecutive_losses, 6);
    assert_eq!(sixth.resume.next_attempt_at, None, "no further attempt");
    let exhausted = sixth.resume.exhausted.expect("the policy gave up");
    assert_eq!(
        exhausted.reason,
        "could not resume automatically: the runner's workload failed before it was ready"
    );
    assert_eq!(exhausted.at, fx.clock.now());
    assert!(!exhausted.announced, "the policy announces it later");
}

#[test]
fn a_shorter_policy_exhausts_sooner() {
    let root = TempRoot::new();
    let clock = ManualClock::new();
    let control =
        ControlPlane::with_clock(root.paths(), clock.clone()).with_resume_policy(ResumePolicy {
            attempt_delays: vec![Duration::zero(), Duration::seconds(1)],
            stability_window: Duration::seconds(5),
        });
    assert_eq!(control.resume_policy().limit(), 2);
    let fx = Fixture {
        root,
        clock,
        control,
    };
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    lose(&fx, "task-1", &lease, true, "exited");
    let second = lose_again_while_provisioning(&fx, "task-1", &lease, "exited");
    assert_eq!(
        second.resume.next_attempt_at,
        Some(fx.clock.now() + Duration::seconds(1))
    );

    let third = lose_again_while_provisioning(&fx, "task-1", &lease, "exited");
    assert!(third.resume.exhausted.is_some());

    // The window is the policy's too: five seconds of running start anew.
    fx.command("task-1", OwnerCommand::Start, "owner-start");
    fx.observe("task-1", &lease, Observation::RunnerReady)
        .unwrap();
    fx.clock.advance(Duration::seconds(5));
    let stable = lose(&fx, "task-1", &lease, true, "exited");
    assert_eq!(stable.resume.consecutive_losses, 1);
}

#[test]
fn the_default_policy_is_five_attempts_with_a_ten_minute_window() {
    let policy = ResumePolicy::default();
    assert_eq!(policy.limit(), 5);
    assert_eq!(
        policy.attempt_delays,
        vec![
            Duration::zero(),
            Duration::seconds(30),
            Duration::minutes(2),
            Duration::minutes(10),
            Duration::minutes(30),
        ]
    );
    assert_eq!(policy.stability_window, Duration::minutes(10));
}

#[test]
fn a_loss_while_pausing_plans_no_resume() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    fx.command("task-1", OwnerCommand::Pause, "pause-1");

    let lost = lose(&fx, "task-1", &lease, true, "exited before a safe point");

    assert_eq!(lost.runner_state, RunnerState::Interrupted);
    assert_eq!(lost.resume.next_attempt_at, None, "waits for the owner");
    assert_eq!(lost.resume.consecutive_losses, 0);
    assert_eq!(lost.resume.exhausted, None);
    // Nothing runs and nothing is planned: not shown as running.
    assert_eq!(
        lost.task_state(),
        narsor_engine::orchestration::TaskState::Paused
    );
    assert_eq!(
        lost.resume.last_loss.unwrap().from,
        RunnerState::PauseRequested
    );
}

#[test]
fn a_loss_while_pausing_confirmed_through_unknown_plans_no_resume() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    fx.command("task-1", OwnerCommand::Pause, "pause-1");
    let unknown = lose(&fx, "task-1", &lease, false, "cannot observe");
    assert_eq!(unknown.runner_state, RunnerState::Unknown);
    assert_eq!(unknown.resume.next_attempt_at, None);
    assert_eq!(
        unknown.resume.last_loss.as_ref().unwrap().from,
        RunnerState::PauseRequested,
        "the origin is remembered before the confirmation"
    );
    fx.clock.advance(Duration::minutes(3));

    let confirmed = fx
        .observe("task-1", &lease, Observation::LossConfirmed)
        .unwrap();

    assert_eq!(confirmed.runner_state, RunnerState::Interrupted);
    assert_eq!(confirmed.resume.next_attempt_at, None);
    assert_eq!(confirmed.resume.consecutive_losses, 0);
    assert_eq!(
        confirmed.resume.last_loss.unwrap().from,
        RunnerState::PauseRequested
    );
}

#[test]
fn a_confirmed_loss_is_counted_as_of_when_the_workload_was_lost() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    fx.clock.advance(Duration::minutes(9));
    let unknown = lose(&fx, "task-1", &lease, false, "cannot observe");
    let lost_at = fx.clock.now();
    assert_eq!(unknown.resume.consecutive_losses, 0, "not counted yet");
    fx.clock.advance(Duration::minutes(5));

    let confirmed = fx
        .observe("task-1", &lease, Observation::LossConfirmed)
        .unwrap();

    // Ready for nine minutes when lost: consecutive, though fourteen have
    // passed by the confirmation.
    assert_eq!(confirmed.resume.consecutive_losses, 1);
    assert_eq!(confirmed.resume.next_attempt_at, Some(fx.clock.now()));
    let loss = confirmed.resume.last_loss.unwrap();
    assert_eq!(loss.from, RunnerState::Running);
    assert_eq!(loss.at, lost_at);
    assert_eq!(loss.reason.as_deref(), Some("cannot observe"));
}

#[test]
fn a_loss_found_under_a_newer_lease_epoch_than_the_launch_keeps_the_count() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    lose(&fx, "task-1", &lease, true, "exited");
    let second = lose_again_while_provisioning(&fx, "task-1", &lease, "exited");
    assert_eq!(second.resume.consecutive_losses, 2);
    policy_resume(&fx, "task-1");
    fx.observe("task-1", &lease, Observation::RunnerReady)
        .unwrap();

    // The controller restarts: same identity, next epoch, and the first
    // thing it sees is the workload gone.
    let restarted = long_lease(&fx, "controller-a");
    assert!(restarted.epoch > lease.epoch);
    let lost = lose(
        &fx,
        "task-1",
        &restarted,
        true,
        "the runner's workload disappeared",
    );

    assert_eq!(
        lost.resume.consecutive_losses, 2,
        "a restart costs no attempt"
    );
    assert_eq!(lost.resume.next_attempt_at, Some(fx.clock.now()));
    assert_eq!(lost.resume.exhausted, None);
    assert_eq!(lost.resume.last_loss.unwrap().lease_epoch, restarted.epoch);

    // The resume is ordered under the new epoch, so its loss counts again.
    let again = lose_again_while_provisioning(&fx, "task-1", &restarted, "exited");
    assert_eq!(again.resume.consecutive_losses, 3);
}

#[test]
fn a_restart_loss_after_a_stable_run_starts_the_count_anew() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    lose(&fx, "task-1", &lease, true, "exited");
    lose_again_while_provisioning(&fx, "task-1", &lease, "exited");
    policy_resume(&fx, "task-1");
    fx.observe("task-1", &lease, Observation::RunnerReady)
        .unwrap();
    fx.clock.advance(Duration::minutes(11));

    let restarted = long_lease(&fx, "controller-a");
    let lost = lose(&fx, "task-1", &restarted, true, "disappeared");
    assert_eq!(lost.resume.consecutive_losses, 0, "the stable run reset it");
    assert_eq!(lost.resume.next_attempt_at, Some(fx.clock.now()));

    policy_resume(&fx, "task-1");
    fx.observe("task-1", &restarted, Observation::RunnerReady)
        .unwrap();
    fx.clock.advance(Duration::minutes(1));
    let quick = lose(&fx, "task-1", &restarted, true, "exited");

    assert_eq!(quick.resume.consecutive_losses, 1, "attempt 1 again");
    assert_eq!(quick.resume.next_attempt_at, Some(fx.clock.now()));
}

/// Resumes the task by the policy, restarts its controller (the next lease
/// epoch) and loses the workload under it: a loss the policy may leave
/// uncounted.
fn lose_after_a_restart(fx: &Fixture, id: &str) -> (TaskRecord, BackendLease) {
    policy_resume(fx, id);
    let restarted = long_lease(fx, "controller-a");
    let lost = lose(fx, id, &restarted, true, "the controller restarted");
    (lost, restarted)
}

#[test]
fn a_controller_that_keeps_restarting_gets_only_so_many_free_resumes() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    lose(&fx, "task-1", &lease, true, "exited");
    let limit = ResumePolicy::default().limit();

    for free in 1..=limit {
        let (lost, _) = lose_after_a_restart(&fx, "task-1");
        assert_eq!(lost.resume.consecutive_losses, 1, "free loss {free}");
        assert_eq!(lost.resume.uncounted_losses, free);
        assert!(lost.resume.last_loss_uncounted);
        assert_eq!(lost.resume.next_attempt_at, Some(fx.clock.now()));
    }

    // Past the limit a restart loss counts like any other.
    let (counted, _) = lose_after_a_restart(&fx, "task-1");
    assert_eq!(counted.resume.consecutive_losses, 2);
    assert!(!counted.resume.last_loss_uncounted);
    assert_eq!(
        counted.resume.next_attempt_at,
        Some(fx.clock.now() + Duration::seconds(30))
    );
    let mut last = counted;
    while last.resume.exhausted.is_none() {
        let (lost, _) = lose_after_a_restart(&fx, "task-1");
        last = lost;
    }
    assert_eq!(last.resume.consecutive_losses, limit + 1);
    assert_eq!(last.resume.next_attempt_at, None, "the crash loop ends");
}

#[test]
fn six_restart_losses_in_a_row_do_not_exhaust_the_policy() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    let restarted = long_lease(&fx, "controller-a");
    let mut last = lose(&fx, "task-1", &restarted, true, "restarted");
    for _ in 2..=6 {
        last = lose_after_a_restart(&fx, "task-1").0;
    }

    assert_eq!(last.resume.exhausted, None);
    assert_eq!(last.resume.consecutive_losses, 1, "the sixth is attempt 1");
    assert_eq!(last.resume.next_attempt_at, Some(fx.clock.now()));
}

#[test]
fn a_resume_after_an_uncounted_loss_says_attempt_zero() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    lose(&fx, "task-1", &lease, true, "exited");
    lose_again_while_provisioning(&fx, "task-1", &lease, "exited");
    lose_after_a_restart(&fx, "task-1");

    let resumed = policy_resume(&fx, "task-1");

    let attempts: Vec<u32> = fx
        .control
        .events_since(&task("task-1"), 0)
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind {
            TaskEventKind::AutoResumed { attempt, .. } => Some(attempt),
            _ => None,
        })
        .collect();
    assert_eq!(attempts, vec![1, 2, 0], "no counted attempt is repeated");
    assert_eq!(resumed.resume.consecutive_losses, 2);
}

#[test]
fn an_owner_resume_forgets_the_uncounted_losses() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    lose(&fx, "task-1", &lease, true, "exited");
    lose_after_a_restart(&fx, "task-1");

    let resumed = fx.command("task-1", OwnerCommand::Resume, "owner-resume");

    assert!(resumed.resume.is_empty());
}

#[test]
fn a_loss_after_the_new_controller_saw_the_workload_alive_counts() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    let restarted = long_lease(&fx, "controller-a");
    let mut alive = report("task-1", &restarted, 1, Observation::Status, None);
    alive.summary.detail = Some("running".to_string());
    fx.control
        .report(alive)
        .expect("status from the new controller");

    let lost = lose(&fx, "task-1", &restarted, true, "exited");

    assert_eq!(lost.resume.consecutive_losses, 1, "counted like any loss");
}

#[test]
fn an_owner_start_or_resume_resets_an_exhausted_resume_state() {
    for command in [OwnerCommand::Start, OwnerCommand::Resume] {
        let fx = Fixture::new();
        let lease = long_lease(&fx, "controller-a");
        fx.running("task-1", &lease);
        lose(&fx, "task-1", &lease, true, "exited");
        for _ in 2..=6 {
            lose_again_while_provisioning(&fx, "task-1", &lease, "exited");
        }
        let exhausted = fx.control.task(&task("task-1")).unwrap();
        assert!(exhausted.resume.exhausted.is_some());

        let resumed = fx.command("task-1", command, "owner-retry");

        assert_eq!(resumed.runner_state, RunnerState::Provisioning);
        assert!(resumed.resume.is_empty(), "{command:?} resets the count");
        assert_eq!(resumed.running_since, None);
        let lost = lose(&fx, "task-1", &lease, true, "exited");
        assert_eq!(lost.resume.consecutive_losses, 1, "counting starts over");
    }
}

#[test]
fn an_owner_resume_of_an_unknown_task_forgets_its_loss() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    lose(&fx, "task-1", &lease, false, "cannot observe");

    let resumed = fx.command("task-1", OwnerCommand::Start, "owner-start");

    assert!(resumed.resume.is_empty());
}

#[test]
fn a_policy_resume_keeps_the_count_and_uses_up_the_planned_attempt() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    lose(&fx, "task-1", &lease, true, "exited");
    let second = lose_again_while_provisioning(&fx, "task-1", &lease, "exited");
    assert_eq!(second.resume.consecutive_losses, 2);

    let resumed = policy_resume(&fx, "task-1");

    assert_eq!(resumed.runner_state, RunnerState::Provisioning);
    assert_eq!(resumed.resume.consecutive_losses, 2);
    assert_eq!(resumed.resume.next_attempt_at, None);
    assert!(resumed.resume.last_loss.is_some());
}

#[test]
fn later_controller_reports_keep_the_exhaustion() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    lose(&fx, "task-1", &lease, true, "exited");
    for _ in 2..=6 {
        lose_again_while_provisioning(&fx, "task-1", &lease, "exited");
    }
    let record = fx.control.task(&task("task-1")).unwrap();
    let (exhausted, generation) = (record.resume, record.generation);
    assert!(exhausted.exhausted.is_some());

    let mut status = report("task-1", &lease, generation, Observation::Status, None);
    status.summary.detail = Some("nothing to do".to_string());
    let after_status = fx.control.report(status).unwrap().task;
    let mut repeated = report(
        "task-1",
        &lease,
        generation,
        Observation::WorkloadLost { state_known: true },
        None,
    );
    repeated.summary.detail = Some("still gone".to_string());
    let after_loss = fx.control.report(repeated).unwrap().task;
    let after_confirmation = fx
        .observe("task-1", &lease, Observation::LossConfirmed)
        .unwrap();

    assert_eq!(after_status.resume, exhausted);
    assert_eq!(
        after_loss.resume, exhausted,
        "a repeated loss is not recounted"
    );
    assert_eq!(after_confirmation.resume, exhausted);
}

/// Rewrites the stored record as a version before the resume policy wrote
/// it: no resume state, no running mark, no workload epoch.
fn strip_resume_fields(fx: &Fixture, id: &str) {
    let path = fx.root.paths().orchestration_task_file(id);
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let object = value.as_object_mut().unwrap();
    object.remove("resume");
    object.remove("running_since");
    object.remove("workload_epoch");
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
}

#[test]
fn a_task_interrupted_before_the_policy_is_resumed_unless_lost_while_pausing() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("running-1", &lease);
    lose(
        &fx,
        "running-1",
        &lease,
        true,
        "the runner's workload exited",
    );
    let lost_at = fx.clock.now();
    fx.running("pausing-1", &lease);
    fx.command("pausing-1", OwnerCommand::Pause, "pause-1");
    lose(&fx, "pausing-1", &lease, true, "exited before a safe point");
    for id in ["running-1", "pausing-1"] {
        strip_resume_fields(&fx, id);
        assert!(fx.control.task(&task(id)).unwrap().resume.is_empty());
    }
    fx.clock.advance(Duration::hours(2));

    let recovery = fx.reopen().recover().expect("recover");

    assert_eq!(recovery.adopted_losses.len(), 2);
    let running = fx.control.task(&task("running-1")).unwrap();
    assert_eq!(running.runner_state, RunnerState::Interrupted);
    assert_eq!(running.resume.consecutive_losses, 1, "a fresh loss");
    assert_eq!(running.resume.next_attempt_at, Some(fx.clock.now()));
    let loss = running.resume.last_loss.unwrap();
    assert_eq!(loss.from, RunnerState::Running);
    assert_eq!(loss.at, lost_at, "read from the event log");
    assert_eq!(loss.lease_epoch, lease.epoch);
    assert_eq!(loss.reason.as_deref(), Some("the runner's workload exited"));

    let pausing = fx.control.task(&task("pausing-1")).unwrap();
    assert_eq!(pausing.resume.next_attempt_at, None, "waits for the owner");
    assert_eq!(
        pausing.resume.last_loss.unwrap().from,
        RunnerState::PauseRequested
    );

    // Adopted once: a second recovery changes nothing.
    let again = fx.reopen().recover().expect("recover again");
    assert!(again.adopted_losses.is_empty());
}

#[test]
fn a_task_unknown_before_the_policy_is_counted_once_confirmed() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    lose(&fx, "task-1", &lease, false, "cannot observe");
    strip_resume_fields(&fx, "task-1");

    let recovery = fx.reopen().recover().expect("recover");

    assert_eq!(recovery.adopted_losses, vec![task("task-1")]);
    let adopted = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(adopted.runner_state, RunnerState::Unknown);
    assert_eq!(
        adopted.resume.next_attempt_at, None,
        "nothing confirmed yet"
    );
    assert_eq!(
        adopted.resume.last_loss.as_ref().unwrap().from,
        RunnerState::Running
    );

    let confirmed = fx
        .observe("task-1", &lease, Observation::LossConfirmed)
        .unwrap();
    assert_eq!(confirmed.resume.consecutive_losses, 1);
    assert_eq!(confirmed.resume.next_attempt_at, Some(fx.clock.now()));
}

#[test]
fn an_unreadable_legacy_event_log_skips_only_its_task() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    for id in ["broken-1", "fine-1"] {
        fx.running(id, &lease);
        lose(&fx, id, &lease, true, "exited");
        strip_resume_fields(&fx, id);
    }
    let first_event = fx.root.paths().orchestration_task_event_file("broken-1", 1);
    fs::write(&first_event, b"not an event").unwrap();

    let recovery = fx.reopen().recover().expect("recovery still succeeds");

    assert_eq!(recovery.adopted_losses, vec![task("fine-1")]);
    assert!(fx
        .control
        .task(&task("broken-1"))
        .unwrap()
        .resume
        .is_empty());
}

/// The daemon's startup goes through the same function this test calls: a
/// task lost before the resume policy is adopted without a daemon process.
#[test]
fn the_daemons_startup_recovery_adopts_a_loss_from_before_the_policy() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    lose(&fx, "task-1", &lease, true, "exited");
    strip_resume_fields(&fx, "task-1");

    narsor_server::runtime::recover_orchestration_at_startup(fx.reopen());

    let adopted = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(adopted.resume.consecutive_losses, 1);
    assert!(adopted.auto_resume_due(fx.clock.now()));
}

#[test]
fn recovery_leaves_tasks_that_were_not_lost_and_current_losses_alone() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("running-1", &lease);
    fx.running("lost-1", &lease);
    let lost = lose(&fx, "lost-1", &lease, true, "exited");

    let recovery = fx.reopen().recover().expect("recover");

    assert!(recovery.adopted_losses.is_empty());
    assert!(fx
        .control
        .task(&task("running-1"))
        .unwrap()
        .resume
        .is_empty());
    assert_eq!(fx.control.task(&task("lost-1")).unwrap(), lost);
}

#[test]
fn the_loss_state_tells_what_an_interrupted_task_waits_for() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    let running = fx.running("task-1", &lease);
    assert_eq!(loss_state(running.runner_state, &running.resume), None);

    let lost = lose(&fx, "task-1", &lease, true, "exited");
    let state = loss_state(lost.runner_state, &lost.resume).expect("a loss state");
    assert_eq!(
        state,
        LossState::AutoResume {
            attempt: 1,
            limit: 5
        }
    );
    assert!(!state.needs_owner());

    let exhausted = ResumeState {
        exhausted: Some(ResumeExhaustion {
            reason: "could not resume automatically: pod evicted".to_string(),
            at: fx.clock.now(),
            announced: true,
        }),
        ..ResumeState::default()
    };
    let state = loss_state(RunnerState::Interrupted, &exhausted).unwrap();
    assert!(state.needs_owner());
    let LossState::Exhausted(reason) = state else {
        panic!("exhausted: {state:?}");
    };
    assert_eq!(exhaustion_loss(&reason), "pod evicted");
    assert_eq!(exhaustion_loss("in other words"), "in other words");
}

// ---------------------------------------------------------------------------
// Rename compatibility: `lifecycle`/`paused` became `runner_state`/`stopped`
// ---------------------------------------------------------------------------

/// Drives a task to `Stopped` and returns the fixture.
fn stopped_fixture() -> Fixture {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    fx.running("task-1", &lease);
    fx.command("task-1", OwnerCommand::Pause, "pause-1");
    let stopped = fx
        .observe("task-1", &lease, Observation::PausedAtSafePoint)
        .expect("paused at a safe point");
    assert_eq!(stopped.runner_state, RunnerState::Stopped);
    fx
}

/// Rewrites every `runner_state`/`stopped` in `file` the way a build from
/// before the rename wrote it.
fn rewrite_as_old_build(file: &Path) {
    let text = fs::read_to_string(file).expect("read file");
    let old = text
        .replace("\"runner_state_after\"", "\"lifecycle_after\"")
        .replace("\"runner_state\"", "\"lifecycle\"")
        .replace("\"stopped\"", "\"paused\"");
    assert_ne!(old, text, "the file names the runner state");
    fs::write(file, old).expect("write file");
}

#[test]
fn a_task_record_is_written_with_the_new_runner_state_names() {
    let fx = stopped_fixture();
    let text = fs::read_to_string(fx.root.paths().orchestration_task_file("task-1")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["runner_state"], "stopped");
    assert!(json.get("lifecycle").is_none());
}

#[test]
fn a_task_record_written_before_the_rename_loads_as_stopped() {
    let fx = stopped_fixture();
    let paths = fx.root.paths();
    rewrite_as_old_build(&paths.orchestration_task_file("task-1"));
    let text = fs::read_to_string(paths.orchestration_task_file("task-1")).unwrap();
    assert!(
        text.contains("\"lifecycle\": \"paused\"") || text.contains("\"lifecycle\":\"paused\"")
    );

    let reopened = fx.reopen();
    assert_eq!(
        reopened.task(&task("task-1")).unwrap().runner_state,
        RunnerState::Stopped
    );
}

#[test]
fn an_event_log_written_before_the_rename_replays_on_recover() {
    let fx = stopped_fixture();
    let paths = fx.root.paths();
    let events = fs::read_dir(paths.orchestration_task_events_dir("task-1"))
        .expect("event directory")
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert!(!events.is_empty());
    for event in &events {
        if fs::read_to_string(event)
            .unwrap()
            .contains("\"runner_state\"")
        {
            rewrite_as_old_build(event);
        }
    }
    rewrite_as_old_build(&paths.orchestration_task_file("task-1"));

    let reopened = fx.reopen();
    reopened.recover().expect("recover reads the old records");
    let replayed = reopened
        .events_since(&task("task-1"), 0)
        .expect("old events decode");
    assert!(replayed
        .iter()
        .any(|event| event.runner_state == RunnerState::Stopped));
    assert_eq!(
        reopened.task(&task("task-1")).unwrap().runner_state,
        RunnerState::Stopped
    );
}

// ---------------------------------------------------------------------------
// The slot-release policy (U4, D62)
// ---------------------------------------------------------------------------

/// The launch generation of the task's current runner, as the fixture's
/// other helpers work it out.
fn launch_generation_of(record: &TaskRecord) -> u64 {
    record
        .commands
        .iter()
        .filter(|receipt| matches!(receipt.command, OwnerCommand::Start | OwnerCommand::Resume))
        .map(|receipt| receipt.generation_after)
        .max()
        .unwrap_or(1)
}

fn pending_input(id: &str) -> narsor_engine::orchestration::PendingInputRef {
    let form = serde_json::from_value(serde_json::json!({
        "execution_id": "exec-1",
        "state_id": "review",
        "action_execution_id": "act-7",
        "instruction": "Approve the plan?",
        "fields": [],
        "outputs": [],
        "episode": id,
        "requested_at": "2026-10-03T12:00:00Z",
    }))
    .expect("pending input form");
    narsor_engine::orchestration::PendingInputRef {
        id: id.to_string(),
        attempt_id: Some("act-7".to_string()),
        form,
    }
}

/// The runner of the task reports `status` (waiting on `pending`, if any).
fn runner_reports(
    fx: &Fixture,
    id: &str,
    status: ExecutionStatus,
    pending: Option<&str>,
) -> TaskRecord {
    let record = fx.control.task(&task(id)).unwrap();
    let launch_generation = launch_generation_of(&record);
    let sequence = record
        .runner
        .as_ref()
        .map_or(1, |runner| runner.snapshot.snapshot_sequence + 1);
    let mut snapshot = safe_point_snapshot(sequence);
    snapshot.safe_point = false;
    snapshot.execution_status = status;
    snapshot.pending_input = pending.map(pending_input);
    fx.control
        .record_runner_snapshot(
            &task(id),
            &format!("pod-g{launch_generation}"),
            launch_generation,
            snapshot,
        )
        .expect("runner snapshot")
        .task
}

/// What the policy does at `generation` of the task.
fn release_slot(fx: &Fixture, id: &str) -> Result<TaskRecord, OrchestrationError> {
    let generation = fx.control.task(&task(id)).unwrap().generation;
    fx.control
        .release_slot(&task(id), generation)
        .map(|outcome| outcome.task)
}

fn slot_released(fx: &Fixture, id: &str) -> Vec<TaskEventKind> {
    fx.control
        .events_since(&task(id), 0)
        .unwrap()
        .into_iter()
        .map(|event| event.kind)
        .filter(|kind| matches!(kind, TaskEventKind::SlotReleased { .. }))
        .collect()
}

#[test]
fn a_finished_task_frees_its_slot_for_the_next_one_in_the_same_recount() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-a", &lease);
    fx.create("task-b");
    fx.control.schedule(&limit(1)).expect("admission");
    assert_eq!(fx.control.task(&task("task-b")).unwrap().reservation, None);

    let finished = runner_reports(&fx, "task-a", ExecutionStatus::Completed, None);
    assert_eq!(finished.slot_release_due_at, Some(fx.clock.now()));
    let stopping = release_slot(&fx, "task-a").expect("a finished task is due at once");

    assert_eq!(stopping.runner_state, RunnerState::PauseRequested);
    assert!(
        stopping.holds_capacity(),
        "the slot stays until the safe point"
    );
    assert!(stopping.pause_requested_by_policy());
    assert_eq!(
        slot_released(&fx, "task-a"),
        vec![TaskEventKind::SlotReleased {
            reason: narsor_engine::orchestration::SlotReleaseReason::Terminal
        }]
    );
    fx.observe("task-a", &lease, Observation::PausedAtSafePoint)
        .expect("the controller reports the safe point");
    let stopped = fx.control.task(&task("task-a")).unwrap();
    assert_eq!(stopped.runner_state, RunnerState::Stopped);
    assert!(!stopped.holds_capacity());
    fx.control.schedule(&limit(1)).expect("admission");
    assert!(fx
        .control
        .task(&task("task-b"))
        .unwrap()
        .reservation
        .is_some());
}

#[test]
fn a_task_that_waits_for_its_owner_frees_its_slot_only_after_the_wait() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    let waiting = runner_reports(&fx, "task-1", ExecutionStatus::InputNeeded, Some("ask-1"));
    assert_eq!(
        waiting.slot_release_due_at,
        Some(fx.clock.now() + Duration::seconds(300))
    );

    fx.clock.advance(Duration::seconds(299));
    assert!(matches!(
        release_slot(&fx, "task-1"),
        Err(OrchestrationError::IllegalCommand { .. })
    ));
    assert_eq!(
        fx.control.task(&task("task-1")).unwrap().runner_state,
        RunnerState::Running
    );
    assert!(slot_released(&fx, "task-1").is_empty());

    fx.clock.advance(Duration::seconds(2));
    let stopping = release_slot(&fx, "task-1").expect("the wait ran out");
    assert_eq!(stopping.runner_state, RunnerState::PauseRequested);
    assert_eq!(
        slot_released(&fx, "task-1"),
        vec![TaskEventKind::SlotReleased {
            reason: narsor_engine::orchestration::SlotReleaseReason::GraceElapsed
        }]
    );
    assert_eq!(
        stopping.task_state(),
        narsor_engine::orchestration::TaskState::HumanNeeded
    );
}

#[test]
fn a_restarted_step_clears_the_wait_of_a_failed_task() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::Failed, None);
    fx.clock.advance(Duration::minutes(2));

    let running = runner_reports(&fx, "task-1", ExecutionStatus::Running, None);
    assert_eq!(running.slot_release_due_at, None);

    fx.clock.advance(Duration::minutes(4));
    assert!(matches!(
        release_slot(&fx, "task-1"),
        Err(OrchestrationError::IllegalCommand { .. })
    ));
    assert_eq!(
        fx.control.task(&task("task-1")).unwrap().runner_state,
        RunnerState::Running
    );
}

#[test]
fn a_read_moves_the_wait_later_and_only_by_more_than_the_threshold() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::InputNeeded, Some("ask-1"));
    let extension = Duration::seconds(180);

    fx.clock.advance(Duration::minutes(4));
    assert!(fx
        .control
        .extend_slot_release(&task("task-1"), extension)
        .unwrap());
    let moved = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(moved.slot_release_due_at, Some(fx.clock.now() + extension));

    // Many reads within the threshold write nothing.
    let revision = moved.revision;
    for _ in 0..20 {
        fx.clock.advance(Duration::seconds(1));
        assert!(!fx
            .control
            .extend_slot_release(&task("task-1"), extension)
            .unwrap());
    }
    assert_eq!(fx.control.task(&task("task-1")).unwrap().revision, revision);

    fx.clock.advance(Duration::seconds(70));
    // 5 min 30 s after the first snapshot: past the original 5-min wait, but
    // not past the one the read moved.
    assert!(matches!(
        release_slot(&fx, "task-1"),
        Err(OrchestrationError::IllegalCommand { .. })
    ));
    // 90 s after the last move (past the threshold) a read moves it again.
    assert!(fx
        .control
        .extend_slot_release(&task("task-1"), extension)
        .unwrap());
    assert_eq!(
        fx.control.task(&task("task-1")).unwrap().revision,
        revision + 1
    );
}

#[test]
fn a_read_does_not_hold_the_slot_of_a_finished_task() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::Completed, None);

    assert!(!fx
        .control
        .extend_slot_release(&task("task-1"), Duration::seconds(180))
        .unwrap());
    release_slot(&fx, "task-1").expect("still due at once");
}

#[test]
fn repeated_snapshots_of_the_same_wait_do_not_push_the_deadline_back() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    let first = runner_reports(&fx, "task-1", ExecutionStatus::InputNeeded, Some("ask-1"));

    for _ in 0..3 {
        fx.clock.advance(Duration::seconds(60));
        let again = runner_reports(&fx, "task-1", ExecutionStatus::InputNeeded, Some("ask-1"));
        assert_eq!(again.slot_release_due_at, first.slot_release_due_at);
    }
    // A failure in place of the question is the same wait.
    let failed = runner_reports(&fx, "task-1", ExecutionStatus::Failed, None);
    assert_eq!(failed.slot_release_due_at, first.slot_release_due_at);
}

#[test]
fn an_answer_waiting_in_the_queue_keeps_the_slot_past_the_wait() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::InputNeeded, Some("ask-1"));
    fx.clock.advance(Duration::seconds(299));
    fx.control
        .queue_input(
            &task("task-1"),
            narsor_engine::orchestration::InputRequest {
                pending_input_id: "ask-1".to_string(),
                idempotency_key: "answer-1".to_string(),
                delivery: Default::default(),
            },
        )
        .expect("the owner answers");

    fx.clock.advance(Duration::seconds(2));

    let record = fx.control.task(&task("task-1")).unwrap();
    assert!(record.owner_work_pending());
    assert!(!record.slot_release_due(fx.clock.now()));
    assert!(matches!(
        release_slot(&fx, "task-1"),
        Err(OrchestrationError::IllegalCommand { .. })
    ));
}

#[test]
fn an_unsettled_operator_command_keeps_the_slot_past_the_wait() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    let running = fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::Failed, None);
    fx.clock.advance(Duration::seconds(299));
    fx.control
        .queue_operator_command(
            &task("task-1"),
            narsor_engine::orchestration::OperatorCommandRequest {
                command: narsor_engine::orchestration::OperatorCommand::RestartStep {
                    note: None,
                    failure_key: None,
                },
                idempotency_key: "restart-1".to_string(),
                expected_generation: Some(running.generation),
                requested_by: OwnerRef::new("oidc:https://issuer|artur"),
            },
        )
        .expect("the owner restarts the step");
    fx.clock.advance(Duration::seconds(2));

    let record = fx.control.task(&task("task-1")).unwrap();
    assert!(record.owner_work_pending());
    assert!(!record.slot_release_due(fx.clock.now()));
}

/// What the owner does at the current generation of the task.
fn release_slot_now(fx: &Fixture, id: &str) -> Result<TaskRecord, OrchestrationError> {
    let generation = fx.control.task(&task(id)).unwrap().generation;
    fx.control
        .release_slot_now(&task(id), generation)
        .map(|outcome| outcome.task)
}

#[test]
fn the_owner_frees_the_slot_of_a_waiting_task_before_the_deadline() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::InputNeeded, Some("ask-1"));
    fx.clock.advance(Duration::seconds(10));
    let waiting = fx.control.task(&task("task-1")).unwrap();
    assert!(waiting.slot_release_pending());
    assert!(!waiting.slot_release_due(fx.clock.now()));

    let stopping = release_slot_now(&fx, "task-1").expect("the task waits for the owner");

    assert_eq!(stopping.runner_state, RunnerState::PauseRequested);
    assert!(!stopping.pause_requested_by_policy());
    fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
        .expect("the safe point");
    let stopped = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(stopped.runner_state, RunnerState::Stopped);
    assert!(!stopped.holds_capacity());
}

/// The owner pauses a task that waits for them, and the safe point is
/// acknowledged: the task is `Stopped`.
fn owner_pauses_waiting_task(fx: &Fixture, lease: &BackendLease) -> TaskRecord {
    fx.running("task-1", lease);
    runner_reports(fx, "task-1", ExecutionStatus::InputNeeded, Some("ask-1"));
    fx.clock.advance(Duration::seconds(10));
    fx.command("task-1", OwnerCommand::Pause, "pause-1");
    fx.observe("task-1", lease, Observation::PausedAtSafePoint)
        .expect("the safe point");
    fx.control.task(&task("task-1")).unwrap()
}

#[test]
fn a_stopped_task_keeps_its_slot_until_the_wait_deadline() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    let stopped = owner_pauses_waiting_task(&fx, &lease);

    assert_eq!(stopped.runner_state, RunnerState::Stopped);
    assert!(stopped.holds_capacity());
    assert!(stopped.holds_stopped_slot());
    assert!(!stopped.holds_compute_slot());
    assert_eq!(fx.control.total_capacity_in_use().unwrap(), 1);
    assert!(fx.control.end_slot_hold(&task("task-1")).unwrap().is_none());

    fx.clock.advance(Duration::seconds(301));
    let released = fx
        .control
        .end_slot_hold(&task("task-1"))
        .unwrap()
        .expect("the wait is over");
    assert!(!released.holds_capacity());
    assert_eq!(fx.control.total_capacity_in_use().unwrap(), 0);
}

#[test]
fn release_slot_ends_the_hold_of_a_stopped_task_at_once() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    owner_pauses_waiting_task(&fx, &lease);

    let released = release_slot_now(&fx, "task-1").expect("the task holds a slot");

    assert_eq!(released.runner_state, RunnerState::Stopped);
    assert!(!released.holds_capacity());
    assert_eq!(fx.control.total_capacity_in_use().unwrap(), 0);
    assert!(matches!(
        release_slot_now(&fx, "task-1"),
        Err(OrchestrationError::IllegalCommand { .. })
    ));
}

#[test]
fn a_resume_of_a_stopped_task_that_holds_a_slot_needs_no_new_one() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    owner_pauses_waiting_task(&fx, &lease);

    let resumed = fx.command("task-1", OwnerCommand::Resume, "resume-1");

    assert_eq!(resumed.runner_state, RunnerState::Provisioning);
    assert!(resumed.holds_capacity());
    assert_eq!(resumed.slot_hold_until, None);
}

#[test]
fn an_archive_ends_the_hold_of_a_stopped_task() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    owner_pauses_waiting_task(&fx, &lease);

    let archived = fx.command("task-1", OwnerCommand::Archive, "archive-1");

    assert_eq!(archived.slot_hold_until, None);
}

#[test]
fn a_pause_of_a_task_that_works_or_by_the_policy_holds_no_slot() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::Running, None);
    fx.command("task-1", OwnerCommand::Pause, "pause-1");
    fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
        .expect("the safe point");
    let stopped = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(stopped.runner_state, RunnerState::Stopped);
    assert!(!stopped.holds_capacity());

    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::InputNeeded, Some("ask-1"));
    fx.clock.advance(Duration::seconds(301));
    release_slot(&fx, "task-1").expect("the policy");
    fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
        .expect("the safe point");
    assert!(!fx.control.task(&task("task-1")).unwrap().holds_capacity());
}

#[test]
fn the_owner_cannot_free_the_slot_of_a_task_that_works() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::Running, None);

    assert!(!fx
        .control
        .task(&task("task-1"))
        .unwrap()
        .slot_release_pending());
    assert!(matches!(
        release_slot_now(&fx, "task-1"),
        Err(OrchestrationError::IllegalCommand { .. })
    ));
    assert_eq!(
        fx.control.task(&task("task-1")).unwrap().runner_state,
        RunnerState::Running
    );
}

#[test]
fn the_release_of_the_owner_and_of_the_policy_do_not_both_win() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::InputNeeded, Some("ask-1"));
    fx.clock.advance(Duration::seconds(301));

    release_slot(&fx, "task-1").expect("the policy comes first");
    let generation = fx.control.task(&task("task-1")).unwrap().generation;
    let second = fx.control.release_slot_now(&task("task-1"), generation);

    assert!(matches!(
        second,
        Err(OrchestrationError::IllegalCommand { .. })
    ));
    assert_eq!(
        fx.control.task(&task("task-1")).unwrap().runner_state,
        RunnerState::PauseRequested
    );
}

#[test]
fn a_pending_owner_answer_keeps_the_slot_from_the_owners_release() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::InputNeeded, Some("ask-1"));
    fx.control
        .queue_input(
            &task("task-1"),
            narsor_engine::orchestration::InputRequest {
                pending_input_id: "ask-1".to_string(),
                idempotency_key: "answer-1".to_string(),
                delivery: Default::default(),
            },
        )
        .expect("the owner answers");

    let record = fx.control.task(&task("task-1")).unwrap();
    assert!(record.owner_work_pending());
    assert!(!record.slot_release_pending());
    assert!(matches!(
        release_slot_now(&fx, "task-1"),
        Err(OrchestrationError::IllegalCommand { .. })
    ));
}

#[test]
fn a_task_without_a_release_class_or_deadline_is_not_pending_release() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    let working = runner_reports(&fx, "task-1", ExecutionStatus::Running, None);
    assert_eq!(working.slot_release_due_at, None);
    assert!(!working.slot_release_pending());

    let mut waiting = runner_reports(&fx, "task-1", ExecutionStatus::InputNeeded, Some("ask-1"));
    assert!(waiting.slot_release_pending());
    waiting.slot_release_due_at = None;
    assert!(!waiting.slot_release_pending(), "no deadline");

    let mut stopped = fx.control.task(&task("task-1")).unwrap();
    stopped.runner_state = RunnerState::Stopped;
    assert!(!stopped.slot_release_pending(), "not running");
}

#[test]
fn the_deadline_survives_a_restart_of_the_daemon() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::InputNeeded, Some("ask-1"));
    fx.clock.advance(Duration::minutes(10));

    let reopened = fx.reopen();
    reopened.recover().expect("recover");
    let record = reopened.task(&task("task-1")).unwrap();
    assert!(record.slot_release_due(fx.clock.now()));
    let outcome = reopened
        .release_slot(&task("task-1"), record.generation)
        .expect("the first pass after the restart frees the slot");
    assert_eq!(outcome.task.runner_state, RunnerState::PauseRequested);
}

#[test]
fn a_record_written_before_the_policy_has_no_deadline_and_still_reads() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    let path = fx.root.paths().orchestration_task_file("task-1");
    let mut json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert!(json
        .as_object_mut()
        .unwrap()
        .remove("slot_release_due_at")
        .is_some());
    fs::write(&path, serde_json::to_string(&json).unwrap()).unwrap();

    let record = fx
        .reopen()
        .task(&task("task-1"))
        .expect("an old record reads");
    assert_eq!(record.slot_release_due_at, None);
}

#[test]
fn a_running_task_with_a_final_snapshot_but_no_deadline_gets_one_planned() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::Completed, None);
    let path = fx.root.paths().orchestration_task_file("task-1");
    let mut json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    json.as_object_mut().unwrap().remove("slot_release_due_at");
    fs::write(&path, serde_json::to_string(&json).unwrap()).unwrap();

    let armed = fx
        .control
        .arm_slot_release(&task("task-1"), Duration::seconds(300))
        .unwrap()
        .expect("a deadline was missing");

    assert_eq!(armed.slot_release_due_at, Some(fx.clock.now()));
    assert!(fx
        .control
        .arm_slot_release(&task("task-1"), Duration::seconds(300))
        .unwrap()
        .is_none());
}

#[test]
fn a_final_snapshot_during_the_owners_pause_leaves_the_pause_alone() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    fx.command("task-1", OwnerCommand::Pause, "pause-1");

    let record = runner_reports(&fx, "task-1", ExecutionStatus::Completed, None);

    assert_eq!(record.runner_state, RunnerState::PauseRequested);
    assert_eq!(record.slot_release_due_at, None);
    assert!(!record.pause_requested_by_policy());
    assert!(matches!(
        release_slot(&fx, "task-1"),
        Err(OrchestrationError::IllegalCommand { .. })
    ));
    assert_eq!(
        fx.control
            .task(&task("task-1"))
            .unwrap()
            .commands
            .iter()
            .filter(|receipt| receipt.command == OwnerCommand::Pause)
            .count(),
        1
    );
    fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
        .expect("safe point");
    assert_eq!(
        fx.control.task(&task("task-1")).unwrap().runner_state,
        RunnerState::Stopped
    );
}

#[test]
fn an_owner_command_between_the_snapshot_and_the_policy_wins() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    let finished = runner_reports(&fx, "task-1", ExecutionStatus::Completed, None);
    fx.command("task-1", OwnerCommand::Archive, "archive-1");

    let late = fx
        .control
        .release_slot(&task("task-1"), finished.generation);

    assert!(matches!(
        late,
        Err(OrchestrationError::StaleGeneration { .. })
    ));
    let record = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(record.runner_state, RunnerState::Archiving);
    assert!(slot_released(&fx, "task-1").is_empty());
}

#[test]
fn a_workload_lost_while_the_policy_stops_it_is_not_resumed_by_the_resume_policy() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::Completed, None);
    release_slot(&fx, "task-1").expect("due");

    let lost = lose(&fx, "task-1", &lease, true, "the node went away");

    assert_eq!(lost.runner_state, RunnerState::Interrupted);
    assert_eq!(lost.resume.next_attempt_at, None);
    assert!(!lost.auto_resume_due(fx.clock.now() + Duration::days(1)));
}

#[test]
fn a_stop_the_policy_asked_for_does_not_show_as_the_owners_pause() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::Failed, None);
    fx.clock.advance(Duration::minutes(6));
    release_slot(&fx, "task-1").expect("due");
    // The conductor's run after the failure moved the work on meanwhile.
    let busy = runner_reports(&fx, "task-1", ExecutionStatus::Running, None);

    assert_eq!(busy.runner_state, RunnerState::PauseRequested);
    assert_eq!(
        busy.task_state(),
        narsor_engine::orchestration::TaskState::Running
    );

    let other = Fixture::new();
    let other_lease = long_lease(&other, "controller-a");
    other.running("task-2", &other_lease);
    other.command("task-2", OwnerCommand::Pause, "pause-1");
    let owners = runner_reports(&other, "task-2", ExecutionStatus::Running, None);
    assert_eq!(
        owners.task_state(),
        narsor_engine::orchestration::TaskState::Paused
    );
}

#[test]
fn the_slot_release_events_and_their_reasons_decode_in_an_older_reader() {
    let scheduled: TaskEventKind = serde_json::from_value(serde_json::json!({
        "type": "slot_release_scheduled", "due_at": "2026-10-03T12:05:00Z"
    }))
    .expect("scheduled");
    assert!(matches!(
        scheduled,
        TaskEventKind::SlotReleaseScheduled { .. }
    ));
    let released: TaskEventKind = serde_json::from_value(serde_json::json!({
        "type": "slot_released", "reason": "terminal"
    }))
    .expect("released");
    assert_eq!(
        released,
        TaskEventKind::SlotReleased {
            reason: narsor_engine::orchestration::SlotReleaseReason::Terminal
        }
    );
    let future: TaskEventKind = serde_json::from_value(serde_json::json!({
        "type": "slot_released", "reason": "operator_asked"
    }))
    .expect("a reason of a newer version");
    assert_eq!(
        future,
        TaskEventKind::SlotReleased {
            reason: narsor_engine::orchestration::SlotReleaseReason::Unrecognized
        }
    );
}

#[test]
fn the_policys_keys_are_reserved_for_it() {
    assert_eq!(
        narsor_engine::orchestration::slot_release_key(7),
        "slot-release:7"
    );
    assert!(narsor_engine::orchestration::slot_release_key(7)
        .starts_with(narsor_engine::orchestration::SLOT_RELEASE_KEY_PREFIX));
}

// ---------------------------------------------------------------------------
// Work for a task without a runner (U6, R13, R14)
// ---------------------------------------------------------------------------

/// `task-1` ran, waited on `ask-1` and was stopped; nothing else holds a slot.
fn stopped_waiting_on_input(fx: &Fixture, lease: &BackendLease) {
    fx.running("task-1", lease);
    runner_reports(fx, "task-1", ExecutionStatus::InputNeeded, Some("ask-1"));
    fx.command("task-1", OwnerCommand::Pause, "pause-1");
    // The runner's last word, at the safe point, still shows the request.
    let record = fx.control.task(&task("task-1")).unwrap();
    let runner = record.runner.as_ref().unwrap();
    let mut at_safe_point = runner.snapshot.clone();
    at_safe_point.snapshot_sequence += 1;
    at_safe_point.safe_point = true;
    fx.control
        .record_runner_snapshot(
            &task("task-1"),
            &runner.incarnation,
            runner.launch_generation,
            at_safe_point,
        )
        .unwrap();
    report_now(fx, "task-1", lease, Observation::PausedAtSafePoint).unwrap();
    // The owner's pause kept the slot for the wait; here it has ended.
    let stopped = fx.control.task(&task("task-1")).unwrap();
    assert!(stopped.holds_stopped_slot());
    fx.control
        .release_slot_now(&task("task-1"), stopped.generation)
        .unwrap();
}

fn answer(pending: &str, key: &str) -> narsor_engine::orchestration::InputRequest {
    narsor_engine::orchestration::InputRequest {
        pending_input_id: pending.to_string(),
        idempotency_key: key.to_string(),
        delivery: Default::default(),
    }
}

#[test]
fn a_stopped_task_keeps_an_answer_to_the_request_its_last_snapshot_shows() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    stopped_waiting_on_input(&fx, &lease);

    let kept = fx
        .control
        .queue_input(&task("task-1"), answer("ask-1", "answer-1"))
        .expect("kept for the next runner");
    assert_eq!(
        kept.input.status,
        narsor_engine::orchestration::InputStatus::Queued
    );
    assert!(matches!(
        fx.control
            .queue_input(&task("task-1"), answer("ask-0", "answer-0"))
            .unwrap_err(),
        OrchestrationError::ObsoleteInput { .. }
    ));
    // The record still says Stopped: only the service resumes the task.
    assert_eq!(
        fx.control.task(&task("task-1")).unwrap().runner_state,
        RunnerState::Stopped
    );
}

#[test]
fn a_task_that_never_started_takes_no_answer() {
    let fx = Fixture::new();
    fx.create("task-1");
    let error = fx
        .control
        .queue_input(&task("task-1"), answer("ask-1", "answer-1"))
        .unwrap_err();
    assert!(
        matches!(error, OrchestrationError::ObsoleteInput { .. }),
        "{error:?}"
    );
}

#[test]
fn a_command_for_a_stopped_task_is_bound_to_the_launch_its_resume_orders() {
    use narsor_engine::orchestration::{OperatorCommand, OperatorCommandStatus};
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    stopped_waiting_on_input(&fx, &lease);
    let stopped = fx.control.task(&task("task-1")).unwrap();

    let queued = queue_chat(&fx, "chat-1", "hello").expect("kept for the next start");
    let record = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(
        record.operator_command(&queued).unwrap().launch_generation,
        stopped.generation + 1
    );
    // What needs a live runner is refused with the reason.
    let error = fx
        .control
        .queue_operator_command(
            &task("task-1"),
            operator_request(OperatorCommand::Interrupt, "interrupt-1"),
        )
        .unwrap_err();
    assert!(
        matches!(error, OrchestrationError::OperatorCommandRefused { ref reason, .. } if reason.contains("no running runner")),
        "{error:?}"
    );

    // The old runner, should it still poll, neither gets the command nor
    // loses it.
    let (delivered, changed) = fx
        .control
        .deliver_operator_commands(&task("task-1"), "pod-g1", stopped.generation)
        .unwrap();
    assert!(delivered.is_empty() && !changed);

    // The resume orders exactly that launch; its runner takes the command,
    // while the task still provisions.
    let resumed = fx.command("task-1", OwnerCommand::Resume, "resume-1");
    let (delivered, _) = fx
        .control
        .deliver_operator_commands(&task("task-1"), "pod-g2", resumed.generation)
        .unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].command_id, queued);
    assert_eq!(delivered[0].status, OperatorCommandStatus::Queued);
}

#[test]
fn a_resumed_task_waiting_for_a_slot_keeps_commands_for_its_start() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    stopped_waiting_on_input(&fx, &lease);
    // Another task fills the only slot, so the resume has to queue.
    run_in_single_slot(&fx, "other", &lease);
    let outcome = fx
        .control
        .command_with_capacity(
            &task("task-1"),
            CommandRequest::new(OwnerCommand::Resume, "resume-1"),
            &limit(1),
        )
        .unwrap();
    assert_eq!(outcome.task.runner_state, RunnerState::Queued);

    let id = queue_chat(&fx, "chat-1", "hello").expect("kept while it waits for a slot");
    let record = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(
        record.operator_command(&id).unwrap().launch_generation,
        record.generation
    );
    // The launch the queue leads to is the one the command is bound to: the
    // start keeps the generation.
    fx.command("other", OwnerCommand::Pause, "pause-other");
    fx.observe("other", &lease, Observation::PausedAtSafePoint)
        .unwrap();
    fx.control.schedule(&limit(1)).unwrap();
    let started = report_now(&fx, "task-1", &lease, Observation::StartAccepted).unwrap();
    assert_eq!(started.generation, record.generation);
}

// ---------------------------------------------------------------------------
// The reader lease (D63, U9)
// ---------------------------------------------------------------------------

const READER_IDLE: i64 = 120;

fn lease_reader(
    fx: &Fixture,
    id: &str,
) -> Option<(narsor_engine::orchestration::ReaderLease, bool)> {
    fx.control
        .lease_reader(&task(id), Duration::seconds(READER_IDLE))
        .expect("lease a reader")
}

#[test]
fn a_read_of_a_stopped_task_leases_a_reader_and_leaves_one_event() {
    let fx = stopped_fixture();
    let (lease, written) = lease_reader(&fx, "task-1").expect("a stopped task is read by a reader");
    assert!(written);
    assert_eq!(lease.since, fx.clock.now());
    assert_eq!(lease.until, fx.clock.now() + Duration::seconds(READER_IDLE));
    let record = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(record.reader_lease, Some(lease));
    assert!(record.reader_lease_active(fx.clock.now()));
    assert!(!record.holds_capacity(), "a reader is no slot");
    let leased = fx
        .control
        .events_since(&task("task-1"), 0)
        .unwrap()
        .into_iter()
        .filter(|event| matches!(event.kind, TaskEventKind::ReaderLeased { .. }))
        .count();
    assert_eq!(leased, 1);
}

#[test]
fn only_a_stopped_or_interrupted_task_has_a_reader_lease() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.create("queued");
    fx.running("running", &lease);
    fx.running("unknown", &lease);
    lose(&fx, "unknown", &lease, false, "the node went away");
    fx.running("interrupted", &lease);
    lose(&fx, "interrupted", &lease, true, "exited");
    fx.running("archived", &lease);
    fx.command("archived", OwnerCommand::Archive, "archive-1");

    for id in ["queued", "running", "unknown", "archived"] {
        assert!(lease_reader(&fx, id).is_none(), "{id}");
        assert!(fx.control.task(&task(id)).unwrap().reader_lease.is_none());
    }
    assert!(lease_reader(&fx, "interrupted").is_some());
}

#[test]
fn reads_extend_the_lease_by_more_than_the_threshold_only() {
    let fx = stopped_fixture();
    let (first, _) = lease_reader(&fx, "task-1").unwrap();
    let revision = fx.control.task(&task("task-1")).unwrap().revision;

    for _ in 0..20 {
        fx.clock.advance(Duration::seconds(1));
        let (lease, written) = lease_reader(&fx, "task-1").unwrap();
        assert!(!written);
        assert_eq!(lease, first, "unchanged within the threshold");
    }
    assert_eq!(fx.control.task(&task("task-1")).unwrap().revision, revision);

    fx.clock.advance(Duration::seconds(20));
    let (moved, written) = lease_reader(&fx, "task-1").unwrap();
    assert!(written);
    assert_eq!(moved.since, first.since, "the same reading");
    assert!(moved.until > first.until);
}

#[test]
fn a_lease_that_ran_out_is_ended_once_and_a_new_read_begins_a_new_one() {
    let fx = stopped_fixture();
    let (first, _) = lease_reader(&fx, "task-1").unwrap();

    assert!(
        !fx.control.end_reader_lease(&task("task-1")).unwrap(),
        "still held"
    );
    fx.clock.advance(Duration::seconds(READER_IDLE + 1));
    let record = fx.control.task(&task("task-1")).unwrap();
    assert!(!record.reader_lease_active(fx.clock.now()));
    assert!(record.reader_lease_stale(fx.clock.now()));
    assert!(fx.control.end_reader_lease(&task("task-1")).unwrap());
    assert!(
        !fx.control.end_reader_lease(&task("task-1")).unwrap(),
        "once"
    );
    assert!(fx
        .control
        .task(&task("task-1"))
        .unwrap()
        .reader_lease
        .is_none());

    let (second, written) = lease_reader(&fx, "task-1").unwrap();
    assert!(written);
    assert!(
        second.since > first.since,
        "a reader of the earlier lease is not this one's"
    );
}

#[test]
fn a_lease_that_ran_out_and_is_read_again_before_the_pass_begins_a_new_reading() {
    let fx = stopped_fixture();
    let (first, _) = lease_reader(&fx, "task-1").unwrap();
    fx.clock.advance(Duration::seconds(READER_IDLE + 5));
    let (second, written) = lease_reader(&fx, "task-1").unwrap();
    assert!(written);
    assert!(second.since > first.since);
}

/// AE5, the control plane's part: the slot count does not change while a
/// reader runs, so the queue goes on.
#[test]
fn a_reader_holds_no_slot_so_the_queue_goes_on() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-a", &lease);
    fx.command("task-a", OwnerCommand::Pause, "pause-a");
    fx.observe("task-a", &lease, Observation::PausedAtSafePoint)
        .unwrap();
    fx.create("task-b");
    lease_reader(&fx, "task-a").expect("leased");

    let changed = fx.control.schedule(&limit(1)).expect("admission");
    assert_eq!(
        changed,
        vec![task("task-b")],
        "B is admitted beside the reader"
    );
    let a = fx.control.task(&task("task-a")).unwrap();
    assert!(!a.holds_capacity());
    assert!(a.reader_lease_active(fx.clock.now()));
}

/// R15: the command that resumes the task takes the lease away in its own
/// mutation — one revision, one event — and so does an archive.
#[test]
fn a_resume_or_an_archive_ends_the_lease_in_the_same_mutation() {
    for command in [OwnerCommand::Resume, OwnerCommand::Archive] {
        let fx = stopped_fixture();
        lease_reader(&fx, "task-1").unwrap();
        let before = fx.control.task(&task("task-1")).unwrap();

        let after = fx.command("task-1", command, "k-1");

        assert_eq!(after.reader_lease, None, "{command:?}");
        assert_eq!(after.revision, before.revision + 1, "{command:?}");
        assert!(!fx
            .control
            .events_since(&task("task-1"), 0)
            .unwrap()
            .iter()
            .any(|event| matches!(event.kind, TaskEventKind::ReaderLeaseEnded)));
    }
}

#[test]
fn work_that_resumes_a_stopped_task_through_the_queue_ends_the_lease_too() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    stopped_waiting_on_input(&fx, &lease);
    run_in_single_slot(&fx, "other", &lease);
    lease_reader(&fx, "task-1").unwrap();

    let queued = fx
        .control
        .command_with_capacity(
            &task("task-1"),
            CommandRequest::new(OwnerCommand::Resume, "resume-1"),
            &limit(1),
        )
        .unwrap()
        .task;

    assert_eq!(queued.runner_state, RunnerState::Queued);
    assert_eq!(queued.reader_lease, None);
}

#[test]
fn a_record_from_before_the_reader_lease_loads_without_one() {
    let fx = stopped_fixture();
    let path = fx.root.paths().orchestration_task_file("task-1");
    let mut json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    json.as_object_mut().unwrap().remove("reader_lease");
    fs::write(&path, serde_json::to_string_pretty(&json).unwrap()).unwrap();

    let record = fx.reopen().task(&task("task-1")).unwrap();
    assert_eq!(record.reader_lease, None);
}

#[test]
fn the_reader_events_decode_in_an_older_reader_as_unrecognized() {
    let leased: TaskEventKind = serde_json::from_value(serde_json::json!({
        "type": "reader_leased", "until": "2026-10-03T12:02:00Z"
    }))
    .expect("leased");
    assert!(matches!(leased, TaskEventKind::ReaderLeased { .. }));
    let ended: TaskEventKind =
        serde_json::from_value(serde_json::json!({ "type": "reader_lease_ended" })).expect("ended");
    assert_eq!(ended, TaskEventKind::ReaderLeaseEnded);
}

// ---------------------------------------------------------------------------
// Safe points a lowered limit asked for
// ---------------------------------------------------------------------------

/// Two tasks that run under a limit of two slots, both asked to stop at a
/// safe point because the limit was lowered.
fn two_running_asked_to_stop(fx: &Fixture, lease: &BackendLease) {
    for id in ["a", "b"] {
        fx.create(id);
    }
    fx.control.schedule(&limit(2)).unwrap();
    for id in ["a", "b"] {
        report_now(fx, id, lease, Observation::StartAccepted).unwrap();
        report_now(fx, id, lease, Observation::RunnerReady).unwrap();
    }
    for id in ["a", "b"] {
        let generation = fx.control.task(&task(id)).unwrap().generation;
        fx.control
            .request_limit_stop(&task(id), generation)
            .unwrap();
    }
}

fn decide(fx: &Fixture, id: &str, policy: SchedulingPolicy) -> LimitStopDecision {
    fx.control.decide_limit_stop(&task(id), || policy).unwrap()
}

#[test]
fn the_overshoot_is_the_slots_held_less_the_limit_and_the_stops_accepted() {
    let load = |compute, stopping| TaskLoad {
        compute,
        stopping,
        stop_requested: 0,
    };
    assert_eq!(load(3, 0).overshoot(1), 2);
    assert_eq!(load(3, 1).overshoot(1), 1);
    assert_eq!(load(3, 2).overshoot(1), 0);
    assert_eq!(load(3, 0).overshoot(5), 0);
    assert_eq!(load(0, 0).overshoot(0), 0);
}

#[test]
fn a_lowered_limit_accepts_only_as_many_safe_points_as_it_is_exceeded_by() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    two_running_asked_to_stop(&fx, &lease);

    assert_eq!(decide(&fx, "a", limit(1)), LimitStopDecision::Accepted);
    assert_eq!(
        decide(&fx, "b", limit(1)),
        LimitStopDecision::Withdrawn,
        "the accepted stop already covers the overshoot of one"
    );
    // A repeated report is left as it is.
    assert_eq!(decide(&fx, "a", limit(1)), LimitStopDecision::Accepted);
    let withdrawn = fx.control.task(&task("b")).unwrap();
    assert_eq!(withdrawn.runner_state, RunnerState::Running);
    assert!(!withdrawn.limit_stop_accepted);
    assert!(fx.control.task(&task("a")).unwrap().limit_stop_accepted);
}

#[test]
fn an_unknown_limit_withdraws_the_safe_point_instead_of_stopping_the_task() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    two_running_asked_to_stop(&fx, &lease);

    let unknown = SchedulingPolicy {
        max_concurrent_tasks: None,
        ..SchedulingPolicy::default()
    };
    assert_eq!(decide(&fx, "a", unknown), LimitStopDecision::Withdrawn);
    assert_eq!(
        fx.control.task(&task("a")).unwrap().runner_state,
        RunnerState::Running
    );
}

#[test]
fn a_task_that_is_not_waiting_for_a_limit_stop_is_not_decided() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    run_in_single_slot(&fx, "a", &lease);
    assert_eq!(decide(&fx, "a", limit(0)), LimitStopDecision::NotApplicable);
}

#[test]
fn two_safe_points_decided_at_once_stop_one_task_for_an_overshoot_of_one() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    two_running_asked_to_stop(&fx, &lease);

    let decisions: Vec<LimitStopDecision> = std::thread::scope(|scope| {
        let handles: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|id| {
                let control = fx.reopen();
                scope.spawn(move || {
                    control
                        .decide_limit_stop(&task(id), || limit(1))
                        .expect("decide")
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let accepted = decisions
        .iter()
        .filter(|decision| **decision == LimitStopDecision::Accepted)
        .count();
    assert_eq!(accepted, 1, "{decisions:?}");
}

#[test]
fn a_task_stopped_by_a_lowered_limit_goes_back_to_the_queue_with_its_own_key() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    two_running_asked_to_stop(&fx, &lease);
    let key = fx.control.task(&task("a")).unwrap().position_key;
    assert_eq!(decide(&fx, "a", limit(1)), LimitStopDecision::Accepted);

    let requeued = fx
        .observe("a", &lease, Observation::PausedAtSafePoint)
        .unwrap();

    assert_eq!(requeued.runner_state, RunnerState::Queued);
    assert_eq!(requeued.position_key, key);
    assert_eq!(queue_order(&fx), ["a", "b"]);
}

#[test]
fn an_accepted_safe_point_ends_when_the_task_leaves_the_pause_another_way() {
    let fx = Fixture::new();
    let lease = fx.lease("controller-a");
    two_running_asked_to_stop(&fx, &lease);
    assert_eq!(decide(&fx, "a", limit(1)), LimitStopDecision::Accepted);

    // The workload is lost before the safe point is carried out.
    let record = report_now(
        &fx,
        "a",
        &lease,
        Observation::WorkloadLost { state_known: true },
    )
    .unwrap();
    assert_ne!(record.runner_state, RunnerState::PauseRequested);
    assert!(
        !record.limit_stop_accepted,
        "the accepted stop must not outlive its pause"
    );
}

// ---------------------------------------------------------------------------
// Watched gate episodes (R16, R17)
// ---------------------------------------------------------------------------

/// A workflow whose gate `review_work` waits on the queue `mr-review`, and
/// whose gate `implement` no queue watches.
const WATCHED_REVIEW: &str = r#"
schema: v2
name: watched-review
version: 1
states:
  implement:
    action:
      type: decision
      by: human
      message: Implement it.
    choices:
      ready:
        next: review_work
  review_work:
    action:
      type: decision
      by: human
      message: Review it.
      watch:
        queue: mr-review
        params: { mr: "42" }
    variables:
      - name: note
        type: text
        description: What to change.
      - name: stage
        source: workflow
    choices:
      approve:
        description: Merge it.
        next: done
      revise:
        requires_variables: [note]
        next: implement
  done:
    description: Finished.
terminal_states:
  done: completed
"#;

/// The gate `review_work` as its runner reports it: the step and the
/// rendered params.
fn review_watch() -> narsor_protocol::controller::ReportedGate {
    narsor_protocol::controller::ReportedGate {
        step: "review_work".into(),
        params: [("mr".to_string(), "42".to_string())].into(),
    }
}

/// Creates task `id` sealed with the workflow `yaml`.
fn create_with_workflow(fx: &Fixture, id: &str, yaml: &str) {
    let definition = narsor_engine::workflow::load_from_str(yaml).unwrap();
    let spec = TaskLaunchSpec::new(
        definition.id.clone(),
        definition.version,
        serde_json::json!({}),
        git_workspace(),
        narsor_engine::domain::ResolvedEnvironment::harness_only("claude-code"),
        narsor_engine::domain::ResourceProfile::new(1000, 2048),
    )
    .with_definition(&definition)
    .unwrap();
    fx.control
        .create_task(NewTask::new(
            task(id),
            OwnerRef::new("oidc:https://issuer|artur"),
            spec,
        ))
        .unwrap();
}

/// The runner of the task's current launch reports a snapshot: with its
/// execution or still starting, waiting in an episode (at a gate with a
/// `watch` or without one) or for nothing.
fn gate_report(
    fx: &Fixture,
    id: &str,
    execution: bool,
    waiting: Option<(&str, bool)>,
) -> narsor_engine::orchestration::RunnerReportOutcome {
    let record = fx.control.task(&task(id)).unwrap();
    let launch_generation = launch_generation_of(&record);
    let incarnation = format!("pod-g{launch_generation}");
    let sequence = record
        .runner
        .as_ref()
        .filter(|runner| runner.incarnation == incarnation)
        .map_or(1, |runner| runner.snapshot.snapshot_sequence + 1);
    let mut snapshot = safe_point_snapshot(sequence);
    snapshot.safe_point = false;
    if execution {
        snapshot.execution_cursor.execution_id = Some("exec-1".into());
    }
    if let Some((episode, watched)) = waiting {
        snapshot.execution_status = ExecutionStatus::InputNeeded;
        snapshot.pending_input = Some(pending_input(episode));
        snapshot.gate_watch = watched.then(review_watch);
    }
    fx.control
        .record_runner_snapshot(&task(id), &incarnation, launch_generation, snapshot)
        .expect("runner snapshot")
}

fn episode_of(gate: &Option<narsor_engine::orchestration::WatchedGate>) -> Option<&str> {
    gate.as_ref().map(|gate| gate.episode.as_str())
}

#[test]
fn a_snapshot_says_which_watched_episode_it_ended_and_which_it_began() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    running_with_workflow(&fx, "task-1", WATCHED_REVIEW, &lease);

    let entered = gate_report(&fx, "task-1", true, Some(("ask-1", true)));
    assert_eq!(episode_of(&entered.gate_change.ended), None);
    assert_eq!(episode_of(&entered.gate_change.began), Some("ask-1"));
    assert_eq!(episode_of(&entered.task.watched_gate), Some("ask-1"));

    let same = gate_report(&fx, "task-1", true, Some(("ask-1", true)));
    assert!(same.gate_change.is_empty());

    // A review loop: one snapshot leaves one episode and enters the next.
    let looped = gate_report(&fx, "task-1", true, Some(("ask-2", true)));
    assert_eq!(episode_of(&looped.gate_change.ended), Some("ask-1"));
    assert_eq!(episode_of(&looped.gate_change.began), Some("ask-2"));

    // A gate without a `watch` is no watched episode.
    let unwatched = gate_report(&fx, "task-1", true, Some(("ask-3", false)));
    assert_eq!(episode_of(&unwatched.gate_change.ended), Some("ask-2"));
    assert_eq!(unwatched.gate_change.began, None);
    assert_eq!(unwatched.task.watched_gate, None);

    let working = gate_report(&fx, "task-1", true, None);
    assert!(working.gate_change.is_empty());
    let watched_again = gate_report(&fx, "task-1", true, Some(("ask-4", true)));
    assert_eq!(watched_again.gate_change.ended, None);
    assert_eq!(episode_of(&watched_again.gate_change.began), Some("ask-4"));
    let answered = gate_report(&fx, "task-1", true, None);
    assert_eq!(episode_of(&answered.gate_change.ended), Some("ask-4"));
    assert_eq!(answered.task.watched_gate, None);
}

#[test]
fn a_redelivered_snapshot_changes_no_episode() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    running_with_workflow(&fx, "task-1", WATCHED_REVIEW, &lease);
    let record = fx.control.task(&task("task-1")).unwrap();
    let launch_generation = launch_generation_of(&record);
    let mut snapshot = safe_point_snapshot(1);
    snapshot.safe_point = false;
    snapshot.execution_cursor.execution_id = Some("exec-1".into());
    snapshot.pending_input = Some(pending_input("ask-1"));
    snapshot.gate_watch = Some(review_watch());
    let incarnation = format!("pod-g{launch_generation}");
    let first = fx
        .control
        .record_runner_snapshot(
            &task("task-1"),
            &incarnation,
            launch_generation,
            snapshot.clone(),
        )
        .unwrap();
    assert!(!first.gate_change.is_empty());

    let again = fx
        .control
        .record_runner_snapshot(&task("task-1"), &incarnation, launch_generation, snapshot)
        .unwrap();

    assert!(!again.applied);
    assert!(again.gate_change.is_empty());
}

/// The runner of the task sends its last snapshot again, as a later report:
/// the next sequence, the observation time of the clock, and `change` applied.
fn runner_heartbeat(
    fx: &Fixture,
    id: &str,
    change: impl FnOnce(&mut RunnerSnapshot),
) -> narsor_engine::orchestration::RunnerReportOutcome {
    let record = fx.control.task(&task(id)).unwrap();
    let mut snapshot = record.runner.clone().expect("a runner reported").snapshot;
    snapshot.snapshot_sequence += 1;
    snapshot.observed_at = fx.clock.now();
    change(&mut snapshot);
    send_snapshot(fx, id, snapshot).expect("runner snapshot")
}

fn send_snapshot(
    fx: &Fixture,
    id: &str,
    snapshot: RunnerSnapshot,
) -> Result<narsor_engine::orchestration::RunnerReportOutcome, OrchestrationError> {
    let launch_generation = launch_generation_of(&fx.control.task(&task(id)).unwrap());
    fx.control.record_runner_snapshot(
        &task(id),
        &format!("pod-g{launch_generation}"),
        launch_generation,
        snapshot,
    )
}

fn reported_events(fx: &Fixture, id: &str) -> usize {
    fx.control
        .events_since(&task(id), 0)
        .unwrap()
        .iter()
        .filter(|event| matches!(event.kind, TaskEventKind::RunnerReported { .. }))
        .count()
}

#[test]
fn a_changed_snapshot_is_applied_between_heartbeats_that_change_nothing() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    let applied = runner_reports(&fx, "task-1", ExecutionStatus::Running, None);

    fx.clock.advance(Duration::seconds(25));
    let heartbeat = runner_heartbeat(&fx, "task-1", |_| {});
    fx.clock.advance(Duration::seconds(25));
    let changed = runner_heartbeat(&fx, "task-1", |snapshot| {
        snapshot.execution_status = ExecutionStatus::Failed;
    });

    assert!(!heartbeat.applied);
    assert_eq!(heartbeat.task.revision, applied.revision);
    assert!(changed.applied);
    assert_eq!(changed.task.revision, applied.revision + 1);
    assert_eq!(reported_events(&fx, "task-1"), 2);
}

#[test]
fn a_pause_request_makes_an_equal_snapshot_the_safe_point_it_waits_for() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    // The runner stands at a safe point before any pause is asked for.
    runner_reports(&fx, "task-1", ExecutionStatus::Running, None);
    runner_heartbeat(&fx, "task-1", |snapshot| snapshot.safe_point = true);
    let paused = fx.command("task-1", OwnerCommand::Pause, "pause-1");
    assert_eq!(paused.runner_state, RunnerState::PauseRequested);
    assert_eq!(paused.runner.as_ref().unwrap().safe_point_generation, None);
    let reports = reported_events(&fx, "task-1");

    fx.clock.advance(Duration::seconds(25));
    let acknowledged = runner_heartbeat(&fx, "task-1", |_| {});

    assert!(acknowledged.applied);
    let observation = acknowledged.task.runner.as_ref().unwrap();
    assert_eq!(observation.safe_point_generation, Some(paused.generation));
    assert_eq!(acknowledged.task.revision, paused.revision + 1);
    assert_eq!(reported_events(&fx, "task-1"), reports + 1);
}

#[test]
fn an_older_snapshot_stays_refused_after_heartbeats_were_absorbed() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    fx.running("task-1", &lease);
    runner_reports(&fx, "task-1", ExecutionStatus::Running, None);
    runner_heartbeat(&fx, "task-1", |snapshot| snapshot.event_cursor = 5);
    let stored = fx.control.task(&task("task-1")).unwrap();
    let stored_snapshot = stored.runner.clone().unwrap().snapshot;
    for _ in 0..3 {
        fx.clock.advance(Duration::seconds(25));
        assert!(!runner_heartbeat(&fx, "task-1", |_| {}).applied);
    }
    assert_eq!(
        fx.control.task(&task("task-1")).unwrap().revision,
        stored.revision
    );

    let mut lower_sequence = stored_snapshot.clone();
    lower_sequence.snapshot_sequence -= 1;
    let mut cursor_back = stored_snapshot;
    cursor_back.snapshot_sequence += 10;
    cursor_back.event_cursor = 4;

    for refused in [lower_sequence, cursor_back] {
        assert!(matches!(
            send_snapshot(&fx, "task-1", refused),
            Err(OrchestrationError::StaleRunnerSnapshot { .. })
        ));
    }
}

#[test]
fn pause_loss_and_restarts_keep_the_watched_episode() {
    // R17: none of them ends the episode. A runner that is still starting
    // reports no wait, and that is not an exit from the gate.
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    create_with_workflow(&fx, "task-1", WATCHED_REVIEW);
    fx.control.schedule(&limit(1)).unwrap();
    report_now(&fx, "task-1", &lease, Observation::StartAccepted).unwrap();
    report_now(&fx, "task-1", &lease, Observation::RunnerReady).unwrap();
    gate_report(&fx, "task-1", true, Some(("ask-1", true)));
    let kept = |fx: &Fixture| {
        let record = fx.control.task(&task("task-1")).unwrap();
        assert_eq!(episode_of(&record.watched_gate), Some("ask-1"));
    };

    // Pause at the gate, and resume.
    fx.command("task-1", OwnerCommand::Pause, "pause-1");
    let at_safe_point = gate_report(&fx, "task-1", true, Some(("ask-1", true)));
    assert!(at_safe_point.gate_change.is_empty());
    fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
        .unwrap();
    kept(&fx);
    fx.control
        .command_with_capacity(
            &task("task-1"),
            CommandRequest::new(OwnerCommand::Resume, "resume-1"),
            &limit(1),
        )
        .unwrap();
    report_now(&fx, "task-1", &lease, Observation::StartAccepted).unwrap();
    report_now(&fx, "task-1", &lease, Observation::RunnerReady).unwrap();
    let starting = gate_report(&fx, "task-1", false, None);
    assert!(starting.gate_change.is_empty());
    kept(&fx);
    let back = gate_report(&fx, "task-1", true, Some(("ask-1", true)));
    assert!(back.gate_change.is_empty());

    // The workload is lost, and the task is started again.
    let lost = fx
        .observe(
            "task-1",
            &lease,
            Observation::WorkloadLost { state_known: true },
        )
        .unwrap();
    assert_eq!(lost.runner_state, RunnerState::Interrupted);
    kept(&fx);
    fx.command("task-1", OwnerCommand::Start, "retry-1");
    report_now(&fx, "task-1", &lease, Observation::StartAccepted).unwrap();
    report_now(&fx, "task-1", &lease, Observation::RunnerReady).unwrap();
    assert!(gate_report(&fx, "task-1", false, None)
        .gate_change
        .is_empty());
    assert!(gate_report(&fx, "task-1", true, Some(("ask-1", true)))
        .gate_change
        .is_empty());
    kept(&fx);
}

/// The runner of task `id` reports that it waits in `episode` at the
/// gate `watch` names.
fn wait_at_gate(
    fx: &Fixture,
    id: &str,
    episode: &str,
    watch: narsor_protocol::controller::ReportedGate,
) -> narsor_engine::orchestration::RunnerReportOutcome {
    let record = fx.control.task(&task(id)).unwrap();
    let mut snapshot = safe_point_snapshot(
        record
            .runner
            .as_ref()
            .map_or(1, |runner| runner.snapshot.snapshot_sequence + 1),
    );
    snapshot.safe_point = false;
    snapshot.execution_status = ExecutionStatus::InputNeeded;
    snapshot.execution_cursor.execution_id = Some("exec-1".into());
    snapshot.pending_input = Some(pending_input(episode));
    snapshot.gate_watch = Some(watch);
    send_snapshot(fx, id, snapshot).expect("runner snapshot")
}

/// The gate `review_work` of [`WATCHED_REVIEW`] as the server puts it on
/// its queue: the declared queue, choices and variables, and the params
/// the runner rendered.
fn declared_review_watch() -> narsor_protocol::controller::GateWatch {
    use narsor_protocol::controller::{GateWatch, GateWatchChoice, GateWatchVariable};
    GateWatch {
        step: "review_work".into(),
        queue: "mr-review".into(),
        params: [("mr".to_string(), "42".to_string())].into(),
        choices: vec![
            GateWatchChoice {
                name: "approve".into(),
                description: Some("Merge it.".into()),
                requires_variables: Vec::new(),
            },
            GateWatchChoice {
                name: "revise".into(),
                description: None,
                requires_variables: vec!["note".into()],
            },
        ],
        variables: vec![GateWatchVariable {
            name: "note".into(),
            variable_type: Some("text".into()),
            description: Some("What to change.".into()),
            options: Vec::new(),
        }],
    }
}

#[test]
fn a_watched_episode_takes_queue_choices_and_variables_from_the_pinned_definition() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    running_with_workflow(&fx, "task-1", WATCHED_REVIEW, &lease);

    let entered = wait_at_gate(&fx, "task-1", "ask-1", review_watch());

    let began = entered.gate_change.began.expect("an episode began");
    assert_eq!(began.watch, declared_review_watch());
    assert_eq!(entered.task.watched_gate, Some(began));
}

#[test]
fn a_snapshot_from_an_older_runner_with_queue_choices_and_variables_is_accepted_and_ignored() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    running_with_workflow(&fx, "task-1", WATCHED_REVIEW, &lease);
    let mut snapshot = safe_point_snapshot(1);
    snapshot.safe_point = false;
    snapshot.execution_status = ExecutionStatus::InputNeeded;
    snapshot.execution_cursor.execution_id = Some("exec-1".into());
    snapshot.pending_input = Some(pending_input("ask-1"));
    snapshot.gate_watch = Some(review_watch());
    let mut wire = serde_json::to_value(snapshot.to_request().unwrap()).unwrap();
    let old_runner_fields = serde_json::json!({
        "queue": "other-queue",
        "choices": [{ "name": "approve" }],
        "variables": [{ "name": "unknown" }],
    });
    for (name, value) in old_runner_fields.as_object().unwrap() {
        wire["gate_watch"][name] = value.clone();
        wire["pending_input"]["form"]["gate_watch"][name] = value.clone();
    }
    wire["pending_input"]["form"]["gate_watch"]["step"] = "review_work".into();

    let request = serde_json::from_value(wire).expect("the old snapshot decodes");
    let decoded = RunnerSnapshot::from_request(request).expect("the old snapshot converts");
    let entered = send_snapshot(&fx, "task-1", decoded).expect("runner snapshot");

    let began = entered.gate_change.began.expect("an episode began");
    assert_eq!(began.watch, declared_review_watch());
    let stored = stored_json(&fx, "task-1");
    let reported = &stored["runner"]["snapshot"]["gate_watch"];
    assert_eq!(
        reported,
        &serde_json::json!({ "step": "review_work", "params": { "mr": "42" } })
    );
}

#[test]
fn a_reported_step_the_pinned_definition_does_not_watch_starts_no_episode() {
    // (workflow of the task, step the runner reports)
    let cases = [
        (Some(WATCHED_REVIEW), "implement"),
        (Some(WATCHED_REVIEW), "no_such_step"),
        (Some(WATCHED_REVIEW), "review\u{1b}[31m_work"),
        (None, "review_work"),
    ];
    for (workflow, step) in cases {
        let fx = Fixture::new();
        let lease = long_lease(&fx, "controller-a");
        match workflow {
            Some(yaml) => running_with_workflow(&fx, "task-1", yaml, &lease),
            None => {
                fx.running("task-1", &lease);
            }
        }
        let mut reported = review_watch();
        reported.step = step.into();

        let outcome = wait_at_gate(&fx, "task-1", "ask-1", reported);

        assert!(outcome.gate_change.is_empty(), "{workflow:?} {step:?}");
        assert_eq!(outcome.task.watched_gate, None, "{workflow:?} {step:?}");
    }
}

#[test]
fn an_episode_stored_with_another_queue_takes_the_definitions_at_recovery() {
    // A gate stored before the server derived it keeps what the runner
    // named until the control plane starts again.
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    running_with_workflow(&fx, "task-1", WATCHED_REVIEW, &lease);
    wait_at_gate(&fx, "task-1", "ask-1", review_watch());
    rewrite_stored(&fx, "task-1", |record| {
        record["watched_gate"]["watch"]["queue"] = "other-queue".into();
        record["watched_gate"]["watch"]["choices"] = serde_json::json!([]);
    });

    fx.reopen().recover().unwrap();

    let gate = fx.control.task(&task("task-1")).unwrap().watched_gate;
    let gate = gate.expect("the episode is kept");
    assert_eq!(gate.episode, "ask-1");
    assert_eq!(gate.watch, declared_review_watch());
}

#[test]
fn gates_outlive_an_unreadable_pinned_definition_at_recovery() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    running_with_workflow(&fx, "task-1", WATCHED_REVIEW, &lease);
    wait_at_gate(&fx, "task-1", "ask-1", review_watch());
    rewrite_stored(&fx, "task-1", |record| {
        let mut exiting = record["watched_gate"].clone();
        exiting["episode"] = "ask-0".into();
        record.insert("exiting_gates".into(), serde_json::json!([exiting]));
        record["launch_spec"]["definition"] = "not a workflow".into();
    });
    let before = fx.control.task(&task("task-1")).unwrap();

    fx.reopen().recover().unwrap();

    let after = fx.control.task(&task("task-1")).unwrap();
    assert_eq!(episode_of(&after.watched_gate), Some("ask-1"));
    assert_eq!(after.watched_gate, before.watched_gate);
    assert_eq!(after.exiting_gates, before.exiting_gates);
    assert_eq!(after.exiting_gates.len(), 1);
}

#[test]
fn a_gate_the_readable_definition_no_longer_watches_is_dropped_at_recovery() {
    let fx = Fixture::new();
    let lease = long_lease(&fx, "controller-a");
    running_with_workflow(&fx, "task-1", WATCHED_REVIEW, &lease);
    wait_at_gate(&fx, "task-1", "ask-1", review_watch());
    rewrite_stored(&fx, "task-1", |record| {
        record["watched_gate"]["watch"]["step"] = "implement".into();
    });

    fx.reopen().recover().unwrap();

    assert_eq!(fx.control.task(&task("task-1")).unwrap().watched_gate, None);
}

// ---------------------------------------------------------------------------
// Refreshing the environment of a task (U3 of the environment refresh)
// ---------------------------------------------------------------------------

fn owner() -> OwnerRef {
    OwnerRef::new("oidc:https://issuer|artur")
}

/// The task's pinned environment with a task image of one component
/// added: what the controller assembles after the catalogue gained it.
fn environment_with_task_image(
    fx: &Fixture,
    id: &str,
) -> narsor_engine::domain::ResolvedEnvironment {
    use narsor_engine::domain::{ImageSpec, TaskImage, TaskImageComponent};
    let mut environment = fx
        .control
        .task(&task(id))
        .unwrap()
        .launch_spec
        .environment
        .unwrap();
    environment.task_image = Some(TaskImage {
        base: ImageSpec::pinned("debian:trixie-slim"),
        components: vec![TaskImageComponent {
            name: "glab".to_string(),
            install: Some("apt-get install -y glab\n".to_string()),
            version: None,
            secrets: Vec::new(),
        }],
        secrets: Vec::new(),
    });
    environment.sealed()
}

fn refresh(
    fx: &Fixture,
    id: &str,
    expected_generation: Option<u64>,
) -> Result<TaskRecord, OrchestrationError> {
    fx.control
        .request_environment_refresh(&task(id), owner(), expected_generation)
}

fn events_after(fx: &Fixture, id: &str, revision: u64) -> Vec<TaskEventKind> {
    fx.control
        .events_since(&task(id), revision)
        .unwrap()
        .into_iter()
        .map(|event| event.kind)
        .collect()
}

#[test]
fn a_refresh_asks_the_controller_for_a_new_environment_and_records_what_changed() {
    use narsor_engine::controller_protocol::{ControllerIdentity, ProtocolError, ProtocolService};
    let fx = stopped_fixture();
    let before = fx.control.task(&task("task-1")).unwrap();
    // A task created before Phase B: the server assembled its environment.
    assert!(!before.launch_spec.is_controller_environment());
    let old_identity = before
        .launch_spec
        .pinned_environment()
        .unwrap()
        .identity
        .clone();

    let assembled = environment_with_task_image(&fx, "task-1");
    let record = refresh(&fx, "task-1", Some(before.generation)).expect("requested");

    assert_eq!(record.generation, before.generation + 1);
    assert_eq!(record.runner_state, RunnerState::Stopped);
    assert_eq!(record.resume, before.resume);
    let request = record.environment_refresh_requested.as_ref().unwrap();
    assert_eq!(request.requested_by, owner());
    assert_eq!(
        request.previous.as_ref().map(|previous| &previous.identity),
        Some(&old_identity)
    );
    // The refresh made it a controller spec of the same definition.
    let (old, new) = (&before.launch_spec, &record.launch_spec);
    assert!(new.is_controller_environment());
    assert_ne!(new.digest, old.digest);
    assert!(new.digest_is_valid());
    assert_eq!(
        (
            &new.workflow_id,
            &new.inputs,
            &new.workspace,
            &new.definition,
            new.resources
        ),
        (
            &old.workflow_id,
            &old.inputs,
            &old.workspace,
            &old.definition,
            old.resources
        )
    );
    assert_eq!(
        events_after(&fx, "task-1", before.revision),
        vec![TaskEventKind::EnvironmentRefreshRequested {
            requested_by: owner()
        }]
    );

    // The controller is served the definition without the environment, by
    // the new generation only, and pins the one it assembled.
    let service = ProtocolService::new(
        fx.reopen(),
        crate::environment_support::seeded_resolver(fx.root.path()),
    );
    let controller = ControllerIdentity {
        controller_id: "controller-a".to_string(),
    };
    let served = service
        .launch_spec(&controller, "task-1", record.generation)
        .expect("the spec of the new generation");
    assert!(served.pinned_environment().is_none());
    served
        .check_pinned_digest(&new.digest)
        .expect("the served spec verifies against the new digest");
    let stale = service
        .launch_spec(&controller, "task-1", before.generation)
        .unwrap_err();
    assert!(
        matches!(&stale, ProtocolError::Conflict { code, .. } if *code == "stale_generation"),
        "{stale:?}"
    );

    let pinned = fx
        .control
        .pin_environment(&task("task-1"), record.generation, assembled.clone())
        .expect("pinned");

    assert_eq!(pinned.environment_refresh_requested, None);
    assert_eq!(pinned.generation, record.generation);
    assert_eq!(
        pinned.launch_spec.digest, new.digest,
        "the definition digest stays"
    );
    assert_eq!(pinned.launch_spec.pinned_environment(), Some(&assembled));
    let Some(TaskEventKind::EnvironmentRefreshed {
        requested_by,
        old_identity: reported_old,
        new_identity,
        diff,
    }) = events_after(&fx, "task-1", record.revision).pop()
    else {
        panic!("a refresh event");
    };
    assert_eq!(requested_by, owner());
    assert_eq!(
        (reported_old, new_identity),
        (old_identity, assembled.identity)
    );
    assert_eq!(diff.task_image_components.added, vec!["glab".to_string()]);
    assert!(service
        .launch_spec(&controller, "task-1", record.generation)
        .unwrap()
        .pinned_environment()
        .is_some());
}

#[test]
fn an_unchanged_environment_is_recorded_as_such_and_a_stale_generation_is_refused() {
    let fx = stopped_fixture();
    let before = fx.control.task(&task("task-1")).unwrap();
    let same = before.launch_spec.environment.clone().unwrap();
    let stale = refresh(&fx, "task-1", Some(before.generation - 1)).unwrap_err();
    assert!(
        matches!(stale, OrchestrationError::StaleGeneration { .. }),
        "{stale:?}"
    );
    let first = refresh(&fx, "task-1", Some(before.generation)).unwrap();
    // A second request before the controller reported still compares
    // against the environment the task last ran with.
    let requested = refresh(&fx, "task-1", Some(first.generation)).unwrap();

    let pinned = fx
        .control
        .pin_environment(&task("task-1"), requested.generation, same.clone())
        .expect("pinned");

    assert_eq!(pinned.launch_spec.pinned_environment(), Some(&same));
    assert_eq!(pinned.environment_refresh_requested, None);
    assert_eq!(
        events_after(&fx, "task-1", requested.revision),
        vec![TaskEventKind::EnvironmentUnchanged {
            requested_by: owner(),
            identity: same.identity.clone(),
        }]
    );
    // Without a request a pinned task keeps its environment.
    let other = environment_with_task_image(&fx, "task-1");
    let refused = fx
        .control
        .pin_environment(&task("task-1"), requested.generation, other)
        .unwrap_err();
    assert!(
        matches!(refused, OrchestrationError::EnvironmentPinned { .. }),
        "{refused:?}"
    );
}

/// Drives a fresh task to `Stopped` with its execution completed: the runner
/// reports the finished run at its safe point, and the pause completes.
fn stopped_finished(fx: &Fixture, id: &str, lease: &BackendLease) {
    fx.running(id, lease);
    fx.command(id, OwnerCommand::Pause, "pause-1");
    let mut snapshot = safe_point_snapshot(1);
    snapshot.execution_status = ExecutionStatus::Completed;
    fx.control
        .record_runner_snapshot(&task(id), "pod-g1", 1, snapshot)
        .expect("finished run at a safe point");
    let generation = fx.control.task(&task(id)).unwrap().generation;
    let stopped = fx
        .control
        .report(report(
            id,
            lease,
            generation,
            Observation::PausedAtSafePoint,
            None,
        ))
        .expect("pause completes")
        .task;
    assert_eq!(stopped.runner_state, RunnerState::Stopped);
    assert_eq!(
        stopped.task_state(),
        narsor_engine::orchestration::TaskState::Finished
    );
}

#[test]
fn a_task_with_a_live_workload_or_whose_work_ended_is_not_refreshed() {
    type Setup = fn(&Fixture, &BackendLease);
    let cases: [(&str, Setup, &str); 8] = [
        (
            "running",
            |fx, lease| {
                fx.running("task-1", lease);
            },
            "pause it",
        ),
        (
            "provisioning",
            |fx, lease| {
                fx.create("task-1");
                fx.observe("task-1", lease, Observation::StartAccepted)
                    .unwrap();
            },
            "pause it",
        ),
        (
            "pause requested",
            |fx, lease| {
                fx.running("task-1", lease);
                fx.command("task-1", OwnerCommand::Pause, "pause-1");
            },
            "is pausing",
        ),
        (
            "unknown",
            |fx, lease| {
                fx.running("task-1", lease);
                fx.observe(
                    "task-1",
                    lease,
                    Observation::WorkloadLost { state_known: false },
                )
                .unwrap();
            },
            "not known",
        ),
        (
            "queued and admitted",
            |fx, _| {
                fx.create("task-1");
                fx.admit("task-1");
                assert!(fx
                    .control
                    .task(&task("task-1"))
                    .unwrap()
                    .reservation
                    .is_some());
            },
            "admitted",
        ),
        (
            "stopped and finished",
            |fx, lease| {
                stopped_finished(fx, "task-1", lease);
            },
            "the task is finished",
        ),
        (
            "archiving",
            |fx, lease| {
                fx.running("task-1", lease);
                fx.command("task-1", OwnerCommand::Archive, "archive-1");
            },
            "being archived",
        ),
        (
            "archived",
            |fx, _| {
                fx.create("task-1");
                fx.command("task-1", OwnerCommand::Archive, "archive-1");
            },
            "being archived",
        ),
    ];
    for (case, setup, expected) in cases {
        let fx = Fixture::new();
        let lease = fx.lease("controller-a");
        setup(&fx, &lease);
        let before = fx.control.task(&task("task-1")).unwrap();

        let refused = refresh(&fx, "task-1", Some(before.generation)).unwrap_err();

        let OrchestrationError::EnvironmentRefreshRefused { reason, .. } = &refused else {
            panic!("{case}: {refused:?}");
        };
        assert!(reason.contains(expected), "{case}: {reason}");
        let after = fx.control.task(&task("task-1")).unwrap();
        assert_eq!(after.revision, before.revision, "{case}");
        assert_eq!(after.launch_spec, before.launch_spec, "{case}");
    }
}

#[test]
fn a_queued_or_interrupted_task_is_refreshed_in_place_and_old_policy_commands_go_stale() {
    type Setup = fn(&Fixture, &BackendLease);
    let cases: [(&str, Setup, RunnerState); 3] = [
        (
            "queued, not admitted",
            |fx, _| {
                fx.create("task-1");
            },
            RunnerState::Queued,
        ),
        (
            "interrupted, attempt planned",
            |fx, lease| {
                fx.running("task-1", lease);
                lose(fx, "task-1", lease, true, "exited");
            },
            RunnerState::Interrupted,
        ),
        (
            "interrupted, auto-resume exhausted",
            |fx, lease| {
                fx.running("task-1", lease);
                lose(fx, "task-1", lease, true, "exited");
                for _ in 2..=6 {
                    lose_again_while_provisioning(fx, "task-1", lease, "exited");
                }
                assert!(fx
                    .control
                    .task(&task("task-1"))
                    .unwrap()
                    .resume
                    .exhausted
                    .is_some());
            },
            RunnerState::Interrupted,
        ),
    ];
    for (case, setup, state) in cases {
        let fx = Fixture::new();
        let lease = long_lease(&fx, "controller-a");
        setup(&fx, &lease);
        let before = fx.control.task(&task("task-1")).unwrap();

        let record = refresh(&fx, "task-1", Some(before.generation))
            .unwrap_or_else(|error| panic!("{case}: {error}"));

        assert_eq!(record.runner_state, state, "{case}");
        assert_eq!(record.generation, before.generation + 1, "{case}");
        assert_eq!(record.resume, before.resume, "{case}");
        assert_eq!(record.reservation, before.reservation, "{case}");
        let late = fx
            .control
            .auto_resume(&task("task-1"), before.generation)
            .unwrap_err();
        assert!(
            matches!(late, OrchestrationError::StaleGeneration { .. }),
            "{case}: {late:?}"
        );
    }
}

mod usage_wait {
    use super::*;
    use narsor_engine::controller_protocol::{OwnerCommandRequest, ProtocolError, ProtocolService};
    use narsor_engine::orchestration::{SlotReleaseReason, TaskState, TaskUsageWait};
    use narsor_protocol::controller::{PauseReason, UsageLimitWait};

    fn at(hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 3, hour, minute, second)
            .unwrap()
    }

    fn set_clock(fx: &Fixture, to: DateTime<Utc>) {
        let now = fx.control.now();
        assert!(to >= now, "the clock only moves forward");
        fx.clock.advance(to - now);
    }

    fn central(fx: &Fixture, slots: Option<u32>) -> ProtocolService {
        ProtocolService::new(
            fx.reopen(),
            crate::environment_support::seeded_resolver(fx.root.path()),
        )
        .with_max_concurrent_tasks(slots)
    }

    fn runner_reports_wait(
        fx: &Fixture,
        central: &ProtocolService,
        id: &str,
        resets_at: Option<Option<DateTime<Utc>>>,
    ) -> TaskRecord {
        let record = fx.control.task(&task(id)).unwrap();
        let launch_generation = launch_generation_of(&record);
        let sequence = record
            .runner
            .as_ref()
            .map_or(1, |runner| runner.snapshot.snapshot_sequence + 1);
        let mut snapshot = safe_point_snapshot(sequence);
        snapshot.safe_point = false;
        snapshot.execution_cursor.execution_id = Some("exec-1".to_string());
        snapshot.execution_status = ExecutionStatus::Paused;
        snapshot.usage_wait = resets_at.map(|resets_at| UsageLimitWait {
            harness: "claude-code".to_string(),
            resets_at,
        });
        central
            .record_runner_snapshot(
                &task(id),
                &format!("pod-g{launch_generation}"),
                launch_generation,
                snapshot,
                Duration::seconds(300),
            )
            .expect("runner snapshot")
            .task
    }

    fn stopped_waiting(fx: &Fixture, central: &ProtocolService, id: &str, lease: &BackendLease) {
        fx.running(id, lease);
        runner_reports_wait(fx, central, id, Some(Some(at(15, 0, 0))));
        central.slot_release_pass();
        fx.observe(id, lease, Observation::PausedAtSafePoint)
            .expect("the runner stops at its safe point");
        assert_eq!(
            fx.control.task(&task(id)).unwrap().runner_state,
            RunnerState::Stopped
        );
    }

    fn events(fx: &Fixture, id: &str) -> Vec<TaskEventKind> {
        fx.control
            .events_since(&task(id), 0)
            .unwrap()
            .into_iter()
            .map(|event| event.kind)
            .collect()
    }

    #[test]
    fn a_reported_wait_plans_the_resume_and_frees_the_slot_at_once() {
        let cases = [
            ("reset at 15:00", Some(at(15, 0, 0)), at(15, 1, 0)),
            ("no reset time", None, at(12, 15, 0)),
        ];
        for (case, resets_at, resume_at) in cases {
            let fx = Fixture::new();
            let central = central(&fx, None);
            let lease = long_lease(&fx, "controller-a");
            fx.running("task-1", &lease);

            let waiting = runner_reports_wait(&fx, &central, "task-1", Some(resets_at));

            assert_eq!(
                waiting.usage_wait,
                Some(TaskUsageWait {
                    harness: "claude-code".to_string(),
                    resets_at,
                    resume_at,
                }),
                "{case}"
            );
            assert_eq!(waiting.task_state(), TaskState::Paused, "{case}");
            assert!(
                events(&fx, "task-1").contains(&TaskEventKind::UsageWaitScheduled {
                    harness: "claude-code".to_string(),
                    resets_at,
                    resume_at,
                })
            );
            assert_eq!(
                central.slot_release_pass().released,
                vec![task("task-1")],
                "{case}"
            );
            assert!(
                events(&fx, "task-1").contains(&TaskEventKind::SlotReleased {
                    reason: SlotReleaseReason::UsageLimit
                })
            );
            fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
                .expect("safe point");
            let stopped = fx.control.task(&task("task-1")).unwrap();
            assert_eq!(stopped.runner_state, RunnerState::Stopped, "{case}");
            assert!(!stopped.holds_capacity(), "{case}");
            assert_eq!(stopped.task_state(), TaskState::Paused, "{case}");
            assert_eq!(
                central.summarize(&stopped).unwrap().pause_reason,
                Some(PauseReason::UsageLimit {
                    harness: "claude-code".to_string(),
                    resumes_at: resume_at,
                }),
                "{case}"
            );
            assert_eq!(
                stopped.usage_wait.map(|wait| wait.resume_at),
                Some(resume_at)
            );
        }
    }

    #[test]
    fn a_wait_survives_a_restart_of_the_central_and_resumes_at_its_planned_time() {
        let fx = Fixture::new();
        let lease = long_lease(&fx, "controller-a");
        stopped_waiting(&fx, &central(&fx, None), "task-1", &lease);
        let generation = fx.control.task(&task("task-1")).unwrap().generation;

        set_clock(&fx, at(14, 0, 0));
        let restarted = central(&fx, None);
        set_clock(&fx, at(15, 0, 59));
        assert!(restarted.usage_resume_pass().resumed.is_empty());
        assert_eq!(
            fx.control.task(&task("task-1")).unwrap().runner_state,
            RunnerState::Stopped
        );

        set_clock(&fx, at(15, 1, 0));
        assert_eq!(restarted.usage_resume_pass().resumed, vec![task("task-1")]);
        assert!(restarted.usage_resume_pass().resumed.is_empty());

        let resumed = fx.control.task(&task("task-1")).unwrap();
        assert_eq!(resumed.runner_state, RunnerState::Provisioning);
        assert_eq!(resumed.usage_wait, None);
        let receipt = resumed.commands.last().unwrap();
        assert_eq!(
            (
                receipt.command,
                receipt.idempotency_key.as_str(),
                receipt.actor
            ),
            (
                OwnerCommand::Resume,
                format!("usage-resume:{generation}").as_str(),
                CommandActor::Policy
            )
        );
    }

    #[test]
    fn a_runner_lost_during_the_wait_is_resumed_at_the_planned_time_not_by_the_loss_policy() {
        let fx = Fixture::new();
        let central = central(&fx, None);
        let lease = long_lease(&fx, "controller-a");
        fx.running("task-1", &lease);
        runner_reports_wait(&fx, &central, "task-1", Some(Some(at(15, 0, 0))));
        lose(&fx, "task-1", &lease, true, "the pod was evicted");

        set_clock(&fx, at(13, 0, 0));
        assert!(central.auto_resume_pass().resumed.is_empty());
        let lost = fx.control.task(&task("task-1")).unwrap();
        assert_eq!(lost.runner_state, RunnerState::Interrupted);
        assert_eq!(lost.task_state(), TaskState::Paused);

        set_clock(&fx, at(15, 1, 0));
        assert!(central.auto_resume_pass().resumed.is_empty());
        assert_eq!(central.usage_resume_pass().resumed, vec![task("task-1")]);
        assert_eq!(
            fx.control.task(&task("task-1")).unwrap().runner_state,
            RunnerState::Provisioning
        );
    }

    #[test]
    fn on_a_full_backend_the_planned_resume_waits_in_the_queue_at_its_own_place() {
        let fx = Fixture::new();
        let central = central(&fx, Some(1));
        let lease = long_lease(&fx, "controller-a");
        stopped_waiting(&fx, &central, "task-1", &lease);
        fx.running("task-2", &lease);
        let before = fx.control.task(&task("task-1")).unwrap();

        set_clock(&fx, at(15, 1, 0));
        assert_eq!(central.usage_resume_pass().resumed, vec![task("task-1")]);

        let queued = fx.control.task(&task("task-1")).unwrap();
        assert_eq!(queued.runner_state, RunnerState::Queued);
        assert_eq!(queued.position_key, before.position_key);
        assert_eq!(queued.usage_wait, None);
    }

    #[test]
    fn the_owner_decides_over_the_planned_resume() {
        let fx = Fixture::new();
        let central_a = central(&fx, None);
        let lease = long_lease(&fx, "controller-a");
        fx.running("task-1", &lease);
        runner_reports_wait(&fx, &central_a, "task-1", Some(Some(at(15, 0, 0))));
        let paused = fx.command("task-1", OwnerCommand::Pause, "pause-1");
        assert_eq!(paused.usage_wait, None);
        let late = runner_reports_wait(&fx, &central_a, "task-1", Some(Some(at(15, 0, 0))));
        assert_eq!(late.usage_wait, None);
        fx.observe("task-1", &lease, Observation::PausedAtSafePoint)
            .expect("safe point");

        stopped_waiting(&fx, &central_a, "task-2", &lease);
        let paused = fx.command("task-2", OwnerCommand::Pause, "pause-2");
        assert_eq!(paused.usage_wait, None);
        assert_eq!(paused.task_state(), TaskState::Paused);

        set_clock(&fx, at(15, 1, 0));
        assert!(central_a.usage_resume_pass().resumed.is_empty());
        for id in ["task-1", "task-2"] {
            assert_eq!(
                fx.control.task(&task(id)).unwrap().runner_state,
                RunnerState::Stopped,
                "{id}"
            );
        }

        let fx = Fixture::new();
        let central_b = central(&fx, None);
        let lease = long_lease(&fx, "controller-a");
        stopped_waiting(&fx, &central_b, "task-1", &lease);
        set_clock(&fx, at(14, 0, 0));
        let owner = OwnerRef::new("oidc:https://issuer|artur");
        let resumed = central_b
            .command(
                &owner,
                "task-1",
                OwnerCommandRequest {
                    command: OwnerCommand::Resume,
                    idempotency_key: "resume-1".to_string(),
                    expected_generation: None,
                    force: false,
                },
            )
            .expect("the owner's resume");
        assert_eq!(resumed.task.runner_state, RunnerState::Provisioning);
        assert_eq!(fx.control.task(&task("task-1")).unwrap().usage_wait, None);

        let forged = central_b
            .command(
                &owner,
                "task-1",
                OwnerCommandRequest {
                    command: OwnerCommand::Pause,
                    idempotency_key: "usage-resume:9".to_string(),
                    expected_generation: None,
                    force: false,
                },
            )
            .unwrap_err();
        assert!(
            matches!(&forged, ProtocolError::BadRequest { code, .. } if *code == "reserved_idempotency_key"),
            "{forged:?}"
        );
    }
}

/// Issue #237: while the controller that holds the lease reports that its
/// Docker does not answer, every admission is held and released by the
/// heartbeat that reports "answers" — through a real `ProtocolService`.
mod docker_not_answering {
    use super::*;
    use narsor_engine::auth::{pop, ControllerKey};
    use narsor_engine::controller_protocol::{
        ControllerIdentity, CreateEnrollmentRequest, HeartbeatRequest, ProtocolService,
    };

    /// A central with one enrolled controller that holds the lease.
    struct Central {
        service: ProtocolService,
        identity: ControllerIdentity,
        lease: BackendLease,
    }

    impl Central {
        fn new(fx: &Fixture, slots: Option<u32>) -> Self {
            let service = ProtocolService::new(
                fx.reopen(),
                crate::environment_support::seeded_resolver(fx.root.path()),
            )
            .with_max_concurrent_tasks(slots);
            let code = service
                .create_enrollment(CreateEnrollmentRequest::default())
                .expect("an enrollment code");
            let enrolled = service
                .enroll(pop::signed_enrollment_request(
                    &code.enrollment_code,
                    &ControllerKey::generate(),
                ))
                .expect("enroll");
            let lease = long_lease(fx, &enrolled.controller_id);
            Self {
                service,
                identity: ControllerIdentity {
                    controller_id: enrolled.controller_id,
                },
                lease,
            }
        }

        /// A heartbeat that says whether Docker answers; `None` is a
        /// controller that does not say (an older one, the process mode).
        fn heartbeat(&self, docker_answers: Option<bool>) {
            self.service
                .heartbeat(
                    &self.identity,
                    HeartbeatRequest {
                        docker_answers,
                        ..HeartbeatRequest::default()
                    },
                )
                .expect("heartbeat");
        }

        /// An owner command through the service, with its capacity rule.
        fn command(&self, id: &str, command: OwnerCommand, key: &str) -> TaskRecord {
            self.service
                .apply_command(&task(id), CommandRequest::new(command, key))
                .expect("owner command")
                .task
        }

        /// A new task, and the admission pass the service runs after it.
        fn create(&self, fx: &Fixture, id: &str) {
            fx.create(id);
            self.service.reschedule();
        }
    }

    fn events(fx: &Fixture, id: &str) -> Vec<TaskEventKind> {
        fx.control
            .events_since(&task(id), 0)
            .unwrap()
            .into_iter()
            .map(|event| event.kind)
            .collect()
    }

    #[test]
    fn a_new_task_waits_only_while_docker_does_not_answer_and_starts_on_the_heartbeat_that_says_it_does(
    ) {
        for (reported, expected) in [
            (None, QueueReason::Admitted),
            (Some(true), QueueReason::Admitted),
            (Some(false), QueueReason::DockerNotAnswering),
        ] {
            let fx = Fixture::new();
            let central = Central::new(&fx, None);
            central.create(&fx, "before");

            central.heartbeat(reported);
            central.create(&fx, "new");

            assert_eq!(reason(&fx, "new"), Some(expected), "{reported:?}");
            assert_eq!(
                reason(&fx, "before"),
                Some(QueueReason::Admitted),
                "{reported:?}: a reservation granted before the outage stays"
            );
            report_now(&fx, "before", &central.lease, Observation::StartAccepted)
                .expect("the admitted task starts");

            central.heartbeat(Some(true));
            assert_eq!(
                reason(&fx, "new"),
                Some(QueueReason::Admitted),
                "{reported:?}"
            );
        }
    }

    #[test]
    fn an_owner_resume_of_a_stopped_task_waits_for_docker_and_one_of_an_interrupted_task_does_not()
    {
        let fx = Fixture::new();
        let central = Central::new(&fx, Some(1));
        fx.running("stopped", &central.lease);
        fx.command("stopped", OwnerCommand::Pause, "pause-1");
        fx.observe("stopped", &central.lease, Observation::PausedAtSafePoint)
            .expect("stopped at its safe point");
        central.heartbeat(Some(false));

        let resumed = central.command("stopped", OwnerCommand::Resume, "resume-1");

        assert_eq!(resumed.runner_state, RunnerState::Queued);
        assert_eq!(
            reason(&fx, "stopped"),
            Some(QueueReason::DockerNotAnswering)
        );
        central.heartbeat(Some(true));
        assert_eq!(reason(&fx, "stopped"), Some(QueueReason::Admitted));

        // An interrupted task holds its slot: its resume needs no free one
        // and goes straight on, under a full limit, whatever Docker says.
        for answers in [true, false] {
            let fx = Fixture::new();
            let central = Central::new(&fx, Some(1));
            fx.running("lost", &central.lease);
            lose(
                &fx,
                "lost",
                &central.lease,
                true,
                "the container was removed",
            );
            central.heartbeat(Some(answers));

            let resumed = central.command("lost", OwnerCommand::Resume, "resume-1");

            assert_eq!(
                resumed.runner_state,
                RunnerState::Provisioning,
                "answers: {answers}"
            );
        }
    }

    #[test]
    fn a_due_automatic_resume_waits_for_docker_without_using_an_attempt() {
        let fx = Fixture::new();
        let central = Central::new(&fx, Some(1));
        fx.running("task-1", &central.lease);
        let lost = lose(&fx, "task-1", &central.lease, true, "Docker went away");
        let due = lost.resume.next_attempt_at.expect("a planned attempt");
        fx.clock
            .advance((due - fx.control.now()).max(Duration::zero()));
        central.heartbeat(Some(false));

        let pass = central.service.auto_resume_pass();

        assert!(pass.resumed.is_empty());
        let held = fx.control.task(&task("task-1")).unwrap();
        assert_eq!(held.runner_state, RunnerState::Interrupted);
        assert!(held.holds_capacity());
        assert_eq!(
            held.resume.consecutive_losses,
            lost.resume.consecutive_losses
        );
        assert!(!events(&fx, "task-1")
            .iter()
            .any(|event| matches!(event, TaskEventKind::AutoResumed { .. })));

        central.heartbeat(Some(true));
        assert_eq!(
            central.service.auto_resume_pass().resumed,
            vec![task("task-1")]
        );
        assert_eq!(
            fx.control.task(&task("task-1")).unwrap().runner_state,
            RunnerState::Provisioning
        );
    }
}

// ---------------------------------------------------------------------------
// The runtime a task was created with
// ---------------------------------------------------------------------------

#[test]
fn a_task_keeps_the_runtime_of_its_set_and_an_older_record_has_the_owners() {
    let fx = Fixture::new();
    fx.control
        .create_task(new_task("in-set").with_runtime(Some("team".to_string())))
        .expect("create task");
    fx.create("local");
    let path = fx.root.paths().orchestration_task_file("local");
    let written = fs::read_to_string(&path).unwrap();

    let reopened = fx.reopen();
    assert_eq!(
        reopened.task(&task("in-set")).unwrap().runtime.as_deref(),
        Some("team")
    );
    assert_eq!(reopened.task(&task("local")).unwrap().runtime, None);
    assert!(
        !written.contains("\"runtime\""),
        "a task of the owner's runtime writes its record as before: {written}"
    );
}
