//! The automations' HTTP routes outside the owner gate, and the owner's
//! read-only queue views.
//!
//! The effect routes of an observer run's script (U3), behind the observer
//! run gate ([`crate::auth_gate::require_observer_run`]):
//!
//! | route | body | answer |
//! | --- | --- | --- |
//! | `POST /observer/v1/runs/{run}/tasks` | [`CreateTaskRequest`] (as the owner's) | `201` created |
//! | `POST /observer/v1/runs/{run}/decide` | [`ObserverDecideRequest`] | `200` delivered |
//!
//! Each answers an [`ObserverEffectResponse`]. `decide` answers the gate of
//! the queue entry the run was started for, and no other (KTD-6), and only
//! from a `check` run. They are merged outside the
//! owner gate, which never accepts a run token; the run gate in turn
//! accepts nothing but the token of a run in progress before its deadline,
//! and only for that run's own path. Refusals of the gate are a bare `401`;
//! a refused effect is a coded `400` or `409` the script can print.
//!
//! The worker routes (U6), behind the observer worker gate
//! ([`crate::auth_gate::require_observer_worker`]). The process-mode worker
//! uses an in-memory server key and claims every (queue, automation) pair; a
//! controller-managed worker uses its persisted per-incarnation credential
//! and claims, reports and waits for only the runs of its automation
//! runtime ([`WorkerScope`]): another run is not found for it.
//!
//! | route | body | answer |
//! | --- | --- | --- |
//! | `POST /observer/v1/worker/claim` | [`ObserverClaimRequest`], none from an older worker | `200` [`ObserverClaimResponse`], held up to 25 s while no run is due |
//! | `POST /observer/v1/worker/runs/{run}/result` | [`ObserverRunReport`] | `200` [`ObserverRunResultResponse`], `404` no such run or not the worker's, `409` ended |
//! | `GET /observer/v1/worker/runs/{run}/ended` | none | `200` [`ObserverRunEndedResponse`], held up to 25 s while the run is in progress; `404` no such run or not the worker's |
//!
//! The owner's read-only queue views (R21), behind the owner gate
//! ([`observer_owner_routes`]). Queues and automations are catalogue files:
//! no route creates, changes or deletes them, and the routes of the stored
//! observers of older versions (`/control/v1/observers…`) are gone (a bare
//! `404`, R22):
//!
//! | route | body | answer |
//! | --- | --- | --- |
//! | `GET /control/v1/observer-queues` | none | [`ObserverQueueListResponse`] |
//! | `GET /control/v1/observer-queues/{queue}` | none | [`ObserverQueueView`] |
//!
//! A queue view shows the caller's entries only.
//!
//! They need the owner gate's [`OwnerRef`] and [`Operator`]: anyone else
//! gets a bare `403`.
//!
//! Each credential opens its own routes only: a run token is refused on the
//! worker routes, the worker key on the effect routes and the owner's.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::de::DeserializeOwned;

use super::http::{blocking, HttpProtocolError, ProtocolResult};
use crate::auth_gate::{
    bearer_of, require_observer_run, require_observer_worker, Operator, Principal,
};
use narsor_engine::controller_protocol::error::ProtocolError;
use narsor_engine::controller_protocol::service::{
    ProtocolService, WorkerScope, MAX_EFFECT_DATA_BYTES, MAX_STORED_LOG_BYTES,
};
use narsor_engine::controller_protocol::wire::{
    CreateTaskRequest, ObserverClaimRequest, ObserverClaimResponse, ObserverDecideRequest,
    ObserverEffectResponse, ObserverQueueListResponse, ObserverQueueView, ObserverRunEndedResponse,
    ObserverRunReport, ObserverRunResultResponse,
};
use narsor_engine::observers::{RunId, MAX_SCRIPT_OUTPUT_BYTES};
use narsor_engine::orchestration::OwnerRef;

type Service = Arc<ProtocolService>;

/// Largest effect request body: the data's own limit plus room for the key
/// and the type. Anything larger is refused before it is read.
const MAX_EFFECT_BODY: usize = MAX_EFFECT_DATA_BYTES + 16 * 1024;

/// Largest claim body: the names of missing secrets and one line of text.
const MAX_CLAIM_BODY: usize = 64 * 1024;

/// Largest result body a worker may send: the contract's stdout, the
/// stored stderr, each of which JSON escaping may double, and room for the
/// outcome.
const MAX_RESULT_BODY: usize = 2 * (MAX_SCRIPT_OUTPUT_BYTES + MAX_STORED_LOG_BYTES) + 16 * 1024;

/// The routes outside the owner gate: the effect routes behind the observer
/// run gate, the worker routes behind the observer worker gate.
pub fn observer_routes<S>(service: Service) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    effect_routes(Arc::clone(&service)).merge(worker_routes(service))
}

/// The worker routes, behind the observer worker gate.
fn worker_routes<S>(service: Service) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/observer/v1/worker/claim", post(post_claim))
        .route("/observer/v1/worker/runs/{run}/result", post(post_result))
        .route("/observer/v1/worker/runs/{run}/ended", get(get_ended))
        .layer(DefaultBodyLimit::max(MAX_RESULT_BODY))
        // Only the matched routes: a path no route serves (a removed
        // observer management route, say) stays a plain `404`.
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&service),
            require_observer_worker,
        ))
        .with_state(service)
}

/// The owner's read-only queue routes; they expect the owner gate's
/// [`OwnerRef`] and [`Operator`] in the request extensions.
pub fn observer_owner_routes<S>(service: Service) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/control/v1/observer-queues", get(list_queues))
        .route("/control/v1/observer-queues/{queue}", get(get_queue))
        .with_state(service)
}

/// The effect routes, behind the observer run gate.
fn effect_routes<S>(service: Service) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/observer/v1/runs/{run}/tasks", post(post_task))
        .route("/observer/v1/runs/{run}/decide", post(post_decide))
        .layer(DefaultBodyLimit::max(MAX_EFFECT_BODY))
        // Only the matched routes: a path no route serves (a removed
        // observer management route, say) stays a plain `404`.
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&service),
            require_observer_run,
        ))
        .with_state(service)
}

/// The run the gate authenticated, if it is the run the path names: a token
/// of one run never acts for another (a bare `401` otherwise).
fn token_run(principal: &Principal, run: &str) -> ProtocolResult<RunId> {
    match principal {
        Principal::ObserverRun { run_id } if run_id.to_string() == run => Ok(run_id.clone()),
        _ => Err(HttpProtocolError(ProtocolError::Unauthorized)),
    }
}

/// Parses a request body, refusing a malformed one, one with a field the
/// caller may not set, or one over `max_bytes`, with a coded `400` naming
/// what is wrong.
///
/// The route's [`DefaultBodyLimit`] already answers a larger body with a
/// bare `413` before it is read; this check keeps the bound next to the
/// deserialization, so it holds even if the layer is moved or removed.
fn parse_json<T: DeserializeOwned>(
    body: &Bytes,
    max_bytes: usize,
    what: &str,
) -> ProtocolResult<T> {
    if body.len() > max_bytes {
        return Err(HttpProtocolError(ProtocolError::bad_request(
            "request_too_large",
            format!("{what} is larger than {max_bytes} bytes"),
        )));
    }
    serde_json::from_slice(body).map_err(|error| {
        HttpProtocolError(ProtocolError::bad_request(
            "invalid_request",
            format!("invalid {what}: {error}"),
        ))
    })
}

async fn post_task(
    State(service): State<Service>,
    Extension(principal): Extension<Principal>,
    Path(run): Path<String>,
    body: Bytes,
) -> ProtocolResult<(StatusCode, Json<ObserverEffectResponse>)> {
    let run_id = token_run(&principal, &run)?;
    let request: CreateTaskRequest = parse_json(&body, MAX_EFFECT_BODY, "task create request")?;
    let response = blocking(&service, move |s| s.observer_create_task(&run_id, request)).await?;
    Ok((StatusCode::CREATED, Json(response)))
}

async fn post_decide(
    State(service): State<Service>,
    Extension(principal): Extension<Principal>,
    Path(run): Path<String>,
    body: Bytes,
) -> ProtocolResult<Json<ObserverEffectResponse>> {
    let run_id = token_run(&principal, &run)?;
    let request: ObserverDecideRequest = parse_json(&body, MAX_EFFECT_BODY, "answer")?;
    let response = blocking(&service, move |s| s.observer_decide(&run_id, request)).await?;
    Ok(Json(response))
}

/// The scope of the worker gate's principal (a bare `401` for any other,
/// which the gate never lets through anyway).
fn require_worker(principal: &Principal) -> ProtocolResult<WorkerScope> {
    match principal {
        Principal::ObserverWorker { scope } => Ok(scope.clone()),
        _ => Err(HttpProtocolError(ProtocolError::Unauthorized)),
    }
}

async fn post_claim(
    State(service): State<Service>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: Bytes,
) -> ProtocolResult<Json<ObserverClaimResponse>> {
    require_worker(&principal)?;
    let request: Option<ObserverClaimRequest> = if body.is_empty() {
        None
    } else {
        parse_json(&body, MAX_CLAIM_BODY, "claim")?
    };
    let bearer = bearer_of(&headers).unwrap_or_default().to_string();
    // A long-poll: answers as soon as a run is due, or "nothing" at the
    // service's limit or the server's shutdown.
    let claimed = Arc::clone(&service)
        .claim_observer_run_waiting(bearer, request)
        .await?;
    Ok(Json(ObserverClaimResponse {
        run: claimed.map(|claimed| claimed.into_wire()),
    }))
}

/// A long-poll: answers as soon as the run ended without its result, or
/// "not ended" at the service's limit or the server's shutdown.
async fn get_ended(
    State(service): State<Service>,
    Extension(principal): Extension<Principal>,
    Path(run): Path<String>,
) -> ProtocolResult<Json<ObserverRunEndedResponse>> {
    let scope = require_worker(&principal)?;
    let run_id = RunId::parse(&run).map_err(|_| HttpProtocolError(ProtocolError::NotFound))?;
    let ended = Arc::clone(&service)
        .observer_run_ended_waiting(scope, run_id)
        .await?;
    Ok(Json(ObserverRunEndedResponse { ended }))
}

async fn post_result(
    State(service): State<Service>,
    Extension(principal): Extension<Principal>,
    Path(run): Path<String>,
    body: Bytes,
) -> ProtocolResult<Json<ObserverRunResultResponse>> {
    let scope = require_worker(&principal)?;
    let run_id = RunId::parse(&run).map_err(|_| HttpProtocolError(ProtocolError::NotFound))?;
    let report: ObserverRunReport = parse_json(&body, MAX_RESULT_BODY, "run result")?;
    let finished_run = run_id.to_string();
    let run = blocking(&service, move |s| {
        s.finish_observer_run_as(&scope, &run_id, report)
    })
    .await?;
    let status = serde_json::to_value(run.status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default();
    Ok(Json(ObserverRunResultResponse {
        run_id: finished_run,
        status,
        error: run.error,
    }))
}

/// The owner and operator an owner route needs (a bare `403` without
/// them).
fn require_owner_operator(
    owner: Option<Extension<OwnerRef>>,
    operator: Option<Extension<Operator>>,
) -> ProtocolResult<OwnerRef> {
    match (owner, operator) {
        (Some(Extension(owner)), Some(_)) => Ok(owner),
        _ => Err(HttpProtocolError(ProtocolError::Forbidden)),
    }
}

// ---------------------------------------------------------------------------
// The owner's queue views
// ---------------------------------------------------------------------------

async fn list_queues(
    State(service): State<Service>,
    owner: Option<Extension<OwnerRef>>,
    operator: Option<Extension<Operator>>,
) -> ProtocolResult<Json<ObserverQueueListResponse>> {
    let owner = require_owner_operator(owner, operator)?;
    Ok(Json(
        blocking(&service, move |s| s.observer_queues_of(&owner)).await?,
    ))
}

async fn get_queue(
    State(service): State<Service>,
    owner: Option<Extension<OwnerRef>>,
    operator: Option<Extension<Operator>>,
    Path(queue): Path<String>,
) -> ProtocolResult<Json<ObserverQueueView>> {
    let owner = require_owner_operator(owner, operator)?;
    Ok(Json(
        blocking(&service, move |s| s.observer_queue(&owner, &queue)).await?,
    ))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::{Duration as StdDuration, Instant};

    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::header;
    use axum::response::Response;
    use chrono::{DateTime, Duration, TimeZone, Utc};
    use narsor_engine::auth::{ControllerCredential, ControllerKey};
    use narsor_engine::controller_protocol::{
        ClaimedObserverRun, ControllerIdentity, HeartbeatRequest, ImageCapability, ImageUser,
        ObserverWorkerCredentialRequest, ProtocolConfig, RunOutcome, RunReport,
    };
    use narsor_engine::observers::AutomationKey;
    use narsor_engine::orchestration::{Clock, ControlPlane, OwnerRef};
    use narsor_engine::persistence::ServerStatePaths;
    use narsor_protocol::controller::{AutomationWorkerReport, RuntimeKey, RuntimeKind};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use super::*;
    use crate::auth_gate::{require_owner, OwnerAuth};
    use crate::controller_protocol::http::{controller_routes, owner_routes};
    use crate::controller_protocol::test_support::NoLaunches;

    const OWNER_TOKEN: &str = "owner-token";

    #[derive(Debug)]
    struct ManualClock(Mutex<DateTime<Utc>>);

    impl Clock for ManualClock {
        fn now(&self) -> DateTime<Utc> {
            *self.0.lock().unwrap()
        }
    }

    /// The daemon's arrangement of the two gates: owner routes behind the
    /// owner gate, the effect routes merged outside it.
    struct Fixture {
        root: PathBuf,
        clock: Arc<ManualClock>,
        service: Service,
        launches: NoLaunches,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl Fixture {
        /// A claim that finds no run answers at once.
        fn new() -> Self {
            Self::holding_claims(StdDuration::ZERO)
        }

        /// A claim that finds no run waits up to `claim_wait`.
        fn holding_claims(claim_wait: StdDuration) -> Self {
            let root =
                std::env::temp_dir().join(format!("narsor-observer-http-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            let clock = Arc::new(ManualClock(Mutex::new(
                Utc.with_ymd_and_hms(2026, 11, 13, 12, 0, 0).unwrap(),
            )));
            let launches = NoLaunches::over(root.join("catalog"));
            let service = Self::service(&root, &clock, &launches, claim_wait);
            Self {
                root,
                clock,
                service,
                launches,
            }
        }

        fn service(
            root: &std::path::Path,
            clock: &Arc<ManualClock>,
            launches: &NoLaunches,
            claim_wait: StdDuration,
        ) -> Service {
            Arc::new(ProtocolService::with_config(
                ControlPlane::with_clock(ServerStatePaths::new(root.join("state")), clock.clone()),
                Arc::new(launches.clone()),
                ProtocolConfig {
                    observer_claim_wait: claim_wait,
                    ..ProtocolConfig::default()
                },
            ))
        }

        /// The same state and catalogue in a new process.
        fn restarted(&self) -> Self {
            Self {
                root: self.root.join("unused"),
                clock: Arc::clone(&self.clock),
                service: Self::service(&self.root, &self.clock, &self.launches, StdDuration::ZERO),
                launches: self.launches.clone(),
            }
        }

        /// What a controller says its worker was created from when it follows
        /// the active version.
        fn active_definition(&self) -> Option<String> {
            let catalogue = self.service.catalogue();
            let definition = catalogue
                .automation_worker_definition(&RuntimeKind::Automation.into())
                .unwrap();
            definition.map(str::to_string)
        }

        fn write(&self, relative: &str, text: &str) {
            let path = self.root.join("catalog").join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        /// The `always` queue `jira-intake` of the automation `jira-new`:
        /// due once the pass runs.
        fn jira_queue(&self) {
            self.write(
                "automations/jira-new/automation.yaml",
                "description: new Jira issues\n",
            );
            self.write("automations/jira-new/check.sh", "echo '{\"state\": {}}'\n");
            self.write(
                "queues/jira-intake.yaml",
                "automations: [jira-new]\nmode: always\nschedule: {interval_secs: 300}\n",
            );
        }

        fn router(&self) -> Router {
            owner_routes(Arc::clone(&self.service))
                .layer(middleware::from_fn_with_state(
                    OwnerAuth::Trusted {
                        token: OWNER_TOKEN.to_string(),
                    },
                    require_owner,
                ))
                .merge(observer_routes(Arc::clone(&self.service)))
        }

        /// The run the pass made due, claimed now.
        fn claim_observer_run_now(&self) -> ClaimedObserverRun {
            self.service.claim_observer_run().unwrap().unwrap()
        }

        /// The claimed run of the `jira-intake` queue.
        fn effect_run(&self) -> ClaimedObserverRun {
            self.jira_queue();
            self.service.observer_pass();
            self.service.claim_observer_run().unwrap().unwrap()
        }

        async fn send(&self, method: &str, uri: &str, token: &str, body: Value) -> Response {
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap();
            self.router().oneshot(request).await.unwrap()
        }
    }

    async fn json_body(response: Response) -> Value {
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    async fn json_body_is_empty(response: Response) -> bool {
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .is_empty()
    }

    fn tasks_uri(run: &ClaimedObserverRun) -> String {
        format!("/observer/v1/runs/{}/tasks", run.run_id)
    }

    /// What `narsor-cli task create triage --input ticket=ABC-1` sends.
    fn effect() -> Value {
        json!({"launch": {"workflow_id": "triage", "workflow_version": 0, "inputs": {"ticket": "ABC-1"}}})
    }

    /// The worker key, as the server makes it when it starts the worker.
    fn worker_key(fx: &Fixture) -> String {
        let key = fx.service.issue_observer_worker_key();
        key.expect("the server runs the worker")
            .expose()
            .to_string()
    }

    fn controller_worker_key(fx: &Fixture) -> (ControllerIdentity, String) {
        let enrollment = fx.service.create_enrollment(Default::default()).unwrap();
        let enrolled = fx
            .service
            .enroll(narsor_engine::auth::pop::signed_enrollment_request(
                &enrollment.enrollment_code,
                &ControllerKey::generate(),
            ))
            .unwrap();
        let identity = ControllerIdentity {
            controller_id: enrolled.controller_id,
        };
        report_worker(fx, &identity);
        let credential = fx
            .service
            .issue_controller_observer_worker_credential(
                &identity,
                ObserverWorkerCredentialRequest {
                    incarnation: "http-worker-1".into(),
                    definition: fx.active_definition(),
                    set: None,
                },
            )
            .unwrap();
        (identity, credential.credential)
    }

    /// The heartbeat of a controller that runs the automation worker, with
    /// an approved image of the automations for it.
    fn report_worker(fx: &Fixture, controller: &ControllerIdentity) {
        let digest = format!("sha256:{}", "a".repeat(64));
        let record = json!({
            "version": 1,
            "image": {"kind": "registry", "reference": format!("registry.test/task@{digest}")},
            "user": "1000:1000",
            "base": {"reference": "debian:trixie-slim"},
            "definition_hash": "ab".repeat(32),
        });
        fx.launches.set_image(
            RuntimeKind::Automation,
            serde_json::from_value(record).unwrap(),
        );
        fx.service
            .heartbeat(
                controller,
                HeartbeatRequest {
                    image_capability: Some(ImageCapability::Registry {
                        user: ImageUser {
                            uid: 1000,
                            gid: 1000,
                        },
                    }),
                    automation_worker: Some(AutomationWorkerReport::default()),
                    ..HeartbeatRequest::default()
                },
            )
            .unwrap();
    }

    fn enrolled_controller(fx: &Fixture) -> ControllerCredential {
        let enrollment = fx.service.create_enrollment(Default::default()).unwrap();
        let key = ControllerKey::generate();
        let enrolled = fx
            .service
            .enroll(narsor_engine::auth::pop::signed_enrollment_request(
                &enrollment.enrollment_code,
                &key,
            ))
            .unwrap();
        report_worker(
            fx,
            &ControllerIdentity {
                controller_id: enrolled.controller_id.clone(),
            },
        );
        ControllerCredential::new(enrolled.controller_id, key)
    }

    async fn controller_post(
        fx: &Fixture,
        credential: &ControllerCredential,
        uri: &str,
        body: Value,
    ) -> Response {
        let bytes = serde_json::to_vec(&body).unwrap();
        let authorization = credential.authorization("POST", uri, &bytes);
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::AUTHORIZATION, authorization)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(bytes))
            .unwrap();
        controller_routes(Arc::clone(&fx.service))
            .oneshot(request)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_gate_refuses_no_token_a_wrong_one_and_another_runs_path() {
        let fx = Fixture::new();
        let run = fx.effect_run();
        let uri = tasks_uri(&run);

        let request = Request::post(&uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(effect().to_string()))
            .unwrap();
        let no_token = fx.router().oneshot(request).await.unwrap();
        assert_eq!(no_token.status(), StatusCode::UNAUTHORIZED);

        let forged = format!("{}x", run.token.expose());
        let wrong = fx.send("POST", &uri, &forged, effect()).await;
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
        let owner = fx.send("POST", &uri, OWNER_TOKEN, effect()).await;
        assert_eq!(owner.status(), StatusCode::UNAUTHORIZED);

        let other_run = format!(
            "/observer/v1/runs/{}~{}~{}/tasks",
            run.run_id.key.queue,
            run.run_id.key.automation,
            run.run_id.sequence + 1
        );
        let elsewhere = fx
            .send("POST", &other_run, run.token.expose(), effect())
            .await;
        assert_eq!(elsewhere.status(), StatusCode::UNAUTHORIZED);
        assert!(json_body_is_empty(elsewhere).await);
    }

    #[tokio::test]
    async fn the_decide_route_is_the_runs_and_refuses_a_run_with_no_entry() {
        let fx = Fixture::new();
        let run = fx.effect_run();
        let uri = format!("/observer/v1/runs/{}/decide", run.run_id);
        let answer = json!({
            "task_id": "task-1",
            "episode": "input-1",
            "choice": "check_feedback",
            "reason": "label removed",
        });

        let owner = fx.send("POST", &uri, OWNER_TOKEN, answer.clone()).await;
        assert_eq!(owner.status(), StatusCode::UNAUTHORIZED);
        let no_entry = fx
            .send("POST", &uri, run.token.expose(), answer.clone())
            .await;
        assert_eq!(no_entry.status(), StatusCode::BAD_REQUEST);
        assert_eq!(json_body(no_entry).await["code"], "no_queue_entry");
        let mut artifacts = answer;
        artifacts["artifacts"] = json!({"report": "out.md"});
        let refused = fx.send("POST", &uri, run.token.expose(), artifacts).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert_eq!(json_body(refused).await["code"], "invalid_request");
    }

    #[tokio::test]
    async fn a_token_stops_working_at_the_result_and_at_the_deadline() {
        let fx = Fixture::new();
        let run = fx.effect_run();
        fx.service
            .finish_observer_run(
                &run.run_id,
                RunReport {
                    outcome: RunOutcome::Exited { exit_code: 0 },
                    stdout: "{\"state\": {}}".to_string(),
                    stderr: String::new(),
                },
            )
            .unwrap();
        let ended = fx
            .send("POST", &tasks_uri(&run), run.token.expose(), effect())
            .await;
        assert_eq!(ended.status(), StatusCode::UNAUTHORIZED);

        // The next run, left past its deadline without a result.
        *fx.clock.0.lock().unwrap() += Duration::seconds(300);
        fx.service.observer_pass();
        let next = fx.service.claim_observer_run().unwrap().unwrap();
        *fx.clock.0.lock().unwrap() +=
            Duration::seconds(i64::try_from(next.timeout_secs).unwrap() + 3600);
        let late = fx
            .send("POST", &tasks_uri(&next), next.token.expose(), effect())
            .await;
        assert_eq!(late.status(), StatusCode::UNAUTHORIZED);
        assert!(fx.service.control_plane().list_tasks().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_create_request_with_an_unknown_field_is_a_coded_400() {
        let fx = Fixture::new();
        let run = fx.effect_run();

        for field in ["data", "mapping"] {
            let mut body = effect();
            body["launch"][field] = json!("other");
            let refused = fx
                .send("POST", &tasks_uri(&run), run.token.expose(), body)
                .await;
            assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{field}");
            let error = json_body(refused).await;
            assert_eq!(error["code"], "invalid_request");
            assert!(
                error["message"].as_str().unwrap().contains(field),
                "{error}"
            );
        }
        assert!(fx.service.control_plane().list_tasks().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_oversized_effect_body_is_refused_before_it_is_read() {
        let fx = Fixture::new();
        let run = fx.effect_run();
        let body = json!({"data": {"key": "x".repeat(MAX_EFFECT_BODY)}});

        let refused = fx
            .send("POST", &tasks_uri(&run), run.token.expose(), body)
            .await;

        assert_eq!(refused.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn a_worker_claims_a_catalogue_run_and_reports_its_result() {
        let fx = Fixture::new();
        let credential = worker_key(&fx);
        fx.jira_queue();
        fx.service.observer_pass();

        let claim = fx
            .send(
                "POST",
                "/observer/v1/worker/claim",
                &credential,
                Value::Null,
            )
            .await;

        assert_eq!(claim.status(), StatusCode::OK);
        let run = json_body(claim).await["run"].clone();
        let run_id = run["run_id"].as_str().unwrap().to_string();
        assert_eq!(run_id, "jira-intake~jira-new~1");
        assert!(run["token"].as_str().unwrap().starts_with("nso."));
        assert_eq!(run["phase"], "check");
        assert_eq!(run["queue"], "jira-intake");
        assert_eq!(run["automation"], "jira-new");
        assert!(run["script_digest"]
            .as_str()
            .unwrap()
            .starts_with("sha256:"));
        assert_eq!(run["input"]["contract_version"], 3);
        assert_eq!(run["input"]["phase"], "check");
        assert_eq!(run["script"], "echo '{\"state\": {}}'\n");
        let empty = fx
            .send(
                "POST",
                "/observer/v1/worker/claim",
                &credential,
                Value::Null,
            )
            .await;
        assert_eq!(json_body(empty).await["run"], Value::Null);
        let ended_uri = format!("/observer/v1/worker/runs/{run_id}/ended");
        let run_token = run["token"].as_str().unwrap();
        let refused = fx.send("GET", &ended_uri, run_token, Value::Null).await;
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
        let running = fx.send("GET", &ended_uri, &credential, Value::Null).await;
        assert_eq!(json_body(running).await, json!({"ended": false}));

        let result = fx
            .send(
                "POST",
                &format!("/observer/v1/worker/runs/{run_id}/result"),
                &credential,
                json!({"outcome": {"kind": "exited", "exit_code": 0}, "stdout": "{\"state\": {\"cursor\": 5}}"}),
            )
            .await;
        assert_eq!(result.status(), StatusCode::OK);
        let body = json_body(result).await;
        assert_eq!(body["status"], "succeeded");
        assert_eq!(body["run_id"], run_id.as_str());
        let key = AutomationKey::new("jira-intake", "jira-new").unwrap();
        let record = fx.service.observers().load(&key).unwrap().unwrap();
        assert_eq!(record.script_state, Some(json!({"cursor": 5})));

        let again = fx
            .send(
                "POST",
                &format!("/observer/v1/worker/runs/{run_id}/result"),
                &credential,
                json!({"outcome": {"kind": "exited", "exit_code": 0}, "stdout": ""}),
            )
            .await;
        assert_eq!(again.status(), StatusCode::CONFLICT);
        let ended = fx.send("GET", &ended_uri, &credential, Value::Null).await;
        assert_eq!(json_body(ended).await, json!({"ended": true}));
    }

    /// The worker of one automation runtime can neither report the result
    /// of a run of another nor wait for its end: such a run is not found
    /// for it, and it stays in progress for its own worker.
    #[tokio::test]
    async fn a_worker_cannot_report_the_result_of_another_runtimes_run() {
        let fx = Fixture::new();
        let (identity, owner_worker) = controller_worker_key(&fx);
        let team = RuntimeKey::of_set("team", RuntimeKind::Automation);
        let owner_record = fx.service.published_task_image(RuntimeKind::Automation);
        fx.launches
            .set_image(team.clone(), owner_record.unwrap().record);
        let catalogue = fx.service.catalogue();
        let definition = catalogue.automation_worker_definition(&team).unwrap();
        let team_request = ObserverWorkerCredentialRequest {
            incarnation: "http-worker-team".into(),
            definition: definition.map(str::to_string),
            set: Some("team".into()),
        };
        let issued = fx
            .service
            .issue_controller_observer_worker_credential(&identity, team_request);
        let team_worker = issued.unwrap().credential;
        fx.jira_queue();
        fx.service.observer_pass();
        let claimed = fx
            .send(
                "POST",
                "/observer/v1/worker/claim",
                &owner_worker,
                json!({}),
            )
            .await;
        let run_id = json_body(claimed).await["run"]["run_id"]
            .as_str()
            .expect("the owner's worker gets the run")
            .to_string();
        let result_uri = format!("/observer/v1/worker/runs/{run_id}/result");
        let ended_uri = format!("/observer/v1/worker/runs/{run_id}/ended");
        let report =
            json!({"outcome": {"kind": "exited", "exit_code": 0}, "stdout": "{\"state\": {}}"});

        let refused = fx
            .send("POST", &result_uri, &team_worker, report.clone())
            .await;
        let unseen = fx.send("GET", &ended_uri, &team_worker, Value::Null).await;

        assert_eq!(refused.status(), StatusCode::NOT_FOUND);
        assert_eq!(unseen.status(), StatusCode::NOT_FOUND);
        let key = AutomationKey::new("jira-intake", "jira-new").unwrap();
        let record = fx.service.observers().load(&key).unwrap().unwrap();
        assert!(record.active_run.is_some(), "the run stays in progress");
        let accepted = fx.send("POST", &result_uri, &owner_worker, report).await;
        assert_eq!(accepted.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_claim_that_names_a_missing_secret_gets_no_run_until_it_has_it() {
        let fx = Fixture::new();
        let (identity, _) = controller_worker_key(&fx);
        let published = fx.service.published_task_image(RuntimeKind::Automation);
        let mut record = published.unwrap().record;
        record.components = serde_json::from_value(json!([{
            "name": "glab",
            "script_hash": format!("sha256:{}", "c".repeat(64)),
            "secrets": [{"name": "gitlab-token", "env": "GITLAB_TOKEN"}],
        }]))
        .unwrap();
        fx.launches.set_image(RuntimeKind::Automation, record);
        let worker = ObserverWorkerCredentialRequest {
            incarnation: "http-worker-2".into(),
            definition: fx.active_definition(),
            set: None,
        };
        let issued = fx
            .service
            .issue_controller_observer_worker_credential(&identity, worker);
        let credential = issued.unwrap().credential;
        fx.jira_queue();
        fx.service.observer_pass();
        let claim = |body: Value| fx.send("POST", "/observer/v1/worker/claim", &credential, body);

        let held = claim(json!({"missing_secrets": ["gitlab-token"]})).await;

        assert_eq!(held.status(), StatusCode::OK);
        assert_eq!(json_body(held).await["run"], Value::Null);
        let queues = fx
            .send("GET", "/control/v1/observer-queues", OWNER_TOKEN, json!({}))
            .await;
        let problem = json_body(queues).await["queues"][0]["problem"].clone();
        assert!(
            problem.as_str().unwrap().contains("'gitlab-token'"),
            "{problem}"
        );

        let first = json_body(claim(json!({})).await).await;
        fx.service.observer_pass();
        let run = match &first["run"] {
            Value::Null => json_body(claim(json!({})).await).await["run"].clone(),
            run => run.clone(),
        };
        assert_eq!(run["queue"], "jira-intake");
    }

    #[tokio::test]
    async fn a_run_of_a_set_pair_is_one_percent_encoded_path_segment() {
        // KTD13, KTD14: the run id of (`team/intake`, `team/ci-green`)
        // holds `/`, sent as `%2F`.
        let fx = Fixture::new();
        fx.write(
            "sets/team/automations/ci-green/automation.yaml",
            "description: set automation\n",
        );
        fx.write(
            "sets/team/automations/ci-green/check.sh",
            "echo '{\"state\": {}}'\n",
        );
        fx.write(
            "sets/team/queues/intake.yaml",
            "automations: [ci-green]\nmode: always\nschedule: {interval_secs: 300}\n",
        );
        let credential = worker_key(&fx);
        fx.service.observer_pass();
        let run = fx.claim_observer_run_now();
        let encoded = run.run_id.to_string().replace('/', "%2F");
        assert_eq!(encoded, "team%2Fintake~team%2Fci-green~1");

        let task = fx
            .send(
                "POST",
                &format!("/observer/v1/runs/{encoded}/tasks"),
                run.token.expose(),
                effect(),
            )
            .await;
        assert_ne!(task.status(), StatusCode::UNAUTHORIZED);
        assert_ne!(task.status(), StatusCode::NOT_FOUND);
        let result = fx
            .send(
                "POST",
                &format!("/observer/v1/worker/runs/{encoded}/result"),
                &credential,
                json!({"outcome": {"kind": "exited", "exit_code": 0}, "stdout": "{\"state\": {}}"}),
            )
            .await;

        assert_eq!(result.status(), StatusCode::OK);
        let body = json_body(result).await;
        assert_eq!(body["run_id"], "team/intake~team/ci-green~1");
        assert_eq!(body["status"], "succeeded");
    }

    #[tokio::test]
    async fn each_credential_opens_only_its_own_routes() {
        let fx = Fixture::new();
        let credential = worker_key(&fx);
        let run = fx.effect_run();

        for (method, uri) in [
            ("GET", "/control/v1/tasks"),
            ("GET", "/control/v1/observer-queues"),
        ] {
            let refused = fx.send(method, uri, &credential, json!({})).await;
            assert_eq!(refused.status(), StatusCode::UNAUTHORIZED, "{uri}");
            let refused = fx.send(method, uri, run.token.expose(), json!({})).await;
            assert_eq!(refused.status(), StatusCode::UNAUTHORIZED, "{uri}");
        }
        let refused = fx
            .send("POST", &tasks_uri(&run), &credential, effect())
            .await;
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);

        let result_uri = format!("/observer/v1/worker/runs/{}/result", run.run_id);
        for token in [run.token.expose(), OWNER_TOKEN, "nsw.server.forged"] {
            let claim = fx
                .send("POST", "/observer/v1/worker/claim", token, Value::Null)
                .await;
            assert_eq!(claim.status(), StatusCode::UNAUTHORIZED);
            assert!(json_body_is_empty(claim).await);
            let result = fx
                .send(
                    "POST",
                    &result_uri,
                    token,
                    json!({"outcome": {"kind": "timed_out"}}),
                )
                .await;
            assert_eq!(result.status(), StatusCode::UNAUTHORIZED);
        }
    }

    #[tokio::test]
    async fn a_restarted_server_refuses_the_key_of_its_predecessor() {
        let fx = Fixture::new();
        let earlier = worker_key(&fx);
        let current = worker_key(&fx);
        let refused = fx
            .send("POST", "/observer/v1/worker/claim", &earlier, Value::Null)
            .await;
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
        let accepted = fx
            .send("POST", "/observer/v1/worker/claim", &current, Value::Null)
            .await;
        assert_eq!(accepted.status(), StatusCode::OK);

        // The same state root, a new process: the digest lived in memory.
        let restarted = fx.restarted();
        let claim = restarted
            .send("POST", "/observer/v1/worker/claim", &current, Value::Null)
            .await;
        assert_eq!(claim.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn a_controller_worker_credential_survives_restart_but_stays_on_worker_routes() {
        let fx = Fixture::new();
        let (identity, credential) = controller_worker_key(&fx);
        let run = fx.effect_run();

        let accepted = fx
            .send(
                "POST",
                "/observer/v1/worker/claim",
                &credential,
                Value::Null,
            )
            .await;
        assert_eq!(accepted.status(), StatusCode::OK);
        let refused = fx
            .send("POST", &tasks_uri(&run), &credential, effect())
            .await;
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);

        let restarted = fx.restarted();
        let accepted_after_restart = restarted
            .send(
                "POST",
                "/observer/v1/worker/claim",
                &credential,
                Value::Null,
            )
            .await;
        assert_eq!(accepted_after_restart.status(), StatusCode::OK);

        let replacement = restarted
            .service
            .issue_controller_observer_worker_credential(
                &identity,
                ObserverWorkerCredentialRequest {
                    incarnation: "http-worker-2".into(),
                    definition: None,
                    set: None,
                },
            )
            .unwrap();
        let refused_after_replacement = restarted
            .send(
                "POST",
                "/observer/v1/worker/claim",
                &credential,
                Value::Null,
            )
            .await;
        assert_eq!(refused_after_replacement.status(), StatusCode::UNAUTHORIZED);
        let accepted_replacement = restarted
            .send(
                "POST",
                "/observer/v1/worker/claim",
                &replacement.credential,
                Value::Null,
            )
            .await;
        assert_eq!(accepted_replacement.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn only_an_enrolled_controller_can_issue_and_revoke_a_worker_credential() {
        let fx = Fixture::new();
        let controller = enrolled_controller(&fx);
        let request = json!({"incarnation": "route-worker-1"});
        let unregistered = ControllerCredential::new("ctl-not-enrolled", ControllerKey::generate());
        let denied = controller_post(
            &fx,
            &unregistered,
            "/controller/v1/observer-worker-credentials",
            request.clone(),
        )
        .await;
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        let issued = controller_post(
            &fx,
            &controller,
            "/controller/v1/observer-worker-credentials",
            request.clone(),
        )
        .await;
        assert_eq!(issued.status(), StatusCode::CREATED);
        let response = json_body(issued).await;
        let credential = response["credential"].as_str().unwrap();
        let controller_token = controller.expose();

        let refused_scope = fx
            .send(
                "POST",
                "/observer/v1/worker/claim",
                &controller_token,
                Value::Null,
            )
            .await;
        assert_eq!(refused_scope.status(), StatusCode::UNAUTHORIZED);
        let claim = fx
            .send("POST", "/observer/v1/worker/claim", credential, Value::Null)
            .await;
        assert_eq!(claim.status(), StatusCode::OK);

        let revoked = controller_post(
            &fx,
            &controller,
            "/controller/v1/observer-worker-credentials/revoke",
            request,
        )
        .await;
        assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
        let claim_after_revoke = fx
            .send("POST", "/observer/v1/worker/claim", credential, Value::Null)
            .await;
        assert_eq!(claim_after_revoke.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn the_worker_key_is_written_nowhere() {
        let fx = Fixture::new();
        fx.jira_queue();
        let key = worker_key(&fx);
        fx.service.observer_pass();
        let claim = fx
            .send("POST", "/observer/v1/worker/claim", &key, Value::Null)
            .await;
        assert_eq!(claim.status(), StatusCode::OK);

        let secret = key.rsplit_once('.').unwrap().1;
        let mut files = vec![fx.root.clone()];
        while let Some(path) = files.pop() {
            if path.is_dir() {
                files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            } else {
                let stored = std::fs::read(&path).unwrap();
                let stored = String::from_utf8_lossy(&stored);
                assert!(!stored.contains(secret), "{}", path.display());
            }
        }
    }

    // -- the long-poll claim (U6) --------------------------------------------

    /// Far above every bound the tests below check: a claim that returns
    /// was woken, not ended by its limit.
    const LONG_CLAIM: StdDuration = StdDuration::from_secs(60);

    /// Well below the worker's former 10 s poll.
    const PROMPT: StdDuration = StdDuration::from_secs(5);

    /// Starts a claim with the worker key; it runs until it answers.
    fn spawn_claim(fx: &Fixture) -> tokio::task::JoinHandle<Value> {
        let router = fx.router();
        let key = worker_key(fx);
        tokio::spawn(async move {
            let request = Request::builder()
                .method("POST")
                .uri("/observer/v1/worker/claim")
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap();
            let response = router.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            json_body(response).await
        })
    }

    /// The claim still waits after a moment: it found no run and holds.
    async fn still_waiting(claim: &mut tokio::task::JoinHandle<Value>) -> bool {
        tokio::time::timeout(StdDuration::from_millis(200), claim)
            .await
            .is_err()
    }

    #[tokio::test]
    async fn a_waiting_claim_returns_the_run_the_pass_makes_due() {
        let fx = Fixture::holding_claims(LONG_CLAIM);
        fx.jira_queue();
        let mut claim = spawn_claim(&fx);
        assert!(still_waiting(&mut claim).await, "no run is due yet");

        fx.service.observer_pass();

        let body = tokio::time::timeout(PROMPT, claim).await.unwrap().unwrap();
        assert_eq!(body["run"]["run_id"], "jira-intake~jira-new~1");
    }

    #[tokio::test]
    async fn a_claim_finding_nothing_answers_nothing_at_its_limit() {
        let limit = StdDuration::from_millis(300);
        let fx = Fixture::holding_claims(limit);
        let key = worker_key(&fx);

        let started = Instant::now();
        let claim = fx
            .send("POST", "/observer/v1/worker/claim", &key, Value::Null)
            .await;

        assert_eq!(claim.status(), StatusCode::OK);
        assert_eq!(json_body(claim).await["run"], Value::Null);
        assert!(started.elapsed() >= limit, "{:?}", started.elapsed());
    }

    #[tokio::test]
    async fn the_server_stopping_releases_a_waiting_claim_and_every_later_one() {
        let fx = Fixture::holding_claims(LONG_CLAIM);
        let mut claim = spawn_claim(&fx);
        assert!(still_waiting(&mut claim).await);

        fx.service.release_observer_claims();

        let body = tokio::time::timeout(PROMPT, claim).await.unwrap().unwrap();
        assert_eq!(body["run"], Value::Null);
        // A run due now is not handed to a worker that is about to stop.
        fx.jira_queue();
        fx.service.observer_pass();
        let later = tokio::time::timeout(PROMPT, spawn_claim(&fx))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(later["run"], Value::Null);
    }

    // -- the owner's queue views --------------------------------------------

    #[tokio::test]
    async fn the_queue_views_are_read_only_and_list_the_bad_files() {
        let fx = Fixture::new();
        fx.jira_queue();
        fx.write(
            "queues/broken.yaml",
            "automations: [missing]\nmode: on_episodes\nschedule: {interval_secs: 300}\n",
        );

        let list = fx
            .send(
                "GET",
                "/control/v1/observer-queues",
                OWNER_TOKEN,
                Value::Null,
            )
            .await;
        assert_eq!(list.status(), StatusCode::OK);
        let list = json_body(list).await;
        assert_eq!(list["queues"][0]["queue"], "broken");
        assert!(list["queues"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("missing"));
        assert_eq!(list["queues"][1]["queue"], "jira-intake");
        assert_eq!(list["queues"][1]["automations"], json!(["jira-new"]));
        assert_eq!(list["problems"][0]["file"], "queues/broken.yaml");

        let shown = fx
            .send(
                "GET",
                "/control/v1/observer-queues/jira-intake",
                OWNER_TOKEN,
                Value::Null,
            )
            .await;
        assert_eq!(shown.status(), StatusCode::OK);
        let shown = json_body(shown).await;
        assert_eq!(shown["automations"][0]["scripts"], json!(["check"]));
        assert!(shown.get("workflow_id").is_none(), "{shown}");

        // R22: the routes that managed stored observers are gone.
        for (method, uri) in [
            ("POST", "/control/v1/observers"),
            ("GET", "/control/v1/observers"),
            ("PATCH", "/control/v1/observers/jira-new"),
            ("POST", "/control/v1/observers/jira-new/approve"),
            ("POST", "/control/v1/observers/jira-new/pause"),
            ("DELETE", "/control/v1/observers/jira-new"),
        ] {
            let gone = fx
                .send(method, uri, OWNER_TOKEN, json!({"name": "jira-new"}))
                .await;
            assert_eq!(gone.status(), StatusCode::NOT_FOUND, "{method} {uri}");
        }
        let unknown = fx
            .send(
                "GET",
                "/control/v1/observer-queues/nothing",
                OWNER_TOKEN,
                Value::Null,
            )
            .await;
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    }

    /// A router whose gate let `owner` through, as the owner (`operator`)
    /// or not: what the network gate hands on for a signed-in user.
    fn router_for(fx: &Fixture, owner: &str, operator: bool) -> Router {
        let owner = OwnerRef::new(owner);
        owner_routes(Arc::clone(&fx.service)).layer(middleware::from_fn(
            move |mut request: Request, next: middleware::Next| {
                let owner = owner.clone();
                async move {
                    request.extensions_mut().insert(owner);
                    if operator {
                        request.extensions_mut().insert(Operator);
                    }
                    next.run(request).await
                }
            },
        ))
    }

    #[tokio::test]
    async fn only_the_owner_reads_the_queues() {
        // R21: a user who is not the installation's owner is refused with
        // a bare 403.
        let fx = Fixture::new();
        fx.jira_queue();
        let stranger = router_for(&fx, "someone-else", false);
        for uri in [
            "/control/v1/observer-queues",
            "/control/v1/observer-queues/jira-intake",
        ] {
            let request = Request::get(uri).body(Body::empty()).unwrap();
            let refused = stranger.clone().oneshot(request).await.unwrap();
            assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{uri}");
            assert!(json_body_is_empty(refused).await);
        }
    }
}
