//! The conductor's own durable record of one execution (KTD2).
//!
//! ```text
//! {state}/executions/{execution_id}/conductor/        -- readable by the conductor
//!     chat.jsonl                    -- one ChatEntry per line, append-only
//!     threads.json                  -- the chat threads, versioned, atomic
//! {internal}/conductor/{execution_id}/                -- internal, never readable by it
//!     state.json                    -- ConductorState, versioned, atomic
//!     annotations/{key}.json        -- Annotation of one human gate (R30)
//!     title.json                    -- the title the conductor gave the task
//! ```
//!
//! # Old layout
//!
//! A storage from before the split keeps `state.json`, `title.json` and
//! `annotations/` in the readable directory. The runner moves them at
//! start-up ([`crate::persistence::ExecutionStore::migrate_internal_layout`]).
//! Every read here falls back to the old path while the new one is missing,
//! so a reader that cannot move anything (a read-only mount) still sees
//! them. Writes always go to the new path.
//!
//! # Why beside the execution, not inside its `state.json`
//!
//! The execution's own `state.json` is written only by the engine pass that
//! holds the claim, and that pass keeps the whole `WorkflowExecution` in
//! memory and saves it whole: anything written next to it by someone else
//! is lost at the pass's next save. The conductor works while no pass runs
//! (advisory invocations, KTD10) and while one does (F1), so it keeps its
//! state in files nobody else writes.
//!
//! It lives under the *state* root, next to the event log, rather than in
//! the task's work tree: the work tree is disposable scratch that the
//! workspace sweep deletes once an execution finishes, and the chat history
//! is meant to outlive that (R26).
//!
//! # Concurrency
//!
//! Every write goes through the execution's one actor
//! ([`crate::conductor::ConductorActor`]), which serializes them; this type
//! itself holds no lock. Reads are safe from anywhere: `state.json` is
//! replaced atomically, and a reader of `chat.jsonl` ignores a last line that
//! is not yet complete.
//!
//! # Old executions
//!
//! An execution from before the conductor existed has no `conductor/`
//! directory. That is an empty state, not an error: every read answers
//! with the default, and the directory is created by the first write.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::conductor::response::ProposedAction;
use crate::domain::{
    ConductorDecisionKind, ConductorPurpose, ConductorTrigger, Confidence, ExecutionId,
};
use crate::engine::RejectedAnswer;
use crate::persistence::atomic::ensure_dir;
use crate::persistence::{read_json, write_json_atomic, PersistenceError, Result, StatePaths};

/// The conductor's state file, inside its directory
/// ([`StatePaths::conductor_dir`]).
pub const CONDUCTOR_STATE_FILE: &str = "state.json";

/// The conductor's chat history, inside its directory.
pub const CHAT_FILE: &str = "chat.jsonl";

/// The file holding the title the conductor generated.
pub const TITLE_FILE: &str = "title.json";

/// The version of `state.json` this binary writes and reads.
pub const CONDUCTOR_STATE_VERSION: u32 = 1;

/// The chat threads of the execution, inside its directory.
pub const THREADS_FILE: &str = "threads.json";

/// The version of `threads.json` this binary writes and reads.
pub const THREADS_VERSION: u32 = 1;

/// The main thread's id and the title rule are part of the wire contract:
/// clients name the main thread and title a thread they start before the
/// runner lists it.
pub use narsor_protocol::controller::{thread_title, MAIN_THREAD_ID, THREAD_TITLE_CHARS};

/// Everything the conductor keeps about one execution between invocations.
///
/// Every field is `#[serde(default)]`, so later units can add to it without
/// a version bump; the version only moves for a change an older binary
/// would misread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConductorState {
    /// The format of this file; see [`CONDUCTOR_STATE_VERSION`].
    pub version: u32,

    /// The invocation under way, if one is: written before the conductor
    /// is invoked and cleared when it ends, so a restart knows it was
    /// interrupted (the daemon restart matrix).
    #[serde(default)]
    pub pending: Option<PendingInvocation>,

    /// Requests waiting their turn, in the order they were accepted — every
    /// kind but chat, whose requests are the unanswered messages of
    /// `chat.jsonl` (KTD11).
    #[serde(default)]
    pub queue: Vec<QueuedRequest>,

    /// How many times the conductor was invoked for an automatic trigger,
    /// per episode (R24). Counted *before* each invocation, so an attempt a
    /// restart cut short still counts.
    #[serde(default)]
    pub invocation_attempts: BTreeMap<String, u32>,

    /// The episodes whose one retry of a failed step was used (R21, KTD14).
    #[serde(default)]
    pub used_retries: BTreeSet<String>,

    /// Decisions saved before they were applied (KTD13): a restart applies
    /// them instead of asking the conductor again.
    #[serde(default)]
    pub unapplied_decisions: Vec<SavedDecision>,

    /// What the conductor concluded about the latest failed step it took up
    /// (F3). It is the operator's problem while the execution is still
    /// failed on the same attempt (KTD4).
    #[serde(default)]
    pub failure: Option<FailureReport>,
}

impl Default for ConductorState {
    fn default() -> Self {
        Self {
            version: CONDUCTOR_STATE_VERSION,
            pending: None,
            queue: Vec::new(),
            invocation_attempts: BTreeMap::new(),
            used_retries: BTreeSet::new(),
            unapplied_decisions: Vec::new(),
            failure: None,
        }
    }
}

impl ConductorState {
    /// The number of invocations already counted for `episode`.
    pub fn attempts(&self, episode: &str) -> u32 {
        self.invocation_attempts.get(episode).copied().unwrap_or(0)
    }

    /// Whether the one retry of `episode` was used.
    pub fn retry_used(&self, episode: &str) -> bool {
        self.used_retries.contains(episode)
    }
}

/// The marker of an invocation under way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingInvocation {
    /// The invocation, as `ConductorStarted` names it.
    pub invocation_id: String,
    /// The request it serves.
    pub request: QueuedRequest,
    /// When it started.
    pub started_at: DateTime<Utc>,
}

/// One request for the conductor, as it waits in the queue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedRequest {
    /// The request itself; for chat, the id of the message it answers.
    pub request_id: String,
    /// What asked.
    pub trigger: ConductorTrigger,
    /// What the conductor is to do.
    pub purpose: ConductorPurpose,
    /// The episode it is about (KTD9), when it is about one.
    #[serde(default)]
    pub episode: Option<String>,
    /// Whatever the trigger passes on (the failed state, the gate's
    /// request, ...), for the invocation to read.
    #[serde(default)]
    pub payload: Value,
    /// When the request was accepted.
    pub queued_at: DateTime<Utc>,
}

impl QueuedRequest {
    /// A new request with a fresh id.
    pub fn new(trigger: ConductorTrigger, purpose: ConductorPurpose) -> Self {
        Self {
            request_id: Uuid::new_v4().to_string(),
            trigger,
            purpose,
            episode: None,
            payload: Value::Null,
            queued_at: Utc::now(),
        }
    }

    /// The same request, about `episode`.
    pub fn with_episode(mut self, episode: impl Into<String>) -> Self {
        self.episode = Some(episode.into());
        self
    }

    /// The same request, carrying `payload`.
    pub fn with_payload(mut self, payload: Value) -> Self {
        self.payload = payload;
        self
    }

    /// The request that answers the operator's chat message `entry`.
    pub fn for_chat(entry: &ChatEntry) -> Self {
        Self {
            request_id: entry.id.clone(),
            trigger: ConductorTrigger::Chat,
            purpose: ConductorPurpose::ReplyToChat,
            episode: None,
            payload: Value::Null,
            queued_at: entry.at,
        }
    }
}

/// A decision of the conductor, saved before it is applied (KTD13).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedDecision {
    /// The decision's id, as `ConductorDecision` names it.
    pub decision_id: String,
    /// What was decided.
    pub kind: ConductorDecisionKind,
    /// The episode it belongs to.
    #[serde(default)]
    pub episode: Option<String>,
    /// The state it is about.
    #[serde(default)]
    pub state_id: Option<String>,
    /// The output label chosen, if one was.
    #[serde(default)]
    pub output_label: Option<String>,
    /// The step's artifacts the conductor supplied, name → path.
    #[serde(default)]
    pub artifacts: BTreeMap<String, String>,
    /// The step's `variables` the conductor supplied.
    #[serde(default)]
    pub variables: Value,
    /// How sure it was.
    #[serde(default)]
    pub confidence: Confidence,
    /// Why.
    #[serde(default)]
    pub rationale: Option<String>,
    /// The execution's context before the decision, to restore on undo.
    #[serde(default)]
    pub context_before: Value,
    /// The agent's answers without a label the decision settled, oldest
    /// first: an undo raises the problem again with them (KTD13).
    #[serde(default)]
    pub answers: Vec<RejectedAnswer>,
    /// Why the step had no label, for the problem an undo raises again.
    #[serde(default)]
    pub reason: Option<String>,
    /// The step's reply from the answers (R3), for the problem an undo
    /// raises again.
    #[serde(default)]
    pub reply: Option<String>,
    /// The execution's entry counts (R10) before the decision, to restore
    /// on undo: its transition counted an entry into the target.
    #[serde(default)]
    pub state_entries_before: Value,
    /// The steps' entries, attempts and `local.*` values (KTD8) before the
    /// decision, to restore on undo: it recorded an attempt.
    #[serde(default)]
    pub step_memory_before: Value,
    /// When it was saved.
    pub saved_at: DateTime<Utc>,
}

/// What the conductor concluded about one failed step (F3, U11).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FailureReport {
    /// The failure it is about: its last failed attempt (KTD9).
    pub key: String,
    /// The failure's episode, the entry into the state (KTD14).
    pub episode: String,
    /// The state that failed.
    pub state_id: String,
    /// What the problem says: the diagnosis, or the raw error.
    pub reason: String,
    /// How the conductor concluded.
    pub outcome: FailureOutcome,
    /// When.
    pub concluded_at: DateTime<Utc>,
}

impl FailureReport {
    /// Whether the report leaves a problem for the operator (KTD4) — every
    /// outcome but the conductor's own retry.
    pub fn is_problem(&self) -> bool {
        !matches!(self.outcome, FailureOutcome::Retried { .. })
    }
}

/// How the conductor concluded about a failed step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FailureOutcome {
    /// It diagnosed the failure, and proposed what to do (R22).
    Diagnosed {
        /// What went wrong, as it sees it.
        diagnosis: String,
        /// What it proposes, for the operator to confirm (R28).
        #[serde(default)]
        proposals: Vec<ProposedAction>,
    },
    /// It restarted the step once, with `note` (R21).
    Retried {
        /// The note the restarted step was given.
        note: String,
    },
    /// It could not diagnose it (R24): the operator gets the raw error.
    Unanswered {
        /// Why.
        error: String,
    },
}

/// Who wrote a chat entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatAuthor {
    /// A person, through the API.
    Operator,
    /// The conductor.
    Conductor,
}

/// What a chat entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatEntryKind {
    /// Something the operator or the conductor said.
    Message,
    /// The conductor could not answer (KTD12): the entry says why, and that
    /// is all that happens.
    Error,
    /// A decision the conductor took (R31).
    Decision,
    /// A proposal waiting for the operator's confirmation (R28).
    Proposal,
    /// One operation the conductor called on the task, executed or
    /// refused (R18). The `payload` says what changed.
    Operation,
    /// A remark of the runner to the operator, such as "a new session
    /// started".
    Notice,
    /// A kind this version does not know, written by a newer one. It is
    /// read and shown as a plain line, never written.
    #[serde(other)]
    Unknown,
}

/// One line of `chat.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatEntry {
    /// The entry's own id.
    pub id: String,
    /// Its position in the history, from 1, in the order it was accepted.
    pub sequence: u64,
    /// When it was written.
    pub at: DateTime<Utc>,
    /// Who wrote it.
    pub author: ChatAuthor,
    /// What it is.
    pub kind: ChatEntryKind,
    /// Its text.
    pub text: String,
    /// The operator message this entry answers, if it answers one.
    #[serde(default)]
    pub in_reply_to: Option<String>,
    /// Structured content of a decision or a proposal.
    #[serde(default)]
    pub payload: Option<Value>,
    /// The thread it belongs to; none means the main thread
    /// ([`MAIN_THREAD_ID`]), as for every entry written before threads
    /// existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

impl ChatEntry {
    /// An entry not yet written: its sequence is assigned by
    /// [`ConductorStore::append_chat`].
    pub fn new(author: ChatAuthor, kind: ChatEntryKind, text: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            sequence: 0,
            at: Utc::now(),
            author,
            kind,
            text: text.into(),
            in_reply_to: None,
            payload: None,
            thread_id: None,
        }
    }

    /// The same entry, as an answer to `message_id`.
    pub fn replying_to(mut self, message_id: impl Into<String>) -> Self {
        self.in_reply_to = Some(message_id.into());
        self
    }

    /// The same entry, in the thread `thread_id`. The main thread is
    /// written without an id, as entries were before threads existed.
    pub fn in_thread(mut self, thread_id: &str) -> Self {
        self.thread_id = (thread_id != MAIN_THREAD_ID).then(|| thread_id.to_string());
        self
    }

    /// The id of the thread this entry belongs to.
    pub fn thread(&self) -> &str {
        self.thread_id.as_deref().unwrap_or(MAIN_THREAD_ID)
    }

    /// Whether this is a message from the operator the conductor owes an
    /// answer to.
    pub fn asks_for_reply(&self) -> bool {
        self.author == ChatAuthor::Operator && self.kind == ChatEntryKind::Message
    }
}

/// The conductor's summary of one `human` gate (R30).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Annotation {
    /// The pending input it annotates (its episode key).
    pub key: String,
    /// The summary.
    pub summary: String,
    /// The answer the conductor would give, if it would give one.
    #[serde(default)]
    pub recommendation: Option<String>,
    /// When it was written.
    pub created_at: DateTime<Utc>,
}

/// One conversation of the operator with the conductor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatThread {
    /// Its id; [`MAIN_THREAD_ID`] for the main thread.
    pub id: String,
    /// The start of its first message ([`thread_title`]); empty until that
    /// message is written.
    #[serde(default)]
    pub title: String,
    /// When it was created.
    pub created_at: DateTime<Utc>,
    /// The harness session the conductor continues the thread in, once it
    /// answered in it.
    #[serde(default)]
    pub session_id: Option<String>,
}

impl ChatThread {
    pub(super) fn new(id: impl Into<String>, created_at: DateTime<Utc>) -> Self {
        Self {
            id: id.into(),
            title: String::new(),
            created_at,
            session_id: None,
        }
    }

    /// Whether this is the main thread.
    pub fn is_main(&self) -> bool {
        self.id == MAIN_THREAD_ID
    }
}

/// What `threads.json` holds.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ThreadsFile {
    version: u32,
    #[serde(default)]
    threads: Vec<ChatThread>,
}

/// What `title.json` holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct GeneratedTitle {
    title: String,
}

/// The conductor's files of one execution.
#[derive(Debug, Clone)]
pub struct ConductorStore {
    execution_id: ExecutionId,
    dir: PathBuf,
    internal_dir: PathBuf,
    annotations_dir: PathBuf,
    legacy_annotations_dir: PathBuf,
}

impl ConductorStore {
    /// The store of `execution_id` under the state root `paths`.
    pub fn new(paths: &StatePaths, execution_id: &str) -> Self {
        Self {
            execution_id: execution_id.to_string(),
            dir: paths.conductor_dir(execution_id),
            internal_dir: paths.conductor_internal_dir(execution_id),
            annotations_dir: paths.conductor_annotations_dir(execution_id),
            legacy_annotations_dir: paths.legacy_conductor_annotations_dir(execution_id),
        }
    }

    /// The execution this store belongs to.
    pub fn execution_id(&self) -> &str {
        &self.execution_id
    }

    /// `{execution}/conductor`: the readable chat directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether anything was ever written for this execution.
    pub fn exists(&self) -> bool {
        self.dir.is_dir() || self.internal_dir.is_dir()
    }

    fn state_file(&self) -> PathBuf {
        self.internal_dir.join(CONDUCTOR_STATE_FILE)
    }

    /// Where an old-layout storage keeps `state.json`.
    fn legacy_state_file(&self) -> PathBuf {
        self.dir.join(CONDUCTOR_STATE_FILE)
    }

    fn chat_file(&self) -> PathBuf {
        self.dir.join(CHAT_FILE)
    }

    fn threads_file(&self) -> PathBuf {
        self.dir.join(THREADS_FILE)
    }

    fn title_file(&self) -> PathBuf {
        self.internal_dir.join(TITLE_FILE)
    }

    fn legacy_title_file(&self) -> PathBuf {
        self.dir.join(TITLE_FILE)
    }

    fn annotation_file(&self, key: &str) -> PathBuf {
        self.annotations_dir.join(format!("{key}.json"))
    }

    /// `{execution}`: the directory that holds the conductor directory.
    fn execution_dir(&self) -> &Path {
        self.dir.parent().unwrap_or(&self.dir)
    }

    fn legacy_annotation_file(&self, key: &str) -> PathBuf {
        self.legacy_annotations_dir.join(format!("{key}.json"))
    }

    /// The conductor's state; the default when nothing was written yet.
    ///
    /// A file of another version is an error rather than a guess: a newer
    /// binary may have written something this one would misread.
    pub fn load_state(&self) -> Result<ConductorState> {
        let path = self.state_file();
        let state: ConductorState = match read_json_or_legacy(
            &path,
            &self.internal_dir,
            &self.legacy_state_file(),
            self.execution_dir(),
        ) {
            Ok(state) => state,
            Err(PersistenceError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
                return Ok(ConductorState::default());
            }
            Err(error) => return Err(error),
        };
        if state.version != CONDUCTOR_STATE_VERSION {
            return Err(PersistenceError::Deserialize {
                path,
                source: serde::de::Error::custom(format!(
                    "unsupported conductor state version {} (expected {CONDUCTOR_STATE_VERSION})",
                    state.version
                )),
            });
        }
        Ok(state)
    }

    /// Replaces the conductor's state atomically.
    pub fn save_state(&self, state: &ConductorState) -> Result<()> {
        write_json_atomic(&self.state_file(), state)
    }

    /// Appends `entry` to the chat history as its next line, and returns it
    /// with the sequence it got.
    ///
    /// Not safe against a concurrent writer of the same file — that is what
    /// the actor is for. The line goes out in one `write` of a file opened
    /// for appending and is synced before this returns, so a crash leaves at
    /// worst an incomplete last line, which every read skips. That torn
    /// fragment is cut off before the next line goes out; appended to as it
    /// is, it would fuse with the new line into one that never parses.
    ///
    /// The first entry this binary writes also lists the main thread in
    /// `threads.json`, dated from the chat's first entry, so later reads of
    /// the threads neither scan the chat nor guess its date. A thread list
    /// that cannot be read or written does not stop the entry: the main
    /// thread is then derived on every read, as before.
    pub fn append_chat(&self, mut entry: ChatEntry) -> Result<ChatEntry> {
        let path = self.chat_file();
        let chat = self.read_chat()?;
        entry.sequence = chat.last().map_or(0, |last| last.sequence) + 1;
        if let Err(error) = self.list_main_thread(chat.first().map_or(entry.at, |first| first.at)) {
            tracing::warn!(
                execution_id = %self.execution_id,
                %error,
                "conductor: could not list the main chat thread"
            );
        }
        drop_torn_tail(&path)?;

        let mut line =
            serde_json::to_vec(&entry).map_err(|source| PersistenceError::Serialize {
                path: path.clone(),
                source,
            })?;
        line.push(b'\n');

        ensure_dir(&self.dir)?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|source| PersistenceError::io(&path, source))?;
        file.write_all(&line)
            .map_err(|source| PersistenceError::io(&path, source))?;
        file.sync_data()
            .map_err(|source| PersistenceError::io(&path, source))?;
        Ok(entry)
    }

    /// Every chat entry, in order; empty when there is no history.
    pub fn read_chat(&self) -> Result<Vec<ChatEntry>> {
        let path = self.chat_file();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(source) if source.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(PersistenceError::io(&path, source)),
        };

        let mut entries = Vec::new();
        let mut lines = bytes.split(|byte| *byte == b'\n').peekable();
        while let Some(line) = lines.next() {
            let is_last = lines.peek().is_none();
            if line.is_empty() {
                continue;
            }
            match serde_json::from_slice::<ChatEntry>(line) {
                Ok(entry) => entries.push(entry),
                // The line a crash cut short: never a complete entry.
                Err(_) if is_last => break,
                Err(source) => return Err(PersistenceError::Deserialize { path, source }),
            }
        }
        Ok(entries)
    }

    /// The chat entries after sequence `after`.
    pub fn read_chat_after(&self, after: u64) -> Result<Vec<ChatEntry>> {
        Ok(self
            .read_chat()?
            .into_iter()
            .filter(|entry| entry.sequence > after)
            .collect())
    }

    /// The operator messages no entry answers yet, oldest first (KTD11).
    pub fn unanswered_chat(&self) -> Result<Vec<ChatEntry>> {
        Ok(unanswered(self.read_chat()?))
    }

    /// The chat entries of the thread `thread_id` after sequence `after`.
    /// Sequences stay those of the one history, so a reader that polls
    /// with the last one it saw misses nothing.
    pub fn read_chat_thread(&self, thread_id: &str, after: u64) -> Result<Vec<ChatEntry>> {
        Ok(self
            .read_chat_after(after)?
            .into_iter()
            .filter(|entry| entry.thread() == thread_id)
            .collect())
    }

    /// The chat threads: the main thread first, then the others in the
    /// order they were created.
    ///
    /// The main thread always exists. Until the actor lists it in
    /// `threads.json` ([`Self::append_chat`]) it is derived
    /// ([`Self::unlisted_main_thread`]). This never writes, so a reader
    /// cannot lose a thread the actor writes at the same time. A file of
    /// another version is an error, as for `state.json`.
    pub fn load_threads(&self) -> Result<Vec<ChatThread>> {
        let mut threads = self.read_threads_file()?;
        if !threads.iter().any(ChatThread::is_main) {
            let chat = self.read_chat()?;
            threads.insert(0, self.unlisted_main_thread(chat.first()));
        }
        Ok(threads)
    }

    /// The main thread before `threads.json` lists it: dated from
    /// `first_entry`, the chat's first entry, or, with no chat, from when
    /// the execution's directory was created. Every read gives the same
    /// date.
    pub fn unlisted_main_thread(&self, first_entry: Option<&ChatEntry>) -> ChatThread {
        let created_at = first_entry.map_or_else(
            || {
                self.dir
                    .parent()
                    .and_then(|execution_dir| fs::metadata(execution_dir).ok())
                    .and_then(|metadata| metadata.created().ok())
                    .map_or(DateTime::UNIX_EPOCH, DateTime::<Utc>::from)
            },
            |entry| entry.at,
        );
        ChatThread::new(MAIN_THREAD_ID, created_at)
    }

    /// Lists the main thread in `threads.json`, dated `created_at`, when the
    /// file does not list it yet. Only for the actor's write path.
    fn list_main_thread(&self, created_at: DateTime<Utc>) -> Result<()> {
        let mut threads = self.read_threads_file()?;
        if threads.iter().any(ChatThread::is_main) {
            return Ok(());
        }
        threads.insert(0, ChatThread::new(MAIN_THREAD_ID, created_at));
        self.write_threads(threads)
    }

    /// The thread `thread_id`, if it exists.
    pub fn thread(&self, thread_id: &str) -> Result<Option<ChatThread>> {
        Ok(self
            .load_threads()?
            .into_iter()
            .find(|thread| thread.id == thread_id))
    }

    /// Creates a thread with no title and no session, and returns it.
    pub fn create_thread(&self) -> Result<ChatThread> {
        self.create_thread_with_id(&Uuid::new_v4().to_string())
    }

    /// Creates the thread `thread_id` with no title and no session, and
    /// returns it; a thread that already has the id is returned as it is,
    /// so a client that repeats a request creates one thread.
    pub fn create_thread_with_id(&self, thread_id: &str) -> Result<ChatThread> {
        let mut threads = self.load_threads()?;
        if let Some(existing) = threads.iter().find(|thread| thread.id == thread_id) {
            return Ok(existing.clone());
        }
        let thread = ChatThread::new(thread_id, Utc::now());
        threads.push(thread.clone());
        self.write_threads(threads)?;
        Ok(thread)
    }

    /// Gives the thread `thread_id` its title.
    pub fn set_thread_title(&self, thread_id: &str, title: &str) -> Result<()> {
        self.change_thread(thread_id, |thread| thread.title = title.to_string())
    }

    /// Keeps the harness session the conductor continues the thread
    /// `thread_id` in; `None` forgets it.
    pub fn set_thread_session(&self, thread_id: &str, session_id: Option<&str>) -> Result<()> {
        self.change_thread(thread_id, |thread| {
            thread.session_id = session_id.map(ToString::to_string);
        })
    }

    /// The error for a thread `thread_id` that does not exist.
    pub fn no_thread(&self, thread_id: &str) -> PersistenceError {
        PersistenceError::io(
            self.threads_file(),
            std::io::Error::new(ErrorKind::NotFound, format!("no chat thread {thread_id}")),
        )
    }

    fn change_thread(&self, thread_id: &str, change: impl FnOnce(&mut ChatThread)) -> Result<()> {
        let mut threads = self.load_threads()?;
        let Some(thread) = threads.iter_mut().find(|thread| thread.id == thread_id) else {
            return Err(self.no_thread(thread_id));
        };
        change(thread);
        self.write_threads(threads)
    }

    fn read_threads_file(&self) -> Result<Vec<ChatThread>> {
        let path = self.threads_file();
        let file: ThreadsFile = match read_json(&path) {
            Ok(file) => file,
            Err(PersistenceError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            Err(error) => return Err(error),
        };
        if file.version != THREADS_VERSION {
            return Err(PersistenceError::Deserialize {
                path,
                source: serde::de::Error::custom(format!(
                    "unsupported chat threads version {} (expected {THREADS_VERSION})",
                    file.version
                )),
            });
        }
        Ok(file.threads)
    }

    fn write_threads(&self, mut threads: Vec<ChatThread>) -> Result<()> {
        // A main thread derived on a filesystem that keeps no creation time
        // carries the epoch; it is dated now when it is first written, so it
        // never shows as created in 1970.
        for thread in &mut threads {
            if thread.is_main() && thread.created_at == DateTime::UNIX_EPOCH {
                thread.created_at = Utc::now();
            }
        }
        write_json_atomic(
            &self.threads_file(),
            &ThreadsFile {
                version: THREADS_VERSION,
                threads,
            },
        )
    }

    /// Writes the annotation of one gate, replacing an older one.
    pub fn save_annotation(&self, annotation: &Annotation) -> Result<()> {
        write_json_atomic(&self.annotation_file(&annotation.key), annotation)
    }

    /// Keeps the title the conductor generated, replacing none: a title
    /// once written stays, so a resumed runner never asks twice.
    pub fn save_generated_title(&self, title: &str) -> Result<()> {
        if self.load_generated_title()?.is_some() {
            return Ok(());
        }
        write_json_atomic(
            &self.title_file(),
            &GeneratedTitle {
                title: title.into(),
            },
        )
    }

    /// The title the conductor generated, if it did.
    pub fn load_generated_title(&self) -> Result<Option<String>> {
        match read_json_or_legacy::<GeneratedTitle>(
            &self.title_file(),
            &self.internal_dir,
            &self.legacy_title_file(),
            self.execution_dir(),
        ) {
            Ok(saved) => Ok(Some(saved.title).filter(|title| !title.is_empty())),
            Err(PersistenceError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// The annotation of the gate `key`, if there is one.
    pub fn load_annotation(&self, key: &str) -> Result<Option<Annotation>> {
        if is_symlink(&self.annotation_file(key)) {
            return Ok(None);
        }
        match read_json_or_legacy(
            &self.annotation_file(key),
            &self.internal_dir,
            &self.legacy_annotation_file(key),
            self.execution_dir(),
        ) {
            Ok(annotation) => Ok(Some(annotation)),
            Err(PersistenceError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}

/// Reads `path`. Falls back to `legacy` (the place of an old-layout storage)
/// only when `internal_dir` does not exist at all: a storage that is not
/// migrated yet. A missing file next to an existing `internal_dir` is just
/// missing. A `legacy` path counts as missing when any component from
/// `execution_dir` down to it is a symlink.
fn read_json_or_legacy<T: serde::de::DeserializeOwned>(
    path: &Path,
    internal_dir: &Path,
    legacy: &Path,
    execution_dir: &Path,
) -> Result<T> {
    match read_json(path) {
        Err(PersistenceError::Io { source, .. })
            if source.kind() == ErrorKind::NotFound
                && fs::symlink_metadata(internal_dir).is_err() =>
        {
            if legacy
                .ancestors()
                .take_while(|dir| dir.starts_with(execution_dir))
                .any(is_symlink)
            {
                return Err(PersistenceError::io(
                    legacy,
                    std::io::Error::new(ErrorKind::NotFound, "legacy path contains a symlink"),
                ));
            }
            read_json(legacy)
        }
        other => other,
    }
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

/// Truncates the file at `path` to just after its last newline, dropping the
/// incomplete line a crash may have left; a missing file or one that already
/// ends with a newline is left alone.
fn drop_torn_tail(path: &Path) -> Result<()> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(PersistenceError::io(path, source)),
    };
    if bytes.last().is_none_or(|byte| *byte == b'\n') {
        return Ok(());
    }
    let keep = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |newline| newline + 1);

    // A last line that parses is an entry every read already returns; only
    // its newline is missing. Ending it keeps the entry rather than losing it.
    if serde_json::from_slice::<ChatEntry>(&bytes[keep..]).is_ok() {
        let mut file = OpenOptions::new()
            .append(true)
            .open(path)
            .map_err(|source| PersistenceError::io(path, source))?;
        file.write_all(b"\n")
            .map_err(|source| PersistenceError::io(path, source))?;
        return file
            .sync_data()
            .map_err(|source| PersistenceError::io(path, source));
    }

    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|source| PersistenceError::io(path, source))?;
    file.set_len(keep as u64)
        .map_err(|source| PersistenceError::io(path, source))?;
    file.sync_data()
        .map_err(|source| PersistenceError::io(path, source))
}

/// The operator messages of `entries` that no later entry answers.
fn unanswered(entries: Vec<ChatEntry>) -> Vec<ChatEntry> {
    let answered: BTreeSet<&str> = entries
        .iter()
        .filter_map(|entry| entry.in_reply_to.as_deref())
        .collect();
    let open: Vec<ChatEntry> = entries
        .iter()
        .filter(|entry| entry.asks_for_reply() && !answered.contains(entry.id.as_str()))
        .cloned()
        .collect();
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_internal_file_does_not_fall_back_when_internal_dir_exists() {
        let root =
            std::env::temp_dir().join(format!("narsor-conductor-store-{}", uuid::Uuid::new_v4()));
        let paths = StatePaths::new(&root);
        let store = ConductorStore::new(&paths, "exec-1");
        fs::create_dir_all(&store.dir).unwrap();
        fs::write(store.legacy_title_file(), r#"{"title":"old"}"#).unwrap();

        // Old layout, internal directory absent: the legacy file is read.
        assert_eq!(
            store.load_generated_title().unwrap().as_deref(),
            Some("old")
        );

        // Internal directory exists but has no title: no fallback.
        fs::create_dir_all(&store.internal_dir).unwrap();
        assert_eq!(store.load_generated_title().unwrap(), None);

        // A symlinked legacy file is never read.
        #[cfg(unix)]
        {
            fs::remove_dir_all(&store.internal_dir).unwrap();
            fs::remove_file(store.legacy_title_file()).unwrap();
            let target = root.join("target.json");
            fs::write(&target, r#"{"title":"linked"}"#).unwrap();
            std::os::unix::fs::symlink(&target, store.legacy_title_file()).unwrap();
            assert_eq!(store.load_generated_title().unwrap(), None);
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_component_blocks_legacy_read_and_symlinked_annotation_is_missing() {
        let root =
            std::env::temp_dir().join(format!("narsor-conductor-store-{}", uuid::Uuid::new_v4()));
        let paths = StatePaths::new(&root);
        let store = ConductorStore::new(&paths, "exec-1");
        let real = root.join("elsewhere");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("title.json"), r#"{"title":"linked"}"#).unwrap();
        // `conductor/` itself is a link to a directory holding a legacy file.
        fs::create_dir_all(store.dir.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &store.dir).unwrap();
        assert_eq!(store.load_generated_title().unwrap(), None);

        // A symlinked annotation file is treated as missing.
        fs::remove_file(&store.dir).unwrap();
        fs::create_dir_all(&store.annotations_dir).unwrap();
        fs::write(real.join("g.json"), "{}").unwrap();
        std::os::unix::fs::symlink(real.join("g.json"), store.annotation_file("g")).unwrap();
        assert!(store.load_annotation("g").unwrap().is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
