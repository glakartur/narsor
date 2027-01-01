//! The blocked attempts that the task egress filters reported.
//!
//! One versioned JSON file under `server.state`, written atomically. A
//! record is one task's attempts to one target, port and kind of check,
//! merged: every repeat while the record exists adds to its count and moves
//! its last time. Nothing ages the records out in the background: every
//! read and every write first drops the records whose last attempt is
//! [`ATTEMPT_RETENTION`] old or older, and a read never shows them. At
//! most [`MAX_RECORDS_PER_TASK`] records of one task are kept: past that cap
//! a record of a new target, port or kind is dropped while the kept records
//! still merge repeats, so that a task cannot push its own earlier records
//! out with a flood of new targets. At most [`MAX_RECORDS`] records in all
//! are kept; past that cap the records with the oldest last time go, so that
//! records of tasks that stopped long ago cannot hold out those of new tasks
//! (one task alone cannot reach it).
//!
//! A missing file holds no records; reading creates no file. One mutex
//! covers each read and each read-change-write, so two reports never lose
//! each other's records. The callers run on the blocking pool.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Duration, Utc};
use narsor_model::domain::task_egress::{EgressAttempt, EgressAttemptRecord};
use narsor_model::domain::TaskId;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{read_json, write_json_atomic, PersistenceError, ServerStatePaths};

const ENVELOPE_VERSION: u32 = 1;

/// How long a record is kept after its last attempt.
pub const ATTEMPT_RETENTION: Duration = Duration::days(7);
/// Most records kept for one task.
pub const MAX_RECORDS_PER_TASK: usize = 200;
/// Most records kept for the whole instance.
pub const MAX_RECORDS: usize = 5000;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedAttempts {
    version: u32,
    records: Vec<EgressAttemptRecord>,
}

/// Why the records could not be read or changed.
#[derive(Debug, Error)]
pub enum TaskEgressAttemptsError {
    /// The file could not be read or atomically replaced.
    #[error(transparent)]
    Persistence(#[from] PersistenceError),

    /// The file belongs to a version this binary cannot read.
    #[error("unsupported blocked attempts version {found} in '{path}' (expected {expected})")]
    UnsupportedVersion {
        path: PathBuf,
        found: u32,
        expected: u32,
    },
}

/// The blocked-attempts file of one server.
#[derive(Debug)]
pub struct TaskEgressAttemptsStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl TaskEgressAttemptsStore {
    /// The store of the server state at `paths`. Reads nothing yet.
    pub fn new(paths: &ServerStatePaths) -> Self {
        Self {
            path: paths.task_egress_attempts_file(),
            lock: Mutex::new(()),
        }
    }

    /// Adds the attempts that the filter of `task` reported, each merged
    /// into the record of its task, target, port and kind. The times come
    /// from the task Pod: a time after `now` counts as `now`, so that no
    /// record outlives the retention.
    pub fn record(
        &self,
        task: &TaskId,
        attempts: Vec<EgressAttempt>,
        now: DateTime<Utc>,
    ) -> Result<(), TaskEgressAttemptsError> {
        let _guard = self.guard();
        let mut records = read_records(&self.path)?;
        prune(&mut records, now);
        let mut of_task = records.iter().filter(|record| record.task == *task).count();
        let mut dropped = 0_usize;
        for mut attempt in attempts {
            attempt.last_at = attempt.last_at.min(now);
            attempt.first_at = attempt.first_at.min(attempt.last_at);
            let existing = records.iter_mut().find(|record| {
                record.task == *task
                    && record.attempt.target == attempt.target
                    && record.attempt.port == attempt.port
                    && record.attempt.kind == attempt.kind
            });
            match existing {
                Some(record) => {
                    let kept = &mut record.attempt;
                    kept.count = kept.count.saturating_add(attempt.count);
                    kept.first_at = kept.first_at.min(attempt.first_at);
                    kept.last_at = kept.last_at.max(attempt.last_at);
                }
                None if of_task >= MAX_RECORDS_PER_TASK => dropped += 1,
                None => {
                    of_task += 1;
                    records.push(EgressAttemptRecord {
                        task: task.clone(),
                        attempt,
                    });
                }
            }
        }
        if dropped > 0 {
            tracing::warn!(
                task = %task,
                dropped,
                limit = MAX_RECORDS_PER_TASK,
                "blocked attempts to new targets were not kept: the task has too many records"
            );
        }
        prune(&mut records, now);
        records.truncate(MAX_RECORDS);
        let envelope = PersistedAttempts {
            version: ENVELOPE_VERSION,
            records,
        };
        write_json_atomic(&self.path, &envelope)?;
        Ok(())
    }

    /// The records kept at `now`, of one task or of all, the latest
    /// attempt first.
    pub fn records(
        &self,
        task: Option<&TaskId>,
        now: DateTime<Utc>,
    ) -> Result<Vec<EgressAttemptRecord>, TaskEgressAttemptsError> {
        let mut records = {
            let _guard = self.guard();
            read_records(&self.path)?
        };
        prune(&mut records, now);
        records.retain(|record| task.is_none_or(|task| record.task == *task));
        Ok(records)
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Drops the records past the retention at `now`, and orders the rest by
/// their last attempt, the latest first.
fn prune(records: &mut Vec<EgressAttemptRecord>, now: DateTime<Utc>) {
    records.retain(|record| record.attempt.last_at + ATTEMPT_RETENTION > now);
    records.sort_by(|a, b| b.attempt.last_at.cmp(&a.attempt.last_at));
}

fn read_records(path: &Path) -> Result<Vec<EgressAttemptRecord>, TaskEgressAttemptsError> {
    let envelope: PersistedAttempts = match read_json(path) {
        Ok(envelope) => envelope,
        Err(PersistenceError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(error.into()),
    };
    if envelope.version != ENVELOPE_VERSION {
        return Err(TaskEgressAttemptsError::UnsupportedVersion {
            path: path.to_path_buf(),
            found: envelope.version,
            expected: ENVELOPE_VERSION,
        });
    }
    Ok(envelope.records)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use narsor_model::domain::task_egress::EgressCheckKind;

    struct TempState(PathBuf);

    impl Drop for TempState {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_state() -> TempState {
        TempState(
            std::env::temp_dir().join(format!("narsor-egress-attempts-{}", uuid::Uuid::new_v4())),
        )
    }

    fn at(minute: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap() + Duration::minutes(minute)
    }

    fn attempt(target: &str, time: DateTime<Utc>) -> EgressAttempt {
        EgressAttempt {
            target: target.to_string(),
            port: 443,
            kind: EgressCheckKind::Tls,
            count: 1,
            first_at: time,
            last_at: time,
        }
    }

    #[test]
    fn three_attempts_to_one_blocked_host_are_one_record_with_count_three() {
        let root = temp_state();
        let store = TaskEgressAttemptsStore::new(&ServerStatePaths::new(&root.0));
        let task = TaskId::parse("task-t").unwrap();

        for minute in [1, 2, 3] {
            store
                .record(&task, vec![attempt("other.example.com", at(minute))], at(3))
                .unwrap();
        }

        let restarted = TaskEgressAttemptsStore::new(&ServerStatePaths::new(&root.0));
        let records = restarted.records(None, at(4)).unwrap();
        assert_eq!(
            records,
            vec![EgressAttemptRecord {
                task: task.clone(),
                attempt: EgressAttempt {
                    count: 3,
                    first_at: at(1),
                    ..attempt("other.example.com", at(3))
                },
            }]
        );
    }

    /// A task cannot push its own earlier records out with a flood of new
    /// targets: past its cap a new record is dropped, a repeat still counts.
    #[test]
    fn records_older_than_seven_days_are_pruned_and_a_task_past_its_cap_keeps_its_first_records() {
        let root = temp_state();
        let store = TaskEgressAttemptsStore::new(&ServerStatePaths::new(&root.0));
        let task = TaskId::parse("task-t").unwrap();
        let other = TaskId::parse("task-o").unwrap();
        let now = at(0) + Duration::days(8);
        let later = now + Duration::days(1);
        store
            .record(&other, vec![attempt("old.example.com", at(0))], at(0))
            .unwrap();
        assert_eq!(store.records(Some(&other), now).unwrap().len(), 0);

        for batch in 0..3 {
            let attempts = (0..67)
                .map(|index| {
                    let minute = batch * 67 + index;
                    attempt(
                        &format!("h{minute}.example.com"),
                        now + Duration::minutes(minute),
                    )
                })
                .collect();
            store.record(&task, attempts, later).unwrap();
        }
        store
            .record(&task, vec![attempt("h0.example.com", later)], later)
            .unwrap();

        let kept = store.records(Some(&task), later).unwrap();
        assert_eq!(kept.len(), MAX_RECORDS_PER_TASK);
        let first = kept
            .iter()
            .find(|record| record.attempt.target == "h0.example.com")
            .expect("the first record is kept");
        assert_eq!(first.attempt.count, 2, "a repeat past the cap still counts");
        assert!(kept
            .iter()
            .all(|record| record.attempt.target != "h200.example.com"));
        assert!(store
            .records(None, later)
            .unwrap()
            .iter()
            .all(|r| r.task == task));
    }
}
