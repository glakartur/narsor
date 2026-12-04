//! Durable storage of executions: `state.json`, `context.json`, artifacts.

use super::{PersistenceError, Result};
use crate::atomic::{
    cleanup_orphaned_temp_files, ensure_dir, read_json, read_json_capped, remove_file_if_exists,
    write_atomic, write_json_atomic, write_json_atomic_exclusive,
};
use crate::conversation::ConversationStore;
use crate::event_log::EventLog;
use crate::paths::{StatePaths, CHECKPOINT_PREFIX, DEFAULT_ROOT};
use crate::pending_edits::{PendingEdits, MAX_PENDING_EDITS_BYTES, PENDING_EDITS_VERSION};
use crate::step_profile::{
    StepProfileEntry, StepProfileResult, MAX_STEP_PROFILE_BYTES, STEP_PROFILE_VERSION,
};
use narsor_model::domain::{Context, ExecutionId, TaskId, TaskLaunchSpec, WorkflowExecution};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

/// File holding the input request an execution is currently waiting on.
///
/// Its presence is a hint, never the truth: the authority for "this execution
/// is waiting" is `status` in `state.json`. See `engine::actions::human` for
/// why the request lives in its own file rather than inside the execution.
pub const PENDING_INPUT_FILE: &str = "pending_input.json";

/// File that held the external event a removed `wait` step waited for.
///
/// Nothing writes it any more; an execution from an older build may still
/// have one, so a cancel or a manual transition removes it.
pub const PENDING_EVENT_FILE: &str = "pending_event.json";

/// The conductor's state file name (see `narsor_exec::conductor`).
const CONDUCTOR_STATE_NAME: &str = "state.json";

/// The conductor's generated-title file name.
const CONDUCTOR_TITLE_NAME: &str = "title.json";

/// Directory of the internal area where legacy trees wait while they are
/// stripped; `{internal}/migrating/{execution_id}/{slot}`.
const MIGRATION_STAGING_DIR: &str = "migrating";

/// The staging slot of the legacy annotations directory. Checkpoint slots
/// carry the `checkpoint.` prefix, so the two never collide.
const STAGED_ANNOTATIONS: &str = "annotations";

/// What an old-layout entry must be to be moved.
#[derive(Clone, Copy, PartialEq)]
enum EntryKind {
    File,
    Dir,
    /// A file or a directory (checkpoints are bundles or git directories).
    Any,
}

/// Moves `from` to `to` when `from` exists and `to` does not; drops `from`
/// when both exist. Returns 1 for a move or a drop, else 0.
///
/// Never follows links. An entry that is a symlink, or is not of the
/// expected `kind`, is not trusted: it is removed (the link itself, not its
/// target) with a warning, and nothing moves.
///
/// A directory is first renamed to `staged`, a private place in the internal
/// area on the same filesystem, and only then stripped of unsafe entries and
/// renamed to `to`. Nobody who writes to the readable part can change the
/// tree between the strip and the final rename. A crash leaves the tree in
/// `staged`; [`finish_staged`] completes it on the next run.
fn move_entry(from: &Path, to: &Path, staged: &Path, kind: EntryKind) -> Result<usize> {
    let Ok(meta) = fs::symlink_metadata(from) else {
        return Ok(0);
    };
    let file_type = meta.file_type();
    let expected = match kind {
        EntryKind::File => file_type.is_file(),
        EntryKind::Dir => file_type.is_dir(),
        EntryKind::Any => file_type.is_file() || file_type.is_dir(),
    };
    if !expected {
        tracing::warn!(path = %from.display(), "migration: skipped an unexpected legacy entry (symlink or wrong kind) and removed it");
        remove_path(from, &meta)?;
        return Ok(0);
    }
    if fs::symlink_metadata(to).is_ok() {
        remove_path(from, &meta)?;
        return Ok(1);
    }
    if file_type.is_dir() {
        if let Some(parent) = staged.parent() {
            ensure_dir(parent)?;
        }
        remove_staged(staged)?;
        fs::rename(from, staged).map_err(|source| PersistenceError::io(from, source))?;
        return finish_staged(staged, to);
    }
    if let Some(parent) = to.parent() {
        ensure_dir(parent)?;
    }
    fs::rename(from, to).map_err(|source| PersistenceError::io(from, source))?;
    Ok(1)
}

/// Completes a move whose tree sits in `staged`: strips it, then renames it
/// to `to`, or drops it when `to` exists. Returns 1 when `staged` existed.
fn finish_staged(staged: &Path, to: &Path) -> Result<usize> {
    let Ok(meta) = fs::symlink_metadata(staged) else {
        return Ok(0);
    };
    if !meta.file_type().is_dir() {
        remove_path(staged, &meta)?;
        return Ok(0);
    }
    if fs::symlink_metadata(to).is_ok() {
        remove_path(staged, &meta)?;
        return Ok(1);
    }
    strip_unsafe_entries(staged)?;
    if let Some(parent) = to.parent() {
        ensure_dir(parent)?;
    }
    fs::rename(staged, to).map_err(|source| PersistenceError::io(staged, source))?;
    Ok(1)
}

/// Removes whatever sits at `staged`, without following links.
fn remove_staged(staged: &Path) -> Result<()> {
    match fs::symlink_metadata(staged) {
        Ok(meta) => remove_path(staged, &meta),
        Err(_) => Ok(()),
    }
}

/// Walks the directory `dir` without following links and removes every entry
/// that is neither a regular file nor a directory (symlinks, sockets, ...),
/// and every regular file with more than one hard link (it may share its
/// data with a file outside the tree). Only the entry itself is removed,
/// never a link target.
fn strip_unsafe_entries(dir: &Path) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|source| PersistenceError::io(dir, source))?;
    for entry in entries {
        let entry = entry.map_err(|source| PersistenceError::io(dir, source))?;
        let path = entry.path();
        let meta =
            fs::symlink_metadata(&path).map_err(|source| PersistenceError::io(&path, source))?;
        let file_type = meta.file_type();
        if file_type.is_dir() {
            strip_unsafe_entries(&path)?;
        } else if !file_type.is_file() {
            tracing::warn!(path = %path.display(), "migration: removed a nested legacy entry that is not a regular file or directory");
            remove_path(&path, &meta)?;
        } else if has_other_links(&meta) {
            tracing::warn!(path = %path.display(), "migration: removed a nested legacy file with more than one hard link");
            remove_path(&path, &meta)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn has_other_links(meta: &fs::Metadata) -> bool {
    std::os::unix::fs::MetadataExt::nlink(meta) > 1
}

#[cfg(not(unix))]
fn has_other_links(_meta: &fs::Metadata) -> bool {
    false
}

/// Removes `path` without following it when it is a symlink.
fn remove_path(path: &Path, meta: &fs::Metadata) -> Result<()> {
    let result = if meta.file_type().is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    result.map_err(|source| PersistenceError::io(path, source))
}

/// Filesystem store for workflow executions.
///
/// A concrete struct rather than a trait: the engine only ever writes to the
/// filesystem, and there is nothing to substitute — the tests run against real
/// temporary directories, because the whole value of this layer lies in real
/// file operations. Introducing a trait now would add a dispatch boundary that
/// no second implementation justifies; a later unit that needs one can extract
/// it from these signatures without changing any call site.
///
/// `state.json` is the authority for an execution, including its embedded
/// `context`. `context.json` is written alongside it as a standalone
/// projection: it is what the CLI and the TUI read to show the current
/// variables, and it is the file the engine rewrites on the D10 path, where
/// only the context changed.
#[derive(Debug, Clone)]
pub struct ExecutionStore {
    paths: StatePaths,
}

impl ExecutionStore {
    /// Creates a store rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            paths: StatePaths::new(root),
        }
    }

    /// Creates a store rooted at `root` whose internal files (conductor
    /// bookkeeping, checkpoints) live under `internal_root`.
    pub fn with_internal_root(root: impl Into<PathBuf>, internal_root: impl Into<PathBuf>) -> Self {
        Self {
            paths: StatePaths::with_internal_root(root, internal_root),
        }
    }

    /// Creates a store at the default root (`./.narsor`).
    pub fn with_default_root() -> Self {
        Self::new(DEFAULT_ROOT)
    }

    /// The path layout this store uses.
    pub fn paths(&self) -> &StatePaths {
        &self.paths
    }

    /// Persists an execution: `state.json` plus the `context.json` projection.
    ///
    /// The directory structure is created on demand, so no caller ever has to
    /// `mkdir` first.
    pub fn save_execution(&self, execution: &WorkflowExecution) -> Result<()> {
        self.create_execution_dirs(&execution.id)?;
        write_json_atomic(&self.paths.context_file(&execution.id), &execution.context)?;
        write_json_atomic(&self.paths.state_file(&execution.id), execution)
    }

    /// Loads an execution from its `state.json`.
    pub fn load_execution(&self, execution_id: &str) -> Result<WorkflowExecution> {
        let path = self.paths.state_file(execution_id);
        if !path.exists() {
            return Err(PersistenceError::ExecutionNotFound {
                execution_id: execution_id.to_string(),
                path,
            });
        }
        read_json(&path)
    }

    /// Copies an immutable launch specification to task storage once (R18).
    ///
    /// `Ok(true)` means this caller initialized the storage; `Ok(false)` means
    /// an identical spec was already there — the ordinary outcome of a
    /// reconnect or a redelivered command, which must reconcile rather than
    /// bootstrap a second runner. A different spec is a hard
    /// [`PersistenceError::LaunchSpecConflict`]: task storage belongs to one
    /// launch for its whole life. The write is exclusive (`link(2)`), so two
    /// racing initializers cannot both win.
    pub fn initialize_task_launch_spec(
        &self,
        task_id: &TaskId,
        spec: &TaskLaunchSpec,
    ) -> Result<bool> {
        let path = self.paths.task_launch_spec_file(task_id.as_str());
        if !spec.digest_is_valid() {
            return Err(PersistenceError::LaunchSpecConflict {
                task_id: task_id.to_string(),
                path,
            });
        }
        if write_json_atomic_exclusive(&path, spec)? {
            return Ok(true);
        }
        let existing: TaskLaunchSpec = read_json(&path)?;
        // Full content, not only the digest: the digest is a non-cryptographic
        // integrity check (see `TaskLaunchSpec::compute_digest`).
        if existing == *spec {
            Ok(false)
        } else {
            Err(PersistenceError::LaunchSpecConflict {
                task_id: task_id.to_string(),
                path,
            })
        }
    }

    /// Replaces the task's launch specification with `spec`, atomically.
    ///
    /// The one exception to [`Self::initialize_task_launch_spec`]'s "once":
    /// a refreshed environment of the same task. The caller (the runner)
    /// has already checked that `spec` is that refresh; here only a spec
    /// whose digest does not match its content is refused, with
    /// [`PersistenceError::LaunchSpecConflict`], leaving the stored copy as
    /// it was. A reader sees either the old copy or the new one, never a
    /// partial file.
    pub fn replace_task_launch_spec(&self, task_id: &TaskId, spec: &TaskLaunchSpec) -> Result<()> {
        let path = self.paths.task_launch_spec_file(task_id.as_str());
        if !spec.digest_is_valid() {
            return Err(PersistenceError::LaunchSpecConflict {
                task_id: task_id.to_string(),
                path,
            });
        }
        write_json_atomic(&path, spec)
    }

    /// Reads the pinned launch specification of a task, or `None` when this
    /// task storage was never initialized.
    pub fn load_task_launch_spec(&self, task_id: &TaskId) -> Result<Option<TaskLaunchSpec>> {
        let path = self.paths.task_launch_spec_file(task_id.as_str());
        if !path.exists() {
            return Ok(None);
        }
        read_json(&path).map(Some)
    }

    /// Persists only `context.json`.
    ///
    /// The engine is the sole caller (D10): an action never writes the context
    /// itself.
    pub fn save_context(&self, execution_id: &str, context: &Context) -> Result<()> {
        write_json_atomic(&self.paths.context_file(execution_id), context)
    }

    /// Loads `context.json`.
    pub fn load_context(&self, execution_id: &str) -> Result<Context> {
        let path = self.paths.context_file(execution_id);
        if !path.exists() {
            return Err(PersistenceError::ExecutionNotFound {
                execution_id: execution_id.to_string(),
                path,
            });
        }
        read_json(&path)
    }

    /// `{root}/executions/{execution_id}/pending_input.json`.
    pub fn pending_input_file(&self, execution_id: &str) -> PathBuf {
        self.paths
            .execution_dir(execution_id)
            .join(PENDING_INPUT_FILE)
    }

    /// Persists the request an execution is waiting on.
    ///
    /// Generic over the record rather than typed: the pending request is an
    /// engine concept (`engine::actions::human::PendingHumanInput`) and this
    /// layer sits below the engine, so naming the type here would invert the
    /// dependency. The store's job is that the bytes land atomically.
    pub fn save_pending_input<T: Serialize>(&self, execution_id: &str, pending: &T) -> Result<()> {
        self.create_execution_dirs(execution_id)?;
        write_json_atomic(&self.pending_input_file(execution_id), pending)
    }

    /// Loads the pending request, or `None` when the execution is not waiting
    /// on one.
    ///
    /// An absent file is the ordinary case — most executions are not waiting —
    /// so it is an `Ok(None)` rather than an error.
    pub fn load_pending_input<T: DeserializeOwned>(&self, execution_id: &str) -> Result<Option<T>> {
        let path = self.pending_input_file(execution_id);
        if !path.exists() {
            return Ok(None);
        }
        read_json(&path).map(Some)
    }

    /// True when a pending request file exists for this execution.
    ///
    /// Cheap enough to call while listing every execution in the store, which
    /// is how the TUI finds the ones waiting for a person.
    pub fn has_pending_input(&self, execution_id: &str) -> bool {
        self.pending_input_file(execution_id).exists()
    }

    /// Removes the pending request. Returns whether there was one to remove.
    pub fn clear_pending_input(&self, execution_id: &str) -> Result<bool> {
        remove_file_if_exists(&self.pending_input_file(execution_id))
    }

    /// `{root}/executions/{execution_id}/pending_event.json`.
    pub fn pending_event_file(&self, execution_id: &str) -> PathBuf {
        self.paths
            .execution_dir(execution_id)
            .join(PENDING_EVENT_FILE)
    }

    /// Removes the file of an older build's `wait` step. Returns whether
    /// there was one to remove.
    pub fn clear_pending_event(&self, execution_id: &str) -> Result<bool> {
        remove_file_if_exists(&self.pending_event_file(execution_id))
    }

    /// True when an execution with this identifier is stored.
    pub fn exists(&self, execution_id: &str) -> bool {
        self.paths.state_file(execution_id).exists()
    }

    /// Lists the identifiers of all stored executions, sorted.
    ///
    /// A root that does not exist yet simply holds no executions.
    pub fn list_execution_ids(&self) -> Result<Vec<ExecutionId>> {
        let dir = self.paths.executions_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(PersistenceError::io(&dir, source)),
        };

        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| PersistenceError::io(&dir, source))?;
            if !entry.path().is_dir() {
                continue;
            }
            if let Some(id) = entry.file_name().to_str() {
                ids.push(id.to_string());
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// The event log of one execution.
    pub fn event_log(&self, execution_id: &str) -> EventLog {
        EventLog::new(self.paths.events_dir(execution_id))
    }

    /// The conversation store of one execution (U2): one file per action
    /// attempt, keyed by `action_execution_id`.
    pub fn conversation_store(&self, execution_id: &str) -> ConversationStore {
        ConversationStore::new(self.paths.clone(), execution_id)
    }

    /// Atomically stores one final agent reply before its state pointer is saved.
    pub fn write_step_reply(
        &self,
        execution_id: &str,
        attempt_id: &str,
        reply: &str,
    ) -> Result<()> {
        write_atomic(
            &self.paths.step_reply_file(execution_id, attempt_id),
            reply.as_bytes(),
        )
    }

    /// Reads a reply selected by the execution's durable attempt pointer.
    pub fn read_step_reply(&self, execution_id: &str, attempt_id: &str) -> Result<String> {
        let path = self.paths.step_reply_file(execution_id, attempt_id);
        fs::read_to_string(&path).map_err(|source| PersistenceError::io(&path, source))
    }

    /// Atomically replaces `step-profile.json` with `entries`.
    ///
    /// The whole file is replaced: an entry of an earlier write that is not in
    /// `entries` is gone, and an empty `entries` leaves an empty result. The
    /// same call after a restart writes the same file again.
    pub fn write_step_profile(
        &self,
        execution_id: &str,
        entries: &[StepProfileEntry],
    ) -> Result<()> {
        write_json_atomic(
            &self.paths.step_profile_file(execution_id),
            &StepProfileResult::new(entries.to_vec()),
        )
    }

    /// Reads `step-profile.json`; empty when no `profile` step wrote it.
    ///
    /// A damaged file, a file larger than [`MAX_STEP_PROFILE_BYTES`] and a
    /// file of another version are errors, which the caller treats as "no
    /// profile".
    pub fn read_step_profile(&self, execution_id: &str) -> Result<StepProfileResult> {
        let path = self.paths.step_profile_file(execution_id);
        let Some(result) = read_json_capped::<StepProfileResult>(&path, MAX_STEP_PROFILE_BYTES)?
        else {
            return Ok(StepProfileResult::default());
        };
        if result.version != STEP_PROFILE_VERSION {
            return Err(PersistenceError::UnsupportedVersion {
                path,
                found: result.version,
                supported: STEP_PROFILE_VERSION,
            });
        }
        Ok(result)
    }

    /// Reads the variable edits queued while a pass ran; empty when none.
    ///
    /// A damaged file, a file larger than [`MAX_PENDING_EDITS_BYTES`] and a
    /// file of another version are errors: the caller must not drop edits it
    /// cannot read.
    pub fn read_pending_edits(&self, execution_id: &str) -> Result<Option<PendingEdits>> {
        let path = self.paths.pending_edits_file(execution_id);
        let Some(edits) = read_json_capped::<PendingEdits>(&path, MAX_PENDING_EDITS_BYTES)? else {
            return Ok(None);
        };
        if edits.version != PENDING_EDITS_VERSION {
            return Err(PersistenceError::UnsupportedVersion {
                path,
                found: edits.version,
                supported: PENDING_EDITS_VERSION,
            });
        }
        Ok(Some(edits))
    }

    /// Atomically replaces the file of queued variable edits.
    pub fn write_pending_edits(&self, execution_id: &str, edits: &PendingEdits) -> Result<()> {
        write_json_atomic(&self.paths.pending_edits_file(execution_id), edits)
    }

    /// Removes the file of queued variable edits; no error when it is gone.
    pub fn remove_pending_edits(&self, execution_id: &str) -> Result<()> {
        remove_file_if_exists(&self.paths.pending_edits_file(execution_id)).map(|_| ())
    }

    /// Creates and returns the directory for one artifact of an execution.
    pub fn artifact_dir(&self, execution_id: &ExecutionId, artifact_id: &str) -> Result<PathBuf> {
        let dir = self.paths.artifact_dir(execution_id, artifact_id);
        ensure_dir(&dir)?;
        Ok(dir)
    }

    /// Creates the full directory structure of one execution.
    pub fn create_execution_dirs(&self, execution_id: &str) -> Result<()> {
        ensure_dir(&self.paths.execution_dir(execution_id))?;
        ensure_dir(&self.paths.events_dir(execution_id))?;
        ensure_dir(&self.paths.artifacts_dir(execution_id))
    }

    /// Removes every orphaned `.tmp` file below the root.
    ///
    /// Call this once at startup: such a file is the trace of a crash between a
    /// write and its rename, never data to recover. It is deliberately explicit
    /// rather than implicit in every read, so that a read never mutates the
    /// store and a diagnosing operator can inspect the leftovers first.
    ///
    /// Returns the paths that were removed.
    pub fn cleanup_orphaned_temp_files(&self) -> Result<Vec<PathBuf>> {
        let mut removed = cleanup_orphaned_temp_files(&self.paths.launch_specs_dir())?;
        for execution_id in self.list_execution_ids()? {
            removed.extend(cleanup_orphaned_temp_files(
                &self.paths.execution_dir(&execution_id),
            )?);
            removed.extend(cleanup_orphaned_temp_files(
                &self.paths.events_dir(&execution_id),
            )?);
            removed.extend(cleanup_orphaned_temp_files(
                &self.paths.artifacts_dir(&execution_id),
            )?);
            // A `.jsonl.zst.tmp` compression temp file ends in the same
            // generic `.tmp` suffix (its name never collides with a real
            // target, so the generic sweep is exactly right for it too), so
            // no separate rule is needed here — only the directory itself
            // has to be included in the sweep.
            removed.extend(cleanup_orphaned_temp_files(
                &self.paths.conversations_dir(&execution_id),
            )?);
            removed.extend(cleanup_orphaned_temp_files(
                &self.paths.conductor_dir(&execution_id),
            )?);
            removed.extend(cleanup_orphaned_temp_files(
                &self.paths.conductor_internal_dir(&execution_id),
            )?);
            removed.extend(cleanup_orphaned_temp_files(
                &self.paths.conductor_annotations_dir(&execution_id),
            )?);
        }
        Ok(removed)
    }

    /// Moves the internal files of a storage with the old layout out of the
    /// execution directories: the conductor's `state.json`, `title.json`
    /// and `annotations/`, and every `checkpoint.*` entry. Returns how many
    /// entries moved.
    ///
    /// Idempotent and safe to repeat after a stop halfway: each entry moves
    /// on its own, and only while the old path exists. Where the new path
    /// exists too, it is the newer one: the old entry is dropped, so that
    /// nothing internal stays in the readable part. Call this at start-up,
    /// before anything reads or writes the conductor's files or checkpoints.
    pub fn migrate_internal_layout(&self) -> Result<usize> {
        let mut moved = 0;
        for execution_id in self.list_execution_ids()? {
            let execution_dir = self.paths.execution_dir(&execution_id);
            let real_dir = fs::symlink_metadata(&execution_dir)
                .map(|meta| meta.file_type().is_dir())
                .unwrap_or(false);
            if !real_dir {
                tracing::warn!(path = %execution_dir.display(), "migration: skipped an execution directory that is not a real directory");
                continue;
            }
            let staging = self
                .paths
                .internal_root()
                .join(MIGRATION_STAGING_DIR)
                .join(&execution_id);
            let checkpoints = self.paths.checkpoints_dir(&execution_id);
            // A crash left trees here: finish those moves first.
            if let Ok(leftovers) = fs::read_dir(&staging) {
                for leftover in leftovers.flatten() {
                    let name = leftover.file_name();
                    let target = if name == STAGED_ANNOTATIONS {
                        self.paths.conductor_annotations_dir(&execution_id)
                    } else {
                        checkpoints.join(&name)
                    };
                    moved += finish_staged(&leftover.path(), &target)?;
                }
            }
            let old_conductor = self.paths.conductor_dir(&execution_id);
            let new_conductor = self.paths.conductor_internal_dir(&execution_id);
            let conductor_is_link = fs::symlink_metadata(&old_conductor)
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false);
            if conductor_is_link {
                tracing::warn!(path = %old_conductor.display(), "migration: skipped a conductor directory that is a symlink");
            } else {
                for name in [CONDUCTOR_STATE_NAME, CONDUCTOR_TITLE_NAME] {
                    moved += move_entry(
                        &old_conductor.join(name),
                        &new_conductor.join(name),
                        &staging.join(name),
                        EntryKind::File,
                    )?;
                }
                moved += move_entry(
                    &self.paths.legacy_conductor_annotations_dir(&execution_id),
                    &self.paths.conductor_annotations_dir(&execution_id),
                    &staging.join(STAGED_ANNOTATIONS),
                    EntryKind::Dir,
                )?;
            }

            for entry in fs::read_dir(&execution_dir)
                .map_err(|source| PersistenceError::io(&execution_dir, source))?
            {
                let entry = entry.map_err(|source| PersistenceError::io(&execution_dir, source))?;
                let name = entry.file_name();
                if name.to_string_lossy().starts_with(CHECKPOINT_PREFIX) {
                    moved += move_entry(
                        &entry.path(),
                        &checkpoints.join(&name),
                        &staging.join(&name),
                        EntryKind::Any,
                    )?;
                }
            }
        }
        Ok(moved)
    }

    /// The directory holding one execution.
    pub fn execution_dir(&self, execution_id: &str) -> PathBuf {
        self.paths.execution_dir(execution_id)
    }
}

impl Default for ExecutionStore {
    fn default() -> Self {
        Self::with_default_root()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    /// A temporary root that deletes itself when it goes out of scope.
    struct TempRoot {
        path: PathBuf,
    }

    impl TempRoot {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("narsor-execution-store-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).expect("create temp root");
            Self { path }
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    const EXECUTION: &str = "exec-1";

    fn store(root: &TempRoot) -> ExecutionStore {
        let store = ExecutionStore::new(&root.path);
        store.create_execution_dirs(EXECUTION).expect("create dirs");
        store
    }

    fn entry(step: &str, model: Option<&str>, effort: Option<&str>) -> StepProfileEntry {
        StepProfileEntry {
            step_id: step.to_string(),
            model: model.map(str::to_string),
            effort: effort.map(str::to_string),
            rationale: format!("why {step}"),
            requested_model: model.map(str::to_string),
            requested_effort: effort.map(str::to_string),
            profiled_by: "profile".to_string(),
            decided_at: Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap(),
        }
    }

    #[test]
    fn step_profile_round_trips_with_rationale_and_requested_values() {
        let root = TempRoot::new();
        let store = store(&root);
        let mut clamped = entry("implement", Some("strong"), Some("high"));
        clamped.requested_model = Some("strongest".to_string());
        let entries = vec![clamped, entry("review", None, Some("low"))];

        store.write_step_profile(EXECUTION, &entries).unwrap();
        let result = store.read_step_profile(EXECUTION).unwrap();

        assert_eq!(result.version, STEP_PROFILE_VERSION);
        assert_eq!(result.entries, entries);
        let implement = result.lookup("implement").unwrap();
        assert_eq!(implement.rationale, "why implement");
        assert_eq!(implement.requested_model.as_deref(), Some("strongest"));
        assert_eq!(implement.model.as_deref(), Some("strong"));
        assert_eq!(result.lookup("review").unwrap().model, None);
    }

    #[test]
    fn second_step_profile_write_replaces_the_first() {
        let root = TempRoot::new();
        let store = store(&root);
        store
            .write_step_profile(
                EXECUTION,
                &[
                    entry("implement", Some("strong"), None),
                    entry("review", None, Some("low")),
                ],
            )
            .unwrap();

        let second = vec![entry("implement", None, Some("medium"))];
        store.write_step_profile(EXECUTION, &second).unwrap();
        let result = store.read_step_profile(EXECUTION).unwrap();

        assert_eq!(result.entries, second);
        assert!(result.lookup("review").is_none());
    }

    #[test]
    fn missing_step_profile_reads_as_empty() {
        let root = TempRoot::new();
        let store = store(&root);

        let result = store.read_step_profile(EXECUTION).unwrap();

        assert_eq!(result, StepProfileResult::default());
        assert!(result.entries.is_empty());
    }

    #[test]
    fn corrupt_step_profile_is_an_error() {
        let root = TempRoot::new();
        let store = store(&root);
        fs::write(store.paths().step_profile_file(EXECUTION), b"{ not json").unwrap();

        let error = store.read_step_profile(EXECUTION).unwrap_err();

        assert!(matches!(error, PersistenceError::Deserialize { .. }));
    }

    #[test]
    fn oversized_step_profile_is_an_error() {
        let root = TempRoot::new();
        let store = store(&root);
        let size = usize::try_from(MAX_STEP_PROFILE_BYTES).unwrap() + 1;
        fs::write(store.paths().step_profile_file(EXECUTION), vec![b' '; size]).unwrap();

        let error = store.read_step_profile(EXECUTION).unwrap_err();

        assert!(matches!(
            error,
            PersistenceError::FileTooLarge { limit, .. } if limit == MAX_STEP_PROFILE_BYTES
        ));
    }

    #[test]
    fn step_profile_of_an_unknown_version_is_an_error() {
        let root = TempRoot::new();
        let store = store(&root);
        fs::write(
            store.paths().step_profile_file(EXECUTION),
            br#"{"version": 2, "entries": []}"#,
        )
        .unwrap();

        let error = store.read_step_profile(EXECUTION).unwrap_err();

        assert!(matches!(
            error,
            PersistenceError::UnsupportedVersion { found: 2, .. }
        ));
    }

    fn launch_spec(harness: &str) -> TaskLaunchSpec {
        use narsor_model::domain::{ResolvedEnvironment, ResourceProfile, TaskWorkspace};
        TaskLaunchSpec::new(
            "flow",
            1,
            serde_json::json!({}),
            TaskWorkspace::none(),
            ResolvedEnvironment::harness_only(harness),
            ResourceProfile::new(1000, 2048),
        )
    }

    /// A refreshed spec replaces the copy that `initialize` would refuse to
    /// overwrite; a spec whose digest does not match its content is refused
    /// and the copy stays as it was.
    #[test]
    fn a_launch_spec_is_replaced_only_by_a_spec_with_a_valid_digest() {
        let root = TempRoot::new();
        let store = ExecutionStore::new(&root.path);
        let task = TaskId::parse("task-1").unwrap();
        let old = launch_spec("claude-code");
        let new = launch_spec("codex");
        store.initialize_task_launch_spec(&task, &old).unwrap();
        let mut forged = new.clone();
        forged.inputs = serde_json::json!({"injected": true});

        let refused = store.replace_task_launch_spec(&task, &forged).unwrap_err();
        assert!(matches!(
            refused,
            PersistenceError::LaunchSpecConflict { .. }
        ));
        assert_eq!(store.load_task_launch_spec(&task).unwrap(), Some(old));

        store.replace_task_launch_spec(&task, &new).unwrap();
        assert_eq!(store.load_task_launch_spec(&task).unwrap(), Some(new));
    }

    #[cfg(unix)]
    #[test]
    fn migration_neither_moves_nor_follows_symlinked_legacy_entries() {
        let root = TempRoot::new();
        let store = store(&root);
        let secret = root.path.join("secret");
        fs::create_dir_all(&secret).unwrap();
        fs::write(secret.join("keep.json"), "{}").unwrap();
        let dir = store.execution_dir(EXECUTION);
        let checkpoint = dir.join(format!("{CHECKPOINT_PREFIX}repo.git"));
        std::os::unix::fs::symlink(&secret, &checkpoint).unwrap();
        let annotations = store.paths().legacy_conductor_annotations_dir(EXECUTION);
        ensure_dir(annotations.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&secret, &annotations).unwrap();

        let moved = store.migrate_internal_layout().unwrap();

        assert_eq!(moved, 0);
        assert!(fs::symlink_metadata(&checkpoint).is_err());
        assert!(fs::symlink_metadata(&annotations).is_err());
        assert!(!store.paths().checkpoints_dir(EXECUTION).exists());
        assert!(!store.paths().conductor_annotations_dir(EXECUTION).exists());
        assert!(secret.join("keep.json").exists(), "target must stay intact");
    }

    #[cfg(unix)]
    #[test]
    fn migration_removes_nested_symlinks_and_skips_a_symlinked_conductor() {
        let root = TempRoot::new();
        let store = store(&root);
        let secret = root.path.join("secret");
        fs::create_dir_all(&secret).unwrap();
        fs::write(secret.join("keep.json"), "{}").unwrap();

        // Nested link inside a legacy annotations directory.
        let annotations = store.paths().legacy_conductor_annotations_dir(EXECUTION);
        let nested = annotations.join("sub");
        fs::create_dir_all(&nested).unwrap();
        fs::write(annotations.join("gate.json"), "{}").unwrap();
        std::os::unix::fs::symlink(&secret, nested.join("link")).unwrap();
        std::os::unix::fs::symlink(secret.join("keep.json"), annotations.join("f.json")).unwrap();

        assert_eq!(store.migrate_internal_layout().unwrap(), 1);

        let moved = store.paths().conductor_annotations_dir(EXECUTION);
        assert!(moved.join("gate.json").exists());
        assert!(fs::symlink_metadata(moved.join("sub/link")).is_err());
        assert!(fs::symlink_metadata(moved.join("f.json")).is_err());
        assert!(secret.join("keep.json").exists(), "target must stay intact");

        // A symlinked conductor directory: nothing moves, not even annotations.
        let other = TempRoot::new();
        let store = self::store(&other);
        let real = other.path.join("real-conductor");
        fs::create_dir_all(real.join("annotations")).unwrap();
        fs::write(real.join("state.json"), "{}").unwrap();
        fs::write(real.join("annotations/gate.json"), "{}").unwrap();
        let conductor = store.paths().conductor_dir(EXECUTION);
        let _ = fs::remove_dir_all(&conductor);
        std::os::unix::fs::symlink(&real, &conductor).unwrap();

        assert_eq!(store.migrate_internal_layout().unwrap(), 0);
        assert!(real.join("state.json").exists());
        assert!(real.join("annotations/gate.json").exists());
        assert!(!store.paths().conductor_annotations_dir(EXECUTION).exists());
    }

    #[cfg(unix)]
    #[test]
    fn migration_removes_hard_linked_files_and_finishes_a_staged_leftover() {
        let root = TempRoot::new();
        let store = store(&root);
        let outside = root.path.join("outside.txt");
        fs::write(&outside, "secret").unwrap();
        let annotations = store.paths().legacy_conductor_annotations_dir(EXECUTION);
        fs::create_dir_all(&annotations).unwrap();
        fs::write(annotations.join("gate.json"), "{}").unwrap();
        fs::hard_link(&outside, annotations.join("linked.json")).unwrap();

        // A crash after the first rename left a checkpoint tree in staging.
        let staged = store
            .paths()
            .internal_root()
            .join(MIGRATION_STAGING_DIR)
            .join(EXECUTION)
            .join(format!("{CHECKPOINT_PREFIX}repo.git"));
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("HEAD"), "ref").unwrap();

        store.migrate_internal_layout().unwrap();
        assert_eq!(store.migrate_internal_layout().unwrap(), 0);

        let moved = store.paths().conductor_annotations_dir(EXECUTION);
        assert!(moved.join("gate.json").exists());
        assert!(!moved.join("linked.json").exists());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "secret");
        let checkpoint = store
            .paths()
            .checkpoints_dir(EXECUTION)
            .join(format!("{CHECKPOINT_PREFIX}repo.git"));
        assert!(checkpoint.join("HEAD").exists());
        assert!(!staged.exists());
    }
}
