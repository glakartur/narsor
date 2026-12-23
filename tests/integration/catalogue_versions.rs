//! The approved versions of the catalogue on the server: which one is
//! active, what a crash leaves, and what an operation reads while another
//! version becomes active.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use narsor_catalog::digest::sha256_hex;
use narsor_engine::catalogue::{CatalogueHandle, CatalogueSnapshot, LiveCatalogue};
use narsor_engine::controller_protocol::{ProtocolService, LOCAL_OWNER};
use narsor_engine::domain::TaskId;
use narsor_engine::launch::{CatalogLaunchResolver, OwnerDefaults, StaticHarnessDefaults};
use narsor_engine::orchestration::{ControlPlane, OwnerRef};
use narsor_engine::persistence::ServerStatePaths;
use narsor_engine::workflows::WorkflowResolver;
use narsor_protocol::controller::{
    CatalogueContent, CatalogueFile, CatalogueVersionId, CreateTaskRequest, ImageUser,
    LaunchRequest, RuntimeKind, TaskImageBase, TaskImageRecord, TaskImageReference,
    TASK_IMAGE_RECORD_VERSION,
};
use narsor_server::catalogue::{
    CatalogueError, CatalogueStore, CommittedVersion, StagedCatalogue, VerifiedCatalogue,
};

const WORKFLOW: &str = "workflows/wf.yaml";

/// The state of a server and its `server.catalog`; removed on drop.
struct Server(PathBuf);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Server {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("narsor-versions-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("catalog/workflows")).unwrap();
        Self(root)
    }

    fn paths(&self) -> ServerStatePaths {
        ServerStatePaths::new(self.0.join("state"))
    }

    /// What a start of the server does.
    fn open(&self) -> Arc<CatalogueStore> {
        let catalog = self.0.join("catalog");
        let workflows = WorkflowResolver::with_user_dir(&catalog, None);
        let live = LiveCatalogue::new(catalog, workflows);
        Arc::new(CatalogueStore::open(self.paths(), Arc::new(live)).unwrap())
    }

    /// The owner saves the workflow in `server.catalog`.
    fn save_workflow(&self, version: u32) {
        fs::write(self.0.join("catalog").join(WORKFLOW), workflow(version)).unwrap();
    }

    fn service(&self, catalogue: Arc<dyn CatalogueHandle>) -> ProtocolService {
        ProtocolService::new(
            ControlPlane::new(self.paths()),
            Arc::new(CatalogLaunchResolver::new(
                catalogue,
                OwnerDefaults {
                    default_profile: "default".to_string(),
                },
                Arc::new(StaticHarnessDefaults::builtin("claude-code")),
            )),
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
        images: [(RuntimeKind::Runner, image(version))].into(),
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

fn create_task(service: &ProtocolService, id: &str, version: u32) -> Result<(), String> {
    let request = CreateTaskRequest {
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
    };
    service
        .create_task(&OwnerRef::new(LOCAL_OWNER), request)
        .map(drop)
        .map_err(|error| error.to_string())
}

fn active_image(service: &ProtocolService) -> Option<TaskImageRecord> {
    let published = service.published_task_image(RuntimeKind::Runner).unwrap();
    published.map(|published| published.record)
}

#[test]
fn a_saved_workflow_changes_no_new_task_before_its_approval() {
    let server = Server::new();
    let store = server.open();
    let service = server.service(store.clone());

    // Without a version the folder counts, as it is at each request.
    server.save_workflow(1);
    create_task(&service, "live-1", 1).unwrap();
    server.save_workflow(2);
    create_task(&service, "live-2", 2).unwrap();
    assert_eq!(active_image(&service), None);

    approve(&store, 2);
    server.save_workflow(3);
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
            .image(RuntimeKind::Runner)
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
        CommittedVersion {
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
    let changes: [(Change, &str); 5] = [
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
                content.images.insert(RuntimeKind::Automation, image(3));
            },
            "no definition",
        ),
    ];
    for (change, reason) in changes {
        let mut content = content(3);
        change(&mut content);
        let refused = staged(&store, 3).verify(content).unwrap_err().to_string();
        assert!(refused.contains(reason), "{reason}: {refused}");
    }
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
