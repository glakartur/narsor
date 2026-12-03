//! The operations the conductor calls on its task during a chat turn (U4,
//! R14, R17-R19).
//!
//! # Who may call
//!
//! The runner listens on a Unix socket in the internal `narsor/` area.
//! The conductor's MCP helper connects to it and sends one
//! [`OperationRequest`] per call. A request carries the token of one chat
//! turn. The conductor actor asks [`OperationTokens::issue_turn_token`] for
//! a token when a turn starts and drops (or [revokes](TurnToken::revoke))
//! it when the turn ends; a request with another token, a token that was
//! revoked, or none, is refused and leaves no record.
//!
//! # Where the work runs
//!
//! The listener only moves bytes. Each request goes through a channel into
//! the [`Session`] drive loop, which runs [`dispatch`] there, so every
//! operation sees the live state and two calls of one turn run one after
//! the other, in the order they arrived.
//!
//! [`dispatch`] knows nothing of the socket or of the session: it works on
//! an [`OperationHost`], which the tests replace.
//!
//! # Records
//!
//! Every operation that changes, or tries to change, the task writes one
//! `Operation` entry in the thread of the turn. `task_status` only reads
//! and writes none. The entry is written with the conductor actor's
//! [`append_chat`](narsor_exec::conductor::ConductorActor::append_chat)
//! directly, not through its request queue: the queue holds the very chat
//! turn that is making the call, so waiting on it would never end.
//! `append_chat` takes only the actor's short, synchronous lock, which is
//! never held across an `.await`.

use std::collections::HashMap;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener as StdUnixListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::Session;
use crate::conductor::{ChatAuthor, ChatEntry, ChatEntryKind};
use crate::domain::profile::Setting;
use crate::engine::{EditOutcome, EngineError, StepProfileChange, VariableChange};
use narsor_protocol::conductor_ops::{
    OperationName, OperationReply, OperationRequest, OperationStatus, SetStepProfileArguments,
    SetVariablesArguments,
};

/// The file name of the socket in the bookkeeping directory.
const SOCKET_FILE: &str = "operations.sock";

/// The longest path of a Unix socket that every platform takes: `sun_path`
/// holds 108 bytes on Linux (104 on the BSDs), and the last one is the NUL.
const SOCKET_PATH_LIMIT: usize = 100;

/// The longest request line the listener reads.
const REQUEST_LIMIT: u64 = 1 << 20;

/// The channel's depth: operations of one turn are sequential, so a few
/// waiting calls are already a client that misbehaves.
const QUEUE_DEPTH: usize = 16;

/// How the text of a refusal shows a name the conductor made up.
fn shown(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(40).collect()
}

// ---------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------

/// The tokens of the chat turns that run now, and the thread of each.
///
/// Shared (`Arc`) between the session, which checks them, and the conductor
/// actor, which issues them.
#[derive(Debug, Default)]
pub struct OperationTokens {
    live: Mutex<HashMap<String, String>>,
}

impl OperationTokens {
    /// A token for the chat turn that starts now in `thread`. It is valid
    /// until the returned [`TurnToken`] is revoked or dropped.
    // Called by the conductor's chat turn (U7).
    #[allow(dead_code)]
    pub fn issue_turn_token(self: &Arc<Self>, thread: &str) -> TurnToken {
        let bytes: [u8; 32] = rand::random();
        let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        self.lock().insert(token.clone(), thread.to_string());
        TurnToken {
            token,
            tokens: Arc::clone(self),
        }
    }

    /// The thread of the turn `token` belongs to, while that turn runs.
    pub fn thread_of(&self, token: &str) -> Option<String> {
        self.lock().get(token).cloned()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The token of one chat turn. It stops working when this value is dropped,
/// so a turn that ends in any way, a panic included, cannot leave one valid.
// Used by the conductor's chat turn (U7).
#[allow(dead_code)]
#[derive(Debug)]
pub struct TurnToken {
    token: String,
    tokens: Arc<OperationTokens>,
}

#[allow(dead_code)]
impl TurnToken {
    /// The secret, for the helper's configuration.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Ends the turn's right to call operations.
    pub fn revoke(self) {
        drop(self);
    }
}

impl Drop for TurnToken {
    fn drop(&mut self) {
        self.tokens.lock().remove(&self.token);
    }
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

/// What an operation needs from the task. The session implements it; the
/// tests give a fake.
pub(super) trait OperationHost {
    /// The live state of the task, as the conductor reads it.
    fn task_status(&self) -> Result<Value, String>;

    /// Sets the model and effort of a step.
    fn set_step_profile(
        &self,
        step_id: &str,
        requested: &Setting,
    ) -> Result<EditOutcome<StepProfileChange>, String>;

    /// Sets global variables.
    fn set_variables(
        &self,
        values: &Map<String, Value>,
    ) -> Result<EditOutcome<VariableChange>, String>;

    /// Writes one `Operation` entry in `thread`.
    fn record(&self, thread: &str, text: String, payload: Value) -> Result<(), String>;
}

/// Runs one request: checks its token, finds the operation, runs it, and
/// records it. The reply goes back to the conductor as it is.
pub(super) fn dispatch(
    host: &dyn OperationHost,
    tokens: &OperationTokens,
    request: &OperationRequest,
) -> OperationReply {
    let Some(thread) = tokens.thread_of(&request.token) else {
        return OperationReply::refused("no chat turn of this task is running for this call");
    };
    let (reply, details) = match OperationName::parse(&request.operation) {
        None => (
            OperationReply::refused(format!(
                "'{}' is not an operation; the operations are {}",
                shown(&request.operation),
                OperationName::ALL.map(OperationName::as_str).join(", ")
            )),
            Value::Null,
        ),
        Some(OperationName::TaskStatus) => {
            return match host.task_status() {
                Ok(status) => OperationReply::applied("the state of the task now", Some(status)),
                Err(error) => OperationReply::refused(error),
            };
        }
        Some(OperationName::SetStepProfile) => set_step_profile(host, &request.arguments),
        Some(OperationName::SetVariables) => set_variables(host, &request.arguments),
        Some(
            operation @ (OperationName::RepoClone
            | OperationName::RepoPushBranch
            | OperationName::RepoOpenMergeRequest),
        ) => (repository_operation(operation), Value::Null),
    };
    let name = OperationName::parse(&request.operation).map_or_else(
        || shown(&request.operation),
        |name| name.as_str().to_string(),
    );
    let status = match reply.status {
        OperationStatus::Applied => "applied",
        OperationStatus::Queued => "queued until the running step ends",
        OperationStatus::Refused => "refused",
    };
    let text = format!("{name}: {status}. {}", reply.message);
    let payload = json!({
        "operation": name,
        "status": reply.status,
        "message": reply.message,
        "changes": details,
    });
    if let Err(error) = host.record(&thread, text, payload) {
        tracing::warn!(%error, operation = %name, "an operation of the conductor could not be recorded");
    }
    reply
}

/// The repository operations (U6 fills them in). They are part of the
/// protocol already, so the helper can list them.
fn repository_operation(_operation: OperationName) -> OperationReply {
    OperationReply::refused("not implemented yet")
}

fn set_step_profile(host: &dyn OperationHost, arguments: &Value) -> (OperationReply, Value) {
    let arguments: SetStepProfileArguments = match serde_json::from_value(arguments.clone()) {
        Ok(arguments) => arguments,
        Err(error) => return (bad_arguments(&error), Value::Null),
    };
    let requested = Setting {
        model: arguments.model,
        effort: arguments.effort,
    };
    outcome(
        host.set_step_profile(&arguments.step_id, &requested),
        |change| {
            json!({
                "step": change.step_id,
                "from": change.from,
                "to": change.to,
                "requested": change.requested,
                "clamped": change.clamped,
            })
        },
        |changes| {
            changes
                .iter()
                .map(|change| {
                    format!(
                        "step '{}' starts on model {} and effort {}{}",
                        shown(&change.step_id),
                        change.to.model.as_deref().unwrap_or("default"),
                        change.to.effort.as_deref().unwrap_or("default"),
                        if change.clamped {
                            " (lowered to the step's ceiling)"
                        } else {
                            ""
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join("; ")
        },
    )
}

fn set_variables(host: &dyn OperationHost, arguments: &Value) -> (OperationReply, Value) {
    let arguments: SetVariablesArguments = match serde_json::from_value(arguments.clone()) {
        Ok(arguments) => arguments,
        Err(error) => return (bad_arguments(&error), Value::Null),
    };
    outcome(
        host.set_variables(&arguments.values),
        |change| {
            json!({
                "variable": change.variable,
                "from": change.from,
                "to": change.to,
            })
        },
        |changes| {
            changes
                .iter()
                .map(|change| {
                    format!(
                        "{}: {} -> {}",
                        shown(&change.variable),
                        change
                            .from
                            .as_ref()
                            .map_or("unset".to_string(), Value::to_string),
                        change.to
                    )
                })
                .collect::<Vec<_>>()
                .join("; ")
        },
    )
}

fn bad_arguments(error: &serde_json::Error) -> OperationReply {
    OperationReply::refused(format!("the arguments do not fit the operation: {error}"))
}

/// The reply and the recorded changes for what an edit did.
fn outcome<C>(
    result: Result<EditOutcome<C>, String>,
    describe: impl Fn(&C) -> Value,
    summary: impl Fn(&[C]) -> String,
) -> (OperationReply, Value) {
    let reply = |status, changes: &[C]| {
        (
            OperationReply {
                status,
                message: summary(changes),
                data: Some(Value::Array(changes.iter().map(&describe).collect())),
            },
            Value::Array(changes.iter().map(&describe).collect()),
        )
    };
    match result {
        Ok(EditOutcome::Applied { changes }) => reply(OperationStatus::Applied, &changes),
        Ok(EditOutcome::Queued { changes }) => reply(OperationStatus::Queued, &changes),
        Ok(EditOutcome::Refused { reason }) => (OperationReply::refused(reason), Value::Null),
        Err(error) => (OperationReply::refused(error), Value::Null),
    }
}

// ---------------------------------------------------------------------------
// The session as host
// ---------------------------------------------------------------------------

impl Session {
    fn operation_execution(&self) -> Result<&str, String> {
        self.execution_id
            .as_deref()
            .ok_or_else(|| "the task has no execution yet".to_string())
    }

    /// Runs one call that came through the socket. Called by the drive loop.
    pub(super) fn run_operation(&self, request: &OperationRequest) -> OperationReply {
        dispatch(self, &self.operations.tokens, request)
    }
}

fn edit_error(error: EngineError) -> String {
    error.to_string()
}

impl OperationHost for Session {
    fn task_status(&self) -> Result<Value, String> {
        let execution_id = self.operation_execution()?;
        let execution = self
            .engine
            .store()
            .load_execution(execution_id)
            .map_err(|error| format!("the task cannot be read: {error}"))?;
        Ok(json!({
            "runner": self.runner_state(None),
            "workflow_state": execution.current_state,
            "execution_status": execution.status,
        }))
    }

    fn set_step_profile(
        &self,
        step_id: &str,
        requested: &Setting,
    ) -> Result<EditOutcome<StepProfileChange>, String> {
        let execution_id = self.operation_execution()?;
        self.engine
            .set_step_profile(&self.definition, execution_id, step_id, requested)
            .map_err(edit_error)
    }

    fn set_variables(
        &self,
        values: &Map<String, Value>,
    ) -> Result<EditOutcome<VariableChange>, String> {
        let execution_id = self.operation_execution()?;
        self.engine
            .set_variables(&self.definition, execution_id, values)
            .map_err(edit_error)
    }

    fn record(&self, thread: &str, text: String, payload: Value) -> Result<(), String> {
        let execution_id = self.operation_execution()?;
        let registry = self.conductor.registry()?;
        let mut entry =
            ChatEntry::new(ChatAuthor::Conductor, ChatEntryKind::Operation, text).in_thread(thread);
        entry.payload = Some(payload);
        registry
            .actor(execution_id)
            .and_then(|actor| actor.append_chat(entry))
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

// ---------------------------------------------------------------------------
// The socket
// ---------------------------------------------------------------------------

/// A request on its way to the drive loop, with the way back.
pub(super) struct OperationCall {
    pub request: OperationRequest,
    pub reply: oneshot::Sender<OperationReply>,
}

/// What the session holds of the operation endpoint.
pub(super) struct Operations {
    /// The tokens of the turns that run now.
    pub tokens: Arc<OperationTokens>,
    sender: mpsc::Sender<OperationCall>,
    /// What the listener sends into; the drive loop reads it.
    pub calls: mpsc::Receiver<OperationCall>,
    server: Option<OperationServer>,
}

impl Operations {
    pub(super) fn new() -> Self {
        let (sender, calls) = mpsc::channel(QUEUE_DEPTH);
        Self {
            tokens: Arc::new(OperationTokens::default()),
            sender,
            calls,
            server: None,
        }
    }

    /// Starts listening. Without a socket the conductor has no operations;
    /// the runner works on, and says so in its log.
    pub(super) fn listen(&mut self, storage_root: &Path, bookkeeping: &Path) {
        let fallback = runtime_dir();
        let path = socket_path(storage_root, bookkeeping, fallback.as_deref());
        if let Some(dir) = fallback.as_deref().filter(|dir| path.starts_with(dir)) {
            // Only this user may enter the directory of a short-path socket.
            let private = std::fs::create_dir_all(dir).and_then(|()| {
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            });
            if let Err(error) = private {
                tracing::warn!(%error, "the operation socket's directory cannot be made private");
                return;
            }
        }
        match OperationServer::bind(&path, self.sender.clone()) {
            Ok(server) => self.server = Some(server),
            Err(error) => tracing::warn!(
                %error,
                path = %path.display(),
                "the operation socket cannot be opened; the conductor has no operations"
            ),
        }
    }

    /// Where the helper connects, while the runner listens (U5, U7).
    #[allow(dead_code)]
    pub(super) fn socket(&self) -> Option<&Path> {
        self.server.as_ref().map(|server| server.path.as_path())
    }
}

/// A private directory for sockets that do not fit under the storage.
fn runtime_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(std::env::temp_dir);
    // SAFETY: `geteuid` has no preconditions.
    let uid = unsafe { libc::geteuid() };
    Some(base.join(format!("narsor-{uid}")))
}

/// The socket's path: `{bookkeeping}/operations.sock`, or, when that is
/// longer than a socket path may be, a short name under `fallback_dir` that
/// derives from the storage root (one socket per storage, the same one at
/// every start).
pub(super) fn socket_path(
    storage_root: &Path,
    bookkeeping: &Path,
    fallback_dir: Option<&Path>,
) -> PathBuf {
    let preferred = bookkeeping.join(SOCKET_FILE);
    if preferred.as_os_str().len() <= SOCKET_PATH_LIMIT {
        return preferred;
    }
    let Some(dir) = fallback_dir else {
        return preferred;
    };
    let digest = Sha256::digest(storage_root.as_os_str().as_encoded_bytes());
    let name: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    dir.join(format!("{name}.sock"))
}

/// The accepting side of the socket.
struct OperationServer {
    path: PathBuf,
    accept: JoinHandle<()>,
}

impl OperationServer {
    /// Binds `path` (replacing a stale socket file) with mode 0600 and
    /// accepts connections until dropped.
    fn bind(path: &Path, calls: mpsc::Sender<OperationCall>) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = StdUnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let listener = UnixListener::from_std(listener)?;
        let accept = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        tokio::spawn(serve_connection(stream, calls.clone()));
                    }
                    Err(error) => {
                        tracing::warn!(%error, "the operation socket stopped accepting");
                        return;
                    }
                }
            }
        });
        Ok(Self {
            path: path.to_path_buf(),
            accept,
        })
    }
}

impl Drop for OperationServer {
    fn drop(&mut self) {
        self.accept.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// One request line in, one reply line out.
async fn serve_connection(stream: UnixStream, calls: mpsc::Sender<OperationCall>) {
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    let read = BufReader::new(read.take(REQUEST_LIMIT))
        .read_line(&mut line)
        .await;
    let reply = match read {
        Ok(0) | Err(_) => return,
        Ok(_) => match serde_json::from_str::<OperationRequest>(&line) {
            Ok(request) => {
                let (reply, answer) = oneshot::channel();
                if calls.send(OperationCall { request, reply }).await.is_err() {
                    OperationReply::refused("the runner is stopping")
                } else {
                    answer
                        .await
                        .unwrap_or_else(|_| OperationReply::refused("the runner is stopping"))
                }
            }
            Err(error) => OperationReply::refused(format!("the request is not valid: {error}")),
        },
    };
    let mut bytes = serde_json::to_vec(&reply).unwrap_or_default();
    bytes.push(b'\n');
    let _ = write.write_all(&bytes).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EditOutcome;
    use std::cell::RefCell;

    /// A host that edits nothing real: it says what it was told to and
    /// keeps what it was asked to record.
    #[derive(Default)]
    struct FakeHost {
        records: RefCell<Vec<(String, String, Value)>>,
        edits: RefCell<Vec<String>>,
        refuse_with: Option<&'static str>,
    }

    impl OperationHost for FakeHost {
        fn task_status(&self) -> Result<Value, String> {
            Ok(json!({ "workflow_state": "implement" }))
        }

        fn set_step_profile(
            &self,
            step_id: &str,
            requested: &Setting,
        ) -> Result<EditOutcome<StepProfileChange>, String> {
            self.edits.borrow_mut().push(format!("profile {step_id}"));
            Ok(EditOutcome::Applied {
                changes: vec![StepProfileChange {
                    step_id: step_id.to_string(),
                    from: Setting::new(Some("small"), Some("low")),
                    to: requested.clone(),
                    requested: requested.clone(),
                    clamped: false,
                }],
            })
        }

        fn set_variables(
            &self,
            values: &Map<String, Value>,
        ) -> Result<EditOutcome<VariableChange>, String> {
            if let Some(reason) = self.refuse_with {
                return Ok(EditOutcome::Refused {
                    reason: reason.to_string(),
                });
            }
            self.edits
                .borrow_mut()
                .push(format!("variables {values:?}"));
            Ok(EditOutcome::Applied {
                changes: values
                    .iter()
                    .map(|(name, value)| VariableChange {
                        variable: name.clone(),
                        from: Some(json!("fast")),
                        to: value.clone(),
                    })
                    .collect(),
            })
        }

        fn record(&self, thread: &str, text: String, payload: Value) -> Result<(), String> {
            self.records
                .borrow_mut()
                .push((thread.to_string(), text, payload));
            Ok(())
        }
    }

    fn call(token: &str, operation: &str, arguments: Value) -> OperationRequest {
        OperationRequest {
            token: token.to_string(),
            operation: operation.to_string(),
            arguments,
        }
    }

    #[test]
    fn a_call_changes_the_task_and_is_recorded_in_the_thread_of_its_turn() {
        let tokens = Arc::new(OperationTokens::default());
        let turn = tokens.issue_turn_token("thread-7");
        let host = FakeHost::default();

        let first = dispatch(
            &host,
            &tokens,
            &call(
                turn.token(),
                "set_variables",
                json!({ "values": { "mode": "careful" } }),
            ),
        );
        let second = dispatch(
            &host,
            &tokens,
            &call(
                turn.token(),
                "set_step_profile",
                json!({ "step_id": "plan", "model": "large" }),
            ),
        );

        assert_eq!(first.status, OperationStatus::Applied);
        assert_eq!(second.status, OperationStatus::Applied);
        assert_eq!(host.edits.borrow().len(), 2);
        let records = host.records.borrow();
        assert_eq!(records.len(), 2, "one record for each call, in order");
        assert!(records.iter().all(|(thread, ..)| thread == "thread-7"));
        assert!(
            records[0].1.starts_with("set_variables: applied"),
            "{}",
            records[0].1
        );
        assert_eq!(
            records[0].2["changes"],
            json!([{ "variable": "mode", "from": "fast", "to": "careful" }])
        );
        assert!(
            records[1].1.starts_with("set_step_profile: applied"),
            "{}",
            records[1].1
        );
    }

    #[test]
    fn a_call_without_a_running_turn_is_refused_and_leaves_nothing() {
        let tokens = Arc::new(OperationTokens::default());
        let turn = tokens.issue_turn_token("main");
        let finished = turn.token().to_string();
        turn.revoke();
        let other_turn = tokens.issue_turn_token("main");
        let host = FakeHost::default();

        for token in [finished.as_str(), "", "guess"] {
            let reply = dispatch(
                &host,
                &tokens,
                &call(
                    token,
                    "set_variables",
                    json!({ "values": { "mode": "careful" } }),
                ),
            );
            assert_eq!(reply.status, OperationStatus::Refused, "{token}");
        }
        assert!(host.edits.borrow().is_empty());
        assert!(host.records.borrow().is_empty());
        drop(other_turn);
    }

    #[test]
    fn a_name_that_is_not_an_operation_is_refused_as_unknown_and_changes_nothing() {
        let tokens = Arc::new(OperationTokens::default());
        let turn = tokens.issue_turn_token("main");
        let host = FakeHost::default();

        for name in ["transition", "move_to_state", "answer_gate"] {
            let reply = dispatch(
                &host,
                &tokens,
                &call(turn.token(), name, json!({ "to": "done" })),
            );
            assert_eq!(reply.status, OperationStatus::Refused, "{name}");
            assert!(
                reply.message.contains("is not an operation"),
                "{}",
                reply.message
            );
        }
        assert!(host.edits.borrow().is_empty());
        assert_eq!(host.records.borrow().len(), 3, "each refusal is recorded");
    }

    #[test]
    fn a_refused_edit_and_a_repository_stub_are_recorded_as_refused() {
        let tokens = Arc::new(OperationTokens::default());
        let turn = tokens.issue_turn_token("main");
        let host = FakeHost {
            refuse_with: Some("variable 'mode' is not declared by the workflow"),
            ..FakeHost::default()
        };

        let edit = dispatch(
            &host,
            &tokens,
            &call(
                turn.token(),
                "set_variables",
                json!({ "values": { "mode": "x" } }),
            ),
        );
        let clone = dispatch(&host, &tokens, &call(turn.token(), "repo_clone", json!({})));
        let malformed = dispatch(
            &host,
            &tokens,
            &call(turn.token(), "set_variables", json!("no")),
        );

        assert_eq!(
            edit.message,
            "variable 'mode' is not declared by the workflow"
        );
        assert_eq!(clone.message, "not implemented yet");
        for reply in [&edit, &clone, &malformed] {
            assert_eq!(reply.status, OperationStatus::Refused);
        }
        assert_eq!(host.records.borrow().len(), 3);
    }

    #[test]
    fn task_status_reads_and_writes_no_record() {
        let tokens = Arc::new(OperationTokens::default());
        let turn = tokens.issue_turn_token("main");
        let host = FakeHost::default();

        let reply = dispatch(
            &host,
            &tokens,
            &call(turn.token(), "task_status", Value::Null),
        );

        assert_eq!(reply.data.unwrap()["workflow_state"], "implement");
        assert!(host.records.borrow().is_empty());
    }

    #[test]
    fn a_long_storage_path_gets_a_short_socket_path_that_stays_the_same() {
        let root = PathBuf::from(format!("/mnt/{}", "deep/".repeat(30)));
        let bookkeeping = root.join("narsor");
        let runtime = PathBuf::from("/run/user/1000/narsor-1000");

        let long = socket_path(&root, &bookkeeping, Some(&runtime));
        let again = socket_path(&root, &bookkeeping, Some(&runtime));
        let short = socket_path(Path::new("/s"), Path::new("/s/narsor"), Some(&runtime));

        assert_eq!(long, again);
        assert!(long.starts_with(&runtime) && long.as_os_str().len() <= SOCKET_PATH_LIMIT);
        assert_eq!(short, PathBuf::from("/s/narsor/operations.sock"));
    }

    #[tokio::test]
    async fn the_socket_is_private_and_carries_a_call_to_the_dispatcher() {
        let dir = std::env::temp_dir().join(format!("narsor-ops-{}", uuid::Uuid::new_v4()));
        let path = dir.join(SOCKET_FILE);
        let (sender, mut calls) = mpsc::channel(4);
        let _server = OperationServer::bind(&path, sender).expect("bind");
        let tokens = Arc::new(OperationTokens::default());
        let turn = tokens.issue_turn_token("main");
        let serving = Arc::clone(&tokens);
        tokio::spawn(async move {
            let host = FakeHost::default();
            while let Some(call) = calls.recv().await {
                let _ = call.reply.send(dispatch(&host, &serving, &call.request));
            }
        });

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let ask = |token: String| {
            let path = path.clone();
            async move {
                let stream = UnixStream::connect(path).await.unwrap();
                let (read, mut write) = stream.into_split();
                let request = call(&token, "task_status", Value::Null);
                write
                    .write_all(format!("{}\n", serde_json::to_string(&request).unwrap()).as_bytes())
                    .await
                    .unwrap();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                serde_json::from_str::<OperationReply>(&line).unwrap()
            }
        };
        let accepted = ask(turn.token().to_string()).await;
        turn.revoke();
        let refused = ask("stale".to_string()).await;

        assert_eq!(mode, 0o600);
        assert_eq!(accepted.status, OperationStatus::Applied);
        assert_eq!(refused.status, OperationStatus::Refused);
        let _ = std::fs::remove_dir_all(dir);
    }
}
