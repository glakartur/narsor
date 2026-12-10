//! *Clone*: the draft of a new task made from an existing one, over HTTP in
//! front of a real `ProtocolService` over a seeded catalogue (U3 of the web
//! History).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use narsor_api_client::api::token::TokenSource;
use narsor_api_client::api::{ApiClient, ClientError};
use narsor_engine::controller_protocol::ProtocolService;
use narsor_engine::domain::{TaskId, TaskRepositorySource};
use narsor_engine::orchestration::{CommandRequest, ControlPlane, OwnerCommand, TaskRecord};
use narsor_engine::persistence::ServerStatePaths;
use narsor_engine::registry::{RepositoryEntry, RepositoryRegistry};
use narsor_protocol::controller::{
    CreateTaskRequest, LaunchRequest, TaskActionId, TaskActionSend, WorkspaceRequest,
};
use narsor_server::api::{start_with_services, ApiHandle, ApiServices};

const SOURCE: &str = "task-clone-source";
const BACKEND: &str = "local";

/// `clonable` at `version`: the inputs `inputs`, a workspace `code` the
/// owner chooses and a workspace `docs` on the fixed repository `handbook`.
fn workflow(version: u32, inputs: &[&str]) -> String {
    let inputs: String = inputs
        .iter()
        .map(|name| format!("  - name: {name}\n    type: string\n"))
        .collect();
    format!(
        "schema: v2\nname: clonable\nversion: {version}\ninputs:\n{inputs}globals:\n  \
         workspaces:\n    code: {{ primary: true }}\n    docs: {{ repository: handbook }}\n\
         states:\n  done:\n    description: done\nterminal_states: [done]\n"
    )
}

/// A seeded catalogue with a local backend, two registered repositories and
/// `clonable` v3; a service over it and the owner API on a loopback port.
struct Fixture {
    _root: TempRoot,
    state: PathBuf,
    service: Arc<ProtocolService>,
    server: ApiHandle,
    client: ApiClient,
}

/// A temporary directory, removed when dropped.
struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    async fn new() -> Self {
        let root = std::env::temp_dir().join(format!("narsor-clone-{}", uuid::Uuid::new_v4()));
        let state = root.join("state");
        let catalog = root.join("catalog");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&catalog).unwrap();
        let resolver = crate::environment_support::seeded_resolver(&state);
        crate::environment_support::local_backend(&state, BACKEND);
        let registry = RepositoryRegistry::new(&state);
        for id in ["app", "handbook"] {
            registry
                .add(RepositoryEntry::new(
                    id,
                    format!("https://example.com/{id}.git"),
                ))
                .unwrap();
        }
        fs::write(
            state.join("workflows/clonable.yaml"),
            workflow(3, &["goal", "old"]),
        )
        .unwrap();
        let service = Arc::new(ProtocolService::new(
            ControlPlane::new(ServerStatePaths::new(&state)),
            resolver,
        ));
        let server = start_with_services(
            catalog,
            ApiServices {
                control: Some(Arc::clone(&service)),
                ..ApiServices::default()
            },
        )
        .await
        .expect("start the server");
        let client = ApiClient::remote(
            &format!("http://{}", server.addr()),
            TokenSource::Static(server.token().to_string()),
        )
        .expect("a loopback client");
        Self {
            _root: TempRoot(root),
            state,
            service,
            server,
            client,
        }
    }

    fn write_workflow(&self, yaml: String) {
        fs::write(self.state.join("workflows/clonable.yaml"), yaml).unwrap();
    }

    /// Creates `task_id` with `launch` over HTTP.
    async fn create(&self, task_id: &str, launch: LaunchRequest) -> Result<(), ClientError> {
        self.client
            .create_control_task(&CreateTaskRequest {
                task_id: Some(task_id.to_string()),
                backend_id: Some(BACKEND.to_string()),
                launch,
            })
            .await
            .map(drop)
    }

    /// The source task of `clonable` v3, created and archived: no
    /// controller ever started it, so the archive completes at once.
    async fn archived_source(&self) -> TaskRecord {
        self.create(
            SOURCE,
            LaunchRequest {
                workflow_id: "clonable".to_string(),
                workflow_version: 3,
                inputs: serde_json::json!({"goal": "ship it", "old": "x"}),
                workspaces: BTreeMap::from([(
                    "code".to_string(),
                    WorkspaceRequest {
                        repository: Some("app".to_string()),
                        branch: Some("feature".to_string()),
                        commit: None,
                    },
                )]),
                profile: None,
                harness: None,
                resources: None,
                ticket: Some("ABC-1".to_string()),
                title: Some("Fix the login".to_string()),
            },
        )
        .await
        .expect("create the source");
        self.service
            .control_plane()
            .command(
                &task(SOURCE),
                CommandRequest::new(OwnerCommand::Archive, "archive-1"),
            )
            .unwrap();
        let record = self.record(SOURCE);
        assert!(
            record.runner_state.is_archival(),
            "{:?}",
            record.runner_state
        );
        record
    }

    fn record(&self, id: &str) -> TaskRecord {
        self.service.control_plane().task(&task(id)).unwrap()
    }
}

fn task(id: &str) -> TaskId {
    TaskId::parse(id).unwrap()
}

#[tokio::test]
async fn an_archived_task_clones_into_a_new_separate_task_of_the_current_workflow_version() {
    let fx = Fixture::new().await;
    let source = fx.archived_source().await;
    // The catalogue moved on: v5 no longer declares `old`.
    fx.write_workflow(workflow(5, &["goal"]));

    let summary = fx.client.control_task(SOURCE).await.unwrap();
    let clone = summary
        .actions
        .iter()
        .flatten()
        .find(|offer| offer.id == TaskActionId::Clone)
        .expect("an archived task offers Clone");
    assert_eq!(clone.send, Some(TaskActionSend::Clone));
    assert!(!clone.irreversible && clone.fields.is_empty());

    let draft = fx.client.control_clone_draft(SOURCE).await.unwrap();
    assert_eq!(draft.source_task_id, SOURCE);
    assert_eq!(draft.source_workflow_version, Some(3));
    assert_eq!(draft.launch.workflow_version, 5);
    assert_eq!(draft.launch.inputs, serde_json::json!({"goal": "ship it"}));
    assert_eq!(draft.launch.ticket.as_deref(), Some("ABC-1"));
    assert_eq!(draft.launch.title.as_deref(), Some("Fix the login"));
    // Only the workspace the owner chooses; the fixed `docs` takes nothing.
    assert_eq!(
        draft.launch.workspaces,
        BTreeMap::from([(
            "code".to_string(),
            WorkspaceRequest {
                repository: Some("app".to_string()),
                branch: Some("feature".to_string()),
                commit: None,
            },
        )])
    );
    assert!(
        draft
            .notices
            .contains(&"input 'old' is no longer declared by the workflow; left out".to_string()),
        "{:?}",
        draft.notices
    );

    // The create endpoint takes the draft unchanged and makes a new task.
    fx.create("task-clone-copy", draft.launch)
        .await
        .expect("the draft is a valid create request");
    let copy = fx.record("task-clone-copy");
    assert_eq!(copy.launch_spec.workflow_version, 5);
    let repositories: Vec<_> = copy
        .launch_spec
        .workspace
        .repositories
        .iter()
        .map(|repository| {
            let TaskRepositorySource::Git(git) = &repository.source else {
                panic!("a git repository");
            };
            (repository.name.as_str(), git.repository.as_deref())
        })
        .collect();
    assert_eq!(
        repositories,
        [("code", Some("app")), ("docs", Some("handbook"))]
    );
    assert!(!copy.runner_state.is_archival());
    // The source stays as it was.
    let after = fx.record(SOURCE);
    assert_eq!(
        (after.revision, &after.launch_spec.digest),
        (source.revision, &source.launch_spec.digest)
    );
    fx.server.shutdown().await;
}

#[tokio::test]
async fn a_workflow_gone_from_the_catalogue_refuses_the_draft_naming_the_workflow() {
    let fx = Fixture::new().await;
    fx.archived_source().await;
    fs::remove_file(fx.state.join("workflows/clonable.yaml")).unwrap();

    let response = reqwest::Client::new()
        .get(format!(
            "http://{}/control/v1/tasks/{SOURCE}/clone-draft",
            fx.server.addr()
        ))
        .bearer_auth(fx.server.token())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);

    let error = fx.client.control_clone_draft(SOURCE).await.unwrap_err();
    let ClientError::Request { code, message } = &error else {
        panic!("a refusal with its reason: {error:?}");
    };
    assert_eq!(code, "unknown_workflow");
    assert!(message.contains("'clonable'"), "{message}");
    fx.server.shutdown().await;
}
