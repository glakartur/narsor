//! HTTP binding of the protocol: routers, credential gates and handlers.
//!
//! Five routers, merged into the daemon's API by `crate::api::routes`:
//!
//! | router | gate | prefix |
//! | --- | --- | --- |
//! | [`owner_routes`] | the API's own owner gate (it inserts the caller's [`OwnerRef`]) | `/control/v1` |
//! | [`controller_routes`] | controller credential → [`ControllerIdentity`] | `/controller/v1` |
//! | [`runner_routes`] | runner credential → [`RunnerIdentity`] | `/runner/v1` |
//! | [`observer_routes`] | observer run token → `Principal::ObserverRun`; an automation worker's credential → `Principal::ObserverWorker` | `/observer/v1` |
//! | [`egress_filter_routes`](super::egress_filter_http::egress_filter_routes) | a task Pod's egress filter credential → [`EgressReporterIdentity`](narsor_engine::controller_protocol::credentials::EgressReporterIdentity) | `/egress-filter/v1` |
//!
//! Each gate answers every refusal with a bare `401` — the same rule as the
//! API's token gate, so a credential is never confirmed or denied by
//! anything but the status code. `POST /controller/v1/enroll` sits outside
//! the controller gate: the one-time code in its body, signed by the key it
//! binds, is the credential.
//!
//! The controller gate reads the whole (bounded) body before the handler
//! does: a controller's signature covers it ([`narsor_engine::auth::pop`]), so a
//! request cannot be replayed with another body.
//!
//! Enrollment codes, the controller list and revocation are the installation
//! operator's: the owner gate marks such a caller with
//! [`narsor_engine::auth::Operator`], and these handlers refuse anyone else with a
//! bare `403`.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, MissingJsonContentType};
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State};
use axum::handler::Handler;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, on, post, put, MethodFilter, MethodRouter};
use axum::{Extension, Json, Router};
use futures::stream::{self, Stream};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

use crate::auth_gate::Operator;
use narsor_engine::api::RequestErrorResponse;
use narsor_engine::auth::pop::SignedRequest;
use narsor_engine::controller_protocol::credentials::{ControllerIdentity, RunnerIdentity};
use narsor_engine::controller_protocol::error::ProtocolError;
use narsor_engine::controller_protocol::service::{
    measure_request_into, ProtocolService, RequestIo,
};
use narsor_engine::controller_protocol::wire::*;
use narsor_engine::domain::TaskId;
use narsor_engine::materials::{
    MaterialAckRequest, MaterialAckResponse, MaterialListResponse, MaterialSummary,
    MaterialUploadResponse, MaterialView, BUNDLE_CONTENT_TYPE,
};
use narsor_engine::orchestration::{OwnerRef, TaskEvent};
use narsor_engine::persistence::read_stats::IoStats;
use narsor_protocol::controller::{
    ActiveRuntime, ActiveRuntimeQuery, ControllerTaskEgress, EgressAttemptsView,
    SetTaskEgressRequest, TaskEgressView, MAX_SNAPSHOT_BODY,
};

pub use super::observer_http::observer_routes;

type Service = Arc<ProtocolService>;
pub(super) type ProtocolResult<T> = Result<T, HttpProtocolError>;

/// A protocol refusal as an HTTP response (see its `IntoResponse`).
#[derive(Debug)]
pub(super) struct HttpProtocolError(pub(super) ProtocolError);

/// Runs a synchronous service call (file I/O under advisory locks) on the
/// blocking pool, so a loaded machine cannot starve the async workers.
pub(super) async fn blocking<T, F>(service: &Service, work: F) -> ProtocolResult<T>
where
    T: Send + 'static,
    F: FnOnce(&ProtocolService) -> Result<T, ProtocolError> + Send + 'static,
{
    service.run_blocking(work).await.map_err(HttpProtocolError)
}

/// Runs the store work of a runner request on the blocking pool, under
/// admission and the time limit (see
/// [`ProtocolService::run_runner_step`]). The permits are those of the
/// task of the verified `identity`. The work gets the identity back, so a
/// handler need not clone it. `kind` names the request in the warning of a
/// request over its time limit.
async fn runner_work<T, F>(
    service: &Service,
    identity: RunnerIdentity,
    kind: &'static str,
    work: F,
) -> ProtocolResult<T>
where
    T: Send + 'static,
    F: FnOnce(&ProtocolService, &RunnerIdentity) -> Result<T, ProtocolError> + Send + 'static,
{
    let task_id = identity.task_id.clone();
    ProtocolService::run_runner_step(service, Some(&task_id), kind, move |service| {
        work(service, &identity)
    })
    .await
    .map_err(HttpProtocolError)
}

/// Marks the response of a [`ProtocolError::Store`], so that the runner
/// routes can answer it as `503`.
#[derive(Debug, Clone, Copy)]
struct StoreFailed;

/// The layer of the runner routes: a store failure, in a handler or in the
/// credential gate, becomes `503` with the retry delay and a fixed body. The
/// error itself was logged where it happened. Owner and controller routes
/// have no such layer and keep their bare `500`: the controller treats a
/// `503` differently.
async fn runner_store_failures(
    State(service): State<Service>,
    request: Request,
    next: Next,
) -> Response {
    let response = next.run(request).await;
    if response.extensions().get::<StoreFailed>().is_none() {
        return response;
    }
    HttpProtocolError(ProtocolError::store_unavailable(
        service.config().store_retry_after,
    ))
    .into_response()
}

impl From<ProtocolError> for HttpProtocolError {
    fn from(error: ProtocolError) -> Self {
        Self(error)
    }
}

impl IntoResponse for HttpProtocolError {
    fn into_response(self) -> Response {
        match self.0 {
            ProtocolError::Unauthorized => StatusCode::UNAUTHORIZED.into_response(),
            ProtocolError::Forbidden => StatusCode::FORBIDDEN.into_response(),
            ProtocolError::NotFound => StatusCode::NOT_FOUND.into_response(),
            ProtocolError::BadRequest { code, message } => (
                StatusCode::BAD_REQUEST,
                Json(RequestErrorResponse {
                    code: code.into(),
                    message,
                }),
            )
                .into_response(),
            ProtocolError::Conflict { code, message } => (
                StatusCode::CONFLICT,
                Json(RequestErrorResponse {
                    code: code.into(),
                    message,
                }),
            )
                .into_response(),
            ProtocolError::Unavailable {
                code,
                message,
                retry_after,
            } => {
                let mut response = (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(RequestErrorResponse {
                        code: code.into(),
                        message,
                    }),
                )
                    .into_response();
                if let Some(delay) = retry_after {
                    // Whole seconds, rounded up: never asks for less.
                    let seconds = delay.as_secs() + u64::from(delay.subsec_nanos() > 0);
                    response
                        .headers_mut()
                        .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
                }
                response
            }
            ProtocolError::Internal(message) => {
                tracing::warn!(message, "control plane: internal error serving request");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
            ProtocolError::Store(message) => {
                tracing::warn!(message, "control plane: store error serving request");
                // Owner and controller routes answer this as it stands. The
                // runner routes find the mark and answer `503` instead.
                let mut response = StatusCode::INTERNAL_SERVER_ERROR.into_response();
                response.extensions_mut().insert(StoreFailed);
                response
            }
        }
    }
}

/// How often an idle control-plane stream sends a keep-alive comment.
const SSE_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// Largest controller request body the gate reads to check its signature.
/// Controllers send small JSON documents; nothing legitimate comes close.
const MAX_CONTROLLER_BODY: usize = 1024 * 1024;

/// Largest harness usage report a runner may send (R6a). A report holds a
/// few limits; anything larger is refused before it is read.
const MAX_USAGE_REPORT_BODY: usize = 16 * 1024;

/// The body limit of `POST /runner/v1/usage`.
fn usage_body_limit() -> DefaultBodyLimit {
    DefaultBodyLimit::max(MAX_USAGE_REPORT_BODY)
}

/// Owner-facing routes. They expect the caller's [`OwnerRef`] in the
/// request extensions, put there by the API's owner gate.
pub fn owner_routes<S>(service: Service) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/control/v1/tasks", get(list_tasks).post(create_task))
        .route("/control/v1/tasks/{task_id}", get(get_task))
        .route("/control/v1/tasks/{task_id}/commands", post(post_command))
        .route("/control/v1/tasks/{task_id}/move", post(post_move))
        .route(
            "/control/v1/tasks/{task_id}/refresh-environment",
            post(post_refresh_environment),
        )
        .route(
            "/control/v1/tasks/{task_id}/clone-draft",
            get(get_clone_draft),
        )
        .route(
            "/control/v1/concurrency-limit",
            get(get_concurrency_limit).put(put_concurrency_limit),
        )
        .route(
            "/control/v1/task-egress",
            get(get_task_egress).put(put_task_egress),
        )
        .route(
            "/control/v1/task-egress/attempts",
            get(get_task_egress_attempts),
        )
        .route("/control/v1/secrets", get(super::secrets_http::get_secrets))
        .route(
            "/control/v1/secrets/{runtime}/{name}",
            put(super::secrets_http::put_secret).delete(super::secrets_http::delete_secret),
        )
        .route("/control/v1/usage", get(get_usage))
        .route("/control/v1/executions", get(list_executions))
        .route("/control/v1/executions/{execution_id}", get(get_execution))
        .route("/control/v1/tasks/{task_id}/timeline", get(get_timeline))
        .route(
            "/control/v1/tasks/{task_id}/execution-events",
            get(get_execution_events),
        )
        .route("/control/v1/tasks/{task_id}/conductor", get(get_conductor))
        .route(
            "/control/v1/tasks/{task_id}/execution-details",
            get(get_execution_details),
        )
        .route(
            "/control/v1/tasks/{task_id}/execution-state",
            get(get_execution_state),
        )
        .route(
            "/control/v1/tasks/{task_id}/conversation",
            get(get_conversation),
        )
        .route(
            "/control/v1/tasks/{task_id}/attempts/{attempt_id}/conversation",
            get(get_conversation_page),
        )
        .route("/control/v1/tasks/{task_id}/input", post(post_input))
        .route("/control/v1/tasks/{task_id}/comment", post(post_comment))
        .route(
            "/control/v1/tasks/{task_id}/operator-commands",
            post(post_operator_command),
        )
        .route(
            "/control/v1/tasks/{task_id}/materials",
            get(list_materials).post(post_material),
        )
        .route(
            "/control/v1/tasks/{task_id}/materials/{material_id}",
            get(get_material).delete(delete_material),
        )
        .route(
            "/control/v1/tasks/{task_id}/materials/{material_id}/blobs/{sha256}",
            get(get_material_blob),
        )
        .route("/control/v1/tasks/{task_id}/events", get(get_events))
        .route("/control/v1/events/stream", get(get_stream))
        .route("/control/v1/enrollments", post(post_enrollment))
        .route("/control/v1/controllers", get(list_controllers))
        .route(
            "/control/v1/controllers/{controller_id}/revoke",
            post(post_revoke_controller),
        )
        .merge(super::observer_http::observer_owner_routes(Arc::clone(
            &service,
        )))
        .route_layer(middleware::from_fn(warn_on_slow_owner_request))
        .with_state(service)
}

/// An owner request that takes this long or longer leaves a warning. Half
/// of the owner client's limit of 800 ms (`narsor-api-client`): a request
/// over it uses half of the operator's budget, and the warning still comes
/// while the client waits, not only after it gave up.
const SLOW_OWNER_REQUEST: Duration = Duration::from_millis(400);

/// The live event stream stays open by design; its length is no fault.
const STREAM_ROUTE: &str = "/control/v1/events/stream";

/// A secret request waits for the controller by design.
const SECRET_ROUTES: &str = "/control/v1/secrets";

/// Where the time of a slow owner request went.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SlowOwnerRequest {
    total: Duration,
    reading: Duration,
    lock_wait: Duration,
    rest: Duration,
    files_read: u64,
    bytes_read: u64,
    bytes_written: u64,
}

/// The split of a request that took `total` and did the file work of `io`,
/// or `None` when the request was not slow.
fn slow_owner_request(total: Duration, io: &IoStats) -> Option<SlowOwnerRequest> {
    (total >= SLOW_OWNER_REQUEST).then(|| SlowOwnerRequest {
        total,
        reading: io.read_time,
        lock_wait: io.lock_wait,
        // Blocking work of one request can overlap, so the parts may add up
        // to more than the whole.
        rest: total.saturating_sub(io.read_time + io.lock_wait),
        files_read: io.files_read,
        bytes_read: io.bytes_read,
        bytes_written: io.bytes_written,
    })
}

/// The value of the `{task_id}` segment of `template` in `path`.
fn task_of<'a>(template: &str, path: &'a str) -> Option<&'a str> {
    template
        .split('/')
        .zip(path.split('/'))
        .find_map(|(name, value)| (name == "{task_id}").then_some(value))
}

/// Measures each owner request and warns when it is slow, with the split
/// of its time between reading files, waiting for locks and the rest.
async fn warn_on_slow_owner_request(request: Request, next: Next) -> Response {
    let template = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|matched| matched.as_str().to_string());
    let Some(kind) = template
        .filter(|template| template != STREAM_ROUTE && !template.starts_with(SECRET_ROUTES))
    else {
        return next.run(request).await;
    };
    let io = RequestIo::default();
    let watch = OwnerRequestWatch {
        kind,
        path: request.uri().path().to_string(),
        started: Instant::now(),
        io: Some(io.clone()),
    };
    let response = measure_request_into(io, next.run(request)).await;
    watch.answered();
    response
}

/// One owner request under measure. Dropped before [`Self::answered`] —
/// the client left, as the owner client does at its limit — it still
/// warns, once the work the request started has ended.
struct OwnerRequestWatch {
    kind: String,
    path: String,
    started: Instant,
    io: Option<RequestIo>,
}

impl OwnerRequestWatch {
    fn answered(mut self) {
        if let Some(io) = self.io.take() {
            warn_if_slow(
                &self.kind,
                &self.path,
                self.started.elapsed(),
                &io.stats(),
                None,
            );
        }
    }
}

impl Drop for OwnerRequestWatch {
    fn drop(&mut self) {
        let Some(io) = self.io.take() else {
            return;
        };
        let (kind, path, started) = (
            std::mem::take(&mut self.kind),
            std::mem::take(&mut self.path),
            self.started,
        );
        let client_left = started.elapsed();
        io.when_settled(move |stats| {
            warn_if_slow(&kind, &path, started.elapsed(), &stats, Some(client_left));
        });
    }
}

/// Logs one warning when the owner request of route `kind` on `path` took
/// `total` — `client_left` after its start when its client gave up first.
fn warn_if_slow(
    kind: &str,
    path: &str,
    total: Duration,
    io: &IoStats,
    client_left: Option<Duration>,
) {
    let Some(slow) = slow_owner_request(total, io) else {
        return;
    };
    let millis = |duration: Duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
    tracing::warn!(
        kind = %kind,
        task = task_of(kind, path).unwrap_or("none"),
        total_ms = millis(slow.total),
        read_ms = millis(slow.reading),
        lock_wait_ms = millis(slow.lock_wait),
        other_ms = millis(slow.rest),
        files_read = slow.files_read,
        bytes_read = slow.bytes_read,
        bytes_written = slow.bytes_written,
        cancelled = client_left.is_some(),
        client_left_ms = client_left.map(millis),
        "control plane: slow owner request"
    );
}

/// Controller-facing routes, behind the controller credential gate, plus
/// the unauthenticated enrollment.
pub fn controller_routes<S>(service: Service) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let gated = Router::new()
        .route("/controller/v1/heartbeat", post(post_heartbeat))
        .route("/controller/v1/runtime", get(get_active_runtime))
        .route(
            "/controller/v1/component-files/{sha256}",
            get(get_component_file),
        )
        .route(
            "/controller/v1/task-egress",
            get(get_controller_task_egress),
        )
        .route(
            "/controller/v1/secret-requests/claim",
            post(super::secrets_http::post_claim_secret_requests),
        )
        .route(
            "/controller/v1/secret-requests/{id}/result",
            post(super::secrets_http::post_secret_result),
        )
        .route("/controller/v1/key", post(post_rotate_key))
        .route("/controller/v1/lease", post(post_acquire_lease))
        .route("/controller/v1/lease/renew", post(post_renew_lease))
        .route("/controller/v1/lease/release", post(post_release_lease))
        .route("/controller/v1/commands", get(get_commands))
        .route("/controller/v1/acks", post(post_acks))
        .route("/controller/v1/reports", post(post_report))
        .route(
            "/controller/v1/tasks/{task_id}/runner-credentials",
            post(post_runner_credential),
        )
        .route(
            "/controller/v1/observer-worker-credentials",
            post(post_observer_worker_credential),
        )
        .route(
            "/controller/v1/observer-worker-credentials/revoke",
            post(post_revoke_observer_worker_credential),
        )
        .route(
            "/controller/v1/tasks/{task_id}/reader-credentials",
            post(post_reader_credential),
        )
        .route(
            "/controller/v1/tasks/{task_id}/launch-spec",
            get(get_launch_spec),
        )
        .route(
            "/controller/v1/tasks/{task_id}/environment",
            put(put_environment),
        )
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&service),
            require_controller,
        ));
    Router::new()
        .route("/controller/v1/enroll", post(post_enroll))
        .merge(gated)
        .with_state(service)
}

/// Runner-facing routes: every route of [`gated_runner_routes`] behind the
/// runner credential gate, and [`renewal_route`] behind its own.
pub fn runner_routes<S>(service: Service) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let gated = gated_runner_routes()
        .into_iter()
        .fold(Router::new(), RunnerRoute::add_to)
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&service),
            require_runner,
        ));
    // Its own gate: a credential that ran out may still renew.
    let renewal = RunnerRoute::add_to(Router::new(), renewal_route()).route_layer(
        middleware::from_fn_with_state(Arc::clone(&service), require_runner_renewal),
    );
    gated
        .merge(renewal)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&service),
            runner_store_failures,
        ))
        .with_state(service)
}

/// The method and path of every runner-facing route: exactly what
/// [`runner_routes`] serves, since it is built from the same routes.
#[cfg(test)]
pub(crate) fn runner_route_list() -> Vec<(Method, &'static str)> {
    gated_runner_routes()
        .into_iter()
        .chain([renewal_route()])
        .map(|route| (route.method, route.path))
        .collect()
}

/// One runner-facing route: its method, its path and what serves it.
struct RunnerRoute {
    /// Read only by [`runner_route_list`], which tests use.
    #[cfg_attr(not(test), allow(dead_code))]
    method: Method,
    path: &'static str,
    endpoint: MethodRouter<Service>,
}

impl RunnerRoute {
    fn new<H, T>(method: Method, path: &'static str, handler: H) -> Self
    where
        H: Handler<T, Service>,
        T: 'static,
    {
        let filter =
            MethodFilter::try_from(method.clone()).expect("a runner route uses a standard method");
        Self {
            method,
            path,
            endpoint: on(filter, handler),
        }
    }

    fn get<H: Handler<T, Service>, T: 'static>(path: &'static str, handler: H) -> Self {
        Self::new(Method::GET, path, handler)
    }

    fn post<H: Handler<T, Service>, T: 'static>(path: &'static str, handler: H) -> Self {
        Self::new(Method::POST, path, handler)
    }

    fn with_body_limit(mut self, limit: DefaultBodyLimit) -> Self {
        self.endpoint = self.endpoint.layer(limit);
        self
    }

    fn add_to(router: Router<Service>, route: Self) -> Router<Service> {
        router.route(route.path, route.endpoint)
    }
}

/// Every runner-facing route that needs a valid runner credential.
fn gated_runner_routes() -> Vec<RunnerRoute> {
    vec![
        RunnerRoute::post("/runner/v1/snapshots", post_snapshot)
            .with_body_limit(DefaultBodyLimit::max(MAX_SNAPSHOT_BODY)),
        RunnerRoute::get("/runner/v1/poll", get_poll),
        RunnerRoute::get("/runner/v1/launch-spec", get_runner_launch_spec),
        RunnerRoute::post("/runner/v1/usage", post_usage).with_body_limit(usage_body_limit()),
        RunnerRoute::post("/runner/v1/inputs/{input_id}/ack", post_input_ack),
        RunnerRoute::post("/runner/v1/commands/{command_id}/ack", post_command_ack),
        RunnerRoute::post(
            "/runner/v1/conversation-pages/{request_id}",
            post_conversation_page,
        ),
        RunnerRoute::post(
            "/runner/v1/execution-events/{request_id}",
            post_execution_events,
        ),
        RunnerRoute::post(
            "/runner/v1/conductor-reads/{request_id}",
            post_conductor_read,
        ),
        RunnerRoute::post(
            "/runner/v1/execution-details/{request_id}",
            post_execution_details,
        ),
        RunnerRoute::post(
            "/runner/v1/execution-states/{request_id}",
            post_execution_state,
        )
        .with_body_limit(DefaultBodyLimit::max(
            narsor_protocol::controller::MAX_EXECUTION_STATE_BODY,
        )),
        RunnerRoute::post("/runner/v1/relay-failures/{request_id}", post_relay_failure),
        RunnerRoute::post("/runner/v1/materials", post_runner_material),
        RunnerRoute::get("/runner/v1/materials/{material_id}", get_runner_material),
        RunnerRoute::get(
            "/runner/v1/materials/{material_id}/blobs/{sha256}",
            get_runner_material_blob,
        ),
        RunnerRoute::post(
            "/runner/v1/materials/{material_id}/ack",
            post_runner_material_ack,
        ),
    ]
}

/// Credential renewal, which a credential that ran out may still call.
fn renewal_route() -> RunnerRoute {
    RunnerRoute::post("/runner/v1/renew", post_renew)
}

fn bearer(request: &Request) -> Option<&str> {
    request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
}

/// The controller gate: a bare `401` for anything but a fresh, unreplayed
/// request signed by the key of an unrevoked controller identity.
async fn require_controller(
    State(service): State<Service>,
    request: Request,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_CONTROLLER_BODY).await else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let authorization = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let path_and_query = parts
        .uri
        .path_and_query()
        .map_or(parts.uri.path(), |value| value.as_str());
    let identity = service.authenticate_controller(&SignedRequest {
        authorization,
        method: parts.method.as_str(),
        path_and_query,
        body: &body,
    });
    match identity {
        Some(identity) => {
            let mut request = Request::from_parts(parts, axum::body::Body::from(body));
            request.extensions_mut().insert(identity);
            next.run(request).await
        }
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

/// The installation operator, or a bare `403` (R37: only the operator
/// enrolls, lists and revokes controllers).
fn require_operator(operator: Option<Extension<Operator>>) -> ProtocolResult<()> {
    operator
        .map(|_| ())
        .ok_or_else(|| ProtocolError::Forbidden.into())
}

/// The renewal gate: [`require_runner`], but a credential that expired
/// within the renewal grace still passes. Its store work runs under the
/// permit of the process only: the identity is not verified yet.
async fn require_runner_renewal(
    State(service): State<Service>,
    request: Request,
    next: Next,
) -> Response {
    let checked = match bearer(&request) {
        Some(token) => {
            let token = token.to_string();
            ProtocolService::run_runner_step(&service, None, "renewal_gate", move |service| {
                service.authenticate_runner_renewal(&token)
            })
            .await
        }
        None => Ok(None),
    };
    runner_gate(checked, request, next).await
}

/// The runner credential gate: a bare `401` for anything but the current,
/// unexpired credential of a current launch; `503` when the store fails.
async fn require_runner(State(service): State<Service>, request: Request, next: Next) -> Response {
    let checked = match bearer(&request) {
        Some(token) => {
            let token = token.to_string();
            ProtocolService::run_runner_step(&service, None, "credential_gate", move |service| {
                service.authenticate_runner(&token)
            })
            .await
        }
        None => Ok(None),
    };
    runner_gate(checked, request, next).await
}

/// Lets the request through for an identity and refuses it with a bare
/// `401` for none. A failed check is no refusal: it answers as the error it
/// is, and the runner layer turns a store failure into the `503`.
async fn runner_gate(
    checked: Result<Option<RunnerIdentity>, ProtocolError>,
    mut request: Request,
    next: Next,
) -> Response {
    match checked {
        Ok(Some(identity)) => {
            request.extensions_mut().insert(identity);
            next.run(request).await
        }
        Ok(None) => StatusCode::UNAUTHORIZED.into_response(),
        Err(error) => HttpProtocolError(error).into_response(),
    }
}

// ---------------------------------------------------------------------------
// Owner handlers
// ---------------------------------------------------------------------------

async fn create_task(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Json(request): Json<CreateTaskRequest>,
) -> ProtocolResult<(StatusCode, Json<TaskSummary>)> {
    let summary = blocking(&service, move |s| s.create_task(&owner, request)).await?;
    Ok((StatusCode::CREATED, Json(summary)))
}

async fn list_tasks(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Query(query): Query<TaskListQuery>,
) -> ProtocolResult<Json<TaskListResponse>> {
    Ok(Json(
        blocking(&service, move |s| {
            s.list_tasks_where(&owner, query.archived)
        })
        .await?,
    ))
}

async fn get_task(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
) -> ProtocolResult<Json<TaskSummary>> {
    Ok(Json(
        blocking(&service, move |s| s.task(&owner, &task_id)).await?,
    ))
}

async fn post_command(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
    Json(request): Json<OwnerCommandRequest>,
) -> ProtocolResult<Json<OwnerCommandResponse>> {
    Ok(Json(
        blocking(&service, move |s| s.command(&owner, &task_id, request)).await?,
    ))
}

async fn post_move(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
    Json(request): Json<MoveTaskRequest>,
) -> ProtocolResult<Json<TaskSummary>> {
    Ok(Json(
        blocking(&service, move |s| s.move_task(&owner, &task_id, request)).await?,
    ))
}

async fn post_refresh_environment(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
    Json(request): Json<RefreshEnvironmentRequest>,
) -> ProtocolResult<Json<RefreshEnvironmentResponse>> {
    Ok(Json(
        blocking(&service, move |s| {
            s.refresh_environment(&owner, &task_id, request)
        })
        .await?,
    ))
}

async fn get_clone_draft(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
) -> ProtocolResult<Json<CloneDraft>> {
    Ok(Json(
        blocking(&service, move |s| s.clone_draft(&owner, &task_id)).await?,
    ))
}

async fn get_concurrency_limit(
    State(service): State<Service>,
    Extension(_owner): Extension<OwnerRef>,
) -> ProtocolResult<Json<ConcurrencyLimitView>> {
    Ok(Json(
        blocking(&service, move |s| s.concurrency_limit_view()).await?,
    ))
}

async fn put_concurrency_limit(
    State(service): State<Service>,
    Extension(_owner): Extension<OwnerRef>,
    Json(request): Json<SetConcurrencyLimitRequest>,
) -> ProtocolResult<Json<ConcurrencyLimitView>> {
    Ok(Json(
        blocking(&service, move |s| s.change_concurrency_limit(request.limit)).await?,
    ))
}

async fn get_task_egress(
    State(service): State<Service>,
    Extension(_owner): Extension<OwnerRef>,
) -> ProtocolResult<Json<TaskEgressView>> {
    Ok(Json(blocking(&service, |s| s.task_egress_view()).await?))
}

async fn put_task_egress(
    State(service): State<Service>,
    Extension(_owner): Extension<OwnerRef>,
    Json(request): Json<SetTaskEgressRequest>,
) -> ProtocolResult<Json<TaskEgressView>> {
    Ok(Json(
        blocking(&service, move |s| s.set_task_egress(request)).await?,
    ))
}

/// The query of `GET /control/v1/task-egress/attempts`.
#[derive(Debug, serde::Deserialize)]
struct EgressAttemptsQuery {
    /// Only the attempts of this task.
    task: Option<String>,
}

async fn get_task_egress_attempts(
    State(service): State<Service>,
    Query(query): Query<EgressAttemptsQuery>,
) -> ProtocolResult<Json<EgressAttemptsView>> {
    let view = blocking(&service, move |service| {
        service.task_egress_attempts(query.task.as_deref())
    })
    .await?;
    Ok(Json(view))
}

async fn get_usage(
    State(service): State<Service>,
    Extension(_owner): Extension<OwnerRef>,
) -> Json<HarnessUsageResponse> {
    Json(service.harness_usage())
}

/// The execution of every task of the owner, from the task records.
async fn list_executions(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
) -> ProtocolResult<Json<narsor_protocol::api::ExecutionListResponse>> {
    Ok(Json(
        blocking(&service, move |s| s.executions(&owner)).await?,
    ))
}

/// One execution of the owner and the task that runs it.
async fn get_execution(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(execution_id): Path<String>,
) -> ProtocolResult<Json<narsor_protocol::api::ExecutionLookupResponse>> {
    Ok(Json(
        blocking(&service, move |s| s.execution(&owner, &execution_id)).await?,
    ))
}

async fn get_timeline(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
) -> ProtocolResult<Json<TimelineResponse>> {
    Ok(Json(
        blocking(&service, move |s| s.timeline(&owner, &task_id)).await?,
    ))
}

async fn get_execution_events(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
    Query(query): Query<ExecutionEventsQuery>,
) -> ProtocolResult<Json<ExecutionEventsResponse>> {
    Ok(Json(
        service.execution_events(&owner, &task_id, query).await?,
    ))
}

async fn get_conductor(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
    Query(query): Query<ConductorReadQuery>,
) -> ProtocolResult<Json<ConductorReadResponse>> {
    Ok(Json(service.conductor(&owner, &task_id, query).await?))
}

async fn get_execution_details(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
) -> ProtocolResult<Json<ExecutionDetailsResponse>> {
    Ok(Json(service.execution_details(&owner, &task_id).await?))
}

async fn get_execution_state(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
) -> ProtocolResult<Json<ExecutionStateResponse>> {
    Ok(Json(service.execution_state(&owner, &task_id).await?))
}

async fn get_conversation(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
) -> ProtocolResult<Json<ConversationResponse>> {
    Ok(Json(service.conversation(&owner, &task_id).await?))
}

async fn get_conversation_page(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path((task_id, attempt_id)): Path<(String, String)>,
    Query(query): Query<ConversationPageQuery>,
) -> ProtocolResult<Json<ConversationPage>> {
    Ok(Json(
        service
            .conversation_page(&owner, &task_id, &attempt_id, query)
            .await?,
    ))
}

async fn post_input(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
    Json(request): Json<SubmitInputRequest>,
) -> ProtocolResult<(StatusCode, Json<SubmitInputResponse>)> {
    let response = blocking(&service, move |s| s.submit_input(&owner, &task_id, request)).await?;
    Ok((StatusCode::ACCEPTED, Json(response)))
}

async fn post_comment(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
    Json(request): Json<SubmitCommentRequest>,
) -> ProtocolResult<(StatusCode, Json<SubmitCommentResponse>)> {
    let response = blocking(&service, move |s| {
        s.submit_comment(&owner, &task_id, request)
    })
    .await?;
    Ok((StatusCode::ACCEPTED, Json(response)))
}

async fn post_operator_command(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
    Json(request): Json<SubmitOperatorCommandRequest>,
) -> ProtocolResult<(StatusCode, Json<SubmitOperatorCommandResponse>)> {
    let response = blocking(&service, move |s| {
        s.submit_operator_command(&owner, &task_id, request)
    })
    .await?;
    Ok((StatusCode::ACCEPTED, Json(response)))
}

async fn get_events(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
    Query(query): Query<EventsAfterQuery>,
) -> ProtocolResult<Json<Vec<TaskEvent>>> {
    Ok(Json(
        blocking(&service, move |s| s.events(&owner, &task_id, query.after)).await?,
    ))
}

async fn post_enrollment(
    State(service): State<Service>,
    operator: Option<Extension<Operator>>,
    Json(request): Json<CreateEnrollmentRequest>,
) -> ProtocolResult<(StatusCode, Json<EnrollmentResponse>)> {
    require_operator(operator)?;
    let response = blocking(&service, move |s| s.create_enrollment(request)).await?;
    Ok((StatusCode::CREATED, Json(response)))
}

async fn list_controllers(
    State(service): State<Service>,
    operator: Option<Extension<Operator>>,
) -> ProtocolResult<Json<ControllerListResponse>> {
    require_operator(operator)?;
    Ok(Json(blocking(&service, |s| s.controllers()).await?))
}

async fn post_revoke_controller(
    State(service): State<Service>,
    operator: Option<Extension<Operator>>,
    Path(controller_id): Path<String>,
) -> ProtocolResult<Json<ControllerView>> {
    require_operator(operator)?;
    Ok(Json(
        blocking(&service, move |s| s.revoke_controller(&controller_id)).await?,
    ))
}

// ---------------------------------------------------------------------------
// The durable event stream (KTD4)
// ---------------------------------------------------------------------------

/// What the stream unfolds over.
struct StreamState {
    service: Service,
    owner: OwnerRef,
    only: Option<TaskId>,
    cursor: StreamCursor,
    changes: broadcast::Receiver<TaskId>,
    queue: VecDeque<ControlEventEnvelope>,
}

/// `GET /control/v1/events/stream?cursor=…&task_id=…` — replay, then live.
///
/// The change subscription is taken *before* the replay is read, so a
/// mutation committed during the replay is either in it or announced after
/// it; either way the listener re-reads the durable log from its own cursor
/// and therefore delivers each event exactly once, in each task's order. A
/// listener that lagged behind the notifications rescans every active task.
/// Without `task_id` the replay and that rescan cover the active tasks only;
/// a task that archives while the stream is open is announced by its id and
/// read from the archive. The cursor comes from `cursor`, else from the
/// standard `Last-Event-ID` header an SSE client sends on reconnect.
async fn get_stream(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Query(query): Query<StreamQuery>,
    headers: HeaderMap,
) -> ProtocolResult<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>> {
    let text = query.cursor.or_else(|| {
        headers
            .get("last-event-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    });
    let mut cursor = match text {
        Some(text) => text
            .parse::<StreamCursor>()
            .map_err(|error| ProtocolError::bad_request("invalid_cursor", error.to_string()))?,
        None => StreamCursor::default(),
    };
    let only = match query.task_id {
        Some(task_id) => {
            let task_id = TaskId::parse(task_id).map_err(|_| ProtocolError::NotFound)?;
            let owned = {
                let (owner, task_id) = (owner.clone(), task_id.clone());
                blocking(&service, move |s| Ok(s.owns(&owner, &task_id))).await?
            };
            if !owned {
                return Err(ProtocolError::NotFound.into());
            }
            Some(task_id)
        }
        None => None,
    };

    let changes = service.subscribe();
    let replay = {
        let (service, owner, only) = (Arc::clone(&service), owner.clone(), only.clone());
        tokio::task::spawn_blocking(move || {
            let events = service.catch_up(&owner, only.as_ref(), &mut cursor)?;
            Ok::<_, ProtocolError>((events, cursor))
        })
        .await
        .map_err(|error| ProtocolError::Internal(error.to_string()))??
    };
    let (replay, cursor) = replay;
    let state = StreamState {
        service,
        owner,
        only,
        cursor,
        changes,
        queue: replay.into(),
    };
    let stream = stream::unfold(state, next_stream_event);
    Ok(Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(SSE_KEEP_ALIVE_INTERVAL)
            .text("keep-alive"),
    ))
}

async fn next_stream_event(
    mut state: StreamState,
) -> Option<(Result<SseEvent, Infallible>, StreamState)> {
    loop {
        if let Some(envelope) = state.queue.pop_front() {
            let frame = SseEvent::default()
                .event("task")
                .id(envelope.cursor.clone())
                .json_data(&envelope);
            match frame {
                Ok(frame) => return Some((Ok(frame), state)),
                Err(error) => {
                    tracing::warn!(error = %error, "control stream: could not encode an event");
                    continue;
                }
            }
        }
        let only = match state.changes.recv().await {
            Ok(task_id) => {
                if state.only.as_ref().is_some_and(|only| *only != task_id) {
                    continue;
                }
                Some(task_id)
            }
            // Missed notifications: rescan everything this stream covers.
            Err(RecvError::Lagged(_)) => state.only.clone(),
            Err(RecvError::Closed) => return None,
        };
        let service = Arc::clone(&state.service);
        let owner = state.owner.clone();
        let mut cursor = state.cursor.clone();
        let caught_up = tokio::task::spawn_blocking(move || {
            let result = service.catch_up(&owner, only.as_ref(), &mut cursor);
            (result, cursor)
        })
        .await;
        let Ok((result, cursor)) = caught_up else {
            return None;
        };
        state.cursor = cursor;
        match result {
            Ok(events) => state.queue.extend(events),
            Err(error) => {
                tracing::warn!(error = %error, "control stream: could not read new events");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Controller handlers
// ---------------------------------------------------------------------------

async fn post_enroll(
    State(service): State<Service>,
    Json(request): Json<EnrollRequest>,
) -> ProtocolResult<(StatusCode, Json<EnrollResponse>)> {
    let response = blocking(&service, move |s| s.enroll(request)).await?;
    Ok((StatusCode::CREATED, Json(response)))
}

async fn post_rotate_key(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Json(request): Json<RotateKeyRequest>,
) -> ProtocolResult<Json<RotateKeyResponse>> {
    Ok(Json(
        blocking(&service, move |s| {
            s.rotate_controller_key(&identity, request)
        })
        .await?,
    ))
}

/// A heartbeat, with what the controller reports in its body. Every field
/// of the report is optional, so a controller of any version can send it;
/// one older than a field sends `{}`.
async fn post_heartbeat(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Json(request): Json<HeartbeatRequest>,
) -> ProtocolResult<Json<HeartbeatResponse>> {
    if let Some(problem) = request.problem() {
        return Err(ProtocolError::bad_request("invalid_request", problem).into());
    }
    Ok(Json(
        blocking(&service, move |s| s.heartbeat(&identity, request)).await?,
    ))
}

/// `GET /controller/v1/runtime`: the profile, the image and the component
/// starts of the active catalogue, which the controller starts tasks from.
async fn get_active_runtime(
    State(service): State<Service>,
    Query(query): Query<ActiveRuntimeQuery>,
) -> ProtocolResult<Json<ActiveRuntime>> {
    Ok(Json(
        blocking(&service, move |s| s.active_runtime(&query)).await?,
    ))
}

/// `GET /controller/v1/task-egress`: the effective task egress allowlist,
/// which the controller writes where the filters of task Pods read it.
async fn get_controller_task_egress(
    State(service): State<Service>,
) -> ProtocolResult<Json<ControllerTaskEgress>> {
    let allowlist = blocking(&service, |s| s.task_egress_allowlist()).await?;
    Ok(Json(ControllerTaskEgress {
        entries: allowlist.entries.into_iter().map(Into::into).collect(),
        revision: allowlist.revision,
    }))
}

/// `GET /controller/v1/component-files/{sha256}`: the bytes of one component
/// file or `start` script; the caller checks them against its manifest.
async fn get_component_file(
    State(service): State<Service>,
    Path(sha256): Path<String>,
) -> ProtocolResult<Response> {
    let content = blocking(&service, move |s| s.component_file(&sha256)).await?;
    let binary = [(header::CONTENT_TYPE, "application/octet-stream")];
    Ok((binary, Bytes::from_owner(content)).into_response())
}

async fn post_acquire_lease(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Json(request): Json<AcquireLeaseRequest>,
) -> ProtocolResult<Json<LeaseView>> {
    Ok(Json(
        blocking(&service, move |s| s.acquire_lease(&identity, request)).await?,
    ))
}

async fn post_renew_lease(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Json(request): Json<LeaseEpochRequest>,
) -> ProtocolResult<Json<LeaseView>> {
    Ok(Json(
        blocking(&service, move |s| s.renew_lease(&identity, request)).await?,
    ))
}

async fn post_release_lease(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Json(request): Json<LeaseEpochRequest>,
) -> ProtocolResult<Json<LeaseView>> {
    Ok(Json(
        blocking(&service, move |s| s.release_lease(&identity, request)).await?,
    ))
}

async fn get_commands(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Query(query): Query<CommandsQuery>,
) -> ProtocolResult<Json<CommandsResponse>> {
    Ok(Json(service.wait_for_commands(&identity, query).await?))
}

async fn post_acks(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Json(request): Json<AckRequest>,
) -> ProtocolResult<Json<AckResponse>> {
    Ok(Json(
        blocking(&service, move |s| s.acknowledge(&identity, request)).await?,
    ))
}

async fn post_report(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Json(request): Json<ReportRequest>,
) -> ProtocolResult<Json<ReportResponse>> {
    Ok(Json(
        blocking(&service, move |s| s.report(&identity, request)).await?,
    ))
}

async fn post_runner_credential(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Path(task_id): Path<String>,
    Json(request): Json<RunnerCredentialRequest>,
) -> ProtocolResult<(StatusCode, Json<RunnerCredentialResponse>)> {
    let response = blocking(&service, move |s| {
        s.issue_runner_credential(&identity, &task_id, request)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(response)))
}

async fn post_reader_credential(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Path(task_id): Path<String>,
    Json(request): Json<RunnerCredentialRequest>,
) -> ProtocolResult<(StatusCode, Json<RunnerCredentialResponse>)> {
    let response = blocking(&service, move |s| {
        s.issue_reader_credential(&identity, &task_id, request)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(response)))
}

async fn post_observer_worker_credential(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Json(request): Json<ObserverWorkerCredentialRequest>,
) -> ProtocolResult<(StatusCode, Json<ObserverWorkerCredentialResponse>)> {
    let response = blocking(&service, move |s| {
        s.issue_controller_observer_worker_credential(&identity, request)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(response)))
}

async fn post_revoke_observer_worker_credential(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Json(request): Json<ObserverWorkerCredentialRequest>,
) -> ProtocolResult<StatusCode> {
    blocking(&service, move |s| {
        s.revoke_controller_observer_worker_credential(&identity, request)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The task's sealed launch spec, to the lease holder, for the task's
/// current generation (R2). Its body is never logged.
async fn get_launch_spec(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Path(task_id): Path<String>,
    Query(query): Query<LaunchSpecQuery>,
) -> ProtocolResult<Json<narsor_engine::domain::TaskLaunchSpec>> {
    Ok(Json(
        blocking(&service, move |s| {
            s.launch_spec(&identity, &task_id, query.generation)
        })
        .await?,
    ))
}

/// Pins the environment the lease holder assembled for a task whose spec
/// leaves it to the controller. Its body is never logged.
async fn put_environment(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Path(task_id): Path<String>,
    Json(report): Json<EnvironmentReport>,
) -> ProtocolResult<Json<EnvironmentReportResponse>> {
    Ok(Json(
        blocking(&service, move |s| {
            s.report_environment(&identity, &task_id, report)
        })
        .await?,
    ))
}

// ---------------------------------------------------------------------------
// Runner handlers
// ---------------------------------------------------------------------------

/// The task's sealed launch spec, to its working runner (R5); a reader is
/// refused. Its body is never logged.
async fn get_runner_launch_spec(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
) -> ProtocolResult<Json<narsor_engine::domain::TaskLaunchSpec>> {
    Ok(Json(
        runner_work(&service, identity, "launch_spec", |s, identity| {
            s.runner_launch_spec(identity)
        })
        .await?,
    ))
}

/// `POST /runner/v1/snapshots`. The body can be as large as
/// [`MAX_SNAPSHOT_BODY`], so the handler reads and decodes it itself, in
/// this order: the content type, the permits of the task, the body, and then
/// the decode on the blocking pool. A decode of up to 8 MiB never holds an
/// async worker, and a task holds at most its permits' worth of bodies.
/// The rejections of a request that cannot be decoded are those of the
/// [`Json`] extractor, which this route used before.
async fn post_snapshot(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    request: Request,
) -> Response {
    if !is_json_content_type(request.headers()) {
        return JsonRejection::from(MissingJsonContentType::default()).into_response();
    }
    let task_id = identity.task_id.clone();
    let outcome = ProtocolService::run_runner_step_with_input(
        &service,
        &task_id,
        "snapshot",
        Bytes::from_request(request, &()),
        move |s, body| match Json::<RunnerSnapshotRequest>::from_bytes(&body) {
            Ok(Json(snapshot)) => s.runner_snapshot(&identity, snapshot).map(Ok),
            Err(rejection) => Ok(Err(rejection)),
        },
    )
    .await;
    match outcome {
        Ok(Ok(Ok(response))) => Json(response).into_response(),
        Ok(Ok(Err(rejection))) => rejection.into_response(),
        Ok(Err(error)) => HttpProtocolError(error).into_response(),
        Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            tracing::warn!(
                task = %task_id,
                kind = "snapshot",
                limit = MAX_SNAPSHOT_BODY,
                "runner protocol: snapshot over the size limit, refused"
            );
            StatusCode::PAYLOAD_TOO_LARGE.into_response()
        }
        Err(rejection) => rejection.into_response(),
    }
}

/// Whether the request says it carries JSON, as [`Json`] decides it: a
/// `application/json` type, or a `+json` suffix.
fn is_json_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok())
        .is_some_and(|mime| {
            mime.type_() == "application"
                && (mime.subtype() == "json" || mime.suffix().is_some_and(|name| name == "json"))
        })
}

async fn post_usage(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    Json(report): Json<HarnessUsageReport>,
) -> ProtocolResult<StatusCode> {
    runner_work(&service, identity, "usage", move |s, identity| {
        s.runner_usage(identity, report)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_poll(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    Query(query): Query<RunnerPollQuery>,
) -> ProtocolResult<Json<RunnerPollResponse>> {
    Ok(Json(
        Arc::clone(&service).runner_poll(&identity, query).await?,
    ))
}

async fn post_renew(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
) -> ProtocolResult<Json<RunnerRenewResponse>> {
    Ok(Json(
        runner_work(&service, identity, "renew", |s, identity| {
            s.runner_renew(identity)
        })
        .await?,
    ))
}

async fn post_input_ack(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    Path(input_id): Path<String>,
    Json(request): Json<InputAckRequest>,
) -> ProtocolResult<Json<InputAckResponse>> {
    Ok(Json(
        runner_work(&service, identity, "input_ack", move |s, identity| {
            s.runner_ack_input(identity, &input_id, request)
        })
        .await?,
    ))
}

async fn post_command_ack(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    Path(command_id): Path<String>,
    Json(request): Json<OperatorCommandAckRequest>,
) -> ProtocolResult<Json<OperatorCommandAckResponse>> {
    Ok(Json(
        runner_work(&service, identity, "command_ack", move |s, identity| {
            s.runner_ack_command(identity, &command_id, request)
        })
        .await?,
    ))
}

async fn post_conversation_page(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    Path(request_id): Path<String>,
    Json(page): Json<ConversationPage>,
) -> ProtocolResult<Json<ConversationPageAccepted>> {
    Ok(Json(
        runner_work(
            &service,
            identity,
            "conversation_page",
            move |s, identity| s.runner_conversation_page(identity, &request_id, page),
        )
        .await?,
    ))
}

async fn post_conductor_read(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    Path(request_id): Path<String>,
    Json(view): Json<narsor_engine::conductor::ConductorView>,
) -> ProtocolResult<Json<ConversationPageAccepted>> {
    Ok(Json(
        runner_work(&service, identity, "conductor_read", move |s, identity| {
            s.runner_conductor_read(identity, &request_id, view)
        })
        .await?,
    ))
}

async fn post_relay_failure(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    Path(request_id): Path<String>,
    Json(failure): Json<RelayFailure>,
) -> ProtocolResult<Json<ConversationPageAccepted>> {
    Ok(Json(
        runner_work(&service, identity, "relay_failure", move |s, identity| {
            s.runner_relay_failure(identity, &request_id, &failure.reason)
        })
        .await?,
    ))
}

async fn post_execution_details(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    Path(request_id): Path<String>,
    Json(details): Json<ExecutionDetails>,
) -> ProtocolResult<Json<ConversationPageAccepted>> {
    Ok(Json(
        runner_work(
            &service,
            identity,
            "execution_details",
            move |s, identity| s.runner_execution_details(identity, &request_id, details),
        )
        .await?,
    ))
}

async fn post_execution_state(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    Path(request_id): Path<String>,
    Json(state): Json<ExecutionState>,
) -> ProtocolResult<Json<ConversationPageAccepted>> {
    Ok(Json(
        runner_work(&service, identity, "execution_state", move |s, identity| {
            s.runner_execution_state(identity, &request_id, state)
        })
        .await?,
    ))
}

async fn post_execution_events(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    Path(request_id): Path<String>,
    Json(page): Json<ExecutionEventsPage>,
) -> ProtocolResult<Json<ConversationPageAccepted>> {
    Ok(Json(
        runner_work(
            &service,
            identity,
            "execution_events",
            move |s, identity| s.runner_execution_events(identity, &request_id, page),
        )
        .await?,
    ))
}

// ---------------------------------------------------------------------------
// Materials (U9)
// ---------------------------------------------------------------------------

/// Refuses an upload body that does not declare itself a material bundle,
/// so nothing else is ever parsed as one.
fn require_bundle(headers: &HeaderMap) -> ProtocolResult<()> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if content_type.split(';').next().map(str::trim) == Some(BUNDLE_CONTENT_TYPE) {
        Ok(())
    } else {
        Err(ProtocolError::bad_request(
            "invalid_content_type",
            format!("a material upload is sent as {BUNDLE_CONTENT_TYPE}"),
        )
        .into())
    }
}

/// A stored blob as an opaque octet stream.
async fn blob_response(path: std::path::PathBuf) -> ProtocolResult<Response> {
    let bytes = tokio::fs::read(&path).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            // Deleted or expired between the lookup and the read.
            ProtocolError::NotFound
        } else {
            ProtocolError::Internal(format!("cannot read '{}': {error}", path.display()))
        }
    })?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response())
}

async fn post_material(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> ProtocolResult<(StatusCode, Json<MaterialUploadResponse>)> {
    require_bundle(&headers)?;
    let response = service
        .upload_material(&owner, &task_id, body.into_data_stream())
        .await?;
    let status = if response.replayed {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(response)))
}

async fn list_materials(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path(task_id): Path<String>,
) -> ProtocolResult<Json<MaterialListResponse>> {
    Ok(Json(
        blocking(&service, move |s| s.list_materials(&owner, &task_id)).await?,
    ))
}

async fn get_material(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path((task_id, material_id)): Path<(String, String)>,
) -> ProtocolResult<Json<MaterialView>> {
    Ok(Json(
        blocking(&service, move |s| {
            s.material(&owner, &task_id, &material_id)
        })
        .await?,
    ))
}

async fn get_material_blob(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path((task_id, material_id, sha256)): Path<(String, String, String)>,
) -> ProtocolResult<Response> {
    let path = blocking(&service, move |s| {
        s.material_blob(&owner, &task_id, &material_id, &sha256)
    })
    .await?;
    blob_response(path).await
}

async fn delete_material(
    State(service): State<Service>,
    Extension(owner): Extension<OwnerRef>,
    Path((task_id, material_id)): Path<(String, String)>,
) -> ProtocolResult<Json<MaterialSummary>> {
    Ok(Json(
        blocking(&service, move |s| {
            s.delete_material(&owner, &task_id, &material_id)
        })
        .await?,
    ))
}

async fn post_runner_material(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    headers: HeaderMap,
    body: Body,
) -> ProtocolResult<(StatusCode, Json<MaterialUploadResponse>)> {
    require_bundle(&headers)?;
    let response = Arc::clone(&service)
        .runner_publish_material(&identity, body.into_data_stream())
        .await?;
    let status = if response.replayed {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(response)))
}

async fn get_runner_material(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    Path(material_id): Path<String>,
) -> ProtocolResult<Json<MaterialView>> {
    Ok(Json(
        runner_work(&service, identity, "material_read", move |s, identity| {
            s.runner_material(identity, &material_id)
        })
        .await?,
    ))
}

async fn get_runner_material_blob(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    Path((material_id, sha256)): Path<(String, String)>,
) -> ProtocolResult<Response> {
    let path = runner_work(&service, identity, "material_blob", move |s, identity| {
        s.runner_material_blob(identity, &material_id, &sha256)
    })
    .await?;
    blob_response(path).await
}

async fn post_runner_material_ack(
    State(service): State<Service>,
    Extension(identity): Extension<RunnerIdentity>,
    Path(material_id): Path<String>,
    Json(request): Json<MaterialAckRequest>,
) -> ProtocolResult<Json<MaterialAckResponse>> {
    Ok(Json(
        runner_work(&service, identity, "material_ack", move |s, identity| {
            s.runner_ack_material(identity, &material_id, request)
        })
        .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::ServiceExt;

    fn report_json() -> serde_json::Value {
        let resets_at = chrono::Utc::now() + chrono::Duration::hours(4);
        serde_json::to_value(HarnessUsageReport {
            harness: "claude-code".to_string(),
            observed_at: chrono::Utc::now(),
            limits: vec![UsageLimit {
                window: "5h".to_string(),
                utilization: 0.2,
                resets_at,
                status: None,
            }],
        })
        .unwrap()
    }

    /// The usage route's body limit in front of a handler that reads the
    /// report as `post_usage` does.
    async fn post_to_the_usage_limit(body: &serde_json::Value) -> StatusCode {
        let router = Router::new().route(
            "/",
            post(|Json(_): Json<HarnessUsageReport>| async { StatusCode::NO_CONTENT })
                .layer(usage_body_limit()),
        );
        let request = Request::post("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(body).unwrap()))
            .unwrap();
        router.oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn a_usage_report_over_sixteen_kib_is_refused_before_it_is_read() {
        let mut oversized = report_json();
        oversized["padding"] = serde_json::Value::String("x".repeat(16 * 1024));

        assert_eq!(
            post_to_the_usage_limit(&oversized).await,
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[tokio::test]
    async fn an_execution_state_over_the_limit_is_refused_with_413() {
        let router = Router::new().route(
            "/",
            post(|_: axum::body::Bytes| async { StatusCode::NO_CONTENT }).layer(
                DefaultBodyLimit::max(narsor_protocol::controller::MAX_EXECUTION_STATE_BODY),
            ),
        );
        let post_of = |len: usize| {
            Request::post("/")
                .body(Body::from(vec![b'x'; len]))
                .unwrap()
        };
        let limit = narsor_protocol::controller::MAX_EXECUTION_STATE_BODY;
        assert_eq!(
            router
                .clone()
                .oneshot(post_of(limit + 1))
                .await
                .unwrap()
                .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(
            router.oneshot(post_of(limit)).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
    }
    #[tokio::test]
    async fn a_usage_report_of_a_normal_size_passes_the_limit() {
        assert_eq!(
            post_to_the_usage_limit(&report_json()).await,
            StatusCode::NO_CONTENT
        );
    }

    #[test]
    fn an_owner_request_of_400_ms_or_more_is_slow_and_its_time_is_split() {
        let io = IoStats {
            files_read: 3,
            bytes_read: 4096,
            read_time: Duration::from_millis(250),
            bytes_written: 512,
            lock_wait: Duration::from_millis(150),
        };

        let slow = slow_owner_request(Duration::from_millis(500), &io);

        assert_eq!(
            slow,
            Some(SlowOwnerRequest {
                total: Duration::from_millis(500),
                reading: Duration::from_millis(250),
                lock_wait: Duration::from_millis(150),
                rest: Duration::from_millis(100),
                files_read: 3,
                bytes_read: 4096,
                bytes_written: 512,
            })
        );
        assert!(slow_owner_request(Duration::from_millis(400), &io).is_some());
        assert_eq!(slow_owner_request(Duration::from_millis(100), &io), None);
    }

    #[tokio::test]
    async fn an_invalid_usage_report_is_a_400_with_its_code() {
        let response = HttpProtocolError(ProtocolError::bad_request(
            "invalid_usage_report",
            "the harness is not known",
        ))
        .into_response();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let error: RequestErrorResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(error.code, "invalid_usage_report");
    }
}
