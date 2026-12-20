//! The owner routes of the published task image, sent in process through
//! the daemon's router.

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use axum::Router;
use narsor_engine::auth::ControllerKey;
use narsor_engine::controller_protocol::{
    ControllerIdentity, CreateEnrollmentRequest, HeartbeatRequest, ImageCapability, ImageUser,
    ProtocolService, TASK_IMAGE_GENERATION_CONFLICT_CODE, TASK_IMAGE_INVALID_CODE,
};
use narsor_engine::orchestration::ControlPlane;
use narsor_engine::persistence::ServerStatePaths;
use serde_json::{json, Value};
use tower::ServiceExt as _;

use crate::api::ApiServices;
use crate::auth_gate::OwnerAuth;
use crate::catalog_sets::test_support::Scratch;
use crate::controller_protocol::test_support::NoLaunches;

const TOKEN: &str = "owner-token";
const URI: &str = "/control/v1/task-image";
const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn service(scratch: &Scratch) -> Arc<ProtocolService> {
    Arc::new(ProtocolService::new(
        ControlPlane::new(ServerStatePaths::new(scratch.0.join("state"))),
        Arc::new(NoLaunches {
            catalog: scratch.catalog(),
        }),
    ))
}

fn router(scratch: &Scratch, service: &Arc<ProtocolService>) -> Router {
    super::super::router(
        OwnerAuth::Trusted {
            token: TOKEN.to_string(),
        },
        scratch.catalog(),
        ApiServices {
            control: Some(Arc::clone(service)),
            ..ApiServices::default()
        },
    )
}

/// A controller that reported `capability` in its heartbeat.
fn reporting_controller(service: &ProtocolService, capability: ImageCapability) {
    let code = service
        .create_enrollment(CreateEnrollmentRequest::default())
        .unwrap();
    let enrolled = service
        .enroll(narsor_engine::auth::pop::signed_enrollment_request(
            &code.enrollment_code,
            &ControllerKey::generate(),
        ))
        .unwrap();
    service
        .heartbeat(
            &ControllerIdentity {
                controller_id: enrolled.controller_id,
            },
            HeartbeatRequest {
                image_capability: Some(capability),
                ..HeartbeatRequest::default()
            },
        )
        .unwrap();
}

fn registry() -> ImageCapability {
    ImageCapability::Registry {
        user: ImageUser {
            uid: 1000,
            gid: 1000,
        },
    }
}

fn record(reference: &str) -> Value {
    json!({
        "version": 1,
        "image": { "kind": "registry", "reference": reference },
        "user": "1000:1000",
        "base": { "reference": "debian:trixie-slim", "digest": DIGEST },
        "components": [{ "name": "glab", "version": "1.52.0", "script_hash": DIGEST }],
        "definition_hash": "ab".repeat(32),
    })
}

fn publication(expected_generation: Option<u64>, reference: &str) -> String {
    let mut body = json!({ "record": record(reference) });
    if let Some(generation) = expected_generation {
        body["expected_generation"] = generation.into();
    }
    body.to_string()
}

async fn send(
    router: &Router,
    method: &str,
    token: Option<&str>,
    body: String,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(URI);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let request = request
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_published_record_is_read_back_with_its_generation_and_the_target() {
    let scratch = Scratch::new();
    let service = service(&scratch);
    reporting_controller(&service, registry());
    let router = router(&scratch, &service);
    let first = format!("ghcr.io/acme/task@{DIGEST}");

    let (status, before) = send(&router, "GET", Some(TOKEN), String::new()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        before,
        json!({ "target": { "kind": "registry", "user": "1000:1000" } })
    );

    let (status, published) = send(&router, "PUT", Some(TOKEN), publication(None, &first)).await;
    assert_eq!(status, StatusCode::OK, "{published}");
    assert_eq!(published["generation"], 1);

    let second = format!("ghcr.io/acme/next@{DIGEST}");
    let (status, published) =
        send(&router, "PUT", Some(TOKEN), publication(Some(1), &second)).await;
    assert_eq!(status, StatusCode::OK, "{published}");
    assert_eq!(published["generation"], 2);

    let (_, status_body) = send(&router, "GET", Some(TOKEN), String::new()).await;
    assert_eq!(status_body["record"], published);
    assert_eq!(status_body["record"]["record"], record(&second));
    assert_eq!(status_body["target"]["kind"], "registry");

    // A restarted server reads the same record from its state.
    let restarted = self::router(&scratch, &self::service(&scratch));
    let (_, after_restart) = send(&restarted, "GET", Some(TOKEN), String::new()).await;
    assert_eq!(after_restart["record"], published);
}

#[tokio::test]
async fn only_the_owner_reads_and_publishes_the_task_image() {
    let scratch = Scratch::new();
    let service = service(&scratch);
    let router = router(&scratch, &service);
    let body = publication(None, &format!("ghcr.io/acme/task@{DIGEST}"));

    for method in ["GET", "PUT"] {
        for token in [None, Some("wrong")] {
            let (status, _) = send(&router, method, token, body.clone()).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {token:?}");
        }
    }
    assert_eq!(service.published_task_image().unwrap(), None);
}

#[tokio::test]
async fn a_refused_publication_names_its_reason_and_stores_nothing() {
    let scratch = Scratch::new();
    let service = service(&scratch);
    let router = router(&scratch, &service);
    let good = format!("ghcr.io/acme/task@{DIGEST}");

    let (status, body) = send(
        &router,
        "PUT",
        Some(TOKEN),
        publication(None, "ghcr.io/acme/task@sha256:short"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], TASK_IMAGE_INVALID_CODE, "{body}");
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("image.reference"),
        "{body}"
    );

    let mut unknown = json!({ "record": record(&good), "force": true });
    let (status, _) = send(&router, "PUT", Some(TOKEN), unknown.to_string()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    unknown = json!({ "record": record(&good) });
    unknown["record"]["bundle"] = "ghcr.io/narsor/runtime:1".into();
    let (status, _) = send(&router, "PUT", Some(TOKEN), unknown.to_string()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A build based on a record the server does not have.
    let (status, body) = send(&router, "PUT", Some(TOKEN), publication(Some(1), &good)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], TASK_IMAGE_GENERATION_CONFLICT_CODE, "{body}");
    assert_eq!(service.published_task_image().unwrap(), None);

    // A first publication, then one built against no record.
    send(&router, "PUT", Some(TOKEN), publication(None, &good)).await;
    let (status, body) = send(&router, "PUT", Some(TOKEN), publication(None, &good)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], TASK_IMAGE_GENERATION_CONFLICT_CODE, "{body}");
    assert_eq!(
        service.published_task_image().unwrap().unwrap().generation,
        1
    );
}
