//! The owner's secrets over HTTP, through the daemon's arrangement of the
//! gates, on the real service over a temporary directory. A task answers for
//! the controller through the service.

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
use narsor_engine::controller_protocol::credentials::{ControllerIdentity, RunnerRole};
use narsor_engine::controller_protocol::{ProtocolService, LOCAL_OWNER};
use narsor_engine::domain::{
    ResolvedEnvironment, ResourceProfile, TaskId, TaskLaunchSpec, TaskWorkspace,
};
use narsor_engine::orchestration::{ControlPlane, NewTask, OwnerRef};
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::controller::{
    HeartbeatRequest, ImageCapability, ImageUser, SecretListing, SecretOutcome, SecretRefusal,
};
use narsor_shared::automation_secrets::AutomationSecretsDir;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::super::http::{controller_routes, observer_routes, owner_routes, runner_routes};
use super::super::test_support::NoLaunches;
use crate::auth_gate::{require_owner, OwnerAuth};

const OWNER_TOKEN: &str = "owner-token";
const MARKER: &str = "MARKER-1f2e";
const USER: ImageUser = ImageUser {
    uid: 1000,
    gid: 1000,
};

struct Fixture {
    root: PathBuf,
    service: Arc<ProtocolService>,
    controller: ControllerIdentity,
    controller_token: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    /// A server whose controller holds the lease and reported `capability`.
    fn new(capability: ImageCapability) -> Self {
        let root =
            std::env::temp_dir().join(format!("narsor-secrets-http-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let service = ProtocolService::new(
            ControlPlane::new(ServerStatePaths::new(root.join("state"))),
            Arc::new(NoLaunches::over(root.join("catalog"))),
        )
        .with_automation_secrets(AutomationSecretsDir::new(
            root.join("state"),
            Some(root.join("automation-secrets")),
        ));
        let code = service.create_enrollment(Default::default()).unwrap();
        let key = ControllerKey::generate();
        let signed =
            narsor_engine::auth::pop::signed_enrollment_request(&code.enrollment_code, &key);
        let controller_id = service.enroll(signed).unwrap().controller_id;
        let controller = ControllerIdentity {
            controller_id: controller_id.clone(),
        };
        service
            .heartbeat(
                &controller,
                HeartbeatRequest {
                    image_capability: Some(capability),
                    ..HeartbeatRequest::default()
                },
            )
            .unwrap();
        service
            .control_plane()
            .acquire_lease(&controller_id, Duration::minutes(10))
            .unwrap();
        let controller_token = ControllerCredential::new(controller_id, key)
            .expose()
            .to_string();
        Self {
            root,
            service: Arc::new(service),
            controller,
            controller_token,
        }
    }

    fn local() -> Self {
        Self::new(ImageCapability::Docker {
            daemon_id: "daemon".into(),
            user: USER,
        })
    }

    fn kubernetes() -> Self {
        Self::new(ImageCapability::Registry { user: USER })
    }

    fn automation_dir(&self) -> PathBuf {
        self.root.join("automation-secrets")
    }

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

    async fn send(&self, method: &str, uri: &str, token: &str, body: Option<Body>) -> Response {
        let builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let request = match body {
            Some(body) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(body),
            None => builder.body(Body::empty()),
        }
        .unwrap();
        self.router().oneshot(request).await.unwrap()
    }

    /// Answers every secret request the controller claims with `outcome`,
    /// until the fixture's test ends.
    fn controller_answers(&self, outcome: SecretOutcome) {
        let service = Arc::clone(&self.service);
        let controller = self.controller.clone();
        tokio::spawn(async move {
            loop {
                for request in service.claim_secret_requests(&controller).unwrap().requests {
                    let _ =
                        service.finish_secret_request(&controller, &request.id, outcome.clone());
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        });
    }

    /// The credentials of the machine principals: a task's runner and
    /// reader, the controller and the automation worker.
    fn machine_credentials(&self) -> Vec<(&'static str, String)> {
        let service = &self.service;
        let task_id = TaskId::parse("secrets-1").unwrap();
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
            let issued = service.credentials().issue_runner_session(
                role,
                &task_id,
                incarnation,
                1,
                0,
                Duration::hours(1),
            );
            issued.unwrap().1.expose().to_string()
        };
        let worker_key = service.issue_observer_worker_key().unwrap();
        vec![
            ("runner", runner(RunnerRole::Worker, "pod-1")),
            ("reader", runner(RunnerRole::Reader, "reader-1")),
            ("controller", self.controller_token.clone()),
            ("observer worker", worker_key.expose().to_string()),
        ]
    }
}

fn value_body(value: &str) -> Option<Body> {
    Some(Body::from(
        serde_json::to_vec(&json!({ "value": value })).unwrap(),
    ))
}

async fn body_text(response: Response) -> String {
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

async fn json_body(response: Response) -> Value {
    serde_json::from_str(&body_text(response).await).unwrap()
}

const AUTOMATION_TOKEN: &str = "/control/v1/secrets/automation/tok";

#[tokio::test]
async fn only_the_owner_login_sets_removes_and_lists_secrets() {
    let fx = Fixture::local();

    for (principal, token) in fx.machine_credentials() {
        for (method, uri, body) in [
            ("PUT", AUTOMATION_TOKEN, value_body(MARKER)),
            ("DELETE", AUTOMATION_TOKEN, None),
            ("GET", "/control/v1/secrets", None),
        ] {
            let refused = fx.send(method, uri, &token, body).await;
            assert_eq!(
                refused.status(),
                StatusCode::UNAUTHORIZED,
                "{principal} {method}"
            );
        }
    }
    assert!(!fx.automation_dir().join("tok").exists());
    assert!(fx
        .service
        .claim_secret_requests(&fx.controller)
        .unwrap()
        .requests
        .is_empty());

    let stored = fx
        .send("PUT", AUTOMATION_TOKEN, OWNER_TOKEN, value_body(MARKER))
        .await;
    assert_eq!(stored.status(), StatusCode::OK);
    let stored = body_text(stored).await;
    assert!(!stored.contains(MARKER), "{stored}");
    assert_eq!(
        std::fs::read_to_string(fx.automation_dir().join("tok")).unwrap(),
        MARKER
    );
    fx.controller_answers(SecretOutcome::Listed {
        runner: SecretListing {
            store: "the token store".into(),
            names: vec![],
            problem: None,
        },
        automation: None,
    });
    let listed = fx
        .send("GET", "/control/v1/secrets", OWNER_TOKEN, None)
        .await;
    assert_eq!(listed.status(), StatusCode::OK);
    let listed = json_body(listed).await;
    assert_eq!(
        listed["stored"],
        json!([{ "runtime": "automation", "name": "tok" }])
    );
    let removed = fx.send("DELETE", AUTOMATION_TOKEN, OWNER_TOKEN, None).await;
    assert_eq!(removed.status(), StatusCode::OK);
    assert!(!fx.automation_dir().join("tok").exists());
}

#[tokio::test]
async fn a_malformed_body_is_refused_without_quoting_it() {
    let fx = Fixture::local();
    let oversized = "x".repeat(256 * 1024 + 1);

    for body in [
        Body::from(serde_json::to_vec(&json!({ "value": 42, "x": MARKER })).unwrap()),
        Body::from(format!("{{\"value\": \"{MARKER}")),
        value_body(&oversized).unwrap(),
    ] {
        let refused = fx
            .send("PUT", AUTOMATION_TOKEN, OWNER_TOKEN, Some(body))
            .await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        let text = body_text(refused).await;
        assert!(text.contains("invalid_secret_request"), "{text}");
        assert!(!text.contains(MARKER), "{text}");
    }
    assert!(!fx.automation_dir().join("tok").exists());
}

#[tokio::test]
async fn an_invalid_name_or_runtime_is_refused() {
    let fx = Fixture::local();

    for uri in [
        "/control/v1/secrets/runner/a%2Fb",
        "/control/v1/secrets/runner/.hidden",
        "/control/v1/secrets/other/x",
    ] {
        let refused = fx.send("PUT", uri, OWNER_TOKEN, value_body("v")).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{uri}");
        assert_eq!(json_body(refused).await["code"], "invalid_secret_request");
    }
}

#[tokio::test]
async fn a_refusal_returns_the_kubectl_command_as_409() {
    let fx = Fixture::kubernetes();
    let kubectl = "kubectl -n team patch secret narsor-task-secrets ...";
    fx.controller_answers(SecretOutcome::Refused {
        reason: SecretRefusal::Permission,
        kubectl: kubectl.into(),
    });

    let refused = fx
        .send(
            "PUT",
            "/control/v1/secrets/runner/gh",
            OWNER_TOKEN,
            value_body(MARKER),
        )
        .await;

    assert_eq!(refused.status(), StatusCode::CONFLICT);
    let body = body_text(refused).await;
    assert!(!body.contains(MARKER), "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["code"], "secret_refused");
    assert_eq!(body["reason"], "permission");
    assert_eq!(body["kubectl"], kubectl);
}

#[tokio::test]
async fn the_controller_routes_refuse_the_owner_and_task_credentials() {
    let fx = Fixture::kubernetes();
    let runner = fx.machine_credentials()[0].1.clone();

    for token in [OWNER_TOKEN, runner.as_str()] {
        for (uri, body) in [
            ("/controller/v1/secret-requests/claim", json!({})),
            (
                "/controller/v1/secret-requests/secret-1/result",
                json!({ "type": "stored", "store": "x" }),
            ),
        ] {
            let body = Some(Body::from(serde_json::to_vec(&body).unwrap()));
            let refused = fx.send("POST", uri, token, body).await;
            assert_eq!(refused.status(), StatusCode::UNAUTHORIZED, "{uri}");
        }
    }
}
