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
    BackendId, GitIdentity, ResolvedEnvironment, ResourceProfile, TaskId, TaskLaunchSpec,
    TaskRepository, TaskRepositorySource, TaskWorkspace,
};
use narsor_engine::orchestration::{ControlPlane, NewTask, OwnerRef};
use narsor_engine::persistence::lock::FileLock;
use narsor_engine::persistence::ServerStatePaths;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::http::{controller_routes, owner_routes, runner_routes};
use super::test_support::NoLaunches;
use crate::auth_gate::{require_owner, OwnerAuth};

const OWNER_TOKEN: &str = "owner-token";

/// The async workers of the runtime of each test.
const WORKERS: usize = 2;

/// How long the stalled write of the first test holds its task's lock.
const SLOW_WRITE: StdDuration = StdDuration::from_secs(5);

/// How long an owner request may take: the owner client's own limit.
const OWNER_LIMIT: StdDuration = StdDuration::from_millis(800);

/// Long enough for the polls of the locked task to reach the workers.
const SETTLE: StdDuration = StdDuration::from_millis(300);

/// A task and the credential of its runner.
struct Runner {
    task_id: TaskId,
    token: String,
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
        let root =
            std::env::temp_dir().join(format!("narsor-runner-http-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let service = Arc::new(ProtocolService::with_config(
            ControlPlane::new(ServerStatePaths::new(root.join("state"))),
            Arc::new(NoLaunches {
                catalog: root.join("catalog"),
            }),
            ProtocolConfig::default(),
        ));
        let runners = (0..tasks)
            .map(|index| {
                let task_id = TaskId::parse(format!("task-{index:02}")).unwrap();
                service
                    .control_plane()
                    .create_task(NewTask::new(
                        task_id.clone(),
                        OwnerRef::new(LOCAL_OWNER),
                        BackendId::parse("k8s").unwrap(),
                        launch_spec(),
                    ))
                    .unwrap();
                let (_, credential) = service
                    .credentials()
                    .issue_runner_session(
                        RunnerRole::Worker,
                        &task_id,
                        "pod-1",
                        1,
                        0,
                        Duration::hours(1),
                    )
                    .unwrap();
                Runner {
                    task_id,
                    token: credential.expose().to_string(),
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

    /// The daemon's arrangement: runner routes behind their gate, controller
    /// routes behind theirs, owner routes behind the owner gate.
    fn router(&self) -> Router {
        runner_routes(Arc::clone(&self.service))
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
    let sequence = runner.sequence.fetch_add(1, Ordering::SeqCst) + 1;
    let body = json!({
        "snapshot_sequence": sequence,
        "execution_status": "running",
        "event_cursor": sequence,
        "observed_at": Utc::now(),
    });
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
#[ignore = "red until runner requests leave the async workers"]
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
#[ignore = "red until runner requests leave the async workers"]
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
                sequence: Arc::clone(&fx.runners[0].sequence),
            };
            tokio::spawn(async move { send_poll(router, &task).await.status() })
        })
        .collect();
    std::thread::sleep(SETTLE);

    let other = Runner {
        task_id: fx.runners[1].task_id.clone(),
        token: fx.runners[1].token.clone(),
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
    let key = narsor_engine::auth::ControllerKey::generate();
    let (_, code) = fx
        .service
        .credentials()
        .create_enrollment(
            &BackendId::parse("k8s").unwrap(),
            None,
            Duration::minutes(5),
        )
        .unwrap();
    let enrolled = fx
        .service
        .enroll(narsor_engine::auth::pop::signed_enrollment_request(
            code.expose(),
            &key,
        ))
        .unwrap();
    let credential = narsor_engine::auth::ControllerCredential::new(enrolled.controller_id, key);
    replace_with_directory(state_paths(&fx).backend_lease_lock_file("k8s"));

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
