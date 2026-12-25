//! The task image of the approved catalogue: a controller that runs images
//! reports so in its heartbeat, new tasks wait until the owner approves a
//! version with an image, and the approval starts them. The owner API and the
//! controller routes over HTTP in front of a real `ProtocolService` over a
//! seeded catalogue.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::Duration;
use narsor_api_client::api::token::TokenSource;
use narsor_api_client::api::ApiClient;
use narsor_controller_client::ControllerClient;
use narsor_engine::auth::{ControllerCredential, ControllerKey};
use narsor_engine::controller_protocol::{
    CreateEnrollmentRequest, HeartbeatRequest, ImageCapability, ImageUser, ProtocolService,
    TaskImageRecord,
};
use narsor_engine::domain::TaskId;
use narsor_engine::orchestration::{ControlPlane, QueueReason};
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::controller::{
    ActiveRuntime, ActiveRuntimeQuery, CatalogueCommitRequest, CreateTaskRequest, LaunchRequest,
    RuntimeKind,
};
use narsor_server::api::{start_with_services, ApiHandle, ApiServices};

use crate::automation_support::write;
use crate::environment_support::catalogue_of;

const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A temporary directory, removed when dropped.
struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A seeded catalogue, a service over it, the server on a loopback port,
/// an owner client and an enrolled controller that holds the lease.
struct Fixture {
    _root: TempRoot,
    state: PathBuf,
    service: Arc<ProtocolService>,
    server: ApiHandle,
    owner: ApiClient,
    controller: ControllerClient,
}

impl Fixture {
    /// What the server answers the controller for the default profile.
    async fn active(&self) -> ActiveRuntime {
        let query = ActiveRuntimeQuery::default();
        self.controller.active_runtime(&query).await.unwrap()
    }

    async fn new() -> Self {
        let root = std::env::temp_dir().join(format!("narsor-task-image-{}", uuid::Uuid::new_v4()));
        let state = root.join("state");
        let catalog = root.join("catalog");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&catalog).unwrap();
        let service = Arc::new(ProtocolService::new(
            ControlPlane::new(ServerStatePaths::new(&state)),
            crate::environment_support::seeded_resolver(&state),
        ));
        let server = start_with_services(ApiServices {
            control: Some(Arc::clone(&service)),
            catalogue: Some(crate::environment_support::store(&state)),
            ..ApiServices::default()
        })
        .await
        .expect("start the server");
        let url = format!("http://{}", server.addr());
        let owner = ApiClient::remote(&url, TokenSource::Static(server.token().to_string()))
            .expect("a loopback client");

        let code = service
            .create_enrollment(CreateEnrollmentRequest::default())
            .expect("an enrollment code");
        let key = ControllerKey::generate();
        let enrolled = service
            .enroll(narsor_engine::auth::pop::signed_enrollment_request(
                &code.enrollment_code,
                &key,
            ))
            .expect("enroll");
        service
            .control_plane()
            .acquire_lease(&enrolled.controller_id, Duration::days(1))
            .expect("acquire the lease");
        let controller = ControllerClient::new(
            url,
            ControllerCredential::new(enrolled.controller_id, key).expose(),
        );
        Self {
            _root: TempRoot(root),
            state,
            service,
            server,
            owner,
            controller,
        }
    }

    /// The owner approves the catalogue with the image `record` of `kind`.
    async fn approve_image(&self, kind: RuntimeKind, record: &TaskImageRecord) {
        let definition = format!("runtime/{}.yaml", kind.definition_name());
        write(&self.state, &definition, "base: debian:trixie-slim\n");
        let (mut content, files) = catalogue_of(&self.state);
        let status = self.owner.catalogue_status().await.unwrap();
        if let Some(active) = &status.active {
            content.images = active.content.images.clone();
        }
        content.images.insert(kind.into(), record.clone());
        let request = CatalogueCommitRequest {
            expected: status.active_id().cloned(),
            content,
            files,
        };
        self.owner.commit_catalogue(&request).await.unwrap();
    }

    async fn report(&self, capability: ImageCapability) {
        self.controller
            .heartbeat_reporting(&HeartbeatRequest {
                image_capability: Some(capability),
                ..HeartbeatRequest::default()
            })
            .await
            .expect("heartbeat");
    }

    async fn create(&self, task: &str) {
        self.owner
            .create_control_task(&CreateTaskRequest {
                task_id: Some(task.to_string()),
                launch: LaunchRequest {
                    workflow_id: "wf".to_string(),
                    workflow_version: 1,
                    inputs: serde_json::json!({}),
                    workspaces: Default::default(),
                    profile: None,
                    harness: None,
                    resources: None,
                    ticket: None,
                    title: None,
                },
            })
            .await
            .expect("create the task");
        self.service.reschedule();
    }

    fn reason(&self, task: &str) -> Option<QueueReason> {
        let record = self
            .service
            .control_plane()
            .task(&TaskId::parse(task).unwrap())
            .expect("the task");
        record.queue.map(|queue| queue.reason)
    }
}

fn record() -> TaskImageRecord {
    serde_json::from_value(serde_json::json!({
        "version": 1,
        "image": { "kind": "registry", "reference": format!("ghcr.io/acme/task@{DIGEST}") },
        "user": "1000:1000",
        "base": { "reference": "debian:trixie-slim", "digest": DIGEST },
        "definition_hash": "ab".repeat(32),
    }))
    .unwrap()
}

#[tokio::test]
async fn a_task_waits_for_the_first_image_and_starts_with_its_approval() {
    let fixture = Fixture::new().await;
    let user = ImageUser {
        uid: 1000,
        gid: 1000,
    };
    fixture.report(ImageCapability::Registry { user }).await;
    fixture.create("task-waits").await;

    assert_eq!(
        fixture.reason("task-waits"),
        Some(QueueReason::TaskImageMissing)
    );
    let status = fixture
        .owner
        .task_image(RuntimeKind::Runner)
        .await
        .expect("the status");
    assert_eq!(status.record, None);
    assert_eq!(status.target, Some(ImageCapability::Registry { user }));
    assert_eq!(fixture.active().await.image, None);

    // The automations' image is another record: the task still waits.
    fixture
        .approve_image(RuntimeKind::Automation, &record())
        .await;
    assert_eq!(
        fixture.reason("task-waits"),
        Some(QueueReason::TaskImageMissing)
    );

    fixture.approve_image(RuntimeKind::Runner, &record()).await;

    assert_eq!(fixture.reason("task-waits"), Some(QueueReason::Admitted));
    assert_eq!(
        fixture.active().await.image.map(|image| image.record),
        Some(record())
    );
    drop(fixture.server);
}

#[tokio::test]
async fn a_controller_that_runs_no_images_starts_tasks_without_a_record() {
    let fixture = Fixture::new().await;
    fixture.report(ImageCapability::None).await;
    fixture.create("task-process").await;

    assert_eq!(fixture.reason("task-process"), Some(QueueReason::Admitted));
    assert_eq!(
        fixture.service.published_task_image(RuntimeKind::Runner),
        None
    );
}

/// Covers AE1 and AE2: a task gets the secrets of the components of
/// `runtime-runner` only, each by its key in the tasks' own Secret, also
/// when the automations' record has the same component and one more.
#[tokio::test]
async fn a_task_gets_no_secret_of_the_automations_components() {
    use narsor_controller_runtime::environment::assemble;
    use narsor_engine::domain::{EnvironmentRequest, TaskLaunchSpec, TaskWorkspace};

    let fixture = Fixture::new().await;
    let component = |name: &str, secret: &str, env: &str| {
        serde_json::json!({
            "name": name,
            "script_hash": DIGEST,
            "secrets": [{ "name": secret, "env": env }],
        })
    };
    let glab = component("glab", "gitlab-token", "GITLAB_TOKEN");
    let jira = component("jira-api", "jira-token", "JIRA_TOKEN");
    for (kind, components) in [
        (RuntimeKind::Automation, vec![glab.clone(), jira]),
        (RuntimeKind::Runner, vec![glab]),
    ] {
        let mut record = record();
        record.components = serde_json::from_value(components.into()).unwrap();
        fixture.approve_image(kind, &record).await;
    }
    let spec = TaskLaunchSpec::for_controller(
        "wf",
        1,
        serde_json::json!({}),
        TaskWorkspace::none(),
        EnvironmentRequest {
            default_harness: Some("claude-code".to_string()),
            ..EnvironmentRequest::default()
        },
    );

    let active = fixture.active().await;
    let environment = assemble(
        &spec,
        &crate::environment_support::kubernetes_environment(),
        &crate::environment_support::KUBERNETES_CAPABILITY,
        &active,
    )
    .expect("the environment");

    let secrets: Vec<_> = environment
        .secrets
        .iter()
        .map(|secret| (secret.name.as_str(), secret.key.as_str()))
        .collect();
    assert_eq!(
        secrets,
        [("gitlab-token", "narsor-task-secrets/gitlab-token")]
    );
    fixture.server.shutdown().await;
}
