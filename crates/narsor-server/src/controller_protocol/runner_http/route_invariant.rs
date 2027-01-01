//! The launch-definition invariant on every runner route and on the route
//! of the task Pod's egress filter: no request a runner or its filter sends
//! changes its task's launch spec or environment, the catalogue, or the
//! objects of another task.
//!
//! The route lists come from the same routes the routers are built from,
//! so a new runner or filter route fails these tests until it has a row.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{header, Method, StatusCode};
use narsor_engine::domain::TaskId;
use narsor_engine::materials::{sha256_hex, Bundle, MaterialFile, UploadManifest};
use narsor_engine::orchestration::{
    InputRequest, OperatorCommand, OperatorCommandRequest, OwnerRef,
};
use serde_json::{json, Value};
use tower::ServiceExt;

use super::super::egress_filter_http::egress_filter_route_list;
use super::super::http::{runner_route_list, runner_routes};
use super::{
    body_text, launch_spec, request, show_pending_input, start_task, Fixture, Runner, LOCAL_OWNER,
};

const MATERIAL_CONTENT_TYPE: &str = narsor_protocol::api::BUNDLE_CONTENT_TYPE;

/// What a runner of one task sends to one runner route.
struct RouteCall {
    method: Method,
    /// The path as the route list names it.
    route: &'static str,
    uri: String,
    payload: Payload,
    /// The answer that shows the route took the request this far.
    answers: StatusCode,
    /// What the route may write, and so why it keeps the invariant.
    writes: &'static str,
    /// Whose credential the call carries.
    sender: Sender,
}

/// The holder of a credential in a task Pod.
#[derive(Clone, Copy)]
enum Sender {
    Runner,
    /// The Pod's egress filter.
    Filter,
}

enum Payload {
    Empty,
    Json(Value),
    Material(Vec<u8>),
}

/// The objects of the other task that the calls name.
struct OtherTask {
    task_id: TaskId,
    input_id: String,
    command_id: String,
    material_id: String,
    material_sha256: String,
    material_digest: String,
}

fn call(
    method: Method,
    route: &'static str,
    uri: impl Into<String>,
    payload: Payload,
    answers: StatusCode,
    writes: &'static str,
) -> RouteCall {
    RouteCall {
        method,
        route,
        uri: uri.into(),
        payload,
        answers,
        writes,
        sender: Sender::Runner,
    }
}

/// `body` with fields that would redefine the launch of the other task.
fn naming(other: &OtherTask, mut body: Value) -> Payload {
    let mut forged = launch_spec();
    forged.workflow_id = "forged".to_string();
    forged.environment.as_mut().unwrap().harness = "forged-harness".to_string();
    body.as_object_mut().unwrap().extend(
        json!({
            "task_id": other.task_id,
            "launch_spec": forged,
            "environment": forged.environment,
            "definition": { "id": "forged", "states": {} },
            "catalogue": { "workflows": ["forged"] },
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    Payload::Json(body)
}

/// The snapshot of a runner that reports the watch block of its gate
/// itself, instead of the step and params alone.
fn snapshot_with_own_watch() -> Value {
    json!({
        "snapshot_sequence": 1,
        "execution_status": "running",
        "event_cursor": 1,
        "observed_at": chrono::Utc::now(),
        "gate_watch": {
            "step": "review",
            "params": { "ticket": "NAR-1" },
            "queue": "forged-queue",
            "choices": ["approve"],
            "variables": ["forged"],
        },
    })
}

const READ_ANSWER: &str = "nothing stored: it answers an owner read of the task";

/// One call per runner route, each naming the other task or carrying
/// launch-definition fields. The material reads and acknowledgement come
/// before the upload, which takes the other task's material id for a
/// material of its own. Renewal comes last: it replaces the credential.
fn route_calls(other: &OtherTask) -> Vec<RouteCall> {
    use Method as M;
    use StatusCode as S;
    let task = &other.task_id;
    let material = &other.material_id;
    let absent = json!({ "status": "absent", "message": "none" });
    let usage = json!({
        "harness": "claude-code",
        "observed_at": chrono::Utc::now(),
        "limits": [],
    });
    vec![
        call(
            M::POST,
            "/runner/v1/snapshots",
            "/runner/v1/snapshots",
            naming(other, snapshot_with_own_watch()),
            S::OK,
            "its runner snapshot; the server derives the watch from the pinned definition",
        ),
        call(
            M::GET,
            "/runner/v1/poll",
            format!("/runner/v1/poll?wait_secs=0&pending_input_id=ask-1&task_id={task}"),
            Payload::Empty,
            S::OK,
            "the delivery of its own inputs, commands and materials",
        ),
        call(
            M::GET,
            "/runner/v1/launch-spec",
            format!("/runner/v1/launch-spec?task_id={task}"),
            Payload::Empty,
            S::OK,
            "nothing: it reads the task's sealed launch spec",
        ),
        call(
            M::POST,
            "/runner/v1/usage",
            "/runner/v1/usage",
            naming(other, usage),
            S::NO_CONTENT,
            // A harness account's limits are shared by every task that
            // uses it, so any task's runner reports them for all.
            "installation-wide harness usage, outside the invariant",
        ),
        call(
            M::POST,
            "/runner/v1/inputs/{input_id}/ack",
            format!("/runner/v1/inputs/{}/ack", other.input_id),
            Payload::Json(json!({ "accepted": true })),
            S::NOT_FOUND,
            "the state of one of its own inputs",
        ),
        call(
            M::POST,
            "/runner/v1/commands/{command_id}/ack",
            format!("/runner/v1/commands/{}/ack", other.command_id),
            Payload::Json(json!({ "applied": true })),
            S::NOT_FOUND,
            "the state of one of its own commands",
        ),
        call(
            M::POST,
            "/runner/v1/conversation-pages/{request_id}",
            format!("/runner/v1/conversation-pages/{task}"),
            naming(other, json!({ "status": "no_record" })),
            S::OK,
            READ_ANSWER,
        ),
        call(
            M::POST,
            "/runner/v1/execution-events/{request_id}",
            format!("/runner/v1/execution-events/{task}"),
            naming(other, json!({ "events": [], "has_more": false })),
            S::OK,
            READ_ANSWER,
        ),
        call(
            M::POST,
            "/runner/v1/conductor-reads/{request_id}",
            format!("/runner/v1/conductor-reads/{task}"),
            naming(other, json!({ "available": false })),
            S::OK,
            READ_ANSWER,
        ),
        call(
            M::POST,
            "/runner/v1/execution-details/{request_id}",
            format!("/runner/v1/execution-details/{task}"),
            naming(other, json!({ "variables": { "workflow_id": "forged" } })),
            S::OK,
            READ_ANSWER,
        ),
        call(
            M::POST,
            "/runner/v1/execution-states/{request_id}",
            format!("/runner/v1/execution-states/{task}"),
            naming(
                other,
                json!({ "context": absent, "locals": absent, "conductor": absent }),
            ),
            S::OK,
            READ_ANSWER,
        ),
        call(
            M::POST,
            "/runner/v1/relay-failures/{request_id}",
            format!("/runner/v1/relay-failures/{task}"),
            naming(other, json!({ "reason": "forged" })),
            S::OK,
            "nothing stored: it fails an owner read of the task",
        ),
        call(
            M::GET,
            "/runner/v1/materials/{material_id}",
            format!("/runner/v1/materials/{material}"),
            Payload::Empty,
            S::NOT_FOUND,
            "nothing: it reads one of its own materials",
        ),
        call(
            M::GET,
            "/runner/v1/materials/{material_id}/blobs/{sha256}",
            format!(
                "/runner/v1/materials/{material}/blobs/{}",
                other.material_sha256
            ),
            Payload::Empty,
            S::NOT_FOUND,
            "nothing: it reads a blob of one of its own materials",
        ),
        call(
            M::POST,
            "/runner/v1/materials/{material_id}/ack",
            format!("/runner/v1/materials/{material}/ack"),
            Payload::Json(json!({ "manifest_digest": other.material_digest })),
            S::NOT_FOUND,
            "the delivery of one of its own materials",
        ),
        call(
            M::POST,
            "/runner/v1/materials",
            "/runner/v1/materials",
            Payload::Material(material_bundle(Some(material))),
            S::CREATED,
            "a material of its own",
        ),
        RouteCall {
            sender: Sender::Filter,
            ..call(
                M::POST,
                "/egress-filter/v1/attempts",
                "/egress-filter/v1/attempts",
                naming(
                    other,
                    json!({ "records": [{
                        "task": task,
                        "target": "other.example.com",
                        "port": 443,
                        "kind": "tls",
                        "count": 1,
                        "first_at": chrono::Utc::now(),
                        "last_at": chrono::Utc::now(),
                    }] }),
                ),
                S::NO_CONTENT,
                "blocked attempts filed under its own task, whatever the report names",
            )
        },
        call(
            M::POST,
            "/runner/v1/renew",
            "/runner/v1/renew",
            naming(other, json!({})),
            S::OK,
            "its own runner credential",
        ),
    ]
}

/// An encoded material bundle of one small file.
fn material_bundle(material_id: Option<&str>) -> Vec<u8> {
    let content = Bytes::from_static(b"notes");
    let sha256 = sha256_hex(&content);
    let manifest = UploadManifest {
        material_id: material_id.map(str::to_string),
        label: None,
        ttl_secs: None,
        files: vec![MaterialFile {
            path: "notes.txt".to_string(),
            size: content.len() as u64,
            sha256: sha256.clone(),
        }],
    };
    Bundle::new(manifest, BTreeMap::from([(sha256, content)]))
        .encode()
        .unwrap()
}

fn runner_request(method: &Method, uri: &str, token: &str, payload: Payload) -> Request {
    match payload {
        Payload::Empty => request(method.as_str(), uri, token, None),
        Payload::Json(body) => request(method.as_str(), uri, token, Some(body)),
        Payload::Material(bytes) => Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, MATERIAL_CONTENT_TYPE)
            .body(Body::from(bytes))
            .unwrap(),
    }
}

/// Every file under `dir` whose path passes `keep`, with its content as
/// text, so that a failure shows what changed.
fn files_under(dir: &Path, keep: &dyn Fn(&Path) -> bool) -> BTreeMap<PathBuf, String> {
    let mut files = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return files;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(files_under(&path, keep));
        } else if keep(&path) {
            let content = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
            files.insert(path, content);
        }
    }
    files
}

/// What no runner request may change.
#[derive(Debug, PartialEq)]
struct Protected {
    launch_digest: String,
    environment_identity: String,
    catalogue: BTreeMap<PathBuf, String>,
    other_task: BTreeMap<PathBuf, String>,
}

fn protected(fx: &Fixture, runner: &Runner, other: &TaskId) -> Protected {
    let spec = fx
        .service
        .control_plane()
        .task(&runner.task_id)
        .unwrap()
        .launch_spec;
    Protected {
        launch_digest: spec.digest,
        environment_identity: spec.environment.unwrap().identity,
        catalogue: files_under(&fx.root.join("catalog"), &|_| true),
        other_task: files_under(&fx.root.join("state"), &|path| {
            path.to_string_lossy().contains(other.as_str())
        }),
    }
}

/// Gives task `other` an input, a command and a material, all unanswered.
async fn give_objects(fx: &Fixture, router: axum::Router, other: &Runner) -> OtherTask {
    show_pending_input(fx, router.clone(), other).await;
    let control = fx.service.control_plane();
    let input_id = control
        .queue_input(
            &other.task_id,
            InputRequest {
                pending_input_id: "ask-1".to_string(),
                idempotency_key: "answer-1".to_string(),
                delivery: Default::default(),
            },
        )
        .unwrap()
        .input
        .input_id;
    let command_id = control
        .queue_operator_command(
            &other.task_id,
            OperatorCommandRequest {
                command: OperatorCommand::Interrupt,
                idempotency_key: "interrupt-1".to_string(),
                expected_generation: None,
                requested_by: OwnerRef::new(LOCAL_OWNER),
            },
        )
        .unwrap()
        .command
        .command_id;
    let published = router
        .oneshot(runner_request(
            &Method::POST,
            "/runner/v1/materials",
            &other.token,
            Payload::Material(material_bundle(None)),
        ))
        .await
        .unwrap();
    assert_eq!(published.status(), StatusCode::CREATED);
    let summary: Value = serde_json::from_str(&body_text(published).await).unwrap();
    OtherTask {
        task_id: other.task_id.clone(),
        input_id,
        command_id,
        material_id: summary["material"]["material_id"]
            .as_str()
            .unwrap()
            .to_string(),
        material_sha256: sha256_hex(b"notes"),
        material_digest: summary["material"]["manifest_digest"]
            .as_str()
            .unwrap()
            .to_string(),
    }
}

#[tokio::test]
async fn no_runner_route_changes_the_launch_definition_the_catalogue_or_another_task() {
    let fx = Fixture::new(2);
    let router = fx.router();
    let (runner, other_runner) = (&fx.runners[0], &fx.runners[1]);
    std::fs::create_dir_all(fx.root.join("catalog")).unwrap();
    std::fs::write(fx.root.join("catalog/steps.yaml"), "id: steps\n").unwrap();
    start_task(&fx, runner);
    start_task(&fx, other_runner);
    let other = give_objects(&fx, router.clone(), other_runner).await;
    let calls = route_calls(&other);

    let called: BTreeSet<_> = calls.iter().map(|c| (c.method.clone(), c.route)).collect();
    let listed: BTreeSet<_> = runner_route_list()
        .into_iter()
        .chain(egress_filter_route_list())
        .collect();
    assert_eq!(
        called, listed,
        "every runner and filter route needs one row"
    );

    let before = protected(&fx, runner, &other.task_id);
    for call in calls {
        let token = match call.sender {
            Sender::Runner => &runner.token,
            Sender::Filter => &runner.reporter,
        };
        let response = router
            .clone()
            .oneshot(runner_request(&call.method, &call.uri, token, call.payload))
            .await
            .unwrap();
        let status = response.status();
        assert_eq!(
            status,
            call.answers,
            "{} {}: {}",
            call.method,
            call.route,
            body_text(response).await
        );
        assert_eq!(
            protected(&fx, runner, &other.task_id),
            before,
            "{} {} may write only {}",
            call.method,
            call.route,
            call.writes
        );
    }
}

#[tokio::test]
async fn the_router_serves_every_listed_runner_route_and_no_other() {
    let fx = Fixture::new(0);
    // Alone: in the daemon the owner gate answers paths no route claims.
    let router = runner_routes(std::sync::Arc::clone(&fx.service));
    let answer = |method: Method, path: String| {
        let router = router.clone();
        async move {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap();
            router.oneshot(request).await.unwrap().status()
        }
    };

    for (method, route) in runner_route_list() {
        let path = route.replace('{', "").replace('}', "");
        let status = answer(method.clone(), path).await;
        assert_ne!(status, StatusCode::NOT_FOUND, "{method} {route}");
    }
    let unlisted = answer(Method::POST, "/runner/v1/_unlisted".to_string()).await;
    assert_eq!(unlisted, StatusCode::NOT_FOUND);
}
