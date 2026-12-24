//! The owner routes that read the active catalogue, sent in process through
//! the daemon's router: images, branches, and that no route changes an item.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use axum::Router;
use narsor_engine::auth::ControllerKey;
use narsor_engine::controller_protocol::{
    ControllerIdentity, CreateEnrollmentRequest, HeartbeatRequest, ImageCapability, ImageUser,
    ProtocolService,
};
use narsor_engine::orchestration::ControlPlane;
use narsor_engine::persistence::ServerStatePaths;
use narsor_engine::registry::{BranchListError, BranchLister, ListingAccess};
use narsor_protocol::controller::RuntimeKind;
use serde_json::{json, Value};
use tower::ServiceExt as _;

use crate::api::ApiServices;
use crate::auth_gate::OwnerAuth;
use crate::controller_protocol::test_support::NoLaunches;

const TOKEN: &str = "owner-token";
const URI: &str = "/control/v1/task-image";
const AUTOMATION_URI: &str = "/control/v1/automation-image";
const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// Records the remotes it is asked about; answers `main`.
#[derive(Default)]
struct Branches(Mutex<Vec<(String, ListingAccess)>>);

impl BranchLister for Branches {
    fn list_branches(
        &self,
        remote: &str,
        access: &ListingAccess,
    ) -> Result<Vec<String>, BranchListError> {
        let asked = (remote.to_string(), access.clone());
        self.0.lock().unwrap().push(asked);
        Ok(vec!["main".to_string()])
    }
}

/// The router over a catalogue in a temporary folder, removed at drop.
struct Server {
    root: PathBuf,
    launches: NoLaunches,
    service: Arc<ProtocolService>,
    branches: Arc<Branches>,
    router: Router,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Server {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("narsor-control-reads-{}", uuid::Uuid::new_v4()));
        let launches = NoLaunches::over(root.join("catalog"));
        let service = Arc::new(ProtocolService::new(
            ControlPlane::new(ServerStatePaths::new(root.join("state"))),
            Arc::new(launches.clone()),
        ));
        let branches = Arc::new(Branches::default());
        let auth = OwnerAuth::Trusted {
            token: TOKEN.to_string(),
        };
        let services = ApiServices {
            control: Some(Arc::clone(&service)),
            branch_lister: Some(branches.clone()),
            ..ApiServices::default()
        };
        Self {
            router: super::super::router(auth, services),
            root,
            launches,
            service,
            branches,
        }
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.root.join("catalog").join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A controller that reported a registry in its heartbeat.
    fn reporting_controller(&self) {
        let code = self
            .service
            .create_enrollment(CreateEnrollmentRequest::default())
            .unwrap();
        let request = narsor_engine::auth::pop::signed_enrollment_request(
            &code.enrollment_code,
            &ControllerKey::generate(),
        );
        let identity = ControllerIdentity {
            controller_id: self.service.enroll(request).unwrap().controller_id,
        };
        let user = ImageUser {
            uid: 1000,
            gid: 1000,
        };
        let heartbeat = HeartbeatRequest {
            image_capability: Some(ImageCapability::Registry { user }),
            ..HeartbeatRequest::default()
        };
        self.service.heartbeat(&identity, heartbeat).unwrap();
    }

    async fn send(
        &self,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let request = request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn get(&self, uri: &str) -> (StatusCode, Value) {
        self.send("GET", uri, Some(TOKEN), Value::Null).await
    }
}

fn record(name: &str) -> Value {
    json!({
        "version": 1,
        "image": { "kind": "registry", "reference": format!("ghcr.io/acme/{name}@{DIGEST}") },
        "user": "1000:1000",
        "base": { "reference": "debian:trixie-slim", "digest": DIGEST },
        "components": [{ "name": "glab", "version": "1.52.0", "script_hash": DIGEST }],
        "definition_hash": "ab".repeat(32),
    })
}

/// R14: each runtime has its own record.
#[tokio::test]
async fn the_owner_reads_the_image_of_each_runtime_and_where_the_next_one_must_go() {
    let server = Server::new();
    server.reporting_controller();
    let target = json!({ "kind": "registry", "user": "1000:1000" });

    let (status, before) = server.get(URI).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before, json!({ "target": target }));

    for (kind, name) in [
        (RuntimeKind::Runner, "runner"),
        (RuntimeKind::Automation, "automation"),
    ] {
        let record = serde_json::from_value(record(name)).unwrap();
        server.launches.set_image(kind, record);
    }
    for (uri, name) in [(URI, "runner"), (AUTOMATION_URI, "automation")] {
        let (_, body) = server.get(uri).await;
        assert_eq!(body["record"]["generation"], 1, "the version: {uri}");
        assert_eq!(body["record"]["record"], record(name), "{uri}");
        assert_eq!(body["target"], target, "{uri}");

        for token in [None, Some("wrong")] {
            let (status, _) = server.send("GET", uri, token, Value::Null).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri} {token:?}");
        }
    }
}

/// The catalogue changes only as a whole, by an approval.
#[tokio::test]
async fn the_routes_that_changed_one_item_are_unknown() {
    let server = Server::new();
    server.write("repositories/api.yaml", "remote: git@example.com:api.git\n");

    for (method, uri) in [
        ("PUT", URI),
        ("PUT", AUTOMATION_URI),
        ("POST", "/control/v1/repositories"),
        ("DELETE", "/control/v1/repositories/api"),
        ("GET", "/control/v1/catalog-sets"),
        ("POST", "/control/v1/catalog-sets/update"),
        ("POST", "/control/v1/catalog-sets/check"),
        ("POST", "/control/v1/catalog-sets/forget-host-key"),
    ] {
        let body = json!({ "record": record("task"), "id": "web", "prefix": "team" });
        let (status, _) = server.send(method, uri, Some(TOKEN), body).await;
        assert!(
            matches!(
                status,
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
            ),
            "{method} {uri}: {status}"
        );
    }
}

/// A set's author wrote the remote, and the server's git setup belongs to its
/// user: the client of the owner lists those branches.
#[tokio::test]
async fn the_server_lists_no_branches_of_a_repository_of_a_set() {
    let server = Server::new();
    let entry = |remote: &str| format!("name: API\nprovider: git\nremote: {remote}\n");
    server.write(
        "sets/team/repositories/api.yaml",
        &entry("git@git.example.com:team/api.git"),
    );
    server.write(
        "repositories/own.yaml",
        &entry("git@git.example.com:owner/own.git"),
    );
    let branches = |id: &str| format!("/control/v1/repositories/{id}/branches");

    let (status, own) = server.get(&branches("own")).await;
    assert_eq!(status, StatusCode::OK, "{own}");
    assert_eq!(own["branches"], json!(["main"]));
    let (status, refused) = server.get(&branches("team%2Fapi")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "repository_in_set");

    assert_eq!(
        *server.branches.0.lock().unwrap(),
        [(
            "git@git.example.com:owner/own.git".to_string(),
            ListingAccess::User
        )]
    );
}

#[test]
fn only_the_trusted_local_server_reads_a_repository_on_its_own_disk() {
    let cases = [
        ("https://git.example.com/app.git", true),
        ("git@git.example.com:team/app.git", true),
        ("/srv/git/app.git", false),
        ("file:///srv/git/app.git", false),
        ("ext::sh -c id", false),
    ];
    for (remote, on_a_network) in cases {
        assert_eq!(
            super::listable(false, remote).is_ok(),
            on_a_network,
            "{remote}"
        );
        assert!(super::listable(true, remote).is_ok(), "{remote}");
    }
}
