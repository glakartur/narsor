//! Month files of archived task headers.
//!
//! ```text
//! {state}/orchestration/archive/headers/YYYY-MM.jsonl   one header per line (append)
//! {state}/orchestration/archive/headers.lock            serializes the appends
//! ```
//!
//! The month is the UTC month of `archived_at`. A task has one line per
//! write to its archive; the last line of the task counts. A header that
//! cannot be used, most often one of another version than the current one,
//! hides the older lines of its task: the caller falls back to the full
//! record. A damaged line that names no task is skipped.

use super::error::Result;
use crate::domain::TaskId;
use crate::persistence::atomic::{append_at, read_prefix, write_atomic, AppendError};
use crate::persistence::lock::FileLock;
use crate::persistence::paths::ServerStatePaths;
use crate::persistence::PersistenceError;
use chrono::{DateTime, Utc};
use narsor_protocol::controller::{OwnerRef, TaskSummary};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;

/// Raise it whenever the stored part of an archived task's summary changes:
/// the next start then writes every header again. The test
/// `the_stored_header_of_a_record_changes_only_with_its_format_version`
/// fails when that part changes for its stored record.
pub(crate) const ARCHIVE_HEADER_VERSION: u32 = 1;

/// What the archive list needs of one archived task, ready to serve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ArchiveHeader {
    pub version: u32,
    pub task_id: TaskId,
    pub owner: OwnerRef,
    pub revision: u64,
    pub position_key: u64,
    pub archived_at: DateTime<Utc>,
    pub summary: TaskSummary,
}

/// What every version of a header line says.
#[derive(Deserialize)]
struct LineKey {
    version: u32,
    task_id: TaskId,
}

/// Appends `headers`, each to the file of its UTC month, under one hold of
/// the headers lock.
pub(crate) fn append(paths: &ServerStatePaths, headers: &[ArchiveHeader]) -> Result<()> {
    let mut by_month: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for header in headers {
        let line = by_month
            .entry(header.archived_at.format("%Y-%m").to_string())
            .or_default();
        serde_json::to_writer(&mut *line, header).map_err(|source| {
            PersistenceError::Serialize {
                path: paths.orchestration_archive_headers_dir(),
                source,
            }
        })?;
        line.push(b'\n');
    }
    if by_month.is_empty() {
        return Ok(());
    }
    let _lock = FileLock::acquire(paths.orchestration_archive_headers_lock_file())?;
    for (month, lines) in by_month {
        let path = paths
            .orchestration_archive_headers_dir()
            .join(format!("{month}.jsonl"));
        let complete = match fs::read(&path) {
            // A torn last line, from a crash during an append, is cut.
            Ok(bytes) => bytes
                .iter()
                .rposition(|byte| *byte == b'\n')
                .map_or(0, |end| end as u64 + 1),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                write_atomic(&path, b"")?;
                0
            }
            Err(source) => return Err(PersistenceError::io(&path, source).into()),
        };
        match append_at(&path, complete, &lines) {
            Ok(_) => {}
            Err(AppendError::Persistence(error)) => return Err(error.into()),
            // Something other than this server cut the file since its read.
            Err(error @ AppendError::Short { .. }) => {
                let source = std::io::Error::new(std::io::ErrorKind::UnexpectedEof, error);
                return Err(PersistenceError::io(&path, source).into());
            }
        }
    }
    Ok(())
}

/// Current headers by task, from all month files. Takes no lock.
pub(crate) fn read_all(paths: &ServerStatePaths) -> Result<HashMap<TaskId, ArchiveHeader>> {
    let dir = paths.orchestration_archive_headers_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(source) => return Err(PersistenceError::io(&dir, source).into()),
    };
    let mut current: HashMap<TaskId, ArchiveHeader> = HashMap::new();
    for entry in entries {
        let path = entry
            .map_err(|source| PersistenceError::io(&dir, source))?
            .path();
        if path
            .extension()
            .is_none_or(|extension| extension != "jsonl")
        {
            continue;
        }
        let Some(bytes) = read_prefix(&path, u64::MAX)? else {
            continue;
        };
        // Only whole lines count: a torn end has no newline.
        let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') else {
            continue;
        };
        for line in bytes[..end].split(|byte| *byte == b'\n') {
            let key = match serde_json::from_slice::<LineKey>(line) {
                Ok(key) => key,
                Err(error) => {
                    tracing::debug!(
                        path = %path.display(),
                        %error,
                        "damaged archive header line; skipped"
                    );
                    continue;
                }
            };
            let header = (key.version == ARCHIVE_HEADER_VERSION)
                .then(|| serde_json::from_slice::<ArchiveHeader>(line).ok())
                .flatten();
            let Some(header) = header else {
                tracing::debug!(
                    path = %path.display(),
                    task_id = %key.task_id,
                    version = key.version,
                    "archive header this build cannot use; its task has none"
                );
                current.remove(&key.task_id);
                continue;
            };
            let newer = current
                .get(&header.task_id)
                .is_none_or(|known| header.revision >= known.revision);
            if newer {
                current.insert(header.task_id.clone(), header);
            }
        }
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn temp_paths() -> (PathBuf, ServerStatePaths) {
        let root = std::env::temp_dir().join(format!("narsor-headers-{}", uuid::Uuid::new_v4()));
        let paths = ServerStatePaths::new(&root);
        (root, paths)
    }

    fn header(task: &str, revision: u64, archived_at: &str) -> ArchiveHeader {
        let summary: TaskSummary = serde_json::from_value(json!({
            "task_id": task,
            "runner_state": "archived",
            "generation": 1,
            "revision": revision,
            "rank": 0,
            "created_at": "2026-11-01T10:00:00Z",
            "queue_sequence": 1,
            "workflow_id": "wf",
            "workflow_version": 1,
            "launch_digest": "d",
            "archive": null,
            "observation": null,
            "runner": null,
            "controller": null,
            "inputs": [],
            "as_of": "2026-11-01T10:00:00Z"
        }))
        .expect("a summary");
        ArchiveHeader {
            version: ARCHIVE_HEADER_VERSION,
            task_id: id(task),
            owner: OwnerRef::new("owner"),
            revision,
            position_key: 1,
            archived_at: archived_at.parse().expect("a time"),
            summary,
        }
    }

    fn id(value: &str) -> TaskId {
        TaskId::parse(value).expect("a task id")
    }

    fn file_names(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("a folder")
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn ids(read: &HashMap<TaskId, ArchiveHeader>) -> Vec<String> {
        let mut ids: Vec<String> = read.keys().map(|id| id.as_str().to_string()).collect();
        ids.sort();
        ids
    }

    fn line(header: &ArchiveHeader) -> Vec<u8> {
        let mut line = serde_json::to_vec(header).unwrap();
        line.push(b'\n');
        line
    }

    #[test]
    fn headers_of_several_months_are_read_back_with_the_last_write_of_each_task() {
        let (root, paths) = temp_paths();
        append(
            &paths,
            &[
                header("a", 1, "2026-11-30T23:59:59Z"),
                header("b", 1, "2026-12-01T00:00:00Z"),
            ],
        )
        .unwrap();
        append(&paths, &[header("a", 2, "2026-11-30T23:59:59Z")]).unwrap();

        assert_eq!(
            file_names(&paths.orchestration_archive_headers_dir()),
            ["2026-11.jsonl", "2026-12.jsonl"]
        );
        let read = read_all(&paths).unwrap();
        assert_eq!(read[&id("a")].revision, 2);
        assert_eq!(read[&id("b")].revision, 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn an_unusable_line_costs_only_its_own_task_and_a_torn_end_is_cut_by_the_next_append() {
        let (root, paths) = temp_paths();
        let file = paths
            .orchestration_archive_headers_dir()
            .join("2026-11.jsonl");
        let mut bytes = line(&header("a", 1, "2026-11-02T00:00:00Z"));
        bytes.extend_from_slice(b"\xff\xfe{not json\n");
        // The last line of "c" has another version and another shape: its
        // older line is not used in its place.
        bytes.extend(line(&header("c", 1, "2026-11-02T00:00:00Z")));
        bytes.extend_from_slice(b"{\"version\":0,\"task_id\":\"c\",\"revision\":2}\n");
        bytes.extend(line(&header("b", 1, "2026-11-02T00:00:00Z")));
        bytes.extend_from_slice(b"{\"version\":1,\"tas");
        write_atomic(&file, &bytes).unwrap();

        assert_eq!(ids(&read_all(&paths).unwrap()), ["a", "b"]);

        append(&paths, &[header("d", 1, "2026-11-03T00:00:00Z")]).unwrap();

        assert_eq!(ids(&read_all(&paths).unwrap()), ["a", "b", "d"]);
        let _ = fs::remove_dir_all(root);
    }
}
