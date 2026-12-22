//! The owner routes of the published image of each runtime, sent in process through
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
use narsor_protocol::controller::RuntimeKind;
use serde_json::{json, Value};
use tower::ServiceExt as _;

use crate::api::ApiServices;
use crate::auth_gate::OwnerAuth;
use crate::catalog_sets::test_support::Scratch;
use crate::controller_protocol::test_support::NoLaunches;

const TOKEN: &str = "owner-token";
const URI: &str = "/control/v1/task-image";
const AUTOMATION_URI: &str = "/control/v1/automation-image";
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
    send_to(router, URI, method, token, body).await
}

async fn send_to(
    router: &Router,
    uri: &str,
    method: &str,
    token: Option<&str>,
    body: String,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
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

    for uri in [URI, AUTOMATION_URI] {
        for method in ["GET", "PUT"] {
            for token in [None, Some("wrong")] {
                let (status, _) = send_to(&router, uri, method, token, body.clone()).await;
                assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri} {token:?}");
            }
        }
    }
    assert_eq!(
        service.published_task_image(RuntimeKind::Runner).unwrap(),
        None
    );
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
    assert_eq!(
        service.published_task_image(RuntimeKind::Runner).unwrap(),
        None
    );

    // A first publication, then one built against no record.
    send(&router, "PUT", Some(TOKEN), publication(None, &good)).await;
    let (status, body) = send(&router, "PUT", Some(TOKEN), publication(None, &good)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], TASK_IMAGE_GENERATION_CONFLICT_CODE, "{body}");
    assert_eq!(
        service
            .published_task_image(RuntimeKind::Runner)
            .unwrap()
            .unwrap()
            .generation,
        1
    );
}

/// R14: each runtime has its own record and generation.
#[tokio::test]
async fn a_publication_for_one_runtime_leaves_the_other_unchanged() {
    let scratch = Scratch::new();
    let service = service(&scratch);
    let router = router(&scratch, &service);
    let image = |name: &str| format!("ghcr.io/acme/{name}@{DIGEST}");
    let put = |uri, generation, name| {
        let body = publication(generation, &image(name));
        send_to(&router, uri, "PUT", Some(TOKEN), body)
    };

    put(URI, None, "runner").await;
    let (status, _) = put(AUTOMATION_URI, Some(1), "automation").await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "the generation is the runner's"
    );
    for (generation, name) in [(None, "automation"), (Some(1), "automation-next")] {
        let (status, body) = put(AUTOMATION_URI, generation, name).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    for (uri, generation, name) in [(URI, 1, "runner"), (AUTOMATION_URI, 2, "automation-next")] {
        let (_, body) = send_to(&router, uri, "GET", Some(TOKEN), String::new()).await;
        assert_eq!(body["record"]["generation"], generation, "{uri}");
        assert_eq!(body["record"]["record"], record(&image(name)), "{uri}");
    }
}

/// A new record may not have what a definition cannot say, and the
/// automations' record may not hand the token that fetches a set to that
/// set. What an older version stored is still read.
#[tokio::test]
async fn a_publication_with_a_forbidden_field_is_refused_and_a_stored_one_is_read() {
    let scratch = Scratch::new();
    let service = service(&scratch);
    let router = router(&scratch, &service);
    let sets = scratch.catalog().join("catalog-sets.yaml");
    std::fs::create_dir_all(scratch.catalog()).unwrap();
    let registered =
        "sets: [{ prefix: team, url: https://x, file: set.yaml, secret: fetch-token }]";
    let component = |name: &str, secret: Value| json!([{ "name": name, "script_hash": DIGEST, "secrets": [secret] }]);
    let fetch = json!({ "name": "fetch-token", "env": "TOKEN" });
    let other = json!({ "name": "other", "env": "TOKEN" });
    let home = json!([{
        "name": "team/glab", "script_hash": DIGEST, "home": [{ "from": "~/.ssh", "to": ".ssh" }],
    }]);
    let local = json!({ "kind": "local", "id": DIGEST, "daemon_id": "D" });
    let tools = json!({ "gh": format!("ghcr.io/narsor/tools/gh@{DIGEST}") });
    let lower_case = json!({ "name": "t", "env": "token" });
    let cases = [
        (URI, registered, "tools", tools.clone(), Some("tools:")),
        (URI, registered, "secrets", json!([other]), Some("secrets:")),
        (
            URI,
            registered,
            "components",
            home,
            Some("components[0].home"),
        ),
        (
            URI,
            registered,
            "components",
            component("glab", lower_case.clone()),
            None,
        ),
        (
            AUTOMATION_URI,
            registered,
            "components",
            component("glab", lower_case),
            Some("[A-Z_][A-Z0-9_]*"),
        ),
        (
            AUTOMATION_URI,
            registered,
            "components",
            component("team/glab", fetch.clone()),
            Some("'fetch-token' is the fetch secret"),
        ),
        (
            AUTOMATION_URI,
            "sets: broken",
            "components",
            component("team/glab", other),
            Some("cannot be read"),
        ),
        // The owner's own component may use it.
        (
            AUTOMATION_URI,
            registered,
            "components",
            component("glab", fetch),
            None,
        ),
    ];
    for (uri, registrations, field, value, refusal) in cases {
        std::fs::write(&sets, registrations).unwrap();
        let mut record = record(&format!("ghcr.io/acme/task@{DIGEST}"));
        record["image"] = local.clone();
        record[field] = value;
        let body = json!({ "record": record }).to_string();

        let (status, answer) = send_to(&router, uri, "PUT", Some(TOKEN), body).await;

        match refusal {
            None => assert_eq!(status, StatusCode::OK, "{answer}"),
            Some(reason) => {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{reason}: {answer}");
                assert_eq!(answer["code"], TASK_IMAGE_INVALID_CODE, "{answer}");
                let message = answer["message"].as_str().unwrap();
                assert!(message.contains(reason), "{reason}: {message}");
            }
        }
    }

    let paths = ServerStatePaths::new(scratch.0.join("state"));
    let file = paths.published_image_file(RuntimeKind::Runner);
    let mut stored: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    stored["record"]["tools"] = tools;
    stored["record"]["secrets"] = json!([{ "name": "db", "env": "DB_PASSWORD" }]);
    std::fs::write(&file, stored.to_string()).unwrap();
    let (status, answer) = send(&router, "GET", Some(TOKEN), String::new()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["record"], stored);
}
