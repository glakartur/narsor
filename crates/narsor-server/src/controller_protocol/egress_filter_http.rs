//! The one route of a task Pod's egress filter, behind its own gate.
//!
//! | route | body | answer |
//! | --- | --- | --- |
//! | `POST /egress-filter/v1/attempts` | `EgressAttemptReport` | `204` filed; `400 invalid_egress_attempt_report` |
//!
//! The gate [`require_egress_reporter`] accepts only the filter credential
//! (`nsf.{task}.{secret}`) that the server issued with the current runner
//! or reader credential of a task Pod, and answers every refusal with a
//! bare `401`. No other route accepts that credential, and this route
//! accepts no other credential. The server files the attempts under the
//! task of the credential: a report cannot name another task.
//!
//! A report that breaks the rules is refused whole with a reason that never
//! repeats its text, also when it is no JSON report at all: the body comes
//! from the task Pod. The filter drops a batch answered `400` and keeps one
//! answered otherwise. Allowed connections have no route.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Router};

use super::http::{blocking, HttpProtocolError, ProtocolResult};
use crate::auth_gate::bearer_of;
use narsor_engine::controller_protocol::credentials::EgressReporterIdentity;
use narsor_engine::controller_protocol::error::ProtocolError;
use narsor_engine::controller_protocol::service::ProtocolService;
use narsor_engine::domain::task_egress::EgressAttemptReport;
use narsor_protocol::controller::INVALID_EGRESS_ATTEMPT_REPORT;

type Service = Arc<ProtocolService>;

/// The path of the filter's report.
pub const ATTEMPTS_ROUTE: &str = "/egress-filter/v1/attempts";

/// Largest report body: 100 records of at most a 253-character target and
/// a few short fields each, with room to spare.
const MAX_REPORT_BODY: usize = 64 * 1024;

/// The filter's route behind [`require_egress_reporter`].
pub fn egress_filter_routes<S>(service: Service) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route(ATTEMPTS_ROUTE, post(post_attempts))
        .layer(DefaultBodyLimit::max(MAX_REPORT_BODY))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&service),
            require_egress_reporter,
        ))
        .with_state(service)
}

/// The method and path of every route of [`egress_filter_routes`].
#[cfg(test)]
pub(crate) fn egress_filter_route_list() -> Vec<(axum::http::Method, &'static str)> {
    vec![(axum::http::Method::POST, ATTEMPTS_ROUTE)]
}

/// The egress filter gate: a bare `401` for anything but the filter
/// credential of a current task Pod; the error itself when the store fails.
pub async fn require_egress_reporter(
    State(service): State<Service>,
    mut request: Request,
    next: Next,
) -> Response {
    let checked = match bearer_of(request.headers()) {
        Some(token) => {
            let token = token.to_string();
            blocking(&service, move |service| {
                service.authenticate_egress_reporter(&token)
            })
            .await
        }
        None => Ok(None),
    };
    match checked {
        Ok(Some(identity)) => {
            request.extensions_mut().insert(identity);
            next.run(request).await
        }
        Ok(None) => StatusCode::UNAUTHORIZED.into_response(),
        Err(error) => error.into_response(),
    }
}

async fn post_attempts(
    State(service): State<Service>,
    Extension(identity): Extension<EgressReporterIdentity>,
    body: Bytes,
) -> ProtocolResult<StatusCode> {
    // Not axum's `Json`: its refusal repeats the part of the body that
    // did not parse.
    let report: EgressAttemptReport = serde_json::from_slice(&body).map_err(|_| {
        HttpProtocolError(ProtocolError::bad_request(
            INVALID_EGRESS_ATTEMPT_REPORT,
            "the body is not a report of blocked attempts",
        ))
    })?;
    blocking(&service, move |service| {
        service.record_egress_attempts(&identity, report)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use axum::body::Body;
    use axum::http::{header, Method};
    use chrono::Duration;
    use narsor_engine::controller_protocol::credentials::RunnerRole;
    use narsor_engine::controller_protocol::LOCAL_OWNER;
    use narsor_engine::domain::{
        ResolvedEnvironment, ResourceProfile, TaskId, TaskLaunchSpec, TaskWorkspace,
    };
    use narsor_engine::orchestration::{ControlPlane, NewTask, OwnerRef};
    use narsor_engine::persistence::ServerStatePaths;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use super::super::http::{owner_routes, runner_route_list, runner_routes};
    use super::super::test_support::NoLaunches;
    use super::*;
    use crate::auth_gate::{require_owner, OwnerAuth};

    const OWNER_TOKEN: &str = "owner-token";
    const ATTEMPTS_VIEW: &str = "/control/v1/task-egress/attempts";

    struct Fixture {
        root: PathBuf,
        service: Service,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl Fixture {
        /// A control plane with the tasks `task-a` and `task-b`.
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "narsor-egress-filter-http-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let service = Arc::new(ProtocolService::new(
                ControlPlane::new(ServerStatePaths::new(root.join("state"))),
                Arc::new(NoLaunches::over(root.join("catalog"))),
            ));
            for task in ["task-a", "task-b"] {
                let spec = TaskLaunchSpec::new(
                    "steps",
                    1,
                    json!({}),
                    TaskWorkspace::default(),
                    ResolvedEnvironment::harness_only("claude-code"),
                    ResourceProfile::new(1000, 2048),
                );
                let task = NewTask::new(task_id(task), OwnerRef::new(LOCAL_OWNER), spec);
                service.control_plane().create_task(task).unwrap();
            }
            Self { root, service }
        }

        /// Issues the working runner session of `task` for `incarnation`;
        /// returns the runner's and the filter's credentials.
        fn pod(&self, task: &str, incarnation: &str) -> (String, String) {
            let issued = self
                .service
                .credentials()
                .issue_session_with_reporter(
                    RunnerRole::Worker,
                    &task_id(task),
                    incarnation,
                    1,
                    0,
                    Duration::hours(1),
                    true,
                )
                .unwrap();
            (
                issued.credential.expose().to_string(),
                issued.reporter.unwrap().expose().to_string(),
            )
        }

        /// The daemon's arrangement: the owner routes behind the owner
        /// gate, the runner and filter routes behind theirs.
        fn router(&self) -> Router {
            owner_routes(Arc::clone(&self.service))
                .layer(middleware::from_fn_with_state(
                    OwnerAuth::Trusted {
                        token: OWNER_TOKEN.to_string(),
                    },
                    require_owner,
                ))
                .merge(runner_routes(Arc::clone(&self.service)))
                .merge(egress_filter_routes(Arc::clone(&self.service)))
        }

        async fn send(
            &self,
            method: Method,
            uri: &str,
            token: &str,
            body: Option<Value>,
        ) -> Response {
            let builder = axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {token}"));
            let request = match body {
                Some(body) => builder
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(serde_json::to_vec(&body).unwrap())),
                None => builder.body(Body::empty()),
            }
            .unwrap();
            self.router().oneshot(request).await.unwrap()
        }

        async fn report(&self, token: &str, body: Value) -> Response {
            self.send(Method::POST, ATTEMPTS_ROUTE, token, Some(body))
                .await
        }

        /// The owner's view of the attempts, of one task or of all.
        async fn attempts(&self, task: Option<&str>) -> Vec<Value> {
            let uri = match task {
                Some(task) => format!("{ATTEMPTS_VIEW}?task={task}"),
                None => ATTEMPTS_VIEW.to_string(),
            };
            let response = self.send(Method::GET, &uri, OWNER_TOKEN, None).await;
            assert_eq!(response.status(), StatusCode::OK);
            let view: Value = serde_json::from_str(&body_text(response).await).unwrap();
            view["records"].as_array().unwrap().clone()
        }
    }

    fn task_id(task: &str) -> TaskId {
        TaskId::parse(task).unwrap()
    }

    async fn body_text(response: Response) -> String {
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8_lossy(&body).into_owned()
    }

    fn record(target: &str) -> Value {
        json!({
            "target": target,
            "port": 443,
            "kind": "tls",
            "count": 1,
            "first_at": "2027-01-01T12:00:00Z",
            "last_at": "2027-01-01T12:00:00Z",
        })
    }

    fn report_of(records: Vec<Value>) -> Value {
        json!({ "records": records })
    }

    #[tokio::test]
    async fn a_filter_credential_adds_attempts_only_to_its_own_task() {
        let fx = Fixture::new();
        let (_, filter_a) = fx.pod("task-a", "pod-a");
        fx.pod("task-b", "pod-b");
        let mut naming_b = record("other.example.com");
        naming_b["task"] = json!("task-b");
        let body = json!({ "task": "task-b", "task_id": "task-b", "records": [naming_b] });

        let response = fx.report(&filter_a, body).await;

        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let of_a = fx.attempts(Some("task-a")).await;
        assert_eq!(of_a.len(), 1);
        assert_eq!(of_a[0]["task"], "task-a");
        assert_eq!(of_a[0]["target"], "other.example.com");
        assert_eq!(fx.attempts(Some("task-b")).await, Vec::<Value>::new());
        assert_eq!(fx.attempts(None).await, of_a);
    }

    #[tokio::test]
    async fn a_filter_credential_opens_no_other_route() {
        let fx = Fixture::new();
        let (_, filter) = fx.pod("task-a", "pod-a");
        let mut routes = vec![
            (Method::GET, ATTEMPTS_VIEW.to_string()),
            (Method::GET, "/control/v1/task-egress".to_string()),
            (Method::PUT, "/control/v1/task-egress".to_string()),
            (Method::GET, "/control/v1/secrets".to_string()),
            (Method::PUT, "/control/v1/secrets/runner/gh".to_string()),
            (Method::DELETE, "/control/v1/secrets/runner/gh".to_string()),
        ];
        routes.extend(
            runner_route_list()
                .into_iter()
                .map(|(method, route)| (method, route.replace(['{', '}'], ""))),
        );

        for (method, uri) in routes {
            let response = fx
                .send(method.clone(), &uri, &filter, Some(json!({})))
                .await;
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {uri}"
            );
        }
    }

    #[tokio::test]
    async fn a_credential_of_a_replaced_incarnation_is_refused() {
        let fx = Fixture::new();
        let (runner, old) = fx.pod("task-a", "pod-1");
        let body = report_of(vec![record("other.example.com")]);
        assert_eq!(
            fx.report(&old, body.clone()).await.status(),
            StatusCode::NO_CONTENT
        );

        let (_, new) = fx.pod("task-a", "pod-2");

        assert_eq!(
            fx.report(&old, body.clone()).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            fx.report(&runner, body.clone()).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(fx.report(&new, body).await.status(), StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn a_report_with_an_invalid_record_is_refused_without_echoing_it() {
        let fx = Fixture::new();
        let (_, filter) = fx.pod("task-a", "pod-a");
        let mut bad_kind = record("api.example.com");
        bad_kind["kind"] = json!("echo_marker");
        let reports = [
            report_of(vec![
                record("api.example.com"),
                record("echo_marker.example"),
            ]),
            report_of(vec![bad_kind]),
            json!({ "records": "echo_marker" }),
        ];

        for report in reports {
            let response = fx.report(&filter, report.clone()).await;

            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{report}");
            let text = body_text(response).await;
            assert!(text.contains(INVALID_EGRESS_ATTEMPT_REPORT), "{text}");
            assert!(!text.contains("echo_marker"), "{text}");
        }
        assert_eq!(fx.attempts(None).await, Vec::<Value>::new());
    }
}
