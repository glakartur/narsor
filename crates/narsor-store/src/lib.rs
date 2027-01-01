//! Filesystem persistence layer.
//!
//! Execution state, context and the append-only event history live on the
//! filesystem under a configurable root (default `./.narsor`):
//!
//! ```text
//! {root}/agent-harness.json            -- durable default-harness override
//! {root}/task-egress/settings.json     -- the owner's task egress settings
//! {root}/executions/{execution_id}/
//!     state.json                  -- the serialized WorkflowExecution
//!     context.json                -- projection of the execution context
//!     pending_input.json          -- the input request an input-needed execution awaits
//!     pending_event.json          -- left by a removed `wait` step; only removed
//!     events/{sequence:08}.json   -- append-only event log
//!     artifacts/{artifact_id}/    -- files produced by actions
//!     conversations/{attempt_id}.jsonl        -- open attempt, see conversation
//!     conversations/{attempt_id}.jsonl.zst    -- closed attempt, compressed
//!     step-profile.json           -- the latest result of a `profile` step, see step_profile
//!     conductor/                  -- the conductor's chat and threads, see narsor_engine::conductor
//! {internal}/conductor/{execution_id}/   -- the conductor's state, title, annotations and pending-edits.json
//! {internal}/checkpoints/{execution_id}/ -- workspace checkpoints
//! ```
//!
//! Every write goes through [`atomic`]: a temporary file in the *same*
//! directory, `fsync`, then `rename`. A rename within a directory is atomic on
//! POSIX, so a reader never observes a half-written file and an interrupted
//! write leaves the previous version intact.

pub mod agent_harness;
pub mod atomic;
pub mod conversation;
pub mod daemon_info;
pub mod event_log;
pub mod execution_store;
pub mod lock;
pub mod paths;
pub mod pending_edits;
pub mod read_stats;
pub mod step_profile;
pub mod task_egress;
pub mod task_egress_attempts;

pub use agent_harness::{DefaultHarnessSelector, HarnessSelectionError, HarnessSelectionSnapshot};
pub use atomic::{
    cleanup_orphaned_temp_files, read_json, write_atomic, write_atomic_exclusive,
    write_atomic_with_mode, write_json_atomic, write_json_atomic_exclusive,
    write_json_atomic_with_mode,
};
pub use conversation::{
    ConversationEntry, ConversationSnapshot, ConversationSource, ConversationStore,
    ConversationWriter,
};
pub use daemon_info::{pid_is_alive, DaemonInfo};
pub use event_log::EventLog;
pub use execution_store::{ExecutionStore, PENDING_EVENT_FILE, PENDING_INPUT_FILE};
pub use paths::{
    CatalogPaths, ServerStatePaths, StatePaths, WorkPaths, AGENT_HARNESS_SELECTION_FILE,
    CONTEXT_FILE, DEFAULT_ROOT, OBSERVER_WORKER_SESSION_FILE, PENDING_EDITS_FILE,
    RUNNER_STATE_FILE, STATE_FILE, STEP_PROFILE_FILE, TASK_EGRESS_ATTEMPTS_FILE,
    TASK_EGRESS_SETTINGS_FILE, TEMP_SUFFIX,
};
pub use pending_edits::{PendingEdits, MAX_PENDING_EDITS_BYTES, PENDING_EDITS_VERSION};
pub use step_profile::{
    StepProfileEntry, StepProfileResult, MAX_STEP_PROFILE_BYTES, PROFILED_BY_CONDUCTOR,
    STEP_PROFILE_VERSION,
};
pub use task_egress::{TaskEgressError, TaskEgressSettings, TaskEgressStore};
pub use task_egress_attempts::{TaskEgressAttemptsError, TaskEgressAttemptsStore};

use std::io;
use std::path::PathBuf;
use thiserror::Error;

/// Result alias for every fallible persistence operation.
pub type Result<T> = std::result::Result<T, PersistenceError>;

/// Errors produced by the persistence layer.
///
/// Every variant names the offending path, because a persistence failure is
/// almost always diagnosed by looking at a file on disk.
#[derive(Debug, Error)]
pub enum PersistenceError {
    /// A filesystem operation failed.
    #[error("I/O error on '{path}': {source}")]
    Io {
        /// The path the operation was performed on.
        path: PathBuf,
        /// The underlying OS error.
        #[source]
        source: io::Error,
    },

    /// A file could not be parsed as the expected JSON document.
    #[error("failed to deserialize '{path}': {source}")]
    Deserialize {
        /// The file that could not be parsed.
        path: PathBuf,
        /// The underlying serde error, including line and column.
        #[source]
        source: serde_json::Error,
    },

    /// A value could not be serialized to JSON.
    #[error("failed to serialize data for '{path}': {source}")]
    Serialize {
        /// The file the value was destined for.
        path: PathBuf,
        /// The underlying serde error.
        #[source]
        source: serde_json::Error,
    },

    /// No execution directory exists for the requested identifier.
    #[error("execution '{execution_id}' not found (expected '{path}')")]
    ExecutionNotFound {
        /// The requested execution identifier.
        execution_id: String,
        /// The path that was expected to exist.
        path: PathBuf,
    },

    /// Task storage was already initialized from a different launch
    /// specification, or the offered one does not match its own digest.
    #[error("task '{task_id}' launch specification conflicts with '{path}'")]
    LaunchSpecConflict { task_id: String, path: PathBuf },

    /// An event with this sequence number is already on disk.
    ///
    /// This is never resolved by overwriting: it means the in-memory sequence
    /// counter drifted away from the log, and the existing file is the truth.
    #[error("event with sequence {sequence} already exists at '{path}'")]
    EventAlreadyExists {
        /// The sequence number that collided.
        sequence: u64,
        /// The event file that already exists.
        path: PathBuf,
    },

    /// The event log has a hole in its numbering.
    #[error("event log '{path}' is corrupt: expected sequence {expected}, found {found}")]
    SequenceGap {
        /// The event log directory.
        path: PathBuf,
        /// The sequence number that should have come next.
        expected: u64,
        /// The sequence number actually found.
        found: u64,
    },

    /// An event file's own `sequence` field disagrees with its file name.
    #[error("event file '{path}' is named for sequence {expected} but declares {declared}")]
    SequenceMismatch {
        /// The offending event file.
        path: PathBuf,
        /// The sequence number derived from the file name.
        expected: u64,
        /// The sequence number stored inside the file.
        declared: u64,
    },

    /// A file is larger than the reader accepts.
    #[error("file '{path}' has {size} bytes, more than the limit of {limit}")]
    FileTooLarge {
        /// The offending file.
        path: PathBuf,
        /// Its size in bytes.
        size: u64,
        /// The largest size the reader accepts.
        limit: u64,
    },

    /// A file declares a format version this binary does not know.
    #[error("file '{path}' has version {found}, this binary reads version {supported}")]
    UnsupportedVersion {
        /// The offending file.
        path: PathBuf,
        /// The version the file declares.
        found: u32,
        /// The version this binary writes and reads.
        supported: u32,
    },
}

impl PersistenceError {
    /// Wraps an [`io::Error`] together with the path it happened on.
    pub fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
