//! Runner traffic must not stall the rest of the control plane.
//!
//! Each test holds the store lock of one task from outside, the way a slow
//! write does, while runners go on polling and reporting. The runtime has
//! two async workers, so a handler that waits for the lock on a worker takes
//! that worker from every other request. The requests go through the real
//! routers and the real service on a temporary directory, with no network.
//!
//! Timers cannot fire while every worker is blocked, so the tests wait on
//! the test thread (`std::thread::sleep`) and measure with the real clock.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration as StdDuration, Instant};

use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, StatusCode};
use axum::middleware;
use axum::response::Response;
use axum::Router;
use chrono::{Duration, Utc};
use narsor_engine::controller_protocol::credentials::RunnerRole;
use narsor_engine::controller_protocol::{ProtocolConfig, ProtocolService, LOCAL_OWNER};
use narsor_engine::domain::{
    GitIdentity, ResolvedEnvironment, ResourceProfile, TaskId, TaskLaunchSpec, TaskRepository,
    TaskRepositorySource, TaskWorkspace,
};
use narsor_engine::orchestration::{ControlPlane, NewTask, OwnerRef};
use narsor_engine::persistence::lock::FileLock;
use narsor_engine::persistence::ServerStatePaths;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::egress_filter_http::egress_filter_routes;
use super::http::{controller_routes, owner_routes, runner_routes};
use super::test_support::NoLaunches;
use crate::auth_gate::{require_owner, OwnerAuth};

mod route_invariant;

const OWNER_TOKEN: &str = "owner-token";

/// The async workers of the runtime of each test.
const WORKERS: usize = 2;

/// How long the stalled write of the first test holds its task's lock.
const SLOW_WRITE: StdDuration = StdDuration::from_secs(5);

/// How long an owner request may take: the owner client's own limit.
const OWNER_LIMIT: StdDuration = StdDuration::from_millis(800);

/// Long enough for the polls of the locked task to reach the workers.
const SETTLE: StdDuration = StdDuration::from_millis(300);

/// A task and the credentials of its runner and of its Pod's egress filter.
struct Runner {
    task_id: TaskId,
    token: String,
    reporter: String,
    /// The last snapshot sequence sent, shared by every sender of this runner.
    sequence: Arc<AtomicU64>,
}

struct Fixture {
    root: PathBuf,
    service: Arc<ProtocolService>,
    runners: Vec<Runner>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    /// A control plane with `tasks` queued tasks, each with a runner session.
    fn new(tasks: usize) -> Self {
        Self::configured(tasks, |_| {})
    }

    /// [`Self::new`] with a changed protocol policy: shorter limits, so a
    /// test need not wait out the real ones.
    fn configured(tasks: usize, change: impl FnOnce(&mut ProtocolConfig)) -> Self {
        let mut config = ProtocolConfig::default();
        change(&mut config);
        let unique = uuid::Uuid::new_v4().simple().to_string();
        let root =
            std::env::temp_dir().join(format!("narsor-runner-http-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let service = Arc::new(ProtocolService::with_config(
            ControlPlane::new(ServerStatePaths::new(root.join("state"))),
            Arc::new(NoLaunches::over(root.join("catalog"))),
            config,
        ));
        let runners = (0..tasks)
            .map(|index| {
                // Unique, so that a test finds its own lines in the shared log.
                let task_id = TaskId::parse(format!("task-{index:02}-{}", &unique[..8])).unwrap();
                service
                    .control_plane()
                    .create_task(NewTask::new(
                        task_id.clone(),
                        OwnerRef::new(LOCAL_OWNER),
                        launch_spec(),
                    ))
                    .unwrap();
                let issued = service
                    .credentials()
                    .issue_session_with_reporter(
                        RunnerRole::Worker,
                        &task_id,
                        "pod-1",
                        1,
                        0,
                        Duration::hours(1),
                        true,
                    )
                    .unwrap();
                Runner {
                    task_id,
                    token: issued.credential.expose().to_string(),
                    reporter: issued.reporter.unwrap().expose().to_string(),
                    sequence: Arc::new(AtomicU64::new(0)),
                }
            })
            .collect();
        Self {
            root,
            service,
            runners,
        }
    }

    /// The daemon's arrangement: runner, egress filter and controller
    /// routes behind their gates, owner routes behind the owner gate.
    fn router(&self) -> Router {
        runner_routes(Arc::clone(&self.service))
            .merge(egress_filter_routes(Arc::clone(&self.service)))
            .merge(controller_routes(Arc::clone(&self.service)))
            .merge(
                owner_routes(Arc::clone(&self.service)).layer(middleware::from_fn_with_state(
                    OwnerAuth::Trusted {
                        token: OWNER_TOKEN.to_string(),
                    },
                    require_owner,
                )),
            )
    }

    /// Holds the task's store lock until the guard drops or `at_most` passes.
    fn hold_lock(&self, runner: &Runner, at_most: StdDuration) -> HeldLock {
        let paths = ServerStatePaths::new(self.root.join("state"));
        let lock =
            FileLock::acquire(paths.orchestration_task_lock_file(runner.task_id.as_str())).unwrap();
        let (release, released) = mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let _ = released.recv_timeout(at_most);
            drop(lock);
        });
        HeldLock {
            release: Some(release),
            thread: Some(thread),
        }
    }
}

struct HeldLock {
    release: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        drop(self.release.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Tells the sender loops to end, also when a test fails.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn launch_spec() -> TaskLaunchSpec {
    let workspace = TaskWorkspace::single(TaskRepository::new(
        "narsor",
        TaskRepositorySource::Git(Box::new(GitIdentity {
            repository: Some("narsor".to_string()),
            remote_url: "https://example.com/narsor.git".to_string(),
            commit: "614c3a8".repeat(5) + "abcde",
            git_ref: None,
            ref_origin: None,
            credential: None,
        })),
    ));
    TaskLaunchSpec::new(
        "steps",
        1,
        json!({}),
        workspace,
        ResolvedEnvironment::harness_only("claude-code"),
        ResourceProfile::new(1000, 2048),
    )
}

fn request(method: &str, uri: &str, token: &str, body: Option<Value>) -> Request {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap())),
        None => builder.body(Body::empty()),
    }
    .unwrap()
}

/// What a runner sends as a heartbeat: the next sequence, nothing else new.
async fn send_snapshot(router: Router, runner: &Runner) -> Response {
    send_snapshot_with(router, runner, json!({})).await
}

/// A snapshot request whose body never yields; `polled` records whether
/// anyone read it.
fn stalled_snapshot_request(runner: &Runner, polled: &Arc<AtomicBool>) -> Request {
    let polled = Arc::clone(polled);
    let stream = futures::stream::poll_fn(move |_| {
        polled.store(true, Ordering::SeqCst);
        std::task::Poll::<Option<Result<axum::body::Bytes, std::io::Error>>>::Pending
    });
    Request::builder()
        .method("POST")
        .uri("/runner/v1/snapshots")
        .header(header::AUTHORIZATION, format!("Bearer {}", runner.token))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from_stream(stream))
        .unwrap()
}

/// A snapshot with the next sequence and the fields of `extra` added.
async fn send_snapshot_with(router: Router, runner: &Runner, extra: Value) -> Response {
    let sequence = runner.sequence.fetch_add(1, Ordering::SeqCst) + 1;
    let mut body = json!({
        "snapshot_sequence": sequence,
        "execution_status": "running",
        "event_cursor": sequence,
        "observed_at": Utc::now(),
    });
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let uri = "/runner/v1/snapshots";
    router
        .oneshot(request("POST", uri, &runner.token, Some(body)))
        .await
        .unwrap()
}

/// A runner's long-poll of one second.
async fn send_poll(router: Router, runner: &Runner) -> Response {
    let uri = "/runner/v1/poll?wait_secs=1";
    router
        .oneshot(request("GET", uri, &runner.token, None))
        .await
        .unwrap()
}

/// One loop of a runner until told to stop: its snapshot sender or its
/// long-poll. A runner runs both at once, so a stuck snapshot does not keep
/// its poll from reaching the control plane.
fn spawn_loop(
    router: Router,
    runner: &Runner,
    stop: &Arc<AtomicBool>,
    poll: bool,
) -> tokio::task::JoinHandle<()> {
    let runner = Runner {
        task_id: runner.task_id.clone(),
        token: runner.token.clone(),
        reporter: runner.reporter.clone(),
        sequence: Arc::clone(&runner.sequence),
    };
    let stop = Arc::clone(stop);
    tokio::spawn(async move {
        while !stop.load(Ordering::SeqCst) {
            if poll {
                send_poll(router.clone(), &runner).await;
            } else {
                send_snapshot(router.clone(), &runner).await;
            }
        }
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_owner_task_list_answers_in_time_while_runners_wait_on_a_locked_task() {
    let fx = Fixture::new(20);
    let router = fx.router();
    let stop = StopOnDrop(Arc::new(AtomicBool::new(false)));
    let held = fx.hold_lock(&fx.runners[0], SLOW_WRITE);

    // The locked task has more polls than the runtime has workers: stuck
    // requests can take all of them. They start first and get a moment, so
    // that no other request wins a worker before them.
    let mut senders: Vec<_> = (0..2 * WORKERS)
        .map(|_| spawn_loop(router.clone(), &fx.runners[0], &stop.0, true))
        .collect();
    std::thread::sleep(SETTLE);

    // Every runner reports and polls, the locked task's runner too.
    senders.push(spawn_loop(router.clone(), &fx.runners[0], &stop.0, false));
    for runner in &fx.runners[1..] {
        senders.push(spawn_loop(router.clone(), runner, &stop.0, false));
        senders.push(spawn_loop(router.clone(), runner, &stop.0, true));
    }
    std::thread::sleep(SETTLE);

    // Timed from here on the test thread: the wait for a free worker counts.
    let started = Instant::now();
    let owner = {
        let router = router.clone();
        tokio::spawn(async move {
            router
                .oneshot(request("GET", "/control/v1/tasks", OWNER_TOKEN, None))
                .await
                .unwrap()
        })
    };
    let response = owner.await.unwrap();
    let elapsed = started.elapsed();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list["tasks"].as_array().unwrap().len(), fx.runners.len());
    assert!(
        elapsed < OWNER_LIMIT,
        "the task list took {elapsed:?} while one task's lock was held"
    );

    drop(stop);
    drop(held);
    for sender in senders {
        sender.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_snapshot_of_one_task_is_accepted_while_another_tasks_lock_is_held() {
    // The time limit of a store step of a runner request.
    const ANSWER_LIMIT: StdDuration = StdDuration::from_secs(5);

    let fx = Fixture::new(2);
    let router = fx.router();
    // Longer than the answer limit, so that waiting out the lock fails the
    // test; the guard frees the lock as soon as the answer is in.
    let held = fx.hold_lock(&fx.runners[0], ANSWER_LIMIT + StdDuration::from_secs(1));

    // Polls of the locked task, as many as the runtime has workers.
    let polls: Vec<_> = (0..WORKERS)
        .map(|_| {
            let router = router.clone();
            let task = Runner {
                task_id: fx.runners[0].task_id.clone(),
                token: fx.runners[0].token.clone(),
                reporter: fx.runners[0].reporter.clone(),
                sequence: Arc::clone(&fx.runners[0].sequence),
            };
            tokio::spawn(async move { send_poll(router, &task).await.status() })
        })
        .collect();
    std::thread::sleep(SETTLE);

    let other = Runner {
        task_id: fx.runners[1].task_id.clone(),
        token: fx.runners[1].token.clone(),
        reporter: fx.runners[1].reporter.clone(),
        sequence: Arc::clone(&fx.runners[1].sequence),
    };
    // Timed from here on the test thread: the wait for a free worker counts.
    let started = Instant::now();
    let snapshot = {
        let router = router.clone();
        tokio::spawn(async move { send_snapshot(router, &other).await.status() })
    };
    let status = snapshot.await.unwrap();
    let elapsed = started.elapsed();

    assert_eq!(status, StatusCode::OK);
    assert!(
        elapsed < ANSWER_LIMIT,
        "the snapshot of task B took {elapsed:?} while the lock of task A was held"
    );

    drop(held);
    for poll in polls {
        poll.await.unwrap();
    }
}

/// Makes every use of `path` fail the way a damaged store does: a directory
/// stands where the file should be.
fn replace_with_directory(path: PathBuf) {
    let _ = std::fs::remove_file(&path);
    std::fs::create_dir(&path).unwrap();
}

fn state_paths(fx: &Fixture) -> ServerStatePaths {
    ServerStatePaths::new(fx.root.join("state"))
}

async fn body_text(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn a_store_error_answers_a_runner_503_with_a_retry_delay_and_spares_other_tasks() {
    let fx = Fixture::new(2);
    let router = fx.router();
    let (broken, healthy) = (&fx.runners[0], &fx.runners[1]);
    replace_with_directory(state_paths(&fx).orchestration_task_lock_file(broken.task_id.as_str()));

    let snapshot = send_snapshot(router.clone(), broken).await;
    let poll = send_poll(router.clone(), broken).await;
    let other_task = send_snapshot(router.clone(), healthy).await;

    for response in [snapshot, poll] {
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "5");
        let text = body_text(response).await;
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["code"], "store_unavailable");
        // The body names neither a path nor the text of the error.
        let root = fx.root.to_str().unwrap();
        assert!(!text.contains(root), "the body leaks a path: {text}");
        assert!(!text.to_lowercase().contains("directory"), "{text}");
    }
    assert_eq!(other_task.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_runner_session_that_cannot_be_read_answers_503_while_a_stale_credential_stays_401() {
    let fx = Fixture::new(1);
    let router = fx.router();
    let runner = &fx.runners[0];
    // A newer incarnation replaces the session: the first credential is stale.
    let (_, newer) = fx
        .service
        .credentials()
        .issue_runner_session(
            RunnerRole::Worker,
            &runner.task_id,
            "pod-2",
            1,
            0,
            Duration::hours(1),
        )
        .unwrap();
    let current = Runner {
        task_id: runner.task_id.clone(),
        token: newer.expose().to_string(),
        reporter: String::new(),
        sequence: Arc::clone(&runner.sequence),
    };

    let stale = send_snapshot(router.clone(), runner).await.status();
    let before = send_snapshot(router.clone(), &current).await.status();
    replace_with_directory(state_paths(&fx).runner_session_file(runner.task_id.as_str()));
    let after = send_snapshot(router.clone(), &current).await;

    assert_eq!(stale, StatusCode::UNAUTHORIZED);
    assert_eq!(before, StatusCode::OK);
    assert_eq!(after.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(after.headers()[header::RETRY_AFTER], "5");
}

#[tokio::test]
async fn a_controller_that_meets_a_store_error_still_gets_a_bare_500() {
    let fx = Fixture::new(1);
    let router = fx.router();
    let (credential, _) = enrolled_controller(&fx);
    replace_with_directory(state_paths(&fx).controller_lease_lock_file());

    let body = json!({});
    let uri = "/controller/v1/lease";
    let signed = Request::builder()
        .method("POST")
        .uri(uri)
        .header(
            header::AUTHORIZATION,
            credential.authorization("POST", uri, &serde_json::to_vec(&body).unwrap()),
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    let response = router.oneshot(signed).await.unwrap();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body_text(response).await.is_empty());
}

// ---------------------------------------------------------------------------
// Time limit and admission
// ---------------------------------------------------------------------------

/// A time limit short enough for a test to wait out.
const SHORT_LIMIT: StdDuration = StdDuration::from_millis(200);

/// A time limit no test reaches: its requests wait for the lock instead.
const NO_LIMIT: StdDuration = StdDuration::from_secs(60);

/// The log lines of every test of this module, kept in one buffer.
///
/// The subscriber is installed once for the whole process. A subscriber set
/// for one thread only would miss events whenever tests that run in parallel
/// reach the same call site first: tracing caches whether a call site is
/// enabled. A test therefore finds its own lines by the id of its task.
fn logged() -> String {
    struct LogWriter(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    static LOGS: std::sync::OnceLock<Arc<std::sync::Mutex<Vec<u8>>>> = std::sync::OnceLock::new();
    let logs = LOGS.get_or_init(|| {
        let logs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let writer = Arc::clone(&logs);
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || LogWriter(Arc::clone(&writer)))
            .with_ansi(false)
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("no other global subscriber");
        logs
    });
    String::from_utf8_lossy(&logs.lock().unwrap()).into_owned()
}

fn copy_of(runner: &Runner) -> Runner {
    Runner {
        task_id: runner.task_id.clone(),
        token: runner.token.clone(),
        reporter: runner.reporter.clone(),
        sequence: Arc::clone(&runner.sequence),
    }
}

/// A token that names the runner's task and carries a wrong secret.
fn forged_for(runner: &Runner) -> Runner {
    let mut forged = copy_of(runner);
    forged.token.push_str("-forged");
    forged
}

async fn error_code(response: Response) -> String {
    let body: Value = serde_json::from_str(&body_text(response).await).unwrap();
    body["code"].as_str().unwrap().to_string()
}

/// Waits until `condition` holds, for at most five seconds.
async fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(
            started.elapsed() < StdDuration::from_secs(5),
            "gave up waiting for {what}"
        );
        tokio::time::sleep(StdDuration::from_millis(20)).await;
    }
}

fn stored_sequence(fx: &Fixture, runner: &Runner) -> Option<u64> {
    let record = fx.service.control_plane().task(&runner.task_id).unwrap();
    record
        .runner
        .map(|runner| runner.snapshot.snapshot_sequence)
}

#[tokio::test]
async fn a_snapshot_over_its_time_limit_is_refused_with_slow_store_and_still_commits() {
    let fx = Fixture::configured(1, |config| config.runner_request_limit = SHORT_LIMIT);
    let router = fx.router();
    let runner = &fx.runners[0];
    logged();
    let held = fx.hold_lock(runner, StdDuration::from_secs(10));

    let started = Instant::now();
    let response = send_snapshot(router.clone(), runner).await;
    let elapsed = started.elapsed();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::RETRY_AFTER], "5");
    assert_eq!(error_code(response).await, "slow_store");
    assert!(elapsed < StdDuration::from_secs(1), "took {elapsed:?}");
    let log = logged();
    let task = runner.task_id.as_str();
    let warnings: Vec<_> = log
        .lines()
        .filter(|line| line.contains("request over its time limit") && line.contains(task))
        .collect();
    assert_eq!(warnings.len(), 1, "{log}");
    assert!(warnings[0].contains("snapshot"), "{}", warnings[0]);

    // The work was not cancelled: it commits when the lock is free, and the
    // runner's next report, with the same content, is accepted as usual.
    assert_eq!(stored_sequence(&fx, runner), None);
    drop(held);
    wait_until("the late snapshot to commit", || {
        stored_sequence(&fx, runner) == Some(1)
    })
    .await;
    // The late work may still release its lock after the commit is visible; on
    // a loaded machine the next report can then hit the short limit once.
    let started = Instant::now();
    loop {
        let next = send_snapshot(router.clone(), runner).await;
        if next.status() == StatusCode::OK {
            break;
        }
        assert_eq!(next.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            started.elapsed() < StdDuration::from_secs(5),
            "no accepted report"
        );
        tokio::time::sleep(StdDuration::from_millis(50)).await;
    }
    assert!(stored_sequence(&fx, runner) >= Some(2));
}

#[tokio::test]
async fn a_slow_owner_request_leaves_one_warning_with_its_kind_task_and_lock_wait() {
    let fx = Fixture::new(1);
    let router = fx.router();
    let runner = &fx.runners[0];
    start_task(&fx, runner);
    logged();
    let held = fx.hold_lock(runner, StdDuration::from_millis(600));
    let uri = format!("/control/v1/tasks/{}/commands", runner.task_id);
    let command = json!({ "command": "pause", "idempotency_key": "pause-1" });

    let response = router
        .clone()
        .oneshot(request("POST", &uri, OWNER_TOKEN, Some(command)))
        .await
        .unwrap();
    drop(held);
    let quick = router
        .oneshot(request("GET", "/control/v1/tasks", OWNER_TOKEN, None))
        .await
        .unwrap();

    assert_eq!(quick.status(), StatusCode::OK);
    assert_eq!(response.status(), StatusCode::OK);
    let log = logged();
    let task = runner.task_id.as_str();
    let warnings: Vec<_> = log
        .lines()
        .filter(|line| line.contains("slow owner request") && line.contains(task))
        .collect();
    assert_eq!(warnings.len(), 1, "{log}");
    let warning = warnings[0];
    assert!(
        warning.contains("kind=/control/v1/tasks/{task_id}/commands"),
        "{warning}"
    );
    let field = |name| warning_field(warning, name);
    assert!(field("lock_wait_ms") >= 400, "{warning}");
    assert!(field("files_read") >= 1, "{warning}");
    assert!(field("bytes_written") > 0, "{warning}");
    assert!(warning.contains(" cancelled=false"), "{warning}");
}

#[tokio::test]
async fn an_owner_request_the_client_leaves_still_warns_with_its_lock_wait_when_its_work_ends() {
    let fx = Fixture::new(1);
    let router = fx.router();
    let runner = &fx.runners[0];
    start_task(&fx, runner);
    logged();
    let held = fx.hold_lock(runner, StdDuration::from_millis(600));
    let uri = format!("/control/v1/tasks/{}/commands", runner.task_id);
    let command = json!({ "command": "pause", "idempotency_key": "pause-1" });

    // The client gives up before the answer, as the owner client does at
    // its limit: the request's future is dropped.
    let answered = tokio::time::timeout(
        StdDuration::from_millis(200),
        router.oneshot(request("POST", &uri, OWNER_TOKEN, Some(command))),
    )
    .await;

    assert!(answered.is_err(), "the client left before the answer");
    let task = runner.task_id.as_str();
    let warnings = || -> Vec<String> {
        logged()
            .lines()
            .filter(|line| line.contains("slow owner request") && line.contains(task))
            .map(str::to_string)
            .collect()
    };
    wait_until("the warning of the request the client left", || {
        !warnings().is_empty()
    })
    .await;
    drop(held);
    let warnings = warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let warning = &warnings[0];
    assert!(warning.contains(" cancelled=true"), "{warning}");
    let field = |name| warning_field(warning, name);
    assert!(field("client_left_ms") >= 200, "{warning}");
    assert!(field("total_ms") >= field("client_left_ms"), "{warning}");
    assert!(field("lock_wait_ms") >= 400, "{warning}");
}

/// The number of the field `name` of a logged warning.
fn warning_field(warning: &str, name: &str) -> u64 {
    let start = warning.find(&format!(" {name}=")).unwrap() + name.len() + 2;
    warning[start..]
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn the_measure_of_an_owner_list_counts_the_record_of_each_task() {
    let fx = Fixture::new(3);
    let owner = OwnerRef::new(LOCAL_OWNER);
    let records: u64 = fx
        .runners
        .iter()
        .map(|runner| {
            std::fs::metadata(state_paths(&fx).orchestration_task_file(runner.task_id.as_str()))
                .unwrap()
                .len()
        })
        .sum();

    let (listed, io) = narsor_engine::controller_protocol::service::measure_request(
        fx.service
            .run_blocking(move |service| service.list_tasks_where(&owner, None)),
    )
    .await;

    assert_eq!(listed.unwrap().tasks.len(), 3);
    assert!(io.files_read >= 3, "{io:?}");
    assert!(io.bytes_read >= records, "{io:?}");
}

#[tokio::test]
async fn a_task_over_its_permits_is_refused_at_once_and_other_tasks_and_forged_tokens_are_not_affected(
) {
    let fx = Fixture::configured(2, |config| config.runner_request_limit = NO_LIMIT);
    let router = fx.router();
    let (stuck_runner, other) = (&fx.runners[0], &fx.runners[1]);
    let held = fx.hold_lock(stuck_runner, StdDuration::from_secs(30));
    // The task's four permits go to requests that wait for the lock.
    let stuck: Vec<_> = (0..4)
        .map(|_| {
            let (router, runner) = (router.clone(), copy_of(stuck_runner));
            tokio::spawn(async move { send_snapshot(router, &runner).await.status() })
        })
        .collect();
    tokio::time::sleep(SETTLE).await;

    // The fifth request's body never yields. It is refused all the same, and
    // its body is never polled: the permit comes before the read, so a task
    // holds at most its permits' worth of bodies in memory.
    let body_polled = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    // A bounded wait: if the read moves before admission again, the stalled
    // body never completes, and the test must fail instead of hanging.
    let fifth = tokio::time::timeout(
        StdDuration::from_secs(5),
        router
            .clone()
            .oneshot(stalled_snapshot_request(stuck_runner, &body_polled)),
    )
    .await
    .unwrap_or_else(|_| panic!("the body was read before the permit was taken"))
    .unwrap();
    let refused_in = started.elapsed();
    let other_task = send_snapshot(router.clone(), other).await;
    let forged = send_snapshot(router.clone(), &forged_for(stuck_runner)).await;

    assert_eq!(fifth.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(fifth.headers()[header::RETRY_AFTER], "5");
    assert_eq!(error_code(fifth).await, "overloaded");
    assert!(refused_in < SETTLE, "the refusal took {refused_in:?}");
    assert!(
        !body_polled.load(Ordering::SeqCst),
        "the body was read before the permit was taken"
    );
    assert_eq!(other_task.status(), StatusCode::OK);
    // The credential is judged first; the permits of the task it names mean
    // nothing before it is verified.
    assert_eq!(forged.status(), StatusCode::UNAUTHORIZED);

    drop(held);
    for request in stuck {
        request.await.unwrap();
    }
}

#[tokio::test]
async fn requests_with_forged_tokens_never_take_the_permits_of_the_real_runner() {
    let fx = Fixture::configured(1, |config| config.runner_max_in_flight_per_task = 1);
    let router = fx.router();
    let runner = &fx.runners[0];
    let forged = forged_for(runner);

    let (forged_answers, real) = tokio::join!(
        futures::future::join_all((0..20).map(|_| send_snapshot(router.clone(), &forged))),
        send_snapshot(router.clone(), runner),
    );

    assert!(forged_answers
        .iter()
        .all(|response| response.status() == StatusCode::UNAUTHORIZED));
    assert_eq!(real.status(), StatusCode::OK);
}

/// Drives the runner's task to `Running` through its backend's controller,
/// so that commands can be queued for it.
fn start_task(fx: &Fixture, runner: &Runner) {
    use narsor_engine::orchestration::{
        ControllerReport, Observation, ObservedSummary, SchedulingPolicy,
    };

    let control = fx.service.control_plane();
    let lease = control
        .acquire_lease("controller-a", Duration::minutes(5))
        .unwrap();
    for observation in [Observation::StartAccepted, Observation::RunnerReady] {
        if observation == Observation::StartAccepted {
            let policy = SchedulingPolicy {
                max_concurrent_tasks: Some(16),
                ..SchedulingPolicy::default()
            };
            control.schedule(&policy).unwrap();
        }
        let generation = control.task(&runner.task_id).unwrap().generation;
        control
            .report(ControllerReport {
                task_id: runner.task_id.clone(),
                lease: lease.token(),
                desired_generation: generation,
                observation,
                resource: None,
                summary: ObservedSummary {
                    termination: None,
                    workload_present: true,
                    storage_present: true,
                    runner_status: None,
                    detail: None,
                    cause: None,
                    remaining: Vec::new(),
                },
                observed_at: Utc::now(),
            })
            .unwrap();
    }
}

/// A snapshot that shows a request for an answer, so that one can be queued.
async fn show_pending_input(fx: &Fixture, router: Router, runner: &Runner) {
    let pending = json!({
        "id": "ask-1",
        "attempt_id": "act-7",
        "form": {
            "execution_id": "exec-1",
            "state_id": "review",
            "action_execution_id": "act-7",
            "instruction": "Approve the plan?",
            "fields": [],
            "outputs": [],
            "episode": "ask-1",
            "requested_at": "2026-10-03T12:00:00Z",
        },
    });
    let response = send_snapshot_with(router, runner, json!({ "pending_input": pending })).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stored_sequence(fx, runner), Some(1));
}

async fn owner_event_count(router: Router, runner: &Runner) -> usize {
    let uri = format!("/control/v1/tasks/{}/events", runner.task_id);
    let response = router
        .oneshot(request("GET", &uri, OWNER_TOKEN, None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let events: Value = serde_json::from_str(&body_text(response).await).unwrap();
    events.as_array().unwrap().len()
}

#[tokio::test]
async fn an_acknowledgement_that_commits_late_changes_nothing_when_it_is_sent_again() {
    use narsor_engine::orchestration::{
        InputRequest, InputStatus, OperatorCommand, OperatorCommandRequest, OperatorCommandStatus,
    };

    let fx = Fixture::configured(1, |config| config.runner_request_limit = SHORT_LIMIT);
    let router = fx.router();
    let runner = &fx.runners[0];
    start_task(&fx, runner);
    show_pending_input(&fx, router.clone(), runner).await;
    let control = fx.service.control_plane();
    let input_id = control
        .queue_input(
            &runner.task_id,
            InputRequest {
                pending_input_id: "ask-1".to_string(),
                idempotency_key: "answer-1".to_string(),
                delivery: Default::default(),
            },
        )
        .unwrap()
        .input
        .input_id;
    control
        .deliver_inputs(&runner.task_id, "pod-1", 1, Some("ask-1"))
        .unwrap();
    let command_id = control
        .queue_operator_command(
            &runner.task_id,
            OperatorCommandRequest {
                command: OperatorCommand::Interrupt,
                idempotency_key: "interrupt-1".to_string(),
                expected_generation: None,
                requested_by: OwnerRef::new(LOCAL_OWNER),
            },
        )
        .unwrap()
        .command
        .command_id;
    let input_ack = (
        format!("/runner/v1/inputs/{input_id}/ack"),
        json!({ "accepted": true }),
    );
    let command_ack = (
        format!("/runner/v1/commands/{command_id}/ack"),
        json!({ "applied": true }),
    );
    let post_ack = |(uri, body): &(String, Value)| {
        router
            .clone()
            .oneshot(request("POST", uri, &runner.token, Some(body.clone())))
    };

    let held = fx.hold_lock(runner, StdDuration::from_secs(10));
    let late = [
        post_ack(&input_ack).await.unwrap().status(),
        post_ack(&command_ack).await.unwrap().status(),
    ];
    drop(held);
    wait_until("both acknowledgements to commit", || {
        let record = control.task(&runner.task_id).unwrap();
        record.inputs[0].status == InputStatus::Consumed
            && record.operator_command(&command_id).unwrap().status
                == OperatorCommandStatus::Applied
    })
    .await;
    let events_before = owner_event_count(router.clone(), runner).await;
    let again = [
        post_ack(&input_ack).await.unwrap().status(),
        post_ack(&command_ack).await.unwrap().status(),
    ];

    assert_eq!(late, [StatusCode::SERVICE_UNAVAILABLE; 2]);
    assert_eq!(again, [StatusCode::OK; 2]);
    assert_eq!(
        owner_event_count(router.clone(), runner).await,
        events_before
    );
}

#[tokio::test]
async fn a_long_poll_on_a_locked_task_answers_within_its_wait_plus_the_limit() {
    let fx = Fixture::configured(1, |config| config.runner_request_limit = SHORT_LIMIT);
    let router = fx.router();
    let runner = &fx.runners[0];
    let held = fx.hold_lock(runner, StdDuration::from_secs(10));

    let started = Instant::now();
    let response = send_poll(router.clone(), runner).await;
    let elapsed = started.elapsed();
    drop(held);

    // The poll asked for a wait of one second.
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error_code(response).await, "slow_store");
    assert!(
        elapsed < StdDuration::from_secs(1) + SHORT_LIMIT + SETTLE,
        "the poll took {elapsed:?}"
    );
}

#[tokio::test]
async fn long_polls_hold_no_permit_while_they_wait() {
    let fx = Fixture::new(1);
    let router = fx.router();
    let runner = &fx.runners[0];

    // More waiting polls than a task has permits. Each is started after the
    // store step of the one before ended (150 ms leaves room on a loaded
    // machine), so only a permit held during the
    // wait could refuse one.
    let mut polls = Vec::new();
    for _ in 0..6 {
        let (router, runner) = (router.clone(), copy_of(runner));
        polls.push(tokio::spawn(async move {
            send_poll(router, &runner).await.status()
        }));
        tokio::time::sleep(StdDuration::from_millis(150)).await;
    }

    for poll in polls {
        assert_eq!(poll.await.unwrap(), StatusCode::OK);
    }
}

/// A controller enrolled for the backend of the fixture's tasks, with its id.
fn enrolled_controller(fx: &Fixture) -> (narsor_engine::auth::ControllerCredential, String) {
    let key = narsor_engine::auth::ControllerKey::generate();
    let (_, code) = fx
        .service
        .credentials()
        .create_enrollment(None, Duration::minutes(5))
        .unwrap();
    let enrolled = fx
        .service
        .enroll(narsor_engine::auth::pop::signed_enrollment_request(
            code.expose(),
            &key,
        ))
        .unwrap();
    let controller_id = enrolled.controller_id.clone();
    (
        narsor_engine::auth::ControllerCredential::new(enrolled.controller_id, key),
        controller_id,
    )
}

/// A signed long-poll of the controller's commands.
async fn send_commands_poll(
    router: Router,
    credential: &narsor_engine::auth::ControllerCredential,
    since: Option<u64>,
    wait_secs: u64,
) -> Response {
    let uri = match since {
        Some(since) => format!("/controller/v1/commands?wait_secs={wait_secs}&since={since}"),
        None => format!("/controller/v1/commands?wait_secs={wait_secs}"),
    };
    let signed = Request::builder()
        .method("GET")
        .uri(&uri)
        .header(
            header::AUTHORIZATION,
            credential.authorization("GET", &uri, b""),
        )
        .body(Body::empty())
        .unwrap();
    router.oneshot(signed).await.unwrap()
}

/// Pauses the running task at a safe point, so that it is `Stopped`.
async fn stop_task(fx: &Fixture, runner: &Runner) {
    use narsor_engine::orchestration::{
        CommandRequest, ControllerReport, Observation, ObservedSummary, OwnerCommand,
    };

    start_task(fx, runner);
    let control = fx.service.control_plane();
    let lease = control
        .acquire_lease("controller-a", Duration::minutes(5))
        .unwrap();
    control
        .command(
            &runner.task_id,
            CommandRequest::new(OwnerCommand::Pause, "pause-1"),
        )
        .unwrap();
    // The runner acknowledges the safe point; only then the pause completes.
    let acknowledged = send_snapshot_with(fx.router(), runner, json!({ "safe_point": true })).await;
    assert_eq!(acknowledged.status(), StatusCode::OK);
    let generation = control.task(&runner.task_id).unwrap().generation;
    control
        .report(ControllerReport {
            task_id: runner.task_id.clone(),
            lease: lease.token(),
            desired_generation: generation,
            observation: Observation::PausedAtSafePoint,
            resource: None,
            summary: ObservedSummary {
                termination: None,
                workload_present: false,
                storage_present: true,
                runner_status: None,
                detail: None,
                cause: None,
                remaining: Vec::new(),
            },
            observed_at: Utc::now(),
        })
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_owner_task_list_answers_in_time_while_waking_controller_long_polls_meet_a_locked_task()
{
    // Only the first task is admitted (the limit is one), so the last stays
    // queued, and every admission pass takes its lock.
    let fx = Fixture::new(3);
    let router = fx.router();
    let (credential, controller_id) = enrolled_controller(&fx);
    fx.service
        .control_plane()
        .acquire_lease(&controller_id, Duration::minutes(5))
        .unwrap();
    let (changing, locked) = (&fx.runners[0], &fx.runners[2]);

    let full = send_commands_poll(router.clone(), &credential, None, 0).await;
    assert_eq!(full.status(), StatusCode::OK);
    let full: Value = serde_json::from_str(&body_text(full).await).unwrap();
    let cursor = full["cursor"].as_u64().unwrap();
    let queued = fx.service.control_plane().task(&locked.task_id).unwrap();
    assert_eq!(
        queued.runner_state,
        narsor_engine::orchestration::RunnerState::Queued
    );

    // Two controller long-polls wait for a change, as many as the runtime
    // has workers.
    let polls: Vec<_> = (0..WORKERS)
        .map(|_| {
            let (router, credential) = (router.clone(), credential.clone());
            tokio::spawn(async move {
                send_commands_poll(router, &credential, Some(cursor), 3)
                    .await
                    .status()
            })
        })
        .collect();
    std::thread::sleep(SETTLE);

    let held = fx.hold_lock(locked, SLOW_WRITE);
    for _ in 0..100 {
        fx.service.notify(&changing.task_id);
    }
    std::thread::sleep(SETTLE);

    // Timed from here on the test thread: the wait for a free worker counts.
    let started = Instant::now();
    let owner = {
        let router = router.clone();
        tokio::spawn(async move {
            router
                .oneshot(request("GET", "/control/v1/tasks", OWNER_TOKEN, None))
                .await
                .unwrap()
                .status()
        })
    };
    let status = owner.await.unwrap();
    let elapsed = started.elapsed();

    assert_eq!(status, StatusCode::OK);
    assert!(
        elapsed < OWNER_LIMIT,
        "the task list took {elapsed:?} while woken controller polls met a locked task"
    );

    drop(held);
    for poll in polls {
        poll.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owner_read_that_leases_a_reader_waits_for_a_locked_task_and_leaves_other_tasks_unhindered(
) {
    let fx = Fixture::configured(2, |config| {
        config.reader_connect_wait = StdDuration::from_millis(100);
    });
    let router = fx.router();
    let (locked, other) = (&fx.runners[0], &fx.runners[1]);
    // A stopped task is read by a reader that the read leases: the lease
    // is a write under the task's lock.
    stop_task(&fx, locked).await;
    stop_task(&fx, other).await;
    let held = fx.hold_lock(locked, SLOW_WRITE);

    let page_of = |runner: &Runner| {
        format!(
            "/control/v1/tasks/{}/attempts/act-1/conversation",
            runner.task_id
        )
    };
    // More reads of the locked task than the runtime has workers.
    let waiting: Vec<_> = (0..2 * WORKERS)
        .map(|_| {
            let (router, uri) = (router.clone(), page_of(locked));
            tokio::spawn(async move {
                router
                    .oneshot(request("GET", &uri, OWNER_TOKEN, None))
                    .await
                    .unwrap()
                    .status()
            })
        })
        .collect();
    std::thread::sleep(SETTLE);

    // Timed from here on the test thread: the wait for a free worker counts.
    let started = Instant::now();
    let uri = page_of(other);
    let answer = {
        let router = router.clone();
        tokio::spawn(async move {
            router
                .oneshot(request("GET", &uri, OWNER_TOKEN, None))
                .await
                .unwrap()
                .status()
        })
    };
    let status = answer.await.unwrap();
    let elapsed = started.elapsed();

    // The other task's reader is not connected yet: its owner is told so.
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        elapsed < OWNER_LIMIT,
        "the read of task B took {elapsed:?} while the lock of task A was held"
    );
    assert!(
        waiting.iter().all(|read| !read.is_finished()),
        "a read of the locked task answered before its lock was free"
    );

    drop(held);
    for read in waiting {
        assert_eq!(read.await.unwrap(), StatusCode::CONFLICT);
    }
}

// ---------------------------------------------------------------------------
// The size limit of the snapshot route
// ---------------------------------------------------------------------------

const SNAPSHOT_LIMIT: usize = narsor_protocol::controller::MAX_SNAPSHOT_BODY;

/// A snapshot request with `sequence` and `links` entries in its timeline,
/// as bytes. Nothing but the timeline grows with a long task.
fn snapshot_json(sequence: u64, links: u64) -> Vec<u8> {
    let reason = "entering a state is not itself part of an agent conversation";
    let links: serde_json::Map<String, Value> = (0..links)
        .map(|event| {
            (
                (100_000 + event).to_string(),
                json!({ "link": "no_link", "value": { "reason": reason } }),
            )
        })
        .collect();
    serde_json::to_vec(&json!({
        "snapshot_sequence": sequence,
        "execution_status": "running",
        "event_cursor": sequence,
        "observed_at": Utc::now(),
        "timeline": { "positions": [], "links": links, "default_position": null },
    }))
    .unwrap()
}

/// The next snapshot of `runner` with `links` timeline entries.
fn snapshot_with_links(runner: &Runner, links: u64) -> Vec<u8> {
    snapshot_json(runner.sequence.fetch_add(1, Ordering::SeqCst) + 1, links)
}

/// A valid snapshot of `len` bytes at most and not much less, its size made
/// by the timeline.
fn snapshot_of_about(runner: &Runner, len: usize) -> Vec<u8> {
    let per_link = (snapshot_json(0, 1100).len() - snapshot_json(0, 100).len()) / 1000;
    let links = ((len - 4096) / per_link) as u64;
    let body = snapshot_with_links(runner, links);
    assert!(
        body.len() <= len && body.len() > len - 64 * 1024,
        "{}",
        body.len()
    );
    body
}

/// A snapshot of exactly `len` bytes: valid JSON, with blanks after it.
fn snapshot_padded_to(runner: &Runner, len: usize) -> Vec<u8> {
    let mut body = snapshot_with_links(runner, 0);
    body.resize(len, b' ');
    body
}

async fn post_snapshot_bytes(
    router: Router,
    token: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> Response {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/runner/v1/snapshots")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    if let Some(content_type) = content_type {
        builder = builder.header(header::CONTENT_TYPE, content_type);
    }
    router
        .oneshot(builder.body(Body::from(body)).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_snapshot_over_eight_mib_is_refused_with_413_and_the_task_keeps_its_last_good_snapshot() {
    let fx = Fixture::new(1);
    let router = fx.router();
    let runner = &fx.runners[0];
    logged();
    assert_eq!(
        send_snapshot(router.clone(), runner).await.status(),
        StatusCode::OK
    );

    let refused = post_snapshot_bytes(
        router.clone(),
        &runner.token,
        Some("application/json"),
        snapshot_padded_to(runner, SNAPSHOT_LIMIT + 1),
    )
    .await;

    assert_eq!(refused.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(body_text(refused).await.is_empty(), "a bare 413");
    assert_eq!(stored_sequence(&fx, runner), Some(1));
    let log = logged();
    let task = runner.task_id.as_str();
    let warnings: Vec<_> = log
        .lines()
        .filter(|line| line.contains(task) && line.contains("over the size limit"))
        .collect();
    assert_eq!(warnings.len(), 1, "{log}");
    assert!(warnings[0].contains("snapshot"), "{}", warnings[0]);

    // The same body at the limit is taken: it is the size that is refused.
    let at_the_limit = post_snapshot_bytes(
        router,
        &runner.token,
        Some("application/json"),
        snapshot_padded_to(runner, SNAPSHOT_LIMIT),
    )
    .await;
    assert_eq!(at_the_limit.status(), StatusCode::OK);
}

/// What the `Json` extractor, which this route used before, answers: status
/// and body text.
async fn json_extractor_answer(content_type: Option<&str>, body: &[u8]) -> (StatusCode, String) {
    let reference = Router::new().route(
        "/",
        axum::routing::post(
            |_: axum::Json<narsor_engine::controller_protocol::wire::RunnerSnapshotRequest>| async {
                StatusCode::OK
            },
        ),
    );
    let mut builder = Request::builder().method("POST").uri("/");
    if let Some(content_type) = content_type {
        builder = builder.header(header::CONTENT_TYPE, content_type);
    }
    let response = reference
        .oneshot(builder.body(Body::from(body.to_vec())).unwrap())
        .await
        .unwrap();
    (response.status(), body_text(response).await)
}

#[tokio::test]
async fn a_snapshot_that_cannot_be_read_gets_the_answer_of_the_json_extractor() {
    let fx = Fixture::new(1);
    let router = fx.router();
    let runner = &fx.runners[0];
    let valid = snapshot_with_links(runner, 0);
    let cases: [(&str, Option<&str>, Vec<u8>, StatusCode); 6] = [
        (
            "malformed JSON",
            Some("application/json"),
            b"{".to_vec(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "trailing text",
            Some("application/json"),
            [valid.clone(), b" x".to_vec()].concat(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "a field missing",
            Some("application/json"),
            b"{}".to_vec(),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "no content type",
            None,
            valid.clone(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (
            "a text content type",
            Some("text/plain"),
            valid.clone(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (
            "a JSON suffix type",
            Some("application/vnd.narsor+json"),
            valid,
            StatusCode::OK,
        ),
    ];

    for (name, content_type, body, expected) in cases {
        let (status, text) = json_extractor_answer(content_type, &body).await;
        let answer = post_snapshot_bytes(router.clone(), &runner.token, content_type, body).await;

        assert_eq!(status, expected, "{name}: the reference answer");
        assert_eq!(answer.status(), status, "{name}");
        if status != StatusCode::OK {
            assert_eq!(body_text(answer).await, text, "{name}");
        }
    }
}

#[tokio::test]
async fn a_snapshot_just_under_eight_mib_is_taken_and_stored() {
    let fx = Fixture::new(1);
    let runner = &fx.runners[0];
    let body = snapshot_of_about(runner, SNAPSHOT_LIMIT);

    let response =
        post_snapshot_bytes(fx.router(), &runner.token, Some("application/json"), body).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stored_sequence(&fx, runner), Some(1));
}

/// What a record of the size of a snapshot just under the limit costs the
/// reads of all tasks (the owner task list, a controller's commands).
///
/// Run it in a release build, where the cost is the one an installation
/// pays: `cargo test --release -p narsor-server near_limit -- --ignored
/// --nocapture`. A build for tests is not optimized and overstates it.
#[tokio::test]
#[ignore = "a measurement for a release build, see its comment"]
async fn the_reads_of_all_tasks_with_a_near_limit_record_in_the_store_are_timed() {
    let fx = Fixture::new(3);
    let router = fx.router();
    let (credential, controller_id) = enrolled_controller(&fx);
    fx.service
        .control_plane()
        .acquire_lease(&controller_id, Duration::minutes(5))
        .unwrap();
    let runner = &fx.runners[0];
    let body = snapshot_of_about(runner, SNAPSHOT_LIMIT);
    let stored = body.len();
    let response = post_snapshot_bytes(
        router.clone(),
        &runner.token,
        Some("application/json"),
        body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let on_disk =
        std::fs::metadata(state_paths(&fx).orchestration_task_file(runner.task_id.as_str()))
            .map(|file| file.len())
            .unwrap_or_default();

    let mut task_list = Vec::new();
    let mut commands = Vec::new();
    for _ in 0..5 {
        let started = Instant::now();
        let list = router
            .clone()
            .oneshot(request("GET", "/control/v1/tasks", OWNER_TOKEN, None))
            .await
            .unwrap();
        task_list.push(started.elapsed());
        assert_eq!(list.status(), StatusCode::OK);
        let started = Instant::now();
        let read = send_commands_poll(router.clone(), &credential, None, 0).await;
        commands.push(started.elapsed());
        assert_eq!(read.status(), StatusCode::OK);
    }
    println!(
        "near-limit record: snapshot {stored} bytes, {on_disk} bytes on disk; \
         owner task list {task_list:?}; controller commands read {commands:?}"
    );
    assert!(
        task_list
            .iter()
            .all(|took| *took < StdDuration::from_secs(5)),
        "the owner task list took {task_list:?}"
    );
}

// ---------------------------------------------------------------------------
// Owner reads under the load of long histories
// ---------------------------------------------------------------------------

/// The steps of each timeline of the load test.
const LOAD_STEPS: usize = 30;

/// A snapshot whose timeline has [`LOAD_STEPS`] steps and `links` event
/// links, the shape a long run of a real runner reports.
fn history_snapshot(sequence: u64, links: u64) -> Vec<u8> {
    use std::fmt::Write as _;

    let mut positions = String::new();
    for step in 0..LOAD_STEPS {
        if step > 0 {
            positions.push(',');
        }
        write!(
            positions,
            r#"{{"label":"step-{step} #1","state_id":"step-{step}","visit":1,"action_execution_id":"act-{step}","action_type":"agent","status":"succeeded","started_at":"2026-12-03T10:00:00Z","ended_at":"2026-12-03T10:05:00Z","error":null,"resumed_harness_session":"session-{step}","harness_session_interrupted":false,"retry_pending":false,"conversation":{{"state":"recorded"}},"session_number":1,"attempts":["act-{step}"],"harness":"claude-code","model":"claude-opus","effort":"high","harness_session_id":"session-{step}","usage":{{"total":{{"input":1000,"output":200}},"cost_usd":0.25}}}}"#
        )
        .unwrap();
    }
    let mut body = String::with_capacity(links as usize * 50 + positions.len() + 512);
    write!(
        body,
        r#"{{"snapshot_sequence":{sequence},"execution_status":"running","event_cursor":{sequence},"observed_at":"{}","timeline":{{"positions":[{positions}],"default_position":"step-0 #1","links":{{"#,
        Utc::now().to_rfc3339()
    )
    .unwrap();
    for event in 0..links {
        if event > 0 {
            body.push(',');
        }
        write!(
            body,
            r#""{}":{{"link":"position","value":"step-{} #1"}}"#,
            100_000 + event,
            event % LOAD_STEPS as u64,
        )
        .unwrap();
    }
    body.push_str("}}}");
    body.into_bytes()
}

/// How many links make a [`history_snapshot`] of about `len` bytes.
fn links_for(len: usize) -> u64 {
    let per_link = (history_snapshot(0, 2000).len() - history_snapshot(0, 1000).len()) / 1000;
    ((len - history_snapshot(0, 0).len()) / per_link) as u64
}

/// Sends the next [`history_snapshot`] of `runner`, built off the async
/// workers.
async fn send_history(router: Router, runner: &Runner, links: u64) -> StatusCode {
    let sequence = runner.sequence.fetch_add(1, Ordering::SeqCst) + 1;
    let body = tokio::task::spawn_blocking(move || history_snapshot(sequence, links))
        .await
        .unwrap();
    post_snapshot_bytes(router, &runner.token, Some("application/json"), body)
        .await
        .status()
}

/// Archives the runner's task through its backend's controller, to the end:
/// the owner's archive command, then the controller's report that the
/// resources are gone.
fn archive_task(fx: &Fixture, runner: &Runner) {
    use narsor_engine::orchestration::{
        CommandRequest, ControllerReport, Observation, ObservedSummary, OwnerCommand,
    };

    let control = fx.service.control_plane();
    let lease = control
        .acquire_lease("controller-a", Duration::minutes(5))
        .unwrap();
    control
        .command(
            &runner.task_id,
            CommandRequest::new(OwnerCommand::Archive, "archive"),
        )
        .unwrap();
    let generation = control.task(&runner.task_id).unwrap().generation;
    control
        .report(ControllerReport {
            task_id: runner.task_id.clone(),
            lease: lease.token(),
            desired_generation: generation,
            observation: Observation::ResourcesDeleted,
            resource: None,
            summary: ObservedSummary {
                termination: None,
                workload_present: false,
                storage_present: false,
                runner_status: None,
                detail: None,
                cause: None,
                remaining: Vec::new(),
            },
            observed_at: Utc::now(),
        })
        .unwrap();
}

fn median(times: &mut [StdDuration]) -> StdDuration {
    times.sort();
    times[times.len() / 2]
}

/// The owner reads of the operator's problem log, under the load the log
/// suggests: three tasks whose runners report a timeline of about 5 MiB
/// each second, and fifty tasks archived with such a timeline. The owner
/// reads the task list every two seconds for five minutes and sends twenty
/// operator commands to one busy task. The list must stay under the owner
/// client's limit, with a median under 200 ms, and each command under the
/// limit too.
///
/// Run it in a release build: `cargo test --release -p narsor-server
/// owner_read_load -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a five-minute measurement for a release build, see its comment"]
async fn owner_read_load_with_busy_runners_and_a_large_archive_stays_under_the_client_limit() {
    const ARCHIVED: usize = 50;
    const BUSY: usize = 3;
    const TIMELINE: usize = 5 * 1024 * 1024;
    const READS: usize = 150;
    const READ_EVERY: StdDuration = StdDuration::from_secs(2);
    const COMMANDS: usize = 20;
    const MEDIAN_BAR: StdDuration = StdDuration::from_millis(200);

    let fx = Fixture::new(ARCHIVED + BUSY);
    let router = fx.router();
    logged();
    let links = links_for(TIMELINE);
    let setup = Instant::now();
    for runner in &fx.runners[..ARCHIVED] {
        start_task(&fx, runner);
        assert_eq!(
            send_history(router.clone(), runner, links).await,
            StatusCode::OK
        );
        archive_task(&fx, runner);
    }
    let busy = &fx.runners[ARCHIVED..];
    for runner in busy {
        start_task(&fx, runner);
        assert_eq!(
            send_history(router.clone(), runner, links).await,
            StatusCode::OK
        );
    }
    println!(
        "setup: {ARCHIVED} archived and {BUSY} busy tasks with {links} links each, in {:?}",
        setup.elapsed()
    );

    let stop = Arc::new(AtomicBool::new(false));
    let _stop = StopOnDrop(Arc::clone(&stop));
    let senders: Vec<_> = busy
        .iter()
        .map(|runner| {
            let (router, runner, stop) = (router.clone(), copy_of(runner), Arc::clone(&stop));
            tokio::spawn(async move {
                let mut grown = links;
                let mut refused = 0;
                while !stop.load(Ordering::SeqCst) {
                    let started = Instant::now();
                    grown += 5;
                    if send_history(router.clone(), &runner, grown).await != StatusCode::OK {
                        refused += 1;
                    }
                    tokio::time::sleep(StdDuration::from_secs(1).saturating_sub(started.elapsed()))
                        .await;
                }
                refused
            })
        })
        .collect();
    let commands = {
        let (router, task_id) = (router.clone(), busy[0].task_id.clone());
        tokio::spawn(async move {
            let uri = format!("/control/v1/tasks/{task_id}/operator-commands");
            let mut answers = Vec::new();
            for index in 0..COMMANDS {
                tokio::time::sleep(StdDuration::from_secs(5)).await;
                let body = json!({
                    "kind": "conductor_chat",
                    "text": "sync the base",
                    "idempotency_key": format!("sync-{index}"),
                });
                let started = Instant::now();
                let response = router
                    .clone()
                    .oneshot(request("POST", &uri, OWNER_TOKEN, Some(body)))
                    .await
                    .unwrap();
                answers.push((started.elapsed(), response.status()));
            }
            answers
        })
    };

    let mut reads = Vec::new();
    for _ in 0..READS {
        let started = Instant::now();
        let response = router
            .clone()
            .oneshot(request(
                "GET",
                "/control/v1/tasks?archived=false",
                OWNER_TOKEN,
                None,
            ))
            .await
            .unwrap();
        reads.push(started.elapsed());
        assert_eq!(response.status(), StatusCode::OK);
        tokio::time::sleep(READ_EVERY.saturating_sub(started.elapsed())).await;
    }
    let commands = commands.await.unwrap();
    stop.store(true, Ordering::SeqCst);
    let mut refused_reports = 0;
    for sender in senders {
        refused_reports += sender.await.unwrap();
    }

    let slowest_read = reads.iter().max().copied().unwrap_or_default();
    let median_read = median(&mut reads.clone());
    let mut command_times: Vec<_> = commands.iter().map(|(took, _)| *took).collect();
    let slowest_command = command_times.iter().max().copied().unwrap_or_default();
    let median_command = median(&mut command_times);
    let log = logged();
    let warnings: Vec<_> = log
        .lines()
        .filter(|line| line.contains("slow owner request"))
        .collect();
    println!(
        "task list: {} reads, median {median_read:?}, slowest {slowest_read:?}; \
         operator commands: median {median_command:?}, slowest {slowest_command:?}, \
         statuses {:?}; refused runner reports: {refused_reports}; \
         slow owner request warnings: {}",
        reads.len(),
        commands
            .iter()
            .map(|(_, status)| status.as_u16())
            .collect::<Vec<_>>(),
        warnings.len()
    );
    if let Some(slowest) = warnings.iter().max_by_key(|line| {
        line.split(" total_ms=")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .and_then(|millis| millis.parse::<u64>().ok())
            .unwrap_or(0)
    }) {
        println!("slowest warning: {slowest}");
    }
    assert!(slowest_read < OWNER_LIMIT, "slowest read {slowest_read:?}");
    assert!(median_read < MEDIAN_BAR, "median read {median_read:?}");
    assert!(
        slowest_command < OWNER_LIMIT,
        "slowest command {slowest_command:?}"
    );
}
