//! The check of the runtime images of a local `narsor-web` (R4–R6, R11–R16, KTD13): a
//! periodic check in the background, and the routes the browser uses to see
//! the proposal and act on it. Every step goes through the shared flow of
//! [`narsor_api_client::task_image`], as `narsor-cli image …` and the TUI do.
//! There is one [`TaskImageService`], with its own loop and routes, for each
//! runtime.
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
//! Those of `runtime-runner`; `runtime-automation` has the same ones below
//! `/gateway/v1/automation-image`.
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
use narsor_api_client::task_image::text::{
    blocker_line, finding_lines, target_text, title, STALE_BUILD,
};
use narsor_api_client::task_image::{
    self, PublicationTarget, PublishOutcome, Result as FlowResult, TaskImageError,
    TaskImageErrorKind, TaskImageFlow, TaskImageOverview, TaskImageServer,
};
use narsor_protocol::controller::{
    PublishTaskImageRequest, PublishedTaskImage, RuntimeKind, TaskImageStatus, TaskSummary,
};
use serde::Serialize;

use crate::gateway::{Gateway, Upstream};
use crate::settings::TokenMode;

/// How often the loop starts the one-shot check. The controller runs it
/// only when the check interval has passed.
pub const CHECK_TICK: Duration = Duration::from_secs(15 * 60);

/// How the browser names "Check now" in a warning.
const CHECK_NOW: &str = "use Check now";

/// Whether the periodic check runs: `web.image_check` is on, and
/// `narsor-web` has a token of its own to read the published record with.
pub fn checks_run(image_check: bool, mode: TokenMode, own_token: bool) -> bool {
    image_check && (mode == TokenMode::Server || own_token)
}

impl TaskImageServer for Upstream {
    fn task_image(
        &self,
        runtime: RuntimeKind,
    ) -> BoxFuture<'_, Result<TaskImageStatus, ClientError>> {
        Box::pin(self.call(move |client| async move { client.task_image(runtime).await }))
    }

    fn publish_task_image<'a>(
        &'a self,
        runtime: RuntimeKind,
        request: &'a PublishTaskImageRequest,
    ) -> BoxFuture<'a, Result<PublishedTaskImage, ClientError>> {
        Box::pin(
            self.call(
                move |client| async move { client.publish_task_image(runtime, request).await },
            ),
        )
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
    /// Built, but not published: it waits and is sent at the next tick,
    /// unless the server refused it for good and it was dropped.
    NotPublished,
    /// The build failed.
    Failed,
}

/// A stopped task that the published image makes outdated (R16).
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
    /// Whether a check has ended since the start, also a failed one.
    checked: bool,
    running: Option<Operation>,
    last_build: Option<BuildResult>,
}

/// The check, build and publication of one runtime in `narsor-web`: the shared flow, one
/// operation at a time, and what the browser is told about it.
pub struct TaskImageService {
    flow: TaskImageFlow,
    activity: Mutex<Activity>,
}

/// One operation that runs; dropping it lets the next one start.
struct Running {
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
        let mut activity = self.activity();
        if activity.running.is_some() {
            return None;
        }
        activity.running = Some(operation);
        Some(Running {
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
            tracing::warn!(%error, "narsor-web: the image check failed");
        }
        self.activity().checked = true;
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
            Ok(PublishOutcome::Published {
                record,
                stale_tasks,
            }) => {
                let reference = record.record.image.as_str().map(str::to_string);
                let mut result = BuildResult::new(BuildEnd::Published, reference.or(image), None);
                match stale_tasks {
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
                    tracing::warn!(%error, "narsor-web: the image check failed");
                }
                let message =
                    format!("{STALE_BUILD} narsor-web checked again against the new one.");
                BuildResult::new(BuildEnd::Stale, image, Some(message))
            }
            Ok(PublishOutcome::NothingWaiting) => {
                BuildResult::new(BuildEnd::Published, image, None)
            }
            Err(error) => {
                let mut message = format!("The image is built, but it was not published: {error}.");
                if self.flow.waits_for_publication().await {
                    message.push_str(" narsor-web tries again at its next check.");
                }
                BuildResult::new(BuildEnd::NotPublished, image, Some(message))
            }
        }
    }

    /// What the browser is shown about `overview`.
    fn view(&self, overview: &TaskImageOverview) -> OverviewView {
        let state = &overview.state;
        let activity = self.activity();
        let active = overview.target != PublicationTarget::None;
        // An instance need not have automations: their image is not shown
        // before something is known about it.
        let known = self.flow.runtime() == RuntimeKind::Runner
            || activity.checked
            || overview.record.is_some()
            || state.last_check.is_some();
        let (changes, warnings) = if active {
            finding_lines(state, CHECK_NOW)
        } else {
            Default::default()
        };
        let proposal = active && state.needs_proposal();
        OverviewView {
            defined: known && overview.is_defined(),
            target: TargetView::of(&overview.target),
            record: overview.record.as_ref().map(|published| RecordView {
                reference: published.record.image.as_str().map(str::to_string),
                generation: published.generation,
                published_at: published.published_at,
            }),
            checked_at: state.last_check.as_ref().map(|check| check.checked_at),
            changes,
            warnings,
            proposal,
            publishes_only: active && state.publishes_only(),
            build_blocker: state
                .build_blocker()
                .filter(|_| proposal)
                .map(|blocker| blocker_line(blocker, CHECK_NOW)),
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
    /// Whether the instance uses the runtime; the browser shows nothing
    /// about it otherwise.
    defined: bool,
    target: TargetView,
    record: Option<RecordView>,
    checked_at: Option<DateTime<Utc>>,
    /// The changes and warnings of the last check, one safe line each.
    changes: Vec<String>,
    warnings: Vec<String>,
    /// Something to build or publish: **Build** / **Skip** / **Later**.
    proposal: bool,
    /// **Publish new version** in place of **Build**: no image is built.
    publishes_only: bool,
    /// Why a build would be refused now, and what to do first, in place of
    /// **Build**.
    build_blocker: Option<String>,
    pending_publication: bool,
    running: Option<Operation>,
    last_build: Option<BuildResult>,
}

#[derive(Debug, Serialize)]
struct TargetView {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    /// The target in words.
    text: String,
}

impl TargetView {
    fn of(target: &PublicationTarget) -> Self {
        let (kind, user) = match target {
            PublicationTarget::None => ("none", None),
            PublicationTarget::Unknown => ("unknown", None),
            PublicationTarget::Local { user, .. } => ("local", Some(user.to_string())),
            PublicationTarget::Registry { user } => ("registry", Some(user.to_string())),
            PublicationTarget::DockerNotAnswering => ("docker_not_answering", None),
        };
        Self {
            kind,
            user,
            text: target_text(target),
        }
    }
}

#[derive(Debug, Serialize)]
struct RecordView {
    reference: Option<String>,
    generation: u64,
    published_at: DateTime<Utc>,
}

/// The routes of the browser for the runtime of `service`, behind the
/// session token.
pub(crate) fn routes(
    service: Arc<TaskImageService>,
    gateway: Arc<Gateway>,
) -> Router<Arc<Gateway>> {
    let base = match service.flow.runtime() {
        RuntimeKind::Runner => "/gateway/v1/task-image",
        RuntimeKind::Automation => "/gateway/v1/automation-image",
    };
    Router::new()
        .route(base, get(overview))
        .route(&format!("{base}/check"), post(check))
        .route(&format!("{base}/build"), post(build))
        .route(&format!("{base}/skip"), post(skip))
        .route_layer(middleware::from_fn_with_state(gateway, session))
        .with_state(service)
}

async fn session(State(gateway): State<Arc<Gateway>>, request: Request, next: Next) -> Response {
    if !gateway.session_matches(request.headers()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(request).await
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
        TaskImageErrorKind::Failure | TaskImageErrorKind::OldRuntime => {
            error_body(StatusCode::BAD_GATEWAY, "task_image_failed", &error.message)
        }
    }
}

fn busy(service: &TaskImageService) -> Response {
    error_body(
        StatusCode::CONFLICT,
        "task_image_busy",
        &format!(
            "{}: a check or build is already running.",
            title(service.flow.runtime())
        ),
    )
}

async fn overview(State(service): State<Arc<TaskImageService>>) -> Response {
    service.overview().await
}

/// "Check now": ignores the interval and accepts changed scripts and new
/// secrets of catalog sets.
async fn check(State(service): State<Arc<TaskImageService>>) -> Response {
    let Some(running) = service.begin(Operation::Check) else {
        return busy(&service);
    };
    let checked = service.flow.check(true).await;
    drop(running);
    match checked {
        Ok(outcome) => (StatusCode::OK, Json(service.view(&outcome.overview))).into_response(),
        Err(error) => refusal(&error),
    }
}

/// **Build**: starts the build and its publication, and answers at once.
async fn build(State(service): State<Arc<TaskImageService>>) -> Response {
    let Some(running) = service.begin(Operation::Build) else {
        return busy(&service);
    };
    let worker = Arc::clone(&service);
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
async fn skip(State(service): State<Arc<TaskImageService>>) -> Response {
    if let Err(error) = task_image::skip(service.flow.store(), service.flow.runtime()).await {
        return refusal(&error);
    }
    service.overview().await
}

#[cfg(test)]
mod tests {
    use axum::body::{to_bytes, Body};
    use axum::http::{header, Method};
    use chrono::Duration as ChronoDuration;
    use narsor_api_client::api::token::TokenSource;
    use narsor_api_client::api::ApiClient;
    use narsor_api_client::task_image::testing::{component_changed, docker, FlowHarness};
    use narsor_api_client::task_image::{ImageFor, ImagePlace, TaskImageSettings};
    use narsor_protocol::controller::{ImageUser, TASK_IMAGE_INVALID_CODE};
    use narsor_shared::task_image_state::{Finding, LastCheck, TaskImageStateStore};
    use serde_json::Value;
    use tower::ServiceExt as _;

    use super::*;

    const PORT: u16 = 8484;
    const SESSION: &str = "session";
    const USER: ImageUser = ImageUser {
        uid: 1000,
        gid: 1000,
    };

    /// A gateway with the task image service over the doubles; the
    /// controller runs on this computer's Docker daemon.
    struct Harness {
        flow: FlowHarness,
        service: Arc<TaskImageService>,
        automation: Arc<TaskImageService>,
    }

    impl Harness {
        fn new() -> Self {
            let flow = FlowHarness::new(
                Some(docker("daemon", USER)),
                Some("daemon"),
                TaskImageSettings::default(),
            );
            Self {
                service: TaskImageService::new(flow.flow.clone()),
                automation: TaskImageService::new(flow.flow.for_runtime(RuntimeKind::Automation)),
                flow,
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
                gateway
                    .with_task_image(Arc::clone(&self.service))
                    .with_task_image(Arc::clone(&self.automation))
                    .router()
            } else {
                gateway.router()
            }
        }

        fn store(&self) -> &TaskImageStateStore {
            self.flow.store()
        }

        fn propose(&self) {
            self.flow
                .finds(vec![component_changed("glab", "1.52.0", "1.53.0")]);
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
        assert_eq!(
            checked["changes"],
            serde_json::json!(["glab 1.52.0 → 1.53.0"])
        );
        assert_eq!(checked["publishes_only"], false);

        let (status, _) = send(
            &router,
            signed(Method::POST, "/gateway/v1/task-image/build"),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let after = settled(&router).await;

        assert_eq!(harness.flow.controller.builds().len(), 1);
        assert_eq!(harness.flow.server.publications.lock().unwrap().len(), 1);
        assert_eq!(after["last_build"]["outcome"], "published", "{after}");
        assert_eq!(after["record"]["generation"], 1);
    }

    /// The automations' image has its own routes, slot and result, and is
    /// not shown in an instance that does not define it.
    #[tokio::test]
    async fn the_automation_image_is_checked_and_built_on_its_own() {
        let harness = Harness::new();
        let router = harness.router(TokenMode::Server, true);
        let _held = harness.service.begin(Operation::Check).unwrap();
        let shown = || send(&router, signed(Method::GET, "/gateway/v1/automation-image"));
        assert_eq!(shown().await.1["defined"], false, "nothing is known yet");
        harness.automation.automatic_check().await;
        assert_eq!(shown().await.1["defined"], false);

        let change = component_changed("glab", "1.52.0", "1.53.0");
        harness
            .flow
            .finds_for(RuntimeKind::Automation, vec![change, Finding::BaseSkipped]);
        harness.automation.automatic_check().await;
        let (_, body) = shown().await;
        assert_eq!(body["defined"], true);
        assert_eq!(body["proposal"], true);
        let blocker = body["build_blocker"].as_str().unwrap();
        assert!(blocker.contains("Docker is not available"), "{blocker}");

        let build = signed(Method::POST, "/gateway/v1/automation-image/build");
        assert_eq!(send(&router, build).await.0, StatusCode::ACCEPTED);
        while harness.automation.activity().running.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let server = &harness.flow.server;
        assert!(server.record_of(RuntimeKind::Automation).is_some());
        assert_eq!(server.record(), None);
    }

    #[tokio::test]
    async fn a_second_build_is_refused_while_one_runs() {
        let harness = Harness::new();
        let router = harness.router(TokenMode::Server, true);
        let _held = harness.service.begin(Operation::Check).unwrap();

        let (status, body) = send(
            &router,
            signed(Method::POST, "/gateway/v1/task-image/build"),
        )
        .await;

        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["code"], "task_image_busy");
        assert!(harness.flow.controller.builds().is_empty());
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

        let builds = harness.flow.controller.builds();
        assert_eq!(builds.len(), 1);
        assert_eq!(builds[0].definition, None);
        let expected = ImageFor {
            place: ImagePlace::Local {
                engine: narsor_shared::config::local_controller::ContainerEngine::Docker,
            },
            user: USER,
        };
        assert_eq!(builds[0].image_for, expected);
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
        assert!(harness.flow.controller.builds().is_empty());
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
        assert!(harness.flow.controller.builds().is_empty());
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
                    findings: vec![component_changed("glab", "1.52.0", "1.53.0")],
                    warnings: vec!["claude: the script ran longer than 60 s".into()],
                    needs_no_image_build: false,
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
        assert!(harness.flow.controller.checks().is_empty());
    }

    #[tokio::test]
    async fn a_tick_publishes_a_waiting_build_then_checks() {
        let harness = Harness::new();
        *harness.flow.server.publish_failure.lock().unwrap() =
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
        assert_eq!(harness.flow.server.record().unwrap().generation, 1);
        let checks = harness.flow.controller.checks();
        assert_eq!(checks.len(), 1);
        assert!(!checks[0].manual, "an automatic check is not a manual one");
    }

    #[tokio::test]
    async fn only_a_build_that_still_waits_is_promised_another_try() {
        for (failure, waits) in [
            (ClientError::Unavailable("offline".into()), true),
            (
                ClientError::Request {
                    code: TASK_IMAGE_INVALID_CODE.into(),
                    message: "not valid".into(),
                },
                false,
            ),
        ] {
            let harness = Harness::new();
            *harness.flow.server.publish_failure.lock().unwrap() = Some(failure);

            harness.service.build().await;

            let ended = harness.service.activity().last_build.clone().unwrap();
            assert_eq!(ended.outcome, BuildEnd::NotPublished);
            let message = ended.message.unwrap();
            assert_eq!(message.contains("tries again"), waits, "{message}");
        }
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
        assert_eq!(body["changes"], serde_json::json!([]));
    }
}
