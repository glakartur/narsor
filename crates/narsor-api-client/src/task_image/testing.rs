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

/// The owner API in memory: a record with its generation for each runtime,
/// the target, the tasks; publication can be made to fail. A method without
/// a runtime is about the runner's.
pub struct FakeServer {
    records: Mutex<BTreeMap<RuntimeKind, PublishedTaskImage>>,
    target: Option<ImageCapability>,
    docker_answers: Mutex<Option<bool>>,
    pub tasks: Mutex<Vec<TaskSummary>>,
    /// The next publications fail with this error.
    pub publish_failure: Mutex<Option<ClientError>>,
    pub publications: Mutex<Vec<PublishTaskImageRequest>>,
}

impl FakeServer {
    pub fn with_target(target: Option<ImageCapability>) -> Self {
        Self {
            records: Mutex::default(),
            target,
            docker_answers: Mutex::default(),
            tasks: Mutex::new(Vec::new()),
            publish_failure: Mutex::new(None),
            publications: Mutex::new(Vec::new()),
        }
    }

    /// Stores `record` as the next generation, as another computer would.
    pub fn publish_directly(&self, record: TaskImageRecord) -> PublishedTaskImage {
        self.store(RuntimeKind::Runner, record)
    }

    fn store(&self, runtime: RuntimeKind, record: TaskImageRecord) -> PublishedTaskImage {
        let mut records = self.records.lock().unwrap();
        let generation = records.get(&runtime).map_or(1, |old| old.generation + 1);
        let published = PublishedTaskImage {
            generation,
            published_at: Utc::now(),
            record,
        };
        records.insert(runtime, published.clone());
        published
    }

    /// Sets what the controller's last heartbeat said about its Docker.
    pub fn set_docker_answers(&self, answers: Option<bool>) {
        *self.docker_answers.lock().unwrap() = answers;
    }

    pub fn record(&self) -> Option<PublishedTaskImage> {
        self.record_of(RuntimeKind::Runner)
    }

    pub fn record_of(&self, runtime: RuntimeKind) -> Option<PublishedTaskImage> {
        self.records.lock().unwrap().get(&runtime).cloned()
    }
}

impl TaskImageServer for FakeServer {
    fn task_image(
        &self,
        runtime: RuntimeKind,
    ) -> BoxFuture<'_, std::result::Result<TaskImageStatus, ClientError>> {
        let status = TaskImageStatus {
            record: self.record_of(runtime),
            target: self.target.clone(),
            docker_answers: *self.docker_answers.lock().unwrap(),
        };
        Box::pin(async move { Ok(status) })
    }

    fn publish_task_image<'a>(
        &'a self,
        runtime: RuntimeKind,
        request: &'a PublishTaskImageRequest,
    ) -> BoxFuture<'a, std::result::Result<PublishedTaskImage, ClientError>> {
        Box::pin(async move {
            self.publications.lock().unwrap().push(request.clone());
            if let Some(error) = self.publish_failure.lock().unwrap().take() {
                return Err(error);
            }
            let stored = self.record_of(runtime).map(|record| record.generation);
            if stored != request.expected_generation {
                return Err(ClientError::Refused {
                    code: TASK_IMAGE_GENERATION_CONFLICT_CODE.into(),
                    message: "another record was published".into(),
                });
            }
            Ok(self.store(runtime, request.record.clone()))
        })
    }

    fn active_tasks(&self) -> BoxFuture<'_, std::result::Result<Vec<TaskSummary>, ClientError>> {
        let tasks = self.tasks.lock().unwrap().clone();
        Box::pin(async move { Ok(tasks) })
    }
}

/// The one-shot controller as a double: `check` writes the configured
/// findings, `build` a record of `image` waiting for publication, both into
/// the real state file of the runtime, the way the controller does. Only
/// `runtime-runner` is defined until `findings` has an entry for another.
pub struct FakeController {
    pub findings: Mutex<BTreeMap<RuntimeKind, Vec<Finding>>>,
    needs_no_image_build: Mutex<bool>,
    /// What a build produces.
    pub image: Mutex<TaskImageReference>,
    pub checks: Mutex<Vec<CheckCommand>>,
    pub builds: Mutex<Vec<BuildCommand>>,
}

impl FakeController {
    fn new() -> Self {
        Self {
            findings: Mutex::new(BTreeMap::from([(RuntimeKind::Runner, Vec::new())])),
            needs_no_image_build: Mutex::new(false),
            image: Mutex::new(registry_image('a')),
            checks: Mutex::new(Vec::new()),
            builds: Mutex::new(Vec::new()),
        }
    }

    /// Whether the next checks say that a build keeps the published image.
    pub fn needs_no_image_build(&self, needs_none: bool) {
        *self.needs_no_image_build.lock().unwrap() = needs_none;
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
            let findings = self.findings.lock().unwrap().get(&command.runtime).cloned();
            let needs_no_image_build = *self.needs_no_image_build.lock().unwrap();
            let generation = Self::baseline_generation(&command.baseline);
            let state = TaskImageStateStore::new(&command.state_root, command.runtime)
                .update(|state| {
                    state.not_defined = findings.is_none();
                    state.last_check = findings.map(|findings| LastCheck {
                        checked_at: Utc::now(),
                        baseline_generation: generation,
                        findings,
                        warnings: Vec::new(),
                        needs_no_image_build,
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
            record.user = command.image_for.user;
            let prefix = match &command.image_for.place {
                ImagePlace::Registry { prefix } => prefix.clone(),
                ImagePlace::Local { .. } => None,
            };
            let pushed = prefix.is_some();
            TaskImageStateStore::new(&command.state_root, command.runtime)
                .update(|state| {
                    state.pending_publication = Some(PendingPublication {
                        built_at: Utc::now(),
                        baseline_generation: generation,
                        record,
                    });
                    if prefix.is_some() {
                        state.registry_prefix = prefix;
                    }
                    state.build_user = Some(command.image_for.user);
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
                pushed,
            })
        })
    }
}

/// The container engines of this computer, with fixed daemon ids (none:
/// neither Docker nor Podman is available).
pub struct FakeDocker(pub Vec<String>);

impl DockerDaemon for FakeDocker {
    fn daemon_ids(&self) -> BoxFuture<'_, Vec<String>> {
        let ids = self.0.clone();
        Box::pin(async move { ids })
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

/// The runner's flow over the doubles, with its state in a temporary
/// directory.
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
        Self::with_local_daemons(target, local_daemon.as_slice(), settings)
    }

    /// [`Self::new`] for a computer with several engines, such as Docker
    /// and Podman, each with its daemon id.
    pub fn with_local_daemons(
        target: Option<ImageCapability>,
        local_daemons: &[&str],
        settings: TaskImageSettings,
    ) -> Self {
        let dir = TempDir::new();
        let server = Arc::new(FakeServer::with_target(target));
        let controller = Arc::new(FakeController::new());
        let flow = TaskImageFlow::new(
            RuntimeKind::Runner,
            server.clone(),
            controller.clone(),
            Arc::new(FakeDocker(
                local_daemons.iter().map(|id| id.to_string()).collect(),
            )),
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

    /// The next checks of the runner find `findings`.
    pub fn finds(&self, findings: Vec<Finding>) {
        self.finds_for(RuntimeKind::Runner, findings);
    }

    /// `runtime` is defined, and its next checks find `findings`.
    pub fn finds_for(&self, runtime: RuntimeKind, findings: Vec<Finding>) {
        let mut all = self.controller.findings.lock().unwrap();
        all.insert(runtime, findings);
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
