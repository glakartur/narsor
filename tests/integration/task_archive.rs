//! An archived task leaves the folder of active tasks for the archive, with
//! a header in a month file: the reads of active tasks read nothing from the
//! archive, and the History reads the headers.

use std::fs;
use std::str::FromStr;

use chrono::{Duration, Utc};
use narsor_engine::controller_protocol::{
    CredentialStore, OwnerCommandRequest, ProtocolError, RunnerIdentity, RunnerRole, StreamCursor,
    SubmitOperatorCommandRequest,
};
use narsor_engine::orchestration::{
    archived_timeline, CommandRequest, ControllerReport, NewTask, Observation, ObservedSummary,
    OperatorCommand, OrchestrationError, OwnerCommand, OwnerRef, RunnerState, SchedulingPolicy,
};
use narsor_engine::persistence::paths::unique_temp_path_for;
use narsor_engine::persistence::read_stats::measure;

use crate::task_history::{launch_spec, task, timeline, Store, OWNER};

impl Store {
    /// Runs `id` with a timeline of `links` links, then archives it to the
    /// end: the owner's archive, then the controller's report that its
    /// resources are gone.
    pub(crate) fn archived(&self, id: &str, links: u64) {
        self.running(id);
        self.report(id, timeline(links));
        self.archive(id);
    }

    /// Archives the running task `id` to the end.
    fn archive(&self, id: &str) {
        self.control
            .command(
                &task(id),
                CommandRequest::new(OwnerCommand::Archive, "archive-1"),
            )
            .unwrap();
        self.resources_deleted(id).unwrap();
    }

    fn resources_deleted(&self, id: &str) -> Result<(), OrchestrationError> {
        self.report_observation(id, Observation::ResourcesDeleted)
    }

    /// The controller reports `observation` on `id`.
    fn observe(&self, id: &str, observation: Observation) {
        self.report_observation(id, observation).unwrap();
    }

    fn report_observation(
        &self,
        id: &str,
        observation: Observation,
    ) -> Result<(), OrchestrationError> {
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
                    workload_present: false,
                    storage_present: false,
                    runner_status: None,
                    detail: None,
                    cause: None,
                    remaining: Vec::new(),
                },
                observed_at: Utc::now(),
            })
            .map(drop)
    }

    /// The worker of the running task `id` gets a session and makes contact.
    fn contacted(&self, id: &str) -> (CredentialStore, RunnerIdentity) {
        let credentials = CredentialStore::new(self.control.clone());
        let runner = RunnerIdentity {
            role: RunnerRole::Worker,
            task_id: task(id),
            launch_generation: 1,
            incarnation: "pod-g1".to_string(),
        };
        credentials
            .issue_runner_session(
                runner.role,
                &runner.task_id,
                &runner.incarnation,
                runner.launch_generation,
                1,
                Duration::minutes(15),
            )
            .unwrap();
        credentials.touch_runner(&runner, None).unwrap().unwrap();
        (credentials, runner)
    }

    /// The controller that holds the lease is connected.
    fn controller_is_live(&self) {
        let now = Utc::now();
        let file = self
            .paths()
            .controller_record_file(&self.lease.controller_id);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let record = serde_json::json!({
            "record_version": 2,
            "controller_id": self.lease.controller_id,
            "enrolled_at": now,
            "last_heartbeat_at": now,
        });
        fs::write(file, record.to_string()).unwrap();
    }

    /// Changes the stored record of the archived task `id`.
    fn edit_record(&self, id: &str, edit: impl Fn(&mut serde_json::Value)) {
        let file = self
            .paths()
            .orchestration_archived_task_dir(id)
            .join("task.json");
        let mut record = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        edit(&mut record);
        fs::write(file, record.to_string()).unwrap();
    }

    /// The tasks the owner lists, as JSON without the time of the read.
    fn rows(&self, archived: Option<bool>) -> Vec<serde_json::Value> {
        self.service()
            .list_tasks_where(&OwnerRef::new(OWNER), archived)
            .unwrap()
            .tasks
            .iter()
            .map(|summary| {
                let mut row = serde_json::to_value(summary).unwrap();
                row.as_object_mut().unwrap().remove("as_of");
                row
            })
            .collect()
    }

    /// Creates the queued task `id` of `owner` and archives it.
    fn archived_unstarted(&self, id: &str, owner: &str) {
        self.control
            .create_task(NewTask::new(task(id), OwnerRef::new(owner), launch_spec()))
            .unwrap();
        self.control
            .command(
                &task(id),
                CommandRequest::new(OwnerCommand::Archive, "archive-1"),
            )
            .unwrap();
    }

    /// The archived task `id` as a crash before its move left it: still in
    /// the folder of active tasks.
    fn unmoved(&self, id: &str) {
        let paths = self.paths();
        fs::rename(
            paths.orchestration_archived_task_dir(id),
            paths.orchestration_task_dir(id),
        )
        .unwrap();
    }

    /// Writes the index files an older server kept in the archive.
    fn with_old_index_files(&self) -> [std::path::PathBuf; 2] {
        let files = [
            self.paths().orchestration_archive_index_file(),
            self.paths().orchestration_archive_index_lock_file(),
        ];
        fs::create_dir_all(self.paths().orchestration_archive_dir()).unwrap();
        for file in &files {
            fs::write(file, b"any text").unwrap();
        }
        files
    }

    /// The names of the month files of headers, sorted.
    fn header_files(&self) -> Vec<String> {
        let dir = self.paths().orchestration_archive_headers_dir();
        if dir.is_dir() {
            file_names(&dir)
        } else {
            Vec::new()
        }
    }

    /// The last header line of `id`.
    fn header(&self, id: &str) -> Option<serde_json::Value> {
        let dir = self.paths().orchestration_archive_headers_dir();
        self.header_files()
            .iter()
            .flat_map(|name| {
                let text = fs::read_to_string(dir.join(name)).unwrap();
                text.lines().map(str::to_string).collect::<Vec<_>>()
            })
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(&line).ok())
            .rfind(|header| header["task_id"] == id)
    }

    /// The revision in the last header line of `id`.
    fn header_revision(&self, id: &str) -> Option<u64> {
        self.header(id)?["revision"].as_u64()
    }

    /// Replaces the header line of each task with what `edit` makes of it:
    /// another line, or none.
    fn edit_headers(&self, edit: impl Fn(&str, serde_json::Value) -> Option<String>) {
        let dir = self.paths().orchestration_archive_headers_dir();
        for name in self.header_files() {
            let text: String = fs::read_to_string(dir.join(&name))
                .unwrap()
                .lines()
                .filter_map(|line| {
                    let header: serde_json::Value = serde_json::from_str(line).unwrap();
                    let id = header["task_id"].as_str().unwrap().to_string();
                    edit(&id, header).map(|line| format!("{line}\n"))
                })
                .collect();
            fs::write(dir.join(name), text).unwrap();
        }
    }

    fn revision(&self, id: &str) -> u64 {
        self.control.task(&task(id)).unwrap().revision
    }

    /// The archived tasks with a write marked as begun.
    fn pending_marks(&self) -> Vec<String> {
        let dir = self.paths().orchestration_archive_pending_dir();
        if dir.exists() {
            file_names(&dir)
        } else {
            Vec::new()
        }
    }

    fn mark_pending(&self, id: &str) {
        let dir = self.paths().orchestration_archive_pending_dir();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(id), b"").unwrap();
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

/// `header` as an earlier write of its task left it.
fn of_revision_1(mut header: serde_json::Value) -> String {
    header["revision"] = 1.into();
    header.to_string()
}

fn ids(rows: &[serde_json::Value]) -> Vec<&str> {
    rows.iter()
        .map(|row| row["task_id"].as_str().unwrap())
        .collect()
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
    assert_eq!(store.header_revision("task-1"), Some(record.revision));
    let served = store
        .service()
        .timeline(&OwnerRef::new(OWNER), "task-1")
        .unwrap();
    assert_eq!(served.timeline, Some(archived_timeline(&before)));
}

#[test]
fn the_next_start_finishes_a_move_a_crash_cut_short_and_writes_the_header_again() {
    let store = Store::new();
    store.archived("task-1", 3);
    let revision = store.revision("task-1");
    store.unmoved("task-1");
    // A write after the header and before the move left no mark.
    store.edit_headers(|_, header| Some(of_revision_1(header)));
    assert_eq!(
        store.revision("task-1"),
        revision,
        "readable before the start"
    );

    let recovery = store.control.recover().unwrap();

    assert_eq!(recovery.archived_moves, [task("task-1")]);
    assert!(store.in_archive_folder("task-1"));
    assert!(!store.active_folder_exists("task-1"));
    assert_eq!(store.header_revision("task-1"), Some(revision));
    assert!(store.pending_marks().is_empty());
}

#[test]
fn a_later_write_to_an_archived_task_keeps_its_audit_trail_and_gets_a_header_of_its_revision() {
    let store = Store::new();
    store.archived("task-1", 3);
    let archived = store.control.task(&task("task-1")).unwrap();
    assert_eq!(store.header_revision("task-1"), Some(archived.revision));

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
    assert_eq!(
        store.header_revision("task-1"),
        Some(store.revision("task-1"))
    );
    assert!(store.pending_marks().is_empty());
    assert!(!store.active_folder_exists("task-1"));
}

#[test]
fn the_next_start_writes_the_headers_that_are_missing_damaged_or_pending() {
    let store = Store::new();
    let ids = ["task-1", "task-2", "task-3", "task-4"];
    for id in ids {
        store.archived(id, 3);
    }
    store.edit_headers(|id, header| match id {
        "task-1" => None,
        "task-2" => Some("{damaged".to_string()),
        "task-3" => Some(of_revision_1(header)),
        _ => Some(header.to_string()),
    });
    store.mark_pending("task-3");

    let recovery = store.control.recover().unwrap();

    assert_eq!(
        recovery.written_headers,
        [task("task-1"), task("task-2"), task("task-3")]
    );
    for id in ids {
        assert_eq!(store.header_revision(id), Some(store.revision(id)), "{id}");
    }
    assert!(store.pending_marks().is_empty());
    assert!(store.control.recover().unwrap().written_headers.is_empty());
}

#[test]
fn a_header_that_cannot_be_written_does_not_stop_the_archive() {
    let store = Store::new();
    let headers = store.paths().orchestration_archive_headers_dir();
    fs::create_dir_all(headers.parent().unwrap()).unwrap();
    fs::write(&headers, b"in the way").unwrap();

    store.archived("task-1", 3);

    assert!(store.in_archive_folder("task-1"));
    assert_eq!(store.pending_marks(), ["task-1"]);
    assert!(store.control.recover().unwrap().written_headers.is_empty());
    assert_eq!(store.pending_marks(), ["task-1"], "kept for a later start");
    assert_eq!(ids(&store.rows(Some(true))), ["task-1"]);

    fs::remove_file(&headers).unwrap();
    store.control.recover().unwrap();

    assert_eq!(
        store.header_revision("task-1"),
        Some(store.revision("task-1"))
    );
    assert!(store.pending_marks().is_empty());
}

#[test]
fn a_runner_contact_after_the_archive_changes_neither_the_session_nor_what_the_header_says() {
    let store = Store::new();
    store.running("task-1");
    store.report("task-1", timeline(3));
    let (credentials, runner) = store.contacted("task-1");
    store.archive("task-1");
    let session = credentials.runner_session(&runner.task_id).unwrap();

    // The request was verified before the archive and gets the lock after it.
    let touched = credentials.touch_runner(&runner, None).unwrap();

    assert_eq!(touched, None);
    assert_eq!(
        credentials.runner_session(&runner.task_id).unwrap(),
        session
    );
    let contact = session.unwrap().last_contact_at;
    assert!(contact.is_some());
    assert_eq!(
        store.header("task-1").unwrap()["summary"]["runner"]["last_contact_at"],
        serde_json::to_value(contact).unwrap()
    );
}

#[test]
fn the_history_from_headers_equals_the_history_from_the_records() {
    let store = Store::new();
    store.controller_is_live();
    store.running("contacted");
    store.report("contacted", timeline(3));
    store.contacted("contacted");
    store.archive("contacted");
    let labels = (Some("NAR-7".to_string()), Some("A title".to_string()));
    store.running_with("labelled", launch_spec().with_labels(labels.0, labels.1));
    store.archive("labelled");
    store.archived_unstarted("never-ran", OWNER);
    store.archived_unstarted("foreign", "someone-else");
    store.running("active");
    store.edit_record("contacted", |record| {
        record["archive"]["requested_at"] = "2026-10-31T23:00:00Z".into();
    });
    store.edit_record("labelled", |record| {
        record["archive"]["requested_at"] = "2026-11-02T08:00:00Z".into();
    });
    // Without a tombstone the task counts as archived when it was created.
    store.edit_record("never-ran", |record| {
        record["archive"] = serde_json::Value::Null;
        record["created_at"] = "2026-11-01T08:00:00Z".into();
    });
    fs::remove_dir_all(store.paths().orchestration_archive_headers_dir()).unwrap();
    let from_records = [Some(true), None].map(|archived| store.rows(archived));

    let recovery = store.control.recover().unwrap();

    assert_eq!(recovery.written_headers.len(), 4);
    assert_eq!(store.header_files().len(), 3, "{:?}", store.header_files());
    assert_eq!(
        [Some(true), None].map(|archived| store.rows(archived)),
        from_records
    );
    assert_eq!(
        ids(&from_records[0]),
        ["labelled", "never-ran", "contacted"]
    );
    assert_eq!(
        ids(&from_records[1]),
        ["contacted", "labelled", "never-ran", "active"]
    );
    // The shapes the comparison is about.
    let [labelled, never_ran, contacted] = from_records[0].as_slice() else {
        unreachable!("three archived tasks");
    };
    assert_eq!(labelled["title"], "A title");
    assert_eq!(labelled["observation"]["freshness"], "live");
    assert!(never_ran["runner"].is_null());
    assert!(contacted["runner"]["last_contact_at"].is_string());
}

#[test]
fn a_task_without_a_usable_header_is_listed_from_its_record_and_one_without_a_folder_is_not() {
    let store = Store::new();
    for id in ["task-1", "task-2", "task-3"] {
        let title = Some(format!("title of {id}"));
        store.running_with(id, launch_spec().with_labels(None, title));
        store.archive(id);
    }
    store.edit_headers(|id, mut header| match id {
        "task-1" => None,
        "task-2" => {
            header["summary"]["title"] = "an old title".into();
            Some(header.to_string())
        }
        _ => Some(header.to_string()),
    });
    store.mark_pending("task-2");
    fs::remove_dir_all(store.paths().orchestration_archived_task_dir("task-3")).unwrap();

    let rows = store.rows(Some(true));

    assert_eq!(ids(&rows), ["task-2", "task-1"]);
    assert_eq!(rows[0]["title"], "title of task-2");
}

#[test]
fn the_first_start_replaces_the_archive_index_with_headers() {
    let store = Store::new();
    store.archived("task-1", 3);
    store.archived("task-2", 3);
    // This build reads no launch spec of version 1.
    store.archived("unreadable", 3);
    store.edit_record("unreadable", |record| record["launch_spec"] = 1.into());
    fs::remove_dir_all(store.paths().orchestration_archive_headers_dir()).unwrap();
    let index = store.with_old_index_files();

    store.control.recover().unwrap();

    assert!(index.iter().all(|file| !file.exists()));
    for id in ["task-1", "task-2"] {
        assert_eq!(store.header_revision(id), Some(store.revision(id)), "{id}");
    }
    assert_eq!(ids(&store.rows(Some(true))), ["task-2", "task-1"]);
}

#[test]
fn the_archive_index_stays_until_every_header_is_written() {
    let store = Store::new();
    store.archived("blocked", 3);
    store.archived("fine", 3);
    fs::remove_dir_all(store.paths().orchestration_archive_headers_dir()).unwrap();
    let index = store.with_old_index_files();
    let lock = store
        .paths()
        .orchestration_archived_task_dir("blocked")
        .join("task.lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();

    let recovery = store.control.recover().unwrap();

    assert_eq!(recovery.written_headers, [task("fine")]);
    assert!(index.iter().all(|file| file.exists()));

    fs::remove_dir(&lock).unwrap();
    store.control.recover().unwrap();

    assert!(store.header("blocked").is_some());
    assert!(index.iter().all(|file| !file.exists()));
}

#[test]
fn a_start_that_finds_an_index_writes_the_headers_an_older_server_made_stale() {
    let store = Store::new();
    store.archived("changed", 3);
    store.archived("unchanged", 3);
    let written_by_the_older_server = |title: &str| {
        store.edit_record("changed", |record| {
            let revision = record["revision"].as_u64().unwrap() + 1;
            record["revision"] = revision.into();
            record["last_event"]["sequence"] = revision.into();
            record["launch_spec"]["title"] = title.into();
        });
    };
    let title = || {
        let rows = store.rows(Some(true));
        let row = rows.iter().find(|row| row["task_id"] == "changed");
        row.unwrap()["title"].clone()
    };
    written_by_the_older_server("new title");
    let index = store.with_old_index_files();

    let recovery = store.control.recover().unwrap();

    assert_eq!(recovery.written_headers, [task("changed")]);
    assert_eq!(title(), "new title");
    assert_eq!(
        store.header_revision("changed"),
        Some(store.revision("changed"))
    );
    assert!(store.pending_marks().is_empty());
    assert!(index.iter().all(|file| !file.exists()));

    // Without an index no older server wrote: the records are not compared.
    written_by_the_older_server("not looked for");
    assert!(store.control.recover().unwrap().written_headers.is_empty());

    // A stale header that cannot be written again is not listed either.
    store.with_old_index_files();
    let session = store
        .paths()
        .orchestration_archived_task_dir("changed")
        .join("runner-session.json");
    fs::write(&session, b"{").unwrap();
    store.control.recover().unwrap();
    assert_eq!(ids(&store.rows(Some(true))), ["unchanged"]);
    fs::remove_file(&session).unwrap();
    assert_eq!(title(), "not looked for");
}

#[test]
fn a_start_removes_leftover_temp_files_of_the_archive_and_keeps_the_mark_of_a_task_named_like_one()
{
    let store = Store::new();
    store.archived("task-1", 3);
    store.archived("named.tmp", 3);
    store.edit_headers(|id, header| match id {
        "named.tmp" => Some(of_revision_1(header)),
        _ => Some(header.to_string()),
    });
    store.mark_pending("named.tmp");
    let leftovers = [
        unique_temp_path_for(
            &store
                .paths()
                .orchestration_archive_pending_dir()
                .join("task-1"),
        ),
        unique_temp_path_for(
            &store
                .paths()
                .orchestration_archive_headers_dir()
                .join("2026-12.jsonl"),
        ),
    ];
    for file in &leftovers {
        fs::write(file, b"").unwrap();
    }

    let recovery = store.control.recover().unwrap();

    assert!(leftovers.iter().all(|file| !file.exists()));
    assert_eq!(recovery.removed_temp_files.len(), leftovers.len());
    assert_eq!(recovery.written_headers, [task("named.tmp")]);
}

/// Guards `ARCHIVE_HEADER_VERSION`: the fixtures are a synthetic task record
/// and the header line the code of that version made from it.
#[test]
fn the_stored_header_of_a_record_changes_only_with_its_format_version() {
    let store = Store::new();
    let file = store
        .paths()
        .orchestration_archived_task_dir("task-archived")
        .join("task.json");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        file,
        include_str!("../fixtures/persisted/archived_task_record.json"),
    )
    .unwrap();
    let stored: serde_json::Value = serde_json::from_str(include_str!(
        "../fixtures/persisted/archived_task_header.jsonl"
    ))
    .unwrap();

    store.control.recover().unwrap();

    let built = store.header("task-archived").expect("a header");
    assert!(
        built["summary"] == stored["summary"] && built["version"] == stored["version"],
        "the stored summary of an archived task changed: raise ARCHIVE_HEADER_VERSION \
         (crates/narsor-engine/src/orchestration/archive_headers.rs), unless you did, and \
         replace tests/fixtures/persisted/archived_task_header.jsonl with this line:\n{built}"
    );
}

#[test]
fn a_broken_archived_record_is_left_out_and_every_owner_still_lists_the_others() {
    let store = Store::new();
    store.archived_unstarted("mine", OWNER);
    store.archived_unstarted("theirs", "someone-else");
    let dir = |id: &str| store.paths().orchestration_archived_task_dir(id);
    let record = |id: &str| dir(id).join("task.json");
    let broken = ["cut", "from-the-future", "io-error"];
    for id in broken {
        store.archived_unstarted(id, OWNER);
    }
    let whole = broken.map(|id| fs::read(record(id)).unwrap());
    fs::write(record("cut"), b"{\"runner_state\":").unwrap();
    store.edit_record("from-the-future", |record| {
        record["record_version"] = 999.into();
    });
    fs::remove_file(record("io-error")).unwrap();
    fs::create_dir(record("io-error")).unwrap();
    store.archived_unstarted("bad-session", OWNER);
    fs::remove_dir_all(store.paths().orchestration_archive_headers_dir()).unwrap();
    fs::write(dir("bad-session").join("runner-session.json"), b"{").unwrap();
    let service = store.service();
    let listed = |owner: &str| {
        let owner = OwnerRef::new(owner);
        service.executions(&owner).unwrap();
        let tasks = service.list_tasks_where(&owner, Some(true)).unwrap().tasks;
        let mut ids: Vec<_> = tasks.iter().map(|task| task.task_id.to_string()).collect();
        ids.sort();
        ids
    };

    assert_eq!(listed(OWNER), ["mine"]);
    assert_eq!(listed("someone-else"), ["theirs"]);

    // Only the I/O error may pass: the other two are not opened again.
    fs::remove_dir(record("io-error")).unwrap();
    for (id, bytes) in broken.iter().zip(whole) {
        fs::write(record(id), bytes).unwrap();
    }
    assert_eq!(listed(OWNER), ["io-error", "mine"]);
}

#[test]
fn the_history_opens_no_task_record_however_large_the_archive() {
    let [small, large] = [5, 50].map(|archived| {
        let store = Store::new();
        for index in 0..archived {
            store.archived(&format!("old-{index:02}"), 3);
        }
        let service = store.service();
        let owner = OwnerRef::new(OWNER);
        let (listed, read) = measure(|| service.list_tasks_where(&owner, Some(true)).unwrap());
        assert_eq!(listed.tasks.len(), archived);
        read
    });

    assert_eq!(small.files_read, large.files_read, "{small:?} {large:?}");
}

#[test]
fn a_command_that_waits_while_its_task_moves_runs_on_the_moved_task() {
    let store = Store::new();
    store.archived("task-1", 3);
    store.unmoved("task-1");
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
    let mut other = NewTask::new(task("task-1"), OwnerRef::new(OWNER), launch_spec());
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
fn reads_with(archived: usize) -> (Vec<narsor_engine::persistence::read_stats::IoStats>, usize) {
    let store = Store::new();
    for index in 0..archived {
        store.archived(&format!("old-{index:02}"), 200);
    }
    store.running("busy");
    store.report("busy", timeline(200));
    let service = store.service();
    let owner = OwnerRef::new(OWNER);
    let policy = SchedulingPolicy {
        max_concurrent_tasks: Some(16),
        ..SchedulingPolicy::default()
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
                        force: false,
                    },
                )
                .unwrap()
        })
        .1,
        measure(|| store.control.schedule(&policy).unwrap()).1,
    ];
    let historia = service
        .list_tasks_where(&owner, Some(true))
        .unwrap()
        .tasks
        .len();
    (reads, historia)
}

#[test]
fn the_reads_of_active_tasks_open_the_same_files_however_large_the_archive() {
    let (small, small_historia) = reads_with(5);
    let (large, large_historia) = reads_with(50);

    assert_eq!((small_historia, large_historia), (5, 50));
    for (read, (small, large)) in ["list", "command", "schedule"]
        .iter()
        .zip(small.iter().zip(&large))
    {
        assert_eq!(
            small.files_read, large.files_read,
            "{read}: {small:?} {large:?}"
        );
        assert!(
            large.bytes_read <= small.bytes_read + 256,
            "{read}: {small:?} {large:?}"
        );
    }
}

#[test]
fn the_stream_of_all_tasks_forgets_an_archived_task_and_the_stream_of_one_still_shows_it() {
    let store = Store::new();
    let service = store.service();
    let owner = OwnerRef::new(OWNER);
    let listed_cursor = || {
        let listed = service.list_tasks_where(&owner, None).unwrap();
        StreamCursor::from_str(&listed.cursor).unwrap()
    };
    store.running("first");
    let before = listed_cursor();
    store.archive("first");
    let archived = store.revision("first");
    let caught_up = |only: Option<&str>, mut cursor: StreamCursor| -> Vec<u64> {
        let only = only.map(task);
        service
            .catch_up(&owner, only.as_ref(), &mut cursor)
            .unwrap()
            .iter()
            .map(|envelope| envelope.event.sequence)
            .collect()
    };

    assert!(before.position(&task("first")) > 0);
    assert_eq!(listed_cursor().position(&task("first")), 0);
    assert!(caught_up(None, before.clone()).is_empty());
    assert!(caught_up(None, StreamCursor::default()).is_empty());
    assert_eq!(caught_up(Some("first"), before), [archived]);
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

/// The launch spec of a task created before the legacy workflow form was
/// removed: the stored-only version, its snapshot in the legacy shape. Its
/// review step is a decision block without an action, which this build's
/// validation rejects, so only the reads that do not validate can use it.
fn stored_only_launch_spec() -> narsor_engine::domain::TaskLaunchSpec {
    let mut spec = launch_spec();
    spec.version = narsor_protocol::launch::STORED_ONLY_LAUNCH_SPEC_VERSION;
    spec.definition = Some(serde_json::json!({
        "id": "implement-feature",
        "name": "implement-feature",
        "version": 3,
        "description": null,
        "inputs": [],
        "globals": { "timeout_secs": null, "retry_policy": null },
        "source_schema": "v1",
        "states": {
            "review": {
                "id": "review",
                "description": null,
                "action": null,
                "choices": [{ "label": "approve", "requires_human_approval": false }],
                "transitions": { "approve": "done" },
                "decision": { "type": "human", "message": "Approve?" },
                "timeout_secs": null,
                "retry_policy": null,
                "terminal": false,
                "terminal_status": null,
                "allow_manual_override": true
            },
            "done": {
                "id": "done",
                "description": "finished",
                "action": null,
                "choices": [],
                "transitions": {},
                "decision": null,
                "timeout_secs": null,
                "retry_policy": null,
                "terminal": true,
                "terminal_status": "completed",
                "allow_manual_override": false
            }
        },
        "initial_state": "review"
    }));
    spec.digest = spec.compute_digest();
    assert!(spec.definition().is_err(), "this build does not run it");
    spec
}

/// Covers R13: a task of the stored-only launch spec version is listed and
/// its history reads; stopped, its view offers no step and no exit, and a
/// step choice, a forced transition or a resume is refused with why;
/// finished before the update and archived after it, it keeps its terminal
/// outcome and its step headers.
#[test]
fn a_finished_task_of_the_stored_only_spec_version_reads_refuses_to_run_and_archives() {
    let store = Store::new();
    store.running_with("task-1", stored_only_launch_spec());
    let finished = |sequence: u64, safe_point: bool| {
        let mut snapshot: narsor_engine::orchestration::RunnerSnapshot =
            serde_json::from_value(serde_json::json!({
                "snapshot_sequence": sequence,
                "execution_status": "completed",
                "event_cursor": 3,
                "observed_at": Utc::now(),
            }))
            .unwrap();
        snapshot.execution_cursor.execution_id = Some("exec-1".to_string());
        snapshot.execution_cursor.current_state = Some("done".to_string());
        snapshot.timeline = Some(timeline(3));
        snapshot.safe_point = safe_point;
        store
            .control
            .record_runner_snapshot(&task("task-1"), "pod-g1", 1, snapshot)
            .unwrap();
    };
    finished(1, false);
    let before = store.stored_timeline("task-1").unwrap();
    let owner = OwnerRef::new(OWNER);

    assert_eq!(ids(&store.rows(Some(false))), ["task-1"]);
    let served = store.service().timeline(&owner, "task-1").unwrap();
    assert_eq!(served.timeline, Some(before.clone()));

    store
        .control
        .command(
            &task("task-1"),
            CommandRequest::new(OwnerCommand::Pause, "pause-1"),
        )
        .unwrap();
    finished(2, true);
    store.observe("task-1", Observation::PausedAtSafePoint);
    let view = serde_json::to_value(store.service().task(&owner, "task-1").unwrap()).unwrap();
    assert!(view["steps"].is_null(), "{view}");
    assert!(view["manual_transitions"].is_null(), "{view}");
    let archive_message = narsor_protocol::launch::unrunnable_launch_spec_version(u64::from(
        narsor_protocol::launch::STORED_ONLY_LAUNCH_SPEC_VERSION,
    ))
    .unwrap();
    let refusal = |result: Result<(), ProtocolError>| match result {
        Err(ProtocolError::BadRequest { code, message }) => (code, message),
        other => panic!("expected a bad request, got {other:?}"),
    };
    for (key, command) in [
        (
            "select",
            OperatorCommand::SelectStep {
                target: "review".to_string(),
                note: None,
            },
        ),
        (
            "jump",
            OperatorCommand::Transition {
                target: "review".to_string(),
                forced: true,
                reason: Some("redo the review".to_string()),
            },
        ),
    ] {
        let sent = store.service().submit_operator_command(
            &owner,
            "task-1",
            SubmitOperatorCommandRequest {
                command,
                idempotency_key: key.to_string(),
                expected_generation: None,
            },
        );
        assert_eq!(
            refusal(sent.map(|_| ())),
            ("task_unrunnable", archive_message.clone()),
            "{key}"
        );
    }
    let resumed = store.service().command(
        &owner,
        "task-1",
        OwnerCommandRequest {
            command: OwnerCommand::Resume,
            idempotency_key: "resume-1".to_string(),
            expected_generation: None,
            force: false,
        },
    );
    assert_eq!(
        refusal(resumed.map(|_| ())),
        ("task_unrunnable", archive_message)
    );

    store.archive("task-1");

    let record = store.control.task(&task("task-1")).unwrap();
    assert_eq!(record.runner_state, RunnerState::Archived);
    assert_eq!(
        serde_json::to_value(record.outcome).unwrap(),
        serde_json::json!({ "kind": "terminal", "state": "done", "status": "completed" })
    );
    let served = store.service().timeline(&owner, "task-1").unwrap();
    assert_eq!(served.timeline, Some(archived_timeline(&before)));
}

/// A controller refuses to run a task of the stored-only launch spec
/// version and reports its workload lost: the resume policy gives up at
/// once, and the task waits for its owner with the reason to archive it.
#[test]
fn a_lost_task_of_the_stored_only_spec_version_is_not_resumed_and_shows_why() {
    let store = Store::new();
    store.running_with("task-1", stored_only_launch_spec());

    store.observe("task-1", Observation::WorkloadLost { state_known: true });
    let pass = store.service().auto_resume_pass();

    assert!(pass.resumed.is_empty(), "{pass:?}");
    assert_eq!(pass.exhausted, [task("task-1")]);
    let record = store.control.task(&task("task-1")).unwrap();
    assert_eq!(record.runner_state, RunnerState::Interrupted);
    let reason = record.resume.exhausted.expect("given up").reason;
    let archive_message = narsor_protocol::launch::unrunnable_launch_spec_version(u64::from(
        narsor_protocol::launch::STORED_ONLY_LAUNCH_SPEC_VERSION,
    ))
    .unwrap();
    assert!(reason.ends_with(&archive_message), "{reason}");
}
