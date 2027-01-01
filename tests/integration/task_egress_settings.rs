//! The owner's task egress settings through the owner API: the server on a
//! loopback port over a real `ProtocolService` and an approved catalogue,
//! read and changed with `narsor-api-client`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use narsor_api_client::api::token::TokenSource;
use narsor_api_client::api::ApiClient;
use narsor_catalog::sets::store::SET_META_FILE;
use narsor_controller_client::ControllerClient;
use narsor_engine::auth::{ControllerCredential, ControllerKey};
use narsor_engine::controller_protocol::{
    CreateEnrollmentRequest, HeartbeatRequest, ImageCapability, ImageUser, ProtocolService,
};
use narsor_engine::orchestration::ControlPlane;
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::controller::{
    EgressAppliesTo, EgressEntryForm, SetEgressEntry, SetTaskEgressRequest,
};
use narsor_server::api::{start_with_services, ApiHandle, ApiServices};
use narsor_shared::catalog_paths::SETS_DIR;

use crate::environment_support::{register_set, seeded_resolver, store};

/// A temporary directory, removed when dropped.
struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    _root: TempRoot,
    service: Arc<ProtocolService>,
    _server: ApiHandle,
    url: String,
    owner: ApiClient,
}

impl Fixture {
    /// The server over the seeded catalogue, approved after `prepare` has
    /// changed its files.
    async fn new(prepare: impl FnOnce(&Path)) -> Self {
        let root = std::env::temp_dir().join(format!("narsor-egress-{}", uuid::Uuid::new_v4()));
        let state = root.join("state");
        fs::create_dir_all(&state).unwrap();
        prepare(&state);
        let service = Arc::new(ProtocolService::new(
            ControlPlane::new(ServerStatePaths::new(&state)),
            seeded_resolver(&state),
        ));
        let server = start_with_services(ApiServices {
            control: Some(Arc::clone(&service)),
            catalogue: Some(store(&state)),
            ..ApiServices::default()
        })
        .await
        .expect("start the server");
        let url = format!("http://{}", server.addr());
        let token = TokenSource::Static(server.token().to_string());
        let owner = ApiClient::remote(&url, token).expect("a loopback client");
        Self {
            _root: TempRoot(root),
            service,
            _server: server,
            url,
            owner,
        }
    }

    /// An enrolled controller that holds the lease.
    fn controller(&self) -> ControllerClient {
        let code = self
            .service
            .create_enrollment(CreateEnrollmentRequest::default())
            .unwrap();
        let key = ControllerKey::generate();
        let signed =
            narsor_engine::auth::pop::signed_enrollment_request(&code.enrollment_code, &key);
        let enrolled = self.service.enroll(signed).unwrap();
        self.service
            .control_plane()
            .acquire_lease(&enrolled.controller_id, chrono::Duration::days(1))
            .unwrap();
        let credential = ControllerCredential::new(enrolled.controller_id, key);
        ControllerClient::new(self.url.clone(), credential.expose())
    }
}

fn host(name: &str) -> EgressEntryForm {
    EgressEntryForm {
        host: Some(name.to_string()),
        ..EgressEntryForm::default()
    }
}

/// Gives the catalogue the set `team` with the egress entry `pypi.org`.
fn team_with_pypi(state: &Path) {
    register_set(state, "team");
    let path = state.join(SETS_DIR).join("team").join(SET_META_FILE);
    let mut meta: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    meta["egress"] = serde_json::json!([{ "host": "pypi.org" }]);
    fs::write(&path, serde_json::to_vec(&meta).unwrap()).unwrap();
}

#[tokio::test]
async fn the_view_shows_own_and_set_entries_apart() {
    let fx = Fixture::new(team_with_pypi).await;
    let request = SetTaskEgressRequest {
        enabled: true,
        own_entries: vec![host("api.example.com")],
        revision: 0,
    };
    let changes = fx.service.task_egress_changes();
    let before = fx.service.task_egress_allowlist().unwrap();

    fx.owner.control_set_task_egress(&request).await.unwrap();

    let view = fx.owner.control_task_egress().await.unwrap();
    assert_eq!(view.own_entries, [host("api.example.com")]);
    assert_eq!(
        view.set_entries,
        [SetEgressEntry {
            set: "team".to_string(),
            entry: host("pypi.org"),
        }]
    );
    // What task Pods get is the union, under a new revision that the
    // watchers hear of.
    let allowlist = fx.service.task_egress_allowlist().unwrap();
    assert_eq!(allowlist.entries.len(), 2);
    assert_eq!(before.entries.len(), 1);
    assert_ne!(allowlist.revision, before.revision);
    assert!(changes.has_changed().unwrap());
}

#[tokio::test]
async fn an_instance_without_settings_has_the_filter_on_and_an_empty_list() {
    let fx = Fixture::new(|_| {}).await;

    let view = fx.owner.control_task_egress().await.unwrap();

    assert!(view.enabled);
    assert!(!view.required);
    assert!(view.effective_enabled);
    assert_eq!(view.own_entries, []);
    assert_eq!(view.set_entries, []);
    assert_eq!(view.revision, 0);
    assert!(fx.service.task_egress_effective_enabled().unwrap());
}

#[tokio::test]
async fn the_view_says_local_when_the_controller_runs_tasks_locally() {
    let fx = Fixture::new(|_| {}).await;
    let controller = fx.controller();
    let registry = ImageCapability::Registry {
        user: ImageUser {
            uid: 1000,
            gid: 1000,
        },
    };
    let mut seen = vec![fx.owner.control_task_egress().await.unwrap().applies_to];

    for capability in [ImageCapability::None, registry] {
        let heartbeat = HeartbeatRequest {
            image_capability: Some(capability),
            ..HeartbeatRequest::default()
        };
        controller.heartbeat_reporting(&heartbeat).await.unwrap();
        seen.push(fx.owner.control_task_egress().await.unwrap().applies_to);
    }

    assert_eq!(
        seen,
        [
            EgressAppliesTo::Unknown,
            EgressAppliesTo::Local,
            EgressAppliesTo::Kubernetes
        ]
    );
}
