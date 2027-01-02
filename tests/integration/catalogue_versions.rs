//! The approved versions of the catalogue on the server: which one is
//! active, what a crash leaves, what an operation reads while another
//! version becomes active, how the owner approves one through the API, and
//! which automation worker gets its scripts.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use narsor_api_client::api::{ApiClient, CatalogueWriteError, ClientError, TokenSource};
use narsor_catalog::digest::sha256_hex;
use narsor_controller_client::client::ControllerClient;
use narsor_controller_runtime::backend::WorkerSpec;
use narsor_controller_runtime::component_start::ComponentCopy;
use narsor_engine::auth::{pop, ControllerCredential, ControllerKey};
use narsor_engine::catalogue::{CatalogueHandle, CatalogueSnapshot};
use narsor_engine::controller_protocol::{
    ControllerIdentity, ProtocolConfig, ProtocolService, LOCAL_OWNER,
};
use narsor_engine::domain::TaskId;
use narsor_engine::launch::{CatalogLaunchResolver, OwnerDefaults, StaticHarnessDefaults};
use narsor_engine::orchestration::{
    ControlPlane, ControllerReport, Observation, ObservedSummary, OwnerRef, QueueReason,
    SchedulingPolicy,
};
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::controller::{
    ActiveRuntimeQuery, AutomationWorkerReport, CatalogueCommitRequest, CatalogueCommitResponse,
    CatalogueContent, CatalogueFile, CatalogueFileBytes, CatalogueProblem, CatalogueRefusal,
    CatalogueVersionId, CreateEnrollmentRequest, CreateTaskRequest, HeartbeatRequest,
    HeartbeatResponse, ImageCapability, ImageUser, LaunchRequest, ObserverWorkerCredentialRequest,
    RunnerCredentialRequest, RuntimeKind, TaskImageBase, TaskImageRecord, TaskImageReference,
    CATALOGUE_INVALID_CODE, CATALOGUE_NOT_CURRENT_CODE, CATALOGUE_NO_PREVIOUS_CODE,
    CATALOGUE_TOO_LARGE_CODE, COMPONENT_FILE_GONE_CODE, MAX_CATALOGUE_COMMIT_BODY,
    TASK_IMAGE_RECORD_VERSION,
};
use narsor_server::api::{start_with_services, ApiHandle, ApiServices};
use narsor_server::catalogue::{
    CatalogueError, CatalogueStore, StagedCatalogue, VerifiedCatalogue,
};

const WORKFLOW: &str = "workflows/wf.yaml";

/// How long a claim waits for a run. An activation, which writes to the disk,
/// must fit into it on a busy computer.
const CLAIM_WAIT: Duration = Duration::from_millis(500);

/// The state of a server; removed on drop.
struct Server(PathBuf);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Server {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("narsor-versions-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn paths(&self) -> ServerStatePaths {
        ServerStatePaths::new(self.0.join("state"))
    }

    /// What a start of the server does.
    fn open(&self) -> Arc<CatalogueStore> {
        Arc::new(CatalogueStore::open(self.paths()).unwrap())
    }

    fn service(&self, catalogue: Arc<dyn CatalogueHandle>) -> ProtocolService {
        ProtocolService::with_config(
            ControlPlane::new(self.paths()),
            Arc::new(CatalogLaunchResolver::new(
                catalogue,
                OwnerDefaults {
                    default_profile: "default".to_string(),
                },
                Arc::new(StaticHarnessDefaults::builtin("claude-code")),
            )),
            ProtocolConfig {
                observer_claim_wait: CLAIM_WAIT,
                ..ProtocolConfig::default()
            },
        )
    }

    /// The versions whose files are on the disk.
    fn kept_versions(&self) -> Vec<String> {
        names_in(self.paths().catalogue_versions_dir())
    }
}

fn names_in(dir: PathBuf) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn workflow(version: u32) -> String {
    format!(
        "schema: v2\nname: wf\nversion: {version}\nstates:\n  work:\n    action:\n      \
         type: script\n      command: \"true\"\n    choices:\n      success: {{ next: done }}\n  \
         done:\n    description: finished\nterminal_states:\n  done: completed\n"
    )
}

/// The files of a catalogue whose workflow, automation script and runner
/// image are of `version`.
fn files(version: u32) -> Vec<(&'static str, String)> {
    vec![
        (WORKFLOW, workflow(version)),
        (
            "runtime/runtime-runner.yaml",
            "base: debian:trixie-slim\n".to_string(),
        ),
        (
            "automations/ticker/automation.yaml",
            "description: ticks\n".to_string(),
        ),
        ("automations/ticker/check.sh", script(version)),
        (
            "queues/ticks.yaml",
            "automations: [ticker]\nmode: always\nschedule: {interval_secs: 600}\n".to_string(),
        ),
    ]
}

fn script(version: u32) -> String {
    format!("echo {version}\n")
}

/// The manifest content of [`files`], as a client sends it.
fn content(version: u32) -> CatalogueContent {
    CatalogueContent {
        files: files(version)
            .into_iter()
            .map(|(path, text)| {
                let file = CatalogueFile {
                    sha256: sha256_hex(text.as_bytes()),
                    executable: false,
                };
                (path.to_string(), file)
            })
            .collect(),
        images: [(RuntimeKind::Runner.into(), image(version))].into(),
        ..CatalogueContent::default()
    }
}

fn image(version: u32) -> TaskImageRecord {
    TaskImageRecord {
        version: TASK_IMAGE_RECORD_VERSION,
        image: TaskImageReference::Registry {
            reference: format!("registry.test/task@sha256:{version:064}"),
        },
        user: ImageUser {
            uid: 1000,
            gid: 1000,
        },
        base: TaskImageBase {
            reference: "debian:trixie-slim".into(),
            digest: None,
        },
        tools: Default::default(),
        secrets: Vec::new(),
        components: Vec::new(),
        definition_hash: "b".repeat(64),
    }
}

fn staged(store: &CatalogueStore, version: u32) -> StagedCatalogue {
    let staged = store.stage().unwrap();
    for (path, text) in files(version) {
        staged.add_file(path, text.as_bytes(), false).unwrap();
    }
    staged
}

fn verified(store: &CatalogueStore, version: u32) -> VerifiedCatalogue {
    staged(store, version).verify(content(version)).unwrap()
}

/// Approves the catalogue `version` on top of the active version.
fn approve(store: &CatalogueStore, version: u32) -> CatalogueVersionId {
    let active = store.status().active_id().cloned();
    let committed = store
        .commit(active.as_ref(), verified(store, version))
        .unwrap();
    committed.version.id
}

/// The version of the workflow in `snapshot`.
fn workflow_in(snapshot: &CatalogueSnapshot) -> u32 {
    snapshot.workflow_definition("wf").unwrap().version
}

fn task_request(id: &str, version: u32) -> CreateTaskRequest {
    CreateTaskRequest {
        task_id: Some(id.to_string()),
        launch: LaunchRequest {
            workflow_id: "wf".to_string(),
            workflow_version: version,
            inputs: serde_json::json!({}),
            workspaces: Default::default(),
            profile: None,
            harness: None,
            resources: None,
            ticket: None,
            title: None,
        },
    }
}

fn create_task(service: &ProtocolService, id: &str, version: u32) -> Result<(), String> {
    service
        .create_task(&OwnerRef::new(LOCAL_OWNER), task_request(id, version))
        .map(drop)
        .map_err(|error| error.to_string())
}

fn active_image(service: &ProtocolService) -> Option<TaskImageRecord> {
    let published = service.published_task_image(RuntimeKind::Runner);
    published.map(|published| published.record)
}

#[test]
fn a_saved_workflow_changes_no_new_task_before_its_approval() {
    let server = Server::new();
    let store = server.open();
    let service = server.service(store.clone());
    // Where a server without a version store looked for a catalogue.
    for root in [server.0.clone(), server.0.join("state")] {
        fs::create_dir_all(root.join("workflows")).unwrap();
        fs::write(root.join(WORKFLOW), workflow(1)).unwrap();
    }

    let refused = create_task(&service, "saved", 1).unwrap_err();
    assert!(refused.contains("narsor-cli catalog approve"), "{refused}");
    assert_eq!(active_image(&service), None);

    approve(&store, 2);
    let refused = create_task(&service, "early", 3).unwrap_err();
    create_task(&service, "approved", 2).unwrap();
    assert!(refused.contains("is at version 2"), "{refused}");
    assert_eq!(active_image(&service), Some(image(2)));

    approve(&store, 3);
    create_task(&service, "after", 3).unwrap();
    assert_eq!(active_image(&service), Some(image(3)));
}

#[test]
fn a_crash_before_the_pointer_write_leaves_the_old_version() {
    let server = Server::new();
    let store = server.open();
    let first = approve(&store, 1);
    let instance = store.instance_id().clone();
    let pointer = fs::read(server.paths().catalogue_active_file()).unwrap();
    approve(&store, 2);
    // All of version 2 is on the disk, and the pointer is the one before it.
    fs::write(server.paths().catalogue_active_file(), pointer).unwrap();
    let interrupted = server.paths().catalogue_staging_dir().join("half/files");
    fs::create_dir_all(interrupted).unwrap();
    let temp = server.paths().catalogue_dir().join("active.json.x.tmp");
    fs::write(&temp, "{").unwrap();
    drop(store);

    let store = server.open();

    assert_eq!(store.status().active_id(), Some(&first));
    assert_eq!(workflow_in(&store.snapshot()), 1);
    assert_eq!(store.instance_id(), &instance);
    assert_eq!(server.kept_versions(), ["1"]);
    assert!(names_in(server.paths().catalogue_staging_dir()).is_empty());
    assert!(!temp.exists());
    assert_eq!(approve(&store, 3).number, 2);
}

/// A handle that lets the version `next` become active right after it gave a
/// snapshot: the worst moment for an operation.
struct ActivatesAfterSnapshot {
    store: Arc<CatalogueStore>,
    next: Mutex<Option<u32>>,
}

impl CatalogueHandle for ActivatesAfterSnapshot {
    fn snapshot(&self) -> Arc<CatalogueSnapshot> {
        let snapshot = self.store.snapshot();
        if let Some(version) = self.next.lock().unwrap().take() {
            approve(&self.store, version);
        }
        snapshot
    }
}

#[test]
fn an_operation_reads_only_the_version_it_started_with() {
    let server = Server::new();
    let store = server.open();
    approve(&store, 1);

    let handle = Arc::new(ActivatesAfterSnapshot {
        store: store.clone(),
        next: Mutex::new(None),
    });
    let service = server.service(handle.clone());
    service.observer_pass();

    // The claim reads the queues and then the script.
    *handle.next.lock().unwrap() = Some(2);
    let run = service.claim_observer_run().unwrap().expect("a due run");
    assert_eq!(run.script, script(1));

    // The creation resolves the names and then reads the workflow.
    *handle.next.lock().unwrap() = Some(3);
    create_task(&service, "during", 2).unwrap();
    let task = service
        .control_plane()
        .task(&TaskId::parse("during").unwrap())
        .unwrap();
    assert_eq!(task.launch_spec.workflow_version, 2);
    assert_eq!(workflow_in(&store.snapshot()), 3);

    // A slow operation keeps its files while two more versions come.
    let slow = store.snapshot();
    approve(&store, 4);
    approve(&store, 5);
    assert_eq!(workflow_in(&slow), 3);
    assert_eq!(
        slow.version()
            .unwrap()
            .image(&RuntimeKind::Runner.into())
            .unwrap()
            .record,
        image(3)
    );
    assert_eq!(server.kept_versions(), ["3", "4", "5"]);
    drop(slow);
    approve(&store, 6);
    assert_eq!(server.kept_versions(), ["5", "6"]);
}

#[test]
fn the_images_of_the_active_and_the_previous_version_are_kept_or_not_known() {
    let server = Server::new();
    let store = server.open();
    let ids = [1, 2, 3].map(|version| approve(&store, version));

    let kept = store.kept_images().unwrap();
    assert_eq!(&kept.instance, store.instance_id());
    let named = |version| image(version).image.as_str().unwrap().to_string();
    assert_eq!(kept.images, [named(2), named(3)].into());

    let versions = server.paths().catalogue_versions_dir();
    let manifest = versions.join(ids[1].number.to_string());
    fs::write(manifest.join("manifest.json"), "{").unwrap();
    assert_eq!(store.kept_images(), None);
}

#[test]
fn a_repeated_commit_makes_no_version_and_a_restore_makes_a_new_one() {
    let server = Server::new();
    let store = server.open();
    let first = approve(&store, 1);
    let commit_x = |base: &CatalogueVersionId| store.commit(Some(base), verified(&store, 2));

    let x = commit_x(&first).unwrap();
    let again = commit_x(&first).unwrap();
    let restored = store.restore_previous(&x.active).unwrap();
    let restored_again = store.restore_previous(&x.active).unwrap();
    assert_eq!(workflow_in(&store.snapshot()), 1);
    let late = commit_x(&first).unwrap();
    let new_x = commit_x(&restored.active).unwrap();

    assert_eq!(again, x);
    assert_eq!(restored_again, restored);
    assert_eq!(
        late,
        CatalogueCommitResponse {
            version: x.version.clone(),
            active: restored.active.clone(),
        },
        "a late repeat names the version that is active now"
    );
    assert_eq!(workflow_in(&store.snapshot()), 2);
    let numbers = [&x, &restored, &new_x].map(|made| made.version.id.number);
    assert_eq!(numbers, [2, 3, 4]);
    // The history survives a start, also of the versions without files.
    drop(store);
    let store = server.open();
    let status = store.status();
    let history: Vec<_> = status.history.iter().map(|record| &record.id).collect();
    assert_eq!(
        history,
        [&first, &x.active, &restored.active, &new_x.active]
    );
    assert_eq!(server.kept_versions(), ["3", "4"]);
}

#[test]
fn a_refused_commit_leaves_the_active_version() {
    let server = Server::new();
    let store = server.open();
    let no_previous = |expected| store.restore_previous(expected).unwrap_err();
    let first = approve(&store, 1);
    assert!(matches!(no_previous(&first), CatalogueError::NoPrevious));
    let second = approve(&store, 2);

    let stale = store.commit(Some(&first), verified(&store, 3)).unwrap_err();
    assert!(
        matches!(&stale, CatalogueError::NotCurrent { active } if *active == Some(second.clone())),
        "{stale}"
    );
    // The number of the active version with another digest: a server that was
    // restored from a copy.
    let other_history = CatalogueVersionId {
        manifest_digest: first.manifest_digest.clone(),
        ..second.clone()
    };
    assert!(store
        .commit(Some(&other_history), verified(&store, 3))
        .is_err());

    type Change = fn(&mut CatalogueContent);
    let changes: [(Change, &str); 6] = [
        (
            |content| {
                content.files.get_mut(WORKFLOW).unwrap().sha256 = "0".repeat(64);
            },
            "hash",
        ),
        (
            |content| {
                content.files.get_mut(WORKFLOW).unwrap().executable = true;
            },
            "executable bit",
        ),
        (
            |content| {
                let file = content.files[WORKFLOW].clone();
                content.files.insert("queues/lost.yaml".into(), file);
            },
            "missing",
        ),
        (
            |content| {
                content.files.remove(WORKFLOW);
            },
            "does not list",
        ),
        (
            |content| {
                content
                    .images
                    .insert(RuntimeKind::Automation.into(), image(3));
            },
            "no definition",
        ),
        (
            |content| {
                let tool = format!("registry.test/gh@sha256:{:064}", 1);
                let runner = content.images.get_mut(&RuntimeKind::Runner.into()).unwrap();
                runner.tools.insert("gh".into(), tool);
            },
            "the image record: tools",
        ),
    ];
    for (change, reason) in changes {
        let mut content = content(3);
        change(&mut content);
        let refused = staged(&store, 3).verify(content).unwrap_err().to_string();
        assert!(refused.contains(reason), "{reason}: {refused}");
    }
    // The manifest fits the files, but a queue names an unknown automation.
    let (queue, text) = (
        "queues/lost.yaml",
        "automations: [lost]\nmode: always\nschedule: {interval_secs: 600}\n",
    );
    let mut with_queue = content(3);
    let listed = CatalogueFile {
        sha256: sha256_hex(text.as_bytes()),
        executable: false,
    };
    with_queue.files.insert(queue.to_string(), listed);
    let invalid = staged(&store, 3);
    invalid.add_file(queue, text.as_bytes(), false).unwrap();
    let refused = invalid.verify(with_queue).unwrap_err().to_string();
    assert!(
        refused.contains("automation 'lost' is not in the catalogue"),
        "{refused}"
    );
    for path in ["../active.json", "sets/x/.git/config", WORKFLOW] {
        let refused = staged(&store, 3).add_file(path, b"", false);
        assert!(
            matches!(refused, Err(CatalogueError::Invalid(_))),
            "{path}: {refused:?}"
        );
    }

    assert_eq!(store.status().active_id(), Some(&second));
    assert_eq!(workflow_in(&store.snapshot()), 2);
    assert!(names_in(server.paths().catalogue_staging_dir()).is_empty());
}

/// A running server with its version store, and its owner's client.
struct Api {
    store: Arc<CatalogueStore>,
    service: Arc<ProtocolService>,
    http: ApiHandle,
    owner: ApiClient,
}

impl Api {
    async fn start(server: &Server) -> Self {
        let store = server.open();
        let service = Arc::new(server.service(store.clone()));
        let services = ApiServices {
            control: Some(service.clone()),
            catalogue: Some(store.clone()),
            ..ApiServices::default()
        };
        let http = start_with_services(services).await.unwrap();
        let token = TokenSource::Static(http.token().to_string());
        let owner = ApiClient::remote(&format!("http://{}", http.addr()), token).unwrap();
        Self {
            store,
            service,
            http,
            owner,
        }
    }
}

/// The approval of the catalogue `version` on top of `expected`, as a client
/// sends it.
fn commit_request(expected: Option<&CatalogueVersionId>, version: u32) -> CatalogueCommitRequest {
    CatalogueCommitRequest {
        expected: expected.cloned(),
        content: content(version),
        files: files(version)
            .into_iter()
            .map(|(path, text)| (path.to_string(), CatalogueFileBytes(text.into_bytes())))
            .collect(),
    }
}

fn refusal<T: std::fmt::Debug>(result: Result<T, CatalogueWriteError>) -> CatalogueRefusal {
    match result {
        Err(CatalogueWriteError::Refused(refusal)) => refusal,
        other => panic!("not a refusal: {other:?}"),
    }
}

#[tokio::test]
async fn a_server_without_a_version_refuses_a_new_task_and_starts_a_waiting_one_after_the_approval()
{
    let server = Server::new();
    let before = server.open();
    approve(&before, 1);
    create_task(&server.service(before.clone()), "waiting", 1).unwrap();
    drop(before);
    // An instance whose tasks are older than its version store.
    fs::remove_dir_all(server.paths().catalogue_dir()).unwrap();

    let api = Api::start(&server).await;
    let controller = enrolled(&api.service);
    heartbeat(&api.service, &controller);
    let control = api.service.control_plane();
    control
        .acquire_lease(&controller.controller_id, chrono::Duration::hours(1))
        .unwrap();
    api.service.reschedule();
    let queued = || {
        let task = control.task(&TaskId::parse("waiting").unwrap()).unwrap();
        task.queue.map(|queue| queue.reason)
    };

    assert_eq!(queued(), Some(QueueReason::CatalogueMissing));
    let refused = api.owner.create_control_task(&task_request("new", 1)).await;
    let Err(ClientError::Refused { code, message }) = refused else {
        panic!("not a refusal: {refused:?}");
    };
    assert_eq!(code, "no_catalogue");
    assert!(message.contains("narsor-cli catalog approve"), "{message}");

    let first = commit_request(None, 1);
    api.owner.commit_catalogue(&first).await.unwrap();

    assert_eq!(queued(), Some(QueueReason::Admitted));
    api.owner
        .create_control_task(&task_request("new", 1))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_owner_approves_reads_and_restores_versions_through_the_api() {
    let server = Server::new();
    let api = Api::start(&server).await;
    let owner = &api.owner;
    let empty = owner.catalogue_status().await.unwrap();
    assert_eq!((empty.active_id(), &empty.target), (None, &None));
    let controller = enrolled(&api.service);
    heartbeat(&api.service, &controller);

    // A file over the usual body limit of 2 MB, with bytes that are no text.
    let mut first = commit_request(None, 1);
    let asset = "automations/ticker/asset.bin";
    let bytes = [0xff, 0x00, b'\n'].repeat(1024 * 1024);
    let listed = CatalogueFile {
        sha256: sha256_hex(&bytes),
        executable: true,
    };
    first.content.files.insert(asset.into(), listed);
    first.files.insert(asset.into(), CatalogueFileBytes(bytes));
    let v1 = owner.commit_catalogue(&first).await.unwrap();
    let again = owner.commit_catalogue(&first).await.unwrap();
    assert_eq!(again, v1, "a repeated commit makes no version");
    let nothing_before = refusal(owner.restore_catalogue(&v1.active).await);
    assert_eq!(nothing_before.code, CATALOGUE_NO_PREVIOUS_CODE);

    let x = commit_request(Some(&v1.active), 2);
    let v2 = owner.commit_catalogue(&x).await.unwrap();
    // Another computer still compares with version 1.
    let stale = commit_request(Some(&v1.active), 3);
    let stale = refusal(owner.commit_catalogue(&stale).await);
    assert_eq!(stale.code, CATALOGUE_NOT_CURRENT_CODE);
    assert_eq!(stale.active, Some(v2.active.clone()));

    let restored = owner.restore_catalogue(&v2.active).await.unwrap();
    assert!(restored.is_active());
    let late = owner.commit_catalogue(&x).await.unwrap();
    assert!(!late.is_active(), "a newer version is active");
    assert_eq!(
        (&late.version, &late.active),
        (&v2.version, &restored.active)
    );

    let active = owner.catalogue_version(3).await.unwrap();
    assert_eq!(active.id, restored.active);
    assert_eq!(active.files, first.files);
    assert_eq!(active.manifest.content, first.content);
    let previous = owner.catalogue_version(2).await.unwrap();
    assert_eq!(previous.manifest.content, content(2));
    let gone = owner.catalogue_version(1).await;
    assert!(matches!(gone, Err(ClientError::NotFound)), "{gone:?}");

    let x_again = commit_request(Some(&restored.active), 2);
    let v4 = owner.commit_catalogue(&x_again).await.unwrap();
    let status = owner.catalogue_status().await.unwrap();
    let made = [v1, v2, restored, v4].map(|made| made.version);
    assert_eq!(status.history, made);
    assert_eq!(&status.instance_id, api.store.instance_id());
    assert_eq!(status.active.unwrap().content, content(2));
    assert_eq!(status.target, Some(registry()));
}

#[tokio::test]
async fn a_refused_approval_names_every_problem_and_changes_nothing() {
    let server = Server::new();
    let api = Api::start(&server).await;
    let v1 = api
        .owner
        .commit_catalogue(&commit_request(None, 1))
        .await
        .unwrap();
    let request = || commit_request(Some(&v1.active), 2);
    let file = || CatalogueFile {
        sha256: sha256_hex(b""),
        executable: false,
    };

    let mut paths = request();
    for path in ["../active.json", "sets/x/.git/config"] {
        paths.content.files.insert(path.into(), file());
        paths
            .files
            .insert(path.into(), CatalogueFileBytes(Vec::new()));
    }
    let mut contents = request();
    contents.content.files.get_mut(WORKFLOW).unwrap().sha256 = "0".repeat(64);
    contents
        .content
        .files
        .insert("queues/lost.yaml".into(), file());
    type Expected<'a> = (
        &'a str,
        Option<&'a str>,
        Option<(&'a str, &'a str)>,
        &'a str,
    );
    let cases: [(CatalogueCommitRequest, [Expected; 2]); 2] = [
        (
            paths,
            [
                ("../active.json", None, None, "relative path"),
                ("sets/x/.git/config", Some("x"), None, "'.git'"),
            ],
        ),
        (
            contents,
            [
                ("queues/lost.yaml", None, Some(("queue", "lost")), "missing"),
                (WORKFLOW, None, Some(("workflow", "wf")), "hash"),
            ],
        ),
    ];
    for (request, expected) in cases {
        let refused = refusal(api.owner.commit_catalogue(&request).await);
        assert_eq!(refused.code, CATALOGUE_INVALID_CODE);
        assert_eq!(refused.problems.len(), expected.len(), "{refused:?}");
        for (problem, (file, set, item, reason)) in refused.problems.iter().zip(expected) {
            let CatalogueProblem {
                file: named,
                set: of_set,
                item: of_item,
                reason: said,
            } = problem;
            let of_item = of_item
                .as_ref()
                .map(|item| (item.kind.as_str(), item.name.as_str()));
            assert_eq!(
                (named.as_str(), of_set.as_deref(), of_item),
                (file, set, item)
            );
            assert!(said.contains(reason), "{said}");
        }
    }

    // The server has the limit too, whatever the client checks.
    let url = format!("http://{}/control/v1/catalogue/versions", api.http.addr());
    let too_large = reqwest::Client::new()
        .post(url)
        .bearer_auth(api.http.token())
        .body(vec![b' '; MAX_CATALOGUE_COMMIT_BODY + 1])
        .send()
        .await
        .unwrap();
    assert_eq!(too_large.status(), 413);
    let too_large: CatalogueRefusal = too_large.json().await.unwrap();
    assert_eq!(too_large.code, CATALOGUE_TOO_LARGE_CODE);

    assert_eq!(api.store.status().active_id(), Some(&v1.active));
    assert_eq!(workflow_in(&api.store.snapshot()), 1);
}

#[tokio::test]
async fn no_controller_runner_or_automation_reaches_the_approval_routes() {
    let server = Server::new();
    let api = Api::start(&server).await;
    let service = &api.service;
    let active = approve(&api.store, 1);
    service.observer_pass();
    let run = service.claim_observer_run().unwrap().expect("a due run");
    let worker = service.issue_observer_worker_key().expect("a worker key");
    let key = ControllerKey::generate();
    let controller = enroll(service, &key);
    let runner = runner_credential(service, &controller);
    let controller = ControllerCredential::new(controller.controller_id, key);

    let commit = serde_json::to_vec(&commit_request(Some(&active), 2)).unwrap();
    let restore = serde_json::to_vec(&serde_json::json!({ "expected": active })).unwrap();
    let routes = [
        ("GET", "/control/v1/catalogue", Vec::new()),
        ("GET", "/control/v1/catalogue/versions/1", Vec::new()),
        ("POST", "/control/v1/catalogue/versions", commit),
        ("POST", "/control/v1/catalogue/restore", restore),
    ];
    let http = reqwest::Client::new();
    for (method, path, body) in routes {
        let credentials = [
            ("controller", controller.authorization(method, path, &body)),
            ("runner", format!("Bearer {runner}")),
            ("observer worker", format!("Bearer {}", worker.expose())),
            ("observer run", format!("Bearer {}", run.token.expose())),
        ];
        for (name, authorization) in credentials {
            let answer = http
                .request(
                    method.parse().unwrap(),
                    format!("http://{}{path}", api.http.addr()),
                )
                .header("Authorization", authorization)
                .body(body.clone())
                .send()
                .await
                .unwrap();
            assert_eq!(answer.status(), 401, "{name}: {method} {path}");
            assert!(answer.bytes().await.unwrap().is_empty(), "{name}: {path}");
        }
    }
    assert_eq!(api.store.status().active_id(), Some(&active));
}

fn enroll(service: &ProtocolService, key: &ControllerKey) -> ControllerIdentity {
    let code = service
        .create_enrollment(CreateEnrollmentRequest::default())
        .unwrap();
    let request = pop::signed_enrollment_request(&code.enrollment_code, key);
    ControllerIdentity {
        controller_id: service.enroll(request).unwrap().controller_id,
    }
}

fn enrolled(service: &ProtocolService) -> ControllerIdentity {
    enroll(service, &ControllerKey::generate())
}

fn registry() -> ImageCapability {
    ImageCapability::Registry {
        user: ImageUser {
            uid: 1000,
            gid: 1000,
        },
    }
}

/// `controller` reports that it runs images and the automation worker.
fn heartbeat(service: &ProtocolService, controller: &ControllerIdentity) -> HeartbeatResponse {
    let report = HeartbeatRequest {
        image_capability: Some(registry()),
        automation_worker: Some(AutomationWorkerReport::default()),
        ..HeartbeatRequest::default()
    };
    service.heartbeat(controller, report).unwrap()
}

/// The credential of the runner of a task that `controller` starts.
fn runner_credential(service: &ProtocolService, controller: &ControllerIdentity) -> String {
    create_task(service, "running", 1).unwrap();
    let control = service.control_plane();
    let lease = control
        .acquire_lease(&controller.controller_id, chrono::Duration::hours(1))
        .unwrap();
    control.schedule(&SchedulingPolicy::default()).unwrap();
    let task_id = TaskId::parse("running").unwrap();
    let task = control.task(&task_id).unwrap();
    let started = ControllerReport {
        task_id: task_id.clone(),
        lease: lease.token(),
        desired_generation: task.generation,
        observation: Observation::StartAccepted,
        resource: None,
        summary: ObservedSummary {
            termination: None,
            workload_present: true,
            storage_present: true,
            runner_status: None,
            detail: None,
            cause: None,
            remaining: Vec::new(),
        },
        observed_at: chrono::Utc::now(),
    };
    control.report(started).unwrap();
    let request = RunnerCredentialRequest {
        lease_epoch: lease.epoch,
        generation: task.generation,
        incarnation: "runner-1".to_string(),
    };
    service
        .issue_runner_credential(controller, "running", request)
        .unwrap()
        .credential
}

/// What the owner may change of a catalogue whose automations run in an
/// image with the component `notes`.
#[derive(Clone, Copy)]
struct Automations {
    workflow: u32,
    image: u32,
    start: &'static str,
    note: &'static str,
}

const AUTOMATIONS: Automations = Automations {
    workflow: 1,
    image: 1,
    start: "start: { inline: cp -r . ~ }\n",
    note: "be brief\n",
};

/// Activates the catalogue of `automations`.
fn approve_automations(store: &CatalogueStore, automations: Automations) {
    let mut files = files(automations.workflow);
    files.push((
        "runtime/runtime-automation.yaml",
        "base: debian:trixie-slim\ncomponents: [notes]\n".to_string(),
    ));
    let component = format!(
        "secrets: [{{ name: gitlab-token, env: GITLAB_TOKEN }}]\n{}",
        automations.start
    );
    files.push(("runtime/components/notes/component.yaml", component));
    if !automations.note.is_empty() {
        let note = automations.note.to_string();
        files.push(("runtime/components/notes/files/AGENTS.md", note));
    }
    let mut record = image(automations.image);
    record.components = serde_json::from_value(serde_json::json!([{
        "name": "notes",
        "script_hash": format!("sha256:{}", "c".repeat(64)),
        "secrets": [{ "name": "gitlab-token", "env": "GITLAB_TOKEN" }],
    }]))
    .unwrap();
    approve_files(store, files, (RuntimeKind::Automation, record));
}

/// Activates the catalogue of `files`, with the image `record` for its
/// runtime next to that of the tasks.
fn approve_files(
    store: &CatalogueStore,
    files: Vec<(&'static str, String)>,
    (kind, record): (RuntimeKind, TaskImageRecord),
) {
    let mut content = content(1);
    content.files.clear();
    let staged = store.stage().unwrap();
    for (path, text) in files {
        staged.add_file(path, text.as_bytes(), false).unwrap();
        let file = CatalogueFile {
            sha256: sha256_hex(text.as_bytes()),
            executable: false,
        };
        content.files.insert(path.to_string(), file);
    }
    content.images.insert(kind.into(), record);
    let active = store.status().active_id().cloned();
    let verified = staged.verify(content).unwrap();
    store.commit(active.as_ref(), verified).unwrap();
}

/// A new worker of `controller`, created from `definition`.
fn worker(
    service: &ProtocolService,
    controller: &ControllerIdentity,
    definition: Option<String>,
) -> String {
    let request = ObserverWorkerCredentialRequest {
        incarnation: uuid::Uuid::new_v4().to_string(),
        definition,
        set: None,
    };
    service
        .issue_controller_observer_worker_credential(controller, request)
        .unwrap()
        .credential
}

fn active_definition(store: &CatalogueStore) -> Option<String> {
    let snapshot = store.snapshot();
    let definition = snapshot
        .automation_worker_definition(&RuntimeKind::Automation.into())
        .unwrap();
    definition.map(str::to_string)
}

/// Whether the worker with `credential` gets a run.
async fn gets_a_run(service: &Arc<ProtocolService>, credential: &str) -> bool {
    Arc::clone(service)
        .claim_observer_run_waiting(credential.to_string(), Some(Default::default()))
        .await
        .unwrap()
        .is_some()
}

#[tokio::test]
async fn after_an_activation_only_a_worker_with_the_active_definition_gets_a_script() {
    let cases = [
        (
            "only a workflow",
            Automations {
                workflow: 2,
                ..AUTOMATIONS
            },
            true,
        ),
        (
            "the image",
            Automations {
                image: 2,
                ..AUTOMATIONS
            },
            false,
        ),
        (
            "only the start script",
            Automations {
                start: "start: { inline: cp -rf . ~ }\n",
                ..AUTOMATIONS
            },
            false,
        ),
        (
            "only a component file",
            Automations {
                note: "be exact\n",
                ..AUTOMATIONS
            },
            false,
        ),
    ];
    for (changed, next, keeps_its_scripts) in cases {
        let server = Server::new();
        let store = server.open();
        let service = Arc::new(server.service(store.clone()));
        approve_automations(&store, AUTOMATIONS);
        let controller = enrolled(&service);
        heartbeat(&service, &controller);
        let old = worker(&service, &controller, active_definition(&store));

        // The claim waits already when the version changes: it is polled for
        // the second time when its first look has ended without a run.
        let mut claim = Box::pin(gets_a_run(&service, &old));
        let mut polls = 0;
        std::future::poll_fn(|context| {
            polls += 1;
            let polled = std::future::Future::poll(claim.as_mut(), context);
            assert!(polled.is_pending(), "{changed}");
            match polls {
                2 => std::task::Poll::Ready(()),
                _ => std::task::Poll::Pending,
            }
        })
        .await;
        approve_automations(&store, next);
        service.observer_pass();
        let got_a_run = claim.await;

        assert_eq!(got_a_run, keeps_its_scripts, "{changed}");
        if !keeps_its_scripts {
            let queues = service.observer_queues_of(&OwnerRef::new(LOCAL_OWNER));
            let shown = queues.unwrap().queues[0].problem.clone();
            assert!(shown.unwrap().contains("active catalogue"), "{changed}");
            let unnamed = worker(&service, &controller, None);
            assert!(!gets_a_run(&service, &unnamed).await, "{changed}");
            let new = worker(&service, &controller, active_definition(&store));
            assert!(gets_a_run(&service, &new).await, "{changed}");
        }
    }
}

#[tokio::test]
async fn a_controller_and_the_server_name_a_definition_the_same() {
    let server = Server::new();
    let store = server.open();
    let service = Arc::new(server.service(store.clone()));
    let controller = enrolled(&service);
    approve_automations(&store, AUTOMATIONS);

    let wanted = heartbeat(&service, &controller).automation_worker.unwrap();
    let identity = WorkerSpec::of(&wanted).unwrap().identity;

    assert_eq!(active_definition(&store), Some(identity.clone()));
    let credential = worker(&service, &controller, Some(identity));
    service.observer_pass();
    assert!(gets_a_run(&service, &credential).await);
}

/// Activates a catalogue in which the image of the tasks stays the same and
/// the component `notes` brings `note`, and the default profile has `profile`.
fn approve_notes(store: &CatalogueStore, note: &str, profile: &str) {
    let mut files = files(1);
    files.retain(|(path, _)| *path != "runtime/runtime-runner.yaml");
    files.extend([
        (
            "runtime/runtime-runner.yaml",
            "base: debian:trixie-slim\ncomponents: [notes]\n".to_string(),
        ),
        (
            "runtime/components/notes/component.yaml",
            "start: { inline: cp -r . ~ }\n".to_string(),
        ),
        ("runtime/components/notes/files/AGENTS.md", note.to_string()),
        ("profiles/default.yaml", profile.to_string()),
    ]);
    let mut record = image(1);
    record.components = serde_json::from_value(serde_json::json!([{
        "name": "notes",
        "script_hash": format!("sha256:{}", "c".repeat(64)),
    }]))
    .unwrap();
    approve_files(store, files, (RuntimeKind::Runner, record));
}

/// AE13, KTD8: one answer has the profile, the image and the component files
/// of the active version. A changed `AGENTS.md` reaches the next start with
/// the same image. The files of the version before stay for a start that is
/// under way; those of an older one are gone.
#[tokio::test]
async fn a_controller_gets_the_profile_image_and_component_files_of_the_active_version() {
    let server = Server::new();
    let api = Api::start(&server).await;
    let key = ControllerKey::generate();
    let controller = enroll(&api.service, &key);
    let client = ControllerClient::new(
        format!("http://{}", api.http.addr()),
        ControllerCredential::new(controller.controller_id, key).expose(),
    );
    let query = ActiveRuntimeQuery {
        profile: Some("default".into()),
        ..ActiveRuntimeQuery::default()
    };
    let mut answers = Vec::new();

    for (number, note) in ["old rules", "new rules", "newest rules"]
        .iter()
        .enumerate()
    {
        let profile = format!("version: {}\n", number + 1);
        approve_notes(&api.store, note, &profile);
        let active = client.active_runtime(&query).await.unwrap();

        assert_eq!(active.version.as_ref(), api.store.status().active_id());
        assert_eq!(active.profile, Some(profile));
        let manifest = active.start[&RuntimeKind::Runner][0].clone();
        let file = &manifest.files["AGENTS.md"];
        let mut content = std::collections::HashMap::new();
        for sha256 in [&file.sha256, manifest.script.as_ref().unwrap()] {
            let bytes = client.component_file(sha256).await.unwrap();
            content.insert(sha256.clone(), Arc::from(&bytes[..]));
        }
        let copy = ComponentCopy::new(manifest.clone(), &content).unwrap();
        let files: Vec<_> = copy.files().collect();
        assert_eq!(files, [("AGENTS.md", false, note.as_bytes())]);
        answers.push((active, file.sha256.clone()));
    }

    let image = |answer: usize| answers[answer].0.image.as_ref().unwrap().record.clone();
    assert_eq!(image(0), image(2), "no image was built");
    let previous = client.component_file(&answers[1].1).await.unwrap();
    assert_eq!(previous, "new rules");
    // A workflow is a file of the catalogue, but not of a component.
    let workflow = sha256_hex(workflow(1).as_bytes());
    for sha256 in [&answers[0].1, &workflow] {
        let gone = client.component_file(sha256).await.unwrap_err();
        assert!(
            matches!(&gone, narsor_shared::api_error::ClientError::Refused { code, .. }
                if code == COMPONENT_FILE_GONE_CODE),
            "{gone:?}"
        );
    }
}

#[tokio::test]
async fn only_a_controller_reads_the_active_runtime_and_the_component_files() {
    let server = Server::new();
    let api = Api::start(&server).await;
    let service = &api.service;
    approve_notes(&api.store, "rules", "version: 1\n");
    service.observer_pass();
    let run = service.claim_observer_run().unwrap().expect("a due run");
    let worker = service.issue_observer_worker_key().expect("a worker key");
    let key = ControllerKey::generate();
    let controller = enroll(service, &key);
    let runner = runner_credential(service, &controller);
    let controller = ControllerCredential::new(controller.controller_id, key);
    let file = format!("/controller/v1/component-files/{}", sha256_hex(b"rules"));

    for path in ["/controller/v1/runtime", file.as_str()] {
        for (name, authorization, status) in [
            (
                "controller",
                controller.authorization("GET", path, b""),
                200,
            ),
            ("runner", format!("Bearer {runner}"), 401),
            (
                "observer worker",
                format!("Bearer {}", worker.expose()),
                401,
            ),
            (
                "observer run",
                format!("Bearer {}", run.token.expose()),
                401,
            ),
            ("owner", format!("Bearer {}", api.http.token()), 401),
        ] {
            let answer = reqwest::Client::new()
                .get(format!("http://{}{path}", api.http.addr()))
                .header("Authorization", authorization)
                .send()
                .await
                .unwrap();
            assert_eq!(answer.status(), status, "{name}: {path}");
        }
    }
}
