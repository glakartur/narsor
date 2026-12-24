//! The read-only runner (R8, R10, R11): the short path `narsor-runner
//! --read-only` takes instead of [`super::run`].
//!
//! A task without a working runner still has a storage with its
//! conversations, its events and its conductor's chat. A reader is what
//! answers the control plane's reads of it, so the control plane never opens
//! a storage itself. It is the same binary on the same storage, but it
//! cannot change what the storage says about the work:
//!
//! 1. takes the storage's runner lock ([`TaskStorage::lock_for_reading`]),
//!    so it never runs beside a runner that works there. The lock file must
//!    exist already; nothing is created or opened for writing, on a read-only
//!    mount too;
//! 2. finds the initialization marker and the launch spec on the storage;
//! 3. long-polls with `read_only` set and answers only page, event,
//!    conductor, details and state reads, until the directive is anything but `continue` or the
//!    control plane refuses its credential.
//!
//! It skips every step of a working start that writes: no directory
//! preparation, secrets, initialization, Claude profile, session record,
//! default-harness question, Engine, reconciliation, snapshot or report, and
//! no input, command, material or outbox. An action that was in flight when
//! the last runner died stays exactly as it was (R10): it is neither marked
//! `Unknown` nor started again, and the process group the dead runner left is
//! not looked at.
//!
//! A reader that cannot read — the lock is taken, the storage was never
//! initialized, its state does not load — does not wait: it asks the control
//! plane once for the reads waiting for it, fails each with the reason
//! ([`fail_read`]) and exits with a [`RunnerProblem`].

use std::any::Any;
use std::time::Duration;

use crate::api::ClientError;
use crate::controller_client::{
    ConductorReadRequest, ConversationPageRequest, ExecutionDetailsRequest, ExecutionEventsPage,
    ExecutionEventsRequest, ExecutionStateRequest, RelayFailure, RunnerDirective, RunnerPollQuery,
    RunnerPollResponse, STATE_TOO_LARGE,
};
use crate::persistence::ExecutionStore;
use narsor_protocol::controller::RunnerProblem;

use super::storage::InitializationMarker;
use super::{
    Link, RunnerConfig, RunnerError, RunnerExit, RunnerTiming, TaskStorage,
    PROBLEM_READER_UNAVAILABLE,
};

/// Why a reader's conductor view says no conductor works: a reader never
/// runs one.
const NO_CONDUCTOR: &str = "the task is not running; this is its stored chat";

/// What a reader asks of a storage before it reads: the runner lock, the
/// initialization marker and the store. A trait so the decision to refuse a
/// storage can be checked by the calls it makes, without a lock file.
pub(super) trait ReaderStorage {
    /// Takes the runner lock for reading; the guard is held until the reader
    /// exits.
    fn lock_for_reading(&self) -> Result<Box<dyn Any + Send>, RunnerError>;
    fn marker(&self) -> Result<Option<InitializationMarker>, RunnerError>;
    fn store(&self) -> ExecutionStore;
}

impl ReaderStorage for TaskStorage {
    fn lock_for_reading(&self) -> Result<Box<dyn Any + Send>, RunnerError> {
        TaskStorage::lock_for_reading(self).map(|lock| Box::new(lock) as Box<dyn Any + Send>)
    }

    fn marker(&self) -> Result<Option<InitializationMarker>, RunnerError> {
        TaskStorage::marker(self)
    }

    fn store(&self) -> ExecutionStore {
        TaskStorage::store(self)
    }
}

/// What a reader holds once its storage is open.
struct Opened {
    /// Held until the reader exits.
    _lock: Box<dyn Any + Send>,
    store: ExecutionStore,
    execution_id: Option<String>,
}

/// Runs a read-only runner to its end.
pub(super) async fn run(config: RunnerConfig) -> Result<RunnerExit, RunnerError> {
    run_on(&TaskStorage::new(&config.storage), config).await
}

/// Runs a read-only runner on the storage it is given.
async fn run_on(
    storage: &impl ReaderStorage,
    config: RunnerConfig,
) -> Result<RunnerExit, RunnerError> {
    let mut link = Link::new(&config);
    let opened = match open(storage, &config) {
        Ok(opened) => opened,
        Err(error) => return Ok(refuse_reads(&mut link, &config.timing, error).await),
    };
    Ok(serve(opened, link, &config.timing).await)
}

/// Locks the storage and checks it is one a runner worked on.
fn open(storage: &impl ReaderStorage, config: &RunnerConfig) -> Result<Opened, RunnerError> {
    let lock = storage.lock_for_reading()?;
    let marker = storage
        .marker()?
        .ok_or_else(|| RunnerError::StorageNotInitialized(config.storage.clone()))?;
    if marker.task_id != config.task_id.as_str() {
        return Err(RunnerError::ForeignStorage(format!(
            "it was initialized for task '{}', not '{}'",
            marker.task_id, config.task_id
        )));
    }
    let store = storage.store();
    store
        .load_task_launch_spec(&config.task_id)?
        .ok_or_else(|| RunnerError::LaunchSpec("the storage holds no launch spec".to_string()))?;
    let mut executions = store.list_execution_ids()?;
    let execution_id = match executions.len() {
        0 => None,
        1 => executions.pop(),
        _ => return Err(RunnerError::SeveralExecutions(executions.join(", "))),
    };
    Ok(Opened {
        _lock: lock,
        store,
        execution_id,
    })
}

fn exit_problem(message: String) -> RunnerExit {
    tracing::error!(%message, "the read-only runner cannot read");
    RunnerExit::Problem(RunnerProblem {
        code: PROBLEM_READER_UNAVAILABLE.to_string(),
        message,
    })
}

/// The reads waiting for a reader that cannot read are failed with the
/// reason, once; then it exits. No snapshot goes out: a reader reports
/// nothing about the task.
async fn refuse_reads(link: &mut Link, timing: &RunnerTiming, error: RunnerError) -> RunnerExit {
    let reason = error.to_string();
    if let Some(client) = link.client() {
        let query = poll_query(timing.poll_wait);
        match client.poll_with(&query).await {
            Ok(response) => {
                let ids = waiting_request_ids(response);
                for request_id in ids {
                    fail_read(link, timing, &request_id, &reason).await;
                }
            }
            Err(error) => link.failed(&error, timing),
        }
    }
    exit_problem(reason)
}

/// The ids of the reads an answer hands out, of every kind.
fn waiting_request_ids(response: RunnerPollResponse) -> Vec<String> {
    response
        .conversation_pages
        .into_iter()
        .map(|request| request.request_id)
        .chain(
            response
                .execution_events
                .into_iter()
                .map(|request| request.request_id),
        )
        .chain(
            response
                .conductor_reads
                .into_iter()
                .map(|request| request.request_id),
        )
        .chain(
            response
                .execution_details
                .into_iter()
                .map(|request| request.request_id),
        )
        .chain(
            response
                .execution_states
                .into_iter()
                .map(|request| request.request_id),
        )
        .collect()
}

fn poll_query(wait: Duration) -> RunnerPollQuery {
    RunnerPollQuery {
        wait_secs: Some(wait.as_secs()),
        defer_materials: true,
        ..RunnerPollQuery::default()
    }
}

/// The poll loop of a reader whose storage is open.
async fn serve(opened: Opened, mut link: Link, timing: &RunnerTiming) -> RunnerExit {
    loop {
        if !link.ready() {
            tokio::time::sleep_until(link.next_attempt).await;
        }
        if link.renew_due(timing.renew_margin) {
            link.renew(timing).await;
        }
        let Some(client) = link.client() else {
            return exit_problem("the runner credential cannot be read".into());
        };
        match client.poll_with(&poll_query(timing.poll_wait)).await {
            Ok(response) => {
                link.succeeded();
                link.expires_at = Some(response.credential_expires_at);
                if let Some(exit) = answer(&opened, &mut link, timing, response).await {
                    return exit;
                }
            }
            Err(ClientError::Unauthorized) => {
                return exit_problem("the control plane refused the credential".into());
            }
            Err(error) => link.failed(&error, timing),
        }
    }
}

/// Acts on one poll answer: the directive first, the reads after. `Some`
/// when the reader is done.
async fn answer(
    opened: &Opened,
    link: &mut Link,
    timing: &RunnerTiming,
    response: RunnerPollResponse,
) -> Option<RunnerExit> {
    if response.directive != RunnerDirective::Continue {
        // Whatever comes next may work on this storage: let go of it now.
        tracing::info!(directive = ?response.directive, "the read-only runner is told to stop");
        return Some(RunnerExit::Stopped { clean: true });
    }
    let store = &opened.store;
    let Some(execution_id) = opened.execution_id.as_deref() else {
        let ids = waiting_request_ids(response);
        for request_id in ids {
            fail_read(link, timing, &request_id, "the task has no execution yet").await;
        }
        return None;
    };
    for request in response.conversation_pages {
        serve_page(link, timing, store, execution_id, request).await;
    }
    for request in response.execution_events {
        serve_events(link, timing, store, execution_id, request).await;
    }
    for request in response.conductor_reads {
        serve_conductor_read(link, timing, store, execution_id, request, |view| {
            view.without_conductor(NO_CONDUCTOR)
        })
        .await;
    }
    for request in response.execution_details {
        serve_details(link, timing, store, execution_id, request).await;
    }
    for request in response.execution_states {
        serve_state(link, timing, store, execution_id, request).await;
    }
    None
}

// What a working runner and a reader both answer. Only reads of the store:
// the same functions serve both, so a reader's entry numbers are the live
// runner's.

/// Uploads one bounded conversation page an owner waits for.
pub(super) async fn serve_page(
    link: &mut Link,
    timing: &RunnerTiming,
    store: &ExecutionStore,
    execution_id: &str,
    request: ConversationPageRequest,
) {
    let Some(client) = link.client() else {
        return;
    };
    let read = store.conversation_store(execution_id).read(
        &request.attempt_id,
        request.from_entry,
        usize::try_from(request.byte_budget).unwrap_or(usize::MAX),
    );
    let page = match read {
        Ok(snapshot) => crate::api::conversation_response_from_snapshot(snapshot),
        Err(error) => {
            tracing::warn!(%error, attempt = %request.attempt_id, "cannot read a conversation page");
            fail_read(link, timing, &request.request_id, &error.to_string()).await;
            return;
        }
    };
    if let Err(error) = client
        .upload_conversation_page(&request.request_id, &page)
        .await
    {
        link.failed(&error, timing);
    }
}

/// Uploads the execution's events an owner waits for: those after the
/// requested sequence, at most the requested number.
pub(super) async fn serve_events(
    link: &mut Link,
    timing: &RunnerTiming,
    store: &ExecutionStore,
    execution_id: &str,
    request: ExecutionEventsRequest,
) {
    let Some(client) = link.client() else {
        return;
    };
    let page = match events_page(store, execution_id, &request) {
        Ok(page) => page,
        Err(error) => {
            tracing::warn!(%error, "cannot read the execution events");
            fail_read(link, timing, &request.request_id, &error.to_string()).await;
            return;
        }
    };
    if let Err(error) = client
        .upload_execution_events(&request.request_id, &page)
        .await
    {
        link.failed(&error, timing);
    }
}

/// The events an events read asks for: those after the requested sequence,
/// at most the requested number.
pub(super) fn events_page(
    store: &ExecutionStore,
    execution_id: &str,
    request: &ExecutionEventsRequest,
) -> Result<ExecutionEventsPage, crate::persistence::PersistenceError> {
    let (events, has_more) = store
        .event_log(execution_id)
        .read_after(request.after, request.limit as usize)?;
    Ok(ExecutionEventsPage { events, has_more })
}

/// Uploads the details of the execution an owner waits for: its context
/// variables, the conductor's summary and activity, a failed step's problem.
pub(super) async fn serve_details(
    link: &mut Link,
    timing: &RunnerTiming,
    store: &ExecutionStore,
    execution_id: &str,
    request: ExecutionDetailsRequest,
) {
    let Some(client) = link.client() else {
        return;
    };
    let details = match crate::api::execution_details(store, execution_id) {
        Ok(details) => details,
        Err(error) => {
            tracing::warn!(%error, "cannot read the execution's details");
            fail_read(link, timing, &request.request_id, &error.to_string()).await;
            return;
        }
    };
    if let Err(error) = client
        .upload_execution_details(&request.request_id, &details)
        .await
    {
        link.failed(&error, timing);
    }
}

/// Uploads the complete state of the execution an owner waits for: its
/// context, the local values of each step, the conductor's state. A state
/// the control plane refuses as too large fails the read: sending it again
/// on every poll could not succeed and would only slow the link.
pub(super) async fn serve_state(
    link: &mut Link,
    timing: &RunnerTiming,
    store: &ExecutionStore,
    execution_id: &str,
    request: ExecutionStateRequest,
) {
    let Some(client) = link.client() else {
        return;
    };
    let state = match crate::api::execution_state(store, execution_id) {
        Ok(state) => state,
        Err(error) => {
            tracing::warn!(%error, "cannot read the execution's state");
            fail_read(link, timing, &request.request_id, &error.to_string()).await;
            return;
        }
    };
    let too_large = serde_json::to_vec(&state)
        .map(|body| body.len() > narsor_protocol::controller::MAX_EXECUTION_STATE_BODY)
        .unwrap_or(false);
    if too_large {
        fail_read(link, timing, &request.request_id, "state too large to send").await;
        return;
    }
    match client
        .upload_execution_state(&request.request_id, &state)
        .await
    {
        Ok(_) => {}
        Err(error) => match refused_state_reason(&error) {
            Some(reason) => fail_read(link, timing, &request.request_id, reason).await,
            None => link.failed(&error, timing),
        },
    }
}

fn refused_state_reason(error: &ClientError) -> Option<&'static str> {
    match error {
        ClientError::Request { code, .. } if code == STATE_TOO_LARGE => {
            Some("state too large to send")
        }
        _ => None,
    }
}

/// Uploads the conductor's state an owner waits for; `describe` says whether
/// a conductor works (the live runner knows, a reader never has one).
pub(super) async fn serve_conductor_read(
    link: &mut Link,
    timing: &RunnerTiming,
    store: &ExecutionStore,
    execution_id: &str,
    request: ConductorReadRequest,
    describe: impl FnOnce(crate::conductor::ConductorView) -> crate::conductor::ConductorView,
) {
    let Some(client) = link.client() else {
        return;
    };
    let view = match conductor_view(store, execution_id, &request, describe) {
        Ok(view) => view,
        Err(error) => {
            tracing::warn!(%error, "cannot read the conductor's state");
            fail_read(link, timing, &request.request_id, &error.to_string()).await;
            return;
        }
    };
    if let Err(error) = client
        .upload_conductor_read(&request.request_id, &view)
        .await
    {
        link.failed(&error, timing);
    }
}

/// The conductor's state a conductor read asks for, with what `describe`
/// says beside it.
pub(super) fn conductor_view(
    store: &ExecutionStore,
    execution_id: &str,
    request: &ConductorReadRequest,
    describe: impl FnOnce(crate::conductor::ConductorView) -> crate::conductor::ConductorView,
) -> Result<crate::conductor::ConductorView, crate::persistence::PersistenceError> {
    let view = crate::conductor::ConductorView::read(
        store,
        execution_id,
        request
            .thread
            .as_deref()
            .unwrap_or(crate::conductor::MAIN_THREAD_ID),
        request.after,
        request.limit as usize,
    )?;
    Ok(describe(view))
}

/// Tells the control plane that the read `request_id` cannot be answered, so
/// its owner hears so now and the request stops being offered to every poll.
pub(super) async fn fail_read(
    link: &mut Link,
    timing: &RunnerTiming,
    request_id: &str,
    reason: &str,
) {
    let Some(client) = link.client() else {
        return;
    };
    let failure = RelayFailure {
        reason: reason.to_string(),
    };
    if let Err(error) = client.upload_relay_failure(request_id, &failure).await {
        link.failed(&error, timing);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::*;
    use crate::domain::{EventData, TaskId};
    use crate::runner::HarnessHome;

    /// A directory that deletes itself.
    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("narsor-reader-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn task() -> TaskId {
        TaskId::parse("task-1").unwrap()
    }

    /// A reader's configuration; its credential file is not there, so the
    /// control plane is never reached.
    fn reader_config() -> RunnerConfig {
        RunnerConfig {
            task_id: task(),
            storage: PathBuf::from("/storage"),
            launch_digest: None,
            environment_digest: None,
            control_plane: "http://control-plane.invalid".to_string(),
            credential_file: PathBuf::from("/no-credential"),
            secrets_dir: None,
            secret_grants: Vec::new(),
            harness_home: HarnessHome::default(),
            component_start: Vec::new(),
            image_outdated: false,
            agent_args: Default::default(),
            conductor_profile: Default::default(),
            incarnation: "reader-1".to_string(),
            timing: RunnerTiming::default(),
            contract: crate::runner::BaseImageContract::default(),
            read_only: true,
            pinned_git_credential_only: false,
            ssh_host_keys: None,
        }
    }

    /// A storage that answers each call with what the test sets and records
    /// the calls it gets, in order.
    struct FakeStorage {
        lock: fn() -> Result<(), RunnerError>,
        marker: fn() -> Result<Option<InitializationMarker>, RunnerError>,
        calls: Mutex<Vec<&'static str>>,
    }

    impl FakeStorage {
        fn new(
            lock: fn() -> Result<(), RunnerError>,
            marker: fn() -> Result<Option<InitializationMarker>, RunnerError>,
        ) -> Self {
            Self {
                lock,
                marker,
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<&'static str> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl ReaderStorage for FakeStorage {
        fn lock_for_reading(&self) -> Result<Box<dyn Any + Send>, RunnerError> {
            self.calls.lock().unwrap().push("lock_for_reading");
            (self.lock)().map(|()| Box::new(()) as Box<dyn Any + Send>)
        }

        fn marker(&self) -> Result<Option<InitializationMarker>, RunnerError> {
            self.calls.lock().unwrap().push("marker");
            (self.marker)()
        }

        fn store(&self) -> ExecutionStore {
            self.calls.lock().unwrap().push("store");
            panic!("a reader that cannot read never opens the store");
        }
    }

    /// Runs a reader on the storage; checks that it ends with the problem
    /// code of a reader that cannot read, and returns the reason.
    async fn unavailable_reader(storage: &FakeStorage) -> String {
        let exit = run_on(storage, reader_config()).await.unwrap();
        let RunnerExit::Problem(problem) = exit else {
            panic!("a problem: {exit:?}");
        };
        assert_eq!(problem.code, PROBLEM_READER_UNAVAILABLE);
        problem.message
    }

    fn busy() -> Result<(), RunnerError> {
        Err(RunnerError::StorageBusy(PathBuf::from("/storage")))
    }

    fn never_used() -> Result<(), RunnerError> {
        Err(RunnerError::StorageNotInitialized(PathBuf::from(
            "/storage",
        )))
    }

    fn locked() -> Result<(), RunnerError> {
        Ok(())
    }

    fn no_marker() -> Result<Option<InitializationMarker>, RunnerError> {
        Ok(None)
    }

    /// A storage another runner holds is not waited for: the reader says it
    /// cannot read and asks the storage for nothing more than the lock.
    #[tokio::test]
    async fn a_read_only_runner_on_a_busy_storage_says_so_and_exits() {
        let storage = FakeStorage::new(busy, no_marker);

        let reason = unavailable_reader(&storage).await;

        assert!(reason.contains("in use by another runner"), "{reason}");
        assert_eq!(storage.calls(), vec!["lock_for_reading"]);
    }

    /// A storage no runner ever finished initializing is not made into one
    /// by a read, whether its lock file or its marker is what is missing.
    #[tokio::test]
    async fn a_read_only_runner_on_an_uninitialized_storage_says_so() {
        let without_lock_file = FakeStorage::new(never_used, no_marker);
        let reason = unavailable_reader(&without_lock_file).await;
        assert!(reason.contains("never initialized"), "{reason}");
        assert_eq!(without_lock_file.calls(), vec!["lock_for_reading"]);

        let without_marker = FakeStorage::new(locked, no_marker);
        let reason = unavailable_reader(&without_marker).await;
        assert!(reason.contains("never initialized"), "{reason}");
        assert_eq!(without_marker.calls(), vec!["lock_for_reading", "marker"]);
    }

    /// An events read is answered with the events after the asked sequence,
    /// at most the asked number, and says whether more follow.
    #[test]
    fn an_events_read_gets_the_page_it_asked_for() {
        let root = TempRoot::new();
        let store = ExecutionStore::new(&root.0);
        let log = store.event_log("exec-1");
        let execution_id = "exec-1".to_string();
        for state in ["a", "b", "c", "d", "e"] {
            log.append_next(
                &execution_id,
                EventData::StateEntered {
                    state_id: state.to_string(),
                },
            )
            .unwrap();
        }
        let request = |after, limit| ExecutionEventsRequest {
            request_id: "read-1".to_string(),
            after,
            limit,
        };

        let page = events_page(&store, "exec-1", &request(2, 2)).unwrap();
        let sequences: Vec<u64> = page.events.iter().map(|event| event.sequence).collect();
        assert_eq!(sequences, vec![3, 4]);
        assert!(page.has_more);

        let page = events_page(&store, "exec-1", &request(4, 10)).unwrap();
        let sequences: Vec<u64> = page.events.iter().map(|event| event.sequence).collect();
        assert_eq!(sequences, vec![5]);
        assert!(!page.has_more);
    }

    /// A reader's conductor view is the stored chat, without a conductor.
    #[test]
    fn a_readers_conductor_view_says_no_conductor_runs() {
        let root = TempRoot::new();
        let store = ExecutionStore::new(&root.0);
        let request = ConductorReadRequest {
            request_id: "read-1".to_string(),
            after: 0,
            limit: 10,
            thread: None,
        };

        let view = conductor_view(&store, "exec-1", &request, |view| {
            view.without_conductor(NO_CONDUCTOR)
        })
        .unwrap();

        assert!(!view.available);
        assert_eq!(view.unavailable_reason.as_deref(), Some(NO_CONDUCTOR));
        assert!(view.chat.is_empty());
    }

    #[test]
    fn a_reader_without_an_execution_fails_state_reads_like_the_other_kinds() {
        let response = |extra: serde_json::Value| -> RunnerPollResponse {
            let mut answer = serde_json::json!({
                "directive": "continue",
                "generation": 1,
                "runner_state": "running",
                "inputs": [],
                "credential_expires_at": "2026-11-22T00:00:00Z",
                "launch": { "incarnation": "reader-1", "launch_generation": 1 },
                "execution_details": [{ "request_id": "details-1" }],
            });
            answer
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            serde_json::from_value(answer).unwrap()
        };

        assert_eq!(
            waiting_request_ids(response(serde_json::json!({}))),
            vec!["details-1"]
        );
        assert_eq!(
            waiting_request_ids(response(serde_json::json!({
                "execution_states": [{ "request_id": "state-1" }],
            }))),
            vec!["details-1", "state-1"]
        );
    }

    #[test]
    fn only_a_state_refused_as_too_large_ends_the_read() {
        let cases = [
            (
                ClientError::Request {
                    code: STATE_TOO_LARGE.to_string(),
                    message: "too large".to_string(),
                },
                Some("state too large to send"),
            ),
            (
                ClientError::Unavailable("connection reset".to_string()),
                None,
            ),
            (
                ClientError::Degraded {
                    code: "busy".to_string(),
                    message: "later".to_string(),
                    retry_after: None,
                },
                None,
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(refused_state_reason(&error), expected, "{error}");
        }
    }
}
