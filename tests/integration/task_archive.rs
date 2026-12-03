//! An archived task leaves the folder of active tasks for the archive, with
//! one line in the archive index: the reads of active tasks never open its
//! files, and what they need of it comes from that line.

use std::fs;
use std::str::FromStr;

use chrono::Utc;
use narsor_engine::controller_protocol::{OwnerCommandRequest, StreamCursor};
use narsor_engine::domain::BackendId;
use narsor_engine::orchestration::{
    archived_timeline, BackendAvailability, CommandRequest, ControllerReport, MoveTarget, NewTask,
    Observation, ObservedSummary, OrchestrationError, OwnerCommand, OwnerRef, RunnerState,
    SchedulingPolicy,
};
use narsor_engine::persistence::read_stats::measure;

use crate::task_history::{backend, launch_spec, task, timeline, Store, OWNER};

impl Store {
    /// Runs `id` with a timeline of `links` links, then archives it to the
    /// end: the owner's archive, then the controller's report that its
    /// resources are gone.
    pub(crate) fn archived(&self, id: &str, links: u64) {
        self.running(id);
        self.report(id, timeline(links));
        self.control
            .command(
                &task(id),
                CommandRequest::new(OwnerCommand::Archive, "archive-1"),
            )
            .unwrap();
        self.resources_deleted(id).unwrap();
    }

    fn resources_deleted(&self, id: &str) -> Result<(), OrchestrationError> {
        let generation = self.control.task(&task(id)).unwrap().generation;
        self.control
            .report(ControllerReport {
                task_id: task(id),
                lease: self.lease.token(),
                desired_generation: generation,
                observation: Observation::ResourcesDeleted,
                resource: None,
                summary: ObservedSummary {
                    workload_present: false,
                    storage_present: false,
                    runner_status: None,
                    detail: None,
                },
                observed_at: Utc::now(),
            })
            .map(drop)
    }

    /// Creates the queued task `id` on `backend`.
    fn queued_on(&self, id: &str, backend: &str) {
        self.queued_for(id, backend, OWNER);
    }

    /// Creates the queued task `id` of `owner` on `backend`.
    fn queued_for(&self, id: &str, backend: &str, owner: &str) {
        self.control
            .create_task(NewTask::new(
                task(id),
                OwnerRef::new(owner),
                BackendId::parse(backend).unwrap(),
                launch_spec(),
            ))
            .unwrap();
    }

    /// The owner's archive of `id`.
    fn archive(&self, id: &str) {
        self.control
            .command(
                &task(id),
                CommandRequest::new(OwnerCommand::Archive, "archive-1"),
            )
            .unwrap();
    }

    fn index_lines(&self) -> Vec<String> {
        fs::read_to_string(self.paths().orchestration_archive_index_file())
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn indexed_revisions(&self, id: &str) -> Vec<u64> {
        self.index_lines()
            .iter()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|row| row["task_id"] == id)
            .map(|row| row["revision"].as_u64().unwrap())
            .collect()
    }

    /// The archived task `id` as a crash before its move left it: still in
    /// the folder of active tasks, with its index line when `indexed`.
    fn unmoved(&self, id: &str, indexed: bool) {
        let paths = self.paths();
        fs::rename(
            paths.orchestration_archived_task_dir(id),
            paths.orchestration_task_dir(id),
        )
        .unwrap();
        if !indexed {
            let kept: Vec<_> = self
                .index_lines()
                .into_iter()
                .filter(|line| !line.contains(&format!("\"task_id\":\"{id}\"")))
                .collect();
            let text: String = kept.iter().map(|line| format!("{line}\n")).collect();
            fs::write(paths.orchestration_archive_index_file(), text).unwrap();
        }
    }

    fn active_folder_exists(&self, id: &str) -> bool {
        self.paths().orchestration_task_dir(id).exists()
    }

    fn in_archive_folder(&self, id: &str) -> bool {
        self.paths()
            .orchestration_archived_task_dir(id)
            .join("task.json")
            .exists()
    }
}

fn file_names(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn an_archived_task_moves_into_the_archive_without_its_history_and_shows_its_step_headers() {
    let store = Store::new();
    store.running("task-1");
    store.report("task-1", timeline(20));
    let before = store.stored_timeline("task-1").unwrap();

    store
        .control
        .command(
            &task("task-1"),
            CommandRequest::new(OwnerCommand::Archive, "archive-1"),
        )
        .unwrap();
    store.resources_deleted("task-1").unwrap();

    let dir = store.paths().orchestration_archived_task_dir("task-1");
    let record = store.control.task(&task("task-1")).unwrap();
    assert_eq!(record.runner_state, RunnerState::Archived);
    assert!(!store.active_folder_exists("task-1"));
    assert!(
        !file_names(&dir)
            .iter()
            .any(|name| name.starts_with("history-")),
        "{:?}",
        file_names(&dir)
    );
    assert_eq!(
        file_names(&dir.join("events")),
        [format!("{:08}.json", record.revision)]
    );
    assert_eq!(store.indexed_revisions("task-1"), [record.revision]);
    let served = store
        .service()
        .timeline(&OwnerRef::new(OWNER), "task-1")
        .unwrap();
    assert_eq!(served.timeline, Some(archived_timeline(&before)));
}

#[test]
fn the_next_start_finishes_a_move_a_crash_cut_short_with_one_index_line() {
    for indexed in [false, true] {
        let store = Store::new();
        store.archived("task-1", 3);
        let revision = store.control.task(&task("task-1")).unwrap().revision;
        store.unmoved("task-1", indexed);
        assert_eq!(
            store.control.task(&task("task-1")).unwrap().revision,
            revision,
            "readable before the start"
        );

        let recovery = store.control.recover().unwrap();

        assert_eq!(
            recovery.archived_moves,
            [task("task-1")],
            "indexed: {indexed}"
        );
        assert!(store.in_archive_folder("task-1"));
        assert!(!store.active_folder_exists("task-1"));
        assert_eq!(
            store.indexed_revisions("task-1"),
            [revision],
            "indexed: {indexed}"
        );
    }
}

#[test]
fn a_torn_last_index_line_is_cut_before_the_next_append() {
    let store = Store::new();
    store.archived("task-1", 3);
    let index = store.paths().orchestration_archive_index_file();
    let mut bytes = fs::read(&index).unwrap();
    bytes.extend_from_slice(b"{\"task_id\":\"tor");
    fs::write(&index, bytes).unwrap();

    store.archived("task-2", 3);

    assert_eq!(store.index_lines().len(), 2, "{:?}", store.index_lines());
    let rows = store.control.store().archive_index().unwrap();
    let ids: Vec<_> = rows.iter().map(|row| row.task_id.to_string()).collect();
    assert_eq!(ids, ["task-1", "task-2"]);
}

#[test]
fn a_later_write_to_an_archived_task_keeps_its_audit_trail_and_its_index_line() {
    let store = Store::new();
    store.archived("task-1", 3);
    let archived = store.control.task(&task("task-1")).unwrap();

    let repeated = store
        .control
        .command(
            &task("task-1"),
            CommandRequest::new(OwnerCommand::Archive, "archive-2"),
        )
        .unwrap()
        .task;
    store.resources_deleted("task-1").unwrap();
    let resume = store.control.command(
        &task("task-1"),
        CommandRequest::new(OwnerCommand::Resume, "resume-1"),
    );

    assert_eq!(repeated.revision, archived.revision + 1);
    assert!(repeated
        .commands
        .iter()
        .any(|receipt| receipt.idempotency_key == "archive-2"));
    assert!(
        matches!(resume, Err(OrchestrationError::IllegalCommand { .. })),
        "{resume:?}"
    );
    let latest = store.control.task(&task("task-1")).unwrap();
    assert_eq!(
        store.control.store().archive_index().unwrap()[0].revision,
        latest.revision
    );
    assert!(!store.active_folder_exists("task-1"));
}

#[test]
fn the_next_start_indexes_a_committed_write_to_an_archived_task_whose_line_a_crash_lost() {
    let store = Store::new();
    store.archived("task-1", 3);
    let lines = store.index_lines();
    store
        .control
        .command(
            &task("task-1"),
            CommandRequest::new(OwnerCommand::Archive, "archive-2"),
        )
        .unwrap();
    let revision = store.control.task(&task("task-1")).unwrap().revision;
    // The crash: the record is committed, the index line not written.
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    fs::write(store.paths().orchestration_archive_index_file(), text).unwrap();
    let pending = store.paths().orchestration_archive_pending_dir();
    fs::create_dir_all(&pending).unwrap();
    fs::write(pending.join("task-1"), b"").unwrap();

    store.control.recover().unwrap();

    assert_eq!(
        store.control.store().archive_index().unwrap()[0].revision,
        revision
    );
    assert!(file_names(&pending).is_empty());
}

#[test]
fn a_command_that_waits_while_its_task_moves_runs_on_the_moved_task() {
    let store = Store::new();
    store.archived("task-1", 3);
    store.unmoved("task-1", true);
    let lock = narsor_engine::persistence::lock::FileLock::acquire(
        store.paths().orchestration_task_lock_file("task-1"),
    )
    .unwrap();
    let control = narsor_engine::orchestration::ControlPlane::new(store.paths());
    let waiting = std::thread::spawn(move || {
        control.command(
            &task("task-1"),
            CommandRequest::new(OwnerCommand::Archive, "archive-2"),
        )
    });
    std::thread::sleep(std::time::Duration::from_millis(200));

    fs::create_dir_all(store.paths().orchestration_archived_tasks_dir()).unwrap();
    fs::rename(
        store.paths().orchestration_task_dir("task-1"),
        store.paths().orchestration_archived_task_dir("task-1"),
    )
    .unwrap();
    drop(lock);
    let outcome = waiting.join().unwrap().unwrap();

    assert!(outcome
        .task
        .commands
        .iter()
        .any(|receipt| receipt.idempotency_key == "archive-2"));
    assert!(!store.active_folder_exists("task-1"));
    let stored = store.control.task(&task("task-1")).unwrap();
    assert_eq!(stored.revision, outcome.task.revision);
}

#[test]
fn a_create_with_the_id_of_an_archived_task_conflicts_and_leaves_no_folder() {
    let store = Store::new();
    store.archived("task-1", 3);
    let mut other = NewTask::new(
        task("task-1"),
        OwnerRef::new(OWNER),
        backend(),
        launch_spec(),
    );
    other.owner = OwnerRef::new("someone-else");

    let created = store.control.create_task(other);

    assert!(
        matches!(created, Err(OrchestrationError::TaskConflict(_))),
        "{created:?}"
    );
    assert!(!store.active_folder_exists("task-1"));
}

/// What the reads of active tasks cost with `archived` archived tasks: the
/// owner list, an owner command and one scheduler pass, and the Historia.
fn reads_with(
    archived: usize,
) -> (
    Vec<narsor_engine::persistence::read_stats::IoStats>,
    usize,
    u64,
) {
    let store = Store::new();
    for index in 0..archived {
        store.archived(&format!("old-{index:02}"), 200);
    }
    store.running("busy");
    store.report("busy", timeline(200));
    let service = store.service();
    let owner = OwnerRef::new(OWNER);
    let policy = SchedulingPolicy {
        backend: BackendAvailability::Available,
        max_concurrent_tasks: Some(16),
    };
    let reads = vec![
        measure(|| service.list_tasks_where(&owner, Some(false)).unwrap()).1,
        measure(|| {
            service
                .command(
                    &owner,
                    "busy",
                    OwnerCommandRequest {
                        command: OwnerCommand::Pause,
                        idempotency_key: "pause-1".into(),
                        expected_generation: None,
                    },
                )
                .unwrap()
        })
        .1,
        measure(|| store.control.schedule(&backend(), &policy).unwrap()).1,
    ];
    let historia = service
        .list_tasks_where(&owner, Some(true))
        .unwrap()
        .tasks
        .len();
    let index = fs::metadata(store.paths().orchestration_archive_index_file())
        .map(|file| file.len())
        .unwrap_or(0);
    (reads, historia, index)
}

#[test]
fn the_reads_of_active_tasks_open_the_same_files_however_large_the_archive() {
    let (small, small_historia, small_index) = reads_with(5);
    let (large, large_historia, large_index) = reads_with(50);

    assert_eq!((small_historia, large_historia), (5, 50));
    for (read, (small, large)) in ["list", "command", "schedule"]
        .iter()
        .zip(small.iter().zip(&large))
    {
        assert_eq!(
            small.files_read, large.files_read,
            "{read}: {small:?} {large:?}"
        );
        // The owner list reads the archive index for the stream cursor: one
        // short line per archived task, nothing of its history.
        let index_growth = large_index - small_index;
        assert!(
            large.bytes_read <= small.bytes_read + index_growth + 256,
            "{read}: {small:?} {large:?}"
        );
    }
}

#[test]
fn an_archived_task_keeps_its_queue_number_its_key_and_its_place_in_the_stream() {
    let store = Store::new();
    let service = store.service();
    let owner = OwnerRef::new(OWNER);
    store.running("first");
    let before = service
        .list_tasks_where(&owner, Some(false))
        .unwrap()
        .cursor;
    let first = store.control.task(&task("first")).unwrap();
    store
        .control
        .command(
            &task("first"),
            CommandRequest::new(OwnerCommand::Archive, "archive-1"),
        )
        .unwrap();
    store.resources_deleted("first").unwrap();
    let archived = store.control.task(&task("first")).unwrap();
    let after = service
        .list_tasks_where(&owner, Some(false))
        .unwrap()
        .cursor;

    store.queued_on("second", "k8s");
    let second = store.control.task(&task("second")).unwrap();
    let mut from_before = StreamCursor::from_str(&before).unwrap();
    let caught_up_before = service.catch_up(&owner, None, &mut from_before).unwrap();
    let mut from_after = StreamCursor::from_str(&after).unwrap();
    let caught_up_after = service.catch_up(&owner, None, &mut from_after).unwrap();

    assert!(second.queue_sequence > first.queue_sequence);
    assert!(second.position_key > first.position_key);
    assert_eq!(
        StreamCursor::from_str(&after)
            .unwrap()
            .position(&task("first")),
        archived.revision,
        "the cursor counts the archived task"
    );
    let events_of_first =
        |events: &[narsor_engine::controller_protocol::ControlEventEnvelope]| {
            events
                .iter()
                .filter(|envelope| envelope.event.task_id == task("first"))
                .map(|envelope| envelope.event.sequence)
                .collect::<Vec<_>>()
        };
    assert_eq!(events_of_first(&caught_up_before), [archived.revision]);
    assert!(events_of_first(&caught_up_after).is_empty());
}

#[test]
fn the_owner_list_orders_backends_by_their_oldest_task_even_when_it_is_not_listed() {
    // The oldest task of `k8s` is not in the owner's list of active tasks.
    type Oldest = fn(&Store);
    let cases: [(&str, Oldest); 3] = [
        ("archived", |store| {
            store.queued_on("old-k8s", "k8s");
            store.archive("old-k8s");
        }),
        ("of another owner", |store| {
            store.queued_for("old-k8s", "k8s", "oidc:https://issuer|other");
        }),
        ("still archiving", |store| {
            store.running("old-k8s");
            store.archive("old-k8s");
        }),
    ];
    for (case, oldest) in cases {
        let store = Store::new();
        oldest(&store);
        store.queued_on("docker-1", "docker");
        store.queued_on("new-k8s", "k8s");

        let listed: Vec<_> = store
            .service()
            .list_tasks_where(&OwnerRef::new(OWNER), Some(false))
            .unwrap()
            .tasks
            .into_iter()
            .map(|summary| summary.task_id.to_string())
            .collect();

        assert_eq!(listed, ["new-k8s", "docker-1"], "oldest task {case}");
    }
}

#[test]
fn a_move_before_an_archived_task_is_refused() {
    let store = Store::new();
    store.queued_on("archived", "k8s");
    store.queued_on("queued", "k8s");
    store
        .control
        .command(
            &task("archived"),
            CommandRequest::new(OwnerCommand::Archive, "archive-1"),
        )
        .unwrap();

    let moved =
        store
            .control
            .move_task(&task("queued"), &MoveTarget::Before(task("archived")), None);

    assert!(
        matches!(moved, Err(OrchestrationError::InvalidMoveAnchor { .. })),
        "{moved:?}"
    );
}

#[test]
fn the_executions_view_lists_the_executions_of_archived_tasks() {
    let store = Store::new();
    store.archived("task-1", 3);

    let executions = store
        .service()
        .executions(&OwnerRef::new(OWNER))
        .unwrap()
        .executions;

    assert_eq!(executions.len(), 1);
    assert_eq!(executions[0].id, "exec-1");
}
