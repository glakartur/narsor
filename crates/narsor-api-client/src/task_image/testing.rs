//! Doubles of the seams, for this crate's tests and the frontends' tests.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Utc;
use narsor_protocol::controller::{
    TaskImageBase, TaskImageComponentRecord, TaskImageRecord, TaskImageReference,
    TASK_IMAGE_RECORD_VERSION,
};
use narsor_shared::task_image_state::{Finding, LastCheck, PendingPublication};

use super::*;

/// A record of `image` with the components and versions of `versions`.
pub fn record(image: TaskImageReference, versions: &[(&str, &str)]) -> TaskImageRecord {
    TaskImageRecord {
        version: TASK_IMAGE_RECORD_VERSION,
        image,
        user: ImageUser {
            uid: 1000,
            gid: 1000,
        },
        base: TaskImageBase {
            reference: "debian:trixie-slim".into(),
            digest: Some(format!("sha256:{}", "b".repeat(64))),
        },
        tools: BTreeMap::new(),
        secrets: Vec::new(),
        components: versions
            .iter()
            .map(|(name, version)| TaskImageComponentRecord {
                name: name.to_string(),
                version: Some(version.to_string()),
                script_hash: format!("sha256:{}", "c".repeat(64)),
                secrets: Vec::new(),
                home: Vec::new(),
            })
            .collect(),
        definition_hash: "d".repeat(64),
    }
}

/// A pushed image reference with digest `digit` repeated.
pub fn registry_image(digit: char) -> TaskImageReference {
    TaskImageReference::Registry {
        reference: format!(
            "registry.example/team/narsor-task-image@sha256:{}",
            digit.to_string().repeat(64)
        ),
    }
}

/// A controller that runs images on the Docker daemon `daemon_id`.
pub fn docker(daemon_id: &str, user: ImageUser) -> ImageCapability {
    ImageCapability::Docker {
        daemon_id: daemon_id.into(),
        user,
    }
}

/// A check finding: `component`'s version script printed `to` in place of
/// the published `from`.
pub fn component_changed(component: &str, from: &str, to: &str) -> Finding {
    Finding::ComponentChanged {
        component: component.into(),
        from: Some(from.into()),
        to: to.into(),
    }
}

/// The owner API in memory: one record with its generation, the target,
/// the tasks; publication can be made to fail.
pub struct FakeServer {
    pub status: Mutex<TaskImageStatus>,
    pub tasks: Mutex<Vec<TaskSummary>>,
    /// The next publications fail with this error.
    pub publish_failure: Mutex<Option<ClientError>>,
    pub publications: Mutex<Vec<PublishTaskImageRequest>>,
}

impl FakeServer {
    pub fn with_target(target: Option<ImageCapability>) -> Self {
        Self {
            status: Mutex::new(TaskImageStatus {
                record: None,
                target,
                docker_answers: None,
            }),
            tasks: Mutex::new(Vec::new()),
            publish_failure: Mutex::new(None),
            publications: Mutex::new(Vec::new()),
        }
    }

    /// Stores `record` as the next generation, as another computer would.
    pub fn publish_directly(&self, record: TaskImageRecord) -> PublishedTaskImage {
        let mut status = self.status.lock().unwrap();
        let generation = status.record.as_ref().map_or(1, |old| old.generation + 1);
        let published = PublishedTaskImage {
            generation,
            published_at: Utc::now(),
            record,
        };
        status.record = Some(published.clone());
        published
    }

    /// Sets what the controller's last heartbeat said about its Docker.
    pub fn set_docker_answers(&self, answers: Option<bool>) {
        self.status.lock().unwrap().docker_answers = answers;
    }

    pub fn record(&self) -> Option<PublishedTaskImage> {
        self.status.lock().unwrap().record.clone()
    }
}

impl TaskImageServer for FakeServer {
    fn task_image(&self) -> BoxFuture<'_, std::result::Result<TaskImageStatus, ClientError>> {
        let status = self.status.lock().unwrap().clone();
        Box::pin(async move { Ok(status) })
    }

    fn publish_task_image<'a>(
        &'a self,
        request: &'a PublishTaskImageRequest,
    ) -> BoxFuture<'a, std::result::Result<PublishedTaskImage, ClientError>> {
        Box::pin(async move {
            self.publications.lock().unwrap().push(request.clone());
            if let Some(error) = self.publish_failure.lock().unwrap().take() {
                return Err(error);
            }
            let stored = self.record().map(|record| record.generation);
            if stored != request.expected_generation {
                return Err(ClientError::Refused {
                    code: TASK_IMAGE_GENERATION_CONFLICT_CODE.into(),
                    message: "another record was published".into(),
                });
            }
            Ok(self.publish_directly(request.record.clone()))
        })
    }

    fn active_tasks(&self) -> BoxFuture<'_, std::result::Result<Vec<TaskSummary>, ClientError>> {
        let tasks = self.tasks.lock().unwrap().clone();
        Box::pin(async move { Ok(tasks) })
    }
}

/// The one-shot controller as a double: `check` writes the configured
/// findings, `build` a record of `image` waiting for publication, both into
/// the real state file, the way the controller does.
pub struct FakeController {
    pub store: TaskImageStateStore,
    pub findings: Mutex<Vec<Finding>>,
    /// What a build produces.
    pub image: Mutex<TaskImageReference>,
    pub checks: Mutex<Vec<CheckCommand>>,
    pub builds: Mutex<Vec<BuildCommand>>,
}

impl FakeController {
    pub fn new(state_root: &Path) -> Self {
        Self {
            store: TaskImageStateStore::new(state_root, RuntimeKind::Runner),
            findings: Mutex::new(Vec::new()),
            image: Mutex::new(registry_image('a')),
            checks: Mutex::new(Vec::new()),
            builds: Mutex::new(Vec::new()),
        }
    }

    pub fn builds(&self) -> Vec<BuildCommand> {
        self.builds.lock().unwrap().clone()
    }

    pub fn checks(&self) -> Vec<CheckCommand> {
        self.checks.lock().unwrap().clone()
    }

    fn baseline_generation(command_baseline: &Path) -> Option<u64> {
        narsor_shared::task_image_state::read_baseline_file(command_baseline)
            .ok()
            .flatten()
            .map(|published| published.generation)
    }
}

impl ImageController for FakeController {
    fn check<'a>(&'a self, command: &'a CheckCommand) -> BoxFuture<'a, Result<CheckReport>> {
        Box::pin(async move {
            self.checks.lock().unwrap().push(command.clone());
            let findings = self.findings.lock().unwrap().clone();
            let generation = Self::baseline_generation(&command.baseline);
            let state = self
                .store
                .update(|state| {
                    state.last_check = Some(LastCheck {
                        checked_at: Utc::now(),
                        baseline_generation: generation,
                        findings,
                        warnings: Vec::new(),
                        needs_no_image_build: false,
                    })
                })
                .map_err(TaskImageError::state)?;
            Ok(CheckReport {
                checked: true,
                proposal: state.needs_proposal(),
            })
        })
    }

    fn build<'a>(&'a self, command: &'a BuildCommand) -> BoxFuture<'a, Result<BuildReport>> {
        Box::pin(async move {
            self.builds.lock().unwrap().push(command.clone());
            let image = self.image.lock().unwrap().clone();
            let generation = Self::baseline_generation(&command.baseline);
            let mut record = record(image.clone(), &[("glab", "1.53.0")]);
            record.user = command.user;
            self.store
                .update(|state| {
                    state.pending_publication = Some(PendingPublication {
                        built_at: Utc::now(),
                        baseline_generation: generation,
                        record,
                    });
                    if command.push.is_some() {
                        state.registry_prefix = command.push.clone();
                    }
                    state.build_user = Some(command.user);
                    state.last_check = Some(LastCheck {
                        checked_at: Utc::now(),
                        baseline_generation: generation,
                        findings: Vec::new(),
                        warnings: Vec::new(),
                        needs_no_image_build: false,
                    });
                })
                .map_err(TaskImageError::state)?;
            Ok(BuildReport {
                image: image.as_str().unwrap_or_default().to_string(),
                pushed: command.push.is_some(),
            })
        })
    }
}

/// A Docker daemon with a fixed id (`None`: Docker is not available).
pub struct FakeDocker(pub Option<String>);

impl DockerDaemon for FakeDocker {
    fn daemon_id(&self) -> BoxFuture<'_, Option<String>> {
        let id = self.0.clone();
        Box::pin(async move { id })
    }
}

/// A directory below the system's temporary directory, removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!("narsor-task-image-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Default for TempDir {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A flow over the doubles, with its state in a temporary directory.
pub struct FlowHarness {
    pub dir: TempDir,
    pub server: Arc<FakeServer>,
    pub controller: Arc<FakeController>,
    pub flow: TaskImageFlow,
}

impl FlowHarness {
    /// The controller of the instance reports `target`; this computer's
    /// Docker daemon is `local_daemon` (`None`: no Docker here).
    pub fn new(
        target: Option<ImageCapability>,
        local_daemon: Option<&str>,
        settings: TaskImageSettings,
    ) -> Self {
        let dir = TempDir::new();
        let server = Arc::new(FakeServer::with_target(target));
        let controller = Arc::new(FakeController::new(dir.path()));
        let flow = TaskImageFlow::new(
            server.clone(),
            controller.clone(),
            Arc::new(FakeDocker(local_daemon.map(str::to_string))),
            dir.path(),
            settings,
        );
        Self {
            dir,
            server,
            controller,
            flow,
        }
    }

    /// The next checks find `findings`.
    pub fn finds(&self, findings: Vec<Finding>) {
        *self.controller.findings.lock().unwrap() = findings;
    }

    pub fn store(&self) -> &TaskImageStateStore {
        self.flow.store()
    }
}

/// A task summary for the stale-task listing: `refreshable` is the server's
/// offer of "Refresh environment".
pub fn task(id: &str, image: Option<&str>, refreshable: bool) -> TaskSummary {
    serde_json::from_value(serde_json::json!({
        "task_id": id,
        "runner_state": if refreshable { "stopped" } else { "running" },
        "generation": 1,
        "revision": 1,
        "rank": 1,
        "created_at": "2026-12-19T10:00:00Z",
        "queue_sequence": 1,
        "workflow_id": "wf",
        "workflow_version": 1,
        "launch_digest": "x",
        "task_image": image,
        "inputs": [],
        "actions": [{ "id": "refresh_environment", "available": refreshable }],
        "as_of": "2026-12-19T10:00:00Z",
    }))
    .expect("a task summary")
}
