//! The owner's task egress settings over HTTP: `GET` and
//! `PUT /control/v1/task-egress` through the daemon's arrangement of the
//! gates, on the real service over a temporary directory.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, StatusCode};
use axum::middleware;
use axum::response::Response;
use axum::Router;
use chrono::Duration;
use narsor_engine::auth::{ControllerCredential, ControllerKey};
use narsor_engine::controller_protocol::credentials::RunnerRole;
use narsor_engine::controller_protocol::{ProtocolService, LOCAL_OWNER};
use narsor_engine::domain::{
    ResolvedEnvironment, ResourceProfile, TaskId, TaskLaunchSpec, TaskWorkspace,
};
use narsor_engine::orchestration::{ControlPlane, NewTask, OwnerRef};
use narsor_engine::persistence::ServerStatePaths;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::http::{controller_routes, observer_routes, owner_routes, runner_routes};
use super::test_support::NoLaunches;
use crate::auth_gate::{require_owner, OwnerAuth};

const OWNER_TOKEN: &str = "owner-token";
const ROUTE: &str = "/control/v1/task-egress";

struct Fixture {
    root: PathBuf,
    service: Arc<ProtocolService>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new(required: bool) -> Self {
        let root =
            std::env::temp_dir().join(format!("narsor-task-egress-http-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let service = ProtocolService::new(
            ControlPlane::new(ServerStatePaths::new(root.join("state"))),
            Arc::new(NoLaunches::over(root.join("catalog"))),
        )
        .with_task_egress_required(required);
        Self {
            root,
            service: Arc::new(service),
        }
    }

    /// Every gate of the daemon: the owner routes behind the owner gate,
    /// the machine routes behind theirs.
    fn router(&self) -> Router {
        owner_routes(Arc::clone(&self.service))
            .layer(middleware::from_fn_with_state(
                OwnerAuth::Trusted {
                    token: OWNER_TOKEN.to_string(),
                },
                require_owner,
            ))
            .merge(runner_routes(Arc::clone(&self.service)))
            .merge(controller_routes(Arc::clone(&self.service)))
            .merge(observer_routes(Arc::clone(&self.service)))
    }

    async fn send(&self, method: &str, token: &str, body: Option<Value>) -> Response {
        let builder = Request::builder()
            .method(method)
            .uri(ROUTE)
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

    async fn view(&self) -> Value {
        let response = self.send("GET", OWNER_TOKEN, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        json_body(response).await
    }

    /// The credential of each machine principal: a task's runner and
    /// reader, a controller, an observer run and the automation worker.
    fn machine_credentials(&self) -> Vec<(&'static str, String)> {
        let service = &self.service;
        let task_id = TaskId::parse("task-egress-1").unwrap();
        let spec = TaskLaunchSpec::new(
            "steps",
            1,
            json!({}),
            TaskWorkspace::default(),
            ResolvedEnvironment::harness_only("claude-code"),
            ResourceProfile::new(1000, 2048),
        );
        let task = NewTask::new(task_id.clone(), OwnerRef::new(LOCAL_OWNER), spec);
        service.control_plane().create_task(task).unwrap();
        let runner = |role, incarnation| {
            let credentials = service.credentials();
            let issued = credentials.issue_runner_session(
                role,
                &task_id,
                incarnation,
                1,
                0,
                Duration::hours(1),
            );
            issued.unwrap().1.expose().to_string()
        };
        let code = service.create_enrollment(Default::default()).unwrap();
        let key = ControllerKey::generate();
        let signed =
            narsor_engine::auth::pop::signed_enrollment_request(&code.enrollment_code, &key);
        let controller = service.enroll(signed).unwrap().controller_id;
        self.observer_queue();
        service.observer_pass();
        let run = service.claim_observer_run().unwrap().unwrap();
        let worker_key = service.issue_observer_worker_key().unwrap();
        vec![
            ("runner", runner(RunnerRole::Worker, "pod-1")),
            ("reader", runner(RunnerRole::Reader, "reader-1")),
            (
                "controller",
                ControllerCredential::new(controller, key)
                    .expose()
                    .to_string(),
            ),
            ("observer run", run.token.expose().to_string()),
            ("observer worker", worker_key.expose().to_string()),
        ]
    }

    /// An `always` queue with one automation: due at the next pass.
    fn observer_queue(&self) {
        for (relative, text) in [
            (
                "automations/intake/automation.yaml",
                "description: intake\n",
            ),
            ("automations/intake/check.sh", "echo '{\"state\": {}}'\n"),
            (
                "queues/intake.yaml",
                "automations: [intake]\nmode: always\nschedule: {interval_secs: 300}\n",
            ),
        ] {
            let path = self.root.join("catalog").join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }
}

async fn json_body(response: Response) -> Value {
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn change(enabled: bool, own_entries: Value, revision: u64) -> Option<Value> {
    Some(json!({ "enabled": enabled, "own_entries": own_entries, "revision": revision }))
}

#[tokio::test]
async fn only_the_owner_login_changes_the_task_egress_settings() {
    let fx = Fixture::new(false);
    let body = change(true, json!([{ "host": "api.example.com" }]), 0);

    for (principal, token) in fx.machine_credentials() {
        let refused = fx.send("PUT", &token, body.clone()).await;
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED, "{principal}");
    }
    assert_eq!(fx.view().await["own_entries"], json!([]));

    let accepted = fx.send("PUT", OWNER_TOKEN, body).await;
    assert_eq!(accepted.status(), StatusCode::OK);
    let view = json_body(accepted).await;
    assert_eq!(view["own_entries"], json!([{ "host": "api.example.com" }]));
    assert_eq!(view["revision"], 1);
    assert_eq!(fx.view().await, view);
}

#[tokio::test]
async fn a_required_filter_cannot_be_turned_off() {
    let fx = Fixture::new(true);

    let refused = fx
        .send("PUT", OWNER_TOKEN, change(false, json!([]), 0))
        .await;

    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(json_body(refused).await["code"], "task_egress_required");
    let view = fx.view().await;
    assert_eq!(view["required"], true);
    assert_eq!(view["enabled"], true);
    assert_eq!(view["effective_enabled"], true);
    assert_eq!(view["revision"], 0);
}

#[tokio::test]
async fn an_invalid_entry_is_refused_and_named() {
    let fx = Fixture::new(false);
    let kept = json!([{ "host": "api.example.com" }]);
    let saved = fx
        .send("PUT", OWNER_TOKEN, change(true, kept.clone(), 0))
        .await;
    assert_eq!(saved.status(), StatusCode::OK);

    let entries = json!([{ "host": "pypi.org" }, { "host": "*.*.x" }]);
    let refused = fx.send("PUT", OWNER_TOKEN, change(true, entries, 1)).await;

    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let error = json_body(refused).await;
    assert_eq!(error["code"], "invalid_egress_entry");
    assert!(
        error["message"].as_str().unwrap().contains("*.*.x"),
        "{error}"
    );
    let view = fx.view().await;
    assert_eq!(view["own_entries"], kept);
    assert_eq!(view["revision"], 1);
}

#[tokio::test]
async fn a_stale_revision_is_refused() {
    let fx = Fixture::new(false);
    let first = change(true, json!([{ "host": "api.example.com" }]), 0);
    let second = change(false, json!([{ "host": "pypi.org" }]), 0);

    let accepted = fx.send("PUT", OWNER_TOKEN, first).await;
    let refused = fx.send("PUT", OWNER_TOKEN, second).await;

    assert_eq!(accepted.status(), StatusCode::OK);
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(json_body(refused).await["code"], "revision_conflict");
    let view = fx.view().await;
    assert_eq!(view["own_entries"], json!([{ "host": "api.example.com" }]));
    assert_eq!(view["enabled"], true);
}
