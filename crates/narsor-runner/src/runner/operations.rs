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
use crate::conductor::chat_mode::{ChatOperations, TurnGrant};
use crate::conductor::{ChatAuthor, ChatEntry, ChatEntryKind};
use crate::domain::profile::Setting;
use crate::engine::{EditOutcome, EngineError, StepProfileChange, VariableChange};
use crate::workspace::conductor_repos::{
    ChangeRequestApi, ChangeRequestOutcome, CloneOutcome, PushOutcome, RepoDirs, RepoSite,
    RepositoryOps, RestChangeRequests,
};
use narsor_protocol::conductor_ops::{
    OperationName, OperationReply, OperationRequest, OperationStatus, RepoCloneArguments,
    RepoOpenMergeRequestArguments, RepoPushBranchArguments, SetStepProfileArguments,
    SetVariablesArguments,
};

/// The file name of the socket in the bookkeeping directory.
const SOCKET_FILE: &str = "operations.sock";

/// The longest path of a Unix socket that every platform takes: `sun_path`
/// holds 108 bytes on Linux (104 on the BSDs), and the last one is the NUL.
const SOCKET_PATH_LIMIT: usize = 100;

/// The longest request line the listener reads.
const REQUEST_LIMIT: u64 = 1 << 20;

/// How long a client may take to send its request line.
const REQUEST_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The pause after a failed accept, doubling up to the maximum.
const ACCEPT_BACKOFF_MIN: std::time::Duration = std::time::Duration::from_millis(50);
const ACCEPT_BACKOFF_MAX: std::time::Duration = std::time::Duration::from_millis(1000);

/// The channel's depth: operations of one turn are sequential, so a few
/// waiting calls are already a client that misbehaves.
const QUEUE_DEPTH: usize = 16;

/// The refusal of a call whose token is not one of a running turn.
const NO_TURN: &str = "no chat turn of this task is running for this call";

/// The environment variable that overrides the time limit of one git call of
/// the repository operations, in seconds (10 to 1200).
pub(super) const REPO_TIMEOUT_ENV: &str = "NARSOR_CONDUCTOR_REPO_TIMEOUT_SECS";

/// How the text of a refusal shows a name the conductor made up.
fn shown(text: &str) -> String {
    narsor_protocol::display::without_unsafe_chars(text)
        .chars()
        .take(40)
        .collect()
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
#[derive(Debug)]
pub struct TurnToken {
    token: String,
    tokens: Arc<OperationTokens>,
}

impl TurnToken {
    /// The secret, for the helper's configuration.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Ends the turn's right to call operations.
    #[cfg(test)]
    pub fn revoke(self) {
        drop(self);
    }
}

impl Drop for TurnToken {
    fn drop(&mut self) {
        self.tokens.lock().remove(&self.token);
    }
}

impl TurnGrant for TurnToken {
    fn token(&self) -> &str {
        TurnToken::token(self)
    }
}

/// What the conductor's chat turn sees of the endpoint: the tokens it
/// issues and the socket it tells the helper about. Shared between the
/// conductor's invoker, which is built first, and the session, which listens
/// on the socket later and fills the path in.
#[derive(Debug, Default)]
pub struct ChatEndpoint {
    tokens: Arc<OperationTokens>,
    socket: Mutex<Option<PathBuf>>,
}

impl ChatEndpoint {
    fn set_socket(&self, path: Option<PathBuf>) {
        *self.socket.lock().unwrap_or_else(PoisonError::into_inner) = path;
    }
}

impl ChatOperations for ChatEndpoint {
    fn socket(&self) -> Option<PathBuf> {
        self.socket
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn begin_turn(&self, thread_id: &str) -> Box<dyn TurnGrant> {
        Box::new(self.tokens.issue_turn_token(thread_id))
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
        return OperationReply::refused(NO_TURN);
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
        // The repository operations run apart from the drive loop (they
        // wait for the network): see `Session::handle_operation`.
        Some(
            OperationName::RepoClone
            | OperationName::RepoPushBranch
            | OperationName::RepoOpenMergeRequest,
        ) => (
            OperationReply::refused("repository operations are not available on this path"),
            Value::Null,
        ),
    };
    let name = OperationName::parse(&request.operation).map_or_else(
        || shown(&request.operation),
        |name| name.as_str().to_string(),
    );
    let (text, payload) = operation_record(&name, &reply, &details);
    if let Err(error) = host.record(&thread, text, payload) {
        tracing::warn!(%error, operation = %name, "an operation of the conductor could not be recorded");
    }
    reply
}

/// The text and payload of the `Operation` entry for one reply.
fn operation_record(name: &str, reply: &OperationReply, details: &Value) -> (String, Value) {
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
    (text, payload)
}

fn set_step_profile(host: &dyn OperationHost, arguments: &Value) -> (OperationReply, Value) {
    let arguments: SetStepProfileArguments = match parse_arguments(arguments) {
        Ok(arguments) => arguments,
        Err(reply) => return (reply, Value::Null),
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
    let arguments: SetVariablesArguments = match parse_arguments(arguments) {
        Ok(arguments) => arguments,
        Err(reply) => return (reply, Value::Null),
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

// ---------------------------------------------------------------------------
// Repository operations (U6)
// ---------------------------------------------------------------------------

/// Writes one `Operation` entry; owned, so a spawned task can hold it.
type Recorder = Arc<dyn Fn(&str, String, Value) -> Result<(), String> + Send + Sync>;

/// What the repository operations work on. Cheap to clone into a task.
#[derive(Clone)]
pub(super) struct RepositoryWork {
    ops: Arc<RepositoryOps>,
    api: Arc<dyn ChangeRequestApi>,
    sites: Vec<RepoSite>,
    dirs: RepoDirs,
    /// The repositories' own git access, written into each new clone.
    task_git: Option<Arc<super::task_git::TaskGit>>,
}

/// The git access of the repository operations: the runner's own, the
/// task's declared forge tokens, and the time limit (the default, or
/// [`REPO_TIMEOUT_ENV`]).
pub(super) fn repository_ops(
    access: crate::workspace::GitAccess,
    declared_secrets: &[(String, crate::domain::SecretValue)],
) -> RepositoryOps {
    let tokens = crate::workspace::conductor_repos::RepositoryTokens::from_declared(
        declared_secrets
            .iter()
            .map(|(name, value)| (name.as_str(), value.expose())),
    );
    let ops = RepositoryOps::new(access, tokens);
    match timeout_override(std::env::var(REPO_TIMEOUT_ENV).ok().as_deref()) {
        Some(timeout) => ops.with_timeout(timeout),
        None => ops,
    }
}

/// The time limit [`REPO_TIMEOUT_ENV`] asks for; `None` for a value that is
/// not a number of seconds from 10 to 1200 (the helper waits 35 minutes for
/// a reply, so a longer limit would never be reached).
fn timeout_override(value: Option<&str>) -> Option<std::time::Duration> {
    bounded_seconds(value, 10..=1200)
}

/// A number of seconds from an environment value; `None` when it is absent,
/// not a number, or outside `range`.
pub(super) fn bounded_seconds(
    value: Option<&str>,
    range: std::ops::RangeInclusive<u64>,
) -> Option<std::time::Duration> {
    value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| range.contains(seconds))
        .map(std::time::Duration::from_secs)
}

/// The repository operation of a request, if it is one.
fn repository_operation_of(request: &OperationRequest) -> Option<OperationName> {
    OperationName::parse(&request.operation).filter(|operation| operation.is_repository())
}

/// The site of a clone: the workspace repository whose name the clone's
/// directory carries (`app`, or `app-<suffix>`; the longest name wins).
pub(super) fn site_of_clone<'a>(sites: &'a [RepoSite], directory: &str) -> Option<&'a RepoSite> {
    sites
        .iter()
        .filter(|site| {
            directory == site.name
                || directory
                    .strip_prefix(site.name.as_str())
                    .is_some_and(|rest| rest.starts_with('-'))
        })
        .max_by_key(|site| site.name.len())
}

fn site_names(sites: &[RepoSite]) -> String {
    sites
        .iter()
        .map(|site| site.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn unknown_repository(sites: &[RepoSite], asked: &str) -> OperationReply {
    OperationReply::refused(format!(
        "'{}' is not a repository of this task; the repositories are {}",
        shown(asked),
        site_names(sites)
    ))
}

fn unknown_clone(sites: &[RepoSite], asked: &str) -> OperationReply {
    OperationReply::refused(format!(
        "'{}' is not a clone made by repo_clone (its name starts with the name of a repository: {})",
        shown(asked),
        site_names(sites)
    ))
}

/// Runs one repository operation, within the deadline of the operations.
/// Returns the reply and the details for the record.
async fn run_repository_operation(
    work: &RepositoryWork,
    operation: OperationName,
    arguments: &Value,
) -> (OperationReply, Value) {
    let run = repository_operation(work, operation, arguments);
    match tokio::time::timeout(work.ops.deadline(), run).await {
        Ok(result) => result,
        Err(_) => (
            OperationReply::refused(
                "the operation took too long and was stopped; nothing was changed on the remote that git did not finish",
            ),
            Value::Null,
        ),
    }
}

async fn repository_operation(
    work: &RepositoryWork,
    operation: OperationName,
    arguments: &Value,
) -> (OperationReply, Value) {
    let sites = work.sites.as_slice();
    match operation {
        OperationName::RepoClone => {
            let arguments: RepoCloneArguments = match serde_json::from_value(arguments.clone()) {
                Ok(arguments) => arguments,
                Err(error) => return (bad_arguments(&error), Value::Null),
            };
            let Some(site) = sites.iter().find(|site| site.name == arguments.repository) else {
                return (
                    unknown_repository(sites, &arguments.repository),
                    Value::Null,
                );
            };
            if let Some(name) = arguments.name.as_deref() {
                if !site_of_clone(sites, name).is_some_and(|owner| owner.name == site.name) {
                    return (
                        OperationReply::refused(format!(
                            "the clone name '{}' must be '{repo}' or start with '{repo}-', and no longer repository name may own it; the owner of a clone is the repository whose name its directory starts with",
                            shown(name),
                            repo = site.name
                        )),
                        json!({ "repository": site.name }),
                    );
                }
            }
            let outcome = work
                .ops
                .clone_repository(
                    site,
                    &work.dirs,
                    arguments.base_branch.as_deref(),
                    arguments.name.as_deref(),
                )
                .await;
            if let (CloneOutcome::Cloned { path, .. }, Some(task_git)) = (&outcome, &work.task_git)
            {
                task_git.write_clone(&site.name, path);
            }
            let details = json!({ "repository": site.name });
            match &outcome {
                CloneOutcome::Cloned {
                    directory,
                    path,
                    branch,
                } => (
                    OperationReply::applied(
                        outcome.message(),
                        Some(json!({
                            "repository": directory,
                            "path": path,
                            "branch": branch,
                        })),
                    ),
                    json!({ "repository": site.name, "clone": directory, "branch": branch }),
                ),
                _ => (OperationReply::refused(outcome.message()), details),
            }
        }
        OperationName::RepoPushBranch => {
            let arguments: RepoPushBranchArguments = match serde_json::from_value(arguments.clone())
            {
                Ok(arguments) => arguments,
                Err(error) => return (bad_arguments(&error), Value::Null),
            };
            let Some((site, clone)) = clone_of(work, &arguments.repository) else {
                return (unknown_clone(sites, &arguments.repository), Value::Null);
            };
            let outcome = work
                .ops
                .push_new_branch(site, &work.dirs, &clone, &arguments.branch)
                .await;
            let details = json!({
                "repository": site.name,
                "clone": arguments.repository,
                "branch": shown(&arguments.branch),
            });
            match &outcome {
                PushOutcome::Pushed { branch, commit } => (
                    OperationReply::applied(
                        outcome.message(),
                        Some(json!({ "branch": branch, "commit": commit })),
                    ),
                    details,
                ),
                _ => (OperationReply::refused(outcome.message()), details),
            }
        }
        OperationName::RepoOpenMergeRequest => {
            let arguments: RepoOpenMergeRequestArguments =
                match serde_json::from_value(arguments.clone()) {
                    Ok(arguments) => arguments,
                    Err(error) => return (bad_arguments(&error), Value::Null),
                };
            let Some((site, _)) = clone_of(work, &arguments.repository) else {
                return (unknown_clone(sites, &arguments.repository), Value::Null);
            };
            let outcome = work
                .ops
                .open_change_request(
                    site,
                    &work.dirs,
                    work.api.as_ref(),
                    &arguments.branch,
                    &arguments.title,
                    arguments.description.as_deref().unwrap_or_default(),
                    None,
                )
                .await;
            let details = json!({
                "repository": site.name,
                "branch": shown(&arguments.branch),
                "title": shown(&arguments.title),
            });
            match &outcome {
                ChangeRequestOutcome::Opened { url } => (
                    OperationReply::applied(outcome.message(), Some(json!({ "url": url }))),
                    json!({
                        "repository": site.name,
                        "branch": shown(&arguments.branch),
                        "title": shown(&arguments.title),
                        "url": url,
                    }),
                ),
                ChangeRequestOutcome::NotOpened(_) => {
                    (OperationReply::refused(outcome.message()), details)
                }
            }
        }
        _ => (
            OperationReply::refused("not a repository operation"),
            Value::Null,
        ),
    }
}

/// The site of the clone `directory` and the clone's path.
fn clone_of<'a>(work: &'a RepositoryWork, directory: &str) -> Option<(&'a RepoSite, PathBuf)> {
    crate::workspace::conductor_repos::check_directory_name(directory).ok()?;
    let site = site_of_clone(&work.sites, directory)?;
    Some((site, work.dirs.clones.join(directory)))
}

fn parse_arguments<T: serde::de::DeserializeOwned>(arguments: &Value) -> Result<T, OperationReply> {
    serde_json::from_value(arguments.clone()).map_err(|error| bad_arguments(&error))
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
        let described = Value::Array(changes.iter().map(&describe).collect());
        (
            OperationReply {
                status,
                message: summary(changes),
                data: Some(described.clone()),
            },
            described,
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

    /// Handles one call that came through the socket. Called by the drive
    /// loop. The edits run here, in turn. A repository operation waits for
    /// the network, so it runs in a task of its own and replies when done;
    /// the drive loop goes on.
    pub(super) fn handle_operation(&self, call: OperationCall) {
        let OperationCall { request, reply } = call;
        let Some(operation) = repository_operation_of(&request) else {
            let _ = reply.send(self.run_operation(&request));
            return;
        };
        let Some(thread) = self.operations.tokens.thread_of(&request.token) else {
            let _ = reply.send(OperationReply::refused(NO_TURN));
            return;
        };
        let Some(mut work) = self.operations.repositories.clone() else {
            let _ = reply.send(OperationReply::refused(
                "this task has no repositories the conductor may work on",
            ));
            return;
        };
        // The branches the task works on or from, now: no push goes there.
        let branches: Vec<String> = self
            .workspaces
            .headers(&std::collections::BTreeMap::new())
            .into_iter()
            .flat_map(|header| [header.branch, header.base_branch])
            .flatten()
            .collect();
        for site in &mut work.sites {
            site.task_branches.extend(branches.iter().cloned());
        }
        let recorder = self.recorder();
        tokio::spawn(async move {
            let (result, details) =
                run_repository_operation(&work, operation, &request.arguments).await;
            let (text, payload) = operation_record(operation.as_str(), &result, &details);
            match recorder {
                Some(record) => {
                    if let Err(error) = record(&thread, text, payload) {
                        tracing::warn!(%error, operation = operation.as_str(), "an operation of the conductor could not be recorded");
                    }
                }
                None => tracing::warn!(
                    operation = operation.as_str(),
                    "an operation of the conductor could not be recorded: no conductor"
                ),
            }
            let _ = reply.send(result);
        });
    }

    /// What writes `Operation` entries from another task; `None` while the
    /// task has no execution or no conductor.
    fn recorder(&self) -> Option<Recorder> {
        let execution_id = self.execution_id.clone()?;
        let registry = Arc::clone(self.conductor.registry().ok()?);
        Some(Arc::new(move |thread, text, payload| {
            let mut entry = ChatEntry::new(ChatAuthor::Conductor, ChatEntryKind::Operation, text)
                .in_thread(thread);
            entry.payload = Some(payload);
            registry
                .actor(&execution_id)
                .and_then(|actor| actor.append_chat(entry))
                .map(|_| ())
                .map_err(|error| error.to_string())
        }))
    }

    /// Runs one call that came through the socket, in the drive loop.
    pub(super) fn run_operation(&self, request: &OperationRequest) -> OperationReply {
        dispatch(self, &self.operations.tokens, request)
    }
}

/// The longest queued value `task_status` shows, in characters.
const QUEUED_VALUE_SHOWN: usize = 200;

/// The queued variable edits as `task_status` shows them: names and values
/// cut to a safe length, control characters out.
fn queued_edits_view(edits: Option<&crate::persistence::PendingEdits>) -> Value {
    let cut = |text: &str, limit: usize| -> String {
        let clean = narsor_protocol::display::without_unsafe_chars(text);
        if clean.chars().count() > limit {
            format!("{}...", clean.chars().take(limit).collect::<String>())
        } else {
            clean
        }
    };
    Value::Object(
        edits
            .map(|edits| &edits.variables)
            .into_iter()
            .flatten()
            .map(|(name, value)| {
                (
                    cut(name, 64),
                    Value::String(cut(&value.to_string(), QUEUED_VALUE_SHOWN)),
                )
            })
            .collect(),
    )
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
        let queued_edits = match self.engine.store().read_pending_edits(execution_id) {
            Ok(edits) => queued_edits_view(edits.as_ref()),
            Err(error) => json!({ "unreadable": shown(&error.to_string()) }),
        };
        Ok(json!({
            "runner": self.runner_state_of(None, Some(&execution)),
            "workflow_state": execution.current_state,
            "execution_status": execution.status,
            "queued_edits": queued_edits,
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
    /// What the conductor's chat turns see of this endpoint.
    endpoint: Arc<ChatEndpoint>,
    sender: mpsc::Sender<OperationCall>,
    /// What the listener sends into; the drive loop reads it.
    pub calls: mpsc::Receiver<OperationCall>,
    server: Option<OperationServer>,
    /// What the repository operations work on; `None` until the session
    /// sets it.
    repositories: Option<RepositoryWork>,
}

impl Operations {
    pub(super) fn new() -> Self {
        let (sender, calls) = mpsc::channel(QUEUE_DEPTH);
        let endpoint = Arc::new(ChatEndpoint::default());
        Self {
            tokens: Arc::clone(&endpoint.tokens),
            endpoint,
            sender,
            calls,
            server: None,
            repositories: None,
        }
    }

    /// Serves the endpoint the conductor was built with: its chat turns
    /// issue their tokens into it, and this session checks them there.
    pub(super) fn adopt(&mut self, endpoint: Arc<ChatEndpoint>) {
        self.tokens = Arc::clone(&endpoint.tokens);
        self.endpoint = endpoint;
    }

    /// Sets the repositories of the task and the directories the operations
    /// use. `ops` carries the runner's git access.
    pub(super) fn set_repositories(
        &mut self,
        sites: Vec<RepoSite>,
        dirs: RepoDirs,
        ops: RepositoryOps,
    ) {
        self.repositories = Some(RepositoryWork {
            ops: Arc::new(ops),
            api: Arc::new(RestChangeRequests),
            sites,
            dirs,
            task_git: None,
        });
    }

    /// Sets the git access each new clone of a repository gets.
    pub(super) fn set_task_git(&mut self, task_git: Arc<super::task_git::TaskGit>) {
        if let Some(work) = &mut self.repositories {
            work.task_git = Some(task_git);
        }
    }

    /// Replaces the git access and the tokens the operations use.
    pub(super) fn set_repository_ops(&mut self, ops: RepositoryOps) {
        if let Some(work) = &mut self.repositories {
            work.ops = Arc::new(ops);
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
            Ok(server) => {
                self.endpoint.set_socket(Some(server.path.clone()));
                self.server = Some(server);
            }
            Err(error) => tracing::warn!(
                %error,
                path = %path.display(),
                "the operation socket cannot be opened; the conductor has no operations"
            ),
        }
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
            let mut backoff = ACCEPT_BACKOFF_MIN;
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        backoff = ACCEPT_BACKOFF_MIN;
                        tokio::spawn(serve_connection(stream, calls.clone()));
                    }
                    Err(error) if accept_error_is_fatal(&error) => {
                        tracing::warn!(%error, "the operation socket stopped accepting");
                        return;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "the operation socket could not accept a connection; trying again");
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(ACCEPT_BACKOFF_MAX);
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

/// Whether an accept error will not go away by itself: the listener is
/// broken. Others (too many open files, an aborted connection) pass.
fn accept_error_is_fatal(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EBADF | libc::EINVAL | libc::ENOTSOCK)
    )
}

/// One request line in, one reply line out. A client that sends no complete
/// line within `read_timeout` is dropped.
async fn serve_connection(stream: UnixStream, calls: mpsc::Sender<OperationCall>) {
    serve_connection_within(stream, calls, REQUEST_READ_TIMEOUT).await;
}

async fn serve_connection_within(
    stream: UnixStream,
    calls: mpsc::Sender<OperationCall>,
    read_timeout: std::time::Duration,
) {
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    let read = tokio::time::timeout(
        read_timeout,
        BufReader::new(read.take(REQUEST_LIMIT)).read_line(&mut line),
    )
    .await;
    let reply = match read {
        Err(_) | Ok(Ok(0) | Err(_)) => return,
        Ok(Ok(_)) => match serde_json::from_str::<OperationRequest>(&line) {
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
    fn a_refused_edit_and_a_repository_call_on_the_wrong_path_are_recorded_as_refused() {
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
        assert!(clone.message.contains("not available on this path"));
        for reply in [&edit, &clone, &malformed] {
            assert_eq!(reply.status, OperationStatus::Refused);
        }
        assert_eq!(host.records.borrow().len(), 3);
    }

    #[test]
    fn a_clone_belongs_to_the_longest_repository_name_it_starts_with() {
        let site = |name: &str| RepoSite {
            name: name.to_string(),
            remote_url: String::new(),
            workspace_dir: PathBuf::new(),
            task_branches: Vec::new(),
        };
        let sites = [site("app"), site("app-web"), site("docs")];
        let owner =
            |directory: &str| site_of_clone(&sites, directory).map(|site| site.name.as_str());

        assert_eq!(owner("app"), Some("app"));
        assert_eq!(owner("app-spike"), Some("app"));
        assert_eq!(owner("app-web-spike"), Some("app-web"));
        assert_eq!(owner("application"), None);
        assert_eq!(owner("other"), None);
    }

    #[test]
    fn the_git_time_limit_can_be_set_within_bounds_only() {
        let seconds = |value| timeout_override(value).map(|limit| limit.as_secs());

        assert_eq!(seconds(Some("90")), Some(90));
        assert_eq!(seconds(Some(" 1200 ")), Some(1200));
        for value in [None, Some("5"), Some("1201"), Some("soon"), Some("")] {
            assert_eq!(seconds(value), None, "{value:?}");
        }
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

    #[tokio::test]
    async fn a_client_that_sends_no_request_line_is_dropped_after_the_read_timeout() {
        let (client, server) = UnixStream::pair().unwrap();
        let (sender, _calls) = mpsc::channel(1);

        let served = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            serve_connection_within(server, sender, std::time::Duration::from_millis(50)),
        )
        .await;

        assert!(served.is_ok(), "an idle client does not hold the task");
        drop(client);
    }

    #[tokio::test]
    async fn a_clone_name_that_another_repository_owns_is_refused() {
        let site = |name: &str| RepoSite {
            name: name.to_string(),
            remote_url: String::new(),
            workspace_dir: PathBuf::new(),
            task_branches: Vec::new(),
        };
        let work = RepositoryWork {
            ops: Arc::new(RepositoryOps::new(
                crate::workspace::GitAccess::PinnedOnly {
                    home: PathBuf::from("/nonexistent"),
                },
                crate::workspace::conductor_repos::RepositoryTokens::none(),
            )),
            api: Arc::new(RestChangeRequests),
            sites: vec![site("app"), site("app-web")],
            dirs: RepoDirs {
                clones: PathBuf::from("/nonexistent/clones"),
                mirrors: PathBuf::from("/nonexistent/mirrors"),
            },
            task_git: None,
        };

        let (reply, _) = repository_operation(
            &work,
            OperationName::RepoClone,
            &json!({ "repository": "app", "name": "app-web" }),
        )
        .await;

        assert_eq!(reply.status, OperationStatus::Refused);
        assert!(
            reply.message.contains("must be 'app' or start with 'app-'"),
            "{}",
            reply.message
        );
    }

    #[test]
    fn queued_edits_are_shown_with_short_names_and_values() {
        let edits = crate::persistence::PendingEdits::new(
            json!({ "mode": "careful", "notes": "n".repeat(500) })
                .as_object()
                .unwrap()
                .clone(),
        );

        let view = queued_edits_view(Some(&edits));

        assert_eq!(view["mode"], "\"careful\"");
        assert!(view["notes"].as_str().unwrap().chars().count() <= QUEUED_VALUE_SHOWN + 3);
        assert_eq!(queued_edits_view(None), json!({}));
    }
}
