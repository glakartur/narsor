//! The task image check of a local `narsor-web` (R4–R6, R11–R16, KTD13): a
//! periodic check in the background, and the routes the browser uses to see
//! the proposal and act on it. Every step goes through the shared flow of
//! [`narsor_api_client::task_image`], as `narsor-cli image …` and the TUI do.
//!
//! # When it runs
//!
//! | `web.image_check` | `web.token` | routes | periodic check |
//! |---|---|---|---|
//! | `false` | any | absent (`404`) | no |
//! | `true` | `server` | present | yes |
//! | `true` | `passthrough`, with a token of its own | absent (`404`) | yes |
//! | `true` | `passthrough`, without a token of its own | absent (`404`) | no |
//!
//! The check compares against the record the server published (KTD8), so it
//! needs a token of `narsor-web`'s own. In the `passthrough` mode only the
//! browser holds a token, unless the operator gave `narsor-web` one
//! (`--token-file`, `--token-command`, `NARSOR_TOKEN`); without it the
//! check cannot read the record and does not run ([`checks_run`]).
//!
//! The loop publishes a build that waits for publication, then starts the
//! one-shot check every [`CHECK_TICK`]. The one-shot controller keeps the
//! interval (`client.image.check_interval`, 24 h by default) and the lock
//! of the state file, so a tick is cheap, and a check that the TUI ran 2 h
//! ago is shown, not repeated (AE5).
//!
//! # Routes
//!
//! | route | what it does |
//! |---|---|
//! | `GET /gateway/v1/task-image` | the record, the target, the last check, what runs, the last build |
//! | `POST /gateway/v1/task-image/check` | "Check now": a manual check, answered when it ends |
//! | `POST /gateway/v1/task-image/build` | **Build**: build and publish in the background (`202`) |
//! | `POST /gateway/v1/task-image/skip` | **Skip these versions** |
//!
//! They need the session token, behind the `Host`/`Origin` guard of
//! [`crate::gateway`]. A POST takes no parameter from the caller: its body
//! is not read. The registry prefix, the task user and the runtime file
//! come only from the settings, the state file and the controller's
//! capability. One check or build runs at a time; another is refused with
//! `409 task_image_busy`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use narsor_api_client::api::ClientError;
use narsor_api_client::task_image::{
    published_reference, PublicationTarget, PublishOutcome, Result as FlowResult, TaskImageError,
    TaskImageErrorKind, TaskImageFlow, TaskImageOverview, TaskImageServer, TaskImageSettings,
};
use narsor_protocol::controller::{
    PublishTaskImageRequest, PublishedTaskImage, TaskImageStatus, TaskSummary,
};
use narsor_shared::config::Resolved;
use narsor_shared::task_image_state::Finding;
use serde::Serialize;
use tokio::sync::OwnedMutexGuard;

use crate::gateway::{Gateway, Upstream};
use crate::settings::TokenMode;

/// How often the loop starts the one-shot check. The controller runs it
/// only when the check interval has passed.
pub const CHECK_TICK: Duration = Duration::from_secs(15 * 60);

/// Why a build was dropped at publication (KTD10).
const STALE: &str = "Another task image was published after this build was based on the \
     previous one, so the build was dropped. narsor-web checked again against the new one.";

/// Whether the periodic check runs: `web.image_check` is on, and
/// `narsor-web` has a token of its own to read the published record with.
pub fn checks_run(image_check: bool, mode: TokenMode, own_token: bool) -> bool {
    image_check && (mode == TokenMode::Server || own_token)
}

/// The flow's settings from `narsor-web`'s configuration.
pub fn image_settings(config: &Resolved) -> TaskImageSettings {
    TaskImageSettings {
        check_interval: config.image_check_interval(),
        registry: config.image_registry().map(str::to_string),
        runtime: None,
    }
}

impl TaskImageServer for Upstream {
    fn task_image(&self) -> BoxFuture<'_, Result<TaskImageStatus, ClientError>> {
        Box::pin(self.call(|client| async move { client.task_image().await }))
    }

    fn publish_task_image<'a>(
        &'a self,
        request: &'a PublishTaskImageRequest,
    ) -> BoxFuture<'a, Result<PublishedTaskImage, ClientError>> {
        Box::pin(self.call(move |client| async move { client.publish_task_image(request).await }))
    }

    fn active_tasks(&self) -> BoxFuture<'_, Result<Vec<TaskSummary>, ClientError>> {
        Box::pin(self.call(|client| async move { TaskImageServer::active_tasks(&client).await }))
    }
}

/// What runs now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Check,
    Build,
}

/// How the last build or publication ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum BuildEnd {
    /// Published; `stale_tasks` may refresh their environment.
    Published,
    /// Dropped: another record was published meanwhile (KTD10).
    Stale,
    /// Built, but not published: it waits and is sent at the next tick.
    NotPublished,
    /// The build failed.
    Failed,
}

/// A stopped task that runs an older image than the published one (R16).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct StaleTask {
    task_id: String,
    title: Option<String>,
    generation: u64,
}

/// The last build or publication, for the browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct BuildResult {
    outcome: BuildEnd,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    stale_tasks: Vec<StaleTask>,
    finished_at: DateTime<Utc>,
}

impl BuildResult {
    fn new(outcome: BuildEnd, image: Option<String>, message: Option<String>) -> Self {
        Self {
            outcome,
            image,
            message,
            stale_tasks: Vec::new(),
            finished_at: Utc::now(),
        }
    }
}

#[derive(Debug, Default)]
struct Activity {
    running: Option<Operation>,
    last_build: Option<BuildResult>,
}

/// The check, build and publication of `narsor-web`: the shared flow, one
/// operation at a time, and what the browser is told about it.
pub struct TaskImageService {
    flow: TaskImageFlow,
    busy: Arc<tokio::sync::Mutex<()>>,
    activity: Mutex<Activity>,
}

/// One operation that runs; dropping it lets the next one start.
struct Running {
    _guard: OwnedMutexGuard<()>,
    service: Arc<TaskImageService>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.service.activity().running = None;
    }
}

impl TaskImageService {
    pub fn new(flow: TaskImageFlow) -> Arc<Self> {
        Arc::new(Self {
            flow,
            busy: Arc::new(tokio::sync::Mutex::new(())),
            activity: Mutex::new(Activity::default()),
        })
    }

    fn activity(&self) -> std::sync::MutexGuard<'_, Activity> {
        self.activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Claims the one slot for `operation`; `None` while another runs.
    fn begin(self: &Arc<Self>, operation: Operation) -> Option<Running> {
        let guard = Arc::clone(&self.busy).try_lock_owned().ok()?;
        self.activity().running = Some(operation);
        Some(Running {
            _guard: guard,
            service: Arc::clone(self),
        })
    }

    /// Checks at start and then every [`CHECK_TICK`], until the runtime ends.
    pub fn spawn_checks(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let service = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                service.automatic_check().await;
                tokio::time::sleep(CHECK_TICK).await;
            }
        })
    }

    /// One tick: publishes a build that waits, then asks the controller
    /// for a check, which runs only when it is due. Skipped while a check
    /// or build of the browser runs.
    async fn automatic_check(self: &Arc<Self>) {
        let Some(_running) = self.begin(Operation::Check) else {
            return;
        };
        if let Some(publication) = self.flow.publish_pending_at_start().await {
            let result = self.after_publication(None, publication).await;
            self.activity().last_build = Some(result);
        }
        if let Err(error) = self.flow.check(false).await {
            tracing::warn!(%error, "narsor-web: the task image check failed");
        }
    }

    /// Builds and publishes, then records how it ended.
    async fn build(&self) {
        let result = match self.flow.build(None).await {
            Ok(built) => {
                self.after_publication(Some(built.report.image), built.publication)
                    .await
            }
            Err(error) => BuildResult::new(BuildEnd::Failed, None, Some(error.message)),
        };
        self.activity().last_build = Some(result);
    }

    /// How a publication ended; a stale build is followed by a new check.
    async fn after_publication(
        &self,
        image: Option<String>,
        publication: FlowResult<PublishOutcome>,
    ) -> BuildResult {
        match publication {
            Ok(PublishOutcome::Published(published)) => {
                let reference = published_reference(&published).map(str::to_string);
                let mut result = BuildResult::new(BuildEnd::Published, reference.or(image), None);
                match self.flow.stale_tasks(&published).await {
                    Ok(tasks) => {
                        result.stale_tasks = tasks
                            .into_iter()
                            .map(|task| StaleTask {
                                task_id: task.task_id.to_string(),
                                title: task.title,
                                generation: task.generation,
                            })
                            .collect();
                    }
                    Err(error) => result.message = Some(error.message),
                }
                result
            }
            Ok(PublishOutcome::Stale) => {
                if let Err(error) = self.flow.check(false).await {
                    tracing::warn!(%error, "narsor-web: the task image check failed");
                }
                BuildResult::new(BuildEnd::Stale, image, Some(STALE.to_string()))
            }
            Ok(PublishOutcome::NothingWaiting) => {
                BuildResult::new(BuildEnd::Published, image, None)
            }
            Err(error) => BuildResult::new(
                BuildEnd::NotPublished,
                image,
                Some(format!(
                    "The image is built, but it was not published: {error}. narsor-web tries \
                     again at its next check."
                )),
            ),
        }
    }

    /// What the browser is shown about `overview`.
    fn view(&self, overview: &TaskImageOverview) -> OverviewView {
        let state = &overview.state;
        let activity = self.activity();
        let active = overview.target != PublicationTarget::None;
        OverviewView {
            target: TargetView::of(&overview.target),
            record: overview.record.as_ref().map(|published| RecordView {
                reference: published_reference(published).map(str::to_string),
                generation: published.generation,
                published_at: published.published_at,
            }),
            checked_at: state.last_check.as_ref().map(|check| check.checked_at),
            findings: if active {
                state.visible_findings().into_iter().cloned().collect()
            } else {
                Vec::new()
            },
            warnings: state
                .last_check
                .iter()
                .filter(|_| active)
                .flat_map(|check| check.warnings.clone())
                .collect(),
            proposal: active && state.needs_proposal(),
            docker_unavailable: active && state.docker_unavailable(),
            pending_publication: active && state.pending_publication.is_some(),
            running: activity.running,
            last_build: activity.last_build.clone(),
        }
    }

    async fn overview(&self) -> Response {
        match self.flow.status().await {
            Ok(overview) => (StatusCode::OK, Json(self.view(&overview))).into_response(),
            Err(error) => refusal(&error),
        }
    }
}

#[derive(Debug, Serialize)]
struct OverviewView {
    target: TargetView,
    record: Option<RecordView>,
    checked_at: Option<DateTime<Utc>>,
    /// The findings of the last check that are not skipped.
    findings: Vec<Finding>,
    warnings: Vec<String>,
    /// Something to build or publish: **Build** / **Skip** / **Later**.
    proposal: bool,
    docker_unavailable: bool,
    pending_publication: bool,
    running: Option<Operation>,
    last_build: Option<BuildResult>,
}

#[derive(Debug, Serialize)]
struct TargetView {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
}

impl TargetView {
    fn of(target: &PublicationTarget) -> Self {
        let (kind, user) = match target {
            PublicationTarget::None => ("none", None),
            PublicationTarget::Unknown => ("unknown", None),
            PublicationTarget::Local { user } => ("local", Some(user.to_string())),
            PublicationTarget::Registry { user } => ("registry", Some(user.to_string())),
        };
        Self { kind, user }
    }
}

#[derive(Debug, Serialize)]
struct RecordView {
    reference: Option<String>,
    generation: u64,
    published_at: DateTime<Utc>,
}

/// The routes of the browser, behind the session token.
pub(crate) fn routes(gateway: Arc<Gateway>) -> Router<Arc<Gateway>> {
    Router::new()
        .route("/gateway/v1/task-image", get(overview))
        .route("/gateway/v1/task-image/check", post(check))
        .route("/gateway/v1/task-image/build", post(build))
        .route("/gateway/v1/task-image/skip", post(skip))
        .route_layer(middleware::from_fn_with_state(gateway, session))
}

async fn session(State(gateway): State<Arc<Gateway>>, request: Request, next: Next) -> Response {
    if !gateway.session_matches(request.headers()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(request).await
}

fn service(gateway: &Gateway) -> &Arc<TaskImageService> {
    gateway
        .task_image()
        .expect("the task image routes exist only with the service")
}

fn error_body(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(serde_json::json!({ "code": code, "message": message })),
    )
        .into_response()
}

fn refusal(error: &TaskImageError) -> Response {
    match error.kind {
        TaskImageErrorKind::Usage => error_body(
            StatusCode::UNPROCESSABLE_ENTITY,
            "task_image_refused",
            &error.message,
        ),
        TaskImageErrorKind::Failure => {
            error_body(StatusCode::BAD_GATEWAY, "task_image_failed", &error.message)
        }
    }
}

fn busy() -> Response {
    error_body(
        StatusCode::CONFLICT,
        "task_image_busy",
        "A task image check or build is already running.",
    )
}

async fn overview(State(gateway): State<Arc<Gateway>>) -> Response {
    service(&gateway).overview().await
}

/// "Check now": ignores the interval and accepts changed set scripts.
async fn check(State(gateway): State<Arc<Gateway>>) -> Response {
    let service = service(&gateway);
    let Some(running) = service.begin(Operation::Check) else {
        return busy();
    };
    let checked = service.flow.check(true).await;
    drop(running);
    match checked {
        Ok(outcome) => (StatusCode::OK, Json(service.view(&outcome.overview))).into_response(),
        Err(error) => refusal(&error),
    }
}

/// **Build**: starts the build and its publication, and answers at once.
async fn build(State(gateway): State<Arc<Gateway>>) -> Response {
    let service = service(&gateway);
    let Some(running) = service.begin(Operation::Build) else {
        return busy();
    };
    let worker = Arc::clone(service);
    tokio::spawn(async move {
        let _running = running;
        worker.build().await;
    });
    let mut response = service.overview().await;
    if response.status() == StatusCode::OK {
        *response.status_mut() = StatusCode::ACCEPTED;
    }
    response
}

/// **Skip these versions**.
async fn skip(State(gateway): State<Arc<Gateway>>) -> Response {
    let service = service(&gateway);
    if let Err(error) = service.flow.skip().await {
        return refusal(&error);
    }
    service.overview().await
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use axum::body::{to_bytes, Body};
    use axum::http::{header, Method};
    use chrono::Duration as ChronoDuration;
    use narsor_api_client::api::token::TokenSource;
    use narsor_api_client::api::ApiClient;
    use narsor_api_client::task_image::testing::{FakeController, FakeDocker, FakeServer};
    use narsor_protocol::controller::{ImageCapability, ImageUser};
    use narsor_shared::task_image_state::{LastCheck, TaskImageStateStore};
    use serde_json::Value;
    use tower::ServiceExt as _;

    use super::*;

    const PORT: u16 = 8484;
    const SESSION: &str = "session";
    const USER: ImageUser = ImageUser {
        uid: 1000,
        gid: 1000,
    };

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("narsor-web-image-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A gateway with the task image service over the doubles; the
    /// controller runs on this computer's Docker daemon.
    struct Harness {
        root: TempRoot,
        server: Arc<FakeServer>,
        controller: Arc<FakeController>,
        service: Arc<TaskImageService>,
    }

    impl Harness {
        fn new() -> Self {
            let root = TempRoot::new();
            let server = Arc::new(FakeServer::with_target(Some(ImageCapability::Docker {
                daemon_id: "daemon".into(),
                user: USER,
            })));
            let controller = Arc::new(FakeController::new(&root.0));
            let flow = TaskImageFlow::new(
                server.clone(),
                controller.clone(),
                Arc::new(FakeDocker(Some("daemon".into()))),
                &root.0,
                TaskImageSettings::default(),
            );
            Self {
                service: TaskImageService::new(flow),
                root,
                server,
                controller,
            }
        }

        fn router(&self, mode: TokenMode, with_service: bool) -> Router {
            let client = ApiClient::remote(
                "http://127.0.0.1:9",
                TokenSource::Static("server-token".into()),
            )
            .unwrap();
            let session = (mode == TokenMode::Server).then(|| SESSION.to_string());
            let gateway = Gateway::new(Upstream::fixed(client), mode, session, PORT);
            if with_service {
                gateway.with_task_image(Arc::clone(&self.service)).router()
            } else {
                gateway.router()
            }
        }

        fn store(&self) -> TaskImageStateStore {
            TaskImageStateStore::new(&self.root.0)
        }

        fn propose(&self) {
            *self.controller.findings.lock().unwrap() = vec![Finding::ComponentChanged {
                component: "glab".into(),
                from: Some("1.52.0".into()),
                to: "1.53.0".into(),
            }];
        }
    }

    fn request(method: Method, path: &str) -> axum::http::request::Builder {
        axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, format!("127.0.0.1:{PORT}"))
    }

    fn signed(method: Method, path: &str) -> axum::http::Request<Body> {
        request(method, path)
            .header(header::AUTHORIZATION, format!("Bearer {SESSION}"))
            .body(Body::empty())
            .unwrap()
    }

    async fn send(router: &Router, request: axum::http::Request<Body>) -> (StatusCode, Value) {
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    /// Reads the overview until no operation runs.
    async fn settled(router: &Router) -> Value {
        for _ in 0..200 {
            let (_, body) = send(router, signed(Method::GET, "/gateway/v1/task-image")).await;
            if body["running"].is_null() {
                return body;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the operation did not end");
    }

    #[tokio::test]
    async fn check_now_shows_the_proposal_and_build_publishes_once() {
        let harness = Harness::new();
        harness.propose();
        let router = harness.router(TokenMode::Server, true);

        let (status, checked) = send(
            &router,
            signed(Method::POST, "/gateway/v1/task-image/check"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{checked}");
        assert_eq!(checked["proposal"], true);
        assert_eq!(checked["target"]["kind"], "local");
        assert_eq!(checked["findings"][0]["component"], "glab");
        assert_eq!(checked["findings"][0]["to"], "1.53.0");

        let (status, _) = send(
            &router,
            signed(Method::POST, "/gateway/v1/task-image/build"),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let after = settled(&router).await;

        assert_eq!(harness.controller.builds().len(), 1);
        assert_eq!(harness.server.publications.lock().unwrap().len(), 1);
        assert_eq!(after["last_build"]["outcome"], "published", "{after}");
        assert_eq!(after["record"]["generation"], 1);
    }

    #[tokio::test]
    async fn a_second_build_is_refused_while_one_runs() {
        let harness = Harness::new();
        let router = harness.router(TokenMode::Server, true);
        let _held = Arc::clone(&harness.service.busy).try_lock_owned().unwrap();

        let (status, body) = send(
            &router,
            signed(Method::POST, "/gateway/v1/task-image/build"),
        )
        .await;

        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["code"], "task_image_busy");
        assert!(harness.controller.builds().is_empty());
    }

    #[tokio::test]
    async fn a_build_takes_nothing_from_the_request_body() {
        let harness = Harness::new();
        let router = harness.router(TokenMode::Server, true);
        let body = r#"{"push":"evil.example/team","runtime":"/etc/passwd","user":"0:0"}"#;
        let request = request(Method::POST, "/gateway/v1/task-image/build")
            .header(header::AUTHORIZATION, format!("Bearer {SESSION}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap();

        let (status, _) = send(&router, request).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        settled(&router).await;

        let builds = harness.controller.builds();
        assert_eq!(builds.len(), 1);
        assert_eq!(builds[0].push, None);
        assert_eq!(builds[0].runtime, None);
        assert_eq!(builds[0].user, USER);
    }

    #[tokio::test]
    async fn the_routes_refuse_a_missing_session_and_another_site() {
        let harness = Harness::new();
        let router = harness.router(TokenMode::Server, true);
        let unsigned = request(Method::POST, "/gateway/v1/task-image/build")
            .body(Body::empty())
            .unwrap();
        let wrong = request(Method::GET, "/gateway/v1/task-image")
            .header(header::AUTHORIZATION, "Bearer another")
            .body(Body::empty())
            .unwrap();
        let foreign = request(Method::POST, "/gateway/v1/task-image/build")
            .header(header::AUTHORIZATION, format!("Bearer {SESSION}"))
            .header(header::ORIGIN, "https://evil.example")
            .body(Body::empty())
            .unwrap();

        assert_eq!(send(&router, unsigned).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(send(&router, wrong).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(send(&router, foreign).await.0, StatusCode::FORBIDDEN);
        assert!(harness.controller.builds().is_empty());
    }

    #[tokio::test]
    async fn the_routes_exist_only_in_the_server_mode_with_the_check_on() {
        let harness = Harness::new();
        for (mode, with_service) in [(TokenMode::Passthrough, true), (TokenMode::Server, false)] {
            let router = harness.router(mode, with_service);
            for (method, path) in [
                (Method::GET, "/gateway/v1/task-image"),
                (Method::POST, "/gateway/v1/task-image/build"),
            ] {
                let (status, _) = send(&router, signed(method.clone(), path)).await;
                assert_eq!(
                    status,
                    StatusCode::NOT_FOUND,
                    "{mode:?} {with_service} {path}"
                );
            }
        }
        assert!(harness.controller.builds().is_empty());
    }

    #[test]
    fn the_check_runs_when_on_and_narsor_web_can_read_the_record() {
        for (image_check, mode, own_token, expected) in [
            (true, TokenMode::Server, false, true),
            (true, TokenMode::Passthrough, true, true),
            (true, TokenMode::Passthrough, false, false),
            (false, TokenMode::Server, true, false),
            (false, TokenMode::Passthrough, true, false),
        ] {
            assert_eq!(
                checks_run(image_check, mode, own_token),
                expected,
                "{image_check} {mode:?} {own_token}"
            );
        }
    }

    #[tokio::test]
    async fn a_check_of_two_hours_ago_is_shown_and_not_run_again() {
        // AE5: the TUI checked 2 h ago; the web shows its result.
        let harness = Harness::new();
        let checked_at = Utc::now() - ChronoDuration::hours(2);
        harness
            .store()
            .update(|state| {
                state.last_check = Some(LastCheck {
                    checked_at,
                    baseline_generation: None,
                    findings: vec![Finding::ComponentChanged {
                        component: "glab".into(),
                        from: Some("1.52.0".into()),
                        to: "1.53.0".into(),
                    }],
                    warnings: vec!["claude: the script ran longer than 60 s".into()],
                })
            })
            .unwrap();
        let router = harness.router(TokenMode::Server, true);

        let (status, body) = send(&router, signed(Method::GET, "/gateway/v1/task-image")).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["checked_at"]
                .as_str()
                .unwrap()
                .parse::<DateTime<Utc>>()
                .unwrap(),
            checked_at
        );
        assert_eq!(body["proposal"], true);
        assert_eq!(
            body["warnings"][0],
            "claude: the script ran longer than 60 s"
        );
        assert!(harness.controller.checks.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_tick_publishes_a_waiting_build_then_checks() {
        let harness = Harness::new();
        *harness.server.publish_failure.lock().unwrap() =
            Some(ClientError::Unavailable("the server restarts".into()));
        harness.service.build().await;
        assert!(harness
            .store()
            .read()
            .unwrap()
            .pending_publication
            .is_some());

        harness.service.automatic_check().await;

        assert!(harness
            .store()
            .read()
            .unwrap()
            .pending_publication
            .is_none());
        assert_eq!(harness.server.record().unwrap().generation, 1);
        assert_eq!(harness.controller.checks.lock().unwrap().len(), 1);
        let checks = harness.controller.checks.lock().unwrap();
        assert!(!checks[0].manual, "an automatic check is not a manual one");
    }

    #[tokio::test]
    async fn skip_hides_the_proposal() {
        let harness = Harness::new();
        harness.propose();
        let router = harness.router(TokenMode::Server, true);
        send(
            &router,
            signed(Method::POST, "/gateway/v1/task-image/check"),
        )
        .await;

        let (status, body) =
            send(&router, signed(Method::POST, "/gateway/v1/task-image/skip")).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["proposal"], false);
        assert_eq!(body["findings"], serde_json::json!([]));
    }
}
