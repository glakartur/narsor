//! The owner's durable settings of the task egress allowlist: whether the
//! filter is on and the owner's own entries.
//!
//! One small versioned envelope under `server.state`. A missing file is the
//! state of a new instance, and of an instance from before the filter
//! existed: the filter on, no own entries. Reading it creates no file.
//!
//! A change holds one mutex across the revision check, the atomic write and
//! the update of the copy in memory, so every accepted change has a clear
//! order and a reader never sees a value that did not reach disk. The
//! callers run on the blocking pool, so the mutex is a plain one.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use narsor_model::domain::task_egress::EgressEntry;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{read_json, write_json_atomic, PersistenceError, ServerStatePaths};

const ENVELOPE_VERSION: u32 = 1;

/// The owner's settings at one revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEgressSettings {
    /// The owner's choice; the platform administrator's "required" is not
    /// part of it.
    pub enabled: bool,
    /// The owner's own entries, in the order the owner gave them.
    pub own_entries: Vec<EgressEntry>,
    /// Raised by every accepted change; `0` before the first one.
    pub revision: u64,
}

impl Default for TaskEgressSettings {
    /// The filter on and an empty list.
    fn default() -> Self {
        Self {
            enabled: true,
            own_entries: Vec::new(),
            revision: 0,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedSettings {
    version: u32,
    revision: u64,
    enabled: bool,
    own_entries: Vec<EgressEntry>,
}

/// Why the settings could not be read or changed.
#[derive(Debug, Error)]
pub enum TaskEgressError {
    /// The file could not be read or atomically replaced.
    #[error(transparent)]
    Persistence(#[from] PersistenceError),

    /// The file belongs to a version this binary cannot read.
    #[error("unsupported task egress settings version {found} in '{path}' (expected {expected})")]
    UnsupportedVersion {
        path: PathBuf,
        found: u32,
        expected: u32,
    },

    /// The change was based on another revision than the stored one.
    #[error("the task egress settings are at revision {current}, not {expected}")]
    RevisionConflict { expected: u64, current: u64 },
}

/// The settings file of one server, read on first use.
#[derive(Debug)]
pub struct TaskEgressStore {
    path: PathBuf,
    /// `None` until the first read.
    settings: Mutex<Option<TaskEgressSettings>>,
}

impl TaskEgressStore {
    /// The store of the server state at `paths`. Reads nothing yet.
    pub fn new(paths: &ServerStatePaths) -> Self {
        Self {
            path: paths.task_egress_settings_file(),
            settings: Mutex::new(None),
        }
    }

    /// The settings now.
    pub fn settings(&self) -> Result<TaskEgressSettings, TaskEgressError> {
        let mut settings = self.lock();
        Ok(loaded(&mut settings, &self.path)?.clone())
    }

    /// Replaces the settings when they are still at `expected_revision`,
    /// and returns the new ones. A change to the same values is accepted
    /// and writes nothing.
    pub fn replace(
        &self,
        expected_revision: u64,
        enabled: bool,
        own_entries: Vec<EgressEntry>,
    ) -> Result<TaskEgressSettings, TaskEgressError> {
        let mut settings = self.lock();
        let current = loaded(&mut settings, &self.path)?;
        if current.revision != expected_revision {
            return Err(TaskEgressError::RevisionConflict {
                expected: expected_revision,
                current: current.revision,
            });
        }
        if current.enabled == enabled && current.own_entries == own_entries {
            return Ok(current.clone());
        }
        let revision = current
            .revision
            .checked_add(1)
            .expect("task egress settings revision overflowed");
        let envelope = PersistedSettings {
            version: ENVELOPE_VERSION,
            revision,
            enabled,
            own_entries,
        };
        write_json_atomic(&self.path, &envelope)?;
        let next = TaskEgressSettings {
            enabled: envelope.enabled,
            own_entries: envelope.own_entries,
            revision,
        };
        *settings = Some(next.clone());
        Ok(next)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<TaskEgressSettings>> {
        self.settings.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The settings in `slot`, read from `path` first when not yet read.
fn loaded<'a>(
    slot: &'a mut Option<TaskEgressSettings>,
    path: &Path,
) -> Result<&'a TaskEgressSettings, TaskEgressError> {
    if slot.is_none() {
        *slot = Some(read_settings(path)?);
    }
    Ok(slot.as_ref().expect("the settings were just read"))
}

fn read_settings(path: &Path) -> Result<TaskEgressSettings, TaskEgressError> {
    let envelope: PersistedSettings = match read_json(path) {
        Ok(envelope) => envelope,
        Err(PersistenceError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
            return Ok(TaskEgressSettings::default());
        }
        Err(error) => return Err(error.into()),
    };
    if envelope.version != ENVELOPE_VERSION {
        return Err(TaskEgressError::UnsupportedVersion {
            path: path.to_path_buf(),
            found: envelope.version,
            expected: ENVELOPE_VERSION,
        });
    }
    Ok(TaskEgressSettings {
        enabled: envelope.enabled,
        own_entries: envelope.own_entries,
        revision: envelope.revision,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempState(PathBuf);

    impl Drop for TempState {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn host(name: &str) -> EgressEntry {
        EgressEntry::Host {
            host: name.to_string(),
            ports: None,
        }
    }

    #[test]
    fn accepted_settings_survive_a_restart_and_a_stale_change_is_not_written() {
        let root = TempState(
            std::env::temp_dir().join(format!("narsor-task-egress-{}", uuid::Uuid::new_v4())),
        );
        let paths = ServerStatePaths::new(&root.0);
        let store = TaskEgressStore::new(&paths);
        assert_eq!(store.settings().unwrap(), TaskEgressSettings::default());

        let saved = store
            .replace(0, false, vec![host("api.example.com")])
            .unwrap();
        let stale = store.replace(0, true, Vec::new());

        assert!(matches!(
            stale,
            Err(TaskEgressError::RevisionConflict {
                expected: 0,
                current: 1
            })
        ));
        let restarted = TaskEgressStore::new(&paths);
        assert_eq!(restarted.settings().unwrap(), saved);
        assert_eq!(
            saved,
            TaskEgressSettings {
                enabled: false,
                own_entries: vec![host("api.example.com")],
                revision: 1,
            }
        );
    }
}
