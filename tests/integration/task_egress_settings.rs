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
use narsor_engine::controller_protocol::credentials::RunnerRole;
use narsor_engine::controller_protocol::{
    CreateEnrollmentRequest, HeartbeatRequest, ImageCapability, ImageUser, ProtocolService,
    LOCAL_OWNER,
};
use narsor_engine::domain::{
    ResolvedEnvironment, ResourceProfile, TaskId, TaskLaunchSpec, TaskWorkspace,
};
use narsor_engine::orchestration::{ControlPlane, NewTask, OwnerRef};
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::controller::{
    EgressAppliesTo, EgressAttemptKind, EgressEntryForm, SetEgressEntry, SetTaskEgressRequest,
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

/// The controller hears of a new allowlist from its heartbeat and reads the
/// effective list, the set entries without their prefix, under the
/// revision that the heartbeat named.
#[tokio::test]
async fn the_controller_reads_the_allowlist_under_the_revision_its_heartbeat_names() {
    let fx = Fixture::new(team_with_pypi).await;
    let controller = fx.controller();
    let before = controller.heartbeat().await.unwrap().task_egress;
    let request = SetTaskEgressRequest {
        enabled: true,
        own_entries: vec![host("api.example.com")],
        revision: 0,
    };
    fx.owner.control_set_task_egress(&request).await.unwrap();

    let named = controller.heartbeat().await.unwrap().task_egress;
    let allowlist = controller.task_egress().await.unwrap();

    assert!(before.is_some());
    assert_ne!(named, before);
    assert_eq!(named.as_deref(), Some(allowlist.revision.as_str()));
    assert_eq!(
        allowlist.entries,
        [host("api.example.com"), host("pypi.org")]
    );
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

/// A task's filter reports the same blocked host three times, one batch
/// each; the owner reads one record with that task and the count 3, in the
/// instance's view and in the task's.
#[tokio::test]
async fn three_reports_of_one_blocked_host_read_as_one_record() {
    let fx = Fixture::new(|_| {}).await;
    let task = TaskId::parse("task-egress-1").unwrap();
    let spec = TaskLaunchSpec::new(
        "steps",
        1,
        serde_json::json!({}),
        TaskWorkspace::default(),
        ResolvedEnvironment::harness_only("claude-code"),
        ResourceProfile::new(1000, 2048),
    );
    fx.service
        .control_plane()
        .create_task(NewTask::new(task.clone(), OwnerRef::new(LOCAL_OWNER), spec))
        .unwrap();
    let filter = fx
        .service
        .credentials()
        .issue_session_with_reporter(
            RunnerRole::Worker,
            &task,
            "pod-1",
            1,
            0,
            chrono::Duration::hours(1),
            true,
        )
        .unwrap()
        .reporter
        .unwrap();
    let http = reqwest::Client::new();
    for second in 1..=3 {
        let at = format!("2027-01-01T12:00:0{second}Z");
        let report = serde_json::json!({ "records": [{
            "target": "other.example.com", "port": 443, "kind": "tls",
            "count": 1, "first_at": at, "last_at": at,
        }] });
        let response = http
            .post(format!("{}/egress-filter/v1/attempts", fx.url))
            .bearer_auth(filter.expose())
            .json(&report)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
    }

    let of_task = fx
        .owner
        .control_task_egress_attempts(Some(&task))
        .await
        .unwrap();
    let all = fx.owner.control_task_egress_attempts(None).await.unwrap();

    assert_eq!(of_task, all);
    let [record] = of_task.records.as_slice() else {
        panic!("one record: {of_task:?}");
    };
    assert_eq!(record.task, task);
    assert_eq!(record.target, "other.example.com");
    assert_eq!(record.port, 443);
    assert_eq!(record.kind, EgressAttemptKind::Tls);
    assert_eq!(record.count, 3);
    assert_eq!(record.first_at.to_rfc3339(), "2027-01-01T12:00:01+00:00");
    assert_eq!(record.last_at.to_rfc3339(), "2027-01-01T12:00:03+00:00");
}
