//! A runner that only repeats itself costs the control plane no task write,
//! yet stays live; a runner that stops is lost on the usual delay.
//!
//! The service runs on a temporary state root with a clock the test moves.

use chrono::{DateTime, Duration, Utc};
use tokio::sync::broadcast::error::TryRecvError;

use crate::controller_protocol::credentials::{RunnerIdentity, RunnerRole};
use crate::controller_protocol::service::observers::tests::Fixture;
use crate::controller_protocol::wire::RunnerSnapshotResponse;
use crate::domain::{ExecutionStatus, TaskId};
use crate::orchestration::{
    ControllerReport, ExecutionCursor, Observation, ObservedSummary, RunnerSnapshot,
    SchedulingPolicy, TaskEventKind,
};
use narsor_protocol::controller::{
    AttentionItem, AttentionKind, Freshness, RunnerProblem, UsageLimitWait,
};

/// How often a runner sends a snapshot while it has nothing to say.
const HEARTBEAT_SECS: i64 = 25;

/// A task of `fx` whose first runner may report: `Running`, with a session.
fn running_task(fx: &Fixture) -> (TaskId, RunnerIdentity) {
    let task_id = fx.task("task-1");
    let control = fx.service.control_plane();
    let lease = control
        .acquire_lease("controller-a", Duration::days(1))
        .unwrap();
    control
        .schedule(&SchedulingPolicy {
            max_concurrent_tasks: Some(16),
            ..SchedulingPolicy::default()
        })
        .unwrap();
    for observation in [Observation::StartAccepted, Observation::RunnerReady] {
        control
            .report(ControllerReport {
                task_id: task_id.clone(),
                lease: lease.token(),
                desired_generation: control.task(&task_id).unwrap().generation,
                observation,
                resource: None,
                summary: ObservedSummary {
                    termination: None,
                    workload_present: true,
                    storage_present: true,
                    runner_status: None,
                    detail: None,
                    cause: None,
                    remaining: Vec::new(),
                },
                observed_at: fx.now(),
            })
            .unwrap();
    }
    fx.service
        .credentials()
        .issue_runner_session(
            RunnerRole::Worker,
            &task_id,
            "pod-1",
            1,
            0,
            Duration::days(1),
        )
        .unwrap();
    let identity = RunnerIdentity {
        role: RunnerRole::Worker,
        task_id: task_id.clone(),
        launch_generation: 1,
        incarnation: "pod-1".into(),
    };
    (task_id, identity)
}

/// What an idle runner reports; with `problem`, one that cannot work, whose
/// attention item counts from the observation, as the runner does.
fn idle_snapshot(sequence: u64, observed_at: DateTime<Utc>, problem: bool) -> RunnerSnapshot {
    let problem = problem.then(|| RunnerProblem {
        code: "workspace_unavailable".into(),
        message: "the workspace cannot be read".into(),
    });
    RunnerSnapshot {
        snapshot_sequence: sequence,
        execution_status: ExecutionStatus::Running,
        execution_cursor: ExecutionCursor {
            execution_id: Some("exec-1".into()),
            ..Default::default()
        },
        event_cursor: 7,
        pending_input: None,
        gate_watch: None,
        conversation: Default::default(),
        timeline: None,
        safe_point: false,
        attention: problem
            .iter()
            .map(|problem| AttentionItem {
                kind: AttentionKind::Problem,
                state_id: None,
                since: observed_at,
                waiting_id: problem.code.clone(),
            })
            .collect(),
        problem,
        conductor_available: false,
        agent_session_resumable: false,
        conductor_unavailable_reason: None,
        default_harness_unavailable: None,
        workspaces: Vec::new(),
        generated_title: None,
        usage_wait: None,
        observed_at,
    }
}

fn send(
    fx: &Fixture,
    identity: &RunnerIdentity,
    snapshot: &RunnerSnapshot,
) -> RunnerSnapshotResponse {
    fx.service
        .runner_snapshot(identity, snapshot.to_request().unwrap())
        .unwrap()
}

fn reported_events(fx: &Fixture, task_id: &TaskId) -> usize {
    fx.service
        .control_plane()
        .events_since(task_id, 0)
        .unwrap()
        .iter()
        .filter(|event| matches!(event.kind, TaskEventKind::RunnerReported { .. }))
        .count()
}

#[test]
fn an_idle_runner_stays_live_for_ten_minutes_without_a_write_or_a_wake_up() {
    for problem in [false, true] {
        let fx = Fixture::new();
        let (task_id, identity) = running_task(&fx);
        let control = fx.service.control_plane();
        assert!(send(&fx, &identity, &idle_snapshot(1, fx.now(), problem)).applied);
        let written = control.task(&task_id).unwrap().revision;
        let reports = reported_events(&fx, &task_id);
        let mut waiter = fx.service.subscribe();

        // One heartbeat every 25 s for ten minutes.
        for sequence in 2..=(1 + 600 / HEARTBEAT_SECS as u64) {
            fx.advance(HEARTBEAT_SECS);
            let heartbeat = idle_snapshot(sequence, fx.now(), problem);
            assert!(!send(&fx, &identity, &heartbeat).applied);
        }

        let record = control.task(&task_id).unwrap();
        assert_eq!(record.revision, written, "problem: {problem}");
        assert_eq!(
            reported_events(&fx, &task_id),
            reports,
            "problem: {problem}"
        );
        assert_eq!(
            waiter.try_recv().unwrap_err(),
            TryRecvError::Empty,
            "problem: {problem}"
        );
        let runner = fx.service.summarize(&record).unwrap().runner.unwrap();
        assert_eq!(runner.freshness, Freshness::Live, "problem: {problem}");
        assert_eq!(runner.last_contact_at, Some(fx.now()), "problem: {problem}");

        // The heartbeats stop: the runner is lost after the usual 90 s.
        fx.advance(90);
        let runner = fx.service.summarize(&record).unwrap().runner.unwrap();
        assert_eq!(runner.freshness, Freshness::Live, "problem: {problem}");
        fx.advance(1);
        let runner = fx.service.summarize(&record).unwrap().runner.unwrap();
        assert_eq!(runner.freshness, Freshness::Stale, "problem: {problem}");
    }
}

#[test]
fn an_absorbed_heartbeat_still_plans_the_usage_wait_the_record_lacks() {
    let fx = Fixture::new();
    let (task_id, identity) = running_task(&fx);
    let control = fx.service.control_plane();
    // The report is recorded without the service, which would have planned
    // the wait: the record knows none while the runner reports one.
    let mut waiting = idle_snapshot(1, fx.now(), false);
    waiting.execution_status = ExecutionStatus::Paused;
    waiting.usage_wait = Some(UsageLimitWait {
        harness: "claude-code".into(),
        resets_at: Some(fx.now() + Duration::hours(2)),
    });
    control
        .record_runner_snapshot(&task_id, "pod-1", 1, waiting.clone())
        .unwrap();
    assert_eq!(control.task(&task_id).unwrap().usage_wait, None);

    fx.advance(HEARTBEAT_SECS);
    waiting.snapshot_sequence = 2;
    waiting.observed_at = fx.now();
    send(&fx, &identity, &waiting);

    let planned = control.task(&task_id).unwrap().usage_wait;
    assert_eq!(planned.map(|wait| wait.harness), Some("claude-code".into()));
}

#[test]
fn the_configured_periods_decide_when_a_waiting_task_frees_its_slot_and_resumes() {
    let timings = crate::controller_protocol::SlotReleaseTimings {
        grace: std::time::Duration::from_secs(42),
        usage_wait_retry: std::time::Duration::from_secs(60),
        ..Default::default()
    };
    let fx = Fixture::with_config(crate::controller_protocol::ProtocolConfig {
        slot_release_timings: timings,
        ..Default::default()
    });
    let (task_id, identity) = running_task(&fx);
    let control = fx.service.control_plane();

    let mut failed = idle_snapshot(1, fx.now(), false);
    failed.execution_status = ExecutionStatus::Failed;
    send(&fx, &identity, &failed);
    assert_eq!(
        control.task(&task_id).unwrap().slot_release_due_at,
        Some(fx.now() + Duration::seconds(42))
    );

    let mut waiting = idle_snapshot(2, fx.now(), false);
    waiting.execution_status = ExecutionStatus::Paused;
    waiting.usage_wait = Some(UsageLimitWait {
        harness: "claude-code".into(),
        resets_at: None,
    });
    send(&fx, &identity, &waiting);
    let planned = control.task(&task_id).unwrap().usage_wait.expect("planned");
    assert_eq!(planned.resume_at, fx.now() + Duration::seconds(60));
}
