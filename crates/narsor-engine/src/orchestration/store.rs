//! Durable files of the control plane: task records, their event logs and
//! the controller lease.
//!
//! ```text
//! {state}/orchestration/tasks/create.lock
//! {state}/orchestration/tasks/{task}/task.json         TaskRecord (atomic replace)
//! {state}/orchestration/tasks/{task}/steps.json        step headers of the timeline
//! {state}/orchestration/tasks/{task}/history-{n}.jsonl event links and step ids (append)
//! {state}/orchestration/tasks/{task}/task.lock         per-task mutation lock
//! {state}/orchestration/tasks/{task}/events/{seq}.json TaskEvent (exclusive create)
//! {state}/orchestration/archive/tasks/{task}/          an archived task's folder, moved
//! {state}/orchestration/archive/headers/{month}.jsonl  headers of archived tasks (append)
//! {state}/orchestration/archive/headers.lock           serializes the header appends
//! {state}/orchestration/archive/pending/{task}         the header may not be current
//! {state}/orchestration/lease.json                    BackendLease, the server's one
//! {state}/orchestration/lease.lock
//! {state}/orchestration/schedule.lock                 admission lock (U10)
//! {state}/orchestration/tasks/{task}/runner-session.json   runner credential (U2)
//! {state}/orchestration/controllers/{id}/controller.json  controller identity (U2)
//! {state}/orchestration/enrollments/{id}.json             one-time enrollment (U2)
//! ```
//!
//! The last three belong to `crate::controller_protocol`, which uses this
//! store's locks and atomic writes but owns their shapes.
//!
//! An older server kept a lease and a schedule lock per backend in
//! `orchestration/backends/{backend}/`, and an owner's default backend in
//! `orchestration/default-backend.json`. Both are ignored: the server has one
//! queue and one lease, and the next controller start takes that lease. An
//! older server also kept a list of the archived tasks in
//! `orchestration/archive/index.jsonl`, with `index.lock` beside it. A start
//! deletes both once every archived task it can read has a header.
//!
//! # Queue order and record versions
//!
//! A task's `position_key` orders it among the server's tasks, lowest
//! first, and is only ever written under the `schedule.lock`.
//! An older record is migrated on first read, under that same lock.
//! [`OrchestrationStore::lock_task`] and
//! [`OrchestrationStore::lock_schedule`] migrate *before* they lock, so code
//! that holds either lock never meets an older record and the migration
//! never waits on a lock its own caller holds. (An older record that
//! appears after the queue was declared migrated is refused with
//! [`OrchestrationError::LegacyRecordAppeared`] rather than migrated under a
//! lock the caller may hold.)
//!
//! # Commit protocol
//!
//! The record is the commit point. A mutation replaces `task.json`
//! atomically (temp + fsync + rename) with the new revision *and* that
//! revision's event embedded as `last_event`, then appends the same event to
//! the log with an exclusive create. A crash between the two leaves a record
//! one event ahead of its log, which [`OrchestrationStore::publish_last_event`]
//! repairs from the record itself — before the next mutation of that task and
//! during [`super::ControlPlane::recover`]. A crash before the rename leaves
//! the previous record complete plus an orphaned `.tmp` file, so a torn
//! record is never half-applied. Readers of the log see the missing event
//! too, synthesized from the record, so an SSE replay never skips it.
//!
//! # The timeline
//!
//! The record holds no timeline of its runner's last snapshot: it names the
//! files that do, and the record stays the commit point
//! (`super::history`). A record of a version before 4 still holds it, and
//! is converted when it is next written, under the task's lock.
//!
//! # Archived tasks
//!
//! A task that reaches `Archived` moves into the archive folder, after its
//! header (`super::archive_headers`), in one rename at the end of the
//! mutation. The folders in `archive/tasks/` say which archived tasks exist;
//! a header only saves the read of a task's record.
//! [`OrchestrationStore::list_tasks`], and so every scan, reads only the
//! folder of active tasks, and no read of active tasks needs anything of the
//! archive. A task is looked up in the folder of active tasks first, then in
//! the archive. A crash before the move leaves the task readable where it is,
//! and the next start completes the move. A later write to an archived task
//! appends a new header. A mark in `archive/pending/` says that the header of
//! the committed record may be missing: it is set before such a write is
//! committed, and when a header cannot be written. It goes only once that
//! header is written, at the latest at a next start
//! ([`super::ControlPlane::recover`]).
//!
//! A read of the whole archive leaves out a record it cannot load and that
//! has no usable header, so that one damaged task does not hide the others.
//!
//! The log of a task that reached `Archived` keeps only its last event, the
//! one of the record's own revision ([`OrchestrationStore::prune_archived_log`]).
//! The older files are deleted when the task becomes archived and, for tasks
//! archived earlier, at the next startup. The last event stays so that the
//! repair above still finds the log complete. The log of such a task starts
//! at a sequence above 1; a log of any other task must still start at 1.
//! [`OrchestrationStore::events_since`] takes no lock and the cut can run
//! while it reads, so for an archived task it does not read the log: it
//! returns the last event from the record. If the cut happens after the
//! record was read, the missing event file makes it read the record again and
//! give the same answer.

use super::archive_headers::{self, ArchiveHeader};
use super::error::{OrchestrationError, Result};
use super::history::{self, PreparedTimeline};
use super::model::{
    archived_timeline, ArchivedRun, BackendLease, TaskEvent, TaskRecord, BACKEND_LEASE_VERSION,
    QUEUE_KEY_VERSION, TASK_RECORD_VERSION,
};
use super::position::{key_after, key_at};
use crate::domain::TaskId;
use crate::engine::Timeline;
use crate::persistence::atomic::{
    cleanup_orphaned_temp_files, read_json, subdirectories, write_json_atomic,
    write_json_atomic_exclusive,
};
use crate::persistence::lock::{FileLock, FileLockError};
use crate::persistence::paths::{
    event_file_name, is_temp_file, parse_event_file_name, ServerStatePaths, EVENTS_DIR,
    TASK_LOCK_FILE, TASK_RECORD_FILE,
};
use crate::persistence::PersistenceError;
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// The control plane's file store. Holds no state of its own beyond paths, so
/// any number of handles — in any number of threads — are safe: every
/// read-modify-write runs under an advisory lock.
#[derive(Debug, Clone)]
pub struct OrchestrationStore {
    paths: ServerStatePaths,
    /// Whether this process has seen every record at the current version,
    /// so that [`Self::lock_schedule`] does not scan them again. Only a build
    /// that predates version 3 writes older records, so the queue does not
    /// become legacy again while handles to it are alive.
    migrated: Arc<AtomicBool>,
    /// Archived tasks this build cannot read: this process warned about each
    /// once, and the reads of the archive do not open them again.
    skipped_archives: Arc<Mutex<HashSet<TaskId>>>,
}

/// One archived task as a list reads it.
pub(crate) enum ArchivedEntry {
    /// Its current header: the task's folder was not opened.
    Header(Box<ArchiveHeader>),
    /// Its record, for a task without a usable header.
    Record(Box<TaskRecord>),
}

impl OrchestrationStore {
    /// A store below the state root of `paths`.
    pub fn new(paths: ServerStatePaths) -> Self {
        Self {
            paths,
            migrated: Arc::default(),
            skipped_archives: Arc::default(),
        }
    }

    /// The path layout.
    pub fn paths(&self) -> &ServerStatePaths {
        &self.paths
    }

    /// True when a record for `task_id` exists, active or archived. A file
    /// that cannot be checked is an error, not a missing record.
    ///
    /// The folder of active tasks is checked first: a task only ever moves
    /// from there into the archive, so a task that moves between the two
    /// checks is still found.
    pub fn task_exists(&self, task_id: &TaskId) -> Result<bool> {
        let active = self.paths.orchestration_task_dir(task_id.as_str());
        let archived = self.paths.orchestration_archived_task_dir(task_id.as_str());
        for path in [active, archived].map(|dir| dir.join(TASK_RECORD_FILE)) {
            if path
                .try_exists()
                .map_err(|source| PersistenceError::io(&path, source))?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The folder of `task_id`: in the folder of active tasks, else in the
    /// archive, else (no such task) where a new task would be.
    ///
    /// A task only ever moves from the first to the second, and the move is
    /// one rename, so looking in this order finds a task that moves
    /// meanwhile at least once.
    pub fn task_dir(&self, task_id: &TaskId) -> PathBuf {
        let active = self.paths.orchestration_task_dir(task_id.as_str());
        if active.join(TASK_RECORD_FILE).exists() {
            return active;
        }
        let archived = self.paths.orchestration_archived_task_dir(task_id.as_str());
        if archived.join(TASK_RECORD_FILE).exists() {
            archived
        } else {
            active
        }
    }

    /// Whether `dir` is the folder of an archived task.
    fn in_archive(&self, dir: &Path) -> bool {
        dir.starts_with(self.paths.orchestration_archived_tasks_dir())
    }

    /// Loads a task record, migrating it first when it is an older one.
    pub fn load_task(&self, task_id: &TaskId) -> Result<TaskRecord> {
        let record = self.load_task_unmigrated(task_id)?;
        if record.record_version >= QUEUE_KEY_VERSION {
            return Ok(record);
        }
        // A queue this process already declared migrated is one whose
        // schedule lock the caller may hold, and migrating waits for that
        // lock. An older record that turned up since (a restored backup,
        // a copy from another host) is therefore refused instead — and the
        // declaration forgotten, so that the next `lock_schedule` migrates it
        // before locking.
        if self.migrated.swap(false, Ordering::SeqCst) {
            return Err(OrchestrationError::LegacyRecordAppeared {
                task_id: task_id.clone(),
            });
        }
        self.migrate_queue()?;
        self.load_task_unmigrated(task_id)
    }

    /// Loads a record as stored, refusing only a version this build does
    /// not know.
    fn load_task_unmigrated(&self, task_id: &TaskId) -> Result<TaskRecord> {
        let mut path = self.task_dir(task_id).join(TASK_RECORD_FILE);
        let exists = |path: &Path| {
            path.try_exists()
                .map_err(|source| PersistenceError::io(path, source))
        };
        if !exists(&path)? {
            // The task moved into the archive since its folder was found.
            path = self.task_dir(task_id).join(TASK_RECORD_FILE);
            if !exists(&path)? {
                return Err(OrchestrationError::TaskNotFound(task_id.clone()));
            }
        }
        let record: TaskRecord = match read_json(&path) {
            // The task moved into the archive since its folder was found.
            Err(PersistenceError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                path = self.task_dir(task_id).join(TASK_RECORD_FILE);
                read_json(&path)?
            }
            read => read?,
        };
        if record.record_version > TASK_RECORD_VERSION {
            return Err(OrchestrationError::UnsupportedRecordVersion {
                what: path.display().to_string(),
                version: record.record_version,
            });
        }
        Ok(record)
    }

    /// Writes a new record only if none exists. `Ok(false)` leaves the
    /// existing one untouched.
    pub(crate) fn create_task(&self, record: &TaskRecord) -> Result<bool> {
        let path = self.paths.orchestration_task_file(record.task_id.as_str());
        Ok(write_json_atomic_exclusive(&path, record)?)
    }

    /// Atomically replaces a record, with the timeline `timeline` says.
    /// Call only under the task's lock.
    ///
    /// The record is saved at the current version: a timeline an older
    /// record still holds in its snapshot moves into the files of
    /// [`history`] first. An archival task keeps no timeline files: what it
    /// shows is frozen in the record ([`TaskRecord::archived_run`]). The
    /// files the record no longer names are deleted after it is committed.
    pub(crate) fn save_task(
        &self,
        record: &mut TaskRecord,
        timeline: TimelineWrite<'_>,
    ) -> Result<()> {
        let dir = self.task_dir(&record.task_id);
        let path = dir.join(TASK_RECORD_FILE);
        let previous: TaskRecord = read_json(&path)?;
        record.state_since = if previous.task_state() != record.task_state()
            || (record.runner_state == super::model::RunnerState::Provisioning
                && previous.runner_state != super::model::RunnerState::Provisioning)
        {
            Some(record.last_event.at)
        } else {
            previous.state_since
        };
        // A record of an older version holds its timeline in the snapshot.
        let mut converted = None;
        if let Some(runner) = record.runner.as_mut() {
            if let Some(inline) = runner.snapshot.timeline.take() {
                // An archived task from before the frozen run was kept shows
                // its last reported timeline trimmed: frozen now, so nothing
                // is lost with the snapshot's copy.
                if record.runner_state.is_archival() && record.archived_run.is_none() {
                    record.archived_run = Some(ArchivedRun {
                        timeline: Some(archived_timeline(&inline)),
                        workspaces: runner.snapshot.workspaces.clone(),
                    });
                }
                let prepared = PreparedTimeline::new(inline);
                runner.timeline_digest = Some(prepared.digest());
                converted = Some(prepared);
            }
        }
        let mut stale = None;
        if record.runner_state.is_archival() {
            record.history = None;
        } else {
            let prepared = match timeline {
                TimelineWrite::Report(report) => report,
                TimelineWrite::Keep => converted.as_ref(),
            };
            match prepared {
                Some(prepared) => {
                    let (stored, old) = prepared.write(&dir, previous.history.as_ref())?;
                    record.history = Some(stored);
                    stale = old;
                }
                None if matches!(timeline, TimelineWrite::Report(None)) => record.history = None,
                None => {}
            }
        }
        if record.record_version >= QUEUE_KEY_VERSION {
            record.record_version = TASK_RECORD_VERSION;
        }
        write_json_atomic(&path, record)?;
        // Committed: a failure from here on costs disk space, not data.
        let removed = match (&previous.history, &record.history) {
            (Some(_), None) => previous.history.as_ref().map(|old| old.generation),
            _ => stale,
        };
        if let Some(generation) = removed {
            let cleaned = history::remove_history(&dir, generation).and_then(|()| {
                if record.history.is_none() {
                    history::remove_steps(&dir)
                } else {
                    Ok(())
                }
            });
            if let Err(error) = cleaned {
                tracing::warn!(
                    task_id = %record.task_id,
                    %error,
                    "cannot delete a timeline file the task no longer uses"
                );
            }
        }
        Ok(())
    }

    /// The timeline the last runner snapshot of `record` reported, read
    /// from its files; `None` when it reported none. Takes no lock: when a
    /// full rewrite deleted the files `record` names, the record is read
    /// again once.
    pub fn reported_timeline(&self, record: &TaskRecord) -> Result<Option<Timeline>> {
        let Some(runner) = &record.runner else {
            return Ok(None);
        };
        if let Some(inline) = &runner.snapshot.timeline {
            return Ok(Some(inline.clone()));
        }
        let Some(stored) = &record.history else {
            return Ok(None);
        };
        let dir = self.task_dir(&record.task_id);
        if let Some(timeline) = history::read_timeline(&dir, stored)? {
            return Ok(Some(timeline));
        }
        let again = self.load_task(&record.task_id)?;
        match (&again.runner, &again.history) {
            (Some(runner), _) if runner.snapshot.timeline.is_some() => {
                Ok(runner.snapshot.timeline.clone())
            }
            (Some(_), Some(stored)) => match history::read_timeline(&dir, stored)? {
                Some(timeline) => Ok(Some(timeline)),
                None => Err(PersistenceError::io(
                    dir.join(crate::persistence::paths::task_history_file_name(
                        stored.generation,
                    )),
                    std::io::Error::from(std::io::ErrorKind::NotFound),
                )
                .into()),
            },
            _ => Ok(None),
        }
    }

    /// The step headers of the last reported timeline of `record`: its
    /// timeline without the event links and the ids of each step. Reads no
    /// history file.
    pub fn reported_steps(&self, record: &TaskRecord) -> Result<Option<Timeline>> {
        let Some(runner) = &record.runner else {
            return Ok(None);
        };
        if let Some(inline) = &runner.snapshot.timeline {
            return Ok(Some(inline.clone()));
        }
        if record.history.is_none() {
            return Ok(None);
        }
        Ok(history::read_steps(&self.task_dir(&record.task_id))?)
    }

    /// Appends `record.last_event` to the log if it is not there yet.
    ///
    /// Returns whether it had to be written. An event file already present
    /// with *different* content means two writers disagree about history,
    /// which is refused rather than overwritten.
    pub(crate) fn publish_last_event(&self, record: &TaskRecord) -> Result<bool> {
        let event = &record.last_event;
        let path = self
            .task_dir(&record.task_id)
            .join(EVENTS_DIR)
            .join(event_file_name(event.sequence));
        if write_json_atomic_exclusive(&path, event)? {
            return Ok(true);
        }
        let existing: TaskEvent = read_json(&path)?;
        if existing == *event {
            Ok(false)
        } else {
            Err(PersistenceError::EventAlreadyExists {
                sequence: event.sequence,
                path,
            }
            .into())
        }
    }

    /// Deletes the event files of an archived task below its record's
    /// revision, oldest first, and returns how many it removed. A task that
    /// is not `Archived` is left alone. Call only under the task's lock.
    ///
    /// The event of the record's own revision stays: it is also in
    /// `record.last_event`, and [`Self::publish_last_event`] would write it
    /// again anyway. Deleting from the oldest keeps the rest of the log
    /// gapless if a crash stops the work, and a second run finishes it.
    pub(crate) fn prune_archived_log(&self, record: &TaskRecord) -> Result<usize> {
        if record.runner_state != super::model::RunnerState::Archived {
            return Ok(0);
        }
        // The last event must be on disk before anything older goes.
        self.publish_last_event(record)?;
        let dir = self.task_dir(&record.task_id).join(EVENTS_DIR);
        let mut removed = 0;
        for sequence in event_sequences(&dir)? {
            if sequence >= record.last_event.sequence {
                break;
            }
            let path = dir.join(event_file_name(sequence));
            match fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(PersistenceError::io(&path, source).into()),
            }
        }
        Ok(removed)
    }

    /// Identifiers of every task with a record, sorted.
    ///
    /// A directory without `task.json` (a crash between creating the
    /// directory and linking the record in) or with a name that is not a
    /// valid identifier is not a task and is skipped, and so is an archived
    /// record this build cannot read ([`skip_unreadable_archive`]).
    pub fn list_task_ids(&self) -> Result<Vec<TaskId>> {
        let mut ids = Vec::new();
        for task_id in self.task_ids_on_disk()? {
            if self
                .scanned(&task_id, self.load_task_unmigrated(&task_id))?
                .is_some()
            {
                ids.push(task_id);
            }
        }
        Ok(ids)
    }

    /// Identifiers of every task with a record, readable or not, sorted.
    fn task_ids_on_disk(&self) -> Result<Vec<TaskId>> {
        let dir = self.paths.orchestration_tasks_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(PersistenceError::io(&dir, source).into()),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| PersistenceError::io(&dir, source))?;
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let Ok(task_id) = TaskId::parse(name) else {
                continue;
            };
            // A task whose record cannot be checked is left out, so one
            // damaged task does not hide the others.
            if entry.path().is_dir() && matches!(self.task_exists(&task_id), Ok(true)) {
                ids.push(task_id);
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// Every task record in the folder of active tasks, in key order
    /// (creation order among equal keys, which only legacy data can have). A
    /// task archived and moved into the archive is not listed
    /// ([`Self::archived_records`]); one still archiving is listed at its
    /// key, but is not part of the queue.
    pub fn list_tasks(&self) -> Result<Vec<TaskRecord>> {
        let mut tasks = Vec::new();
        for task_id in self.task_ids_on_disk()? {
            tasks.extend(self.scanned(&task_id, self.load_task(&task_id))?);
        }
        tasks.sort_by(queue_order);
        Ok(tasks)
    }

    /// The record of every archived task, sorted by id: only the small record
    /// of each, never its history. One that cannot be loaded is left out
    /// ([`Self::archived_task`]).
    pub fn archived_records(&self) -> Result<Vec<TaskRecord>> {
        Ok(self
            .archived_task_ids()?
            .iter()
            .filter_map(|task_id| self.archived_task(task_id))
            .collect())
    }

    /// The record of one archived task, as a read of the whole archive takes
    /// it; `None` when the task is gone or its record cannot be loaded.
    ///
    /// A failure never reaches the caller: it would cost every owner the
    /// list. A record this build cannot read is not opened again by this
    /// process; after any other failure the next read tries again.
    fn archived_task(&self, task_id: &TaskId) -> Option<TaskRecord> {
        if self.skipped_archives().contains(task_id) {
            return None;
        }
        // The check fails for a folder that cannot be looked into; the load
        // alone would take its task for one that is gone.
        let loaded = self
            .task_exists(task_id)
            .and_then(|_| self.load_task_unmigrated(task_id));
        self.readable(task_id, loaded).unwrap_or_else(|error| {
            tracing::warn!(
                task_id = %task_id,
                %error,
                "an archived task whose record cannot be loaded is left out of this read"
            );
            None
        })
    }

    /// `loaded` from the folder of an archived task; `None` when the task is
    /// gone or this build cannot read its record, which is said once.
    fn readable<T>(&self, task_id: &TaskId, loaded: Result<T>) -> Result<Option<T>> {
        match loaded {
            Ok(loaded) => Ok(Some(loaded)),
            Err(OrchestrationError::TaskNotFound(_)) => Ok(None),
            Err(
                error @ (OrchestrationError::Persistence(PersistenceError::Deserialize { .. })
                | OrchestrationError::UnsupportedRecordVersion { .. }),
            ) => {
                self.skip_archive(task_id, &error);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Every archived task whose id is not in `listed`, sorted by id: its
    /// header, or its record when it has no usable header. One with neither
    /// is left out ([`Self::archived_task`]).
    ///
    /// Takes no lock. The folders are read first: a task gets its header, or
    /// its mark, before it moves. The marks are read after the headers: a
    /// later write sets its mark before its commit and removes it after its
    /// header, so a header with no mark is the state before or after that
    /// write.
    pub(crate) fn archived_entries(&self, listed: &HashSet<TaskId>) -> Result<Vec<ArchivedEntry>> {
        let task_ids = self.archived_task_ids()?;
        let mut headers = self.unmarked_headers().unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot read the headers of archived tasks; their records are read");
            HashMap::new()
        });
        let mut entries = Vec::new();
        for task_id in task_ids {
            if listed.contains(&task_id) {
                continue;
            }
            match headers.remove(&task_id) {
                Some(header) => entries.push(ArchivedEntry::Header(Box::new(header))),
                None => entries.extend(
                    self.archived_task(&task_id)
                        .map(|record| ArchivedEntry::Record(Box::new(record))),
                ),
            }
        }
        Ok(entries)
    }

    /// The current headers of the tasks with no mark.
    fn unmarked_headers(&self) -> Result<HashMap<TaskId, ArchiveHeader>> {
        let mut headers = archive_headers::read_all(&self.paths)?;
        for task_id in self.pending_archive_writes()? {
            headers.remove(&task_id);
        }
        Ok(headers)
    }

    /// Gives position keys to the records that are not all at the current
    /// version, in the order the queue has now. Idempotent.
    ///
    /// An older server kept one queue per backend; the records of all of
    /// them join the one queue here, each queue's records in their order.
    fn migrate_queue(&self) -> Result<()> {
        let _schedule = FileLock::acquire(self.paths.schedule_lock_file())?;
        let mut records = Vec::new();
        for task_id in self.task_ids_on_disk()? {
            records.extend(self.scanned(&task_id, self.load_task_unmigrated(&task_id))?);
        }
        let (mut legacy, mut current): (Vec<_>, Vec<_>) = records
            .into_iter()
            .partition(|record| record.record_version < QUEUE_KEY_VERSION);
        legacy.sort_by_key(|record| {
            (
                record.record_version < 2,
                record.legacy_rank.unwrap_or(0),
                std::cmp::Reverse(record.legacy_priority.unwrap_or(0)),
                record.queue_sequence,
            )
        });
        current.sort_by(queue_order);
        let mut previous: Option<u64> = None;
        for record in current.into_iter().chain(legacy) {
            if record.record_version >= QUEUE_KEY_VERSION {
                previous = Some(record.position_key);
                continue;
            }
            let created = key_at(record.created_at);
            let key = key_after(created, previous);
            previous = Some(key);
            let _task = self.lock_existing_task(&record.task_id)?;
            let mut record = self.load_task_unmigrated(&record.task_id)?;
            record.position_key = key;
            record.record_version = QUEUE_KEY_VERSION;
            record.legacy_rank = None;
            record.legacy_priority = None;
            self.save_task(&mut record, TimelineWrite::Keep)?;
        }
        Ok(())
    }

    /// Migrates the queue if any record is still at an older version.
    ///
    /// Scans the records once per process; the queue is then remembered as
    /// migrated.
    fn migrate_if_legacy(&self) -> Result<()> {
        if self.migrated.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut legacy = false;
        for task_id in self.task_ids_on_disk()? {
            let Some(record) = self.scanned(&task_id, self.load_task_unmigrated(&task_id))? else {
                continue;
            };
            if record.record_version < QUEUE_KEY_VERSION {
                legacy = true;
                break;
            }
        }
        if legacy {
            self.migrate_queue()?;
        }
        self.migrated.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// `loaded` as a whole-store scan takes it; see [`skip_unreadable_archive`].
    /// The first time this process leaves a task out, it says so.
    fn scanned(&self, task_id: &TaskId, loaded: Result<TaskRecord>) -> Result<Option<TaskRecord>> {
        let scanned = skip_unreadable_archive(loaded, || {
            fs::read(self.task_dir(task_id).join(TASK_RECORD_FILE))
                .is_ok_and(|raw| is_archived_record(&raw))
        })?;
        match scanned {
            Scanned::Read(record) => Ok(Some(*record)),
            Scanned::UnreadableArchive(error) => {
                self.skip_archive(task_id, &error.into());
                Ok(None)
            }
        }
    }

    /// Remembers that this build cannot read the archived task `task_id`, and
    /// says so the first time.
    fn skip_archive(&self, task_id: &TaskId, error: &OrchestrationError) {
        if self.skipped_archives().insert(task_id.clone()) {
            tracing::warn!(
                task_id = %task_id,
                %error,
                "an archived task this build cannot read is left out"
            );
        }
    }

    fn skipped_archives(&self) -> MutexGuard<'_, HashSet<TaskId>> {
        self.skipped_archives
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The events of a task with a sequence greater than `after`, in order.
    ///
    /// `after = 0` reads the whole log, which must be gapless from 1. Takes
    /// no lock: the log is listed *before* the record is read, and the record
    /// is always committed before its event, so a concurrent mutation can
    /// only make the record newer than the listing — never the reverse. When
    /// the record is exactly one revision ahead (an interrupted publish, or
    /// one in flight) that event is taken from the record, without writing;
    /// anything newer still is simply returned to the next call of a
    /// cursor-following reader.
    ///
    /// An `Archived` task is the exception. Its log is cut by
    /// [`Self::prune_archived_log`], possibly while this call runs, so the
    /// files are not read at all: the log holds only the last event, and the
    /// record carries it. The call returns that event when it is above
    /// `after`, and nothing otherwise. A task archived after the record was
    /// read is caught too: when an event file is gone, the record is read
    /// again, and a task that is now `Archived` gets the same answer.
    pub fn events_since(&self, task_id: &TaskId, after: u64) -> Result<Vec<TaskEvent>> {
        if !self.task_exists(task_id)? {
            return Err(OrchestrationError::TaskNotFound(task_id.clone()));
        }
        let dir = self.task_dir(task_id).join(EVENTS_DIR);
        let sequences = event_sequences(&dir)?;
        let record = self.load_task(task_id)?;
        if let Some(events) = archived_events(&record, after) {
            return Ok(events);
        }
        for (index, sequence) in sequences.iter().copied().enumerate() {
            let expected = 1 + index as u64;
            if sequence != expected {
                return Err(PersistenceError::SequenceGap {
                    path: dir,
                    expected,
                    found: sequence,
                }
                .into());
            }
        }
        let on_disk = sequences.last().copied().unwrap_or(0);
        if on_disk > record.revision {
            // An event the record never committed: two writers disagree.
            return Err(PersistenceError::SequenceGap {
                path: dir,
                expected: record.revision,
                found: on_disk,
            }
            .into());
        }

        let mut events = Vec::new();
        for sequence in sequences.into_iter().filter(|sequence| *sequence > after) {
            let path = dir.join(event_file_name(sequence));
            let event: TaskEvent = match read_json(&path) {
                Ok(event) => event,
                Err(PersistenceError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::NotFound =>
                {
                    // The archive committed and cut the log after the record
                    // above was read. Without that, the file is a real loss.
                    let record = self.load_task(task_id)?;
                    return match archived_events(&record, after) {
                        Some(events) => Ok(events),
                        None => Err(PersistenceError::Io { path, source }.into()),
                    };
                }
                Err(error) => return Err(error.into()),
            };
            if event.sequence != sequence {
                return Err(PersistenceError::SequenceMismatch {
                    path,
                    expected: sequence,
                    declared: event.sequence,
                }
                .into());
            }
            events.push(event);
        }
        if record.revision == on_disk + 1 && record.revision > after {
            events.push(record.last_event);
        }
        Ok(events)
    }

    /// Loads the server's controller lease, if one was ever acquired.
    pub fn load_lease(&self) -> Result<Option<BackendLease>> {
        let path = self.paths.controller_lease_file();
        if !path.exists() {
            return Ok(None);
        }
        let lease: BackendLease = read_json(&path)?;
        if lease.record_version > BACKEND_LEASE_VERSION {
            return Err(OrchestrationError::UnsupportedRecordVersion {
                what: path.display().to_string(),
                version: lease.record_version,
            });
        }
        Ok(Some(lease))
    }

    /// Atomically replaces the lease. Call only under [`Self::lock_lease`].
    pub(crate) fn save_lease(&self, lease: &BackendLease) -> Result<()> {
        Ok(write_json_atomic(
            &self.paths.controller_lease_file(),
            lease,
        )?)
    }

    /// The highest lease epoch the active tasks know of: the floor of the
    /// first epoch of a new lease.
    ///
    /// An older server kept one lease per backend, and its tasks remember
    /// the epochs of those leases. A lease starting below them would be
    /// fenced by every such task (`last_report_epoch`).
    pub(crate) fn highest_known_epoch(&self) -> Result<u64> {
        Ok(self
            .list_tasks()?
            .iter()
            .flat_map(|task| {
                [
                    task.last_report_epoch,
                    task.workload_epoch,
                    task.observed.as_ref().map(|observed| observed.lease_epoch),
                ]
            })
            .flatten()
            .max()
            .unwrap_or(0))
    }

    /// Removes orphaned `.tmp` files of interrupted writes anywhere below
    /// `orchestration/`. Each is the trace of a crash before a rename; the
    /// target still holds its last complete version.
    pub fn cleanup_orphaned_temp_files(&self) -> Result<Vec<PathBuf>> {
        let mut removed = cleanup_orphaned_temp_files(&self.paths.orchestration_tasks_dir())?;
        let archived = subdirectories(&self.paths.orchestration_archived_tasks_dir())?;
        for task_dir in subdirectories(&self.paths.orchestration_tasks_dir())?
            .into_iter()
            .chain(archived)
        {
            removed.extend(cleanup_orphaned_temp_files(&task_dir)?);
            removed.extend(cleanup_orphaned_temp_files(
                &task_dir.join(crate::persistence::paths::EVENTS_DIR),
            )?);
        }
        for controller_dir in subdirectories(&self.paths.orchestration_controllers_dir())? {
            removed.extend(cleanup_orphaned_temp_files(&controller_dir)?);
        }
        removed.extend(cleanup_orphaned_temp_files(
            &self.paths.orchestration_enrollments_dir(),
        )?);
        removed.extend(cleanup_orphaned_temp_files(
            &self.paths.orchestration_dir(),
        )?);
        removed.extend(cleanup_orphaned_temp_files(
            &self.paths.orchestration_archive_dir(),
        )?);
        // A leftover here is read by nobody, and the server works without
        // the headers: a failure does not stop its start.
        let headers = self.paths.orchestration_archive_headers_dir();
        for swept in [
            cleanup_orphaned_temp_files(&headers).map_err(Into::into),
            self.cleanup_orphaned_temp_marks(),
        ] {
            match swept {
                Ok(files) => removed.extend(files),
                Err(error) => tracing::warn!(
                    %error,
                    "cannot remove the temporary files of the archive headers; skipped"
                ),
            }
        }
        Ok(removed)
    }

    /// The `.tmp` files in `archive/pending/`, but not the mark of a task
    /// whose own name ends in `.tmp`: a mark is named as its task.
    fn cleanup_orphaned_temp_marks(&self) -> Result<Vec<PathBuf>> {
        let pending = self.paths.orchestration_archive_pending_dir();
        let entries = match fs::read_dir(&pending) {
            Ok(entries) => entries,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(PersistenceError::io(&pending, source).into()),
        };
        let mut removed = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| PersistenceError::io(&pending, source))?;
            let path = entry.path();
            let task_id = entry.file_name().into_string().ok().map(TaskId::parse);
            let is_mark = match task_id {
                Some(Ok(task_id)) => self.task_exists(&task_id)?,
                _ => false,
            };
            if is_temp_file(&path) && !is_mark {
                crate::persistence::atomic::remove_file_if_exists(&path)?;
                tracing::warn!(path = %path.display(), "removed orphaned temporary file");
                removed.push(path);
            }
        }
        Ok(removed)
    }

    /// Exclusive lock for mutating one existing task, active or archived.
    pub(crate) fn lock_task(&self, task_id: &TaskId) -> Result<FileLock> {
        if self.task_exists(task_id)? {
            // Migrates an older record before this lock is held.
            self.load_task(task_id)?;
        }
        self.lock_existing_task(task_id)
    }

    /// The lock of `task_id` in the folder it is in, without the migration
    /// of [`Self::lock_task`]. Never creates a task folder.
    ///
    /// A task may move into the archive while the lock is awaited: the lock
    /// then held is that of the moved task, but the task is looked up again
    /// to be sure the lock is the one of the folder its record is in.
    fn lock_existing_task(&self, task_id: &TaskId) -> Result<FileLock> {
        // A task moves at most once, so a third look finds it settled.
        for _ in 0..3 {
            let dir = self.task_dir(task_id);
            let lock = match FileLock::acquire_in_existing_dir(dir.join(TASK_LOCK_FILE)) {
                Ok(lock) => lock,
                Err(FileLockError::Persistence(PersistenceError::Io { source, .. }))
                    if source.kind() == std::io::ErrorKind::NotFound =>
                {
                    if !self.task_exists(task_id)? {
                        return Err(OrchestrationError::TaskNotFound(task_id.clone()));
                    }
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            if self.task_dir(task_id) == dir {
                return Ok(lock);
            }
        }
        Err(OrchestrationError::TaskNotFound(task_id.clone()))
    }

    /// Exclusive lock for creating `task_id`, whose folder may not exist yet.
    pub(crate) fn lock_new_task(&self, task_id: &TaskId) -> Result<FileLock> {
        FileLock::acquire(self.paths.orchestration_task_lock_file(task_id.as_str()))
            .map_err(Into::into)
    }

    /// Whether `task_id` is in the archive folder. A write to such a task
    /// marks it pending first ([`Self::mark_archive_write`]).
    pub(crate) fn is_in_archive(&self, task_id: &TaskId) -> bool {
        self.in_archive(&self.task_dir(task_id))
    }

    /// Moves the `Archived` task of `record` into the archive, after its
    /// header. Call under the task's lock, after `record` is committed. A
    /// crash before the move leaves the task readable in the folder of active
    /// tasks; [`Self::finish_archive_moves`] completes it. A task without its
    /// `header` moves too, marked for the next start.
    pub(crate) fn move_to_archive(
        &self,
        record: &TaskRecord,
        header: Option<&ArchiveHeader>,
    ) -> Result<()> {
        if !self.write_header(header) {
            self.mark_archive_write(&record.task_id)?;
        }
        self.rename_into_archive(&record.task_id)
    }

    /// Renames the folder of `task_id` from the active tasks into the
    /// archive: one atomic step on one file system. The lock file, the
    /// runner and reader credentials and the event log go with it.
    pub(crate) fn rename_into_archive(&self, task_id: &TaskId) -> Result<()> {
        let from = self.paths.orchestration_task_dir(task_id.as_str());
        let to = self.paths.orchestration_archived_task_dir(task_id.as_str());
        let parent = self.paths.orchestration_archived_tasks_dir();
        fs::create_dir_all(&parent).map_err(|source| PersistenceError::io(&parent, source))?;
        fs::rename(&from, &to).map_err(|source| PersistenceError::io(&from, source))?;
        crate::persistence::atomic::sync_parent_dir(&from);
        crate::persistence::atomic::sync_parent_dir(&to);
        Ok(())
    }

    /// Marks the header of the archived task `task_id` as not current:
    /// before a write to its record is committed, since its header follows
    /// the commit, and when its header cannot be written. The next start
    /// repairs a task that keeps its mark.
    pub(crate) fn mark_archive_write(&self, task_id: &TaskId) -> Result<()> {
        let path = self.archive_mark(task_id);
        crate::persistence::atomic::write_atomic(&path, b"")?;
        Ok(())
    }

    /// Writes the header of a committed write to the archived task of
    /// `record`, and removes its mark. The mark stays when the header is not
    /// written.
    pub(crate) fn finish_archive_write(
        &self,
        record: &TaskRecord,
        header: Option<&ArchiveHeader>,
    ) -> Result<()> {
        if self.write_header(header) {
            self.remove_archive_mark(&record.task_id)?;
        }
        Ok(())
    }

    /// Appends `header`, and says whether it is written. A failure is no
    /// error: the reads then use the full record.
    fn write_header(&self, header: Option<&ArchiveHeader>) -> bool {
        let Some(header) = header else {
            return false;
        };
        match archive_headers::append(&self.paths, std::slice::from_ref(header)) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(
                    task_id = %header.task_id,
                    %error,
                    "cannot write the header of an archived task; the next start does"
                );
                false
            }
        }
    }

    /// Removes the mark of `task_id` when its record is still the one of
    /// `revision`, whose header is written.
    pub(crate) fn finish_header_repair(&self, task_id: &TaskId, revision: u64) -> Result<()> {
        match self.lock_archived_task(task_id)? {
            Some((_lock, record)) if record.revision == revision => {
                self.remove_archive_mark(task_id)
            }
            _ => Ok(()),
        }
    }

    fn remove_archive_mark(&self, task_id: &TaskId) -> Result<()> {
        crate::persistence::atomic::remove_file_if_exists(&self.archive_mark(task_id))?;
        Ok(())
    }

    fn archive_mark(&self, task_id: &TaskId) -> PathBuf {
        self.paths
            .orchestration_archive_pending_dir()
            .join(task_id.as_str())
    }

    /// The tasks marked by [`Self::mark_archive_write`]. The temporary file
    /// of a mark that was cut short may be among them: it names no task, so
    /// it marks none.
    pub(crate) fn pending_archive_writes(&self) -> Result<HashSet<TaskId>> {
        let pending = self.paths.orchestration_archive_pending_dir();
        match fs::read_dir(&pending) {
            Ok(entries) => Ok(entries
                .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                .filter_map(|name| TaskId::parse(name).ok())
                .collect()),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(HashSet::new()),
            Err(source) => Err(PersistenceError::io(&pending, source).into()),
        }
    }

    /// Identifiers of every task with a folder in the archive, sorted: which
    /// archived tasks exist. Opens no file of theirs.
    pub(crate) fn archived_task_ids(&self) -> Result<Vec<TaskId>> {
        let mut ids: Vec<TaskId> = subdirectories(&self.paths.orchestration_archived_tasks_dir())?
            .iter()
            .filter_map(|dir| TaskId::parse(dir.file_name()?.to_str()?).ok())
            .collect();
        ids.sort();
        Ok(ids)
    }

    /// The record of the archived task `task_id`, under its lock; `None` when
    /// the task is gone or this build cannot read its record.
    pub(crate) fn lock_archived_task(
        &self,
        task_id: &TaskId,
    ) -> Result<Option<(FileLock, TaskRecord)>> {
        let loaded = self
            .lock_existing_task(task_id)
            .and_then(|lock| Ok((lock, self.load_task_unmigrated(task_id)?)));
        self.readable(task_id, loaded)
    }

    /// Startup repair of the archive: the move of every `Archived` task still
    /// in the folder of active tasks. Returns the tasks it moved. A task that
    /// cannot be moved is said so and left for the next start. Each moved
    /// task is marked for the repair of the headers, which follows.
    pub(crate) fn finish_archive_moves(&self) -> Result<Vec<TaskId>> {
        let mut moved = Vec::new();
        for task_id in self.task_ids_on_disk()? {
            let Ok(record) = self.load_task_unmigrated(&task_id) else {
                continue;
            };
            if record.runner_state != super::model::RunnerState::Archived
                || record.record_version < TASK_RECORD_VERSION
            {
                continue;
            }
            let finished = self.lock_existing_task(&task_id).and_then(|_lock| {
                // The record may be newer than a header written before the
                // move was cut short.
                self.mark_archive_write(&task_id)?;
                self.rename_into_archive(&task_id)
            });
            match finished {
                Ok(()) => moved.push(task_id),
                Err(error) => {
                    tracing::warn!(task_id = %task_id, %error, "recovery: cannot move an archived task into the archive; skipped")
                }
            }
        }
        Ok(moved)
    }

    /// Moves every archived record in the folder of active tasks that this
    /// build cannot read into the archive, as it is and with no header:
    /// nothing will run it again, and no scan of the active tasks opens it
    /// from then on. A read of the archive opens it once in each process and
    /// leaves it out. Returns the tasks it moved.
    pub(crate) fn move_unreadable_archives(&self) -> Result<Vec<TaskId>> {
        let mut moved = Vec::new();
        for task_id in self.task_ids_on_disk()? {
            let loaded = self.load_task_unmigrated(&task_id);
            let unreadable = matches!(
                skip_unreadable_archive(loaded, || {
                    fs::read(self.task_dir(&task_id).join(TASK_RECORD_FILE))
                        .is_ok_and(|raw| is_archived_record(&raw))
                }),
                Ok(Scanned::UnreadableArchive(_))
            );
            if !unreadable {
                continue;
            }
            match self.rename_into_archive(&task_id) {
                Ok(()) => moved.push(task_id),
                Err(error) => tracing::warn!(
                    task_id = %task_id,
                    %error,
                    "recovery: cannot move an unreadable archived task into the archive; skipped"
                ),
            }
        }
        Ok(moved)
    }

    /// Whether an older server left its archive index.
    pub(crate) fn has_old_index_file(&self) -> bool {
        self.paths.orchestration_archive_index_file().exists()
    }

    /// Deletes the archive index of an older server, and its lock file.
    /// Call once every readable archived task has a header.
    pub(crate) fn delete_old_index_files(&self) -> Result<()> {
        for path in [
            self.paths.orchestration_archive_index_file(),
            self.paths.orchestration_archive_index_lock_file(),
        ] {
            crate::persistence::atomic::remove_file_if_exists(&path)?;
        }
        Ok(())
    }

    /// Exclusive lock for creating tasks.
    pub(crate) fn lock_creation(&self) -> Result<FileLock> {
        FileLock::acquire(self.paths.orchestration_create_lock_file()).map_err(Into::into)
    }

    /// Exclusive lock for the controller lease.
    pub(crate) fn lock_lease(&self) -> Result<FileLock> {
        FileLock::acquire(self.paths.controller_lease_lock_file()).map_err(Into::into)
    }

    /// Exclusive lock for the scheduling decisions of the queue (U10).
    pub(crate) fn lock_schedule(&self) -> Result<FileLock> {
        self.migrate_if_legacy()?;
        FileLock::acquire(self.paths.schedule_lock_file()).map_err(Into::into)
    }

    /// Exclusive lock for mutating one controller identity record.
    pub(crate) fn lock_controller(&self, controller_id: &str) -> Result<FileLock> {
        FileLock::acquire(self.paths.controller_lock_file(controller_id)).map_err(Into::into)
    }

    /// Exclusive lock for creating and redeeming enrollment codes.
    pub(crate) fn lock_enrollments(&self) -> Result<FileLock> {
        FileLock::acquire(self.paths.enrollments_lock_file()).map_err(Into::into)
    }
}

/// When the owner archived the task of `record`, or created it when it has
/// no tombstone: the order of the History.
pub(crate) fn archived_at(record: &TaskRecord) -> DateTime<Utc> {
    record
        .archive
        .as_ref()
        .map_or(record.created_at, |tombstone| tombstone.requested_at)
}

/// What a save does with the files of a task's timeline.
#[derive(Debug, Clone, Copy)]
pub(crate) enum TimelineWrite<'a> {
    /// Keep the stored timeline; a timeline an older record still holds in
    /// its snapshot is written to the files.
    Keep,
    /// A runner reported this timeline, or none.
    Report(Option<&'a PreparedTimeline>),
}

/// Queue order: by key, creation order among equal keys.
pub(crate) fn queue_order(left: &TaskRecord, right: &TaskRecord) -> std::cmp::Ordering {
    left.position_key
        .cmp(&right.position_key)
        .then(left.queue_sequence.cmp(&right.queue_sequence))
}

/// Sequence numbers of the event files in `dir`, ascending; `.tmp` leftovers
/// and foreign files are ignored.
fn event_sequences(dir: &Path) -> Result<Vec<u64>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(PersistenceError::io(dir, source).into()),
    };
    let mut sequences = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| PersistenceError::io(dir, source))?;
        if let Some(sequence) = entry.file_name().to_str().and_then(parse_event_file_name) {
            sequences.push(sequence);
        }
    }
    sequences.sort_unstable();
    Ok(sequences)
}

/// One record as a whole-store scan sees it.
#[derive(Debug)]
enum Scanned {
    /// Loaded; the scan takes it.
    Read(Box<TaskRecord>),
    /// Archived but unparsable; the scan leaves it out.
    UnreadableArchive(PersistenceError),
}

/// What a whole-store scan does with one record it tried to load.
///
/// An archived record this build cannot parse — most often one whose launch
/// spec predates the versions it reads — is left out: nothing
/// will run it again, and a scan that failed on it would cost every other
/// task its listing, its scheduling and the interface its live connection.
/// Any other failure, or an unparsable record that is not archived, stays
/// an error.
fn skip_unreadable_archive(
    loaded: Result<TaskRecord>,
    is_archived: impl FnOnce() -> bool,
) -> Result<Scanned> {
    match loaded {
        Err(OrchestrationError::Persistence(error @ PersistenceError::Deserialize { .. }))
            if is_archived() =>
        {
            Ok(Scanned::UnreadableArchive(error))
        }
        loaded => loaded.map(|record| Scanned::Read(Box::new(record))),
    }
}

/// What [`OrchestrationStore::events_since`] returns for an archived task:
/// the last event, from the record, when it is above `after`, otherwise
/// nothing. `None` when the task is not archived.
fn archived_events(record: &TaskRecord, after: u64) -> Option<Vec<TaskEvent>> {
    (record.runner_state == super::model::RunnerState::Archived).then(|| {
        if record.revision > after {
            vec![record.last_event.clone()]
        } else {
            Vec::new()
        }
    })
}

/// Whether `raw` is a task record, of any shape, marked archived.
fn is_archived_record(raw: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(raw)
        .is_ok_and(|record| record["runner_state"] == "archived")
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const ARCHIVED_V3: &[u8] =
        br#"{"record_version":2,"runner_state":"archived","launch_spec":{"version":3}}"#;

    fn unparsable() -> Result<TaskRecord> {
        let source = serde_json::from_slice::<TaskRecord>(ARCHIVED_V3).unwrap_err();
        Err(PersistenceError::Deserialize {
            path: PathBuf::from("task.json"),
            source,
        }
        .into())
    }

    #[test]
    fn an_unparsable_archived_record_is_left_out_of_a_scan() {
        let scanned = skip_unreadable_archive(unparsable(), || true);

        assert!(
            matches!(scanned, Ok(Scanned::UnreadableArchive(_))),
            "{scanned:?}"
        );
    }

    #[test]
    fn an_unparsable_record_that_is_not_archived_stays_an_error() {
        let scanned = skip_unreadable_archive(unparsable(), || false);

        assert!(scanned.is_err());
    }

    #[test]
    fn an_archived_record_that_cannot_be_read_at_all_stays_an_error() {
        let io = Err(PersistenceError::io(
            Path::new("task.json"),
            std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        )
        .into());

        let scanned = skip_unreadable_archive(io, || true);

        assert!(scanned.is_err());
    }

    #[test]
    fn a_record_marked_archived_is_recognised_whatever_its_launch_spec() {
        assert!(is_archived_record(ARCHIVED_V3));
    }

    /// A store in a fresh temporary state root, with the control plane
    /// that creates its tasks.
    pub(in crate::orchestration) fn temp_store() -> (
        PathBuf,
        ServerStatePaths,
        crate::orchestration::ControlPlane,
    ) {
        let root = std::env::temp_dir().join(format!("narsor-store-{}", uuid::Uuid::new_v4()));
        let paths = ServerStatePaths::new(&root);
        let control = crate::orchestration::ControlPlane::new(paths.clone());
        (root, paths, control)
    }

    /// Creates a queued task `task_id` through the control plane.
    pub(in crate::orchestration) fn create_task(
        control: &crate::orchestration::ControlPlane,
        task_id: &TaskId,
    ) {
        use crate::domain::{
            GitIdentity, ResolvedEnvironment, ResourceProfile, TaskLaunchSpec, TaskRepository,
            TaskRepositorySource, TaskWorkspace,
        };
        use crate::orchestration::{NewTask, OwnerRef};
        let workspace = TaskWorkspace::single(TaskRepository::new(
            "narsor",
            TaskRepositorySource::Git(Box::new(GitIdentity {
                repository: None,
                remote_url: "https://example.com/narsor.git".to_string(),
                commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
                git_ref: None,
                ref_origin: None,
                credential: None,
            })),
        ));
        let spec = TaskLaunchSpec::new(
            "wf",
            1,
            serde_json::json!({}),
            workspace,
            ResolvedEnvironment::harness_only("claude-code"),
            ResourceProfile::new(1000, 2048),
        );
        control
            .create_task(NewTask::new(task_id.clone(), OwnerRef::new("owner"), spec))
            .unwrap();
    }

    #[test]
    fn a_task_moving_into_the_archive_is_found_by_every_lookup() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let (root, paths, control) = temp_store();
        let store = OrchestrationStore::new(paths);
        let tasks: Vec<TaskId> = (0..100)
            .map(|n| TaskId::parse(format!("task-{n}")).unwrap())
            .collect();
        for task_id in &tasks {
            create_task(&control, task_id);
        }
        let mut missed = Vec::new();

        // Several readers per lookup keep one of them, most of the time,
        // between finding the folder and reading it when the folder moves.
        for task_id in &tasks {
            let moved = AtomicBool::new(false);
            let lookups = AtomicUsize::new(0);
            std::thread::scope(|scope| {
                let readers: Vec<_> = (0..8)
                    .map(|reader| {
                        let (store, moved, lookups) = (&store, &moved, &lookups);
                        scope.spawn(move || {
                            let mut missed = Vec::new();
                            let mut after_move = 0;
                            while after_move < 20 {
                                if moved.load(Ordering::Acquire) {
                                    after_move += 1;
                                }
                                if reader % 4 == 0 {
                                    if !matches!(store.task_exists(task_id), Ok(true)) {
                                        missed.push(format!("{task_id}: task_exists"));
                                    }
                                } else if let Err(error) = store.load_task(task_id) {
                                    missed.push(format!("{task_id}: load_task: {error}"));
                                }
                                lookups.fetch_add(1, Ordering::Release);
                            }
                            missed
                        })
                    })
                    .collect();
                while lookups.load(Ordering::Acquire) < 16 {
                    std::hint::spin_loop();
                }
                store.rename_into_archive(task_id).unwrap();
                moved.store(true, Ordering::Release);
                for reader in readers {
                    missed.extend(reader.join().unwrap());
                }
            });
        }
        let _ = fs::remove_dir_all(&root);

        assert!(
            missed.is_empty(),
            "lookups missed a moving task: {missed:?}"
        );
    }

    #[test]
    fn an_archived_record_from_before_the_frozen_run_was_kept_still_loads() {
        use crate::orchestration::{CommandRequest, OwnerCommand};
        let (root, paths, control) = temp_store();
        let task_id = TaskId::parse("task-1").unwrap();
        create_task(&control, &task_id);
        control
            .command(
                &task_id,
                CommandRequest::new(OwnerCommand::Archive, "archive-1"),
            )
            .unwrap();
        let file = OrchestrationStore::new(paths.clone())
            .task_dir(&task_id)
            .join(TASK_RECORD_FILE);
        let mut stored: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        stored.as_object_mut().unwrap().remove("archived_run");
        stored.as_object_mut().unwrap().remove("outcome");
        fs::write(&file, serde_json::to_vec(&stored).unwrap()).unwrap();

        let loaded = OrchestrationStore::new(paths).load_task(&task_id);
        let _ = fs::remove_dir_all(&root);

        let record = loaded.expect("an old-shape archived record loads");
        assert!(record.runner_state.is_archival());
        assert_eq!(record.archived_run, None);
        assert_eq!(record.outcome, None);
    }

    #[test]
    fn a_record_in_another_state_or_no_json_is_not_archived() {
        assert!(!is_archived_record(br#"{"runner_state":"archiving"}"#));
        assert!(!is_archived_record(b"{\"half\":"));
    }
}
