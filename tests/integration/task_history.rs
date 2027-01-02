//! A task's timeline lives in files of its own, next to its record: a
//! runner report appends only what is new, and the reads of the record do
//! not pay for the history.

use std::fs;
use std::path::PathBuf;

use chrono::{Duration, TimeZone, Utc};
use narsor_engine::controller_protocol::ProtocolService;
use narsor_engine::domain::{ExecutionStatus, TaskId, TaskLaunchSpec};
use narsor_engine::engine::Timeline;
use narsor_engine::orchestration::{
    BackendLease, ControlPlane, ControllerReport, NewTask, Observation, ObservedSummary, OwnerRef,
    RunnerSnapshot, SchedulingPolicy,
};
use narsor_engine::persistence::read_stats::{measure, IoStats};
use narsor_engine::persistence::ServerStatePaths;

pub(crate) const OWNER: &str = "oidc:https://issuer|artur";
const STEPS: usize = 4;

/// A control plane on a temporary state root, with running tasks.
pub(crate) struct Store {
    pub(crate) root: PathBuf,
    pub(crate) control: ControlPlane,
    pub(crate) lease: BackendLease,
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Store {
    pub(crate) fn new() -> Self {
        let root = std::env::temp_dir().join(format!("narsor-history-{}", uuid::Uuid::new_v4()));
        let control = ControlPlane::new(ServerStatePaths::new(&root));
        let lease = control
            .acquire_lease("controller-a", Duration::minutes(5))
            .unwrap();
        Self {
            root,
            control,
            lease,
        }
    }

    pub(crate) fn paths(&self) -> ServerStatePaths {
        ServerStatePaths::new(&self.root)
    }

    pub(crate) fn service(&self) -> ProtocolService {
        ProtocolService::new(
            ControlPlane::new(self.paths()),
            crate::environment_support::seeded_resolver(&self.root),
        )
    }

    /// Creates `id` and drives it to `Running`.
    pub(crate) fn running(&self, id: &str) {
        self.running_with(id, launch_spec());
    }

    /// [`Self::running`] with a launch spec of its own.
    pub(crate) fn running_with(&self, id: &str, launch_spec: TaskLaunchSpec) {
        self.control
            .create_task(NewTask::new(task(id), OwnerRef::new(OWNER), launch_spec))
            .unwrap();
        let policy = SchedulingPolicy {
            max_concurrent_tasks: Some(16),
            ..SchedulingPolicy::default()
        };
        self.control.schedule(&policy).unwrap();
        for observation in [Observation::StartAccepted, Observation::RunnerReady] {
            let generation = self.control.task(&task(id)).unwrap().generation;
            self.control
                .report(ControllerReport {
                    task_id: task(id),
                    lease: self.lease.token(),
                    desired_generation: generation,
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
                    observed_at: Utc::now(),
                })
                .unwrap();
        }
    }

    /// The runner of `id` reports `timeline` with the next sequence;
    /// whether the report was applied.
    pub(crate) fn report(&self, id: &str, timeline: Timeline) -> bool {
        let sequence = self
            .control
            .task(&task(id))
            .unwrap()
            .runner
            .map_or(1, |runner| runner.snapshot.snapshot_sequence + 1);
        self.report_at(id, sequence, timeline)
    }

    pub(crate) fn report_at(&self, id: &str, sequence: u64, timeline: Timeline) -> bool {
        let event_cursor = timeline.links.keys().last().copied().unwrap_or(0);
        self.control
            .record_runner_snapshot(
                &task(id),
                "pod-g1",
                1,
                snapshot(sequence, event_cursor, timeline),
            )
            .unwrap()
            .applied
    }

    pub(crate) fn task_dir(&self, id: &str) -> PathBuf {
        self.paths().orchestration_task_dir(id)
    }

    /// The names of the history files of `id`.
    pub(crate) fn history_files(&self, id: &str) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(self.task_dir(id))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("history-"))
            .collect();
        names.sort();
        names
    }

    pub(crate) fn stored_timeline(&self, id: &str) -> Option<Timeline> {
        let record = self.control.task(&task(id)).unwrap();
        self.control.store().reported_timeline(&record).unwrap()
    }
}

pub(crate) fn task(id: &str) -> TaskId {
    TaskId::parse(id).unwrap()
}

pub(crate) fn launch_spec() -> TaskLaunchSpec {
    use narsor_engine::domain::{
        GitIdentity, ResolvedEnvironment, ResourceProfile, TaskRepository, TaskRepositorySource,
        TaskWorkspace,
    };
    TaskLaunchSpec::new(
        "implement-feature",
        3,
        serde_json::json!({}),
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
        )),
        ResolvedEnvironment::harness_only("claude-code"),
        ResourceProfile::new(1000, 2048),
    )
}

/// A timeline of [`STEPS`] steps, each with its ids, and `links` event
/// links, 1 to `links`, spread over the steps.
pub(crate) fn timeline(links: u64) -> Timeline {
    let positions: Vec<_> = (0..STEPS)
        .map(|step| {
            serde_json::json!({
                "label": format!("step-{step} #1"),
                "state_id": format!("step-{step}"),
                "visit": 1,
                "action_execution_id": format!("act-{step}"),
                "action_type": "agent",
                "status": if step + 1 == STEPS { "in_progress" } else { "succeeded" },
                "started_at": format!("2026-12-03T10:0{step}:00Z"),
                "ended_at": (step + 1 < STEPS).then(|| format!("2026-12-03T10:0{step}:30Z")),
                "error": null,
                "resumed_harness_session": format!("session-{step}"),
                "harness_session_interrupted": false,
                "retry_pending": false,
                "conversation": { "state": "recorded" },
                "session_number": 1,
                "attempts": [format!("act-{step}")],
                "harness": "claude-code",
                "harness_session_id": format!("session-{step}"),
                "usage": { "total": { "input": 1000, "output": 200 }, "cost_usd": 0.25 }
            })
        })
        .collect();
    let links: serde_json::Map<_, _> = (1..=links)
        .map(|sequence| {
            (
                sequence.to_string(),
                serde_json::json!({
                    "link": "position",
                    "value": format!("step-{} #1", sequence % STEPS as u64),
                }),
            )
        })
        .collect();
    serde_json::from_value(serde_json::json!({
        "positions": positions,
        "links": links,
        "default_position": format!("step-{} #1", STEPS - 1),
    }))
    .unwrap()
}

/// [`timeline`] whose first link points elsewhere, as when the runner
/// merges two steps.
fn relabelled(links: u64) -> Timeline {
    let mut timeline = timeline(links);
    timeline.links.insert(
        1,
        serde_json::from_value(serde_json::json!({
            "link": "no_link",
            "value": { "reason": "merged" },
        }))
        .unwrap(),
    );
    timeline
}

fn snapshot(sequence: u64, event_cursor: u64, timeline: Timeline) -> RunnerSnapshot {
    let mut snapshot: RunnerSnapshot = serde_json::from_value(serde_json::json!({
        "snapshot_sequence": sequence,
        "execution_status": "running",
        "event_cursor": event_cursor,
        "observed_at": Utc.with_ymd_and_hms(2026, 12, 3, 10, 0, 0).unwrap(),
    }))
    .unwrap();
    snapshot.execution_status = ExecutionStatus::Running;
    snapshot.execution_cursor.execution_id = Some("exec-1".to_string());
    snapshot.timeline = Some(timeline);
    snapshot
}

#[test]
fn reports_whose_links_grow_append_to_one_history_file_and_the_record_holds_no_timeline() {
    let store = Store::new();
    store.running("task-1");

    for links in 1..=10 {
        assert!(store.report("task-1", timeline(links)));
    }

    assert_eq!(store.history_files("task-1"), ["history-1.jsonl"]);
    assert_eq!(store.stored_timeline("task-1"), Some(timeline(10)));
    let record = fs::read_to_string(store.task_dir("task-1").join("task.json")).unwrap();
    assert!(!record.contains("\"links\""), "{record}");
    assert!(!record.contains("\"positions\""), "{record}");
}

#[test]
fn a_report_that_relabels_an_older_link_writes_the_next_history_file_and_deletes_the_old() {
    let store = Store::new();
    store.running("task-1");
    store.report("task-1", timeline(5));

    store.report("task-1", relabelled(6));

    assert_eq!(store.history_files("task-1"), ["history-2.jsonl"]);
    assert_eq!(store.stored_timeline("task-1"), Some(relabelled(6)));
}

#[test]
fn a_history_file_that_a_crash_left_too_long_or_too_short_is_repaired_by_the_next_report() {
    // Bytes past the stored length are an append nobody committed: they are
    // not read, and the next report cuts them before it appends. Missing
    // bytes are an append that was lost: the next report writes the whole
    // history again.
    let cases: [(&str, fn(&mut Vec<u8>), &str); 2] = [
        (
            "too long",
            |bytes| bytes.extend_from_slice(b"{\"links\":{\"99\":"),
            "history-1.jsonl",
        ),
        (
            "too short",
            |bytes| bytes.truncate(bytes.len() - 5),
            "history-2.jsonl",
        ),
    ];
    for (case, damage, expected_file) in cases {
        let store = Store::new();
        store.running("task-1");
        store.report("task-1", timeline(3));
        let file = store.task_dir("task-1").join("history-1.jsonl");
        let mut bytes = fs::read(&file).unwrap();
        damage(&mut bytes);
        fs::write(&file, &bytes).unwrap();
        if case == "too long" {
            assert_eq!(store.stored_timeline("task-1"), Some(timeline(3)), "{case}");
        }

        store.report("task-1", timeline(4));

        assert_eq!(store.history_files("task-1"), [expected_file], "{case}");
        assert_eq!(store.stored_timeline("task-1"), Some(timeline(4)), "{case}");
    }
}

#[test]
fn a_repeated_report_and_a_heartbeat_with_the_same_timeline_write_nothing() {
    let store = Store::new();
    store.running("task-1");
    store.report_at("task-1", 1, timeline(3));
    let revision = store.control.task(&task("task-1")).unwrap().revision;

    let redelivered = store.report_at("task-1", 1, timeline(3));
    let heartbeat = store.report_at("task-1", 2, timeline(3));
    let changed = store.report_at("task-1", 3, timeline(4));

    assert!(!redelivered);
    assert!(!heartbeat);
    assert!(changed);
    assert_eq!(
        store.control.task(&task("task-1")).unwrap().revision,
        revision + 1
    );
}

/// What one more report with one more link reads and writes, after
/// `links` links were stored.
fn one_report_after(links: u64) -> IoStats {
    let store = Store::new();
    store.running("task-1");
    store.report("task-1", timeline(links));
    measure(|| store.report("task-1", timeline(links + 1))).1
}

#[test]
fn what_a_report_reads_and_writes_does_not_grow_with_the_stored_history() {
    let short = one_report_after(100);
    let long = one_report_after(10_000);

    assert_eq!(short.files_read, long.files_read);
    // A few digits of the sequence numbers differ, nothing more: the
    // history itself is about 400 KiB longer.
    assert!(
        long.bytes_read.abs_diff(short.bytes_read) < 256,
        "{short:?} {long:?}"
    );
    assert!(
        long.bytes_written.abs_diff(short.bytes_written) < 256,
        "{short:?} {long:?}"
    );
}

#[test]
fn the_timeline_and_the_executions_view_show_what_the_runner_reported() {
    let store = Store::new();
    store.running("task-1");
    store.report("task-1", timeline(5));
    store.report("task-1", relabelled(7));
    let service = store.service();
    let owner = OwnerRef::new(OWNER);

    let served = service.timeline(&owner, "task-1").unwrap();
    let executions = service.executions(&owner).unwrap().executions;

    assert_eq!(served.timeline, Some(relabelled(7)));
    assert_eq!(executions.len(), 1);
    assert_eq!(
        executions[0].started_at,
        Utc.with_ymd_and_hms(2026, 12, 3, 10, 0, 0).unwrap()
    );
}

#[test]
fn the_owner_list_and_the_executions_view_read_the_same_whatever_the_history_length() {
    let store = Store::new();
    store.running("task-1");
    store.running("task-2");
    let service = store.service();
    let owner = OwnerRef::new(OWNER);
    let reads = |service: &ProtocolService| {
        let list = measure(|| service.list_tasks_where(&owner, Some(false)).unwrap()).1;
        let executions = measure(|| service.executions(&owner).unwrap()).1;
        (list, executions)
    };
    store.report("task-1", timeline(100));
    store.report("task-2", timeline(100));
    let (short_list, short_executions) = reads(&service);

    store.report("task-1", timeline(10_000));
    store.report("task-2", timeline(10_000));
    let (long_list, long_executions) = reads(&service);

    for (short, long) in [(short_list, long_list), (short_executions, long_executions)] {
        assert_eq!(short.files_read, long.files_read);
        assert!(
            long.bytes_read.abs_diff(short.bytes_read) < 512,
            "{short:?} {long:?}"
        );
    }
}

#[test]
fn a_timeline_read_raced_by_a_full_rewrite_still_gives_the_new_timeline() {
    let store = Store::new();
    store.running("task-1");
    store.report("task-1", timeline(5));
    let read_before = store.control.task(&task("task-1")).unwrap();

    store.report("task-1", relabelled(6));

    let timeline = store
        .control
        .store()
        .reported_timeline(&read_before)
        .unwrap();
    assert_eq!(timeline, Some(relabelled(6)));
}
