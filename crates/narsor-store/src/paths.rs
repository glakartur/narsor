//! Directory layout of the catalogue, of task storage and of the server's
//! own state.
//!
//! All path construction lives here so that the layout described in
//! `docs/dev/domain-model.md` §2.7 is defined exactly once.
//!
//! The roots are separate *types* rather than fields of one, because the
//! guarantee wanted is about what a consumer can reach: an [`ExecutionStore`]
//! holding [`StatePaths`] has no method that yields a workflow directory or a
//! control-plane record, and no raw root to join one out of. Sharing would
//! make the split a convention that holds until someone writes `.join("..")`.
//!
//! ```text
//! {catalog}/repositories/{id}.yaml   -- CatalogPaths: declared, shareable,
//! {catalog}/workflows/{name}.yaml                     mountable read-only
//! {catalog}/automations/{name}/…     -- automation definition and scripts
//! {catalog}/queues/{name}.yaml       -- queues served by automations
//! {catalog}/runtime/runtime-{runner,automation}.yaml -- runtime definitions
//! {catalog}/runtime/components/{name}/… -- components: definition and scripts
//! {catalog}/catalog-sets.yaml        -- registered shared catalog sets
//! {catalog}/sets/{prefix}/…          -- local copies of the shared sets
//!
//! {state}/narsor-server/…            -- ServerStatePaths: the server's own state
//!     daemon.instance.lock            -- held by the running daemon
//!     auth/…                          -- network-mode installation owner
//!     agent-harness.json              -- operator-selected default harness
//!     task-egress/settings.json       -- the owner's task egress settings:
//!                                        filter on or off, own entries
//!     orchestration/…                 -- control-plane task records, leases,
//!                                        controller identities, runner sessions
//!     observer-worker-session.json    -- digest of the latest controller-
//!                                        issued worker credential
//!     materials/…                     -- bounded task materials (U9): manifests
//!                                        and blobs, outside any workspace
//!     catalogue/instance.json         -- the identity of the instance
//!     catalogue/active.json           -- names the active catalogue version;
//!                                        the history of all versions
//!     catalogue/versions/{number}/…   -- one immutable version: manifest.json
//!                                        and files/
//!     catalogue/staging/…             -- versions that are being written
//!     observer-queues/entries/…       -- entries of observer queues (wait
//!                                        episodes of decision gates)
//!     observer-queues/automations/{queue}/{automation}/…
//!                                     -- runtime state of a catalogue (queue,
//!                                        automation) pair: runs, run errors;
//!                                        each name through `encode_segment`
//!
//! {storage}/executions/{id}/…        -- StatePaths: one task storage, written
//! {storage}/launch-specs/{task}.json    by its runner
//!
//! {work}/tasks/{id}/code/…           -- WorkPaths: local scratch, disposable
//! ```
//!
//! `server.state` and `server.work` are *roots*: every binary appends only
//! its own directory name to them ([`ServerStatePaths`] appends
//! [`SERVER_STATE_DIR`]), so no binary spells another binary's directory.
//!
//! [`ExecutionStore`]: crate::ExecutionStore

use narsor_model::domain::ExecutionId;
use std::path::{Path, PathBuf};

/// Default root, relative to the process working directory.
///
/// The default of every root a path type here is built from directly.
pub const DEFAULT_ROOT: &str = "./.narsor";

pub use narsor_shared::catalog_paths::{
    CatalogPaths, AUTOMATIONS_DIR, CATALOG_SETS_FILE, COMPONENTS_DIR, PROFILES_DIR, QUEUES_DIR,
    REPOSITORIES_DIR, RUNTIME_DIR, SETS_DIR, WORKFLOWS_DIR,
};

/// Directory holding every execution workspace, under the work root.
pub const TASKS_DIR: &str = "tasks";

/// Directory inside a task that holds the checkouts.
pub const CODE_DIR: &str = "code";

/// The server's own directory below the state root (`server.state`).
pub const SERVER_STATE_DIR: &str = "narsor-server";

/// Held by the running daemon for its whole life, inside
/// [`SERVER_STATE_DIR`].
pub const DAEMON_INSTANCE_LOCK_FILE: &str = "daemon.instance.lock";

/// Network-mode ownership records (U7, R38): the installation owner and,
/// until somebody claims it, the one-time claim code.
pub const AUTH_DIR: &str = "auth";

/// The installation owner's durable record.
pub const OWNER_FILE: &str = "owner.json";

/// The digest of the current one-time claim code.
pub const CLAIM_FILE: &str = "claim.json";

/// The current one-time claim code itself, for the operator to read (`0600`).
pub const CLAIM_CODE_FILE: &str = "claim-code";

/// Versioned durable override for the daemon's default agent harness.
///
/// This is state owned by the daemon, rather than configuration: deployments
/// may mount the configuration catalogue read-only while still allowing an
/// operator to change the live default through the API.
pub const AGENT_HARNESS_SELECTION_FILE: &str = "agent-harness.json";

/// Directory of the task egress allowlist state, inside
/// [`SERVER_STATE_DIR`].
pub const TASK_EGRESS_DIR: &str = "task-egress";

/// The owner's task egress settings (filter on or off, own entries), inside
/// [`TASK_EGRESS_DIR`]. State owned by the server, like
/// [`AGENT_HARNESS_SELECTION_FILE`]: a change needs no catalogue approval.
pub const TASK_EGRESS_SETTINGS_FILE: &str = "settings.json";

/// The blocked attempts that the task egress filters reported, merged and
/// kept for a bounded time, inside [`TASK_EGRESS_DIR`].
pub const TASK_EGRESS_ATTEMPTS_FILE: &str = "attempts.json";

/// Digest of the latest controller-issued automation worker credential.
pub const OBSERVER_WORKER_SESSION_FILE: &str = "observer-worker-session.json";

/// Directory with the digest of the latest credential of the automation
/// worker of each catalog set that brings its own automation runtime, one
/// file per set prefix.
pub const OBSERVER_WORKER_SET_SESSIONS_DIR: &str = "observer-worker-sessions";

/// Directory holding every execution, directly under the root.
pub const EXECUTIONS_DIR: &str = "executions";

/// File holding the serialized `WorkflowExecution`.
pub const STATE_FILE: &str = "state.json";

/// File holding the serialized `Context`.
pub const CONTEXT_FILE: &str = "context.json";

/// The latest result of a `profile` step, inside an execution directory.
pub const STEP_PROFILE_FILE: &str = "step-profile.json";

/// The runner's own state (pass, pause, model of the attempt, usage wait),
/// inside the readable execution directory. Written by the runner only.
pub const RUNNER_STATE_FILE: &str = "runner-state.json";

/// The name of the file that holds the variable edits queued while a pass
/// ran, inside the conductor's internal directory.
pub const PENDING_EDITS_FILE: &str = "pending-edits.json";

/// The definition an execution was started from, pinned inside its directory.
///
/// An execution is resumable from its own record alone, so the definition
/// travels with it rather than being looked up by name in a catalogue that may
/// have moved on (D31).
pub const DEFINITION_FILE: &str = "definition.yaml";

/// Directory holding the append-only event log of one execution.
pub const EVENTS_DIR: &str = "events";

/// Directory holding artifact files of one execution.
pub const ARTIFACTS_DIR: &str = "artifacts";

/// Directory holding one conversation file per action attempt (U2).
pub const CONVERSATIONS_DIR: &str = "conversations";

/// Suffix of a conversation file still being written by a live attempt.
pub const CONVERSATION_JSONL_SUFFIX: &str = ".jsonl";

/// Suffix of a conversation file whose attempt has closed.
pub const CONVERSATION_ZST_SUFFIX: &str = ".jsonl.zst";

/// Directory of the conductor's own store inside an execution (D55, KTD2).
pub const CONDUCTOR_DIR: &str = "conductor";

/// Directory of gate annotations inside the conductor's internal directory
/// (R30).
pub const CONDUCTOR_ANNOTATIONS_DIR: &str = "annotations";

/// Directory, inside the internal root, of the conductor's bookkeeping:
/// `{internal}/conductor/{execution_id}/` holds `state.json`, `title.json`
/// and `annotations/`. The chat and the thread list stay in the readable
/// `{execution}/conductor/` ([`CONDUCTOR_DIR`]).
pub const INTERNAL_CONDUCTOR_DIR: &str = "conductor";

/// Directory, inside the internal root, of the checkpoints:
/// `{internal}/checkpoints/{execution_id}/checkpoint.*`.
pub const INTERNAL_CHECKPOINTS_DIR: &str = "checkpoints";

/// Prefix of a checkpoint file or directory name.
pub const CHECKPOINT_PREFIX: &str = "checkpoint.";

/// The default name of the internal root, below the state root, for a store
/// that is not part of a task storage (tests, local tools). A task storage
/// names its own internal root ([`StatePaths::with_internal_root`]).
pub const DEFAULT_INTERNAL_DIR: &str = "internal";

/// Directory of delivered materials, beside the state root on a task storage.
pub const STORAGE_MATERIALS_DIR: &str = "materials";

/// Directory of documents left for the owner, beside the state root.
pub const STORAGE_OUTBOX_DIR: &str = "outbox";

/// Durable control-plane records (KTD1), directly under the state root.
///
/// Deliberately a sibling of [`EXECUTIONS_DIR`] rather than inside it: local
/// crash recovery (`engine::recovery`) walks `executions/` and marks an
/// interrupted action `Unknown`, and a remote task's orchestration record must
/// never be judged by that rule — only controller reconciliation knows whether
/// its workload is still alive.
pub const ORCHESTRATION_DIR: &str = "orchestration";

/// Directory of one sub-directory per orchestrated task, inside
/// [`ORCHESTRATION_DIR`].
pub const ORCHESTRATION_TASKS_DIR: &str = "tasks";

/// Directory of the archived tasks, inside [`ORCHESTRATION_DIR`]: their
/// folders in [`ORCHESTRATION_TASKS_DIR`] below it, and their headers.
pub const ORCHESTRATION_ARCHIVE_DIR: &str = "archive";

/// The list of archived tasks an older server kept, inside
/// [`ORCHESTRATION_ARCHIVE_DIR`]. A start deletes it.
pub const ARCHIVE_INDEX_FILE: &str = "index.jsonl";

/// The lock file of [`ARCHIVE_INDEX_FILE`], deleted with it.
pub const ARCHIVE_INDEX_LOCK_FILE: &str = "index.lock";

/// One empty file per archived task whose header may not be the one of
/// its committed record, inside [`ORCHESTRATION_ARCHIVE_DIR`].
pub const ARCHIVE_PENDING_DIR: &str = "pending";

/// One `YYYY-MM.jsonl` file of archived task headers per month, inside
/// [`ORCHESTRATION_ARCHIVE_DIR`].
pub const ARCHIVE_HEADERS_DIR: &str = "headers";

/// Advisory lock serializing the appends to the files in
/// [`ARCHIVE_HEADERS_DIR`]; it lies beside that folder, not in it.
pub const ARCHIVE_HEADERS_LOCK_FILE: &str = "headers.lock";

/// The orchestration record of one task.
pub const TASK_RECORD_FILE: &str = "task.json";

/// Advisory lock serializing every mutation of one task record.
pub const TASK_LOCK_FILE: &str = "task.lock";

/// The step headers of the last timeline a task's runner reported.
pub const TASK_STEPS_FILE: &str = "steps.json";

/// The name of generation `generation` of a task's history file: the event
/// links and the step ids of the last reported timeline, one JSON line per
/// append.
pub fn task_history_file_name(generation: u64) -> String {
    format!("history-{generation}.jsonl")
}

/// Advisory lock serializing task creation (identifier and queue sequence).
pub const TASKS_CREATE_LOCK_FILE: &str = "create.lock";

/// The server's one fenced controller lease (KTD3), inside
/// [`ORCHESTRATION_DIR`]. An older server kept one lease per backend in
/// `orchestration/backends/{id}/`; that directory is ignored, and the next
/// controller start takes this lease.
pub const CONTROLLER_LEASE_FILE: &str = "lease.json";

/// Advisory lock serializing acquisition and renewal of
/// [`CONTROLLER_LEASE_FILE`].
pub const CONTROLLER_LEASE_LOCK_FILE: &str = "lease.lock";

/// Advisory lock serializing the scheduling decisions of the server's one
/// queue (U10), inside [`ORCHESTRATION_DIR`].
pub const SCHEDULE_LOCK_FILE: &str = "schedule.lock";

/// Directory of one sub-directory per enrolled controller identity (R37),
/// inside [`ORCHESTRATION_DIR`].
pub const ORCHESTRATION_CONTROLLERS_DIR: &str = "controllers";

/// The record of one controller identity: credential hash,
/// revocation, heartbeat and acknowledged generations.
pub const CONTROLLER_RECORD_FILE: &str = "controller.json";

/// Advisory lock serializing mutations of one controller record.
pub const CONTROLLER_LOCK_FILE: &str = "controller.lock";

/// Directory of one-time controller enrollment codes, inside
/// [`ORCHESTRATION_DIR`].
pub const ORCHESTRATION_ENROLLMENTS_DIR: &str = "enrollments";

/// Advisory lock serializing enrollment creation and redemption.
pub const ENROLLMENTS_LOCK_FILE: &str = "enroll.lock";

/// The current runner credential of one task (KTD3), next to its record but
/// outside it, so the credential hash never travels with the record.
pub const RUNNER_SESSION_FILE: &str = "runner-session.json";
/// The file of a task's read-only runner credential.
pub const READER_SESSION_FILE: &str = "reader-session.json";

/// Directory of immutable task launch specifications on task storage.
///
/// Not inside `executions/{id}`: a directory there without a `state.json`
/// would show up in every execution listing as a broken execution.
pub const LAUNCH_SPECS_DIR: &str = "launch-specs";

/// Bounded task materials (U9), directly under the state root.
///
/// A sibling of [`ORCHESTRATION_DIR`], not inside it: material blobs are
/// opaque user bytes, and nothing that walks task records, event logs or
/// controller identities should ever come across them. Every task id is a
/// valid identifier, which never starts with `.`, so the two dot-directories
/// below can never collide with a task.
pub const MATERIALS_DIR: &str = "materials";

/// Uploads under way, one sub-directory each, inside [`MATERIALS_DIR`]. An
/// upload becomes a material only by being renamed out of here, so whatever
/// is left here after a crash is garbage.
pub const MATERIALS_STAGING_DIR: &str = ".staging";

/// Per-task advisory locks of the material store, inside [`MATERIALS_DIR`]
/// and outside the task directories, which archive deletes.
pub const MATERIALS_LOCKS_DIR: &str = ".locks";

/// The record (manifest and delivery state) of one material.
pub const MATERIAL_RECORD_FILE: &str = "material.json";

/// Directory of one material's content-addressed blobs.
pub const MATERIAL_BLOBS_DIR: &str = "blobs";

/// The runtime state of catalogue automations, inside
/// [`OBSERVER_QUEUES_DIR`]: one directory per queue, one per automation
/// inside it (see `narsor_engine::observers::store`). Not directly under the
/// state root: by default the catalogue shares that root, and its
/// `automations/` directory holds the automation definitions.
pub const AUTOMATION_STATES_DIR: &str = "automations";

/// The runtime record of one (queue, automation) pair.
pub const AUTOMATION_STATE_FILE: &str = "state.json";

/// Advisory lock serializing every mutation of one pair's record.
pub const AUTOMATION_STATE_LOCK_FILE: &str = "state.lock";

/// Directory of the execution errors of a pair's runs (failed or lost
/// runs only).
pub const AUTOMATION_ERRORS_DIR: &str = "errors";

/// The approved versions of the catalogue (`narsor_server::catalogue`).
pub const CATALOGUE_DIR: &str = "catalogue";

/// The identity the server gave itself, inside [`CATALOGUE_DIR`].
pub const CATALOGUE_INSTANCE_FILE: &str = "instance.json";

/// The pointer to the active version with the history of all versions,
/// inside [`CATALOGUE_DIR`]. Replacing it activates a version.
pub const CATALOGUE_ACTIVE_FILE: &str = "active.json";

/// One directory per kept version, by number, inside [`CATALOGUE_DIR`].
pub const CATALOGUE_VERSIONS_DIR: &str = "versions";

/// Versions that are being written, inside [`CATALOGUE_DIR`]. A version is
/// renamed out of here, so what a start finds here is garbage.
pub const CATALOGUE_STAGING_DIR: &str = "staging";

/// The runtime state of observer queues, directly under the state root
/// (see `narsor_engine::observers::store`): the queue entries, and the
/// runtime records of the (queue, automation) pairs.
pub const OBSERVER_QUEUES_DIR: &str = "observer-queues";

/// Directory of the queue entries, one file per entry, inside
/// [`OBSERVER_QUEUES_DIR`].
pub const OBSERVER_QUEUE_ENTRIES_DIR: &str = "entries";

/// Advisory lock serializing the additions and removals of queue entries,
/// inside [`OBSERVER_QUEUES_DIR`].
pub const OBSERVER_QUEUE_ENTRIES_LOCK_FILE: &str = "entries.lock";

/// Suffix of a not-yet-renamed atomic write. Never a file to read from.
pub const TEMP_SUFFIX: &str = ".tmp";

/// Number of digits in an event file name (`00000001.json`).
const SEQUENCE_WIDTH: usize = 8;

/// Resolves every path of a *task storage* below a configurable root.
///
/// Execution state: everything one runner writes while it runs a task, and
/// the launch spec it started from. Splitting the roots does not make this
/// directory safe to share — the event log's sequence counter is cached in
/// the process and pauses live in a mutex, so two processes on one root
/// still overwrite each other's events. It is separable for mounting, not
/// for sharing.
///
/// The root is configurable precisely so that tests can point it at a
/// temporary directory; nothing in this layer ever reads a global location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatePaths {
    root: PathBuf,
    internal_root: PathBuf,
}

impl StatePaths {
    /// Creates a layout rooted at `root`, with the internal root at
    /// `{root}/internal`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let internal_root = root.join(DEFAULT_INTERNAL_DIR);
        Self {
            root,
            internal_root,
        }
    }

    /// Creates a layout rooted at `root` whose internal files (conductor
    /// bookkeeping, checkpoints) live under `internal_root`, outside what
    /// the conductor may read.
    pub fn with_internal_root(root: impl Into<PathBuf>, internal_root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            internal_root: internal_root.into(),
        }
    }

    /// The root of the files only narsor reads and writes.
    pub fn internal_root(&self) -> &Path {
        &self.internal_root
    }

    /// The directories the conductor may read for one execution: the
    /// execution directory, and the `materials/` and `outbox/` directories
    /// of the task storage `storage_root`. Nothing else of the state root
    /// is readable.
    pub fn readable_paths(&self, storage_root: &Path, execution_id: &str) -> Vec<PathBuf> {
        vec![
            self.execution_dir(execution_id),
            storage_root.join(STORAGE_MATERIALS_DIR),
            storage_root.join(STORAGE_OUTBOX_DIR),
        ]
    }

    /// The state root itself.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `{root}/executions`
    pub fn executions_dir(&self) -> PathBuf {
        self.root.join(EXECUTIONS_DIR)
    }

    /// `{root}/executions/{execution_id}`
    pub fn execution_dir(&self, execution_id: &str) -> PathBuf {
        self.executions_dir().join(execution_id)
    }

    /// `{root}/executions/{execution_id}/state.json`
    pub fn state_file(&self, execution_id: &str) -> PathBuf {
        self.execution_dir(execution_id).join(STATE_FILE)
    }

    /// `{root}/executions/{execution_id}/context.json`
    pub fn context_file(&self, execution_id: &str) -> PathBuf {
        self.execution_dir(execution_id).join(CONTEXT_FILE)
    }

    /// `{root}/executions/{execution_id}/step-replies/{attempt_id}.txt`.
    pub fn step_reply_file(&self, execution_id: &str, attempt_id: &str) -> PathBuf {
        self.execution_dir(execution_id)
            .join("step-replies")
            .join(format!("{attempt_id}.txt"))
    }

    /// `{root}/executions/{execution_id}/step-profile.json`
    pub fn step_profile_file(&self, execution_id: &str) -> PathBuf {
        self.execution_dir(execution_id).join(STEP_PROFILE_FILE)
    }

    /// `{root}/executions/{execution_id}/runner-state.json`
    pub fn runner_state_file(&self, execution_id: &str) -> PathBuf {
        self.execution_dir(execution_id).join(RUNNER_STATE_FILE)
    }

    /// `{root}/launch-specs`
    pub fn launch_specs_dir(&self) -> PathBuf {
        self.root.join(LAUNCH_SPECS_DIR)
    }

    /// `{root}/launch-specs/{task_id}.json`
    pub fn task_launch_spec_file(&self, task_id: &str) -> PathBuf {
        self.launch_specs_dir().join(format!("{task_id}.json"))
    }

    /// `{internal}/checkpoints/{id}`: the checkpoints of one execution.
    pub fn checkpoints_dir(&self, execution_id: &str) -> PathBuf {
        self.internal_root
            .join(INTERNAL_CHECKPOINTS_DIR)
            .join(execution_id)
    }

    /// `{internal}/checkpoints/{id}/checkpoint.{name}.bundle`: the checkpoint
    /// of the workflow repository `name`.
    pub fn checkpoint_file(&self, execution_id: &str, repository: &str) -> PathBuf {
        self.checkpoints_dir(execution_id)
            .join(format!("{CHECKPOINT_PREFIX}{repository}.bundle"))
    }

    /// `{internal}/checkpoints/{id}/checkpoint.{name}.git`: scratch of
    /// [`Self::checkpoint_file`].
    pub fn checkpoint_scratch(&self, execution_id: &str, repository: &str) -> PathBuf {
        self.checkpoints_dir(execution_id)
            .join(format!("{CHECKPOINT_PREFIX}{repository}.git"))
    }

    /// `{state}/executions/{id}/definition.yaml`.
    pub fn definition_file(&self, execution_id: &str) -> PathBuf {
        self.execution_dir(execution_id).join(DEFINITION_FILE)
    }

    /// `{root}/executions/{execution_id}/events`
    pub fn events_dir(&self, execution_id: &str) -> PathBuf {
        self.execution_dir(execution_id).join(EVENTS_DIR)
    }

    /// `{root}/executions/{execution_id}/events/{sequence:08}.json`
    pub fn event_file(&self, execution_id: &str, sequence: u64) -> PathBuf {
        self.events_dir(execution_id)
            .join(event_file_name(sequence))
    }

    /// `{root}/executions/{execution_id}/artifacts`
    pub fn artifacts_dir(&self, execution_id: &str) -> PathBuf {
        self.execution_dir(execution_id).join(ARTIFACTS_DIR)
    }

    /// `{root}/executions/{execution_id}/artifacts/{artifact_id}`
    pub fn artifact_dir(&self, execution_id: &ExecutionId, artifact_id: &str) -> PathBuf {
        self.artifacts_dir(execution_id).join(artifact_id)
    }

    /// `{root}/executions/{execution_id}/conductor`
    ///
    /// The conductor's chat and thread list: readable by the conductor
    /// (R6). Its own bookkeeping is in [`Self::conductor_internal_dir`].
    pub fn conductor_dir(&self, execution_id: &str) -> PathBuf {
        self.execution_dir(execution_id).join(CONDUCTOR_DIR)
    }

    /// `{internal}/conductor/{execution_id}`
    ///
    /// The conductor's `state.json`, `title.json` and annotations (KTD2):
    /// written by nobody but the conductor, and not readable by it.
    pub fn conductor_internal_dir(&self, execution_id: &str) -> PathBuf {
        self.internal_root
            .join(INTERNAL_CONDUCTOR_DIR)
            .join(execution_id)
    }

    /// `{internal}/conductor/{execution_id}/pending-edits.json`
    pub fn pending_edits_file(&self, execution_id: &str) -> PathBuf {
        self.conductor_internal_dir(execution_id)
            .join(PENDING_EDITS_FILE)
    }

    /// `{internal}/conductor/{execution_id}/annotations`
    pub fn conductor_annotations_dir(&self, execution_id: &str) -> PathBuf {
        self.conductor_internal_dir(execution_id)
            .join(CONDUCTOR_ANNOTATIONS_DIR)
    }

    /// The annotations directory of a storage from before the split:
    /// `{root}/executions/{execution_id}/conductor/annotations`.
    pub fn legacy_conductor_annotations_dir(&self, execution_id: &str) -> PathBuf {
        self.conductor_dir(execution_id)
            .join(CONDUCTOR_ANNOTATIONS_DIR)
    }

    /// `{root}/executions/{execution_id}/conversations`
    ///
    /// One file per action attempt, keyed by `action_execution_id` (D24), so
    /// every attempt and every re-entry gets its own record (R4, R7).
    pub fn conversations_dir(&self, execution_id: &str) -> PathBuf {
        self.execution_dir(execution_id).join(CONVERSATIONS_DIR)
    }

    /// `{root}/executions/{execution_id}/conversations/{attempt_id}.jsonl`
    ///
    /// The plain, append-only form written while the attempt is still in
    /// flight.
    pub fn conversation_file(&self, execution_id: &str, attempt_id: &str) -> PathBuf {
        self.conversations_dir(execution_id)
            .join(conversation_jsonl_name(attempt_id))
    }

    /// `{root}/executions/{execution_id}/conversations/{attempt_id}.jsonl.zst`
    ///
    /// The compressed form a closed attempt is rewritten to (R15).
    pub fn conversation_compressed_file(&self, execution_id: &str, attempt_id: &str) -> PathBuf {
        self.conversations_dir(execution_id)
            .join(conversation_zst_name(attempt_id))
    }
}

impl AsRef<Path> for StatePaths {
    fn as_ref(&self) -> &Path {
        self.root()
    }
}

impl Default for StatePaths {
    fn default() -> Self {
        Self::new(DEFAULT_ROOT)
    }
}

// ---------------------------------------------------------------------------
// The server's own state
// ---------------------------------------------------------------------------

/// Resolves every path of `narsor-server`'s own state:
/// `{state}/narsor-server/` below the state root (`server.state`).
///
/// Constructed from the *root*, to which it appends only its own directory
/// name ([`SERVER_STATE_DIR`]): the type yields no path in another binary's
/// directory and keeps no raw root to join one out of. Control-plane task
/// records, leases, controller identities, materials, observer queues, the
/// installation owner and the daemon's instance lock live here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStatePaths {
    dir: PathBuf,
}

impl ServerStatePaths {
    /// The server's state below the state root `state_root`.
    pub fn new(state_root: impl AsRef<Path>) -> Self {
        Self {
            dir: state_root.as_ref().join(SERVER_STATE_DIR),
        }
    }

    /// `{state}/narsor-server`: the server's own directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `{state}/narsor-server/daemon.instance.lock`: held by the running daemon for its
    /// whole life, so a second daemon cannot start beside it.
    pub fn daemon_instance_lock_file(&self) -> PathBuf {
        self.dir.join(DAEMON_INSTANCE_LOCK_FILE)
    }

    /// `{state}/narsor-server/auth`
    pub fn auth_dir(&self) -> PathBuf {
        self.dir.join(AUTH_DIR)
    }

    /// `{state}/narsor-server/auth/owner.json`
    pub fn owner_file(&self) -> PathBuf {
        self.auth_dir().join(OWNER_FILE)
    }

    /// `{state}/narsor-server/auth/claim.json`
    pub fn claim_file(&self) -> PathBuf {
        self.auth_dir().join(CLAIM_FILE)
    }

    /// `{state}/narsor-server/auth/claim-code`
    pub fn claim_code_file(&self) -> PathBuf {
        self.auth_dir().join(CLAIM_CODE_FILE)
    }

    /// `{state}/narsor-server/agent-harness.json`
    pub fn agent_harness_selection_file(&self) -> PathBuf {
        self.dir.join(AGENT_HARNESS_SELECTION_FILE)
    }

    /// `{state}/narsor-server/task-egress/settings.json`
    pub fn task_egress_settings_file(&self) -> PathBuf {
        self.dir
            .join(TASK_EGRESS_DIR)
            .join(TASK_EGRESS_SETTINGS_FILE)
    }

    /// `{state}/narsor-server/task-egress/attempts.json`
    pub fn task_egress_attempts_file(&self) -> PathBuf {
        self.dir
            .join(TASK_EGRESS_DIR)
            .join(TASK_EGRESS_ATTEMPTS_FILE)
    }

    /// `{state}/narsor-server/observer-worker-session.json`
    pub fn observer_worker_session_file(&self) -> PathBuf {
        self.dir.join(OBSERVER_WORKER_SESSION_FILE)
    }

    /// `{state}/narsor-server/observer-worker-sessions`
    pub fn observer_worker_set_sessions_dir(&self) -> PathBuf {
        self.dir.join(OBSERVER_WORKER_SET_SESSIONS_DIR)
    }

    /// `{state}/narsor-server/observer-worker-sessions/{prefix}.json`
    pub fn observer_worker_set_session_file(&self, prefix: &str) -> PathBuf {
        self.observer_worker_set_sessions_dir()
            .join(format!("{prefix}.json"))
    }

    /// `{state}/narsor-server/orchestration`
    pub fn orchestration_dir(&self) -> PathBuf {
        self.dir.join(ORCHESTRATION_DIR)
    }

    /// `{state}/narsor-server/orchestration/tasks`
    pub fn orchestration_tasks_dir(&self) -> PathBuf {
        self.orchestration_dir().join(ORCHESTRATION_TASKS_DIR)
    }

    /// `{state}/narsor-server/orchestration/archive`
    pub fn orchestration_archive_dir(&self) -> PathBuf {
        self.orchestration_dir().join(ORCHESTRATION_ARCHIVE_DIR)
    }

    /// `{state}/narsor-server/orchestration/archive/tasks`
    pub fn orchestration_archived_tasks_dir(&self) -> PathBuf {
        self.orchestration_archive_dir()
            .join(ORCHESTRATION_TASKS_DIR)
    }

    /// `{state}/narsor-server/orchestration/archive/tasks/{task_id}`: the
    /// folder of an archived task, moved there from
    /// [`Self::orchestration_task_dir`].
    pub fn orchestration_archived_task_dir(&self, task_id: &str) -> PathBuf {
        self.orchestration_archived_tasks_dir().join(task_id)
    }

    /// `{state}/narsor-server/orchestration/archive/index.jsonl`
    pub fn orchestration_archive_index_file(&self) -> PathBuf {
        self.orchestration_archive_dir().join(ARCHIVE_INDEX_FILE)
    }

    /// `{state}/narsor-server/orchestration/archive/index.lock`
    pub fn orchestration_archive_index_lock_file(&self) -> PathBuf {
        self.orchestration_archive_dir()
            .join(ARCHIVE_INDEX_LOCK_FILE)
    }

    /// `{state}/narsor-server/orchestration/archive/pending`
    pub fn orchestration_archive_pending_dir(&self) -> PathBuf {
        self.orchestration_archive_dir().join(ARCHIVE_PENDING_DIR)
    }

    /// `{state}/narsor-server/orchestration/archive/headers`
    pub fn orchestration_archive_headers_dir(&self) -> PathBuf {
        self.orchestration_archive_dir().join(ARCHIVE_HEADERS_DIR)
    }

    /// `{state}/narsor-server/orchestration/archive/headers.lock`
    pub fn orchestration_archive_headers_lock_file(&self) -> PathBuf {
        self.orchestration_archive_dir()
            .join(ARCHIVE_HEADERS_LOCK_FILE)
    }

    /// `{state}/narsor-server/orchestration/tasks/create.lock`
    pub fn orchestration_create_lock_file(&self) -> PathBuf {
        self.orchestration_tasks_dir().join(TASKS_CREATE_LOCK_FILE)
    }

    /// `{state}/narsor-server/orchestration/tasks/{task_id}`
    pub fn orchestration_task_dir(&self, task_id: &str) -> PathBuf {
        self.orchestration_tasks_dir().join(task_id)
    }

    /// `{state}/narsor-server/orchestration/tasks/{task_id}/task.json`
    pub fn orchestration_task_file(&self, task_id: &str) -> PathBuf {
        self.orchestration_task_dir(task_id).join(TASK_RECORD_FILE)
    }

    /// `{state}/narsor-server/orchestration/tasks/{task_id}/task.lock`
    pub fn orchestration_task_lock_file(&self, task_id: &str) -> PathBuf {
        self.orchestration_task_dir(task_id).join(TASK_LOCK_FILE)
    }

    /// `{state}/narsor-server/orchestration/tasks/{task_id}/events`
    pub fn orchestration_task_events_dir(&self, task_id: &str) -> PathBuf {
        self.orchestration_task_dir(task_id).join(EVENTS_DIR)
    }

    /// `{state}/narsor-server/orchestration/tasks/{task_id}/events/{sequence:08}.json`
    pub fn orchestration_task_event_file(&self, task_id: &str, sequence: u64) -> PathBuf {
        self.orchestration_task_events_dir(task_id)
            .join(event_file_name(sequence))
    }

    /// `{state}/narsor-server/orchestration/lease.json`
    pub fn controller_lease_file(&self) -> PathBuf {
        self.orchestration_dir().join(CONTROLLER_LEASE_FILE)
    }

    /// `{state}/narsor-server/orchestration/lease.lock`
    pub fn controller_lease_lock_file(&self) -> PathBuf {
        self.orchestration_dir().join(CONTROLLER_LEASE_LOCK_FILE)
    }

    /// `{state}/narsor-server/orchestration/schedule.lock`
    pub fn schedule_lock_file(&self) -> PathBuf {
        self.orchestration_dir().join(SCHEDULE_LOCK_FILE)
    }

    /// `{state}/narsor-server/orchestration/tasks/{task_id}/runner-session.json`
    pub fn runner_session_file(&self, task_id: &str) -> PathBuf {
        self.orchestration_task_dir(task_id)
            .join(RUNNER_SESSION_FILE)
    }

    /// `{state}/narsor-server/orchestration/tasks/{task_id}/reader-session.json`: the
    /// credential of the task's read-only runner, apart from the session of
    /// the runner that works, so neither replaces the other.
    pub fn reader_session_file(&self, task_id: &str) -> PathBuf {
        self.orchestration_task_dir(task_id)
            .join(READER_SESSION_FILE)
    }

    /// `{state}/narsor-server/materials`
    pub fn materials_dir(&self) -> PathBuf {
        self.dir.join(MATERIALS_DIR)
    }

    /// `{state}/narsor-server/materials/.staging`
    pub fn materials_staging_dir(&self) -> PathBuf {
        self.materials_dir().join(MATERIALS_STAGING_DIR)
    }

    /// `{state}/narsor-server/materials/.locks/{task_id}.lock`
    pub fn task_materials_lock_file(&self, task_id: &str) -> PathBuf {
        self.materials_dir()
            .join(MATERIALS_LOCKS_DIR)
            .join(format!("{task_id}.lock"))
    }

    /// `{state}/narsor-server/materials/{task_id}`
    pub fn task_materials_dir(&self, task_id: &str) -> PathBuf {
        self.materials_dir().join(task_id)
    }

    /// `{state}/narsor-server/materials/{task_id}/{material_id}`
    pub fn material_dir(&self, task_id: &str, material_id: &str) -> PathBuf {
        self.task_materials_dir(task_id).join(material_id)
    }

    /// `{state}/narsor-server/materials/{task_id}/{material_id}/material.json`
    pub fn material_record_file(&self, task_id: &str, material_id: &str) -> PathBuf {
        self.material_dir(task_id, material_id)
            .join(MATERIAL_RECORD_FILE)
    }

    /// `{state}/narsor-server/materials/{task_id}/{material_id}/blobs/{sha256}`
    pub fn material_blob_file(&self, task_id: &str, material_id: &str, sha256: &str) -> PathBuf {
        self.material_dir(task_id, material_id)
            .join(MATERIAL_BLOBS_DIR)
            .join(sha256)
    }

    /// `{state}/narsor-server/observer-queues/automations`
    pub fn automation_states_dir(&self) -> PathBuf {
        self.observer_queues_dir().join(AUTOMATION_STATES_DIR)
    }

    /// `{state}/narsor-server/observer-queues/automations/{queue}`, the
    /// queue name through [`encode_segment`].
    pub fn automation_queue_dir(&self, queue: &str) -> PathBuf {
        self.automation_states_dir().join(encode_segment(queue))
    }

    /// `{state}/narsor-server/observer-queues/automations/{queue}/{automation}`,
    /// each name through [`encode_segment`].
    pub fn automation_state_dir(&self, queue: &str, automation: &str) -> PathBuf {
        self.automation_queue_dir(queue)
            .join(encode_segment(automation))
    }

    /// `{state}/narsor-server/observer-queues/automations/{queue}/{automation}/state.json`
    pub fn automation_state_file(&self, queue: &str, automation: &str) -> PathBuf {
        self.automation_state_dir(queue, automation)
            .join(AUTOMATION_STATE_FILE)
    }

    /// `{state}/narsor-server/observer-queues/automations/{queue}/{automation}/state.lock`
    pub fn automation_state_lock_file(&self, queue: &str, automation: &str) -> PathBuf {
        self.automation_state_dir(queue, automation)
            .join(AUTOMATION_STATE_LOCK_FILE)
    }

    /// `{state}/narsor-server/observer-queues/automations/{queue}/{automation}/errors`
    pub fn automation_errors_dir(&self, queue: &str, automation: &str) -> PathBuf {
        self.automation_state_dir(queue, automation)
            .join(AUTOMATION_ERRORS_DIR)
    }

    /// `{state}/narsor-server/observer-queues/automations/{queue}/{automation}/errors/{sequence:08}.json`
    pub fn automation_error_file(&self, queue: &str, automation: &str, sequence: u64) -> PathBuf {
        self.automation_errors_dir(queue, automation)
            .join(event_file_name(sequence))
    }

    /// `{state}/narsor-server/catalogue`
    pub fn catalogue_dir(&self) -> PathBuf {
        self.dir.join(CATALOGUE_DIR)
    }

    /// `{state}/narsor-server/catalogue/instance.json`
    pub fn catalogue_instance_file(&self) -> PathBuf {
        self.catalogue_dir().join(CATALOGUE_INSTANCE_FILE)
    }

    /// `{state}/narsor-server/catalogue/active.json`
    pub fn catalogue_active_file(&self) -> PathBuf {
        self.catalogue_dir().join(CATALOGUE_ACTIVE_FILE)
    }

    /// `{state}/narsor-server/catalogue/versions`
    pub fn catalogue_versions_dir(&self) -> PathBuf {
        self.catalogue_dir().join(CATALOGUE_VERSIONS_DIR)
    }

    /// `{state}/narsor-server/catalogue/staging`
    pub fn catalogue_staging_dir(&self) -> PathBuf {
        self.catalogue_dir().join(CATALOGUE_STAGING_DIR)
    }

    /// `{state}/narsor-server/observer-queues`
    pub fn observer_queues_dir(&self) -> PathBuf {
        self.dir.join(OBSERVER_QUEUES_DIR)
    }

    /// `{state}/narsor-server/observer-queues/entries`
    pub fn queue_entries_dir(&self) -> PathBuf {
        self.observer_queues_dir().join(OBSERVER_QUEUE_ENTRIES_DIR)
    }

    /// `{state}/narsor-server/observer-queues/entries/{entry_id}.json`
    pub fn queue_entry_file(&self, entry_id: &str) -> PathBuf {
        self.queue_entries_dir().join(format!("{entry_id}.json"))
    }

    /// `{state}/narsor-server/observer-queues/entries.lock`
    pub fn queue_entries_lock_file(&self) -> PathBuf {
        self.observer_queues_dir()
            .join(OBSERVER_QUEUE_ENTRIES_LOCK_FILE)
    }

    /// `{state}/narsor-server/orchestration/controllers`
    pub fn orchestration_controllers_dir(&self) -> PathBuf {
        self.orchestration_dir().join(ORCHESTRATION_CONTROLLERS_DIR)
    }

    /// `{state}/narsor-server/orchestration/controllers/{controller_id}/controller.json`
    pub fn controller_record_file(&self, controller_id: &str) -> PathBuf {
        self.orchestration_controllers_dir()
            .join(controller_id)
            .join(CONTROLLER_RECORD_FILE)
    }

    /// `{state}/narsor-server/orchestration/controllers/{controller_id}/controller.lock`
    pub fn controller_lock_file(&self, controller_id: &str) -> PathBuf {
        self.orchestration_controllers_dir()
            .join(controller_id)
            .join(CONTROLLER_LOCK_FILE)
    }

    /// `{state}/narsor-server/orchestration/enrollments`
    pub fn orchestration_enrollments_dir(&self) -> PathBuf {
        self.orchestration_dir().join(ORCHESTRATION_ENROLLMENTS_DIR)
    }

    /// `{state}/narsor-server/orchestration/enrollments/{enrollment_id}.json`
    pub fn enrollment_file(&self, enrollment_id: &str) -> PathBuf {
        self.orchestration_enrollments_dir()
            .join(format!("{enrollment_id}.json"))
    }

    /// `{state}/narsor-server/orchestration/enrollments/enroll.lock`
    pub fn enrollments_lock_file(&self) -> PathBuf {
        self.orchestration_enrollments_dir()
            .join(ENROLLMENTS_LOCK_FILE)
    }
}

// ---------------------------------------------------------------------------
// The work directory
// ---------------------------------------------------------------------------

/// Resolves every path of the per-task *work* tree below a configurable root.
///
/// Git checkouts and whatever an action writes beside them: heavy, rewritable,
/// and interesting to nobody but the process that made it. This is the root a
/// deployment gives an `emptyDir` rather than a shared volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkPaths {
    root: PathBuf,
}

impl WorkPaths {
    /// Creates a layout rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The work root itself.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `{root}/tasks`
    pub fn tasks_dir(&self) -> PathBuf {
        self.root.join(TASKS_DIR)
    }

    /// `{root}/tasks/{execution_id}` — the whole tree owned by the execution.
    pub fn task_dir(&self, execution_id: &str) -> PathBuf {
        self.tasks_dir().join(execution_id)
    }

    /// `{root}/tasks/{execution_id}/code`
    pub fn code_dir(&self, execution_id: &str) -> PathBuf {
        self.task_dir(execution_id).join(CODE_DIR)
    }

    /// `{root}/tasks/{execution_id}/code/{repository_name}`
    pub fn checkout_dir(&self, execution_id: &str, repository_name: &str) -> PathBuf {
        self.code_dir(execution_id).join(repository_name)
    }
}

impl Default for WorkPaths {
    fn default() -> Self {
        Self::new(DEFAULT_ROOT)
    }
}

/// The state path segment of a queue or automation name: the qualified
/// name `<prefix>/<name>` of a shared catalog set's item maps `/` to `+`, so
/// it stays one folder. Injective: no name or prefix holds `+` or `/`
/// otherwise. `~` is not used, because it separates the parts of a run id.
pub fn encode_segment(name: &str) -> String {
    name.replace('/', "+")
}

/// The queue or automation name of a state path segment, the inverse of
/// [`encode_segment`]. A reader that builds a name from a folder name
/// decodes it first.
pub fn decode_segment(segment: &str) -> String {
    segment.replace('+', "/")
}

/// Renders the file name of an event: zero-padded sequence plus `.json`.
pub fn event_file_name(sequence: u64) -> String {
    format!("{sequence:0width$}.json", width = SEQUENCE_WIDTH)
}

/// Parses a sequence number back out of an event file name.
///
/// Returns `None` for anything that is not a well-formed event file, including
/// leftover `.tmp` files, so that callers can simply skip foreign entries.
pub fn parse_event_file_name(file_name: &str) -> Option<u64> {
    let stem = file_name.strip_suffix(".json")?;
    if stem.len() != SEQUENCE_WIDTH || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    stem.parse().ok()
}

/// Renders the plain conversation file name for one attempt.
pub fn conversation_jsonl_name(attempt_id: &str) -> String {
    format!("{attempt_id}{CONVERSATION_JSONL_SUFFIX}")
}

/// Renders the compressed conversation file name for one attempt.
pub fn conversation_zst_name(attempt_id: &str) -> String {
    format!("{attempt_id}{CONVERSATION_ZST_SUFFIX}")
}

/// Parses the attempt id back out of a plain conversation file name.
///
/// Returns `None` for anything that is not a well-formed plain conversation
/// file, notably a `.jsonl.zst` file or a leftover `.tmp`/`.zst.tmp` one, so
/// callers can simply skip foreign entries.
pub fn parse_conversation_jsonl_name(file_name: &str) -> Option<&str> {
    file_name.strip_suffix(CONVERSATION_JSONL_SUFFIX)
}

/// Returns true when the path is a temporary file of an interrupted write.
pub fn is_temp_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(TEMP_SUFFIX))
}

/// Returns the temporary file used while writing `path` atomically.
///
/// The temporary file sits in the same directory as its target, which is what
/// makes the subsequent `rename` atomic.
///
/// This is the *shape* of an interrupted write, used to recognise and to
/// fabricate one. A writer picks its own name with [`unique_temp_path_for`];
/// the two agree on the suffix, which is all [`is_temp_file`] and the sweeper
/// care about.
pub fn temp_path_for(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(TEMP_SUFFIX);
    match path.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    }
}

/// Returns a temporary file that no concurrent write of `path` will pick too.
///
/// Deriving the temporary name from the target alone — which is what
/// [`temp_path_for`] does — is safe for one writer and unsafe for several: two
/// processes writing the same target open the *same* temporary file, so one
/// overwrites the other's bytes and one renames a file the other already moved
/// away. The first splices two documents into one, the second fails a write
/// that had every right to succeed.
///
/// The random component removes both. The suffix is unchanged, so an orphan
/// left by a crash is still recognised by [`is_temp_file`] and still swept.
pub fn unique_temp_path_for(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(format!(".{}", uuid::Uuid::new_v4()));
    name.push(TEMP_SUFFIX);
    match path.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    }
}
