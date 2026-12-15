//! A store written by v0.45.0 — version 3 records with the timeline inside,
//! archived tasks among the active ones — is converted at the first start.

use std::fs;

use narsor_engine::controller_protocol::StreamCursor;
use narsor_engine::engine::Timeline;
use narsor_engine::orchestration::{archived_timeline, OwnerRef, TASK_RECORD_VERSION};
use serde_json::Value;

use crate::task_history::{task, timeline, Store, OWNER};

/// Rewrites task `id` the way v0.45.0 stored it: in the folder of active
/// tasks, a version 3 record with the last reported timeline in its runner
/// snapshot, no timeline files; for an archived task without its frozen run
/// when `frozen` is false. Returns the timeline it reported.
fn as_written_by_v0_45(store: &Store, id: &str, reported: Timeline, frozen: bool) {
    let paths = store.paths();
    let archived_dir = paths.orchestration_archived_task_dir(id);
    if archived_dir.exists() {
        fs::rename(&archived_dir, paths.orchestration_task_dir(id)).unwrap();
        let _ = fs::remove_dir_all(paths.orchestration_archive_headers_dir());
    }
    let dir = paths.orchestration_task_dir(id);
    for entry in fs::read_dir(&dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        if name == "steps.json" || name.starts_with("history-") {
            fs::remove_file(dir.join(name)).unwrap();
        }
    }
    let file = dir.join("task.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let object = record.as_object_mut().unwrap();
    object.insert("record_version".into(), 3.into());
    object.remove("history");
    if !frozen {
        object.remove("archived_run");
    }
    let runner = object["runner"].as_object_mut().unwrap();
    runner.remove("timeline_digest");
    runner["snapshot"]
        .as_object_mut()
        .unwrap()
        .insert("timeline".into(), serde_json::to_value(reported).unwrap());
    fs::write(&file, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
}

/// A v0.45.0 store: two running tasks and three archived ones, the last
/// archived before the frozen run was kept.
fn store_of_v0_45() -> Store {
    let store = Store::new();
    for (id, links) in [("active-1", 30), ("active-2", 40)] {
        store.running(id);
        store.report(id, timeline(links));
        as_written_by_v0_45(&store, id, timeline(links), true);
    }
    for (id, frozen) in [("old-1", true), ("old-2", true), ("old-3", false)] {
        store.archived(id, 20);
        as_written_by_v0_45(&store, id, timeline(20), frozen);
    }
    store
}

/// Whether two lists show the same rows; the time of the read aside.
fn same_rows(
    left: &[narsor_engine::controller_protocol::TaskSummary],
    right: &[narsor_engine::controller_protocol::TaskSummary],
) -> bool {
    let rows = |tasks: &[narsor_engine::controller_protocol::TaskSummary]| {
        tasks
            .iter()
            .map(|task| {
                let mut row = serde_json::to_value(task).unwrap();
                row.as_object_mut().unwrap().remove("as_of");
                row
            })
            .collect::<Vec<_>>()
    };
    rows(left) == rows(right)
}

fn history_files(dir: &std::path::Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("history-")
        })
        .count()
}

#[test]
fn the_first_start_converts_a_store_of_v0_45_and_every_view_shows_what_it_showed() {
    let store = store_of_v0_45();
    let owner = OwnerRef::new(OWNER);
    let service = store.service();
    let listed_before = service.list_tasks_where(&owner, None).unwrap();
    let historia_before = service.list_tasks_where(&owner, Some(true)).unwrap();

    let recovery = store.control.recover().unwrap();

    assert_eq!(recovery.converted_records.len(), 5);
    assert!(recovery.unconverted_records.is_empty());
    let listed = service.list_tasks_where(&owner, None).unwrap();
    assert!(same_rows(&listed.tasks, &listed_before.tasks));
    let cursor_of = |ids: &[&str]| {
        let mut cursor = StreamCursor::default();
        for id in ids {
            let task = task(id);
            cursor.advance(&task, store.control.task(&task).unwrap().revision);
        }
        cursor.to_string()
    };
    assert_eq!(listed.cursor, cursor_of(&["active-1", "active-2"]));
    let historia = service.list_tasks_where(&owner, Some(true)).unwrap();
    assert_eq!(historia.tasks.len(), 3);
    assert!(same_rows(&historia.tasks, &historia_before.tasks));
    for (id, links) in [("active-1", 30), ("active-2", 40)] {
        let record = store.control.task(&task(id)).unwrap();
        assert_eq!(record.record_version, TASK_RECORD_VERSION);
        assert_eq!(
            service.timeline(&owner, id).unwrap().timeline,
            Some(timeline(links)),
            "{id}"
        );
    }
    for id in ["old-1", "old-2", "old-3"] {
        let dir = store.paths().orchestration_archived_task_dir(id);
        assert!(dir.join("task.json").exists(), "{id} is in the archive");
        assert!(!store.paths().orchestration_task_dir(id).exists());
        assert_eq!(history_files(&dir), 0, "{id}");
        assert_eq!(
            service.timeline(&owner, id).unwrap().timeline,
            Some(archived_timeline(&timeline(20))),
            "{id}"
        );
    }
}

#[test]
fn a_conversion_a_crash_cut_short_is_done_again_at_the_next_start() {
    let store = Store::new();
    store.running("task-1");
    store.report("task-1", timeline(30));
    as_written_by_v0_45(&store, "task-1", timeline(30), true);
    // The crash: the timeline files were written, the record was not.
    let dir = store.paths().orchestration_task_dir("task-1");
    fs::write(dir.join("steps.json"), b"{\"positions\": [").unwrap();
    fs::write(dir.join("history-1.jsonl"), b"{\"links\":").unwrap();

    store.control.recover().unwrap();

    let record = store.control.task(&task("task-1")).unwrap();
    assert_eq!(record.record_version, TASK_RECORD_VERSION);
    assert_eq!(store.stored_timeline("task-1"), Some(timeline(30)));
}

#[test]
fn a_task_whose_conversion_fails_stays_readable_and_the_others_convert() {
    let store = Store::new();
    for id in ["broken", "fine"] {
        store.running(id);
        store.report(id, timeline(10));
        as_written_by_v0_45(&store, id, timeline(10), true);
    }
    // Nothing can be written where the history file of `broken` goes.
    fs::create_dir_all(
        store
            .paths()
            .orchestration_task_dir("broken")
            .join("history-1.jsonl")
            .join("blocked"),
    )
    .unwrap();

    let recovery = store.control.recover().unwrap();

    assert_eq!(recovery.unconverted_records, [task("broken")]);
    assert_eq!(recovery.converted_records, [task("fine")]);
    assert_eq!(
        store.control.task(&task("broken")).unwrap().record_version,
        3
    );
    assert_eq!(store.stored_timeline("broken"), Some(timeline(10)));
}

#[test]
fn an_empty_store_starts() {
    let store = Store::new();

    let recovery = store.control.recover().unwrap();

    assert!(recovery.archived_moves.is_empty());
    assert!(recovery.converted_records.is_empty());
}

#[test]
fn an_archived_record_this_build_cannot_read_moves_into_the_archive_as_it_is() {
    let store = Store::new();
    store.running("task-1");
    let unreadable =
        br#"{"record_version":2,"runner_state":"archived","launch_spec":{"version":3}}"#;
    let dir = store.paths().orchestration_task_dir("old");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("task.json"), unreadable).unwrap();

    let recovery = store.control.recover().unwrap();

    assert_eq!(recovery.archived_moves, [task("old")]);
    let moved = store
        .paths()
        .orchestration_archived_task_dir("old")
        .join("task.json");
    assert_eq!(fs::read(moved).unwrap(), unreadable);
    assert!(!dir.exists());
    let listed = store
        .service()
        .list_tasks_where(&OwnerRef::new(OWNER), None)
        .unwrap();
    assert_eq!(listed.tasks.len(), 1);
}
